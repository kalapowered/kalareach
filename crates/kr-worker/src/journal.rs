//! The worker's private receipt journal.
//!
//! Section 9 makes this the durable identity of every mutation the session has seen, and section
//! 24 makes it crash-durable: SQLite in write-ahead-logging mode with full synchronisation, so an
//! acknowledgement and a dispatch marker are on disk before they are acted on.
//!
//! Three rules shape the whole design.
//!
//! * **The intent is committed before it is acknowledged.** A caller that receives `accepted` can
//!   rely on the host still knowing about the action after a crash.
//! * **The dispatch marker is committed before the external effect.** That is what makes a lost
//!   outcome recoverable: on restart a marker without an authoritative answer becomes `unknown`,
//!   and that identifier is never dispatched again. Redispatching would risk doing the thing
//!   twice, and there is no way to tell from here whether it already happened.
//! * **De-duplication is keyed by `(verified_actor_id, action_id)` with the payload digest.** The
//!   same actor retrying the same action gets the same receipt back; the same identifier carrying
//!   a different payload is an `ID_CONFLICT`, not a second action.

use kr_protocol::action::{
    ActionObservation, ObservationProvenance, ObservedResult, PossiblyExecutedAction,
};
use kr_protocol::broker::ActionProvenance;
use kr_protocol::error::{ErrorCode, ProtocolError};
use kr_protocol::ids::{ActionId, ActorId, RequestId};
use kr_protocol::method::{Method, MethodName, MethodVersion};
use kr_protocol::receipt::{Receipt, ReceiptState, RejectionReason};
use kr_protocol::scalars::{Digest256, Nullable, TimestampMs, U64, Uuid};
use rusqlite::{Connection, OptionalExtension as _, params};

use crate::error::{Result, WorkerError};

mod receipt_page;

pub use receipt_page::RECEIPT_SCAN_ROWS;

/// How long de-duplication records are retained, in milliseconds.
pub const RETENTION_MS: u64 = 30 * 24 * 60 * 60 * 1000;

/// How long an outbox row can be held for a consumer that has not passed it, in milliseconds.
///
/// It is a prefix threshold and not a maximum age: the prune removes every row below the first
/// whose time stamp lies within this period, whatever a consumer has read, and a row stamped
/// older than this can stay behind a younger-stamped row of lower cursor until that row ages out.
pub const OUTBOX_HOLD_MS: u64 = 3 * RETENTION_MS;

/// The schema version this build reads.
///
/// It is [`crate::persistence::migration::CURRENT`], stated here because this is the store the
/// ladder brings forward and a reader of the journal should not have to go looking.
pub const SCHEMA_VERSION: i64 = crate::persistence::migration::CURRENT;

/// How often a live journal prunes records past the retention period.
///
/// Pruning at startup alone leaves a worker that has been up for longer than the retention period
/// holding records it should have forgotten. An hour is short against 30 days and long against
/// anything on the mutation path, so the cost falls on neither.
pub const PRUNE_INTERVAL_MS: u64 = 60 * 60 * 1000;

/// How many revocations may have names this journal still owes the daemon.
///
/// A revocation's names are kept until the daemon has taken them, whatever has been installed
/// since, because section 9 requires the actions a fence could not take back to be named in the
/// *result*. A daemon that stops asking would otherwise grow this journal one revocation at a
/// time, so this is where that stops: past it the oldest revocation's names go, and the count of
/// what went takes their place, so a page of them says how many are missing rather than carrying
/// nothing and reading as a fence that named nothing.
pub const MAX_HELD_REVOCATIONS: usize = 8;

/// How many revisions whose fence ran and named nothing this journal remembers in memory.
///
/// The lowest goes first. A revision that falls out is answered as one this journal cannot speak
/// for, which is the conservative reading.
const MAX_EMPTY_FENCES: usize = 256;

/// The host event kind that records a binding on a release its repository revoked.
pub const ADAPTER_REVOKED: &str = "adapter.revoked";

/// The host event kind that records that a session holds no binding on a package's revoked
/// releases any more.
pub const ADAPTER_CLEARED: &str = "adapter.cleared";

/// The host event kind that records an agent turn that ended.
pub const TURN_COMPLETED: &str = "turn.completed";

/// The host event kind that records a command that finished with a status other than nought.
pub const COMMAND_COMPLETED: &str = "command.completed";

/// The host event kind that records a change of an agent's record: the agent, the agent process
/// with its start identity, and what changed. It holds no text of the caller.
pub const AGENT_SIGNAL: &str = "agent.signal";

/// One mutation being admitted.
#[derive(Clone, Debug)]
pub struct Submission {
    /// The host-verified actor. A caller never asserts its own provenance.
    pub actor_id: ActorId,
    /// The durable operation identity.
    pub action_id: ActionId,
    /// The method the digest covers.
    pub method: MethodName,
    /// The method version the digest covers.
    pub method_version: MethodVersion,
    /// The digest of everything the mutation names.
    pub payload_digest: Digest256,
    /// The digest of what the mutation asks for, without the identifier, window, lifetime or
    /// preconditions that differ between a first attempt and the later request that supersedes it.
    pub subject_digest: Digest256,
    /// The complete mutation envelope, canonically encoded.
    ///
    /// A digest proves an identifier was reused with a different payload. It cannot tell a
    /// recovering worker what the action was going to do, so the envelope itself is kept: the
    /// target, the preconditions, the window and the parameters, exactly as they arrived.
    pub intent: Vec<u8>,
    /// The deadline the host derived at acceptance. An exact retry never gets a new one.
    pub accepted_deadline_ms: Option<TimestampMs>,
    /// When the submission arrived.
    pub now_ms: TimestampMs,
}

/// What admitting a submission produced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Admission {
    /// The receipt, new or retained.
    pub receipt: Receipt,
    /// True when an existing receipt was returned instead of a new one being committed.
    pub deduplicated: bool,
    /// The sequence of the event that recorded this receipt's acceptance.
    ///
    /// The journal allocates each event sequence once, and removes a receipt's events with the
    /// receipt, so no later receipt that takes the same identity has this sequence: a holder of it
    /// can tell the receipt it accepted from another that retention made room for. For a duplicate it
    /// is the retained receipt's own. It is `0`, which the journal never allocates, for a receipt that
    /// an earlier build wrote with no event history.
    pub sequence: u64,
}

/// What fencing this session for a revocation could and could not take back.
///
/// The names live in the journal rather than in this value, because a revocation's result has to
/// survive what a worker's memory does not: a fence that failed part way, an acknowledgement lost
/// on the way back, a page of evidence whose exchange failed, and the worker's own restart. What
/// this carries is the counts one pass produced, which is what a caller needs to know whether the
/// pass finished.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Fenced {
    /// How many undispatched intents this pass rejected.
    pub rejected: u64,
    /// How many actions past their dispatch marker this pass named.
    pub possibly_executed: u64,
}

impl Fenced {
    /// How many names this pass produced.
    #[must_use]
    pub const fn named(&self) -> u64 {
        self.rejected.saturating_add(self.possibly_executed)
    }
}

/// One page of a revocation's fence evidence, as an acknowledgement carries it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EvidencePage {
    /// The names in this page, in the order the journal holds them.
    pub rejected: Vec<kr_protocol::action::FencedAction>,
    /// The actions past their dispatch marker in this page.
    pub possibly_executed: Vec<PossiblyExecutedAction>,
    /// How many names this journal holds that this page did not carry.
    pub remaining: u64,
    /// How many of this revocation's names this journal no longer holds.
    ///
    /// A revocation's names are kept until the daemon has taken them, and a bounded number of
    /// revocations are kept at once. Past that the oldest names go, and this is what takes their
    /// place: a page that carried nothing because there is nothing left says how much is missing
    /// rather than reading as a fence that named nothing.
    pub omitted: u64,
}

impl EvidencePage {
    /// Returns what this page says, as an acknowledgement carries it.
    #[must_use]
    pub fn evidence(&self) -> kr_protocol::action::FenceEvidence {
        kr_protocol::action::FenceEvidence {
            rejected_actions: self.rejected.clone(),
            possibly_executed: self.possibly_executed.clone(),
            remaining: U64::new(self.remaining),
            omitted: U64::new(self.omitted),
        }
    }
}

/// One transition a receipt is being advanced through.
///
/// The four travel together because they are one change: the state it reaches, why it reached it,
/// the error that explains it and when it happened.
struct Transition {
    state: ReceiptState,
    reason: Option<RejectionReason>,
    error: Option<ProtocolError>,
    /// The provenance a channel's operation is marked with in the same transaction, where this
    /// transition is its dispatch marker.
    channel_provenance: Option<ActionProvenance>,
    now_ms: TimestampMs,
}

/// One recorded change to a receipt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReceiptEvent {
    /// The position in the journal's event order.
    pub sequence: u64,
    /// The actor the receipt belongs to.
    pub actor_id: ActorId,
    /// The action.
    pub action_id: ActionId,
    /// The receipt revision this event records.
    pub revision: U64,
    /// The state the receipt reached.
    pub state: ReceiptState,
    /// When it was recorded.
    pub recorded_at_ms: TimestampMs,
}

/// The worker's private journal.
#[derive(Debug)]
pub struct Journal {
    connection: Connection,
    /// Identity established by exclusive creation, never inferred from a recovery.
    launch_file: Option<LaunchFile>,
    pruned_at_ms: u64,
    /// Whether a stored value this build cannot decode has been found.
    ///
    /// It is kept apart from the seam's condition because it is a different fact and it clears
    /// differently. `PRAGMA quick_check` says the store's *pages* are sound, which is what a full
    /// disk or a torn write damages; it says nothing about a row whose encoded value this build
    /// cannot read. Nothing here repairs such a row, so the fault it caused stays for the life of
    /// this journal, which is what produces an explicit incomplete archive rather than a store
    /// that calls itself recovered while a reader still cannot read it.
    semantic_corruption: std::sync::atomic::AtomicBool,
    /// The condition this journal publishes, and what reads it decides.
    ///
    /// Section 24 makes a worker whose durable store has stopped answering refuse new durable
    /// mutations before dispatch while the terminal stays usable, so the condition has to be
    /// readable by everything that decides whether to start work. It is shared rather than
    /// returned, because a consumer needs to be woken when it changes as well as to ask now.
    health: std::sync::Arc<crate::persistence::fault::JournalHealth>,
    /// The boot this journal is being written in, recorded once.
    ///
    /// A record from another boot cannot have a live freshness window, because the windows a host
    /// issues live in its memory and the host has restarted. That is what lets retention treat
    /// this boot's records and an earlier boot's differently.
    boot: Option<Vec<u8>>,
    /// The revisions whose fence this journal ran and which named nothing.
    ///
    /// A revision no fence of this journal ran has no rows either, and the two must not read the
    /// same: a joined fence at a higher revision takes the actions a lower one owed, so the lower
    /// revision's page is empty because nothing ran for it, not because nothing was found.
    /// Only a fence that ran and named nothing is an empty answer.
    fenced_empty: std::collections::BTreeSet<u64>,
    /// Woken after this journal commits a host event or a privacy transition.
    ///
    /// The control daemon holds a request for this session's attention records until there is
    /// something to read, and this is what tells it there is. It is shared rather than owned, so
    /// the one waiting can hold it without holding the journal.
    attention_changes: std::sync::Arc<tokio::sync::Notify>,
    /// The session can forbid retention even if the store says it is off.
    /// Readers and writers also check the row in their own snapshot.
    content_fenced: bool,
    /// Where this host's own tests stop the commit of a dispatch marker. Compiled away in every
    /// shipped build.
    #[cfg(feature = "testing")]
    marker_stall: crate::testing::Stall,
    /// Where this host's own tests stop the next dispatch marker between its read of the receipt
    /// and its first write.
    #[cfg(feature = "testing")]
    marker_read_stall: crate::testing::Stall,
    /// Where this host's own tests stop the worker once the next dispatch marker has committed.
    #[cfg(feature = "testing")]
    after_marker_stall: crate::testing::Stall,
    /// Where this host's own tests stop a worker the moment after a settlement or a rejection has
    /// committed, which is where a crash leaves exactly what the commit holds. Compiled away in
    /// every shipped build.
    #[cfg(feature = "testing")]
    settlement_stall: crate::testing::Stall,
    /// Where this host's own tests stop the commit of a prune. Compiled away in every shipped
    /// build.
    #[cfg(feature = "testing")]
    prune_stall: crate::testing::Stall,
    /// Where this host's own tests stop the commit of a batch of host events. Compiled away in
    /// every shipped build.
    #[cfg(feature = "testing")]
    host_event_stall: crate::testing::Stall,
    /// Where this host's own tests stop the writer of a turn, a command or a package's revocation
    /// once its row is committed. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    event_write_stall: crate::testing::Stall,
    /// Where this host's own tests stop the read of a retained result, as a call that blocks its
    /// thread. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    result_read_stall: crate::testing::Stall,
    /// How many names one page of a revocation's evidence carries, where a test of this host has
    /// asked for fewer than the protocol allows. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    evidence_page_names: Option<usize>,
}

/// The privacy record: the generation in force, whether privacy mode is on, and where each
/// attention source stood when the last transition was recorded.
///
/// A record's text is served only while privacy mode is off and only when the record came after
/// its source's head here, so what was written before privacy mode was enabled, or while it was
/// on, is never served again once a transition has been recorded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PrivacyRecord {
    /// The generation in force.
    pub generation: u64,
    /// Whether privacy mode is on.
    pub enabled: bool,
    /// The question ledger's last transition when the record was written.
    pub questions_head: u64,
    /// The last host event when the record was written.
    pub host_events_head: u64,
}

/// Where in the order of a boot a row of `host_events` or of `question_events` was decided: the
/// boot's identity and the reading of its order counter.
///
/// A row carries it in two nullable columns: `produced_boot_epoch`, a blob of eight bytes that
/// holds the boot's identity big-endian, and `produced_boot_ms`, an integer that holds the
/// counter's reading in milliseconds. A row that an earlier release wrote has neither, and a row
/// with only one of the two, or with a cell of another storage class, is no evidence either, so a
/// reader that finds one has none to give.
///
/// The columns are a stored format and no version guards them: the journal stays at version 8 and
/// the ledger at version 1, so a release that is rolled back to reads these columns with the
/// meaning this build gives them. Their names, their types, the epoch's byte order and the unit of
/// the reading are therefore fixed. A later change of what a cell means takes new columns, and
/// never reuses these.
///
/// The fields are private and `from_columns` is the only function that fills them, so a value of
/// this type is a reading of those two columns and nothing else.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StoredEvidence {
    boot_epoch: u64,
    boot_ms: u64,
}

impl StoredEvidence {
    /// The identity of the boot the row was decided in.
    #[must_use]
    pub fn boot_epoch(&self) -> u64 {
        self.boot_epoch
    }

    /// The reading of the boot's order counter when the row was decided, in milliseconds.
    #[must_use]
    pub fn boot_ms(&self) -> u64 {
        self.boot_ms
    }

    /// The evidence two columns hold, when they hold it: both are there, the epoch is eight bytes,
    /// and the reading is not negative, which no reading of the counter is.
    pub(crate) fn from_columns(boot_epoch: Option<Vec<u8>>, boot_ms: Option<i64>) -> Option<Self> {
        let boot_epoch = u64::from_be_bytes(<[u8; 8]>::try_from(boot_epoch?.as_slice()).ok()?);
        let boot_ms = u64::try_from(boot_ms?).ok()?;
        Some(Self {
            boot_epoch,
            boot_ms,
        })
    }
}

/// The two cells a row's stamp is written to, both NULL where the row has none: a row is stamped
/// whole or not at all, in the statement that makes it.
fn stamp_cells(stamp: Option<crate::production::OrderStamp>) -> (Option<Vec<u8>>, Option<i64>) {
    match stamp.map(|stamp| stamp.columns()) {
        Some((epoch, reading)) => (Some(epoch), Some(reading)),
        None => (None, None),
    }
}

/// The two columns that say where in the order of a boot a row was decided, each with its type.
const PRODUCTION_EVIDENCE_COLUMNS: [(&str, &str); 2] = [
    ("produced_boot_epoch", "BLOB"),
    ("produced_boot_ms", "INTEGER"),
];

/// Gives a table the two nullable columns that say where in the order of a boot a row was decided,
/// each when it is not there.
///
/// A table that an earlier build of the same schema version made has neither, and
/// `CREATE TABLE IF NOT EXISTS` leaves a table that is already there alone. The checks and both
/// additions are one write transaction, taken only when a column is missing and rolled back when a
/// statement fails. Two openers that both find a column absent then do not both add it: the second
/// waits for the write lock, and finds the columns there once the first has committed. A store is
/// never left with one column because the second statement failed, and a store that holds one of
/// them for another reason gets the other at its next open.
///
/// Remove this once no supported upgrade starts from a store made without the columns. The
/// statements that create the tables define the columns, so a store made fresh, or made by the
/// explicit importer, has them from the start.
///
/// `table` is one of this build's two table names, and the columns are its own constants, which is
/// why they are written into the statement.
pub(crate) fn add_production_evidence_columns(
    connection: &Connection,
    table: &str,
) -> rusqlite::Result<()> {
    #[cfg(test)]
    crate::testing::evidence_add::reached(crate::testing::evidence_add::Place::Entered);
    // Most opens find both columns, and they take no write lock to find them.
    let mut missing = false;
    for (column, _) in PRODUCTION_EVIDENCE_COLUMNS {
        missing |= !column_present(connection, table, column)?;
    }
    if !missing {
        return Ok(());
    }
    // Another opener may add them between that look and this lock, so each column is looked for
    // again inside the transaction.
    let transaction = begin_adding(connection)?;
    for (column, kind) in PRODUCTION_EVIDENCE_COLUMNS {
        if !column_present(&transaction, table, column)? {
            #[cfg(test)]
            crate::testing::evidence_add::reached(
                crate::testing::evidence_add::Place::FoundAbsent(column),
            );
            transaction
                .execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} {kind};"))?;
        }
    }
    transaction.commit()
}

/// Starts the write transaction of the add. It asks for the write lock when it begins, so that a
/// second opener waits here and not between two of the first one's statements.
fn begin_adding(connection: &Connection) -> rusqlite::Result<rusqlite::Transaction<'_>> {
    let begin = || {
        rusqlite::Transaction::new_unchecked(connection, rusqlite::TransactionBehavior::Immediate)
    };
    #[cfg(test)]
    if crate::testing::evidence_add::this_thread_is_held() {
        return crate::testing::evidence_add::asks_for_the_write_lock(connection, begin);
    }
    begin()
}

/// Whether a table has a column.
fn column_present(connection: &Connection, table: &str, column: &str) -> rusqlite::Result<bool> {
    let present: i64 = connection.query_row(
        "SELECT COUNT(*) FROM pragma_table_info(?1) WHERE name = ?2",
        params![table, column],
        |row| row.get(0),
    )?;
    Ok(present > 0)
}

/// The continuous reading below which a record this boot wrote is old enough to collect.
///
/// A freshness window lasts at most [`kr_protocol::limits::MAX_ACTION_WINDOW`] on the machine's
/// continuous clock, and no step of the wall clock shortens that. A record whose continuous
/// reading is above this floor therefore belongs to an action whose own window may still admit
/// the original request, which is exactly what its de-duplication record has to answer.
fn continuous_floor() -> i64 {
    i64::try_from(
        kr_ipc::clock::boot_elapsed_ms()
            .saturating_sub(kr_protocol::limits::MAX_ACTION_WINDOW.get()),
    )
    .unwrap_or(i64::MAX)
}

#[cfg(any(test, feature = "testing"))]
pub(crate) type InitialJournal<'a> = Box<dyn FnOnce(&std::path::Path) + 'a>;

/// The file a session made for its journal, by its path and the identity the system gave it.
///
/// A holder of it can ask whether the path still names that file. Nothing outside this crate can
/// make one: it comes from the journal of a session that launched.
#[derive(Clone, Debug)]
pub struct LaunchFile {
    path: std::path::PathBuf,
    device: u64,
    inode: u128,
}

impl LaunchFile {
    /// Says whether the path still names the file the session made: it fails when the path cannot
    /// be looked at (the file is gone, or the system refuses the look), when what stands there is
    /// not a regular file, when its identity cannot be read (on Windows), and when it is another
    /// file.
    pub(crate) fn check(&self) -> Result<()> {
        let metadata = std::fs::symlink_metadata(&self.path)
            .map_err(|error| unavailable_detail_owned(error.to_string()))?;
        if !metadata.is_file() {
            return Err(unavailable_detail(
                "the new journal is no longer a regular file",
            ));
        }
        #[cfg(unix)]
        let id = crate::broker::image::FileIdentity::of(&metadata);
        #[cfg(windows)]
        let id = kr_ipc::install::open_regular_file(&self.path)
            .and_then(|file| crate::broker::image::FileIdentity::of_file(&file))
            .map_err(|error| unavailable_detail_owned(error.to_string()))?;
        if (id.device, id.inode) != (self.device, self.inode) {
            return Err(unavailable_detail("the new journal was replaced"));
        }
        Ok(())
    }

    fn check_reader(&self, connection: &Connection) -> Result<()> {
        #[cfg(unix)]
        {
            // A separate open and close would release SQLite's process locks.
            self.check()?;
            let mut moved = 1;
            connection
                .file_control(
                    rusqlite::DEFAULT_NAME,
                    rusqlite::FileControl::HasMoved(&mut moved),
                )
                .map_err(unavailable)?;
            if moved != 0 {
                return Err(unavailable_detail("the attention journal moved"));
            }
        }
        #[cfg(windows)]
        {
            use crate::windows::file::{Object, journal_object, named_journal};
            let expected = Object {
                volume: self.device,
                id: self.inode,
            };
            let fault = |error: std::io::Error| unavailable_detail_owned(error.to_string());
            if journal_object(connection).map_err(fault)? != expected
                || named_journal(&self.path).map_err(fault)? != expected
            {
                return Err(unavailable_detail("the attention journal moved"));
            }
        }
        Ok(())
    }

    fn connect(&self) -> Result<Connection> {
        self.check()?;
        let connection = kr_flush::release::open_connection(
            &self.path,
            Some(
                rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
                    | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
            ),
        )
        .map_err(unavailable)?;
        self.check()?;
        Ok(connection)
    }
}

impl Journal {
    /// Opens a journal on disk.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the database cannot be opened or migrated.
    pub fn open(path: impl AsRef<std::path::Path>) -> Result<Self> {
        let connection =
            kr_flush::release::open_connection(path.as_ref(), None).map_err(unavailable)?;
        Self::prepare(connection, 0)
    }

    /// Opens a journal that already exists, for reading and writing, creating nothing.
    ///
    /// The archive recovers a crashed session's journal, and a recovery that created one would
    /// replace the evidence that a journal was lost with a confident empty store. Existence is
    /// not enough on its own, because a file can go between the look and the open, so the open
    /// itself refuses to create: `SQLITE_OPEN_CREATE` is not among the flags.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when there is no journal there, or when the
    /// one that is there cannot be opened or migrated.
    pub fn open_existing(path: impl AsRef<std::path::Path>) -> Result<Self> {
        let connection = kr_flush::release::open_connection(
            path.as_ref(),
            Some(
                rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
                    | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
            ),
        )
        .map_err(unavailable)?;
        // A file that is there and holds no schema version is not a journal this build wrote.
        // Migrating it would create one over whatever it is.
        let recorded: Option<i64> = connection
            .query_row("SELECT version FROM schema_version", [], |row| row.get(0))
            .optional()
            .map_err(unavailable)?;
        let Some(recorded) = recorded else {
            return Err(unavailable_detail(
                "this file is not a journal this build wrote, so it is not recovered from",
            ));
        };
        // A version row is not a schema. Migration creates what is absent, so a journal that has
        // lost a table would come back from this as a journal with an empty one, and the loss
        // would never be reported. The ladder says what a store of that version really had, so a
        // store that records a version and is missing one of those has lost it rather than never
        // having had it.
        for table in crate::persistence::migration::tables_at(recorded) {
            let present: i64 = connection
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                    params![table],
                    |row| row.get(0),
                )
                .map_err(unavailable)?;
            if present == 0 {
                return Err(unavailable_detail_owned(format!(
                    "this journal records schema version {recorded} and has no {table} table, so \
                     what it held is lost rather than recoverable"
                )));
            }
        }
        Self::prepare(connection, 0)
    }

    /// Opens a journal that exists only for the life of this process.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the database cannot be created.
    pub fn in_memory() -> Result<Self> {
        Self::prepare(Connection::open_in_memory().map_err(unavailable)?, 0)
    }

    // A directory in place of a database makes a new journal unavailable.
    // Files, links and surviving SQLite sidecars may belong to a prior execution.
    pub(crate) fn occupied(path: &std::path::Path) -> Result<bool> {
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let mut candidate = path.as_os_str().to_owned();
            candidate.push(suffix);
            match std::fs::symlink_metadata(&candidate) {
                Ok(meta) if suffix.is_empty() && meta.is_dir() => {}
                Ok(_) => return Ok(true),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(unavailable_detail_owned(error.to_string())),
            }
        }
        Ok(false)
    }

    pub(crate) fn for_launch(
        path: Option<&std::path::Path>,
        generation: u64,
        #[cfg(any(test, feature = "testing"))] prepare: Option<InitialJournal<'_>>,
    ) -> Result<Self> {
        let Some(path) = path else {
            return Self::prepare(
                Connection::open_in_memory().map_err(unavailable)?,
                generation,
            );
        };
        let mut options = std::fs::OpenOptions::new();
        options.read(true).write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let identity = match options.open(path) {
            Ok(file) => crate::broker::image::FileIdentity::of_file(&file)
                .map_err(|error| unavailable_detail_owned(error.to_string()))?,
            Err(error)
                if error.kind() == std::io::ErrorKind::AlreadyExists
                    && !std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir()) =>
            {
                return Err(WorkerError::PreconditionFailed {
                    detail: "the session journal already exists".to_owned(),
                });
            }
            Err(error) => return Err(unavailable_detail_owned(error.to_string())),
        };
        let file = LaunchFile {
            path: path.to_owned(),
            device: identity.device,
            inode: identity.inode,
        };
        #[cfg(any(test, feature = "testing"))]
        if let Some(prepare) = prepare {
            prepare(path);
        }
        let mut journal = Self::prepare(file.connect()?, generation)?;
        file.check()?;
        journal.launch_file = Some(file);
        Ok(journal)
    }

    /// Additional ledgers share the session's database. None can create a replacement.
    pub(crate) fn service_connection(&self) -> Result<Connection> {
        if let Some(file) = &self.launch_file {
            return file.connect();
        }
        #[cfg(any(test, feature = "testing"))]
        if self.path().is_none() {
            return Connection::open_in_memory().map_err(unavailable);
        }
        Err(unavailable_detail(
            "the session did not create the service journal",
        ))
    }

    /// Opens the independent attention connection once, before starting the root.
    pub(crate) fn attention_reader(
        &self,
        privacy: crate::privacy::PrivacyMode,
    ) -> Result<Option<Self>> {
        let Some(file) = &self.launch_file else {
            #[cfg(any(test, feature = "testing"))]
            if self.path().is_none() {
                return Ok(None);
            }
            return Err(unavailable_detail("no launch journal for attention"));
        };
        file.check()?;
        let connection = kr_flush::release::open_connection_with(
            &file.path,
            Some(
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
                    | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
            ),
            |connection| {
                // This callback precedes even the helper's first PRAGMA on each attempt.
                file.check_reader(connection).map_err(|_| {
                    rusqlite::Error::SqliteFailure(
                        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CANTOPEN),
                        Some("cannot verify the attention journal".to_owned()),
                    )
                })
            },
        )
        .map_err(unavailable)?;
        file.check_reader(&connection)?;
        let mut reader = Self::read_only_connection(connection)?;
        reader.launch_file = Some(file.clone());
        if !reader.read_privacy()?.is_some_and(|record| {
            record.generation == privacy.generation().get()
                && record.enabled == privacy.is_enabled()
        }) {
            return Err(unavailable_detail(
                "the attention journal does not confirm launch privacy",
            ));
        }
        reader.verify_attention_file()?;
        // A live reader must not wait out a busy writer under the privacy fence.
        reader
            .connection
            .busy_timeout(std::time::Duration::ZERO)
            .map_err(unavailable)?;
        Ok(Some(reader))
    }

    pub(crate) fn verify_attention_file(&self) -> Result<()> {
        self.launch_file
            .as_ref()
            .ok_or_else(|| unavailable_detail("the attention reader has no launch journal"))?
            .check_reader(&self.connection)
    }

    pub(crate) fn verify_launch_file(&self) -> Result<()> {
        if let Some(file) = &self.launch_file {
            file.check()?;
        }
        Ok(())
    }

    /// Returns the file this journal was made as, when a session made it for its launch, for a
    /// thread that opens the journal again by its path and must know the path still names it.
    #[must_use]
    pub(crate) fn launch_file(&self) -> Option<LaunchFile> {
        self.launch_file.clone()
    }

    fn prepare(connection: Connection, generation: u64) -> Result<Self> {
        // Write-ahead logging with full synchronisation. Section 24 permits exactly this and
        // forbids weakening it to reach a latency number; nothing on the keystroke path writes
        // here, so the cost falls only on durable mutations.
        connection
            .pragma_update(None, "journal_mode", "WAL")
            .map_err(unavailable)?;
        connection
            .pragma_update(None, "synchronous", "FULL")
            .map_err(unavailable)?;
        connection
            .pragma_update(None, "foreign_keys", "ON")
            .map_err(unavailable)?;
        let journal = Self {
            connection,
            launch_file: None,
            pruned_at_ms: 0,
            semantic_corruption: std::sync::atomic::AtomicBool::new(false),
            health: crate::persistence::fault::JournalHealth::shared(),
            boot: kr_ipc::identity::boot_identity()
                .ok()
                .map(|boot| boot.value.as_slice().to_vec()),
            fenced_empty: std::collections::BTreeSet::new(),
            attention_changes: std::sync::Arc::new(tokio::sync::Notify::new()),
            content_fenced: false,
            #[cfg(feature = "testing")]
            marker_stall: crate::testing::Stall::default(),
            #[cfg(feature = "testing")]
            marker_read_stall: crate::testing::Stall::default(),
            #[cfg(feature = "testing")]
            after_marker_stall: crate::testing::Stall::default(),
            #[cfg(feature = "testing")]
            settlement_stall: crate::testing::Stall::default(),
            #[cfg(feature = "testing")]
            prune_stall: crate::testing::Stall::default(),
            #[cfg(feature = "testing")]
            host_event_stall: crate::testing::Stall::default(),
            #[cfg(feature = "testing")]
            event_write_stall: crate::testing::Stall::default(),
            #[cfg(feature = "testing")]
            result_read_stall: crate::testing::Stall::default(),
            #[cfg(feature = "testing")]
            evidence_page_names: None,
        };
        journal.migrate(generation)?;
        // The mark describes the store rather than this process, so it starts at the highest
        // sequence the store has ever allocated. Starting at nought would make the first fault of
        // a restarted host claim a gap back to the beginning of the session, and starting at what
        // the store still holds would move it backwards every time collection ran.
        let allocated = journal.allocated_event_sequence()?;
        journal.health.note_durable_through(allocated);
        Ok(journal)
    }

    /// Brings the database to the schema this build reads.
    ///
    /// The order is the contract, and it is the order a reader would not guess: the recorded
    /// version is read **before** anything is created. A `CREATE TABLE IF NOT EXISTS` does not add
    /// a column to a table that already exists, so creating this build's schema over an older one
    /// would leave the old shape in place and then fail on the first index that names a new
    /// column. The migrations run first, and only then does the current schema get created for a
    /// database that has none.
    fn migrate(&self, generation: u64) -> Result<()> {
        self.connection
            .execute_batch("CREATE TABLE IF NOT EXISTS schema_version (version INTEGER NOT NULL);")
            .map_err(|error| faulted(&self.health, error))?;
        let recorded: Option<i64> = self
            .connection
            .query_row("SELECT version FROM schema_version", [], |row| row.get(0))
            .optional()
            .map_err(|error| faulted(&self.health, error))?;
        match recorded {
            None => {
                self.create_current_schema()?;
                write_initial_privacy(&self.connection, kr_ipc::now_ms(), generation)
                    .map_err(|error| faulted(&self.health, error))?;
                self.register_attention_consumer()?;
                self.connection
                    .execute(
                        "INSERT INTO schema_version (version) VALUES (?1)",
                        params![SCHEMA_VERSION],
                    )
                    .map_err(|error| faulted(&self.health, error))?;
            }
            Some(version) => {
                // The ladder decides which steps exist and in what order, and it refuses both
                // directions this build must not read: a store a newer build wrote, and one older
                // than the ladder starts from, which names the importer instead of being restored
                // in part.
                let steps = crate::persistence::migration::plan(version)
                    .map_err(|error| unavailable_detail_owned(error.to_string()))?;
                for step in steps {
                    match (step.from, step.to) {
                        (2, 3) => self.migrate_2_to_3()?,
                        (3, 4) => self.migrate_3_to_4()?,
                        (4, 5) => self.migrate_4_to_5()?,
                        (5, 6) => self.migrate_5_to_6()?,
                        (6, 7) => self.migrate_6_to_7()?,
                        (7, 8) => self.migrate_7_to_8()?,
                        _ => {
                            return Err(unavailable_detail_owned(format!(
                                "no migration is implemented from schema version {} to {}",
                                step.from, step.to
                            )));
                        }
                    }
                }
                // Every object of the current schema is created if it is absent, which is what
                // makes reopening a journal this build wrote cheap and idempotent.
                self.create_current_schema()?;
            }
        }
        Ok(())
    }

    /// Creates every object of the current schema that is not already there.
    fn create_current_schema(&self) -> Result<()> {
        create_current_objects(&self.connection).map_err(|error| faulted(&self.health, error))?;
        self.add_delivery_generation()?;
        self.add_channel_provenance()?;
        self.add_production_evidence()?;
        Ok(())
    }

    /// Registers the attention consumer in a journal being created, at nought.
    ///
    /// A session is then owed every row from its first one, even when the daemon is away at its
    /// start. Only a journal being created gets the row: a journal an earlier build made, or the
    /// importer, has none and gets one from the first request that names a cursor
    /// ([`Self::acknowledge_receipts`]). The row is data in an existing table, so no schema version
    /// moves.
    fn register_attention_consumer(&self) -> Result<()> {
        self.connection
            .execute(
                "INSERT OR IGNORE INTO outbox_cursors (consumer, cursor, delivered)
                 VALUES (?1, 0, 0)",
                params![crate::persistence::outbox::ATTENTION_CONSUMER],
            )
            .map_err(|error| faulted(&self.health, error))?;
        Ok(())
    }

    /// Adds the outbox, its consumer cursors and the record of lost durability.
    ///
    /// One transaction, like every other step: a migration that failed part way would leave a
    /// store at a version describing neither the shape before it nor the shape after.
    ///
    /// This serves a journal written under version 3. Remove it, with its entry in the ladder, once
    /// no supported upgrade starts from a version 3 journal.
    fn migrate_3_to_4(&self) -> Result<()> {
        self.connection
            .execute_batch(
                "BEGIN IMMEDIATE;
                 CREATE TABLE IF NOT EXISTS outbox (
                     cursor           INTEGER PRIMARY KEY AUTOINCREMENT,
                     event_id         BLOB    NOT NULL UNIQUE,
                     stream           TEXT    NOT NULL,
                     source           TEXT    NOT NULL,
                     actor_id         TEXT,
                     action_id        BLOB,
                     subject_revision INTEGER NOT NULL,
                     causal_root      BLOB,
                     causal_parent    BLOB,
                     content          TEXT    NOT NULL,
                     detail           TEXT    NOT NULL,
                     recorded_at_ms   INTEGER NOT NULL
                 );
                 CREATE INDEX IF NOT EXISTS outbox_stream ON outbox (stream, cursor);
                 CREATE TABLE IF NOT EXISTS outbox_cursors (
                     consumer  TEXT PRIMARY KEY,
                     cursor    INTEGER NOT NULL,
                     delivered INTEGER NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS journal_gaps (
                     sequence        INTEGER PRIMARY KEY AUTOINCREMENT,
                     kind            TEXT    NOT NULL,
                     detail          TEXT    NOT NULL,
                     faulted_at_ms   INTEGER NOT NULL,
                     recovered_at_ms INTEGER NOT NULL,
                     durable_through INTEGER NOT NULL,
                     resumed_at      INTEGER NOT NULL
                 );
                 UPDATE schema_version SET version = 4;
                 COMMIT;",
            )
            .map_err(|error| {
                let _ = self.connection.execute_batch("ROLLBACK;");
                faulted(&self.health, error)
            })?;
        Ok(())
    }

    /// Adds the privacy generation this host records when privacy mode is enabled.
    ///
    /// This serves a journal written under version 4. Remove it, with its entry in the ladder, once
    /// no supported upgrade starts from a version 4 journal.
    fn migrate_4_to_5(&self) -> Result<()> {
        self.connection
            .execute_batch(
                "BEGIN IMMEDIATE;
                 CREATE TABLE IF NOT EXISTS privacy (
                     id             INTEGER PRIMARY KEY CHECK (id = 1),
                     generation     INTEGER NOT NULL,
                     enabled        INTEGER NOT NULL,
                     recorded_at_ms INTEGER NOT NULL
                 );
                 UPDATE schema_version SET version = 5;
                 COMMIT;",
            )
            .map_err(|error| {
                let _ = self.connection.execute_batch("ROLLBACK;");
                faulted(&self.health, error)
            })?;
        Ok(())
    }

    /// Records where each attention source stood at the last privacy transition, and gives a
    /// journal that never changed privacy mode its starting record.
    ///
    /// A journal with a privacy record went through a transition this build never saw the heads
    /// of, so its heads are where the sources stand now: nothing written before this migration is
    /// served as attention text for that session again. A journal without one never changed privacy
    /// mode, and gets the starting record, under which everything it holds is served.
    ///
    /// This serves a journal written under version 5. Remove it, with its entry in the ladder, once
    /// no supported upgrade starts from a version 5 journal.
    fn migrate_5_to_6(&self) -> Result<()> {
        // Either source can be missing from a journal an earlier build wrote: the question ledger
        // is another service's, and the host events are created with the current schema once the
        // ladder has run. A source that is not there has recorded nothing.
        let head = |table: &str| -> Result<String> {
            Ok(if self.has_table(table)? {
                format!("(SELECT COALESCE(MAX(sequence), 0) FROM {table})")
            } else {
                "0".to_owned()
            })
        };
        let questions = head("question_events")?;
        let host_events = head("host_events")?;
        self.connection
            .execute_batch(&format!(
                "BEGIN IMMEDIATE;
                 ALTER TABLE privacy ADD COLUMN questions_head INTEGER NOT NULL DEFAULT 0;
                 ALTER TABLE privacy ADD COLUMN host_events_head INTEGER NOT NULL DEFAULT 0;
                 UPDATE privacy SET
                     questions_head = {questions},
                     host_events_head = {host_events};
                 INSERT OR IGNORE INTO privacy
                     (id, generation, enabled, recorded_at_ms, questions_head, host_events_head)
                 VALUES (1, 0, 0, {now}, 0, 0);
                 UPDATE schema_version SET version = 6;
                 COMMIT;",
                now = kr_ipc::now_ms().get(),
            ))
            .map_err(|error| {
                let _ = self.connection.execute_batch("ROLLBACK;");
                faulted(&self.health, error)
            })?;
        Ok(())
    }

    /// Adds the record of the processes the session owns, seeded with the root shell the session's
    /// summary names.
    ///
    /// A journal written under version 6 recorded the root shell's identity in the session's
    /// summary and nothing below it. The seeded row says so: it names the root, holds no boot
    /// (the start value of a process read by an earlier build cannot be tied to a boot), and says
    /// that only the root shell was known. A control daemon reads it for the receipt and signals
    /// nothing on its strength.
    ///
    /// This serves a journal written under version 6. Remove it, with its entry in the ladder, once
    /// no supported upgrade starts from a version 6 journal.
    fn migrate_6_to_7(&self) -> Result<()> {
        let summary: Option<Vec<u8>> = if self.has_table("session")? {
            self.connection
                .query_row("SELECT summary FROM session LIMIT 1", [], |row| row.get(0))
                .optional()
                .map_err(|error| faulted(&self.health, error))?
        } else {
            None
        };
        let seeded = summary
            .and_then(|bytes| {
                kr_cbor::from_canonical_slice::<kr_protocol::session::SessionSummary>(
                    &bytes,
                    &kr_cbor::Limits::DEFAULT,
                )
                .ok()
            })
            .and_then(|summary| {
                summary
                    .root_process
                    .0
                    .map(|root| (summary.session_id, root))
            })
            .map(|(session_id, root)| {
                let record = crate::ownership::OwnedRecord {
                    boot: None,
                    root: root.clone(),
                    processes: vec![root],
                    cgroup: None,
                    boundary: "the session's root shell, as its summary recorded it".to_owned(),
                    limits: vec![
                        "this session's journal was written by a worker that recorded only its \
                         root shell"
                            .to_owned(),
                    ],
                    backends: Vec::new(),
                };
                (session_id, record)
            });
        let encoded = seeded
            .as_ref()
            .map(|(session_id, record)| {
                kr_cbor::to_canonical_vec(record)
                    .map(|bytes| (session_id.get().as_bytes().to_vec(), bytes))
            })
            .transpose()
            .map_err(|error| unavailable_detail_owned(error.to_string()))?;
        let result = (|| -> rusqlite::Result<()> {
            self.connection.execute_batch(
                "BEGIN IMMEDIATE;
                 CREATE TABLE IF NOT EXISTS owned_processes (
                     session_id BLOB PRIMARY KEY,
                     record     BLOB NOT NULL
                 );",
            )?;
            if let Some((session_id, bytes)) = &encoded {
                self.connection.execute(
                    "INSERT OR IGNORE INTO owned_processes (session_id, record) VALUES (?1, ?2)",
                    params![session_id, bytes],
                )?;
            }
            self.connection
                .execute_batch("UPDATE schema_version SET version = 7; COMMIT;")
        })();
        result.map_err(|error| {
            let _ = self.connection.execute_batch("ROLLBACK;");
            faulted(&self.health, error)
        })
    }

    /// Names the servers a session starts in the record of its processes.
    ///
    /// The record keeps its table: the servers are a member of what it holds, which a journal
    /// written before has none of and reads as none. The version rises so that a build that does
    /// not read the member refuses a journal that has it, rather than reading a record it would
    /// take for whole.
    ///
    /// This serves a journal written under version 7. Remove it, with its entry in the ladder,
    /// once no supported upgrade starts from a version 7 journal.
    fn migrate_7_to_8(&self) -> Result<()> {
        self.connection
            .execute_batch("BEGIN IMMEDIATE; UPDATE schema_version SET version = 8; COMMIT;")
            .map_err(|error| {
                let _ = self.connection.execute_batch("ROLLBACK;");
                faulted(&self.health, error)
            })
    }

    /// Returns the path of the database this journal is open on, if it is open on a file.
    #[must_use]
    pub fn path(&self) -> Option<std::path::PathBuf> {
        if let Some(file) = &self.launch_file {
            return Some(file.path.clone());
        }
        self.connection
            .path()
            .filter(|path| !path.is_empty())
            .map(std::path::PathBuf::from)
    }

    /// Records the processes the session owns, replacing the record before it.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the write fails.
    pub fn record_owned(
        &mut self,
        session_id: kr_protocol::ids::SessionId,
        record: &crate::ownership::OwnedRecord,
    ) -> Result<()> {
        write_owned(&self.connection, session_id, record)
            .map_err(|error| faulted(&self.health, error))
    }

    /// Reads the record of the processes the session owns, if the worker wrote one.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the read fails, and the store's own
    /// corruption error when the stored record cannot be decoded.
    pub fn read_owned(
        &self,
        session_id: kr_protocol::ids::SessionId,
    ) -> Result<Option<crate::ownership::OwnedRecord>> {
        let encoded: Option<Vec<u8>> = self
            .connection
            .query_row(
                "SELECT record FROM owned_processes WHERE session_id = ?1",
                params![session_id.get().as_bytes().as_slice()],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| faulted(&self.health, error))?;
        encoded
            .map(|bytes| {
                kr_cbor::from_canonical_slice(&bytes, &kr_cbor::Limits::DEFAULT)
                    .map_err(|_| self.corrupt("a stored record cannot be decoded"))
            })
            .transpose()
    }

    /// SQLite's token for the commits other connections have made to this journal's file: it
    /// changes when any other connection commits, and the same number twice means nothing was
    /// committed between the two readings. It is not a count, and it says nothing of this
    /// connection's own commits.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the read fails.
    pub fn data_version(&self) -> Result<i64> {
        self.connection
            .prepare_cached("PRAGMA data_version")
            .and_then(|mut statement| statement.query_row([], |row| row.get(0)))
            .map_err(|error| faulted(&self.health, error))
    }

    /// Whether this journal's file holds a table.
    fn has_table(&self, name: &str) -> Result<bool> {
        let present: i64 = self
            .connection
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                params![name],
                |row| row.get(0),
            )
            .map_err(|error| faulted(&self.health, error))?;
        Ok(present > 0)
    }

    /// Whether a table of this journal's file has a column. A table that is not there has none.
    fn has_column(&self, table: &str, column: &str) -> Result<bool> {
        column_present(&self.connection, table, column)
            .map_err(|error| faulted(&self.health, error))
    }

    /// Gives an older delivery record the generation column it does not have.
    ///
    /// `CREATE TABLE IF NOT EXISTS` leaves a table that is already there alone, so a journal an
    /// earlier build of this schema version wrote keeps its three-column `fence_delivery`. Nought
    /// is the conservative value for what it holds: it matches no controller generation this host
    /// accepts, so nothing an earlier build recorded is read as delivered to the daemon asking now,
    /// and the names stay until that daemon says it has them.
    ///
    /// This runs outside the ladder, every time the journal is opened, because the journal it
    /// serves is at the current version. Remove it once no supported upgrade starts from a journal
    /// that an earlier build wrote with the three-column table.
    fn add_delivery_generation(&self) -> Result<()> {
        let mut statement = self
            .connection
            .prepare("SELECT name FROM pragma_table_info('fence_delivery')")
            .map_err(|error| faulted(&self.health, error))?;
        let columns = statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|error| faulted(&self.health, error))?;
        let mut present = false;
        for column in columns {
            if column.map_err(|error| faulted(&self.health, error))? == "generation" {
                present = true;
            }
        }
        drop(statement);
        if present {
            return Ok(());
        }
        self.connection
            .execute_batch(
                "ALTER TABLE fence_delivery ADD COLUMN generation INTEGER NOT NULL DEFAULT 0;",
            )
            .map_err(|error| faulted(&self.health, error))?;
        Ok(())
    }

    /// Adds the column that records a receipt as a channel end, with the provenance the channel's
    /// answer reached the application by, to a journal an earlier build of this schema version
    /// wrote without it.
    ///
    /// Every receipt such a journal holds has none. Before the column existed, what a channel left
    /// unknown could not be told from the unknown outcome of any other transport, so each of those
    /// receipts keeps the hold it always had on a fresh request for its subject.
    ///
    /// This runs outside the ladder, every time the journal is opened, and raises no version: a
    /// build that reads the journal afterwards finds a column that may be null and does not mind
    /// it, which a version it refuses to read would not allow. Remove it once no supported upgrade
    /// starts from a journal written without the column.
    fn add_channel_provenance(&self) -> Result<()> {
        let mut statement = self
            .connection
            .prepare("SELECT name FROM pragma_table_info('receipts')")
            .map_err(|error| faulted(&self.health, error))?;
        let columns = statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|error| faulted(&self.health, error))?;
        let mut present = false;
        for column in columns {
            if column.map_err(|error| faulted(&self.health, error))? == "channel_provenance" {
                present = true;
            }
        }
        drop(statement);
        if present {
            return Ok(());
        }
        self.connection
            .execute_batch("ALTER TABLE receipts ADD COLUMN channel_provenance TEXT;")
            .map_err(|error| faulted(&self.health, error))?;
        Ok(())
    }

    /// Gives the host events the two columns that say where in the order of a boot each was
    /// decided, to a journal an earlier build of this schema version wrote without them.
    ///
    /// Every row such a journal holds has neither, and a row with neither is no evidence: it is
    /// never read as an early one. The question ledger adds the same two columns to its own feed
    /// when it opens (`add_production_evidence_columns`). The statement that creates the host
    /// events defines them, so a journal made fresh, or made by the explicit importer, has them.
    ///
    /// This runs outside the ladder, every time the journal is opened, and raises no version: a
    /// release that reads the journal afterwards names the columns it reads, so two more of them
    /// do not matter to it, which a version it refuses to read would not allow. Remove it once no
    /// supported upgrade starts from a journal written without the columns.
    fn add_production_evidence(&self) -> Result<()> {
        add_production_evidence_columns(&self.connection, "host_events")
            .map_err(|error| faulted(&self.health, error))
    }

    /// Brings a version 2 journal forward.
    ///
    /// Version 2 recorded the payload digest but not the subject digest, kept no observations, and
    /// wrote down nothing about the host's clocks.
    ///
    /// The subject digest is **derived** for every record whose retained intent can be decoded.
    /// Version 2 stored the complete mutation, so its subject is recoverable, and recovering it is
    /// what keeps section 23's rule working across an update: a record with no subject stands in
    /// nothing's way, so leaving the column empty would let a fresh identifier quietly take the
    /// place of an uncertain outcome admitted by the previous build. A record whose intent cannot
    /// be decoded keeps an empty subject, because there is nothing to derive one from, and that is
    /// recorded here rather than guessed at. An uncertain outcome with no subject holds back every
    /// request of its actor and its method; for a method whose envelope says which ask a request
    /// is, an envelope that can be read still decides, as the queries for one say.
    ///
    /// This migration goes when there can no longer be a version 2 journal to read, which is the
    /// first release.
    fn migrate_2_to_3(&self) -> Result<()> {
        self.connection
            .execute_batch(
                "BEGIN;
                 ALTER TABLE receipts ADD COLUMN subject_digest BLOB;
                 ALTER TABLE receipts ADD COLUMN created_boot BLOB;
                 ALTER TABLE receipts ADD COLUMN created_continuous_ms INTEGER;
                 CREATE INDEX IF NOT EXISTS receipts_subject
                     ON receipts (actor_id, subject_digest, state);
                 CREATE INDEX IF NOT EXISTS receipts_action ON receipts (action_id);
                 CREATE TABLE IF NOT EXISTS observations (
                     sequence          INTEGER PRIMARY KEY AUTOINCREMENT,
                     actor_id          TEXT    NOT NULL,
                     action_id         BLOB    NOT NULL,
                     provenance        TEXT    NOT NULL,
                     subject           TEXT    NOT NULL,
                     subject_revision  INTEGER,
                     source_cursor     INTEGER,
                     claimed_result    TEXT    NOT NULL,
                     observed_at_ms    INTEGER NOT NULL
                 );
                 CREATE INDEX IF NOT EXISTS observations_action
                     ON observations (actor_id, action_id, sequence);
                 CREATE TABLE IF NOT EXISTS host_time (
                     id    INTEGER PRIMARY KEY CHECK (id = 1),
                     state BLOB NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS fence_evidence (
                     revision  INTEGER NOT NULL,
                     position  INTEGER NOT NULL,
                     kind      TEXT    NOT NULL,
                     actor_id  TEXT    NOT NULL,
                     action_id BLOB    NOT NULL,
                     method    TEXT,
                     state     TEXT,
                     PRIMARY KEY (revision, position)
                 );
                 CREATE UNIQUE INDEX IF NOT EXISTS fence_evidence_named
                     ON fence_evidence (revision, kind, actor_id, action_id);
                 CREATE TABLE IF NOT EXISTS fence_state (
                     id             INTEGER PRIMARY KEY CHECK (id = 1),
                     since_sequence INTEGER NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS fence_delivery (
                     revision   INTEGER PRIMARY KEY,
                     named      INTEGER NOT NULL,
                     delivered  INTEGER NOT NULL,
                     generation INTEGER NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS fence_forgotten (
                     id              INTEGER PRIMARY KEY CHECK (id = 1),
                     before_revision INTEGER NOT NULL
                 );",
            )
            .map_err(|error| faulted(&self.health, error))?;
        let backfilled = self.backfill_subjects();
        let finish = match backfilled {
            Ok(()) => self
                .connection
                .execute_batch("UPDATE schema_version SET version = 3;\n COMMIT;")
                .map_err(|error| faulted(&self.health, error)),
            // The whole migration goes back rather than leaving a half-derived column behind a
            // version number that claims this build wrote it.
            Err(error) => {
                let _ = self.connection.execute_batch("ROLLBACK;");
                return Err(error);
            }
        };
        finish?;
        Ok(())
    }

    /// Derives the subject digest of every migrated record whose retained intent decodes.
    fn backfill_subjects(&self) -> Result<()> {
        let rows: Vec<(String, Vec<u8>, Vec<u8>)> = {
            let mut statement = self
                .connection
                .prepare(
                    "SELECT actor_id, action_id, intent FROM receipts WHERE intent IS NOT NULL",
                )
                .map_err(|error| faulted(&self.health, error))?;
            statement
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Vec<u8>>(1)?,
                        row.get::<_, Vec<u8>>(2)?,
                    ))
                })
                .map_err(|error| faulted(&self.health, error))?
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_err(|error| faulted(&self.health, error))?
        };
        for (actor_id, action_id, intent) in rows {
            // A record this build cannot read is left alone. An intent that decodes but whose
            // subject cannot be computed is the same case: neither is a reason to fail an update,
            // and neither is a reason to write a subject that does not describe the record.
            let Ok(mutation) = kr_cbor::from_canonical_slice::<
                kr_protocol::envelope::MutationRequest,
            >(&intent, &kr_cbor::Limits::DEFAULT) else {
                continue;
            };
            let Ok(subject) = kr_protocol::action::subject_digest(&mutation) else {
                continue;
            };
            self.connection
                .execute(
                    "UPDATE receipts SET subject_digest = ?3
                     WHERE actor_id = ?1 AND action_id = ?2",
                    params![actor_id, action_id, subject.as_bytes().as_slice()],
                )
                .map_err(|error| faulted(&self.health, error))?;
        }
        Ok(())
    }

    /// Records side effects that had no attachment to go to, in one transaction.
    ///
    /// Section 8 sends a side effect to exactly one destination: the attachment holding the input
    /// lease. When nothing holds it there is no destination, and the effect becomes a durable host
    /// event rather than something shown to whoever happens to be watching. What is kept is what
    /// the effect asked for and where in the stream it happened; a clipboard write's own content is
    /// deliberately not kept, because nothing has asked for it and a durable copy of it is a copy
    /// of somebody's data with no reader.
    ///
    /// The store commits once for all of them, so a holder that has stopped taking output, whose
    /// every later bell has nowhere to go, costs the read loop one commit for the output it reads
    /// and not one for each bell in it.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the write fails; none of them is recorded.
    pub fn record_host_events<'a>(
        &mut self,
        effects: impl IntoIterator<Item = &'a kr_term::sideeffect::SideEffect>,
        now_ms: TimestampMs,
    ) -> Result<()> {
        self.record_kept_host_events(
            effects
                .into_iter()
                .map(|effect| (effect, Kept::Undelivered)),
            now_ms,
        )
    }

    /// Records side effects that were not delivered, each with why, in one transaction.
    ///
    /// The same as [`Self::record_host_events`], for a batch whose effects were kept for different
    /// reasons: an effect with no destination, and one whose destination declined it, are told
    /// apart by their kind, and are kept in the order they were given.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the write fails; none of them is recorded.
    pub fn record_kept_host_events<'a>(
        &mut self,
        effects: impl IntoIterator<Item = (&'a kr_term::sideeffect::SideEffect, Kept)>,
        now_ms: TimestampMs,
    ) -> Result<()> {
        let mut effects = effects.into_iter().peekable();
        if effects.peek().is_none() {
            return Ok(());
        }
        let transaction = self
            .connection
            .transaction()
            .map_err(|error| faulted(&self.health, error))?;
        for (effect, kept) in effects {
            let (kind, detail) = describe_effect(&effect.kind, kept);
            transaction
                .execute(
                    "INSERT INTO host_events (kind, detail, output_cursor, recorded_at_ms)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![
                        kind,
                        detail,
                        i64::try_from(effect.at).unwrap_or(i64::MAX),
                        i64::try_from(now_ms.get()).unwrap_or(i64::MAX)
                    ],
                )
                .map_err(|error| faulted(&self.health, error))?;
        }
        #[cfg(feature = "testing")]
        self.host_event_stall.stand();
        crate::input_domain::assert_not_held("a journal commit");
        transaction
            .commit()
            .map_err(|error| faulted(&self.health, error))?;
        self.attention_changes.notify_waiters();
        Ok(())
    }

    /// Records one transition of a package's revocation state in this session, as a host event of
    /// its own kind: [`ADAPTER_REVOKED`] once for a binding on a release its repository revoked,
    /// with the warning a person reads, and [`ADAPTER_CLEARED`] once the session holds no binding
    /// on that package's revoked releases. The package is the detail's first line and the words
    /// the rest, so the transition and the package travel whether or not the words are served.
    ///
    /// The `stamp` is the one the decision of the transition took, which the caller kept with the
    /// notice until the journal took it, and never one read at the write. The same statement
    /// writes it to the row's two evidence columns, so both cells are filled or both stay NULL;
    /// `None` means no order clock was set where the transition was decided. `now_ms` is the
    /// moment of the write and is no part of the order.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the write fails.
    pub fn record_adapter_event(
        &mut self,
        plugin_id: &str,
        transition: kr_protocol::attention::AdapterTransition,
        text: &str,
        output_cursor: u64,
        now_ms: TimestampMs,
        stamp: Option<crate::production::OrderStamp>,
    ) -> Result<()> {
        let kind = match transition {
            kr_protocol::attention::AdapterTransition::Revoked => ADAPTER_REVOKED,
            kr_protocol::attention::AdapterTransition::Cleared => ADAPTER_CLEARED,
        };
        let (epoch, reading) = stamp_cells(stamp);
        self.connection
            .execute(
                "INSERT INTO host_events (kind, detail, output_cursor, recorded_at_ms,
                                          produced_boot_epoch, produced_boot_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    kind,
                    format!("{plugin_id}\n{text}"),
                    i64::try_from(output_cursor).unwrap_or(i64::MAX),
                    i64::try_from(now_ms.get()).unwrap_or(i64::MAX),
                    epoch,
                    reading
                ],
            )
            .map_err(|error| faulted(&self.health, error))?;
        #[cfg(feature = "testing")]
        self.event_write_stall.stand();
        self.attention_changes.notify_waiters();
        Ok(())
    }

    /// Records one piece of the session's own work, as a host event of the kind that names it:
    /// [`TURN_COMPLETED`] for an agent turn that ended and [`COMMAND_COMPLETED`] for a command that
    /// finished with a status other than nought. The turn or the status is the detail's first line
    /// and the fixed words the rest, so what happened travels whether or not the words are served.
    /// The command line is not kept: it is typed text, and the terminal's own content is not
    /// copied here.
    ///
    /// The event's sequence only grows, and a worker that starts again over this journal goes on
    /// from it. The attention store takes it as the version of a turn's result and as the identity
    /// of a command.
    ///
    /// The `stamp` is the one the decision of the notice took, which the caller kept with the
    /// notice until the journal took it, and never one read at the write. The same statement
    /// writes it to the row's two evidence columns, so both cells are filled or both stay NULL;
    /// `None` means no order clock was set where the notice was decided. `now_ms` is the moment of
    /// the write and is no part of the order.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the write fails.
    pub fn record_session_event(
        &mut self,
        notice: &kr_protocol::attention::SessionEventNotice,
        output_cursor: u64,
        now_ms: TimestampMs,
        stamp: Option<crate::production::OrderStamp>,
    ) -> Result<()> {
        let (kind, detail) = match notice {
            kr_protocol::attention::SessionEventNotice::TurnCompleted { turn_id } => (
                TURN_COMPLETED,
                format!("{turn_id}\nAn agent turn finished."),
            ),
            kr_protocol::attention::SessionEventNotice::CommandCompleted { exit_status } => (
                COMMAND_COMPLETED,
                format!(
                    "{status}\nA command exited with status {status}.",
                    status = exit_status.get()
                ),
            ),
            kr_protocol::attention::SessionEventNotice::AgentSignal(signal) => (
                AGENT_SIGNAL,
                format!(
                    "{}\nAn agent's record changed.",
                    serde_json::to_string(signal).map_err(|error| {
                        WorkerError::JournalUnavailable {
                            detail: error.to_string(),
                        }
                    })?
                ),
            ),
        };
        crate::input_domain::assert_not_held("a journal commit");
        let (epoch, reading) = stamp_cells(stamp);
        self.connection
            .execute(
                "INSERT INTO host_events (kind, detail, output_cursor, recorded_at_ms,
                                          produced_boot_epoch, produced_boot_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    kind,
                    detail,
                    i64::try_from(output_cursor).unwrap_or(i64::MAX),
                    i64::try_from(now_ms.get()).unwrap_or(i64::MAX),
                    epoch,
                    reading
                ],
            )
            .map_err(|error| faulted(&self.health, error))?;
        #[cfg(feature = "testing")]
        self.event_write_stall.stand();
        self.attention_changes.notify_waiters();
        Ok(())
    }

    /// Returns the host events this session recorded, oldest first.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the read fails.
    #[cfg(any(test, feature = "testing"))]
    pub fn host_events(&self) -> Result<Vec<HostEvent>> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT kind, detail, output_cursor, recorded_at_ms FROM host_events
                 ORDER BY sequence",
            )
            .map_err(|error| faulted(&self.health, error))?;
        let rows = statement
            .query_map([], |row| {
                Ok(HostEvent {
                    kind: row.get::<_, String>(0)?,
                    detail: row.get::<_, String>(1)?,
                    output_cursor: u64::try_from(row.get::<_, i64>(2)?).unwrap_or_default(),
                    recorded_at_ms: TimestampMs::new(
                        u64::try_from(row.get::<_, i64>(3)?).unwrap_or_default(),
                    ),
                })
            })
            .map_err(|error| faulted(&self.health, error))?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|error| faulted(&self.health, error))
    }

    /// Returns the signal woken after this journal commits a host event or a privacy transition.
    #[must_use]
    pub fn attention_changes(&self) -> std::sync::Arc<tokio::sync::Notify> {
        std::sync::Arc::clone(&self.attention_changes)
    }

    /// Returns the last host event's sequence, or nought when there is none.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the read fails.
    pub fn host_events_head(&self) -> Result<u64> {
        let head: i64 = self
            .connection
            .query_row(
                "SELECT COALESCE(MAX(sequence), 0) FROM host_events",
                [],
                |row| row.get(0),
            )
            .map_err(|error| faulted(&self.health, error))?;
        Ok(u64::try_from(head).unwrap_or_default())
    }

    /// Returns the host events after `after`, oldest first, at most `limit` of them, each with its
    /// sequence.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the read fails.
    pub fn host_events_after(&self, after: u64, limit: usize) -> Result<Vec<(u64, HostEvent)>> {
        self.host_event_rows(
            "SELECT sequence, kind, detail, output_cursor, recorded_at_ms FROM host_events
             WHERE sequence > ?1 ORDER BY sequence LIMIT ?2",
            params![
                i64::try_from(after).unwrap_or(i64::MAX),
                i64::try_from(limit).unwrap_or(i64::MAX)
            ],
        )
    }

    /// Returns one host event by its sequence, when the journal still holds it. A sequence above
    /// the largest one a row can have names no row, and is not the largest one's.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the read fails.
    pub fn host_event(&self, sequence: u64) -> Result<Option<HostEvent>> {
        let Ok(sequence) = i64::try_from(sequence) else {
            return Ok(None);
        };
        Ok(self
            .host_event_rows(
                "SELECT sequence, kind, detail, output_cursor, recorded_at_ms FROM host_events
                 WHERE sequence = ?1",
                params![sequence],
            )?
            .into_iter()
            .next()
            .map(|(_, event)| event))
    }

    /// Returns where in the order of a boot one host event was decided, when its row says.
    ///
    /// A row that holds neither column, or only one of them, or a cell that is not of the class
    /// the format keeps, or a journal that has no such column, has none. So has a sequence above the
    /// largest one a row can have.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the read fails.
    pub fn host_event_evidence(&self, sequence: u64) -> Result<Option<StoredEvidence>> {
        self.evidence_of("host_events", sequence)
    }

    /// Reads the two columns of the row of `table` that has `sequence`, and the evidence they hold.
    ///
    /// The check for the columns is for a closed journal that an earlier build wrote: the archive
    /// does not bring a closed journal of this version forward, so one made before the columns
    /// existed keeps none for as long as it is retained. Remove the check once no such journal can
    /// be read.
    ///
    /// Only a blob is an epoch and only an integer is a reading. A cell of another class, such as
    /// an epoch that is text or a reading that is a real, is no evidence, as an empty cell is: the
    /// row's other words are still served, and one stray row neither fails the page that holds it
    /// nor marks the journal as faulted.
    fn evidence_of(&self, table: &str, sequence: u64) -> Result<Option<StoredEvidence>> {
        // A sequence above the largest integer is no row's, and is not the largest one's.
        let Ok(sequence) = i64::try_from(sequence) else {
            return Ok(None);
        };
        if !self.has_column(table, "produced_boot_epoch")?
            || !self.has_column(table, "produced_boot_ms")?
        {
            return Ok(None);
        }
        let columns = self
            .connection
            .query_row(
                &format!(
                    "SELECT produced_boot_epoch, produced_boot_ms FROM {table}
                     WHERE sequence = ?1"
                ),
                params![sequence],
                |row| {
                    let epoch = match row.get_ref(0)? {
                        rusqlite::types::ValueRef::Blob(bytes) => Some(bytes.to_vec()),
                        _ => None,
                    };
                    let ms = match row.get_ref(1)? {
                        rusqlite::types::ValueRef::Integer(value) => Some(value),
                        _ => None,
                    };
                    Ok((epoch, ms))
                },
            )
            .optional()
            .map_err(|error| faulted(&self.health, error))?;
        Ok(columns.and_then(|(epoch, ms)| StoredEvidence::from_columns(epoch, ms)))
    }

    fn host_event_rows(
        &self,
        query: &str,
        bound: impl rusqlite::Params,
    ) -> Result<Vec<(u64, HostEvent)>> {
        let mut statement = self
            .connection
            .prepare(query)
            .map_err(|error| faulted(&self.health, error))?;
        let rows = statement
            .query_map(bound, |row| {
                Ok((
                    u64::try_from(row.get::<_, i64>(0)?).unwrap_or_default(),
                    HostEvent {
                        kind: row.get::<_, String>(1)?,
                        detail: row.get::<_, String>(2)?,
                        output_cursor: u64::try_from(row.get::<_, i64>(3)?).unwrap_or_default(),
                        recorded_at_ms: TimestampMs::new(
                            u64::try_from(row.get::<_, i64>(4)?).unwrap_or_default(),
                        ),
                    },
                ))
            })
            .map_err(|error| faulted(&self.health, error))?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|error| faulted(&self.health, error))
    }

    /// Returns the question ledger's last transition, or nought when there is none.
    ///
    /// The ledger is the question service's, kept in this same file; a file without it has
    /// recorded no transition.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the read fails.
    pub fn question_events_head(&self) -> Result<u64> {
        if !self.has_table("question_events")? {
            return Ok(0);
        }
        let head: i64 = self
            .connection
            .query_row(
                "SELECT COALESCE(MAX(sequence), 0) FROM question_events",
                [],
                |row| row.get(0),
            )
            .map_err(|error| faulted(&self.health, error))?;
        Ok(u64::try_from(head).unwrap_or_default())
    }

    /// Returns the question transitions after `after`, oldest first, at most `limit` of them,
    /// each with its sequence.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the read fails or a record cannot be
    /// decoded.
    pub fn question_events_after(
        &self,
        after: u64,
        limit: usize,
    ) -> Result<Vec<(u64, kr_protocol::question::QuestionEvent)>> {
        if !self.has_table("question_events")? {
            return Ok(Vec::new());
        }
        self.question_event_rows(
            "SELECT sequence, record FROM question_events
             WHERE sequence > ?1 ORDER BY sequence LIMIT ?2",
            params![
                i64::try_from(after).unwrap_or(i64::MAX),
                i64::try_from(limit).unwrap_or(i64::MAX)
            ],
        )
    }

    /// Returns the broker ledger's last transition, or nought when it has recorded none.
    ///
    /// The ledger is the broker's, kept in this same file; a file without it has recorded no
    /// transition. It is the head of the approvals the attention store reads, whatever kind of
    /// resource each transition is about, so that the numbering the store follows has no hole.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the read fails.
    pub fn broker_approvals_head(&self) -> Result<u64> {
        if !self.has_table("broker_events")? {
            return Ok(0);
        }
        let head: i64 = self
            .connection
            .query_row(
                "SELECT COALESCE(MAX(sequence), 0) FROM broker_events",
                [],
                |row| row.get(0),
            )
            .map_err(|error| faulted(&self.health, error))?;
        Ok(u64::try_from(head).unwrap_or_default())
    }

    /// Returns the broker's transitions after `after`, oldest first, at most `limit` of them, as
    /// the attention store reads them.
    ///
    /// A resource is an approval from the transition that interpreted it, which is the only one
    /// that raises attention; every transition of it from then on is marked as one of an
    /// approval, so that its end is told, and every other transition carries only its place in
    /// the numbering. No text is read, and nothing of the resource is decoded.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the read fails or a record cannot be read.
    pub fn broker_approvals_after(
        &self,
        after: u64,
        limit: usize,
    ) -> Result<Vec<kr_protocol::attention::AttentionApprovalRecord>> {
        if !self.has_table("broker_events")? {
            return Ok(Vec::new());
        }
        let mut statement = self
            .connection
            .prepare(
                "SELECT event.sequence, event.state, event.resource_id, event.recorded_at_ms,
                        event.cause = ?3,
                        EXISTS (SELECT 1 FROM broker_events AS earlier
                                WHERE earlier.resource_id = event.resource_id
                                  AND earlier.sequence <= event.sequence
                                  AND earlier.cause = ?3)
                 FROM broker_events AS event
                 WHERE event.sequence > ?1 ORDER BY event.sequence LIMIT ?2",
            )
            .map_err(|error| faulted(&self.health, error))?;
        let rows = statement
            .query_map(
                params![
                    i64::try_from(after).unwrap_or(i64::MAX),
                    i64::try_from(limit).unwrap_or(i64::MAX),
                    crate::broker::ledger::TransitionCause::Interpreted.as_str(),
                ],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Vec<u8>>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, bool>(4)?,
                        row.get::<_, bool>(5)?,
                    ))
                },
            )
            .map_err(|error| faulted(&self.health, error))?;
        let unreadable =
            || unavailable_detail_owned("a broker transition could not be read".to_owned());
        let mut records = Vec::new();
        for row in rows {
            let (sequence, state, resource, recorded_at_ms, interpreted, approval) =
                row.map_err(|error| faulted(&self.health, error))?;
            let state = kr_protocol::gateway::PendingState::ALL
                .iter()
                .copied()
                .find(|candidate| candidate.as_str() == state)
                .ok_or_else(unreadable)?;
            let resource_id = kr_protocol::ids::PendingResourceId::new(Uuid::from_bytes(
                <[u8; 16]>::try_from(resource.as_slice()).map_err(|_| unreadable())?,
            ));
            records.push(kr_protocol::attention::AttentionApprovalRecord {
                sequence: U64::new(u64::try_from(sequence).unwrap_or_default()),
                resource_id,
                state,
                approval,
                interpreted,
                recorded_at_ms: TimestampMs::new(u64::try_from(recorded_at_ms).unwrap_or_default()),
            });
        }
        Ok(records)
    }

    /// Returns one question transition by its sequence, when the ledger still holds it. A sequence
    /// above the largest one a row can have names no transition, and is not the largest one's.
    ///
    /// # Errors
    ///
    /// As [`Self::question_events_after`].
    pub fn question_event(
        &self,
        sequence: u64,
    ) -> Result<Option<kr_protocol::question::QuestionEvent>> {
        if !self.has_table("question_events")? {
            return Ok(None);
        }
        let Ok(sequence) = i64::try_from(sequence) else {
            return Ok(None);
        };
        Ok(self
            .question_event_rows(
                "SELECT sequence, record FROM question_events WHERE sequence = ?1",
                params![sequence],
            )?
            .into_iter()
            .next()
            .map(|(_, event)| event))
    }

    /// Returns where in the order of a boot one question transition was decided, when its row
    /// says.
    ///
    /// The ledger is the question service's, kept in this same file: a file without its feed, or a
    /// feed a ledger of an earlier release made, holds no evidence for any row, and neither does a
    /// row that holds one column of the two, or a cell that is not of the class the format keeps
    /// (the reader is silent about it, as the host events' is), or a sequence above the largest
    /// one a row can have.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the read fails.
    pub fn question_event_evidence(&self, sequence: u64) -> Result<Option<StoredEvidence>> {
        self.evidence_of("question_events", sequence)
    }

    fn question_event_rows(
        &self,
        query: &str,
        bound: impl rusqlite::Params,
    ) -> Result<Vec<(u64, kr_protocol::question::QuestionEvent)>> {
        let mut statement = self
            .connection
            .prepare(query)
            .map_err(|error| faulted(&self.health, error))?;
        let rows = statement
            .query_map(bound, |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?))
            })
            .map_err(|error| faulted(&self.health, error))?;
        let mut events = Vec::new();
        for row in rows {
            let (sequence, record) = row.map_err(|error| faulted(&self.health, error))?;
            let event = kr_cbor::from_canonical_slice(&record, &kr_cbor::Limits::DEFAULT).map_err(
                |error| {
                    unavailable_detail_owned(format!(
                        "a question transition could not be read: {error}"
                    ))
                },
            )?;
            events.push((u64::try_from(sequence).unwrap_or_default(), event));
        }
        Ok(events)
    }

    /// Commits an intent, or returns the retained receipt for an exact duplicate.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::IdConflict`] when the identifier was used with a different payload,
    /// and [`WorkerError::JournalUnavailable`] when the write fails.
    pub fn accept(&mut self, submission: &Submission) -> Result<Admission> {
        if let Some(existing) = self.read(submission.actor_id.clone(), submission.action_id)? {
            if existing.payload_digest != submission.payload_digest {
                return Err(WorkerError::IdConflict {
                    action: submission.action_id.to_string(),
                });
            }
            // An exact retry returns the receipt as it stands, keeping its original deadline.
            let sequence = self.acceptance_sequence(&submission.actor_id, submission.action_id)?;
            return Ok(Admission {
                receipt: existing,
                deduplicated: true,
                sequence,
            });
        }
        let receipt = Receipt {
            action_id: submission.action_id,
            actor_id: submission.actor_id.clone(),
            method: submission.method.clone(),
            method_version: submission.method_version,
            revision: U64::new(1),
            state: ReceiptState::Accepted,
            reason: Nullable::null(),
            payload_digest: submission.payload_digest,
            accepted_deadline_ms: Nullable(submission.accepted_deadline_ms),
            error: Nullable::null(),
            error_withheld: false,
            updated_at_ms: submission.now_ms,
        };
        let transaction = self
            .connection
            .transaction()
            .map_err(|error| faulted(&self.health, error))?;
        transaction
            .execute(
                "INSERT INTO receipts (actor_id, action_id, method, method_version, revision,
                     state, reason, payload_digest, subject_digest, intent, accepted_deadline_ms,
                     created_boot, created_continuous_ms, error_code, error_message,
                     created_at_ms, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, ?7, ?8, ?9, ?10, ?11, ?12, NULL, NULL,
                     ?13, ?13)",
                params![
                    receipt.actor_id.as_str(),
                    receipt.action_id.get().as_bytes().as_slice(),
                    receipt.method.as_str(),
                    i64::from(method_version_number(receipt.method_version)),
                    1_i64,
                    ReceiptState::Accepted.as_str(),
                    receipt.payload_digest.as_bytes().as_slice(),
                    submission.subject_digest.as_bytes().as_slice(),
                    submission.intent.as_slice(),
                    submission
                        .accepted_deadline_ms
                        .map(|deadline| i64::try_from(deadline.get()).unwrap_or(i64::MAX)),
                    self.boot.clone(),
                    i64::try_from(kr_ipc::clock::boot_elapsed_ms()).unwrap_or(i64::MAX),
                    i64::try_from(submission.now_ms.get()).unwrap_or(i64::MAX),
                ],
            )
            .map_err(|error| faulted(&self.health, error))?;
        let sequence = append_event(&self.health, &transaction, &receipt)?;
        crate::input_domain::assert_not_held("a journal commit");
        transaction
            .commit()
            .map_err(|error| faulted(&self.health, error))?;
        self.health.note_durable_through(sequence);
        Ok(Admission {
            receipt,
            deduplicated: false,
            sequence,
        })
    }

    /// Returns the sequence of the event that recorded the acceptance of a receipt: the first event
    /// of its identity, which is the one `accept` allocated. It is `0` when the receipt has no event
    /// history (a journal an earlier build wrote has rows and none), and `0` is not a sequence the
    /// journal allocates.
    ///
    /// A receipt's events go with the receipt, so after retention removed one and another request
    /// took its identity, this is the new acceptance's sequence and not the old one's.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the read fails.
    pub fn acceptance_sequence(&self, actor_id: &ActorId, action_id: ActionId) -> Result<u64> {
        let sequence: i64 = self
            .connection
            .query_row(
                "SELECT COALESCE(MIN(sequence), 0) FROM receipt_events
                 WHERE actor_id = ?1 AND action_id = ?2",
                params![actor_id.as_str(), action_id.get().as_bytes().as_slice()],
                |row| row.get(0),
            )
            .map_err(|error| faulted(&self.health, error))?;
        Ok(u64::try_from(sequence).unwrap_or(0))
    }

    /// Rejects an action that was accepted and will not be dispatched, when its receipt is still
    /// the one that the acceptance at `accepted_at` made, and says whether it did.
    ///
    /// A receipt that has moved on is left as it is, and so is one that another acceptance made
    /// under the same identity after retention removed the first: only the sequence of the
    /// acceptance tells those apart, because every new receipt starts at revision 1.
    ///
    /// # Errors
    ///
    /// Returns an error when the read or the write fails.
    pub fn reject_if_accepted_at(
        &mut self,
        actor_id: ActorId,
        action_id: ActionId,
        accepted_at: u64,
        reason: RejectionReason,
        error: Option<ProtocolError>,
        now_ms: TimestampMs,
    ) -> Result<bool> {
        let accepted = self
            .read(actor_id.clone(), action_id)?
            .is_some_and(|receipt| receipt.state == ReceiptState::Accepted);
        if !accepted || self.acceptance_sequence(&actor_id, action_id)? != accepted_at {
            return Ok(false);
        }
        self.reject(actor_id, action_id, reason, error, now_ms)?;
        Ok(true)
    }

    /// Reads the recoverable intent an action was accepted with.
    ///
    /// A settled receipt has no visible content until privacy is verifiably off.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the read fails.
    #[cfg(any(test, feature = "testing"))]
    pub fn read_intent(&self, actor_id: &ActorId, action_id: ActionId) -> Result<Option<Vec<u8>>> {
        // Two absences, one answer: there is no such receipt, or it is one an earlier schema wrote
        // without recording what the action was. Neither is a failure to read the journal.
        Ok(self
            .connection
            .query_row(
                &format!(
                    "SELECT intent FROM receipts
                     WHERE actor_id = ?1 AND action_id = ?2
                       AND NOT (state IN ({}) AND {})",
                    state_list(&CONTENT_WITHHELD_STATES),
                    self.withheld_now()
                ),
                params![actor_id.as_str(), action_id.get().as_bytes().as_slice()],
                |row| row.get::<_, Option<Vec<u8>>>(0),
            )
            .optional()
            .map_err(|error| faulted(&self.health, error))?
            .flatten())
    }

    /// Cancels an intent that has not been dispatched.
    ///
    /// After a dispatch marker there is nothing to cancel here: the effect may already have
    /// happened, and section 9 makes cancelling it a separate upstream action with its own
    /// receipt. This refuses that case rather than pretending to undo it.
    ///
    /// # Errors
    ///
    /// Returns an error when there is no such receipt, or it already carries a dispatch marker.
    pub fn cancel(
        &mut self,
        actor_id: ActorId,
        action_id: ActionId,
        now_ms: TimestampMs,
    ) -> Result<Receipt> {
        let receipt = self
            .read(actor_id.clone(), action_id)?
            .ok_or_else(|| WorkerError::InvalidArgument(format!("no receipt for {action_id}")))?;
        if receipt.state.has_dispatch_marker() {
            return Err(WorkerError::InvalidArgument(format!(
                "action {action_id} is already {} and cannot be cancelled here",
                receipt.state
            )));
        }
        self.advance(
            actor_id,
            action_id,
            ReceiptState::Rejected,
            Some(RejectionReason::Cancelled),
            None,
            now_ms,
        )
    }

    /// Commits the result, the receipt revision and the event record in one transaction.
    ///
    /// The three describe one thing. Writing them separately is what lets a crash leave a receipt
    /// that says `applied` beside a result nobody can read, or an outcome nothing was notified of.
    ///
    /// Privacy mode is decided in the same transaction, from the privacy record this store holds:
    /// where it says privacy mode is on, the receipt settles without its result and without the
    /// intent envelope, so no committed state holds content the mode withholds.
    ///
    /// # Errors
    ///
    /// Returns an error when the transition is not permitted or the write fails.
    pub fn settle(
        &mut self,
        actor_id: ActorId,
        action_id: ActionId,
        state: ReceiptState,
        result: Option<&[u8]>,
        error: Option<ProtocolError>,
        now_ms: TimestampMs,
    ) -> Result<Receipt> {
        self.settle_marked(actor_id, action_id, state, result, error, None, now_ms)
    }

    /// Settles an operation a channel carried as `unknown`, and records that this is where the
    /// operation ended for good, with the provenance it reached the application by.
    ///
    /// A channel confirms nothing and says nothing later, so nothing will ever change what this
    /// receipt says. The mark is what tells it from the `unknown` of any other transport, which a
    /// later receipt can still settle: a fresh request for the same subject is not held back by it
    /// ([`Self::uncertain_for_subject`]), and every other unknown receipt holds as it always did.
    /// The provenance is written in the same transaction, because an action records how it reached
    /// the application whatever became of it (the test-only `Self::channel_end_provenance`).
    ///
    /// # Errors
    ///
    /// Returns an error when the transition is not permitted or the write fails.
    pub fn settle_channel_end(
        &mut self,
        actor_id: ActorId,
        action_id: ActionId,
        error: ProtocolError,
        provenance: ActionProvenance,
        now_ms: TimestampMs,
    ) -> Result<Receipt> {
        self.settle_marked(
            actor_id,
            action_id,
            ReceiptState::Unknown,
            None,
            Some(error),
            Some(provenance),
            now_ms,
        )
    }

    /// Returns the provenance a channel's answer was recorded with, when the receipt ended as a
    /// channel end, and `None` for every other receipt.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the read fails or the stored provenance is
    /// not one this build writes.
    #[cfg(any(test, feature = "testing"))]
    pub fn channel_end_provenance(
        &self,
        actor_id: &ActorId,
        action_id: ActionId,
    ) -> Result<Option<ActionProvenance>> {
        let stored: Option<Option<String>> = self
            .connection
            .query_row(
                "SELECT channel_provenance FROM receipts WHERE actor_id = ?1 AND action_id = ?2",
                params![actor_id.as_str(), action_id.get().as_bytes().as_slice()],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| faulted(&self.health, error))?;
        stored
            .flatten()
            .map(|text| {
                ActionProvenance::ALL
                    .iter()
                    .copied()
                    .find(|provenance| provenance.as_str() == text)
                    .ok_or_else(|| {
                        self.corrupt("a stored action provenance is not one this build writes")
                    })
            })
            .transpose()
    }

    #[allow(clippy::too_many_arguments)]
    fn settle_marked(
        &mut self,
        actor_id: ActorId,
        action_id: ActionId,
        state: ReceiptState,
        result: Option<&[u8]>,
        error: Option<ProtocolError>,
        channel_provenance: Option<ActionProvenance>,
        now_ms: TimestampMs,
    ) -> Result<Receipt> {
        let mut receipt = self
            .read(actor_id.clone(), action_id)?
            .ok_or_else(|| WorkerError::InvalidArgument(format!("no receipt for {action_id}")))?;
        let was_dispatching = receipt.state == ReceiptState::Dispatching;
        let revision = U64::new(receipt.revision.get() + 1);
        receipt.advance(state, revision, None).map_err(|error| {
            WorkerError::InvalidArgument(format!("receipt transition refused: {error}"))
        })?;
        receipt.error = Nullable(error);
        receipt.updated_at_ms = now_ms;

        let transaction = self
            .connection
            .transaction()
            .map_err(|error| faulted(&self.health, error))?;
        transaction
            .execute(
                "UPDATE receipts SET revision = ?3, state = ?4, reason = ?5, error_code = ?6,
                     error_message = ?7, updated_at_ms = ?8,
                     channel_provenance = CASE WHEN ?10 THEN COALESCE(?9, channel_provenance)
                                               ELSE NULL END
                 WHERE actor_id = ?1 AND action_id = ?2",
                params![
                    receipt.actor_id.as_str(),
                    receipt.action_id.get().as_bytes().as_slice(),
                    i64::try_from(receipt.revision.get()).unwrap_or(i64::MAX),
                    receipt.state.as_str(),
                    receipt.reason.as_ref().map(|reason| reason.as_str()),
                    receipt
                        .error
                        .as_ref()
                        .map(|error| error.code.as_str().to_owned()),
                    receipt.error.as_ref().map(|error| error.message.clone()),
                    i64::try_from(receipt.updated_at_ms.get()).unwrap_or(i64::MAX),
                    channel_provenance.map(ActionProvenance::as_str),
                    // The mark of an operation still at its dispatch marker says where it ends
                    // unknown for good, so one that ends any other way has no such end to mark.
                    // A receipt that already ended unknown keeps the provenance it went by when
                    // a later word settles it.
                    !was_dispatching || receipt.state == ReceiptState::Unknown,
                ],
            )
            .map_err(|error| faulted(&self.health, error))?;
        // Read once the write lock is held, so the record is the one this settlement commits
        // against. The session also fences settlements while the record is unresolved.
        if withholds_content(
            &self.health,
            &transaction,
            self.content_fenced,
            receipt.state,
        )? {
            withhold_content(&self.health, &transaction, &receipt)?;
        } else if let Some(result) = result {
            transaction
                .execute(
                    "INSERT INTO results (actor_id, action_id, result) VALUES (?1, ?2, ?3)
                     ON CONFLICT (actor_id, action_id) DO UPDATE SET result = excluded.result",
                    params![
                        receipt.actor_id.as_str(),
                        receipt.action_id.get().as_bytes().as_slice(),
                        result
                    ],
                )
                .map_err(|error| faulted(&self.health, error))?;
        }
        let sequence = append_event_at(&self.health, &transaction, &receipt, now_ms)?;
        crate::input_domain::assert_not_held("a journal commit");
        transaction
            .commit()
            .map_err(|error| faulted(&self.health, error))?;
        self.health.note_durable_through(sequence);
        #[cfg(feature = "testing")]
        self.settlement_stall.stand();
        Ok(receipt)
    }

    /// Returns the receipt revisions recorded after a sequence number.
    ///
    /// This is the transactional record every state change leaves behind, so a reader that
    /// reconnects learns what happened to an action while it was away instead of inferring it.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the read fails.
    #[cfg(any(test, feature = "testing"))]
    pub fn events_after(&self, sequence: u64, limit: u64) -> Result<Vec<ReceiptEvent>> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT sequence, actor_id, action_id, revision, state, recorded_at_ms
                 FROM receipt_events WHERE sequence > ?1 ORDER BY sequence LIMIT ?2",
            )
            .map_err(|error| faulted(&self.health, error))?;
        let rows = statement
            .query_map(
                params![
                    i64::try_from(sequence).unwrap_or(i64::MAX),
                    i64::try_from(limit).unwrap_or(i64::MAX)
                ],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Vec<u8>>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, i64>(5)?,
                    ))
                },
            )
            .map_err(|error| faulted(&self.health, error))?;
        let mut events = Vec::new();
        for row in rows {
            let (sequence, actor, action, revision, state, recorded) =
                row.map_err(|error| faulted(&self.health, error))?;
            let action = <[u8; 16]>::try_from(action.as_slice())
                .map_err(|_| unavailable_detail("a stored action identifier is not 16 bytes"))?;
            events.push(ReceiptEvent {
                sequence: u64::try_from(sequence).unwrap_or(0),
                actor_id: ActorId::new(actor)
                    .map_err(|_| unavailable_detail("a stored actor is not valid"))?,
                action_id: ActionId::new(Uuid::from_bytes(action)),
                revision: U64::new(u64::try_from(revision).unwrap_or(0)),
                state: parse_state(&state)?,
                recorded_at_ms: TimestampMs::new(u64::try_from(recorded).unwrap_or(0)),
            });
        }
        Ok(events)
    }
}

fn write_state(
    health: &crate::persistence::fault::JournalHealth,
    transaction: &rusqlite::Transaction<'_>,
    receipt: &Receipt,
) -> Result<()> {
    transaction
        .execute(
            "UPDATE receipts SET revision = ?3, state = ?4, reason = ?5, error_code = ?6,
                 error_message = ?7, updated_at_ms = ?8
             WHERE actor_id = ?1 AND action_id = ?2",
            params![
                receipt.actor_id.as_str(),
                receipt.action_id.get().as_bytes().as_slice(),
                i64::try_from(receipt.revision.get()).unwrap_or(i64::MAX),
                receipt.state.as_str(),
                receipt.reason.as_ref().map(|reason| reason.as_str()),
                receipt
                    .error
                    .as_ref()
                    .map(|error| error.code.as_str().to_owned()),
                receipt.error.as_ref().map(|error| error.message.clone()),
                i64::try_from(receipt.updated_at_ms.get()).unwrap_or(i64::MAX),
            ],
        )
        .map_err(|error| faulted(health, error))?;
    Ok(())
}

/// Writes what a transition changed beside the receipt's error, which it leaves as it is stored.
fn write_state_keeping_the_error(
    health: &crate::persistence::fault::JournalHealth,
    transaction: &rusqlite::Transaction<'_>,
    receipt: &Receipt,
) -> Result<()> {
    transaction
        .execute(
            "UPDATE receipts SET revision = ?3, state = ?4, reason = ?5, updated_at_ms = ?6
             WHERE actor_id = ?1 AND action_id = ?2",
            params![
                receipt.actor_id.as_str(),
                receipt.action_id.get().as_bytes().as_slice(),
                i64::try_from(receipt.revision.get()).unwrap_or(i64::MAX),
                receipt.state.as_str(),
                receipt.reason.as_ref().map(|reason| reason.as_str()),
                i64::try_from(receipt.updated_at_ms.get()).unwrap_or(i64::MAX),
            ],
        )
        .map_err(|error| faulted(health, error))?;
    Ok(())
}

fn append_event(
    health: &crate::persistence::fault::JournalHealth,
    transaction: &rusqlite::Transaction<'_>,
    receipt: &Receipt,
) -> Result<u64> {
    append_event_at(health, transaction, receipt, receipt.updated_at_ms)
}

/// Writes the transition's event record and its outbox row, inside the caller's transaction.
///
/// Section 24 asks an authoritative producer to commit the state transition and a small event
/// record in **the same local transaction**, and this is that record. The two rows go together
/// because they answer different readers - a subscriber pages `receipt_events` by sequence, and a
/// consumer with a cursor of its own takes the outbox - and because a crash between them would
/// leave a consumer that never hears about a state this host is already serving.
fn append_event_at(
    health: &crate::persistence::fault::JournalHealth,
    transaction: &rusqlite::Transaction<'_>,
    receipt: &Receipt,
    recorded_at_ms: TimestampMs,
) -> Result<u64> {
    transaction
        .execute(
            "INSERT INTO receipt_events (actor_id, action_id, revision, state, recorded_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                receipt.actor_id.as_str(),
                receipt.action_id.get().as_bytes().as_slice(),
                i64::try_from(receipt.revision.get()).unwrap_or(i64::MAX),
                receipt.state.as_str(),
                i64::try_from(recorded_at_ms.get()).unwrap_or(i64::MAX),
            ],
        )
        .map_err(|error| faulted(health, error))?;
    // The event's own sequence is what a recovery gap is measured from. It is *returned* rather
    // than published: this transaction can still fail, and a mark taken from a write that rolled
    // back would put the gap's start after the last sequence this host really wrote.
    let sequence = u64::try_from(transaction.last_insert_rowid()).unwrap_or(0);
    transaction
        .execute(
            "INSERT INTO outbox (
                 event_id, stream, source, actor_id, action_id, subject_revision,
                 causal_root, causal_parent, content, detail, recorded_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, NULL, ?7, ?8, ?9)",
            params![
                kr_ipc::new_uuid().as_bytes().as_slice(),
                kr_protocol::recovery::EventStream::Receipts.as_str(),
                crate::persistence::outbox::Subsystem::Receipts.as_str(),
                receipt.actor_id.as_str(),
                receipt.action_id.get().as_bytes().as_slice(),
                i64::try_from(receipt.revision.get()).unwrap_or(i64::MAX),
                "metadata",
                receipt.state.as_str(),
                i64::try_from(recorded_at_ms.get()).unwrap_or(i64::MAX),
            ],
        )
        .map_err(|error| faulted(health, error))?;
    Ok(sequence)
}

/// The receipt states whose content privacy mode withholds: the receipts that will never be
/// dispatched again.
///
/// [`Journal::redact_settled_content`] says why `unknown` is among them and why a receipt still
/// `accepted` or `dispatching` is not.
const CONTENT_WITHHELD_STATES: [ReceiptState; 4] = [
    ReceiptState::Applied,
    ReceiptState::Refused,
    ReceiptState::Rejected,
    ReceiptState::Unknown,
];

/// Receipt states as the list a SQL `IN` takes.
///
/// The same states govern removal of settled content and access to intent envelopes.
fn state_list(states: &[ReceiptState]) -> String {
    states
        .iter()
        .map(|state| format!("'{}'", state.as_str()))
        .collect::<Vec<_>>()
        .join(", ")
}

// An absent or damaged record permits neither disclosure nor deletion of
// previously retained content. The migration from version 5 supplies the
// initial off record for stores that predate mandatory privacy records.
const RECEIPT_PRIVACY: &str = "SELECT enabled FROM privacy WHERE id = 1
    AND typeof(enabled) = 'integer' AND enabled IN (0, 1)
    AND typeof(generation) = 'integer' AND generation >= enabled
    AND typeof(recorded_at_ms) = 'integer' AND recorded_at_ms >= 0
    AND typeof(questions_head) = 'integer' AND questions_head >= 0
    AND typeof(host_events_head) = 'integer' AND host_events_head >= 0";

fn receipt_privacy(
    health: &crate::persistence::fault::JournalHealth,
    transaction: &rusqlite::Transaction<'_>,
) -> Result<Option<bool>> {
    transaction
        .query_row(RECEIPT_PRIVACY, [], |row| row.get(0))
        .optional()
        .map_err(|error| faulted(health, error))
}

/// Whether a receipt that reaches `state` in this transaction is committed without its content.
///
/// The session can withhold content while it verifies a disputed record. Otherwise use
/// the privacy record the transaction commits against.
fn withholds_content(
    health: &crate::persistence::fault::JournalHealth,
    transaction: &rusqlite::Transaction<'_>,
    content_fenced: bool,
    state: ReceiptState,
) -> Result<bool> {
    Ok(CONTENT_WITHHELD_STATES.contains(&state)
        && (content_fenced || receipt_privacy(health, transaction)? != Some(false)))
}

/// Removes the content one receipt carries, keeping its metadata.
fn withhold_content(
    health: &crate::persistence::fault::JournalHealth,
    transaction: &rusqlite::Transaction<'_>,
    receipt: &Receipt,
) -> Result<()> {
    transaction
        .execute(
            "DELETE FROM results WHERE actor_id = ?1 AND action_id = ?2",
            params![
                receipt.actor_id.as_str(),
                receipt.action_id.get().as_bytes().as_slice()
            ],
        )
        .map_err(|error| faulted(health, error))?;
    transaction
        .execute(
            "UPDATE receipts SET intent = NULL
             WHERE actor_id = ?1 AND action_id = ?2 AND intent IS NOT NULL",
            params![
                receipt.actor_id.as_str(),
                receipt.action_id.get().as_bytes().as_slice()
            ],
        )
        .map_err(|error| faulted(health, error))?;
    Ok(())
}

/// Removes the content of every receipt that has settled, keeping the metadata, and returns how
/// many records lost content.
fn withhold_settled_content(
    health: &crate::persistence::fault::JournalHealth,
    transaction: &rusqlite::Transaction<'_>,
) -> Result<u64> {
    let settled = state_list(&CONTENT_WITHHELD_STATES);
    let results = transaction
        .execute(
            &format!(
                "DELETE FROM results WHERE (actor_id, action_id) IN
                 (SELECT actor_id, action_id FROM receipts WHERE state IN ({settled}))"
            ),
            [],
        )
        .map_err(|error| faulted(health, error))?;
    let intents = transaction
        .execute(
            &format!(
                "UPDATE receipts SET intent = NULL
                 WHERE intent IS NOT NULL AND state IN ({settled})"
            ),
            [],
        )
        .map_err(|error| faulted(health, error))?;
    Ok(results as u64 + intents as u64)
}

impl Journal {
    /// Commits the dispatch marker before the external effect.
    ///
    /// # Errors
    ///
    /// Returns an error when the receipt is missing, the transition is not permitted, or the write
    /// fails.
    pub fn mark_dispatching(
        &mut self,
        actor_id: ActorId,
        action_id: ActionId,
        now_ms: TimestampMs,
    ) -> Result<Receipt> {
        self.mark_dispatching_while(actor_id, action_id, None, now_ms, || Ok(()))
    }

    /// Commits the dispatch marker before the external effect, once `still` agrees to it, and
    /// marks the receipt as a channel's when `channel_provenance` names the provenance the
    /// operation reaches the application by.
    ///
    /// `still` is asked after the receipt is read and immediately before the marker's first write,
    /// where nothing but instructions stands between it and the write. What it refuses is
    /// refused with nothing written, the mark included, and its error is returned as it came.
    ///
    /// A channel confirms nothing and says nothing later, so whatever the operation turns out to
    /// be, nothing will ever change what its receipt says once it is unknown. A restart between
    /// the marker and the operation's end settles the receipt as unknown
    /// ([`Self::resolve_unfinished_dispatches`]) and leaves the mark where the marker put it, so
    /// the receipt is a channel end like one settled by [`Self::settle_channel_end`]: a fresh
    /// request for the same subject is not held back by it.
    ///
    /// # Errors
    ///
    /// Returns what [`Journal::mark_dispatching`] returns, and what `still` refuses with.
    pub fn mark_dispatching_while(
        &mut self,
        actor_id: ActorId,
        action_id: ActionId,
        channel_provenance: Option<ActionProvenance>,
        now_ms: TimestampMs,
        still: impl FnOnce() -> Result<()>,
    ) -> Result<Receipt> {
        self.advance_while(
            actor_id,
            action_id,
            ReceiptState::Dispatching,
            None,
            None,
            channel_provenance,
            now_ms,
            still,
        )
    }

    /// Records a rejection before dispatch.
    ///
    /// # Errors
    ///
    /// Returns an error when the transition is not permitted or the write fails.
    pub fn reject(
        &mut self,
        actor_id: ActorId,
        action_id: ActionId,
        reason: RejectionReason,
        error: Option<ProtocolError>,
        now_ms: TimestampMs,
    ) -> Result<Receipt> {
        self.advance(
            actor_id,
            action_id,
            ReceiptState::Rejected,
            Some(reason),
            error,
            now_ms,
        )
    }

    fn advance(
        &mut self,
        actor_id: ActorId,
        action_id: ActionId,
        state: ReceiptState,
        reason: Option<RejectionReason>,
        error: Option<ProtocolError>,
        now_ms: TimestampMs,
    ) -> Result<Receipt> {
        self.advance_while(
            actor_id,
            action_id,
            state,
            reason,
            error,
            None,
            now_ms,
            || Ok(()),
        )
    }

    /// Advances a receipt once `still` agrees to it, asked after the receipt is read and before
    /// the first write.
    #[allow(clippy::too_many_arguments)]
    fn advance_while(
        &mut self,
        actor_id: ActorId,
        action_id: ActionId,
        state: ReceiptState,
        reason: Option<RejectionReason>,
        error: Option<ProtocolError>,
        channel_provenance: Option<ActionProvenance>,
        now_ms: TimestampMs,
        still: impl FnOnce() -> Result<()>,
    ) -> Result<Receipt> {
        self.advance_and_name(
            actor_id,
            action_id,
            Transition {
                state,
                reason,
                error,
                channel_provenance,
                now_ms,
            },
            None,
            still,
        )
        .map(|(receipt, _)| receipt)
    }

    /// Advances a receipt and, when `fenced_for` is given, names it in that revocation's evidence.
    ///
    /// One transaction, because the two are one fact: a rejection with no name is an action the
    /// revocation's result owes and cannot produce, and the next pass would not find it, because it
    /// selects intents that are still accepted. The boolean says whether the name was new.
    fn advance_and_name(
        &mut self,
        actor_id: ActorId,
        action_id: ActionId,
        transition: Transition,
        fenced_for: Option<u64>,
        still: impl FnOnce() -> Result<()>,
    ) -> Result<(Receipt, bool)> {
        let Transition {
            state,
            reason,
            error,
            channel_provenance,
            now_ms,
        } = transition;
        let mut receipt = self
            .read(actor_id.clone(), action_id)?
            .ok_or_else(|| WorkerError::InvalidArgument(format!("no receipt for {action_id}")))?;
        let revision = U64::new(receipt.revision.get() + 1);
        receipt.advance(state, revision, reason).map_err(|error| {
            WorkerError::InvalidArgument(format!("receipt transition refused: {error}"))
        })?;
        receipt.error = Nullable(error);
        receipt.updated_at_ms = now_ms;
        #[cfg(feature = "testing")]
        if state == ReceiptState::Dispatching {
            self.marker_read_stall.stand();
        }
        // The writer's lock is taken first, by an immediate transaction that waits for another
        // connection's, and the last ask stands after it: a deadline that passes while this step
        // waits for the lock is asked after the wait, and nothing but the writes and the commit
        // stands between the ask and the marker.
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|error| faulted(&self.health, error))?;
        still()?;
        write_state(&self.health, &transaction, &receipt)?;
        if let Some(provenance) = channel_provenance {
            transaction
                .execute(
                    "UPDATE receipts SET channel_provenance = ?3
                     WHERE actor_id = ?1 AND action_id = ?2",
                    params![
                        receipt.actor_id.as_str(),
                        receipt.action_id.get().as_bytes().as_slice(),
                        provenance.as_str(),
                    ],
                )
                .map_err(|error| faulted(&self.health, error))?;
        }
        // A rejection is a settlement: what the caller sent is committed with the receipt only
        // where privacy mode does not withhold it. Read once the write lock is held.
        if withholds_content(&self.health, &transaction, self.content_fenced, state)? {
            withhold_content(&self.health, &transaction, &receipt)?;
        }
        let sequence = append_event(&self.health, &transaction, &receipt)?;
        let named = match fenced_for {
            Some(revocation) => name_evidence(
                &self.health,
                &transaction,
                revocation,
                NamedAction {
                    kind: "rejected",
                    actor_id: &actor_id,
                    action_id,
                    method: None,
                    state: None,
                },
            )?,
            None => false,
        };
        #[cfg(feature = "testing")]
        if state == ReceiptState::Dispatching {
            self.marker_stall.stand();
        }
        crate::input_domain::assert_not_held("a journal commit");
        transaction
            .commit()
            .map_err(|error| faulted(&self.health, error))?;
        self.health.note_durable_through(sequence);
        #[cfg(feature = "testing")]
        if state == ReceiptState::Dispatching {
            self.after_marker_stall.stand();
        }
        #[cfg(feature = "testing")]
        if CONTENT_WITHHELD_STATES.contains(&state) {
            self.settlement_stall.stand();
        }
        Ok((receipt, named))
    }

    /// Fences this session for a revocation, and reports what it could and could not take back.
    ///
    /// An authority revision that removes the authority an intent was admitted under is what
    /// section 9 calls a revocation, and the acknowledgement it asks for is two statements rather
    /// than one: the undispatched intents this revision affects have been rejected, **and** the
    /// ones past their dispatch marker are named. The second list is defined by the race rather
    /// than by the outcome: every action whose dispatch transition won it is named, and its receipt
    /// state says how much is known about what it did.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the read or the write fails.
    pub fn fence_for_revocation(
        &mut self,
        revision: u64,
        error: Option<ProtocolError>,
        now_ms: TimestampMs,
        since_sequence: u64,
        generation: u64,
    ) -> (Fenced, Result<u64>) {
        let mut fenced = Fenced::default();
        // An older revocation's names go once the daemon has taken them, and not for being older.
        // "The daemon" is the controller generation this host answers to now, because a
        // replacement holds none of what its predecessor collected. This runs before the pass, so
        // a pass that fails part way leaves what it did name under the revision it ran for.
        if let Err(error) = self.forget_delivered_evidence(revision, generation) {
            return (fenced, Err(error));
        }
        // Read before anything is rejected, because everything this fence does appends events of
        // its own. The boundary the *next* fence starts from is where this journal stood when this
        // one began.
        let reached = match self.event_high_water() {
            Ok(reached) => reached,
            Err(error) => return (fenced, Err(error)),
        };
        let undispatched = match self.identities_in(&[ReceiptState::Accepted]) {
            Ok(found) => found,
            Err(error) => return (fenced, Err(error)),
        };
        // Every state that carries a dispatch marker, moved since the previous fence. Section 9
        // defines the set by the race rather than by the outcome: an action whose dispatch
        // transition already won it is named in the result, and its receipt state says how much is
        // known about what it did. An action that settled while the revocation was queued behind
        // it won that race as surely as one still inside the transition.
        //
        // `since_sequence` is what bounds the answer. Naming every dispatched action this journal
        // has ever retained would grow the report with the session's whole history, and eventually
        // past the frame that has to carry it; what this revocation covers is what happened since
        // the last one, measured on this journal's own event order rather than on a clock.
        let past_the_marker = match self.identities_since(
            &[
                ReceiptState::Dispatching,
                ReceiptState::Unknown,
                ReceiptState::Applied,
                ReceiptState::Refused,
            ],
            since_sequence,
        ) {
            Ok(found) => found,
            Err(error) => return (fenced, Err(error)),
        };

        // The rejections are committed one at a time, so a failure part way leaves some of them
        // done. What was done is reported either way: the acknowledgement is withheld, the daemon
        // announces again, and the second pass has to be able to name what the first rejected.
        for (actor_id, action_id) in undispatched {
            // The rejection, its event and its name in one transaction: a rejection this pass
            // committed without its name would be an action the result owes and cannot produce.
            match self.advance_and_name(
                actor_id,
                action_id,
                Transition {
                    state: ReceiptState::Rejected,
                    reason: Some(RejectionReason::Revoked),
                    error: error.clone(),
                    channel_provenance: None,
                    now_ms,
                },
                Some(revision),
                || Ok(()),
            ) {
                Ok((_, named)) => {
                    fenced.rejected = fenced.rejected.saturating_add(u64::from(named));
                }
                Err(error) => return (fenced, Err(error)),
            }
        }

        for (actor_id, action_id) in past_the_marker {
            match self.read(actor_id.clone(), action_id) {
                Ok(Some(receipt)) => {
                    let named = self.name_possibly_executed(
                        revision,
                        &PossiblyExecutedAction {
                            action_id,
                            actor_id,
                            method: receipt.method,
                            state: receipt.state,
                        },
                    );
                    match named {
                        Ok(named) => {
                            fenced.possibly_executed =
                                fenced.possibly_executed.saturating_add(u64::from(named));
                        }
                        Err(error) => return (fenced, Err(error)),
                    }
                }
                Ok(None) => {}
                Err(error) => return (fenced, Err(error)),
            }
        }
        // Recorded only now, because everything above had to get through first. What it bounds is
        // where the next fence starts looking.
        if let Err(error) = self.record_fence_boundary(reached) {
            return (fenced, Err(error));
        }
        // A pass that failed part way keeps the names it committed, and the pass that runs again
        // names none of them anew, so what this pass named is not what the revision holds.
        if fenced.named() == 0 {
            match self.evidence_rows(revision) {
                Ok(0) => self.remember_empty_fence(revision),
                Ok(_) => {}
                Err(error) => return (fenced, Err(error)),
            }
        }
        (fenced, Ok(reached))
    }

    /// How many names this journal holds for `revision`.
    fn evidence_rows(&self, revision: u64) -> Result<i64> {
        self.connection
            .query_row(
                "SELECT COUNT(*) FROM fence_evidence WHERE revision = ?1",
                params![i64::try_from(revision).unwrap_or(i64::MAX)],
                |row| row.get(0),
            )
            .map_err(|error| faulted(&self.health, error))
    }

    /// Remembers that the fence for `revision` ran to its end and named nothing.
    fn remember_empty_fence(&mut self, revision: u64) {
        self.fenced_empty.insert(revision);
        while self.fenced_empty.len() > MAX_EMPTY_FENCES {
            self.fenced_empty.pop_first();
        }
    }

    /// Records one action past its dispatch marker, and says whether it was new.
    fn name_possibly_executed(
        &self,
        revision: u64,
        action: &PossiblyExecutedAction,
    ) -> Result<bool> {
        name_evidence(
            &self.health,
            &self.connection,
            revision,
            NamedAction {
                kind: "possibly_executed",
                actor_id: &action.actor_id,
                action_id: action.action_id,
                method: Some(action.method.as_str()),
                state: Some(action.state.as_str()),
            },
        )
    }

    /// Returns the journal event position the last completed fence ran at.
    ///
    /// It is durable because what it bounds outlives a process: where the next fence starts
    /// looking. A boundary that reset to nothing on a restart would make the next fence name the
    /// session's whole history. Collection does not read it - what a revocation has already named
    /// is a `fence_evidence` row that outlives the receipt it refers to, and what no revocation
    /// has looked at is bounded by the retention period rather than by a fence.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the read fails.
    pub fn fence_boundary(&self) -> Result<u64> {
        let boundary: Option<i64> = self
            .connection
            .query_row(
                "SELECT since_sequence FROM fence_state WHERE id = 1",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| faulted(&self.health, error))?;
        Ok(boundary
            .and_then(|held| u64::try_from(held).ok())
            .unwrap_or(0))
    }

    /// Records the position a completed fence reached.
    fn record_fence_boundary(&self, reached: u64) -> Result<()> {
        self.connection
            .execute(
                "INSERT INTO fence_state (id, since_sequence) VALUES (1, ?1)
                 ON CONFLICT (id) DO UPDATE SET since_sequence = excluded.since_sequence",
                params![i64::try_from(reached).unwrap_or(i64::MAX)],
            )
            .map_err(|error| faulted(&self.health, error))?;
        Ok(())
    }

    /// Forgets the names of an older revocation the daemon has taken all of.
    ///
    /// A revision advancing is not what makes a revocation's names finished with. The daemon takes
    /// them a page at a time, and section 9 requires the actions a fence could not take back to be
    /// named in the *result*, so names it has not taken are still owed however many revisions have
    /// been installed since. What it has taken is a fact this journal has: an announcement says how
    /// many names the daemon already holds, and that is what is written down here.
    ///
    /// Keeping every revocation's names for a daemon that stopped asking would grow this journal a
    /// revocation at a time, so at most [`MAX_HELD_REVOCATIONS`] revocations have names here,
    /// counting the one this pass is about to name. Past that the oldest one's names go and the
    /// count takes their place, which is what a page of them then reports.
    ///
    /// `generation` is the controller generation this host answers to now. What a *previous*
    /// controller took is not something the current one holds, so a count another generation
    /// wrote does not finish anything: the names stay until the controller that has to name them
    /// says it has them.
    fn forget_delivered_evidence(&self, revision: u64, generation: u64) -> Result<()> {
        let current = i64::try_from(revision).unwrap_or(i64::MAX);
        let holder = i64::try_from(generation).unwrap_or(i64::MAX);
        let mut held: Vec<(i64, u64, u64)> = Vec::new();
        {
            let mut statement = self
                .connection
                .prepare(
                    "SELECT e.revision, COUNT(*),
                            COALESCE(MAX(CASE WHEN d.generation = ?1 THEN d.delivered END), 0)
                     FROM fence_evidence AS e
                     LEFT JOIN fence_delivery AS d ON d.revision = e.revision
                     GROUP BY e.revision
                     ORDER BY e.revision",
                )
                .map_err(|error| faulted(&self.health, error))?;
            let rows = statement
                .query_map(params![holder], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                })
                .map_err(|error| faulted(&self.health, error))?;
            for row in rows {
                let (held_revision, named, delivered) =
                    row.map_err(|error| faulted(&self.health, error))?;
                held.push((
                    held_revision,
                    u64::try_from(named).unwrap_or(0),
                    u64::try_from(delivered).unwrap_or(0),
                ));
            }
        }
        // Superseded and taken. Nothing is owed about it, so nothing about it is kept: the names
        // go, and so does the record of them, because there is nothing left to say.
        let mut owed = Vec::new();
        for (held_revision, named, delivered) in held {
            if held_revision < current && delivered >= named {
                self.remove_evidence(held_revision)?;
                self.forget_delivery(held_revision)?;
            } else {
                owed.push(held_revision);
            }
        }
        // What is left is owed, and the bound is what stops it growing without end. The oldest
        // goes first, because the newest revocation is the one a person is waiting on. The
        // current revision is the newest of all, so it is never what goes. How many names went is
        // written down before they do, because after that nothing can count them.
        //
        // The pass that follows this one names the current revision, so its place is kept here
        // rather than taken afterwards: the bound is what this journal holds once the pass is
        // done, not what it held before it started.
        let keep = if owed.contains(&current) {
            MAX_HELD_REVOCATIONS
        } else {
            MAX_HELD_REVOCATIONS.saturating_sub(1)
        };
        while owed.len() > keep {
            let oldest = owed.remove(0);
            self.record_named(oldest, holder)?;
            self.remove_evidence(oldest)?;
        }
        self.bound_delivery_records(holder)?;
        Ok(())
    }

    /// Removes one revocation's names.
    fn remove_evidence(&self, revision: i64) -> Result<()> {
        self.connection
            .execute(
                "DELETE FROM fence_evidence WHERE revision = ?1",
                params![revision],
            )
            .map_err(|error| faulted(&self.health, error))?;
        Ok(())
    }

    /// Records how many names one revocation's fence has produced so far.
    ///
    /// The figure only rises: a second pass names what the first could not reach, and a count
    /// taken between them does not unsay the one before it. It is what a page reports as missing
    /// once the names themselves have gone.
    ///
    /// What was taken is settled against the controller this host answers to now, because that is
    /// the one the missing names are missing from. A count another generation made says nothing
    /// about what this one holds, so it becomes nought here: the names are gone, and the
    /// controller that has to name them never had them.
    fn record_named(&self, revision: i64, generation: i64) -> Result<()> {
        self.connection
            .execute(
                "INSERT INTO fence_delivery (revision, named, delivered, generation)
                 VALUES (?1, (SELECT COUNT(*) FROM fence_evidence WHERE revision = ?1), 0, ?2)
                 ON CONFLICT (revision) DO UPDATE
                     SET named = MAX(fence_delivery.named, excluded.named),
                         delivered = CASE
                             WHEN fence_delivery.generation = excluded.generation
                                 THEN fence_delivery.delivered
                             ELSE 0
                         END,
                         generation = excluded.generation",
                params![revision, generation],
            )
            .map_err(|error| faulted(&self.health, error))?;
        Ok(())
    }

    /// Forgets what was said about a revocation whose names are all accounted for.
    fn forget_delivery(&self, revision: i64) -> Result<()> {
        self.connection
            .execute(
                "DELETE FROM fence_delivery WHERE revision = ?1",
                params![revision],
            )
            .map_err(|error| faulted(&self.health, error))?;
        Ok(())
    }

    /// Keeps the delivery records that still have something to say, and bounds them.
    ///
    /// A record whose names the controller asking now has all taken says nothing, so it goes as
    /// soon as that is true. One that another generation took them is not that record: what a
    /// replacement holds is nothing, so the count is a loss to it and is kept as one. A record that says names went without reaching the daemon outlives the names it
    /// counts, and without a bound a host whose daemon stopped asking would keep one per
    /// revocation for good. So the newest [`MAX_HELD_REVOCATIONS`] of those are kept, and what
    /// goes past that is remembered as a boundary rather than as nothing: a page of a revocation
    /// below it says this journal cannot answer for that revocation, which is not the same
    /// statement as a fence that named nothing.
    fn bound_delivery_records(&self, generation: i64) -> Result<()> {
        let mut missing: Vec<i64> = Vec::new();
        {
            // What the controller asking now holds is nothing another generation took, so a count
            // one of those wrote is a loss to this one exactly as names that never arrived are.
            let mut statement = self
                .connection
                .prepare(
                    "SELECT revision FROM fence_delivery
                     WHERE named > CASE WHEN generation = ?1 THEN delivered ELSE 0 END
                       AND revision NOT IN (SELECT DISTINCT revision FROM fence_evidence)
                     ORDER BY revision",
                )
                .map_err(|error| faulted(&self.health, error))?;
            let rows = statement
                .query_map(params![generation], |row| row.get::<_, i64>(0))
                .map_err(|error| faulted(&self.health, error))?;
            for row in rows {
                missing.push(row.map_err(|error| faulted(&self.health, error))?);
            }
        }
        // Everything else is either still named here or completely taken by the controller asking
        // now, and neither needs a record once the names have gone.
        self.connection
            .execute(
                "DELETE FROM fence_delivery
                 WHERE named <= CASE WHEN generation = ?1 THEN delivered ELSE 0 END
                   AND revision NOT IN (SELECT DISTINCT revision FROM fence_evidence)",
                params![generation],
            )
            .map_err(|error| faulted(&self.health, error))?;
        while missing.len() > MAX_HELD_REVOCATIONS {
            let oldest = missing.remove(0);
            // The boundary first. A failure between these two leaves a count this journal can
            // still read and a boundary that covers it, which answers conservatively; the other
            // order would leave neither, and a revocation whose names went would read as one that
            // named nothing.
            self.record_forgotten(oldest)?;
            self.forget_delivery(oldest)?;
        }
        Ok(())
    }

    /// Records that this journal can no longer answer for revocations up to and including this one.
    fn record_forgotten(&self, revision: i64) -> Result<()> {
        self.connection
            .execute(
                "INSERT INTO fence_forgotten (id, before_revision) VALUES (1, ?1)
                 ON CONFLICT (id) DO UPDATE
                     SET before_revision = MAX(fence_forgotten.before_revision, excluded.before_revision)",
                params![revision],
            )
            .map_err(|error| faulted(&self.health, error))?;
        Ok(())
    }

    /// Returns whether this journal can still answer for one revocation.
    ///
    /// A page of names this journal never held and a page of names it has forgotten are different
    /// statements, and only the first one may read as a fence that named nothing. Section 9 makes
    /// the acknowledgement two statements; a worker that cannot make the second one says so by
    /// carrying no evidence at all, which is what a caller reads here.
    ///
    /// A revision is answerable when this journal holds names or a count for it, or when its own
    /// fence ran and named nothing. A revision no fence of this journal ran is not: a joined fence
    /// at a higher revision took what it owed, so an empty page for it would read as a revocation
    /// that found nothing to take back.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the read fails.
    pub fn evidence_answerable(&self, revision: u64) -> Result<bool> {
        let key = i64::try_from(revision).unwrap_or(i64::MAX);
        let held = self.evidence_rows(revision)?;
        if held > 0 {
            return Ok(true);
        }
        let counted: i64 = self
            .connection
            .query_row(
                "SELECT COUNT(*) FROM fence_delivery WHERE revision = ?1",
                params![key],
                |row| row.get(0),
            )
            .map_err(|error| faulted(&self.health, error))?;
        if counted > 0 {
            return Ok(true);
        }
        let forgotten: Option<i64> = self
            .connection
            .query_row(
                "SELECT before_revision FROM fence_forgotten WHERE id = 1",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| faulted(&self.health, error))?;
        Ok(forgotten.is_none_or(|before| key > before) && self.fenced_empty.contains(&revision))
    }

    /// Records how many of a revocation's names the controller of one generation holds.
    ///
    /// An announcement carries the count, and that is what makes it a statement rather than a
    /// guess: the daemon asks for the page after the names it already has. Within one generation
    /// the figure only rises, because an announcement that asked for less does not unsay the page
    /// before it.
    ///
    /// The generation is what the count belongs to. A controller keeps the names it has collected
    /// in its own memory, and a replacement starts with none of them, so what the previous one
    /// took is not something this journal may hold the new one to: a later generation's count
    /// *replaces* the figure rather than being compared with it.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the write fails.
    pub fn note_evidence_delivered(
        &self,
        revision: u64,
        delivered: u64,
        generation: u64,
    ) -> Result<()> {
        self.connection
            .execute(
                // Nothing is written for a revocation this journal has already said it cannot
                // answer for. A record made now would say the names were all taken, which is the
                // opposite of what happened to them.
                "INSERT INTO fence_delivery (revision, named, delivered, generation)
                 SELECT ?1, (SELECT COUNT(*) FROM fence_evidence WHERE revision = ?1), ?2, ?3
                 WHERE ?1 > COALESCE(
                         (SELECT before_revision FROM fence_forgotten WHERE id = 1), 0)
                    OR EXISTS (SELECT 1 FROM fence_evidence WHERE revision = ?1)
                    OR EXISTS (SELECT 1 FROM fence_delivery WHERE revision = ?1)
                 ON CONFLICT (revision) DO UPDATE
                     SET named = MAX(fence_delivery.named, excluded.named),
                         delivered = CASE
                             WHEN excluded.generation > fence_delivery.generation
                                 THEN excluded.delivered
                             ELSE MAX(fence_delivery.delivered, excluded.delivered)
                         END,
                         generation = MAX(fence_delivery.generation, excluded.generation)",
                params![
                    i64::try_from(revision).unwrap_or(i64::MAX),
                    i64::try_from(delivered).unwrap_or(i64::MAX),
                    i64::try_from(generation).unwrap_or(i64::MAX)
                ],
            )
            .map_err(|error| faulted(&self.health, error))?;
        Ok(())
    }

    /// Reads one page of a revocation's fence evidence.
    ///
    /// `from` is how many names the caller already has, so a page follows the one before it without
    /// the caller having to say where the journal put them. The page is at most
    /// [`kr_protocol::action::MAX_NAMED_FENCED_ACTIONS`] names, and `remaining` says how many are
    /// still to come: nought there is what says the evidence is complete.
    ///
    /// The actions whose dispatch had already won the serial race come before the intents the
    /// fence took back, whichever the fence named first. They are the names section 9 requires,
    /// and a caller that stops collecting early has them. The order is the same on every page of
    /// one revision, which is what keeps `from` a count of names the caller holds: a pass names
    /// under its own revision, and a page is served only after a pass has finished.
    ///
    /// A revocation whose names this journal no longer holds is the one case where nought
    /// remaining does not mean complete, and `omitted` is what says so: it carries how many names
    /// went without reaching the daemon, so a page of nothing is not read as a fence that named
    /// nothing.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the read fails.
    pub fn evidence_page(&self, revision: u64, from: u64) -> Result<EvidencePage> {
        let revision = i64::try_from(revision).unwrap_or(i64::MAX);
        let held: i64 = self
            .connection
            .query_row(
                "SELECT COUNT(*) FROM fence_evidence WHERE revision = ?1",
                params![revision],
                |row| row.get(0),
            )
            .map_err(|error| faulted(&self.health, error))?;
        let held = u64::try_from(held).unwrap_or(0);
        let from = from.min(held);
        let page_size = self.evidence_page_size();
        let mut page = EvidencePage {
            remaining: held.saturating_sub(from.saturating_add(page_size)),
            omitted: self.evidence_omitted(revision, held)?,
            ..EvidencePage::default()
        };
        let mut statement = self
            .connection
            .prepare(
                "SELECT kind, actor_id, action_id, method, state FROM fence_evidence
                 WHERE revision = ?1
                 ORDER BY (kind = 'rejected'), position
                 LIMIT ?2 OFFSET ?3",
            )
            .map_err(|error| faulted(&self.health, error))?;
        let rows = statement
            .query_map(
                params![
                    revision,
                    i64::try_from(page_size).unwrap_or(256),
                    i64::try_from(from).unwrap_or(0)
                ],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Vec<u8>>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, Option<String>>(4)?,
                    ))
                },
            )
            .map_err(|error| faulted(&self.health, error))?;
        for row in rows {
            let (kind, actor, action, method, state) =
                row.map_err(|error| faulted(&self.health, error))?;
            let actor_id = parse_actor(actor)?;
            let action_id = parse_action(&action)?;
            if kind == "rejected" {
                page.rejected.push(kr_protocol::action::FencedAction {
                    actor_id,
                    action_id,
                });
                continue;
            }
            // A named action whose method or state this journal cannot read is not a name this
            // host can report honestly, so it is skipped rather than given invented values. The
            // count above still says a name was there.
            let Some(method) = method else { continue };
            let Ok(state) = parse_state(state.as_deref().unwrap_or_default()) else {
                continue;
            };
            let Ok(method) = kr_protocol::method::MethodName::new(method) else {
                continue;
            };
            page.possibly_executed.push(PossiblyExecutedAction {
                action_id,
                actor_id,
                method,
                state,
            });
        }
        Ok(page)
    }

    /// Returns how many of a revocation's names this journal no longer holds.
    ///
    /// Nothing is missing while the names are here, because paging delivers all of them. Once they
    /// have gone, what is missing is what the fence named less what the daemon had already taken,
    /// and both figures are in the delivery record the names left behind.
    fn evidence_omitted(&self, revision: i64, held: u64) -> Result<u64> {
        if held > 0 {
            return Ok(0);
        }
        let counts: Option<(i64, i64)> = self
            .connection
            .query_row(
                "SELECT named, delivered FROM fence_delivery WHERE revision = ?1",
                params![revision],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(|error| faulted(&self.health, error))?;
        let Some((named, delivered)) = counts else {
            return Ok(0);
        };
        let named = u64::try_from(named).unwrap_or(0);
        let delivered = u64::try_from(delivered).unwrap_or(0);
        Ok(named.saturating_sub(delivered))
    }

    /// Returns the actor and action of every receipt in one of these states.
    fn identities_in(&self, states: &[ReceiptState]) -> Result<Vec<(ActorId, ActionId)>> {
        self.identities_since(states, 0)
    }

    /// Returns the actor and action of every receipt in one of these states, changed since a time.
    /// Returns the actor and action of every receipt in one of these states that has changed
    /// since one position in this journal's own event order.
    ///
    /// The boundary is a recorded event position rather than a wall-clock reading. Every state
    /// change appends an event, and the sequence only increases, so "since the last fence" is a
    /// fact about this store rather than about a clock: a wall clock that moved backwards would
    /// otherwise put a receipt written after the previous fence *before* the boundary, and the
    /// next fence would not name it.
    fn identities_since(
        &self,
        states: &[ReceiptState],
        since_sequence: u64,
    ) -> Result<Vec<(ActorId, ActionId)>> {
        let since = i64::try_from(since_sequence).unwrap_or(i64::MAX);
        // From the beginning there is nothing to compare against, and a receipt can have no event
        // at all: a journal an earlier build wrote has rows and no event history, and requiring an
        // event would make recovery skip exactly those. Past the beginning the boundary is what
        // bounds the answer.
        let query = if since_sequence == 0 {
            "SELECT actor_id, action_id FROM receipts AS r
             WHERE r.state = ?1 AND ?2 = 0
             ORDER BY r.created_at_ms, r.action_id"
        } else {
            "SELECT actor_id, action_id FROM receipts AS r
             WHERE r.state = ?1
               AND EXISTS (SELECT 1 FROM receipt_events AS e
                           WHERE e.actor_id = r.actor_id
                             AND e.action_id = r.action_id
                             AND e.sequence > ?2)
             ORDER BY r.created_at_ms, r.action_id"
        };
        let mut found = Vec::new();
        for state in states {
            let mut statement = self
                .connection
                .prepare(query)
                .map_err(|error| faulted(&self.health, error))?;
            let rows = statement
                .query_map(params![state.as_str(), since], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?))
                })
                .map_err(|error| faulted(&self.health, error))?;
            for row in rows {
                let (actor, action) = row.map_err(|error| faulted(&self.health, error))?;
                found.push((parse_actor(actor)?, parse_action(&action)?));
            }
        }
        Ok(found)
    }

    /// Returns the furthest position this journal's event order has reached.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the read fails.
    pub fn event_high_water(&self) -> Result<u64> {
        let sequence: i64 = self
            .connection
            .query_row(
                "SELECT COALESCE(MAX(sequence), 0) FROM receipt_events",
                [],
                |row| row.get(0),
            )
            .map_err(|error| faulted(&self.health, error))?;
        Ok(u64::try_from(sequence).unwrap_or(0))
    }

    /// Returns how many of this actor's mutations are admitted and not yet settled.
    ///
    /// Both durable states before an outcome count: an accepted intent this host still owes a
    /// decision on, and one past its dispatch marker whose outcome has not been recorded.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the read fails.
    pub fn outstanding(&self, actor_id: &ActorId) -> Result<usize> {
        let count: i64 = self
            .connection
            .query_row(
                "SELECT COUNT(*) FROM receipts WHERE actor_id = ?1 AND state IN (?2, ?3)",
                params![
                    actor_id.as_str(),
                    ReceiptState::Accepted.as_str(),
                    ReceiptState::Dispatching.as_str()
                ],
                |row| row.get(0),
            )
            .map_err(|error| faulted(&self.health, error))?;
        Ok(usize::try_from(count).unwrap_or(usize::MAX))
    }

    /// The uncertain receipts of an actor (`?1`) that stand in the way of a request for the subject
    /// `?2` of the method `?4`, as the table `r` with the row number `rid`: the receipts of that
    /// subject in the state `?3`, and the receipts of that method in that state that a migration
    /// left with no subject, which cannot be told from the request.
    ///
    /// Two lookups and not one condition joined by `OR`, so that each uses the index on actor,
    /// subject and state: with the `OR` every first admission reads every receipt of the actor.
    ///
    /// A receipt that is a channel end is left out: nothing will ever change what it says, so it
    /// has no result to show a caller before a fresh request.
    const IN_THE_WAY: &'static str = "(SELECT actor_id, action_id, revision, intent, rowid AS rid
                FROM receipts
                WHERE actor_id = ?1 AND subject_digest = ?2 AND state = ?3 AND channel_provenance IS NULL
              UNION ALL
              SELECT actor_id, action_id, revision, intent, rowid AS rid
                FROM receipts
                WHERE actor_id = ?1 AND subject_digest IS NULL AND state = ?3 AND method = ?4
                  AND channel_provenance IS NULL
             ) AS r";

    /// Orders the receipts selected as `r` with the state `?3` newest first: the receipt whose
    /// outcome the journal recorded last comes first.
    ///
    /// Last is the journal's own order of events and nothing else. A clock reading does not say,
    /// because two outcomes can be recorded in one millisecond and the wall clock can step back; an
    /// identifier does not say, and neither does the order the actions were admitted in. Every state
    /// change appends an event whose sequence only increases, so the receipt whose event for the
    /// state has the highest sequence is the newest. A receipt with no such event (a journal an
    /// earlier build wrote has rows and no event history) comes after every receipt that has one,
    /// in the order it was admitted, which is the row number of the table (`r.rid`): a compaction
    /// that renumbers the rows must keep that order, or this fallback has to change.
    const NEWEST_RECORDED_FIRST: &'static str =
        "ORDER BY (SELECT e.sequence FROM receipt_events AS e
                    WHERE e.actor_id = r.actor_id AND e.action_id = r.action_id AND e.state = ?3
                    ORDER BY e.sequence DESC LIMIT 1) DESC,
                r.rid DESC";

    /// Returns this actor's most recent uncertain outcome for a subject of `method`, if it has one.
    ///
    /// The subject rather than the action: section 23's rule is about a *new* identifier asking
    /// for the same thing, so what has to be found is the earlier ask rather than the earlier
    /// identifier. The most recent is the one the journal recorded last, whatever the clock says.
    ///
    /// An uncertain outcome that keeps no subject (a migration found nothing to derive one from)
    /// cannot be told apart from the ask, so it stands in the way of every request of its actor
    /// and its method.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the read fails.
    pub fn uncertain_for_subject(
        &self,
        actor_id: &ActorId,
        method: Method,
        subject_digest: Digest256,
    ) -> Result<Option<(ActionId, u64)>> {
        let row: Option<(Vec<u8>, i64)> = self
            .connection
            .query_row(
                &format!(
                    "SELECT r.action_id, r.revision FROM {} {} LIMIT 1",
                    Self::IN_THE_WAY,
                    Self::NEWEST_RECORDED_FIRST
                ),
                params![
                    actor_id.as_str(),
                    subject_digest.as_bytes().as_slice(),
                    ReceiptState::Unknown.as_str(),
                    method.as_str()
                ],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(|error| faulted(&self.health, error))?;
        row.map(|(action, revision)| {
            Ok((
                parse_action(&action)?,
                u64::try_from(revision).unwrap_or_default(),
            ))
        })
        .transpose()
    }

    /// Returns this actor's most recent uncertain outcome for a subject of `method` among those
    /// whose retained intent `matches` accepts, if it has one.
    ///
    /// For a method whose subject is shared by requests that ask for different things, such as the
    /// answers to the several questions of one session: the envelope each receipt kept says which
    /// of them it was. `matches` is given that envelope, or `None` where the receipt kept none. The
    /// receipts are taken in the order the journal recorded their outcomes, the last first.
    ///
    /// An uncertain outcome of the actor and the method that keeps no subject (a migration found
    /// nothing to derive one from) is offered to `matches` too, since the subject cannot say that
    /// it is another ask; its envelope may still say so.
    ///
    /// While the removal of settled content is owed, the envelope is offered as it is after the
    /// removal, which is none (`withheld_now`), so every uncertain outcome of the subject
    /// holds the request back.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the read fails.
    pub fn uncertain_for_subject_matching(
        &self,
        actor_id: &ActorId,
        method: Method,
        subject_digest: Digest256,
        matches: impl Fn(Option<&[u8]>) -> bool,
    ) -> Result<Option<(ActionId, u64)>> {
        let mut statement = self
            .connection
            .prepare(&format!(
                "SELECT r.action_id, r.revision, CASE WHEN {} THEN NULL ELSE r.intent END FROM {} {}",
                self.withheld_now(),
                Self::IN_THE_WAY,
                Self::NEWEST_RECORDED_FIRST
            ))
            .map_err(|error| faulted(&self.health, error))?;
        let uncertain = ReceiptState::Unknown;
        let mut rows = statement
            .query(params![
                actor_id.as_str(),
                subject_digest.as_bytes().as_slice(),
                uncertain.as_str(),
                method.as_str()
            ])
            .map_err(|error| faulted(&self.health, error))?;
        while let Some(row) = rows.next().map_err(|error| faulted(&self.health, error))? {
            let (action, revision, intent): (Vec<u8>, i64, Option<Vec<u8>>) = (
                row.get(0).map_err(|error| faulted(&self.health, error))?,
                row.get(1).map_err(|error| faulted(&self.health, error))?,
                row.get(2).map_err(|error| faulted(&self.health, error))?,
            );
            if matches(intent.as_deref()) {
                return Ok(Some((
                    parse_action(&action)?,
                    u64::try_from(revision).unwrap_or_default(),
                )));
            }
        }
        Ok(None)
    }

    /// Finds the one action an identifier names, whichever actor submitted it.
    ///
    /// The de-duplication key is the actor **and** the action, so an identifier is not by itself a
    /// key: two actors may each have used the same one, and this journal holds both. This is the
    /// only lookup in the worker that is not keyed by the calling actor, and it exists for the host
    /// owner's cancellation; it therefore refuses an ambiguous identifier rather than choosing one
    /// of the rows, because cancelling the wrong actor's intent is worse than refusing.
    ///
    /// # Errors
    ///
    /// Returns an invalid-argument failure when more than one actor used the identifier, and
    /// [`WorkerError::JournalUnavailable`] when the read fails.
    pub fn find_any(&self, action_id: ActionId) -> Result<Option<(ActorId, Receipt)>> {
        let mut statement = self
            .connection
            .prepare("SELECT actor_id FROM receipts WHERE action_id = ?1 ORDER BY actor_id")
            .map_err(|error| faulted(&self.health, error))?;
        let rows = statement
            .query_map(params![action_id.get().as_bytes().as_slice()], |row| {
                row.get::<_, String>(0)
            })
            .map_err(|error| faulted(&self.health, error))?;
        let mut actors = Vec::new();
        for row in rows {
            actors.push(parse_actor(
                row.map_err(|error| faulted(&self.health, error))?,
            )?);
        }
        if actors.len() > 1 {
            return Err(WorkerError::InvalidArgument(format!(
                "action {action_id} names {} actors' actions, so it does not identify one; the \
                 de-duplication key is the actor and the action together",
                actors.len()
            )));
        }
        let Some(actor_id) = actors.pop() else {
            return Ok(None);
        };
        Ok(self
            .read(actor_id.clone(), action_id)?
            .map(|receipt| (actor_id, receipt)))
    }

    /// Records one observation beside an action, and reconciles the receipt when it may.
    ///
    /// An observation never creates a receipt: evidence about an action this journal never admitted
    /// is evidence about somebody else's action. It never moves a state the receipt contract has
    /// settled either; only an authoritative answer about an uncertain outcome moves anything, and
    /// [`crate::action::observation`] is where that is decided.
    ///
    /// # Errors
    ///
    /// Returns an invalid-argument failure when the action is not one this journal holds, and
    /// [`WorkerError::JournalUnavailable`] when the write fails.
    pub fn record_observation(
        &mut self,
        actor_id: &ActorId,
        observation: &ActionObservation,
    ) -> Result<Receipt> {
        self.record_observation_settling(actor_id, observation, None, None)
    }

    /// Records one observation as [`Self::record_observation`] does, and writes what the evidence
    /// settled whole when it settles the receipt.
    ///
    /// An applied receipt keeps no failure: the error of a receipt is for a refusal, a rejection
    /// or an outcome nobody can establish, and the outcome has been established. `result` is the
    /// mutation's result an applied receipt keeps, and `refusal` the failure a refused one does;
    /// both are written with the state in the one transaction, and neither is used when the
    /// observation settles nothing.
    ///
    /// # Errors
    ///
    /// As [`Self::record_observation`].
    pub fn record_observation_settling(
        &mut self,
        actor_id: &ActorId,
        observation: &ActionObservation,
        result: Option<&[u8]>,
        refusal: Option<ProtocolError>,
    ) -> Result<Receipt> {
        let receipt = self
            .read(actor_id.clone(), observation.action_id)?
            .ok_or_else(|| {
                WorkerError::InvalidArgument(format!(
                    "no receipt for action {}, so there is nothing to observe",
                    observation.action_id
                ))
            })?;
        let effect = crate::action::observation::effect(observation, receipt.state);
        let transaction = self
            .connection
            .transaction()
            .map_err(|error| faulted(&self.health, error))?;
        transaction
            .execute(
                "INSERT INTO observations (actor_id, action_id, provenance, subject,
                     subject_revision, source_cursor, claimed_result, observed_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    actor_id.as_str(),
                    observation.action_id.get().as_bytes().as_slice(),
                    observation.provenance.as_str(),
                    observation.subject.as_str(),
                    observation
                        .subject_revision
                        .as_ref()
                        .map(|revision| i64::try_from(revision.get()).unwrap_or(i64::MAX)),
                    observation
                        .source_cursor
                        .as_ref()
                        .map(|cursor| i64::try_from(cursor.get()).unwrap_or(i64::MAX)),
                    observation.claimed_result.as_str(),
                    i64::try_from(observation.observed_at_ms.get()).unwrap_or(i64::MAX),
                ],
            )
            .map_err(|error| faulted(&self.health, error))?;
        let mut receipt = receipt;
        let mut advanced = None;
        if let Some(state) = effect.reconciliation() {
            // The observation and the reconciliation are one commit. A crash between them would
            // leave a receipt claiming an outcome beside no record of what established it.
            let revision = U64::new(receipt.revision.get() + 1);
            receipt.advance(state, revision, None).map_err(|error| {
                WorkerError::InvalidArgument(format!("receipt transition refused: {error}"))
            })?;
            receipt.updated_at_ms = observation.observed_at_ms;
            // The observation's insert holds the write lock, so the privacy record read here is
            // the one this settlement commits against.
            let withheld =
                withholds_content(&self.health, &transaction, self.content_fenced, state)?;
            // Only a settlement that sets an error, or clears it, writes the error columns. Any other
            // leaves the code and message as they were stored: the error held here is what this
            // build makes of them, and a word that this build does not define is kept as it is.
            let keeps_the_error = !(state == ReceiptState::Applied
                || (state == ReceiptState::Refused && refusal.is_some()));
            match state {
                ReceiptState::Applied => {
                    receipt.error = Nullable::null();
                    if let Some(result) = result
                        && !withheld
                    {
                        transaction
                            .execute(
                                "INSERT INTO results (actor_id, action_id, result)
                                 VALUES (?1, ?2, ?3)
                                 ON CONFLICT (actor_id, action_id)
                                 DO UPDATE SET result = excluded.result",
                                params![
                                    receipt.actor_id.as_str(),
                                    receipt.action_id.get().as_bytes().as_slice(),
                                    result
                                ],
                            )
                            .map_err(|error| faulted(&self.health, error))?;
                    }
                }
                ReceiptState::Refused if refusal.is_some() => {
                    receipt.error = Nullable(refusal);
                }
                _ => {}
            }
            if keeps_the_error {
                write_state_keeping_the_error(&self.health, &transaction, &receipt)?;
            } else {
                write_state(&self.health, &transaction, &receipt)?;
            }
            if withheld {
                withhold_content(&self.health, &transaction, &receipt)?;
            }
            advanced = Some(append_event(&self.health, &transaction, &receipt)?);
        }
        crate::input_domain::assert_not_held("a journal commit");
        transaction
            .commit()
            .map_err(|error| faulted(&self.health, error))?;
        if let Some(sequence) = advanced {
            self.health.note_durable_through(sequence);
            #[cfg(feature = "testing")]
            self.settlement_stall.stand();
        }
        Ok(receipt)
    }

    /// Returns the observations recorded against one action, oldest first.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the read fails.
    pub fn observations(
        &self,
        actor_id: &ActorId,
        action_id: ActionId,
    ) -> Result<Vec<ActionObservation>> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT provenance, subject, subject_revision, source_cursor, claimed_result,
                        observed_at_ms
                 FROM observations WHERE actor_id = ?1 AND action_id = ?2 ORDER BY sequence",
            )
            .map_err(|error| faulted(&self.health, error))?;
        let rows = statement
            .query_map(
                params![actor_id.as_str(), action_id.get().as_bytes().as_slice()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<i64>>(2)?,
                        row.get::<_, Option<i64>>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, i64>(5)?,
                    ))
                },
            )
            .map_err(|error| faulted(&self.health, error))?;
        let mut observations = Vec::new();
        for row in rows {
            let (provenance, subject, revision, cursor, claimed, observed) =
                row.map_err(|error| faulted(&self.health, error))?;
            observations.push(ActionObservation {
                action_id,
                provenance: parse_provenance(&provenance)?,
                subject,
                subject_revision: Nullable(
                    revision.map(|value| U64::new(u64::try_from(value).unwrap_or_default())),
                ),
                source_cursor: Nullable(
                    cursor.map(|value| U64::new(u64::try_from(value).unwrap_or_default())),
                ),
                claimed_result: parse_claimed_result(&claimed)?,
                observed_at_ms: TimestampMs::new(u64::try_from(observed).unwrap_or_default()),
            });
        }
        Ok(observations)
    }

    /// Reads one receipt.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the read fails.
    pub fn read(&self, actor_id: ActorId, action_id: ActionId) -> Result<Option<Receipt>> {
        self.connection
            .query_row(
                "SELECT method, method_version, revision, state, reason, payload_digest,
                        accepted_deadline_ms, error_code, error_message, updated_at_ms
                 FROM receipts WHERE actor_id = ?1 AND action_id = ?2",
                params![actor_id.as_str(), action_id.get().as_bytes().as_slice()],
                |row| {
                    Ok(RawReceipt {
                        method: row.get(0)?,
                        method_version: row.get(1)?,
                        revision: row.get(2)?,
                        state: row.get(3)?,
                        reason: row.get(4)?,
                        payload_digest: row.get(5)?,
                        accepted_deadline_ms: row.get(6)?,
                        error_code: row.get(7)?,
                        error_message: row.get(8)?,
                        updated_at_ms: row.get(9)?,
                    })
                },
            )
            .optional()
            .map_err(|error| faulted(&self.health, error))?
            .map(|raw| raw.into_receipt(actor_id, action_id))
            .transpose()
    }

    /// Resolves every dispatch marker that has no authoritative outcome.
    ///
    /// A worker runs this once at startup, and the archive runs it again for a closed session: at
    /// the daemon's start, at the close of a crashed worker, in a collection pass and in the
    /// privacy removal. A marker means the effect may already have happened, and nothing here can
    /// tell whether it did, so the receipt becomes `unknown` and that identifier is never
    /// dispatched again. Later authoritative reconciliation may still resolve it.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the write fails.
    pub fn resolve_unfinished_dispatches(&mut self, now_ms: TimestampMs) -> Result<usize> {
        self.recover_states(
            ReceiptState::Dispatching,
            ReceiptState::Unknown,
            ErrorCode::OutcomeUnknown,
            "the worker restarted after the dispatch marker and before an authoritative outcome",
            None,
            now_ms,
        )
    }

    /// Moves every receipt in one state to another, with its event and its outbox row.
    ///
    /// Recovery is a state transition like any other, so it commits what a transition commits: a
    /// consumer reading the outbox would otherwise keep the state before the restart for ever,
    /// and a subscriber paging the event record would never see it change.
    fn recover_states(
        &mut self,
        from: ReceiptState,
        to: ReceiptState,
        code: ErrorCode,
        detail: &str,
        reason: Option<RejectionReason>,
        now_ms: TimestampMs,
    ) -> Result<usize> {
        // The write lock is asked for at the begin, where the connection waits for another
        // writer's. A deferred begin would read the rows first and ask at the first write, which
        // a connection that holds a read is refused at once, with no wait, while a writer works.
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|error| faulted(&self.health, error))?;
        // The rows are read *inside* the transaction that moves them. Reading them outside would
        // let a second pass select what the first had already moved and then write an event for
        // a transition that did not happen.
        let moving = identities_in(&self.health, &transaction, from)?;
        if moving.is_empty() {
            return Ok(0);
        }
        transaction
            .execute(
                "UPDATE receipts SET state = ?1, revision = revision + 1, updated_at_ms = ?2,
                        error_code = ?3, error_message = ?4, reason = ?5
                 WHERE state = ?6",
                params![
                    to.as_str(),
                    i64::try_from(now_ms.get()).unwrap_or(i64::MAX),
                    code.as_str(),
                    detail,
                    reason.map(|reason| reason.as_str()),
                    from.as_str(),
                ],
            )
            .map_err(|error| faulted(&self.health, error))?;
        // A recovered receipt settles here, so what it holds beyond its metadata goes with it
        // where privacy mode is on. The update holds the write lock, so the record read here is
        // the one this commit is made against.
        let withheld = withholds_content(&self.health, &transaction, self.content_fenced, to)?;
        let mut sequence = 0;
        for (actor_id, action_id) in &moving {
            let revision: i64 = transaction
                .query_row(
                    "SELECT revision FROM receipts WHERE actor_id = ?1 AND action_id = ?2",
                    params![actor_id.as_str(), action_id.get().as_bytes().as_slice()],
                    |row| row.get(0),
                )
                .map_err(|error| faulted(&self.health, error))?;
            // What the event and the outbox row carry is the identity, the revision and the
            // state. The method is read back with the revision, because a receipt's own method is
            // what a consumer of the outbox is told the event is about.
            let method: String = transaction
                .query_row(
                    "SELECT method FROM receipts WHERE actor_id = ?1 AND action_id = ?2",
                    params![actor_id.as_str(), action_id.get().as_bytes().as_slice()],
                    |row| row.get(0),
                )
                .map_err(|error| faulted(&self.health, error))?;
            let receipt = Receipt {
                actor_id: actor_id.clone(),
                action_id: *action_id,
                method: MethodName::new(method)
                    .map_err(|_| unavailable_detail("a stored method name is not valid"))?,
                method_version: MethodVersion::V1,
                revision: U64::new(u64::try_from(revision).unwrap_or(0)),
                state: to,
                reason: Nullable(reason),
                payload_digest: Digest256::from_bytes([0; 32]),
                accepted_deadline_ms: Nullable::null(),
                error: Nullable(Some(ProtocolError::new(code, detail.to_owned()))),
                error_withheld: false,
                updated_at_ms: now_ms,
            };
            if withheld {
                withhold_content(&self.health, &transaction, &receipt)?;
            }
            sequence = append_event_at(&self.health, &transaction, &receipt, now_ms)?;
        }
        crate::input_domain::assert_not_held("a journal commit");
        transaction
            .commit()
            .map_err(|error| faulted(&self.health, error))?;
        self.health.note_durable_through(sequence);
        Ok(moving.len())
    }

    /// Rejects every intent this journal accepted and never dispatched.
    ///
    /// A worker runs this once at startup, beside [`Self::resolve_unfinished_dispatches`], and the
    /// archive runs both again for a closed session. Section 9 permits an accepted intent with no
    /// dispatch marker to proceed after recovery **only if** the revalidation still passes, and
    /// otherwise requires a rejection. The freshness those intents were admitted under cannot be
    /// revalidated here: the deadline was decided on a continuous clock this process no longer has,
    /// and the connection and the window that admitted them are gone with the process that issued
    /// them. So every one of them is rejected as expired, which is the conservative direction and
    /// the one the contract names.
    ///
    /// It also releases the outstanding-mutation capacity those intents were holding, so an actor
    /// whose worker restarted mid-admission is not left unable to submit anything.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the write fails.
    pub fn reject_unrevalidated_intents(&mut self, now_ms: TimestampMs) -> Result<usize> {
        let pending = self.identities_in(&[ReceiptState::Accepted])?;
        let count = pending.len();
        for (actor_id, action_id) in pending {
            self.advance(
                actor_id,
                action_id,
                ReceiptState::Rejected,
                Some(RejectionReason::Expired),
                Some(ProtocolError::new(
                    ErrorCode::PermissionDenied,
                    "this intent was accepted before the worker restarted, and the freshness it \
                     was admitted under cannot be proved again",
                )),
                now_ms,
            )?;
        }
        Ok(count)
    }

    /// Deletes de-duplication records older than the retention period.
    ///
    /// Retention is a wall-clock period, and the wall clock is the thing that can move. A record
    /// this boot wrote is therefore kept while a freshness window that could admit its exact
    /// original request may still be live: a window lasts at most five minutes on the machine's
    /// continuous clock, and no step of the wall clock shortens that. Without the guard, a clock
    /// pushed thirty days forward inside those five minutes would delete the de-duplication record
    /// of an action whose own window still admitted it, and the original request would be admitted
    /// a second time.
    ///
    /// A record from an earlier boot needs no such guard. The windows a host issues live in its
    /// memory, so a host that has restarted can admit nothing through them.
    ///
    /// What retention does *not* promise is that a revocation can still name an action it has
    /// forgotten. Section 9 sets the period at thirty days and a revocation names what this host
    /// still retains; a name that a revocation owes is written into `fence_evidence` when the fence
    /// runs, and that row outlives the receipt it refers to.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the write fails.
    pub fn prune(&mut self, now_ms: TimestampMs) -> Result<usize> {
        let cutoff = i64::try_from(now_ms.get().saturating_sub(RETENTION_MS)).unwrap_or(i64::MAX);
        let continuous_floor = continuous_floor();
        let boot = self.boot.clone();
        // One selection, named once: the retained result, the event record and the observations
        // belong to the receipt, so they go when it goes. Leaving any of them behind would keep a
        // duplicate answerable after the receipt that authorises the answer had been forgotten.
        //
        // A receipt is also kept while an outbox row that needs it as evidence stands: an
        // `unknown` row at any cursor while it lives, read or not (the receipt gives it its
        // method, its channel mark and its occurrence), or a settlement row (`applied`, `refused`)
        // above the cursor of the `attention` consumer, which the consumer has not read yet and
        // which the receipt's first event proves. The test is made after the outbox delete, in the
        // same transaction, so a receipt and its group leave together and only in the prune that
        // finds no such row left. A journal with no `attention` row reads the head as the cursor
        // and holds nothing for a settlement row. A row that names no actor or no action holds
        // nothing: with row values a NULL in the list would otherwise make the test unknown.
        const SELECT: &str = "SELECT r.actor_id, r.action_id FROM receipts AS r
             WHERE r.created_at_ms < ?1
               AND (r.created_boot IS NULL OR ?2 IS NULL OR r.created_boot <> ?2
                    OR r.created_continuous_ms IS NULL OR r.created_continuous_ms < ?3)
               AND (r.actor_id, r.action_id) NOT IN (
                     SELECT actor_id, action_id FROM outbox
                      WHERE actor_id IS NOT NULL AND action_id IS NOT NULL
                        AND (detail = 'unknown'
                             OR (detail IN ('applied', 'refused')
                                 AND cursor > COALESCE(
                                     (SELECT cursor FROM outbox_cursors
                                       WHERE consumer = 'attention'),
                                     (SELECT COALESCE(MAX(cursor), 0) FROM outbox)))))";
        let transaction = self
            .connection
            .transaction()
            .map_err(|error| faulted(&self.health, error))?;
        // The outbox is collected by what it has left to deliver rather than by whose receipt it
        // belongs to. A receipt written thirty days ago can have produced its outcome event this
        // minute, and deleting that event with the receipt would take it from a consumer that had
        // never been offered it. So a row goes when it is past the retention period *and* every
        // registered consumer has recorded a cursor past it. A journal with no registered
        // consumer owes nothing, and there the age alone decides.
        //
        // The second clause is a prefix and nothing more: it removes every row below the first
        // whose own time stamp lies within [`OUTBOX_HOLD_MS`], whatever a consumer has read. A row
        // it takes is below every row that stays, so it leaves no hole above a consumer; a row
        // stamped older than the period can stay behind a younger-stamped row of lower cursor.
        let hold_cutoff =
            i64::try_from(now_ms.get().saturating_sub(OUTBOX_HOLD_MS)).unwrap_or(i64::MAX);
        transaction
            .execute(
                "DELETE FROM outbox
                 WHERE (recorded_at_ms < ?1
                        AND cursor <= COALESCE(
                            (SELECT MIN(cursor) FROM outbox_cursors),
                            (SELECT COALESCE(MAX(cursor), 0) FROM outbox)))
                    OR cursor < COALESCE(
                        (SELECT MIN(cursor) FROM outbox WHERE recorded_at_ms >= ?2),
                        (SELECT COALESCE(MAX(cursor), 0) + 1 FROM outbox))",
                params![cutoff, hold_cutoff],
            )
            .map_err(|error| faulted(&self.health, error))?;
        for table in ["results", "receipt_events", "observations"] {
            transaction
                .execute(
                    &format!("DELETE FROM {table} WHERE (actor_id, action_id) IN ({SELECT})"),
                    params![cutoff, boot, continuous_floor],
                )
                .map_err(|error| faulted(&self.health, error))?;
        }
        let removed = transaction
            .execute(
                &format!("DELETE FROM receipts WHERE (actor_id, action_id) IN ({SELECT})"),
                params![cutoff, boot, continuous_floor],
            )
            .map_err(|error| faulted(&self.health, error))?;
        #[cfg(feature = "testing")]
        self.prune_stall.stand();
        crate::input_domain::assert_not_held("a journal commit");
        transaction
            .commit()
            .map_err(|error| faulted(&self.health, error))?;
        Ok(removed)
    }

    /// Prunes records past the retention period, at most once an interval.
    ///
    /// `permitted` is the host time contract's answer. Retention is expiry-based collection, and
    /// section 9 stops that while the wall clock cannot be proved: collecting against an unproved
    /// clock is how a rollback deletes something that had not expired. A host that cannot collect
    /// keeps its records and says nothing, which is the conservative direction.
    ///
    /// The schedule advances only when the prune succeeded, so a failure is retried rather than
    /// skipped for an hour. Nothing on the mutation path depends on the answer: retention is
    /// maintenance, and a maintenance failure must not decide what a caller is told about its own
    /// action.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the write fails.
    pub fn prune_if_due(&mut self, now_ms: TimestampMs, permitted: bool) -> Result<usize> {
        // A prune this host's own tests have armed a stop in is made whatever the host's clock
        // can prove, because what that case is about is a commit that waits on the disk.
        #[cfg(feature = "testing")]
        let permitted = permitted || self.prune_stall.is_armed();
        if !permitted || now_ms.get() < self.pruned_at_ms.saturating_add(PRUNE_INTERVAL_MS) {
            return Ok(0);
        }
        let removed = self.prune(now_ms)?;
        self.pruned_at_ms = now_ms.get();
        Ok(removed)
    }

    /// Records that the attention consumer has taken the outbox through `after`.
    ///
    /// `after` is the highest cursor the daemon's attention store has committed, so the row's
    /// `delivered` is that cursor itself, passed through holes as through rows, and its `cursor`
    /// is the position the prune keeps the rows above. One transaction:
    ///
    /// - A cursor above the outbox's high-water mark writes nothing. The journal is behind the
    ///   engine (a replaced copy), and acknowledging it would mark rows not yet written as
    ///   delivered.
    /// - A journal with no row of the consumer registers one at `after`, with the retention
    ///   position no lower than just below the oldest row held, so a prune between this request
    ///   and the read of its page cannot take a row the page has not shown.
    /// - A journal with the row moves either value only upward, and writes only when one moves.
    ///
    /// A failure does not fault the journal: it maps to [`WorkerError::JournalUnavailable`] and
    /// notes nothing, because a missed acknowledgement is safe (the daemon asks again and the rows
    /// stay held) and a fault would fence the broker for a write the session does not need. The
    /// exception is an error that names a store that cannot be trusted, which goes through
    /// `faulted` as for any essential write.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the write fails.
    pub fn acknowledge_receipts(&mut self, after: u64) -> Result<()> {
        let health = &self.health;
        let failed = |error: rusqlite::Error| acknowledgement_failure(health, error);
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(failed)?;
        // The outbox's own high-water mark, not what it holds: pruning empties it without
        // lowering the cursor it reached.
        let head: i64 = transaction
            .query_row(
                "SELECT seq FROM sqlite_sequence WHERE name = 'outbox'",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(failed)?
            .unwrap_or(0);
        let Ok(target) = i64::try_from(after) else {
            return Ok(());
        };
        if target > head {
            return Ok(());
        }
        let row: Option<(i64, i64)> = transaction
            .query_row(
                "SELECT cursor, delivered FROM outbox_cursors WHERE consumer = ?1",
                params![crate::persistence::outbox::ATTENTION_CONSUMER],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(failed)?;
        let (cursor, delivered) = if let Some((cursor, delivered)) = row {
            let moved = (cursor.max(target), delivered.max(target));
            if moved == (cursor, delivered) {
                return Ok(());
            }
            moved
        } else {
            let oldest: Option<i64> = transaction
                .query_row("SELECT MIN(cursor) FROM outbox", [], |row| row.get(0))
                .map_err(failed)?;
            // With no row held the oldest is the one after the head, so the position below it is
            // the head itself.
            let below_oldest = oldest.map_or(head, |oldest| oldest.saturating_sub(1));
            (target.max(below_oldest), target)
        };
        transaction
            .execute(
                "INSERT INTO outbox_cursors (consumer, cursor, delivered) VALUES (?1, ?2, ?3)
                 ON CONFLICT (consumer) DO UPDATE
                     SET cursor = excluded.cursor, delivered = excluded.delivered",
                params![
                    crate::persistence::outbox::ATTENTION_CONSUMER,
                    cursor,
                    delivered
                ],
            )
            .map_err(failed)?;
        crate::input_domain::assert_not_held("a journal commit");
        transaction.commit().map_err(failed)?;
        Ok(())
    }

    /// How many names one page of a revocation's evidence carries.
    fn evidence_page_size(&self) -> u64 {
        #[cfg(feature = "testing")]
        if let Some(names) = self.evidence_page_names {
            return u64::try_from(names).unwrap_or(u64::MAX);
        }
        u64::try_from(kr_protocol::action::MAX_NAMED_FENCED_ACTIONS).unwrap_or(256)
    }

    /// Makes a page of a revocation's evidence carry at most `names` names, for this host's own
    /// tests, so that a fence of a few actions spans several pages. Each action a fence takes back
    /// is a durable commit of its own, and a test that needs more than one page of them would
    /// otherwise spend as many commits as a page holds, twice over.
    #[cfg(feature = "testing")]
    pub fn limit_evidence_page_for_tests(&mut self, names: usize) {
        self.evidence_page_names =
            Some(names.clamp(1, kr_protocol::action::MAX_NAMED_FENCED_ACTIONS));
    }

    /// Stops the commit of the next dispatch marker, for this host's own tests.
    ///
    /// Returns the end that says the commit has arrived, and the end that lets it go. The stop
    /// fires once.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn stall_next_marker(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        self.marker_stall.arm()
    }

    /// Stops the commit of the next dispatch marker as a call that blocks its thread, for this
    /// host's own tests: the thread the commit runs on is not handed back to its runtime.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn stall_next_marker_blocking(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        self.marker_stall.arm_blocking()
    }

    /// Says, for this host's own tests, when the next write of this journal begins to wait for
    /// another connection's lock: the end that carries the signal. The wait goes on until the lock
    /// is let go.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn signal_next_writer_lock_wait(&mut self) -> tokio::sync::oneshot::Receiver<()> {
        crate::testing::signal_next_lock_wait(&mut self.connection)
    }

    /// Stops the next dispatch marker between its read of the receipt and its first write, for
    /// this host's own tests: the receipt is as it was and nothing of the marker is written.
    ///
    /// Returns the end that says the marker has arrived there, and the end that lets it go. The
    /// stop fires once.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn stall_next_marker_before_its_write(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        self.marker_read_stall.arm()
    }

    /// Stops the worker once the next dispatch marker has committed, for this host's own tests:
    /// the marker is on disk and nothing that follows it has run.
    ///
    /// Returns the end that says the commit has happened, and the end that lets the worker go. The
    /// stop fires once.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn stall_after_next_marker(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        self.after_marker_stall.arm()
    }

    /// Stops the worker once the next settlement or rejection has committed, for this host's own
    /// tests: the receipt is on disk as the commit left it, and nothing that would have followed
    /// the commit has run. A crash there leaves exactly this.
    ///
    /// Returns the end that says the commit has happened, and the end that lets the worker go. The
    /// stop fires once.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn stall_after_next_settlement(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        self.settlement_stall.arm()
    }

    /// Stops the commit of the next batch of host events, for this host's own tests.
    ///
    /// Returns the end that says the commit has arrived, and the end that lets it go. The stop
    /// fires once.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn stall_next_host_events(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        self.host_event_stall.arm()
    }

    /// Stops the writer of the next turn, command or package revocation once its row is
    /// committed, for this host's own tests.
    ///
    /// Returns the end that says the writer has arrived, and the end that lets it go. The stop
    /// fires once.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn stall_after_event_write(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        self.event_write_stall.arm()
    }

    /// Stops the commit of the next batch of host events as a call that blocks its thread, for
    /// this host's own tests: the thread the commit runs on is not handed back to its runtime.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn stall_next_host_events_blocking(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        self.host_event_stall.arm_blocking()
    }

    /// Stops the next read of a retained result as a call that blocks its thread, for this host's
    /// own tests: the thread the read runs on is not handed back to its runtime.
    ///
    /// Returns the end that says the read has arrived, and the end that lets it go. The stop
    /// fires once.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn stall_next_result_read_blocking(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        self.result_read_stall.arm_blocking()
    }

    /// Makes the next maintenance pass prune, and stops the prune at its commit, for this host's
    /// own tests.
    ///
    /// Returns the end that says the commit has arrived, and the end that lets it go. The stop
    /// fires once.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn stall_next_prune(
        &mut self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        self.pruned_at_ms = 0;
        self.prune_stall.arm()
    }

    /// Makes the next maintenance pass prune, and stops the prune at its commit as a call that
    /// blocks its thread, for this host's own tests: the thread the commit runs on is not handed
    /// back to its runtime.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn stall_next_prune_blocking(
        &mut self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        self.pruned_at_ms = 0;
        self.prune_stall.arm_blocking()
    }

    /// Reads the retained result of an action.
    ///
    /// A settled receipt has no visible content until privacy is verifiably off.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the read fails.
    pub fn read_result(&self, actor_id: &ActorId, action_id: ActionId) -> Result<Option<Vec<u8>>> {
        #[cfg(feature = "testing")]
        self.result_read_stall.stand();
        self.connection
            .query_row(
                &format!(
                    "SELECT result FROM results
                     WHERE actor_id = ?1 AND action_id = ?2
                       AND NOT ({})",
                    self.withheld_now()
                ),
                params![actor_id.as_str(), action_id.get().as_bytes().as_slice()],
                |row| row.get::<_, Vec<u8>>(0),
            )
            .optional()
            .map_err(|error| faulted(&self.health, error))
    }

    /// Returns the schema version a store on disk records, without opening it as a journal.
    ///
    /// It is the question the archive asks before it decides whether a store needs bringing
    /// forward. It opens read-only and creates nothing, so asking it of a file that is not a
    /// journal is an error rather than a new database.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the file cannot be opened or records no
    /// version.
    pub fn recorded_schema_version(path: impl AsRef<std::path::Path>) -> Result<i64> {
        let connection = kr_flush::release::open_connection(
            path.as_ref(),
            Some(
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
                    | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
            ),
        )
        .map_err(unavailable)?;
        connection
            .query_row("SELECT version FROM schema_version", [], |row| row.get(0))
            .map_err(unavailable)
    }

    /// Opens a journal for reading only.
    ///
    /// A controller reads a closed session's journal to recover what the worker recorded: the
    /// closure it wrote, and the session it described. Opening read-only is what makes that safe
    /// to do beside a store the worker may still be finishing with. The one read it makes of a
    /// live worker's journal is the record of the processes the worker owns, for the process view:
    /// one row the worker replaces whole, read in one short transaction.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the file cannot be opened or is not a
    /// journal this build reads.
    pub fn open_read_only(path: impl AsRef<std::path::Path>) -> Result<Self> {
        let connection = kr_flush::release::open_connection(
            path.as_ref(),
            Some(
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
                    | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
            ),
        )
        .map_err(unavailable)?;
        Self::read_only_connection(connection)
    }

    fn read_only_connection(connection: Connection) -> Result<Self> {
        let recorded: i64 = connection
            .query_row("SELECT version FROM schema_version", [], |row| row.get(0))
            .map_err(unavailable)?;
        if recorded != SCHEMA_VERSION {
            // A journal the ladder does not cover is refused with what the ladder says about it:
            // one older than the ladder names the command that imports it, and one a newer build
            // wrote says so. One inside the ladder is brought forward by its owner before it is
            // read, and is refused here until it has been.
            let detail = match crate::persistence::migration::plan(recorded) {
                Err(refusal) => refusal.to_string(),
                Ok(_) => format!(
                    "this journal is at schema version {recorded}; this build reads {SCHEMA_VERSION}"
                ),
            };
            return Err(unavailable_detail_owned(detail));
        }
        let journal = Self {
            connection,
            launch_file: None,
            pruned_at_ms: 0,
            semantic_corruption: std::sync::atomic::AtomicBool::new(false),
            health: crate::persistence::fault::JournalHealth::shared(),
            boot: None,
            fenced_empty: std::collections::BTreeSet::new(),
            attention_changes: std::sync::Arc::new(tokio::sync::Notify::new()),
            content_fenced: false,
            #[cfg(feature = "testing")]
            marker_stall: crate::testing::Stall::default(),
            #[cfg(feature = "testing")]
            marker_read_stall: crate::testing::Stall::default(),
            #[cfg(feature = "testing")]
            after_marker_stall: crate::testing::Stall::default(),
            #[cfg(feature = "testing")]
            settlement_stall: crate::testing::Stall::default(),
            #[cfg(feature = "testing")]
            prune_stall: crate::testing::Stall::default(),
            #[cfg(feature = "testing")]
            host_event_stall: crate::testing::Stall::default(),
            #[cfg(feature = "testing")]
            event_write_stall: crate::testing::Stall::default(),
            #[cfg(feature = "testing")]
            result_read_stall: crate::testing::Stall::default(),
            #[cfg(feature = "testing")]
            evidence_page_names: None,
        };
        // The same mark the writable opener starts from. A reader that faulted would otherwise
        // report a gap reaching back to the beginning of the session.
        let allocated = journal.allocated_event_sequence()?;
        journal.health.note_durable_through(allocated);
        Ok(journal)
    }

    /// Returns the highest event sequence this journal has ever written.
    ///
    /// It is not [`Self::event_high_water`], which is the newest event still *held*: collection
    /// removes events, and a mark taken from what is held would go backwards every time it ran.
    /// What a recovery gap is measured from has to be a boundary collection cannot reduce, and
    /// the store keeps one of its own: `receipt_events` is an `AUTOINCREMENT` table, so SQLite
    /// retains its largest allocated sequence whatever is deleted from it.
    fn allocated_event_sequence(&self) -> Result<u64> {
        let allocated: Option<i64> = self
            .connection
            .query_row(
                "SELECT seq FROM sqlite_sequence WHERE name = 'receipt_events'",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| faulted(&self.health, error))?;
        match allocated {
            Some(sequence) => Ok(u64::try_from(sequence).unwrap_or(0)),
            // A table that has never had a row has no entry, and its high water is what it holds.
            None => self.event_high_water(),
        }
    }

    /// Reports a stored value this build cannot read, and returns the refusal.
    ///
    /// A row the store returned that this build cannot decode is not a decoding preference: it is
    /// a store whose content cannot be trusted, which is the condition the archive has to be told
    /// about. It is classified as corruption rather than as an ordinary read failure.
    fn corrupt(&self, detail: &'static str) -> WorkerError {
        self.semantic_corruption
            .store(true, std::sync::atomic::Ordering::Relaxed);
        self.health
            .note_fault(crate::persistence::fault::JournalFault {
                kind: crate::persistence::fault::FaultKind::Corrupt,
                detail: detail.to_owned(),
                observed_at_ms: kr_ipc::now_ms(),
                durable_through: self.health.durable_through(),
            });
        WorkerError::JournalUnavailable {
            detail: detail.to_owned(),
        }
    }

    /// Reads a stored sixteen-byte identifier.
    #[cfg(any(test, feature = "testing"))]
    fn uuid_from(&self, bytes: &[u8]) -> Result<Uuid> {
        let raw: [u8; 16] = bytes
            .try_into()
            .map_err(|_| self.corrupt("a stored identifier is not sixteen bytes"))?;
        Ok(Uuid::from_bytes(raw))
    }

    /// Writes down the privacy generation and whether privacy mode is on.
    ///
    /// It is one row, replaced each time. The generation is what makes a late result decidable
    /// across a restart: a description or an upload admitted before privacy mode was enabled
    /// comes back after it, and a host that had forgotten which generation was in force could
    /// not tell that answer from one it had asked for.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the write fails.
    ///
    /// The same transaction records where each attention source stands, and it holds the write
    /// lock from before those heads are read until the record is written, so no question
    /// transition or host event can be committed between the two: every record after a head came
    /// after the transition.
    pub fn record_privacy(
        &mut self,
        generation: u64,
        enabled: bool,
        now_ms: TimestampMs,
    ) -> Result<()> {
        let questions = self.has_table("question_events")?;
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|error| faulted(&self.health, error))?;
        let questions_head: i64 = if questions {
            transaction
                .query_row(
                    "SELECT COALESCE(MAX(sequence), 0) FROM question_events",
                    [],
                    |row| row.get(0),
                )
                .map_err(|error| faulted(&self.health, error))?
        } else {
            0
        };
        let host_events_head: i64 = transaction
            .query_row(
                "SELECT COALESCE(MAX(sequence), 0) FROM host_events",
                [],
                |row| row.get(0),
            )
            .map_err(|error| faulted(&self.health, error))?;
        transaction
            .execute(
                "INSERT INTO privacy
                     (id, generation, enabled, recorded_at_ms, questions_head, host_events_head)
                 VALUES (1, ?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT (id) DO UPDATE SET
                     generation = excluded.generation,
                     enabled = excluded.enabled,
                     recorded_at_ms = excluded.recorded_at_ms,
                     questions_head = excluded.questions_head,
                     host_events_head = excluded.host_events_head",
                params![
                    i64::try_from(generation).map_err(|_| unavailable_detail(
                        "privacy generation exceeds the journal limit"
                    ))?,
                    i64::from(enabled),
                    i64::try_from(now_ms.get()).unwrap_or(i64::MAX),
                    questions_head,
                    host_events_head,
                ],
            )
            .map_err(|error| faulted(&self.health, error))?;
        // This journal belongs to one session. A new generation can span a private interval
        // even if the worker next hears that retention has resumed.
        transaction
            .execute("DELETE FROM session_application", [])
            .map_err(|error| faulted(&self.health, error))?;
        crate::input_domain::assert_not_held("a journal commit");
        transaction
            .commit()
            .map_err(|error| faulted(&self.health, error))?;
        self.attention_changes.notify_waiters();
        Ok(())
    }

    /// Removes a closed session's application name without rewriting its privacy record.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the deletion fails.
    pub fn remove_session_application(
        &mut self,
        session_id: kr_protocol::ids::SessionId,
    ) -> Result<()> {
        crate::input_domain::assert_not_held("a journal commit");
        self.connection
            .execute(
                "DELETE FROM session_application WHERE session_id = ?1",
                [session_id.get().as_bytes().as_slice()],
            )
            .map_err(|error| faulted(&self.health, error))?;
        Ok(())
    }

    /// Reads the privacy generation back, and whether privacy mode was on.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the read fails.
    pub fn read_privacy(&self) -> Result<Option<PrivacyRecord>> {
        Ok(self.read_privacy_with_time()?.map(|(record, _)| record))
    }

    pub(crate) fn read_privacy_with_time(&self) -> Result<Option<(PrivacyRecord, TimestampMs)>> {
        let row: Option<(i64, i64, i64, i64, i64)> = self
            .connection
            .query_row(
                "SELECT generation, enabled, questions_head, host_events_head, recorded_at_ms
                 FROM privacy WHERE id = 1",
                [],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )
            .optional()
            .map_err(|error| faulted(&self.health, error))?;
        let Some((generation, enabled, questions_head, host_events_head, recorded_at_ms)) = row
        else {
            return Ok(None);
        };
        if !matches!(enabled, 0 | 1) || (enabled == 1 && generation == 0) {
            return Err(unavailable_detail("invalid recorded privacy state"));
        }
        let at = TimestampMs::new(
            u64::try_from(recorded_at_ms)
                .map_err(|_| unavailable_detail("invalid recorded privacy time"))?,
        );
        Ok(Some((
            PrivacyRecord {
                generation: u64::try_from(generation)
                    .map_err(|_| unavailable_detail("invalid recorded privacy generation"))?,
                enabled: enabled != 0,
                questions_head: u64::try_from(questions_head)
                    .map_err(|_| unavailable_detail("invalid privacy question cursor"))?,
                host_events_head: u64::try_from(host_events_head)
                    .map_err(|_| unavailable_detail("invalid privacy host event cursor"))?,
            },
            at,
        )))
    }

    /// Keep the session fence independent of both the on-disk record and
    /// whether the cleanup of earlier content has finished.
    pub(crate) fn set_content_fenced(&mut self, fenced: bool) {
        self.content_fenced = fenced;
    }

    /// SQL condition evaluated in the same snapshot as the content read.
    /// A scalar subquery with no valid row yields NULL, which is not off.
    fn withheld_now(&self) -> String {
        if self.content_fenced {
            "1".to_owned()
        } else {
            format!("({RECEIPT_PRIVACY}) IS NOT 0")
        }
    }

    /// Removes the content a settled receipt carries, keeping the metadata.
    ///
    /// Section 24 keeps *minimal local authority and receipt metadata* under privacy mode, and a
    /// receipt's metadata is its identity, its state, its revision, its digests and its deadline.
    /// What it also carries is the intent envelope the caller sent and the result the action
    /// produced, and those are the caller's own content: a question's answer text is in one and
    /// the question is in the other.
    ///
    /// What is redacted is a receipt that will never be dispatched again: `applied`, `refused`,
    /// `rejected` and `unknown`. `unknown` is not terminal - a later authoritative answer can
    /// still move it - but the identifier behind it is never dispatched again, so nothing needs
    /// the envelope to decide what to send, and supersession reads the subject digest rather than
    /// the envelope. A receipt still `accepted` or `dispatching` keeps its envelope, because
    /// recovery reads it and a de-duplicated retry is answered from it; taking that away would
    /// turn privacy mode into a way of losing an action.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the write fails.
    pub fn redact_settled_content(&mut self) -> Result<u64> {
        let transaction = self
            .connection
            .transaction()
            .map_err(|error| faulted(&self.health, error))?;
        let records = withhold_settled_content(&self.health, &transaction)?;
        crate::input_domain::assert_not_held("a journal commit");
        transaction
            .commit()
            .map_err(|error| faulted(&self.health, error))?;
        Ok(records)
    }

    /// Removes the content every settled receipt carries when this store's own privacy record says
    /// privacy mode is on, and returns how many records lost content.
    ///
    /// A transition this journal commits while the record says privacy mode is on holds no content
    /// ([`Self::settle`] and the rejections), so a store whose record says it is on and whose
    /// settled receipts still carry content was left so by something else: a release that removed
    /// content in a second transaction and stopped between the two, an enabling that stopped
    /// after it recorded privacy mode and before it removed what had settled, or a removal that
    /// the store refused. The record is the store's own, so this decides the same way for a
    /// journal whose worker has ended, long after the environment's privacy mode has changed
    /// again: what settled under the record is withheld under it.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the read or the write fails.
    pub fn redact_if_private(&mut self) -> Result<u64> {
        // The record is read and the receipts written in one transaction, which takes the write
        // lock first, so a settlement cannot commit between the two.
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|error| faulted(&self.health, error))?;
        if receipt_privacy(&self.health, &transaction)? != Some(true) {
            return Ok(0);
        }
        let records = withhold_settled_content(&self.health, &transaction)?;
        crate::input_domain::assert_not_held("a journal commit");
        transaction
            .commit()
            .map_err(|error| faulted(&self.health, error))?;
        Ok(records)
    }

    /// Returns the schema version this store records.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the read fails.
    #[cfg(any(test, feature = "testing"))]
    pub fn schema_version(&self) -> Result<i64> {
        self.connection
            .query_row("SELECT version FROM schema_version", [], |row| row.get(0))
            .map_err(|error| faulted(&self.health, error))
    }

    /// Returns the names of every table this store holds.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the read fails.
    #[cfg(any(test, feature = "testing"))]
    pub fn table_names(&self) -> Result<Vec<String>> {
        let mut statement = self
            .connection
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
            .map_err(|error| faulted(&self.health, error))?;
        let rows = statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|error| faulted(&self.health, error))?;
        let mut names = Vec::new();
        for row in rows {
            names.push(row.map_err(|error| faulted(&self.health, error))?);
        }
        Ok(names)
    }

    /// Returns one of the store's own settings, as text.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the read fails.
    #[cfg(any(test, feature = "testing"))]
    pub fn pragma_string(&self, name: &str) -> Result<String> {
        self.connection
            .query_row(&format!("PRAGMA {name}"), [], |row| row.get(0))
            .map_err(|error| faulted(&self.health, error))
    }

    /// Returns one of the store's own settings, as a number.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the read fails.
    #[cfg(any(test, feature = "testing"))]
    pub fn pragma_i64(&self, name: &str) -> Result<i64> {
        self.connection
            .query_row(&format!("PRAGMA {name}"), [], |row| row.get(0))
            .map_err(|error| faulted(&self.health, error))
    }

    /// Returns how many rows this connection has written since it was opened.
    ///
    /// What it is for is the opposite question: whether a path that must never write durably has
    /// written anything at all. It is the store's own count, so nothing about it depends on
    /// timing.
    #[must_use]
    #[cfg(any(test, feature = "testing"))]
    pub fn total_changes(&self) -> u64 {
        self.connection.total_changes()
    }

    /// Stops this store growing past the size it is now.
    ///
    /// A store that cannot grow answers `SQLITE_FULL` for the write that needs another page,
    /// which is the same answer a device with no space left gives. It is how a host proves what
    /// it does when its durable store is full without filling a disk to find out.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the setting cannot be applied.
    #[cfg(any(test, feature = "testing"))]
    pub fn cap_at_current_size(&self) -> Result<()> {
        let pages: i64 = self
            .connection
            .query_row("PRAGMA page_count", [], |row| row.get(0))
            .map_err(|error| faulted(&self.health, error))?;
        self.connection
            .pragma_update(None, "max_page_count", pages)
            .map_err(|error| faulted(&self.health, error))
    }

    /// Lets this store grow again.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the setting cannot be applied.
    #[cfg(any(test, feature = "testing"))]
    pub fn release_size_cap(&self) -> Result<()> {
        self.connection
            .pragma_update(None, "max_page_count", i64::MAX)
            .map_err(|error| faulted(&self.health, error))
    }

    /// Moves the write-ahead log into the database file.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the checkpoint fails.
    #[cfg(any(test, feature = "testing"))]
    pub fn checkpoint(&self) -> Result<()> {
        self.connection
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .map_err(|error| faulted(&self.health, error))
    }

    /// Returns the condition this journal publishes.
    ///
    /// The handle is shared, so a consumer keeps it after the session's lock is released and is
    /// woken when the condition changes. It is the seam a volatile-native mode reads: while the
    /// condition is faulted, rich work is fenced and native terminal traffic continues.
    #[must_use]
    pub fn health(&self) -> &std::sync::Arc<crate::persistence::fault::JournalHealth> {
        &self.health
    }

    /// Tries to leave a fault, and writes down the interval it covered.
    ///
    /// The order is the contract. The gap is committed **first**, and the condition is cleared
    /// only once that commit has succeeded: a recovery whose gap could not be written is not a
    /// recovery, because the record would then read as continuous over an interval this host
    /// knows it did not write. A probe that fails leaves the fault exactly where it was.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the store is still failing, or when the
    /// path no longer names the file the session made for its launch.
    pub fn recover(
        &mut self,
        now_ms: TimestampMs,
    ) -> Result<Option<crate::persistence::fault::RecoveryGap>> {
        let Some(fault) = self.health.condition().fault().cloned() else {
            return Ok(None);
        };
        // This connection holds the file it opened, so it keeps answering after that file was
        // moved or replaced. A journal whose path no longer names it is still lost, and the fault
        // stays until the file is back.
        self.verify_launch_file()?;
        // A store whose content cannot be read back is not one a successful write speaks for.
        //
        // Two different things are called corruption and they clear differently. Damaged pages
        // are what `PRAGMA quick_check` answers for, and a store whose pages are sound again is a
        // store this host may write to. A stored *value* this build cannot decode is not repaired
        // by any check, and nothing here repairs it, so the fault it caused stays: that is
        // section 24's explicit incomplete archive rather than a store calling itself recovered
        // while a reader still cannot read it.
        //
        // The flag is read whatever kind the *first* fault was, because the first fault is what
        // the interval is measured from and a later decode failure does not replace it: a store
        // that filled up and then returned a row nothing can read is still a store nothing can
        // read.
        if self
            .semantic_corruption
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return Ok(None);
        }
        if fault.kind == crate::persistence::fault::FaultKind::Corrupt && !self.pages_are_sound()? {
            return Ok(None);
        }
        let resumed_at = self.allocated_event_sequence()?;
        let gap = crate::persistence::fault::RecoveryGap {
            kind: fault.kind,
            detail: fault.detail.clone(),
            faulted_at_ms: fault.observed_at_ms,
            recovered_at_ms: now_ms,
            durable_through: fault.durable_through,
            resumed_at,
        };
        self.connection
            .execute(
                "INSERT INTO journal_gaps (
                     kind, detail, faulted_at_ms, recovered_at_ms, durable_through, resumed_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    gap.kind.as_str(),
                    gap.detail.as_str(),
                    i64::try_from(gap.faulted_at_ms.get()).unwrap_or(i64::MAX),
                    i64::try_from(gap.recovered_at_ms.get()).unwrap_or(i64::MAX),
                    i64::try_from(gap.durable_through).unwrap_or(i64::MAX),
                    i64::try_from(gap.resumed_at).unwrap_or(i64::MAX),
                ],
            )
            .map_err(|error| faulted(&self.health, error))?;
        self.health.note_recovered();
        self.health.note_durable_through(resumed_at);
        Ok(Some(gap))
    }

    /// Asks the store whether its own pages are sound.
    ///
    /// `quick_check` is the check SQLite offers that does not read every index, which is what a
    /// host running its own maintenance can afford. A store that fails it is corrupt whatever
    /// else it can still do; a store that passes it can still hold a row this build cannot
    /// decode, and the next read of that row faults again.
    fn pages_are_sound(&self) -> Result<bool> {
        let answer: String = self
            .connection
            .query_row("PRAGMA quick_check(1)", [], |row| row.get(0))
            .map_err(|error| faulted(&self.health, error))?;
        Ok(answer.eq_ignore_ascii_case("ok"))
    }

    /// Returns every interval durable writing was unavailable, oldest first.
    ///
    /// A reader of this journal sees them beside what it holds, so a run of receipts across one
    /// of these intervals is read as incomplete rather than as a quiet stretch.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the read fails.
    pub fn recovery_gaps(&self) -> Result<Vec<crate::persistence::fault::RecoveryGap>> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT kind, detail, faulted_at_ms, recovered_at_ms, durable_through, resumed_at
                 FROM journal_gaps ORDER BY sequence",
            )
            .map_err(|error| faulted(&self.health, error))?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, i64>(5)?,
                ))
            })
            .map_err(|error| faulted(&self.health, error))?;
        let mut gaps = Vec::new();
        for row in rows {
            let (kind, detail, faulted_at, recovered_at, durable_through, resumed_at) =
                row.map_err(|error| faulted(&self.health, error))?;
            gaps.push(crate::persistence::fault::RecoveryGap {
                kind: crate::persistence::fault::FaultKind::from_stored(&kind).ok_or_else(
                    || self.corrupt("a stored fault kind is not one this build writes"),
                )?,
                detail,
                faulted_at_ms: TimestampMs::new(u64::try_from(faulted_at).unwrap_or(0)),
                recovered_at_ms: TimestampMs::new(u64::try_from(recovered_at).unwrap_or(0)),
                durable_through: u64::try_from(durable_through).unwrap_or(0),
                resumed_at: u64::try_from(resumed_at).unwrap_or(0),
            });
        }
        Ok(gaps)
    }

    /// Returns one page of the outbox after a cursor, for a test to read what a transition left.
    ///
    /// The read takes nothing and moves nothing.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the read fails.
    #[cfg(any(test, feature = "testing"))]
    pub fn outbox_after(
        &self,
        cursor: u64,
        limit: u64,
    ) -> Result<Vec<crate::persistence::outbox::OutboxRecord>> {
        use crate::persistence::outbox::{OutboxEvent, OutboxRecord, Subsystem};

        let mut statement = self
            .connection
            .prepare(
                "SELECT cursor, event_id, stream, source, actor_id, action_id, subject_revision,
                        content, detail, recorded_at_ms
                 FROM outbox WHERE cursor > ?1 ORDER BY cursor LIMIT ?2",
            )
            .map_err(|error| faulted(&self.health, error))?;
        let rows = statement
            .query_map(
                params![
                    i64::try_from(cursor).unwrap_or(i64::MAX),
                    i64::try_from(limit).unwrap_or(i64::MAX)
                ],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, Vec<u8>>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, Option<String>>(4)?,
                        row.get::<_, Option<Vec<u8>>>(5)?,
                        row.get::<_, i64>(6)?,
                        row.get::<_, String>(7)?,
                        row.get::<_, String>(8)?,
                        row.get::<_, i64>(9)?,
                    ))
                },
            )
            .map_err(|error| faulted(&self.health, error))?;
        let mut records = Vec::new();
        for row in rows {
            let (
                cursor,
                event_id,
                stream,
                source,
                actor_id,
                action_id,
                subject_revision,
                content,
                detail,
                recorded_at_ms,
            ) = row.map_err(|error| faulted(&self.health, error))?;
            records.push(OutboxRecord {
                cursor: u64::try_from(cursor).unwrap_or(0),
                event: OutboxEvent {
                    event_id: self.uuid_from(&event_id)?,
                    stream: parse_stream(&stream).ok_or_else(|| {
                        self.corrupt("a stored stream is not one this build writes")
                    })?,
                    source: Subsystem::from_stored(&source).ok_or_else(|| {
                        self.corrupt("a stored subsystem is not one this build writes")
                    })?,
                    actor_id: actor_id
                        .map(|actor| {
                            ActorId::new(actor)
                                .map_err(|_| self.corrupt("a stored actor is not valid"))
                        })
                        .transpose()?,
                    action_id: action_id
                        .map(|bytes| self.uuid_from(&bytes).map(ActionId::new))
                        .transpose()?,
                    subject_revision: u64::try_from(subject_revision).unwrap_or(0),
                    causal_root: None,
                    causal_parent: None,
                    content: parse_content_class(&content).ok_or_else(|| {
                        self.corrupt("a stored content class is not one this build writes")
                    })?,
                    detail,
                    recorded_at_ms: TimestampMs::new(u64::try_from(recorded_at_ms).unwrap_or(0)),
                },
            });
        }
        Ok(records)
    }

    /// Writes down what the host's time contract has to survive a restart.
    ///
    /// One row, replaced each time. There is nothing to accumulate: the state is what the contract
    /// holds now, and an earlier copy of it says nothing a restarted host needs.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the write fails.
    pub fn record_host_time(&mut self, state: &kr_protocol::action::HostTimeState) -> Result<()> {
        let encoded = kr_cbor::to_canonical_vec(state)
            .map_err(|error| unavailable_detail_owned(error.to_string()))?;
        self.connection
            .execute(
                "INSERT INTO host_time (id, state) VALUES (1, ?1)
                 ON CONFLICT (id) DO UPDATE SET state = excluded.state",
                params![encoded],
            )
            .map_err(|error| faulted(&self.health, error))?;
        Ok(())
    }

    /// Reads back what the host wrote down about its clocks.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the row cannot be read or cannot be
    /// decoded. A caller that cannot read this must not fall back to "nothing was recorded":
    /// nothing recorded means a host with no history, and this is a host whose history is
    /// unreadable. The two lead to opposite conclusions about a clock.
    pub fn read_host_time(&self) -> Result<Option<kr_protocol::action::HostTimeState>> {
        let encoded: Option<Vec<u8>> = self
            .connection
            .query_row("SELECT state FROM host_time WHERE id = 1", [], |row| {
                row.get(0)
            })
            .optional()
            .map_err(|error| faulted(&self.health, error))?;
        encoded
            .map(|bytes| {
                // A record this store returned that this build cannot decode is a store whose
                // content cannot be trusted, which the archive has to be told about.
                kr_cbor::from_canonical_slice(&bytes, &kr_cbor::Limits::DEFAULT)
                    .map_err(|_| self.corrupt("a stored record cannot be decoded"))
            })
            .transpose()
    }

    /// Records what the session is, so a reader can describe it after the worker has gone.
    ///
    /// Without this the only thing left of a closed session is its closure record, and a summary
    /// rebuilt from that alone loses the shell it ran, the directory it ran in and when it started.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the write fails.
    pub fn record_session(&mut self, summary: &kr_protocol::session::SessionSummary) -> Result<()> {
        // The summary row is the form every release that reads this journal reads, and one of an
        // earlier release refuses a member it does not know. What the session's root is, where it
        // is not a shell, and the name of its foreground application, where it has one, are
        // therefore rows of their own, written first so that a summary is never there without
        // them. They go in one transaction with the summary: an application changes back to none
        // when the foreground returns to the prompt, and its row goes with that.
        let mut stored = summary.clone();
        let root = stored.root.take();
        let application = stored.application.take();
        let encoded = kr_cbor::to_canonical_vec(&stored)
            .map_err(|error| unavailable_detail_owned(error.to_string()))?;
        let session_id = summary.session_id.get();
        let root = root
            .map(|root| {
                kr_cbor::to_canonical_vec(&root)
                    .map_err(|error| unavailable_detail_owned(error.to_string()))
            })
            .transpose()?;
        let application = application
            .map(|application| {
                kr_cbor::to_canonical_vec(&application)
                    .map_err(|error| unavailable_detail_owned(error.to_string()))
            })
            .transpose()?;
        let id = session_id.as_bytes().as_slice();
        let written = (|| -> rusqlite::Result<()> {
            let transaction = self.connection.transaction()?;
            if let Some(root) = &root {
                transaction.execute(
                    "INSERT INTO session_root (session_id, root) VALUES (?1, ?2)
                     ON CONFLICT (session_id) DO UPDATE SET root = excluded.root",
                    params![id, root],
                )?;
            }
            match &application {
                Some(application) => transaction.execute(
                    "INSERT INTO session_application (session_id, application) VALUES (?1, ?2)
                     ON CONFLICT (session_id) DO UPDATE SET application = excluded.application",
                    params![id, application],
                )?,
                None => transaction.execute(
                    "DELETE FROM session_application WHERE session_id = ?1",
                    params![id],
                )?,
            };
            transaction.execute(
                "INSERT INTO session (session_id, summary) VALUES (?1, ?2)
                 ON CONFLICT (session_id) DO UPDATE SET summary = excluded.summary",
                params![id, encoded],
            )?;
            transaction.commit()
        })();
        written.map_err(|error| faulted(&self.health, error))
    }

    /// Reads the session a journal describes.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the read fails.
    pub fn read_session(
        &self,
        session_id: kr_protocol::ids::SessionId,
    ) -> Result<Option<kr_protocol::session::SessionSummary>> {
        let encoded: Option<Vec<u8>> = self
            .connection
            .query_row(
                "SELECT summary FROM session WHERE session_id = ?1",
                params![session_id.get().as_bytes().as_slice()],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| faulted(&self.health, error))?;
        let Some(bytes) = encoded else {
            return Ok(None);
        };
        // A record this store returned that this build cannot decode is a store whose content
        // cannot be trusted, which the archive has to be told about.
        let mut summary: kr_protocol::session::SessionSummary =
            kr_cbor::from_canonical_slice(&bytes, &kr_cbor::Limits::DEFAULT)
                .map_err(|_| self.corrupt("a stored record cannot be decoded"))?;
        summary.root = self.read_session_root(session_id)?;
        summary.application = self.read_session_application(session_id)?;
        Ok(Some(summary))
    }

    /// Reads the name of the session's foreground application, where it has one. A journal written
    /// before the row existed has none, and its sessions are read as they were written.
    fn read_session_application(
        &self,
        session_id: kr_protocol::ids::SessionId,
    ) -> Result<Option<String>> {
        if !self.has_table("session_application")? {
            return Ok(None);
        }
        let encoded: Option<Vec<u8>> = self
            .connection
            .query_row(
                // A stored name does not distinguish a live image from an older writer's
                // command. Recover it only with an affirmative, non-private record.
                "SELECT application FROM session_application WHERE session_id = ?1
                   AND EXISTS (SELECT 1 FROM privacy WHERE id = 1 AND enabled = 0)",
                params![session_id.get().as_bytes().as_slice()],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| faulted(&self.health, error))?;
        encoded
            .map(|bytes| {
                kr_cbor::from_canonical_slice(&bytes, &kr_cbor::Limits::DEFAULT)
                    .map_err(|_| self.corrupt("a stored record cannot be decoded"))
            })
            .transpose()
    }

    /// Reads what the session's root is where it is not a shell. A journal written before the row
    /// existed has none, and its sessions are read as they were written: with a shell as root.
    fn read_session_root(
        &self,
        session_id: kr_protocol::ids::SessionId,
    ) -> Result<Option<kr_protocol::session::SessionRoot>> {
        if !self.has_table("session_root")? {
            return Ok(None);
        }
        let encoded: Option<Vec<u8>> = self
            .connection
            .query_row(
                "SELECT root FROM session_root WHERE session_id = ?1",
                params![session_id.get().as_bytes().as_slice()],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| faulted(&self.health, error))?;
        encoded
            .map(|bytes| {
                kr_cbor::from_canonical_slice(&bytes, &kr_cbor::Limits::DEFAULT)
                    .map_err(|_| self.corrupt("a stored record cannot be decoded"))
            })
            .transpose()
    }

    /// Records the session's final closure.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the record cannot be written.
    pub fn record_closure(&mut self, record: &kr_protocol::session::ClosureRecord) -> Result<()> {
        let encoded = kr_cbor::to_canonical_vec(record)
            .map_err(|error| unavailable_detail_owned(error.to_string()))?;
        self.connection
            .execute(
                "INSERT INTO closure (session_id, record) VALUES (?1, ?2)
                 ON CONFLICT (session_id) DO UPDATE SET record = excluded.record",
                params![record.session_id.get().as_bytes().as_slice(), encoded],
            )
            .map_err(|error| faulted(&self.health, error))?;
        Ok(())
    }

    /// Reads a recorded closure.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the read fails.
    pub fn read_closure(
        &self,
        session_id: kr_protocol::ids::SessionId,
    ) -> Result<Option<kr_protocol::session::ClosureRecord>> {
        let encoded: Option<Vec<u8>> = self
            .connection
            .query_row(
                "SELECT record FROM closure WHERE session_id = ?1",
                params![session_id.get().as_bytes().as_slice()],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| faulted(&self.health, error))?;
        encoded
            .map(|bytes| {
                // A record this store returned that this build cannot decode is a store whose
                // content cannot be trusted, which the archive has to be told about.
                kr_cbor::from_canonical_slice(&bytes, &kr_cbor::Limits::DEFAULT)
                    .map_err(|_| self.corrupt("a stored record cannot be decoded"))
            })
            .transpose()
    }

    /// Returns how many receipts the journal holds.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the read fails.
    pub fn len(&self) -> Result<u64> {
        let count: i64 = self
            .connection
            .query_row("SELECT COUNT(*) FROM receipts", [], |row| row.get(0))
            .map_err(|error| faulted(&self.health, error))?;
        Ok(u64::try_from(count).unwrap_or(0))
    }

    /// Returns how many receipts the journal holds, after the receipts table has been checked and
    /// counted from the table itself.
    ///
    /// [`Self::len`] is answered from the narrowest index, and an index can be read whole when the
    /// table it belongs to cannot: a store whose receipts table has lost its root page still
    /// counts its receipts there. A reader that reports a count to a person asks this instead.
    /// The store's own check of the table runs first: it walks the table's pages, its overflow
    /// pages and each record's header, and the pages of the table's indexes with their entry
    /// counts. The count that follows walks the table and no index, so the number is the table's
    /// own whatever the check compared.
    ///
    /// The check reads the table twice over and each of its indexes once, and the count reads the
    /// table once more, so the cost grows with the receipts: on a journal of 200,000 receipts, about
    /// 115 milliseconds more than [`Self::len`], from a warm cache. On a store that is whole the
    /// number is the one [`Self::len`] gives.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`], naming the receipts table, when the check
    /// finds the table or one of its indexes unsound or either read fails.
    pub fn len_checked(&self) -> Result<u64> {
        let unreadable = |detail: &str| WorkerError::JournalUnavailable {
            detail: format!("the receipts table cannot be read: {detail}"),
        };
        let checked: String = self
            .connection
            .query_row("PRAGMA quick_check(receipts)", [], |row| row.get(0))
            .map_err(|error| {
                self.health.observe(&error, kr_ipc::now_ms().get());
                unreadable(&error.to_string())
            })?;
        if !checked.eq_ignore_ascii_case("ok") {
            // What the check says begins with a banner and a line break of its own.
            let said = checked.replace('\n', ": ");
            self.health
                .note_fault(crate::persistence::fault::JournalFault {
                    kind: crate::persistence::fault::FaultKind::Corrupt,
                    detail: said.clone(),
                    observed_at_ms: kr_ipc::now_ms(),
                    durable_through: self.health.durable_through(),
                });
            return Err(WorkerError::JournalUnavailable {
                detail: format!(
                    "the receipts table cannot be read, or one of its indexes is damaged: {said}"
                ),
            });
        }
        let count: i64 = self
            .connection
            .query_row("SELECT COUNT(*) FROM receipts NOT INDEXED", [], |row| {
                row.get(0)
            })
            .map_err(|error| {
                self.health.observe(&error, kr_ipc::now_ms().get());
                unreadable(&error.to_string())
            })?;
        Ok(u64::try_from(count).unwrap_or(0))
    }

    /// Returns how many actions this store still holds in a state recovery would resolve.
    ///
    /// An accepted intent with no dispatch marker and a dispatch marker with no authoritative
    /// outcome are what section 9's recovery rules settle. A store that still holds either has
    /// not had those rules run over it, which is a different answer from a store that has: a
    /// reader served from it is being served a session whose last actions have no ending.
    ///
    /// Every receipt's state is read from the receipts table itself and checked against the
    /// states the contract has, so a table that holds a state this build does not know is not
    /// counted as one with no unfinished work. An index that carries `state` would answer from the
    /// index, whose copy of a damaged value is as damaged, and which a table whose own pages are
    /// unreadable can leave whole. The scan reads the table once, so its cost grows with the
    /// receipts, as [`Self::len_checked`]'s does.
    ///
    /// It is a read, so the archive can ask it of a store it opened read-only.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the read fails or a stored state is not
    /// one of the contract's, which is reported to the journal's health as corruption.
    pub fn unresolved_work(&self) -> Result<u64> {
        let read = |error| faulted(&self.health, error);
        let mut statement = self
            .connection
            .prepare("SELECT state FROM receipts NOT INDEXED")
            .map_err(read)?;
        let mut rows = statement.query([]).map_err(read)?;
        let mut unresolved = 0_u64;
        while let Some(row) = rows.next().map_err(read)? {
            let state = match row.get_ref(0).map_err(read)? {
                rusqlite::types::ValueRef::Text(text) => std::str::from_utf8(text)
                    .ok()
                    .and_then(|text| parse_state(text).ok()),
                _ => None,
            };
            match state {
                Some(ReceiptState::Accepted | ReceiptState::Dispatching) => unresolved += 1,
                Some(_) => {}
                None => return Err(self.corrupt("a stored receipt state is not in the contract")),
            }
        }
        Ok(unresolved)
    }

    /// Returns true when the journal holds no receipts.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the read fails.
    pub fn is_empty(&self) -> Result<bool> {
        Ok(self.len()? == 0)
    }
}

/// Reads every receipt a connection's `receipts` table holds, as [`Journal::read`] reads one, and
/// returns how many there are, or what the first one it cannot read is.
///
/// The explicit importer asks this of a journal before it commits, so a receipt the running host
/// would refuse to read is refused there, while the journal can still be left as it was.
pub(crate) fn read_every_receipt(connection: &Connection) -> std::result::Result<u64, String> {
    let mut statement = connection
        .prepare(
            "SELECT actor_id, action_id, method, method_version, revision, state, reason,
                    payload_digest, accepted_deadline_ms, error_code, error_message, updated_at_ms
             FROM receipts",
        )
        .map_err(|error| error.to_string())?;
    let mut rows = statement.query([]).map_err(|error| error.to_string())?;
    let mut count = 0;
    while let Some(row) = rows.next().map_err(|error| error.to_string())? {
        let read = |error: rusqlite::Error| error.to_string();
        let actor: String = row.get(0).map_err(read)?;
        let action: Vec<u8> = row.get(1).map_err(read)?;
        let actor_id = ActorId::new(actor.clone())
            .map_err(|_| format!("the actor {actor:?} is not one this build reads"))?;
        let action_id = <[u8; 16]>::try_from(action.as_slice())
            .map(|bytes| ActionId::new(Uuid::from_bytes(bytes)))
            .map_err(|_| format!("an action of {actor} is not named in sixteen bytes"))?;
        RawReceipt {
            method: row.get(2).map_err(read)?,
            method_version: row.get(3).map_err(read)?,
            revision: row.get(4).map_err(read)?,
            state: row.get(5).map_err(read)?,
            reason: row.get(6).map_err(read)?,
            payload_digest: row.get(7).map_err(read)?,
            accepted_deadline_ms: row.get(8).map_err(read)?,
            error_code: row.get(9).map_err(read)?,
            error_message: row.get(10).map_err(read)?,
            updated_at_ms: row.get(11).map_err(read)?,
        }
        .into_receipt(actor_id, action_id)
        .map_err(|error| format!("a receipt of {actor} cannot be read: {error}"))?;
        count += 1;
    }
    Ok(count)
}

struct RawReceipt {
    method: String,
    method_version: i64,
    revision: i64,
    state: String,
    reason: Option<String>,
    payload_digest: Vec<u8>,
    accepted_deadline_ms: Option<i64>,
    error_code: Option<String>,
    error_message: Option<String>,
    updated_at_ms: i64,
}

impl RawReceipt {
    fn into_receipt(self, actor_id: ActorId, action_id: ActionId) -> Result<Receipt> {
        let digest = <[u8; 32]>::try_from(self.payload_digest.as_slice())
            .map_err(|_| unavailable_detail("a stored payload digest is not 32 bytes"))?;
        let error = match (self.error_code, self.error_message) {
            (Some(code), Some(message)) => {
                // A word this build does not define reads as an outcome that is not known, and the
                // message names it. The stored columns keep the word (see `write_state_keeping_the_error`).
                let reading = kr_protocol::error::CodeReading::of_text(&code).ok_or_else(|| {
                    unavailable_detail("a stored error code is not spelt as an error code")
                })?;
                Some(ProtocolError::new(
                    reading.conservative(),
                    reading.naming(&message),
                ))
            }
            _ => None,
        };
        Ok(Receipt {
            action_id,
            actor_id,
            method: MethodName::new(self.method)
                .map_err(|_| unavailable_detail("a stored method name is not valid"))?,
            method_version: method_version_from(self.method_version)?,
            revision: U64::new(u64::try_from(self.revision).unwrap_or(0)),
            state: parse_state(&self.state)?,
            reason: Nullable(self.reason.as_deref().and_then(parse_reason)),
            payload_digest: Digest256::from_bytes(digest),
            accepted_deadline_ms: Nullable(
                self.accepted_deadline_ms
                    .map(|deadline| TimestampMs::new(u64::try_from(deadline).unwrap_or(0))),
            ),
            error: Nullable(error),
            error_withheld: false,
            updated_at_ms: TimestampMs::new(u64::try_from(self.updated_at_ms).unwrap_or(0)),
        })
    }
}

/// Appends one name to a revocation's evidence, at the next position.
///
/// The position is what paging reads in order, and the key is the revision, the kind, the actor and
/// the action together: a second pass over the same revision names what it names again, and naming
/// it twice would deliver it twice. Two actors may each have used one identifier, which is why the
/// actor is part of the key rather than beside it.
///
/// It takes the connection rather than the journal so a caller can put it in a transaction with
/// whatever made the name true.
fn name_evidence(
    health: &crate::persistence::fault::JournalHealth,
    connection: &Connection,
    revision: u64,
    named: NamedAction<'_>,
) -> Result<bool> {
    let revision = i64::try_from(revision).unwrap_or(i64::MAX);
    let changed = connection
        .execute(
            "INSERT OR IGNORE INTO fence_evidence
                 (revision, position, kind, actor_id, action_id, method, state)
             VALUES (
                 ?1,
                 (SELECT COALESCE(MAX(position), 0) + 1 FROM fence_evidence WHERE revision = ?1),
                 ?2, ?3, ?4, ?5, ?6
             )",
            params![
                revision,
                named.kind,
                named.actor_id.as_str(),
                named.action_id.get().as_bytes().as_slice(),
                named.method,
                named.state
            ],
        )
        .map_err(|error| faulted(health, error))?;
    Ok(changed > 0)
}

/// One action a fence named, as the evidence row records it.
#[derive(Clone, Copy, Debug)]
struct NamedAction<'a> {
    /// Whether the fence rejected it or named it as possibly executed.
    kind: &'a str,
    /// The actor whose action it was.
    actor_id: &'a ActorId,
    /// The action.
    action_id: ActionId,
    /// The method, for a name the daemon reports to a person.
    method: Option<&'a str>,
    /// The receipt state the name was taken at.
    state: Option<&'a str>,
}

/// Returns the receipts in one state, read through the caller's own transaction.
fn identities_in(
    health: &crate::persistence::fault::JournalHealth,
    transaction: &rusqlite::Transaction<'_>,
    state: ReceiptState,
) -> Result<Vec<(ActorId, ActionId)>> {
    let mut statement = transaction
        .prepare("SELECT actor_id, action_id FROM receipts WHERE state = ?1")
        .map_err(|error| faulted(health, error))?;
    let rows = statement
        .query_map(params![state.as_str()], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?))
        })
        .map_err(|error| faulted(health, error))?;
    let mut found = Vec::new();
    for row in rows {
        let (actor, action) = row.map_err(|error| faulted(health, error))?;
        found.push((parse_actor(actor)?, parse_action(&action)?));
    }
    Ok(found)
}

fn parse_state(text: &str) -> Result<ReceiptState> {
    ReceiptState::ALL
        .iter()
        .copied()
        .find(|state| state.as_str() == text)
        .ok_or_else(|| unavailable_detail("a stored receipt state is not in the contract"))
}

fn parse_actor(value: String) -> Result<ActorId> {
    ActorId::new(value).map_err(|_| unavailable_detail("a stored actor is not valid"))
}

fn parse_action(value: &[u8]) -> Result<ActionId> {
    let bytes = <[u8; 16]>::try_from(value)
        .map_err(|_| unavailable_detail("a stored action identifier is not 16 bytes"))?;
    Ok(ActionId::new(Uuid::from_bytes(bytes)))
}

fn parse_provenance(text: &str) -> Result<ObservationProvenance> {
    ObservationProvenance::ALL
        .iter()
        .copied()
        .find(|provenance| provenance.as_str() == text)
        .ok_or_else(|| unavailable_detail("a stored observation provenance is not in the registry"))
}

fn parse_claimed_result(text: &str) -> Result<ObservedResult> {
    match text {
        "applied" => Ok(ObservedResult::Applied),
        "refused" => Ok(ObservedResult::Refused),
        "indeterminate" => Ok(ObservedResult::Indeterminate),
        _ => Err(unavailable_detail(
            "a stored observation result is not in the registry",
        )),
    }
}

fn parse_reason(text: &str) -> Option<RejectionReason> {
    [
        RejectionReason::AdmissionFailed,
        RejectionReason::Expired,
        RejectionReason::Cancelled,
        RejectionReason::Revoked,
        RejectionReason::StalePreconditions,
    ]
    .into_iter()
    .find(|reason| reason.as_str() == text)
}

const fn method_version_number(version: MethodVersion) -> u16 {
    version.0
}

fn method_version_from(value: i64) -> Result<MethodVersion> {
    u16::try_from(value)
        .map(MethodVersion)
        .map_err(|_| unavailable_detail("a stored method version is out of range"))
}

/// Builds a request identifier for a host-originated call.
#[must_use]
pub const fn request_id(value: u64) -> RequestId {
    RequestId::new(value)
}

/// Builds an action identifier from raw bytes, for tests and fixtures.
#[must_use]
pub const fn action_id_from(bytes: [u8; 16]) -> ActionId {
    ActionId::new(Uuid::from_bytes(bytes))
}

/// Turns one storage failure into a refusal, and reports it to the health seam.
///
/// Every durable path in this file goes through here, which is what makes the seam's condition a
/// fact about the store rather than a summary somebody remembered to update.
/// Creates every object of the current schema that is not already there, through `connection`.
///
/// It opens no transaction of its own, so it runs inside whichever one its caller holds: the
/// journal's own opening, and the explicit importer's single transaction, which is what lets an
/// imported journal reach the current schema in the same commit as the rows it keeps.
pub(crate) fn create_current_objects(connection: &Connection) -> rusqlite::Result<()> {
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS receipts (
                     actor_id             TEXT    NOT NULL,
                     action_id            BLOB    NOT NULL,
                     method               TEXT    NOT NULL,
                     method_version       INTEGER NOT NULL,
                     revision             INTEGER NOT NULL,
                     state                TEXT    NOT NULL,
                     reason               TEXT,
                     payload_digest       BLOB    NOT NULL,
                     subject_digest       BLOB,
                     intent               BLOB,
                     accepted_deadline_ms INTEGER,
                     created_boot         BLOB,
                     created_continuous_ms INTEGER,
                     error_code           TEXT,
                     error_message        TEXT,
                     created_at_ms        INTEGER NOT NULL,
                     updated_at_ms        INTEGER NOT NULL,
                     channel_provenance   TEXT,
                     PRIMARY KEY (actor_id, action_id)
                 );
                 CREATE INDEX IF NOT EXISTS receipts_created_at ON receipts (created_at_ms);
                 CREATE INDEX IF NOT EXISTS receipts_subject
                     ON receipts (actor_id, subject_digest, state);
                 CREATE INDEX IF NOT EXISTS receipts_action ON receipts (action_id);
                 CREATE TABLE IF NOT EXISTS observations (
                     sequence          INTEGER PRIMARY KEY AUTOINCREMENT,
                     actor_id          TEXT    NOT NULL,
                     action_id         BLOB    NOT NULL,
                     provenance        TEXT    NOT NULL,
                     subject           TEXT    NOT NULL,
                     subject_revision  INTEGER,
                     source_cursor     INTEGER,
                     claimed_result    TEXT    NOT NULL,
                     observed_at_ms    INTEGER NOT NULL
                 );
                 CREATE INDEX IF NOT EXISTS observations_action
                     ON observations (actor_id, action_id, sequence);
                 CREATE TABLE IF NOT EXISTS results (
                     actor_id  TEXT NOT NULL,
                     action_id BLOB NOT NULL,
                     result    BLOB NOT NULL,
                     PRIMARY KEY (actor_id, action_id)
                 );
                 CREATE TABLE IF NOT EXISTS receipt_events (
                     sequence       INTEGER PRIMARY KEY AUTOINCREMENT,
                     actor_id       TEXT    NOT NULL,
                     action_id      BLOB    NOT NULL,
                     revision       INTEGER NOT NULL,
                     state          TEXT    NOT NULL,
                     recorded_at_ms INTEGER NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS closure (
                     session_id BLOB PRIMARY KEY,
                     record     BLOB NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS session (
                     session_id BLOB PRIMARY KEY,
                     summary    BLOB NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS session_root (
                     session_id BLOB PRIMARY KEY,
                     root       BLOB NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS session_application (
                     session_id  BLOB PRIMARY KEY,
                     application BLOB NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS host_events (
                     sequence            INTEGER PRIMARY KEY AUTOINCREMENT,
                     kind                TEXT    NOT NULL,
                     detail              TEXT    NOT NULL,
                     output_cursor       INTEGER NOT NULL,
                     recorded_at_ms      INTEGER NOT NULL,
                     produced_boot_epoch BLOB,
                     produced_boot_ms    INTEGER
                 );
                 CREATE INDEX IF NOT EXISTS host_events_recorded_at
                     ON host_events (recorded_at_ms);
                 CREATE TABLE IF NOT EXISTS host_time (
                     id    INTEGER PRIMARY KEY CHECK (id = 1),
                     state BLOB NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS fence_evidence (
                     revision  INTEGER NOT NULL,
                     position  INTEGER NOT NULL,
                     kind      TEXT    NOT NULL,
                     actor_id  TEXT    NOT NULL,
                     action_id BLOB    NOT NULL,
                     method    TEXT,
                     state     TEXT,
                     PRIMARY KEY (revision, position)
                 );
                 CREATE UNIQUE INDEX IF NOT EXISTS fence_evidence_named
                     ON fence_evidence (revision, kind, actor_id, action_id);
                 CREATE TABLE IF NOT EXISTS fence_state (
                     id             INTEGER PRIMARY KEY CHECK (id = 1),
                     since_sequence INTEGER NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS fence_delivery (
                     revision   INTEGER PRIMARY KEY,
                     named      INTEGER NOT NULL,
                     delivered  INTEGER NOT NULL,
                     generation INTEGER NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS fence_forgotten (
                     id              INTEGER PRIMARY KEY CHECK (id = 1),
                     before_revision INTEGER NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS outbox (
                     cursor           INTEGER PRIMARY KEY AUTOINCREMENT,
                     event_id         BLOB    NOT NULL UNIQUE,
                     stream           TEXT    NOT NULL,
                     source           TEXT    NOT NULL,
                     actor_id         TEXT,
                     action_id        BLOB,
                     subject_revision INTEGER NOT NULL,
                     causal_root      BLOB,
                     causal_parent    BLOB,
                     content          TEXT    NOT NULL,
                     detail           TEXT    NOT NULL,
                     recorded_at_ms   INTEGER NOT NULL
                 );
                 CREATE INDEX IF NOT EXISTS outbox_stream ON outbox (stream, cursor);
                 CREATE TABLE IF NOT EXISTS outbox_cursors (
                     consumer  TEXT PRIMARY KEY,
                     cursor    INTEGER NOT NULL,
                     delivered INTEGER NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS journal_gaps (
                     sequence        INTEGER PRIMARY KEY AUTOINCREMENT,
                     kind            TEXT    NOT NULL,
                     detail          TEXT    NOT NULL,
                     faulted_at_ms   INTEGER NOT NULL,
                     recovered_at_ms INTEGER NOT NULL,
                     durable_through INTEGER NOT NULL,
                     resumed_at      INTEGER NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS privacy (
                     id               INTEGER PRIMARY KEY CHECK (id = 1),
                     generation       INTEGER NOT NULL,
                     enabled          INTEGER NOT NULL,
                     recorded_at_ms   INTEGER NOT NULL,
                     questions_head   INTEGER NOT NULL DEFAULT 0,
                     host_events_head INTEGER NOT NULL DEFAULT 0
                 );
                 CREATE TABLE IF NOT EXISTS owned_processes (
                     session_id BLOB PRIMARY KEY,
                     record     BLOB NOT NULL
                 );",
    )
}

/// Writes the record of the processes a session owns on `connection`.
///
/// The connection may be the journal's own or one a writer opened beside it: the table is the only
/// thing either writes.
pub(crate) fn write_owned(
    connection: &Connection,
    session_id: kr_protocol::ids::SessionId,
    record: &crate::ownership::OwnedRecord,
) -> rusqlite::Result<()> {
    let encoded = kr_cbor::to_canonical_vec(record)
        .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
    connection.execute(
        "INSERT INTO owned_processes (session_id, record) VALUES (?1, ?2)
         ON CONFLICT (session_id) DO UPDATE SET record = excluded.record",
        params![session_id.get().as_bytes().as_slice(), encoded],
    )?;
    Ok(())
}

/// Writes the privacy record a journal starts with, when it has none: privacy mode off at the first
/// generation, with nothing before it.
pub(crate) fn write_starting_privacy(
    connection: &Connection,
    now_ms: TimestampMs,
) -> rusqlite::Result<usize> {
    write_initial_privacy(connection, now_ms, 0)
}

fn write_initial_privacy(
    connection: &Connection,
    now_ms: TimestampMs,
    generation: u64,
) -> rusqlite::Result<usize> {
    connection.execute(
        "INSERT OR IGNORE INTO privacy
             (id, generation, enabled, recorded_at_ms, questions_head, host_events_head)
         VALUES (1, ?2, 0, ?1, 0, 0)",
        params![
            i64::try_from(now_ms.get()).unwrap_or(i64::MAX),
            i64::try_from(generation)
                .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?
        ],
    )
}

fn faulted(
    health: &crate::persistence::fault::JournalHealth,
    error: rusqlite::Error,
) -> WorkerError {
    health.observe(&error, kr_ipc::now_ms().get());
    WorkerError::JournalUnavailable {
        detail: kr_flush::release::describe(&error),
    }
}

/// Turns one storage failure into a refusal without a seam to report it to.
///
/// Used where the failure is a decoding failure rather than the store refusing to answer: what a
/// stored row means is this build's business, and a value it cannot read is not the store saying
/// it has stopped working.
#[cfg(any(test, feature = "testing"))]
fn parse_stream(value: &str) -> Option<kr_protocol::recovery::EventStream> {
    kr_protocol::recovery::EventStream::ALL
        .iter()
        .copied()
        .find(|stream| stream.as_str() == value)
}

#[cfg(any(test, feature = "testing"))]
fn parse_content_class(value: &str) -> Option<crate::persistence::stores::ContentClass> {
    use crate::persistence::stores::ContentClass;

    match value {
        "metadata" => Some(ContentClass::Metadata),
        "terminal" => Some(ContentClass::TerminalContent),
        "authored" => Some(ContentClass::AuthoredContent),
        "notice" => Some(ContentClass::ApplicationNotice),
        "secret" => Some(ContentClass::Secret),
        _ => None,
    }
}

fn unavailable(error: rusqlite::Error) -> WorkerError {
    WorkerError::JournalUnavailable {
        detail: kr_flush::release::describe(&error),
    }
}

/// Turns one failure of the acknowledgement's transaction into the refusal it returns.
///
/// The acknowledgement is not an essential write: a missed one is made up by the daemon's next
/// request, so a failure notes no fault. The one exception is an error that names a store that
/// cannot be trusted (a malformed database, or a file that is not one): the archive has to be
/// told, and the session may make no other write that says so, so that kind goes through
/// [`faulted`] and the fence that follows.
fn acknowledgement_failure(
    health: &crate::persistence::fault::JournalHealth,
    error: rusqlite::Error,
) -> WorkerError {
    if crate::persistence::fault::FaultKind::classify(&error)
        == crate::persistence::fault::FaultKind::Corrupt
    {
        faulted(health, error)
    } else {
        unavailable(error)
    }
}

fn unavailable_detail(detail: &str) -> WorkerError {
    WorkerError::JournalUnavailable {
        detail: detail.to_owned(),
    }
}

fn unavailable_detail_owned(detail: String) -> WorkerError {
    WorkerError::JournalUnavailable { detail }
}

/// One side effect that had no attachment to go to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostEvent {
    /// What the application asked for.
    pub kind: String,
    /// What it said, with no content a person did not ask to keep.
    pub detail: String,
    /// Where in the output stream it happened.
    pub output_cursor: u64,
    /// When the host recorded it.
    pub recorded_at_ms: TimestampMs,
}

/// Why a side effect is kept as a host event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kept {
    /// It had no destination, or its destination could not take it.
    Undelivered,
    /// Its destination is an attachment whose terminal takes no clipboard writes, so the write was
    /// sent to nobody. Only a clipboard write is ever kept for this reason.
    Declined,
}

/// The kind a clipboard write is recorded under when the terminal it was owed to takes none.
pub const CLIPBOARD_WRITE_DECLINED: &str = "clipboard_write_declined";

/// Returns the kind and the description one side effect is recorded under.
fn describe_effect(
    kind: &kr_term::sideeffect::SideEffectKind,
    kept: Kept,
) -> (&'static str, String) {
    use kr_term::sideeffect::SideEffectKind;
    match (kind, kept) {
        // What the write asked for, and not what it carried: the same description as one with no
        // destination, under a kind that says why it has none.
        (SideEffectKind::ClipboardWrite { selection, content }, Kept::Declined) => (
            CLIPBOARD_WRITE_DECLINED,
            format!("{selection:?}, {} bytes", content.len()),
        ),
        _ => describe_undelivered(kind),
    }
}

fn describe_undelivered(kind: &kr_term::sideeffect::SideEffectKind) -> (&'static str, String) {
    use kr_term::sideeffect::SideEffectKind;
    match kind {
        SideEffectKind::Bell => ("bell", String::new()),
        SideEffectKind::Notification {
            title,
            body,
            urgency,
            ..
        } => (
            "notification",
            match title {
                Some(title) => format!("{urgency:?}: {title} - {body}"),
                None => format!("{urgency:?}: {body}"),
            },
        ),
        SideEffectKind::Progress { progress } => ("progress", format!("{progress:?}")),
        // The content is not kept. Nothing has asked for it, and a durable copy of somebody's
        // clipboard with no reader is a copy nobody wanted.
        SideEffectKind::ClipboardWrite { selection, content } => (
            "clipboard_write",
            format!("{selection:?}, {} bytes", content.len()),
        ),
        SideEffectKind::ClipboardRead { selection } => ("clipboard_read", format!("{selection:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn actor() -> ActorId {
        ActorId::new("local:501").expect("an actor identifier")
    }

    fn submission(action: u8, digest: u8) -> Submission {
        Submission {
            actor_id: actor(),
            action_id: action_id_from([action; 16]),
            method: kr_protocol::method::Method::SessionClose.into(),
            method_version: MethodVersion::V1,
            payload_digest: Digest256::from_bytes([digest; 32]),
            subject_digest: Digest256::from_bytes([digest ^ 0xff; 32]),
            intent: vec![0xa0],
            accepted_deadline_ms: Some(TimestampMs::new(10_000)),
            now_ms: TimestampMs::new(1_000),
        }
    }

    fn bell(at: u64) -> kr_term::sideeffect::SideEffect {
        kr_term::sideeffect::SideEffect {
            kind: kr_term::sideeffect::SideEffectKind::Bell,
            destination: kr_term::sideeffect::SideEffectDestination::HostEvent,
            at,
        }
    }

    #[test]
    fn host_events_recorded_together_are_one_transaction_in_the_order_given() {
        let mut journal = Journal::in_memory().expect("opens");
        let effects: Vec<_> = (0..50).map(bell).collect();
        journal
            .record_host_events(effects.iter(), TimestampMs::new(7))
            .expect("records the batch");
        let recorded: Vec<u64> = journal
            .host_events()
            .expect("reads")
            .into_iter()
            .map(|event| event.output_cursor)
            .collect();
        assert_eq!(recorded, (0..50).collect::<Vec<u64>>());
        // Nothing to record is nothing recorded.
        journal
            .record_host_events(std::iter::empty(), TimestampMs::new(8))
            .expect("records nothing");
        assert_eq!(journal.host_events().expect("reads").len(), 50);

        // A batch whose fourth event the store refuses leaves none of it behind: it was one
        // transaction, and a row for each event committed on its own would have kept the first three.
        journal
            .connection
            .execute_batch(
                "CREATE TEMP TRIGGER refuse_the_fourth BEFORE INSERT ON host_events
                 WHEN NEW.output_cursor = 1003
                 BEGIN SELECT RAISE(ABORT, 'refused'); END;",
            )
            .expect("the trigger is made");
        let batch: Vec<_> = (1_000..1_006).map(bell).collect();
        journal
            .record_host_events(batch.iter(), TimestampMs::new(9))
            .expect_err("the store refuses one of them");
        assert_eq!(
            journal.host_events().expect("reads").len(),
            50,
            "none of the batch is recorded"
        );
    }

    /// KR-REQ-24.20: a journal is owed to the attention consumer from its first row, even when no
    /// daemon is there at its start, so the registration is made when the journal is created.
    #[test]
    fn a_new_journal_holds_the_attention_consumer_at_nought() {
        let journal = Journal::in_memory().expect("opens");
        let row: Option<(i64, i64)> = journal
            .connection
            .query_row(
                "SELECT cursor, delivered FROM outbox_cursors WHERE consumer = 'attention'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .expect("reads the consumer row");
        assert_eq!(row, Some((0, 0)));
    }

    /// KR-REQ-24.20: an acknowledgement failure notes no fault, except that of a store
    /// that cannot be trusted, which is what the archive has to be told.
    #[test]
    fn a_failed_acknowledgement_faults_the_journal_only_for_a_store_that_cannot_be_trusted() {
        let journal = Journal::in_memory().expect("opens");
        let failure = |code: i32, text: &str| {
            rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(code), Some(text.to_owned()))
        };
        // A busy store (5), a read-only one (8), a full one (13) and a refused constraint (19).
        for code in [5, 8, 13, 19] {
            let refused = acknowledgement_failure(&journal.health, failure(code, "refused"));
            assert_eq!(
                refused.code(),
                kr_protocol::error::ErrorCode::StorageUnavailable
            );
            assert!(
                journal.health().is_healthy(),
                "result code {code} notes no fault"
            );
            assert_eq!(journal.health().faults_opened(), 0);
        }
        // A malformed database (11) and a file that is not a database (26).
        for code in [11, 26] {
            let refused =
                acknowledgement_failure(&journal.health, failure(code, "cannot be trusted"));
            assert_eq!(
                refused.code(),
                kr_protocol::error::ErrorCode::StorageUnavailable
            );
            assert!(
                !journal.health().is_healthy(),
                "result code {code} faults the journal"
            );
        }
    }

    #[test]
    fn a_batch_the_store_refuses_records_none_of_it_and_faults_the_journal() {
        let mut journal = Journal::in_memory().expect("opens");
        journal
            .record_host_events([bell(1)].iter(), TimestampMs::new(1))
            .expect("one is recorded");
        assert!(journal.health().is_healthy());
        journal
            .connection
            .execute_batch("PRAGMA query_only = ON;")
            .expect("the store stops taking writes");
        let refused = journal
            .record_host_events([bell(2), bell(3)].iter(), TimestampMs::new(2))
            .expect_err("the store refuses the batch");
        assert_eq!(
            refused.code(),
            kr_protocol::error::ErrorCode::StorageUnavailable
        );
        assert!(
            !journal.health().is_healthy(),
            "and says so to everything that reads its condition"
        );
        journal
            .connection
            .execute_batch("PRAGMA query_only = OFF;")
            .expect("the store takes writes again");
        let recorded: Vec<u64> = journal
            .host_events()
            .expect("reads")
            .into_iter()
            .map(|event| event.output_cursor)
            .collect();
        assert_eq!(recorded, vec![1], "none of the refused batch is there");
    }

    #[test]
    fn an_accepted_intent_is_committed_before_it_is_acknowledged() {
        let mut journal = Journal::in_memory().expect("opens");
        let admission = journal.accept(&submission(1, 1)).expect("accepts");
        assert_eq!(admission.receipt.state, ReceiptState::Accepted);
        assert!(!admission.deduplicated);
        assert!(!admission.receipt.state.has_dispatch_marker());
        let stored = journal
            .read(actor(), action_id_from([1; 16]))
            .expect("reads")
            .expect("present");
        assert_eq!(stored, admission.receipt);
    }

    #[test]
    fn an_exact_retry_returns_the_retained_receipt_with_its_original_deadline() {
        let mut journal = Journal::in_memory().expect("opens");
        let first = journal.accept(&submission(2, 7)).expect("accepts");
        let mut retry = submission(2, 7);
        retry.now_ms = TimestampMs::new(9_000);
        retry.accepted_deadline_ms = Some(TimestampMs::new(99_000));
        let second = journal.accept(&retry).expect("deduplicates");
        assert!(second.deduplicated);
        assert_eq!(second.receipt, first.receipt);
        assert_eq!(
            second.receipt.accepted_deadline_ms.as_ref(),
            Some(&TimestampMs::new(10_000)),
            "a retry never receives a new deadline"
        );
    }

    #[test]
    fn a_reused_identifier_with_a_different_payload_is_a_conflict() {
        let mut journal = Journal::in_memory().expect("opens");
        journal.accept(&submission(3, 1)).expect("accepts");
        assert!(matches!(
            journal.accept(&submission(3, 2)),
            Err(WorkerError::IdConflict { .. })
        ));
    }

    #[test]
    fn a_dispatch_marker_cannot_become_a_rejection() {
        let mut journal = Journal::in_memory().expect("opens");
        journal.accept(&submission(4, 1)).expect("accepts");
        journal
            .mark_dispatching(actor(), action_id_from([4; 16]), TimestampMs::new(1_100))
            .expect("marks");
        assert!(matches!(
            journal.reject(
                actor(),
                action_id_from([4; 16]),
                RejectionReason::Cancelled,
                None,
                TimestampMs::new(1_200)
            ),
            Err(WorkerError::InvalidArgument(_))
        ));
    }

    #[test]
    fn a_marker_without_an_outcome_becomes_unknown_after_a_restart() {
        let mut journal = Journal::in_memory().expect("opens");
        journal.accept(&submission(5, 1)).expect("accepts");
        journal
            .mark_dispatching(actor(), action_id_from([5; 16]), TimestampMs::new(1_100))
            .expect("marks");
        let resolved = journal
            .resolve_unfinished_dispatches(TimestampMs::new(2_000))
            .expect("resolves");
        assert_eq!(resolved, 1);
        let receipt = journal
            .read(actor(), action_id_from([5; 16]))
            .expect("reads")
            .expect("present");
        assert_eq!(receipt.state, ReceiptState::Unknown);
        assert!(receipt.state.has_dispatch_marker());
        assert_eq!(
            receipt.error.as_ref().map(|error| error.code),
            Some(ErrorCode::OutcomeUnknown)
        );
    }

    #[test]
    fn an_unknown_outcome_can_still_be_reconciled_but_never_rejected() {
        let mut journal = Journal::in_memory().expect("opens");
        journal.accept(&submission(6, 1)).expect("accepts");
        journal
            .mark_dispatching(actor(), action_id_from([6; 16]), TimestampMs::new(1_100))
            .expect("marks");
        journal
            .resolve_unfinished_dispatches(TimestampMs::new(2_000))
            .expect("resolves");
        let reconciled = journal
            .settle(
                actor(),
                action_id_from([6; 16]),
                ReceiptState::Applied,
                None,
                None,
                TimestampMs::new(3_000),
            )
            .expect("reconciles");
        assert_eq!(reconciled.state, ReceiptState::Applied);
    }

    /// KR-REQ-09.07: a receipt kept under a word that a later build wrote reads as an outcome that is
    /// not known with the word named, and a settlement that sets no error of its own leaves the
    /// kept code and message exactly as they were: what a reader makes of a word is never written
    /// back over it.
    #[test]
    fn a_receipt_kept_under_a_word_no_build_here_defines_reads_and_keeps_its_word_when_settled() {
        let mut journal = Journal::in_memory().expect("opens");
        journal.accept(&submission(7, 1)).expect("accepts");
        journal
            .mark_dispatching(actor(), action_id_from([7; 16]), TimestampMs::new(1_100))
            .expect("marks");
        journal
            .resolve_unfinished_dispatches(TimestampMs::new(2_000))
            .expect("resolves");
        journal
            .connection
            .execute(
                "UPDATE receipts SET error_code = 'A_CODE_FROM_A_LATER_BUILD',
                        error_message = 'the worker restarted'",
                [],
            )
            .expect("writes the word of a later build");
        let kept = |journal: &Journal| -> (Option<String>, Option<String>) {
            journal
                .connection
                .query_row(
                    "SELECT error_code, error_message FROM receipts WHERE action_id = ?1",
                    params![[7u8; 16].as_slice()],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .expect("the columns read")
        };
        let before = kept(&journal);
        assert_eq!(before.0.as_deref(), Some("A_CODE_FROM_A_LATER_BUILD"));

        let read = journal.read(actor(), action_id_from([7; 16]));
        assert!(matches!(read, Ok(Some(_))), "{read:?}");
        let error = read
            .expect("reads")
            .expect("present")
            .error
            .0
            .expect("an error");
        assert_eq!(error.code, ErrorCode::OutcomeUnknown);
        assert!(error.message.starts_with("the worker restarted"));
        assert!(
            error.message.contains("A_CODE_FROM_A_LATER_BUILD"),
            "{}",
            error.message
        );

        let settled = journal.record_observation_settling(
            &actor(),
            &kr_protocol::action::ActionObservation {
                action_id: action_id_from([7; 16]),
                provenance: kr_protocol::action::ObservationProvenance::AuthoritativeInterface,
                subject: "agent.approval:upstream-request".to_owned(),
                subject_revision: Nullable::null(),
                source_cursor: Nullable::null(),
                claimed_result: kr_protocol::action::ObservedResult::Refused,
                observed_at_ms: TimestampMs::new(3_000),
            },
            None,
            None,
        );
        assert!(
            matches!(&settled, Ok(receipt) if receipt.state == ReceiptState::Refused),
            "{settled:?}"
        );
        assert_eq!(kept(&journal), before, "the kept code and message stand");
    }

    #[test]
    fn a_receipt_survives_reopening_the_journal() {
        let directory = std::env::temp_dir().join(format!("kr-journal-{}", kr_ipc::new_uuid()));
        std::fs::create_dir_all(&directory).expect("directory");
        let path = directory.join("session.sqlite");
        {
            let mut journal = Journal::open(&path).expect("opens");
            journal.accept(&submission(7, 3)).expect("accepts");
            journal
                .mark_dispatching(actor(), action_id_from([7; 16]), TimestampMs::new(1_100))
                .expect("marks");
        }
        let mut reopened = Journal::open(&path).expect("reopens");
        assert_eq!(
            reopened
                .resolve_unfinished_dispatches(TimestampMs::new(5_000))
                .expect("resolves"),
            1
        );
        let receipt = reopened
            .read(actor(), action_id_from([7; 16]))
            .expect("reads")
            .expect("present");
        assert_eq!(receipt.state, ReceiptState::Unknown);
        assert_eq!(receipt.revision.get(), 3);
        std::fs::remove_dir_all(&directory).ok();
    }

    /// The recovery asks for the write lock when it begins, under the connection's wait, so a
    /// writer that holds the file is waited for. A recovery that read first and asked for the lock
    /// at its first write was refused at once, with no wait, by the same writer.
    ///
    /// The writer lets go from the recovery's own wait, so the recovery has met the held lock
    /// whenever the case passes, and no clock or thread decides the order. The case has no helper
    /// to join: the writer's connection belongs to the journal's busy handler, which gives it up
    /// when the journal drops on any path, and the recovery's wait ends at its second refusal.
    #[test]
    fn the_recovery_waits_for_a_writer_that_holds_the_file_and_is_not_refused() {
        let (path, directory) = a_journal_file();
        let mut journal = Journal::open(&path).expect("opens");
        journal.accept(&submission(9, 1)).expect("accepts");
        journal
            .mark_dispatching(actor(), action_id_from([9; 16]), TimestampMs::new(1_100))
            .expect("marks");
        let let_go =
            let_go_when_the_wait_begins(&mut journal.connection, holding_the_write_lock(&path));
        let recovered = journal.resolve_unfinished_dispatches(TimestampMs::new(2_000));
        let let_go = let_go.try_recv();
        assert!(
            matches!(let_go, Ok(Ok(()))),
            "the recovery waited for the held write lock and the writer let it go: {let_go:?}, \
             and the recovery said {recovered:?}"
        );
        assert!(
            matches!(recovered, Ok(1)),
            "the recovery moves its one receipt once the writer has let go: {recovered:?}"
        );
        drop(journal);
        std::fs::remove_dir_all(&directory).ok();
    }

    #[test]
    fn records_older_than_the_retention_period_are_removed() {
        let mut journal = Journal::in_memory().expect("opens");
        journal.accept(&submission(8, 1)).expect("accepts");
        assert_eq!(journal.prune(TimestampMs::new(1_500)).expect("prunes"), 0);
        // Past the wall-clock period, and still kept: this boot wrote the record moments ago, so
        // a window that would admit its original request can still be live. A clock pushed thirty
        // days forward does not make a record from five seconds ago thirty days old.
        assert_eq!(
            journal
                .prune(TimestampMs::new(RETENTION_MS + 2_000))
                .expect("prunes"),
            0
        );
        assert!(!journal.is_empty().expect("counts"));
        // Once the record's continuous reading is older than the longest window this host issues,
        // no window can admit the original request any more and the wall-clock period decides.
        journal
            .connection
            .execute(
                "UPDATE receipts SET created_continuous_ms = ?1",
                params![continuous_floor() - 1],
            )
            .expect("ages the record");
        assert_eq!(journal.prune(TimestampMs::new(1_500)).expect("prunes"), 0);
        assert_eq!(
            journal
                .prune(TimestampMs::new(RETENTION_MS + 2_000))
                .expect("prunes"),
            1
        );
        assert!(journal.is_empty().expect("counts"));
    }

    #[test]
    fn a_record_from_an_earlier_boot_needs_no_window_guard() {
        let mut journal = Journal::in_memory().expect("opens");
        journal.accept(&submission(9, 1)).expect("accepts");
        // The windows a host issues live in its memory, so a host that has restarted can admit
        // nothing through them. The record's continuous reading belongs to a clock that is gone.
        journal
            .connection
            .execute("UPDATE receipts SET created_boot = 'an-earlier-boot'", [])
            .expect("moves the record to an earlier boot");
        assert_eq!(
            journal
                .prune(TimestampMs::new(RETENTION_MS + 2_000))
                .expect("prunes"),
            1
        );
    }

    /// The two columns that say where in the order of a boot a row was decided, as the columns of
    /// a table list them.
    const EVIDENCE_COLUMNS: [&str; 2] = ["produced_boot_epoch BLOB", "produced_boot_ms INTEGER"];

    /// A journal file in a folder of its own, and the folder.
    fn a_journal_file() -> (std::path::PathBuf, std::path::PathBuf) {
        let directory = std::env::temp_dir().join(format!("kr-journal-{}", kr_ipc::new_uuid()));
        std::fs::create_dir_all(&directory).expect("directory");
        (directory.join("session.sqlite"), directory)
    }

    #[test]
    fn the_attention_reader_requires_committed_launch_privacy() {
        use crate::privacy::{PrivacyGeneration, PrivacyMode};
        let (path, directory) = a_journal_file();
        let mut writer = Journal::for_launch(Some(&path), 0, None).expect("writer");
        writer
            .connection
            .execute("DELETE FROM privacy", [])
            .expect("remove privacy");
        assert!(
            writer.attention_reader(PrivacyMode::new()).is_err(),
            "the reader accepted absent privacy"
        );
        writer
            .record_privacy(1, false, kr_ipc::now_ms())
            .expect("privacy");
        for mode in [
            PrivacyMode::restored(PrivacyGeneration::new(7), false),
            PrivacyMode::restored(PrivacyGeneration::new(1), true),
        ] {
            assert!(
                writer.attention_reader(mode).is_err(),
                "the reader accepted another privacy state"
            );
        }
        let reader = writer
            .attention_reader(PrivacyMode::restored(PrivacyGeneration::new(1), false))
            .expect("reader")
            .expect("durable");
        assert!(
            reader
                .connection
                .is_readonly(rusqlite::MAIN_DB)
                .expect("access")
        );
        assert!(!std::sync::Arc::ptr_eq(&writer.health, &reader.health));
        assert!(reader.connection.is_autocommit());
        writer
            .record_privacy(2, true, kr_ipc::now_ms())
            .expect("transition");
        assert_eq!(
            reader
                .read_privacy()
                .expect("privacy")
                .expect("record")
                .generation,
            2
        );
        assert!(reader.connection.is_autocommit());
        drop((reader, writer));
        std::fs::remove_dir_all(directory).expect("remove");
    }

    #[test]
    fn a_matching_name_cannot_validate_another_sqlite_handle() {
        let (path, directory) = a_journal_file();
        #[cfg(unix)]
        let connection = {
            let original = Connection::open(&path).expect("original");
            std::fs::rename(&path, directory.join("old")).expect("move original");
            original
        };
        #[cfg(windows)]
        let connection = Connection::open(directory.join("other")).expect("other");
        let file = std::fs::File::create_new(&path).expect("named");
        let id = crate::broker::image::FileIdentity::of_file(&file).expect("identity");
        let launch = LaunchFile {
            path,
            device: id.device,
            inode: id.inode,
        };
        launch.check().expect("the name still matches");
        assert!(
            launch.check_reader(&connection).is_err(),
            "the name hid a different SQLite handle"
        );
        drop((connection, file));
        std::fs::remove_dir_all(directory).expect("remove");
    }

    /// The columns of a table as a connection sees them, each as its name and declared type, in
    /// order.
    fn columns_in(connection: &Connection, table: &str) -> Vec<String> {
        let mut statement = connection
            .prepare("SELECT name || ' ' || type FROM pragma_table_info(?1) ORDER BY cid")
            .expect("prepares");
        statement
            .query_map(params![table], |row| row.get::<_, String>(0))
            .expect("reads")
            .collect::<std::result::Result<Vec<_>, _>>()
            .expect("the columns")
    }

    /// The columns of a table of a journal file.
    fn columns_of(path: &std::path::Path, table: &str) -> Vec<String> {
        columns_in(&Connection::open(path).expect("the file opens"), table)
    }

    /// The columns of a table that say where in the order of a boot a row was decided.
    fn evidence_columns_of(path: &std::path::Path, table: &str) -> Vec<String> {
        columns_of(path, table)
            .into_iter()
            .filter(|column| column.starts_with("produced_"))
            .collect()
    }

    /// Takes one evidence column off a table of a journal file, when it is there.
    fn without_the_evidence_column(path: &std::path::Path, table: &str, column: &str) {
        if evidence_columns_of(path, table)
            .iter()
            .any(|found| found.starts_with(column))
        {
            Connection::open(path)
                .expect("the file opens")
                .execute_batch(&format!("ALTER TABLE {table} DROP COLUMN {column};"))
                .expect("the column is gone, as an earlier build left the table");
        }
    }

    /// Takes the evidence columns off a table of a journal file, as a release that wrote none left
    /// it.
    fn without_the_evidence_columns(path: &std::path::Path, table: &str) {
        for column in ["produced_boot_epoch", "produced_boot_ms"] {
            without_the_evidence_column(path, table, column);
        }
    }

    /// Writes what a producer of a row writes into its two columns, through a connection of the
    /// test's own.
    fn stamp(
        path: &std::path::Path,
        table: &str,
        sequence: i64,
        epoch: Option<Vec<u8>>,
        ms: Option<i64>,
    ) {
        Connection::open(path)
            .expect("the file opens")
            .execute(
                &format!(
                    "UPDATE {table} SET produced_boot_epoch = ?1, produced_boot_ms = ?2
                     WHERE sequence = ?3"
                ),
                params![epoch, ms, sequence],
            )
            .expect("the row takes its evidence");
    }

    /// A boot's identity as the column keeps it.
    fn epoch(value: u64) -> Option<Vec<u8>> {
        Some(value.to_be_bytes().to_vec())
    }

    /// What a reader found, as the numbers and the failure's text, so that a case compares it.
    fn as_numbers(
        found: Result<Option<StoredEvidence>>,
    ) -> std::result::Result<Option<(u64, u64)>, String> {
        found
            .map(|evidence| evidence.map(|evidence| (evidence.boot_epoch(), evidence.boot_ms())))
            .map_err(|error| error.to_string())
    }

    #[test]
    fn two_columns_are_evidence_only_when_both_are_there_and_the_epoch_is_eight_bytes() {
        let found = StoredEvidence::from_columns(epoch(0x0102), Some(9));
        assert_eq!(
            found.map(|evidence| (evidence.boot_epoch(), evidence.boot_ms())),
            Some((0x0102, 9)),
            "the epoch is read big-endian and the reading as it is"
        );
        assert_eq!(StoredEvidence::from_columns(epoch(0x0102), None), None);
        assert_eq!(StoredEvidence::from_columns(None, Some(9)), None);
        assert_eq!(StoredEvidence::from_columns(None, None), None);
        for length in [0, 1, 7, 9, 16] {
            assert_eq!(
                StoredEvidence::from_columns(Some(vec![1; length]), Some(9)),
                None,
                "an epoch of {length} bytes is no evidence"
            );
        }
    }

    /// A negative reading cannot have come from the order counter, so a row that holds one has no
    /// evidence, and a reading of nought is a reading.
    #[test]
    fn a_negative_reading_is_no_evidence_and_nought_is_a_reading() {
        for negative in [-1, i64::MIN] {
            assert_eq!(
                StoredEvidence::from_columns(epoch(0x0102), Some(negative)),
                None,
                "a reading of {negative} is no evidence"
            );
        }
        assert_eq!(
            StoredEvidence::from_columns(epoch(0x0102), Some(0))
                .map(|evidence| (evidence.boot_epoch(), evidence.boot_ms())),
            Some((0x0102, 0)),
            "the counter's first reading is evidence"
        );

        let mut journal = Journal::in_memory().expect("opens");
        journal
            .record_host_events([bell(1), bell(2)].iter(), TimestampMs::new(7))
            .expect("records two host events");
        let held = |sequence: i64, ms: i64| {
            journal
                .connection
                .execute(
                    "UPDATE host_events
                     SET produced_boot_epoch = ?1, produced_boot_ms = ?2 WHERE sequence = ?3",
                    params![0x0102_u64.to_be_bytes().to_vec(), ms, sequence],
                )
                .expect("the row takes its columns");
        };
        held(1, -1);
        held(2, 0);
        assert_eq!(
            as_numbers(journal.host_event_evidence(1)),
            Ok(None),
            "a row that holds a negative reading reads as no evidence"
        );
        assert_eq!(
            as_numbers(journal.host_event_evidence(2)),
            Ok(Some((0x0102, 0))),
            "and a row that holds nought reads as evidence"
        );
    }

    #[test]
    fn an_earlier_journal_gets_the_two_evidence_columns_once_and_keeps_its_rows_without_them() {
        let (path, directory) = a_journal_file();
        {
            let mut journal = Journal::open(&path).expect("a journal");
            assert_eq!(
                evidence_columns_of(&path, "host_events"),
                EVIDENCE_COLUMNS,
                "a journal this build makes has both columns"
            );
            journal
                .record_host_events([bell(1), bell(2)].iter(), TimestampMs::new(7))
                .expect("records two host events");
        }
        without_the_evidence_columns(&path, "host_events");
        assert_eq!(
            evidence_columns_of(&path, "host_events"),
            Vec::<String>::new(),
            "the control: the file is as an earlier build left it"
        );

        let opened = Journal::open(&path);
        assert!(
            opened.is_ok(),
            "the earlier journal opens: {:?}",
            opened.as_ref().err()
        );
        let journal = opened.expect("opened");
        assert_eq!(
            evidence_columns_of(&path, "host_events"),
            EVIDENCE_COLUMNS,
            "opening added both columns, each once, with no default and no constraint"
        );
        assert_eq!(
            journal.host_events().expect("reads").len(),
            2,
            "the rows the journal held are still there"
        );
        let unstamped: i64 = journal
            .connection
            .query_row(
                "SELECT COUNT(*) FROM host_events
                 WHERE produced_boot_epoch IS NULL AND produced_boot_ms IS NULL",
                [],
                |row| row.get(0),
            )
            .expect("counts");
        assert_eq!(unstamped, 2, "each old row holds neither column");
        assert_eq!(as_numbers(journal.host_event_evidence(1)), Ok(None));
        assert_eq!(as_numbers(journal.host_event_evidence(2)), Ok(None));
        let version: i64 = journal
            .connection
            .query_row("SELECT version FROM schema_version", [], |row| row.get(0))
            .expect("a version");
        assert_eq!(
            version, 8,
            "adding the columns moves no version: an earlier release opens the journal as it did"
        );
        drop(journal);

        stamp(&path, "host_events", 2, epoch(0x0102), Some(5));
        let again = Journal::open(&path);
        assert!(
            again.is_ok(),
            "a journal that has the columns opens: {:?}",
            again.as_ref().err()
        );
        let again = again.expect("opened");
        assert_eq!(
            evidence_columns_of(&path, "host_events"),
            EVIDENCE_COLUMNS,
            "opening again adds nothing"
        );
        assert_eq!(
            as_numbers(again.host_event_evidence(2)),
            Ok(Some((0x0102, 5))),
            "a stamped row keeps its stamp across the open"
        );
        assert_eq!(as_numbers(again.host_event_evidence(1)), Ok(None));
        drop(again);
        std::fs::remove_dir_all(&directory).ok();
    }

    #[test]
    fn a_host_event_row_with_one_column_filled_or_a_short_epoch_reads_as_no_evidence() {
        let mut journal = Journal::in_memory().expect("opens");
        journal
            .record_host_events(
                (1..=5).map(bell).collect::<Vec<_>>().iter(),
                TimestampMs::new(7),
            )
            .expect("records five host events");
        assert_eq!(
            columns_in(&journal.connection, "host_events")
                .into_iter()
                .filter(|column| column.starts_with("produced_"))
                .collect::<Vec<_>>(),
            EVIDENCE_COLUMNS,
            "a journal this build makes has both columns"
        );
        let set = |sequence: i64, epoch: Option<Vec<u8>>, ms: Option<i64>| {
            journal
                .connection
                .execute(
                    "UPDATE host_events
                     SET produced_boot_epoch = ?1, produced_boot_ms = ?2 WHERE sequence = ?3",
                    params![epoch, ms, sequence],
                )
                .expect("the row takes its columns");
        };
        set(1, epoch(0x0102), Some(5));
        set(2, epoch(0x0102), None);
        set(3, None, Some(5));
        set(4, Some(vec![0, 0, 0, 0, 0, 0, 1]), Some(5));
        set(5, Some(vec![0, 0, 0, 0, 0, 0, 0, 0, 1]), Some(5));
        assert_eq!(
            as_numbers(journal.host_event_evidence(1)),
            Ok(Some((0x0102, 5))),
            "a row with both columns reads as evidence"
        );
        assert_eq!(
            as_numbers(journal.host_event_evidence(2)),
            Ok(None),
            "an epoch with no reading is no evidence"
        );
        assert_eq!(
            as_numbers(journal.host_event_evidence(3)),
            Ok(None),
            "a reading with no epoch is no evidence"
        );
        assert_eq!(
            as_numbers(journal.host_event_evidence(4)),
            Ok(None),
            "an epoch of seven bytes is no evidence"
        );
        assert_eq!(
            as_numbers(journal.host_event_evidence(5)),
            Ok(None),
            "an epoch of nine bytes is no evidence"
        );
        assert_eq!(
            as_numbers(journal.host_event_evidence(99)),
            Ok(None),
            "a sequence with no row has none"
        );
        assert!(
            journal.host_event(2).expect("reads").is_some(),
            "the reader of the event itself serves a row whatever its columns hold"
        );
    }

    #[test]
    fn a_journal_a_newer_build_wrote_is_refused_before_any_column_is_added() {
        let (path, directory) = a_journal_file();
        drop(Journal::open(&path).expect("a journal"));
        without_the_evidence_columns(&path, "host_events");
        Connection::open(&path)
            .expect("the file opens")
            .execute(
                "UPDATE schema_version SET version = ?1",
                params![SCHEMA_VERSION + 1],
            )
            .expect("the file says a newer build wrote it");
        let before = std::fs::read(&path).expect("the file reads");
        let columns = columns_of(&path, "host_events");

        let opened = Journal::open(&path);
        assert!(
            matches!(opened, Err(WorkerError::JournalUnavailable { .. })),
            "a journal a newer build wrote is refused"
        );
        assert_eq!(
            columns_of(&path, "host_events"),
            columns,
            "and the refusal added no column to it"
        );
        assert_eq!(
            std::fs::read(&path).expect("the file reads"),
            before,
            "and left the file as it was"
        );
        std::fs::remove_dir_all(&directory).ok();
    }

    #[test]
    fn a_file_that_is_not_a_journal_is_reported_and_left_as_it_was() {
        let (path, directory) = a_journal_file();
        let held = b"this file is not a database, and nothing here may replace it".repeat(100);
        std::fs::write(&path, &held).expect("the file is written");

        let opened = Journal::open(&path);
        assert!(
            matches!(opened, Err(WorkerError::JournalUnavailable { .. })),
            "a file that is not a journal is reported as one that cannot be opened"
        );
        assert_eq!(
            std::fs::read(&path).expect("the file reads"),
            held,
            "and what it holds is kept"
        );
        std::fs::remove_dir_all(&directory).ok();
    }

    #[test]
    fn a_closed_journal_without_the_columns_reads_no_evidence() {
        let (path, directory) = a_journal_file();
        {
            let mut journal = Journal::open(&path).expect("a journal");
            journal
                .record_host_events([bell(1), bell(2)].iter(), TimestampMs::new(7))
                .expect("records two host events");
        }
        assert_eq!(
            evidence_columns_of(&path, "host_events"),
            EVIDENCE_COLUMNS,
            "a journal this build wrote has both columns"
        );
        stamp(&path, "host_events", 1, epoch(0x0102), Some(5));
        {
            let closed = Journal::open_read_only(&path).expect("the closed journal opens");
            assert_eq!(
                as_numbers(closed.host_event_evidence(1)),
                Ok(Some((0x0102, 5))),
                "the control: a closed journal that has the columns gives a stamped row's evidence"
            );
        }

        without_the_evidence_column(&path, "host_events", "produced_boot_ms");
        {
            let closed = Journal::open_read_only(&path).expect("the closed journal opens");
            assert_eq!(
                as_numbers(closed.host_event_evidence(1)),
                Ok(None),
                "a closed journal that has the epoch column and not the reading's has none"
            );
        }

        without_the_evidence_columns(&path, "host_events");
        let closed = Journal::open_read_only(&path).expect("the closed journal opens");
        assert_eq!(
            as_numbers(closed.host_event_evidence(1)),
            Ok(None),
            "a closed journal an earlier release wrote has no evidence for the row"
        );
        assert_eq!(as_numbers(closed.host_event_evidence(2)), Ok(None));
        assert!(
            closed.host_event(1).expect("reads").is_some(),
            "and the row itself is read as before"
        );
        drop(closed);
        std::fs::remove_dir_all(&directory).ok();
    }

    /// The question ledger of the session whose journal is at `path`, opened as the worker opens
    /// it: beside the journal, in the same file.
    fn the_ledger(path: &std::path::Path) -> crate::questions::store::Store {
        crate::questions::store::Store::open(
            Some(path),
            kr_protocol::ids::SessionId::new(kr_ipc::new_uuid()),
            kr_protocol::ids::SessionEpoch::V1,
        )
        .expect("a ledger")
    }

    /// A connection of the test's own holding the write lock of the file at `path`, until it is
    /// dropped.
    fn holding_the_write_lock(path: &std::path::Path) -> Connection {
        let holder = Connection::open(path).expect("the file opens");
        holder
            .execute_batch("BEGIN IMMEDIATE")
            .expect("the write lock is held");
        holder
    }

    /// Makes `waiter` let `holder` go when it first waits for another connection's lock: the busy
    /// handler commits `holder`, which ends its hold, and asks for one more attempt. A second
    /// refusal ends the wait, so the wait cannot go on for ever. The handler replaces the
    /// connection's own wait.
    ///
    /// Returns the end that carries how the commit went. It carries nothing if `waiter` never
    /// waits, as a begin that is refused with no wait never does.
    fn let_go_when_the_wait_begins(
        waiter: &mut Connection,
        holder: Connection,
    ) -> std::sync::mpsc::Receiver<rusqlite::Result<()>> {
        let (said, outcome) = std::sync::mpsc::channel();
        let mut holder = Some(holder);
        waiter
            .busy_handler(Some(move |_attempt: i32| match holder.take() {
                Some(holder) => {
                    let ended = holder.execute_batch("COMMIT");
                    let again = ended.is_ok();
                    let _ = said.send(ended);
                    again
                }
                None => false,
            }))
            .expect("a busy handler is set");
        outcome
    }

    #[test]
    fn a_journal_that_has_both_evidence_columns_opens_while_another_connection_holds_the_write_lock()
     {
        let (path, _directory) = a_journal_file();
        drop(Journal::open(&path).expect("a journal"));
        assert_eq!(
            evidence_columns_of(&path, "host_events"),
            EVIDENCE_COLUMNS,
            "the control: the journal has both columns"
        );
        let _holder = holding_the_write_lock(&path);
        let opened = Journal::open(&path);
        assert!(
            opened.is_ok(),
            "an open that finds both columns takes no write lock: {:?}",
            opened.as_ref().err()
        );
    }

    #[test]
    fn a_ledger_that_has_both_evidence_columns_opens_while_another_connection_holds_the_write_lock()
    {
        let (path, _directory) = a_journal_file();
        drop(Journal::open(&path).expect("a journal"));
        drop(the_ledger(&path));
        assert_eq!(
            evidence_columns_of(&path, "question_events"),
            EVIDENCE_COLUMNS,
            "the control: the feed has both columns"
        );
        let _holder = holding_the_write_lock(&path);
        let opened = crate::questions::store::Store::open(
            Some(&path),
            kr_protocol::ids::SessionId::new(kr_ipc::new_uuid()),
            kr_protocol::ids::SessionEpoch::V1,
        );
        assert!(
            opened.is_ok(),
            "an open that finds both columns takes no write lock: {:?}",
            opened.as_ref().err()
        );
    }

    /// Adds `count` transitions to a ledger's feed through a connection of the test's own, each as
    /// a ledger of an earlier release wrote one: four columns, none of them evidence.
    fn transitions_of_an_earlier_ledger(path: &std::path::Path, count: usize) {
        let connection = Connection::open(path).expect("the file opens");
        for _ in 0..count {
            connection
                .execute(
                    "INSERT INTO question_events (kind, question_id, record, recorded_at_ms)
                     VALUES ('question.created', ?1, x'a0', 1)",
                    params![[3_u8; 16].as_slice()],
                )
                .expect("the feed takes the transition");
        }
    }

    #[test]
    fn a_ledger_adds_the_two_evidence_columns_to_its_feed_once_and_keeps_its_rows_without_them() {
        let (path, directory) = a_journal_file();
        drop(Journal::open(&path).expect("a journal"));
        drop(the_ledger(&path));
        assert_eq!(
            evidence_columns_of(&path, "question_events"),
            EVIDENCE_COLUMNS,
            "a ledger this build makes has both columns on its feed"
        );
        transitions_of_an_earlier_ledger(&path, 2);
        without_the_evidence_columns(&path, "question_events");
        assert_eq!(
            evidence_columns_of(&path, "question_events"),
            Vec::<String>::new(),
            "the control: the feed is as an earlier ledger left it"
        );

        let opened = crate::questions::store::Store::open(
            Some(&path),
            kr_protocol::ids::SessionId::new(kr_ipc::new_uuid()),
            kr_protocol::ids::SessionEpoch::V1,
        );
        assert!(
            opened.is_ok(),
            "the earlier ledger opens: {:?}",
            opened.as_ref().err()
        );
        drop(opened);
        assert_eq!(
            evidence_columns_of(&path, "question_events"),
            EVIDENCE_COLUMNS,
            "opening added both columns, each once"
        );
        let journal = Journal::open(&path).expect("the journal opens");
        assert_eq!(as_numbers(journal.question_event_evidence(1)), Ok(None));
        assert_eq!(as_numbers(journal.question_event_evidence(2)), Ok(None));
        let version: i64 = journal
            .connection
            .query_row("SELECT version FROM question_schema", [], |row| row.get(0))
            .expect("a version");
        assert_eq!(
            version, 1,
            "adding the columns moves no version: an earlier release opens the ledger as it did"
        );
        drop(journal);

        stamp(&path, "question_events", 2, epoch(0x0304), Some(11));
        let again = crate::questions::store::Store::open(
            Some(&path),
            kr_protocol::ids::SessionId::new(kr_ipc::new_uuid()),
            kr_protocol::ids::SessionEpoch::V1,
        );
        assert!(
            again.is_ok(),
            "a ledger that has the columns opens: {:?}",
            again.as_ref().err()
        );
        drop(again);
        assert_eq!(
            evidence_columns_of(&path, "question_events"),
            EVIDENCE_COLUMNS,
            "opening again adds nothing"
        );
        let journal = Journal::open(&path).expect("the journal opens");
        assert_eq!(
            as_numbers(journal.question_event_evidence(2)),
            Ok(Some((0x0304, 11))),
            "a stamped transition keeps its stamp across the open"
        );
        assert_eq!(as_numbers(journal.question_event_evidence(1)), Ok(None));
        drop(journal);
        std::fs::remove_dir_all(&directory).ok();
    }

    #[test]
    fn a_question_transition_with_one_column_filled_or_a_short_epoch_reads_as_no_evidence() {
        let (path, directory) = a_journal_file();
        let journal = Journal::open(&path).expect("a journal");
        drop(the_ledger(&path));
        assert_eq!(
            evidence_columns_of(&path, "question_events"),
            EVIDENCE_COLUMNS,
            "a ledger this build makes has both columns on its feed"
        );
        transitions_of_an_earlier_ledger(&path, 4);
        stamp(&path, "question_events", 1, epoch(0x0304), Some(11));
        stamp(&path, "question_events", 2, epoch(0x0304), None);
        stamp(&path, "question_events", 3, None, Some(11));
        stamp(
            &path,
            "question_events",
            4,
            Some(vec![0, 0, 0, 0, 0, 0, 3]),
            Some(11),
        );
        assert_eq!(
            as_numbers(journal.question_event_evidence(1)),
            Ok(Some((0x0304, 11))),
            "a transition with both columns reads as evidence"
        );
        assert_eq!(
            as_numbers(journal.question_event_evidence(2)),
            Ok(None),
            "an epoch with no reading is no evidence"
        );
        assert_eq!(
            as_numbers(journal.question_event_evidence(3)),
            Ok(None),
            "a reading with no epoch is no evidence"
        );
        assert_eq!(
            as_numbers(journal.question_event_evidence(4)),
            Ok(None),
            "an epoch of seven bytes is no evidence"
        );
        assert_eq!(
            as_numbers(journal.question_event_evidence(99)),
            Ok(None),
            "a sequence with no row has none"
        );

        // The two tables number their rows apart, and each reader reads its own.
        let mut journal = journal;
        journal
            .record_host_events([bell(1)].iter(), TimestampMs::new(7))
            .expect("records a host event");
        stamp(&path, "host_events", 1, epoch(0x0102), Some(5));
        assert_eq!(
            as_numbers(journal.host_event_evidence(1)),
            Ok(Some((0x0102, 5))),
            "a host event reads its own table's evidence"
        );
        assert_eq!(
            as_numbers(journal.question_event_evidence(1)),
            Ok(Some((0x0304, 11))),
            "and a question transition reads its own"
        );
        drop(journal);
        std::fs::remove_dir_all(&directory).ok();
    }

    #[test]
    fn a_ledger_of_a_newer_version_is_refused_before_any_column_is_added() {
        let (path, directory) = a_journal_file();
        drop(Journal::open(&path).expect("a journal"));
        drop(the_ledger(&path));
        without_the_evidence_columns(&path, "question_events");
        Connection::open(&path)
            .expect("the file opens")
            .execute("UPDATE question_schema SET version = 2", [])
            .expect("the file says a newer build wrote the ledger");
        let before = std::fs::read(&path).expect("the file reads");
        let columns = columns_of(&path, "question_events");

        let opened = crate::questions::store::Store::open(
            Some(&path),
            kr_protocol::ids::SessionId::new(kr_ipc::new_uuid()),
            kr_protocol::ids::SessionEpoch::V1,
        );
        assert!(opened.is_err(), "a ledger a newer build wrote is refused");
        assert_eq!(
            columns_of(&path, "question_events"),
            columns,
            "and the refusal added no column to its feed"
        );
        assert_eq!(
            std::fs::read(&path).expect("the file reads"),
            before,
            "and left the file as it was"
        );
        std::fs::remove_dir_all(&directory).ok();
    }

    #[test]
    fn a_closed_journal_without_the_question_columns_reads_no_evidence() {
        let (path, directory) = a_journal_file();
        drop(Journal::open(&path).expect("a journal"));
        {
            let closed = Journal::open_read_only(&path).expect("the closed journal opens");
            assert_eq!(
                as_numbers(closed.question_event_evidence(1)),
                Ok(None),
                "a closed journal whose ledger never made its feed has no evidence for a transition"
            );
        }
        drop(the_ledger(&path));
        assert_eq!(
            evidence_columns_of(&path, "question_events"),
            EVIDENCE_COLUMNS,
            "a ledger this build makes has both columns on its feed"
        );
        transitions_of_an_earlier_ledger(&path, 1);
        stamp(&path, "question_events", 1, epoch(0x0304), Some(11));
        {
            let closed = Journal::open_read_only(&path).expect("the closed journal opens");
            assert_eq!(
                as_numbers(closed.question_event_evidence(1)),
                Ok(Some((0x0304, 11))),
                "the control: a closed journal whose feed has the columns gives a stamped \
                 transition's evidence"
            );
        }

        without_the_evidence_column(&path, "question_events", "produced_boot_ms");
        {
            let closed = Journal::open_read_only(&path).expect("the closed journal opens");
            assert_eq!(
                as_numbers(closed.question_event_evidence(1)),
                Ok(None),
                "a closed journal whose feed has the epoch column and not the reading's has none"
            );
        }

        without_the_evidence_columns(&path, "question_events");
        let closed = Journal::open_read_only(&path).expect("the closed journal opens");
        assert_eq!(
            as_numbers(closed.question_event_evidence(1)),
            Ok(None),
            "a closed journal an earlier release wrote has no evidence for the transition"
        );
        assert_eq!(
            closed.question_events_head().expect("reads"),
            1,
            "and its feed is read as before"
        );
        drop(closed);
        std::fs::remove_dir_all(&directory).ok();
    }

    /// Every source file of this crate, with its text.
    fn this_crates_sources() -> Vec<(std::path::PathBuf, String)> {
        fn walk(directory: &std::path::Path, found: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(directory).expect("a source directory") {
                let path = entry.expect("a directory entry").path();
                if path.is_dir() {
                    walk(&path, found);
                } else if path.extension().is_some_and(|extension| extension == "rs") {
                    found.push(path);
                }
            }
        }
        let mut paths = Vec::new();
        walk(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut paths,
        );
        paths
            .into_iter()
            .map(|path| {
                let text = std::fs::read_to_string(&path).expect("a source file");
                (path, text)
            })
            .collect()
    }

    /// A source's characters with its comments, string literals and character literals blanked, one
    /// character for each of the source's, so that an offset in one is the same place in the other.
    /// What is left is the code, whose braces and attributes mean what they say.
    fn code_of(text: &str) -> Vec<char> {
        lexed(text).0
    }

    /// A source's string literals, each as the text it holds, in the order they stand: a normal
    /// literal with its escapes read as the compiler reads them, and a raw literal as it is
    /// written.
    fn string_literals(text: &str) -> Vec<String> {
        let chars: Vec<char> = text.chars().collect();
        lexed(text)
            .1
            .into_iter()
            .map(|(span, raw)| {
                let written: String = chars[span].iter().collect();
                if raw { written } else { unescaped(&written) }
            })
            .collect()
    }

    /// The text that a normal string literal holds, from the text between its quotes: its escapes
    /// read as the compiler reads them, and a backslash that ends a line taking the line break and
    /// the white space after it. An escape that Rust does not have stays as it is written.
    fn unescaped(written: &str) -> String {
        let mut text = String::with_capacity(written.len());
        let mut chars = written.chars().peekable();
        while let Some(c) = chars.next() {
            if c != '\\' {
                text.push(c);
                continue;
            }
            match chars.next() {
                Some('n') => text.push('\n'),
                Some('r') => text.push('\r'),
                Some('t') => text.push('\t'),
                Some('0') => text.push('\0'),
                Some(quoted @ ('\\' | '\'' | '"')) => text.push(quoted),
                Some('x') => {
                    let digits: String = chars.by_ref().take(2).collect();
                    text.push(u8::from_str_radix(&digits, 16).map_or('?', char::from));
                }
                Some('u') if chars.peek() == Some(&'{') => {
                    chars.next();
                    // Underscores may stand among the digits.
                    let digits: String = chars
                        .by_ref()
                        .take_while(|&c| c != '}')
                        .filter(|&c| c != '_')
                        .collect();
                    text.push(
                        u32::from_str_radix(&digits, 16)
                            .ok()
                            .and_then(char::from_u32)
                            .unwrap_or('?'),
                    );
                }
                Some('\n' | '\r') => {
                    while chars.peek().is_some_and(|c| c.is_whitespace()) {
                        chars.next();
                    }
                }
                Some(other) => {
                    text.push('\\');
                    text.push(other);
                }
                None => text.push('\\'),
            }
        }
        text
    }

    /// A source's code, as [`code_of`] gives it, and the span of each string literal's text between
    /// its quotes, with whether the literal is raw.
    fn lexed(text: &str) -> (Vec<char>, Vec<(std::ops::Range<usize>, bool)>) {
        let chars: Vec<char> = text.chars().collect();
        let mut code = chars.clone();
        let mut literals = Vec::new();
        let mut blank = |from: usize, to: usize| {
            for c in &mut code[from..to.min(chars.len())] {
                if *c != '\n' {
                    *c = ' ';
                }
            }
        };
        let is_word = |c: char| c.is_alphanumeric() || c == '_';
        let mut at = 0;
        while at < chars.len() {
            let next = chars.get(at + 1).copied();
            if chars[at] == '/' && next == Some('/') {
                let end = (at..chars.len())
                    .find(|&i| chars[i] == '\n')
                    .unwrap_or(chars.len());
                blank(at, end);
                at = end;
            } else if chars[at] == '/' && next == Some('*') {
                let (mut depth, mut end) = (0_usize, at);
                while end < chars.len() {
                    if chars[end] == '/' && chars.get(end + 1) == Some(&'*') {
                        depth += 1;
                        end += 2;
                    } else if chars[end] == '*' && chars.get(end + 1) == Some(&'/') {
                        depth -= 1;
                        end += 2;
                        if depth == 0 {
                            break;
                        }
                    } else {
                        end += 1;
                    }
                }
                blank(at, end);
                at = end;
            } else if chars[at] == 'r'
                && (at == 0 || !is_word(chars[at - 1]) || chars[at - 1] == 'b')
                && matches!(next, Some('"' | '#'))
                && {
                    let hashes = chars[at + 1..].iter().take_while(|&&c| c == '#').count();
                    chars.get(at + 1 + hashes) == Some(&'"')
                }
            {
                let hashes = chars[at + 1..].iter().take_while(|&&c| c == '#').count();
                let mut end = at + 2 + hashes;
                while end < chars.len()
                    && !(chars[end] == '"'
                        && (1..=hashes).all(|k| chars.get(end + k) == Some(&'#')))
                {
                    end += 1;
                }
                literals.push((at + 2 + hashes..end.min(chars.len()), true));
                end = (end + 1 + hashes).min(chars.len());
                blank(at, end);
                at = end;
            } else if chars[at] == '"' {
                let mut end = at + 1;
                while end < chars.len() && chars[end] != '"' {
                    end += if chars[end] == '\\' { 2 } else { 1 };
                }
                literals.push((at + 1..end.min(chars.len()), false));
                end = (end + 1).min(chars.len());
                blank(at, end);
                at = end;
            } else if chars[at] == '\'' && (next == Some('\\') || chars.get(at + 2) == Some(&'\''))
            {
                // A character literal, and not a lifetime.
                let mut end = if next == Some('\\') { at + 3 } else { at + 2 };
                while end < chars.len() && chars[end] != '\'' {
                    end += 1;
                }
                end = (end + 1).min(chars.len());
                blank(at, end);
                at = end;
            } else {
                at += 1;
            }
        }
        (code, literals)
    }

    /// Where the item that follows an attribute begins its body, when it is a module: the offset of
    /// its opening brace, or none for a module that is declared and kept in a file of its own. Other
    /// attributes may stand between, and so may a visibility. An item that is not a module has no
    /// body here.
    fn test_module_body(code: &[char], mut at: usize) -> Option<Option<usize>> {
        let skip_space = |at: &mut usize| {
            while code.get(*at).is_some_and(|c| c.is_whitespace()) {
                *at += 1;
            }
        };
        let word_at = |at: usize, word: &str| {
            code[at..].starts_with(&word.chars().collect::<Vec<_>>())
                && !code
                    .get(at + word.len())
                    .is_some_and(|c| c.is_alphanumeric() || *c == '_')
        };
        skip_space(&mut at);
        while code.get(at) == Some(&'#') && code.get(at + 1) == Some(&'[') {
            let mut depth = 0_usize;
            while at < code.len() {
                match code[at] {
                    '[' => depth += 1,
                    ']' => {
                        depth -= 1;
                        if depth == 0 {
                            at += 1;
                            break;
                        }
                    }
                    _ => {}
                }
                at += 1;
            }
            skip_space(&mut at);
        }
        if word_at(at, "pub") {
            at += 3;
            skip_space(&mut at);
            if code.get(at) == Some(&'(') {
                while at < code.len() && code[at] != ')' {
                    at += 1;
                }
                at += 1;
                skip_space(&mut at);
            }
        }
        if !word_at(at, "mod") {
            return None;
        }
        let open = (at..code.len()).find(|&i| code[i] == '{' || code[i] == ';')?;
        Some((code[open] == '{').then_some(open))
    }

    /// The production part of a source: the whole of it but the bodies of its test modules. A test
    /// module may stand anywhere in a file, and what follows it is shipped code.
    fn production_part(text: &str) -> String {
        let code = code_of(text);
        let chars: Vec<char> = text.chars().collect();
        let attribute: Vec<char> = "#[cfg(test)]".chars().collect();
        let mut kept = String::new();
        let (mut copied, mut from) = (0, 0);
        while let Some(found) = (from..code.len()).find(|&i| code[i..].starts_with(&attribute)) {
            from = found + attribute.len();
            let Some(Some(open)) = test_module_body(&code, from) else {
                continue;
            };
            let mut depth = 0_usize;
            let mut end = open;
            while end < code.len() {
                match code[end] {
                    '{' => depth += 1,
                    '}' => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
                end += 1;
            }
            kept.extend(&chars[copied..found]);
            copied = (end + 1).min(chars.len());
            from = copied;
        }
        kept.extend(&chars[copied..]);
        kept
    }

    /// Where the quoted text that begins at the start of `rest` ends, just after its closing quote:
    /// text in single or double quotes or backticks, in which a doubled quote stays inside, and a
    /// name in brackets, which ends at the first closing bracket. None when `rest` does not begin
    /// with a quote or no closing quote follows.
    fn quoted_end(rest: &str) -> Option<usize> {
        let quote = rest
            .chars()
            .next()
            .filter(|c| matches!(c, '\'' | '"' | '`' | '['))?;
        let closer = if quote == '[' { ']' } else { quote };
        let mut at = quote.len_utf8();
        while let Some(next) = rest[at..].find(closer) {
            at += next + closer.len_utf8();
            if quote != '[' && rest[at..].starts_with(closer) {
                at += quote.len_utf8();
            } else {
                return Some(at);
            }
        }
        None
    }

    /// `text`, the text of one statement, with its SQL comments replaced by a space: `/* ... */`,
    /// and `--` up to the end of the line. An opener with no closer after it is plain text, and
    /// text in quotes or a name in brackets holds no comment.
    fn without_comments(text: &str) -> String {
        let mut kept = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(first) = rest.chars().next() {
            if let Some(close) = quoted_end(rest) {
                kept.push_str(&rest[..close]);
                rest = &rest[close..];
            } else if let Some((_, after)) = rest
                .strip_prefix("/*")
                .and_then(|inside| inside.split_once("*/"))
            {
                rest = after;
                kept.push(' ');
            } else if let Some(after) = rest.strip_prefix("--") {
                rest = after.split_once('\n').map_or("", |(_, after)| after);
                kept.push(' ');
            } else {
                kept.push(first);
                rest = &rest[first.len_utf8()..];
            }
        }
        kept
    }

    /// One name of a statement, read at `at`: bare, or in double quotes, backticks or brackets,
    /// with the backslash that a quote or a line continuation carries inside a string literal, and
    /// the spaces after it, passed over. It gives the name and where it ends.
    fn name_at(text: &str, mut at: usize) -> Option<(&str, usize)> {
        let rest = |at: usize| &text[at..];
        while rest(at).starts_with(['\\', ' ']) {
            at += 1;
        }
        let closer = match rest(at).chars().next()? {
            '"' => Some('"'),
            '`' => Some('`'),
            '\'' => Some('\''),
            '[' => Some(']'),
            _ => None,
        };
        if closer.is_some() {
            at += 1;
        }
        let length = rest(at)
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(rest(at).len());
        let name = &text[at..at + length];
        let mut end = at + length;
        if let Some(closer) = closer {
            while rest(end).starts_with('\\') {
                end += 1;
            }
            end += usize::from(rest(end).starts_with(closer));
        }
        (!name.is_empty()).then_some((name, end))
    }

    /// A table that a statement text names after a verb: its name, or none where the name is built
    /// when the statement is made (a placeholder, or a name that stands outside the text), and
    /// where the name ends.
    struct Named {
        name: Option<String>,
        end: usize,
    }

    /// Where a name that is built when the statement is made ends, when one begins at `at`: it is a
    /// placeholder in braces, or it is what the text leaves for the program to add.
    fn built_name_at(text: &str, mut at: usize) -> Option<usize> {
        let skip = |mut at: usize| {
            while text[at..].starts_with(['\\', ' ']) {
                at += 1;
            }
            at
        };
        at = skip(at);
        at = skip(at + usize::from(text[at..].starts_with(['"', '`', '\'', '['])));
        let rest = &text[at..];
        (rest.is_empty() || rest.starts_with('{'))
            .then(|| rest.find('}').map_or(text.len(), |close| at + close + 1))
    }

    /// The table that the statement text from `at` names, after the action of an `UPDATE OR
    /// <action>` and the `IF EXISTS` of a `DROP TABLE`, with or without a schema before the name.
    fn table_after(text: &str, mut at: usize) -> Option<Named> {
        let skip = |mut at: usize| {
            while text[at..].starts_with(['\\', ' ']) {
                at += 1;
            }
            at
        };
        at = skip(at);
        if let Some(action) = text[at..].strip_prefix("or ") {
            let word: String = action
                .chars()
                .take_while(char::is_ascii_alphabetic)
                .collect();
            if ["replace", "ignore", "abort", "fail", "rollback"].contains(&word.as_str()) {
                at = skip(at + 3 + word.len());
            }
        }
        if text[at..].starts_with("if exists ") {
            at = skip(at + "if exists ".len());
        }
        if let Some(end) = built_name_at(text, at) {
            return Some(Named { name: None, end });
        }
        let (first, end) = name_at(text, at)?;
        let dot = end + (text[end..].len() - text[end..].trim_start_matches(' ').len());
        if text[dot..].starts_with('.') {
            if let Some(end) = built_name_at(text, dot + 1) {
                return Some(Named { name: None, end });
            }
            let (name, end) = name_at(text, dot + 1)?;
            return Some(Named {
                name: Some(name.to_owned()),
                end,
            });
        }
        Some(Named {
            name: Some(first.to_owned()),
            end,
        })
    }

    /// The offsets in `text` just after `lead` where it stands as a verb: a space, a quote, a
    /// backtick, a bracket or the backslash of an escaped quote comes next, so a name may follow
    /// at once.
    fn verbs_after<'a>(text: &'a str, lead: &'a str) -> impl Iterator<Item = usize> + 'a {
        text.match_indices(lead)
            .map(move |(at, _)| at + lead.len())
            .filter(|&after| {
                text[after..]
                    .chars()
                    .next()
                    .is_some_and(|next| matches!(next, ' ' | '"' | '`' | '\'' | '[' | '\\'))
            })
    }

    /// The tables that a statement in `text` updates, deletes or replaces rows of, or drops: an
    /// `UPDATE` (with an `OR <action>` or without), a `DELETE FROM`, a `REPLACE INTO` (which
    /// `INSERT OR REPLACE INTO` holds), an `INSERT INTO` (with an `OR <action>` or without) that
    /// carries an `ON CONFLICT` clause before the statement ends, a `DROP TABLE`, and an `ALTER
    /// TABLE` that drops a column, or whose table is built at run time and that does not add one.
    /// Each is named in the text, or is none where the name is built when the statement is made.
    /// The table is named bare, with a schema (spaces may stand around the dot), or quoted in any
    /// of the three ways SQLite reads, and a quote or a bracket may follow the verb at once. A
    /// comment or a line continuation may stand before the name. The statement ends at a semicolon
    /// or where another statement begins.
    fn tables_changed(statement: &str) -> Vec<Option<String>> {
        let stripped = without_comments(statement);
        let mut text = stripped
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        if stripped.ends_with(char::is_whitespace) {
            // A name that the program adds after the text stands after this space.
            text.push(' ');
        }
        let ends_at =
            |after: usize| {
                let rest = &text[after..];
                let begins = [
                    "insert ", "delete ", "replace ", "create ", "drop ", "alter ",
                ];
                rest.char_indices()
                    .find(|&(at, c)| {
                        c == ';'
                            || (rest[..at].chars().next_back().is_none_or(|before| {
                                !before.is_ascii_alphanumeric() && before != '_'
                            }) && begins.iter().any(|word| rest[at..].starts_with(word)))
                    })
                    .map_or(rest.len(), |(at, _)| at)
            };
        let mut changed = Vec::new();
        for lead in ["update", "delete from", "replace into", "drop table"] {
            changed.extend(
                verbs_after(&text, lead)
                    .filter_map(|after| table_after(&text, after))
                    .map(|named| named.name),
            );
        }
        for lead in [
            "insert into",
            "insert or replace into",
            "insert or ignore into",
            "insert or abort into",
            "insert or fail into",
            "insert or rollback into",
        ] {
            changed.extend(
                verbs_after(&text, lead)
                    .filter_map(|after| table_after(&text, after))
                    .filter(|named| {
                        text[named.end..named.end + ends_at(named.end)].contains("on conflict")
                    })
                    .map(|named| named.name),
            );
        }
        for after in verbs_after(&text, "alter table") {
            let Some(named) = table_after(&text, after) else {
                continue;
            };
            let action: String = text[named.end..]
                .trim_start_matches([' ', '\\', '"', '`', '\'', ']'])
                .chars()
                .take_while(char::is_ascii_alphabetic)
                .collect();
            let changes = if named.name.is_some() {
                action == "drop" || action == "rename"
            } else {
                action != "add"
            };
            if changes {
                changed.push(named.name);
            }
        }
        changed
    }

    /// Whether a statement in `text` updates, deletes, replaces or drops what `table` holds, or
    /// drops the table: what [`tables_changed`] reads, for the one table. A statement whose table
    /// is built when it is made (a `{table}` in a format string, a constant in one, or a name that
    /// the program adds after the text) is none of any table's here: the scan of a source refuses
    /// it, but at one site.
    fn changes_a_row_of(text: &str, table: &str) -> bool {
        tables_changed(text)
            .iter()
            .any(|name| name.as_deref() == Some(table))
    }

    /// The one statement of production text that names its table at run time and is allowed to:
    /// the receipt journal's prune, which runs one `DELETE` over each table of a list that stands
    /// in front of it, in the file at the path. The list names none of the two event tables.
    const RUN_TIME_SITE: (&str, &str) = (
        "src/journal.rs",
        "DELETE FROM {table} WHERE (actor_id, action_id) IN ({SELECT})",
    );

    /// The names in the list that the one allowed site walks: the string literals of the array in
    /// the `for table in [...]` loop that stands in front of the site's statement, in lower case.
    /// Empty when the text holds no such statement, when the loop does not stand right before it,
    /// when the call that holds the statement does not end right after its text (an argument
    /// could name the table in another way), when an element of the list is not a string literal,
    /// and when a name is not a bare one (letters, digits and underscores).
    fn run_time_site_tables(production: &str) -> Vec<String> {
        let Some(site) = production.find(RUN_TIME_SITE.1) else {
            return Vec::new();
        };
        let Some(loop_at) = production[..site].rfind("for table in [") else {
            return Vec::new();
        };
        let list_at = loop_at + "for table in ".len();
        let Some(close) = production[list_at..].find(']') else {
            return Vec::new();
        };
        if site - loop_at > 400 || list_at + close > site {
            return Vec::new();
        }
        // The loop's table is the one the statement names: nothing but the loop's own brace and
        // the call that holds the statement stands between the list and the statement's text.
        let between: String = production[list_at + close..site]
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        if between != "]{transaction.execute(&format!(\"" {
            return Vec::new();
        }
        // And the call that holds the text ends right after it: an argument that stands after the
        // text could name the table in another way.
        let after: String = production[site + RUN_TIME_SITE.1.len()..]
            .chars()
            .filter(|c| !c.is_whitespace())
            .take(3)
            .collect();
        if after != "\")," {
            return Vec::new();
        }
        // Every element of the list is a string literal: nothing but literals, commas and white
        // space stands between its brackets.
        let list = &production[list_at..=list_at + close];
        let code: String = code_of(list)
            .into_iter()
            .filter(|c| !c.is_whitespace() && *c != ',')
            .collect();
        if code != "[]" {
            return Vec::new();
        }
        // Each name is a bare one: a schema, a quote or a bracket in a literal names a table that
        // SQLite reads under another name.
        let names = string_literals(list);
        if !names.iter().all(|name| {
            !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        }) {
            return Vec::new();
        }
        // SQLite compares the names of tables without regard to case.
        names.into_iter().map(|name| name.to_lowercase()).collect()
    }

    /// Whether `path` ends in the site's file, by its path components and whichever separator the
    /// path holds, so that a path of a Windows checkout reads as one of a Unix checkout does.
    fn is_the_site_file(path: &str) -> bool {
        let parts: Vec<&str> = path
            .split(['/', '\\'])
            .filter(|part| !part.is_empty())
            .collect();
        parts.ends_with(&RUN_TIME_SITE.0.split('/').collect::<Vec<_>>())
    }

    /// What the scan refuses in the production text of the source at `path`, each as a sentence: a
    /// statement in one of its string literals that changes a row of one of the two event tables
    /// or drops one, and a statement of that kind that names its table at run time, but at the one
    /// site that is allowed to, as it stands, once, with a list of tables that holds neither of
    /// the two. A comment is stripped only inside the text of one literal. The scan reads each
    /// literal alone, so a table name that the program joins from two literals, such as
    /// `"host_" + "events"`, is a limit of it.
    fn refused_in(path: &str, production: &str) -> Vec<String> {
        let site = run_time_site_tables(production);
        let site_stands = is_the_site_file(path)
            && production.matches(RUN_TIME_SITE.1).count() == 1
            && !site.is_empty()
            && site
                .iter()
                .all(|name| !["host_events", "question_events"].contains(&name.as_str()));
        let mut refused = Vec::new();
        for literal in string_literals(production) {
            let changed = tables_changed(&literal);
            for table in ["host_events", "question_events"] {
                if changed.iter().any(|name| name.as_deref() == Some(table)) {
                    refused.push(format!(
                        "{path} updates, deletes, replaces or drops a row of {table}: {literal:?}"
                    ));
                }
            }
            if changed.contains(&None) && !(site_stands && literal == RUN_TIME_SITE.1) {
                refused.push(format!(
                    "{path} names the table of a changing statement at run time: {literal:?}"
                ));
            }
        }
        refused
    }

    #[test]
    fn stored_evidence_is_built_only_by_from_columns() {
        let sources = this_crates_sources();
        assert!(sources.len() > 100, "the scan reads the crate's sources");
        let journal = sources
            .iter()
            .find(|(path, _)| path.ends_with("src/journal.rs"))
            .map(|(_, text)| production_part(text))
            .expect("the journal's source");
        let implementation = journal
            .split("impl StoredEvidence {")
            .nth(1)
            .and_then(|rest| rest.split("\n}\n").next())
            .expect("the type's implementation is in the journal's production text");
        assert_eq!(
            implementation.matches("Self {").count(),
            1,
            "the implementation holds one struct literal"
        );
        assert!(
            implementation
                .split("fn from_columns")
                .nth(1)
                .is_some_and(|builder| builder.contains("Self {")),
            "and it is the one in `from_columns`"
        );
        for (path, text) in &sources {
            let production = production_part(text);
            let literals = production.matches("StoredEvidence {").count();
            let allowed = if path.ends_with("src/journal.rs") {
                2
            } else {
                0
            };
            assert_eq!(
                literals,
                allowed,
                "{} names the type's braces {literals} times: the definition and the \
                 implementation header in the journal, and nowhere else",
                path.display()
            );
        }
    }

    #[test]
    fn no_production_statement_changes_a_row_of_the_two_event_tables() {
        let sources = this_crates_sources();
        assert!(sources.len() > 100, "the scan reads the crate's sources");
        let production_of = |name: &str| {
            sources
                .iter()
                .find(|(path, _)| path.ends_with(name))
                .map(|(_, text)| production_part(text))
                .unwrap_or_else(|| panic!("{name} is in the tree"))
        };
        // The control: the scan sees the statements that write each table, which are inserts.
        assert!(
            production_of("src/journal.rs").contains("INSERT INTO host_events"),
            "the journal's production text holds the insert of a host event"
        );
        assert!(
            production_of("src/questions/store.rs").contains("INSERT INTO question_events"),
            "the ledger's production text holds the insert of a question transition"
        );
        // The control for the one site that names its table at run time: its list is read from
        // the journal's production text, and it names neither of the two tables.
        let site = run_time_site_tables(&production_of("src/journal.rs"));
        assert!(
            !site.is_empty(),
            "the allowed site's list of tables is read from the journal's production text"
        );
        for table in ["host_events", "question_events"] {
            assert!(
                !site.iter().any(|name| name == table),
                "the allowed site's list names {table}: {site:?}"
            );
        }
        for (path, text) in &sources {
            let refused = refused_in(&path.to_string_lossy(), &production_part(text));
            assert!(refused.is_empty(), "{refused:?}");
        }
    }

    #[test]
    fn a_comment_opener_inside_a_string_hides_no_statement_that_follows_it() {
        let source = "fn made() { let g = \"/*\"; db.execute(\"DELETE FROM host_events\"); }\n";
        assert!(
            !refused_in("src/planted.rs", source).is_empty(),
            "a statement after a string that holds a comment opener is read"
        );
        // The closer in another string further on does not close it: a comment is stripped only
        // inside the text of one statement, never across the source.
        let closed_later = "fn made() { let open = \"/*\"; db.execute(\"DELETE FROM host_events\"); \
                            let close = \"*/\"; }\n";
        assert!(
            !refused_in("src/planted.rs", closed_later).is_empty(),
            "a statement between a string that holds an opener and one that holds a closer is read"
        );
        // The control: a comment that is closed hides what stands inside it and nothing more.
        let closed = "fn made() { db.execute(\"SELECT 1 /* DELETE FROM host_events */\"); }\n";
        assert!(
            refused_in("src/planted.rs", closed).is_empty(),
            "a statement inside a closed comment is not a statement"
        );
        // An opener with no closer after it is plain text, and the statement text goes on.
        for statement in [
            "/* DELETE FROM host_events",
            "SELECT 1; /* UPDATE host_events SET kind = 'x'",
        ] {
            assert!(
                changes_a_row_of(statement, "host_events"),
                "{statement:?} changes a row"
            );
        }
    }

    #[test]
    fn a_source_that_holds_a_comment_opener_in_a_string_is_scanned_to_its_end() {
        let sources = this_crates_sources();
        let (path, text) = sources
            .iter()
            .find(|(path, _)| path.ends_with("src/broker/prepare.rs"))
            .expect("the broker's source");
        let path = path.to_string_lossy();
        let production = production_part(text);
        let opener = production
            .find("\"/*\"")
            .expect("the source holds a comment opener as a string");
        assert!(
            !production[opener..].contains("*/"),
            "and no closer follows it, so a reading that takes the opener for a comment drops the \
             rest of the file"
        );
        assert!(
            refused_in(&path, &production).is_empty(),
            "the control: the file as it is holds no refused statement"
        );
        let after = opener + "\"/*\"".len();
        let planted = format!(
            "{}; db.execute(\"DELETE FROM host_events\"){}",
            &production[..after],
            &production[after..]
        );
        assert!(
            !refused_in(&path, &planted).is_empty(),
            "a statement planted after the string in a copy of the file is seen"
        );
    }

    #[test]
    fn a_statement_is_read_through_the_escapes_and_quotes_of_its_literal() {
        // A normal literal holds what its escapes say, and the scan reads that text.
        for source in [
            "fn made() { db.execute(\"DELETE FROM\\nhost_events\"); }\n",
            "fn made() { db.execute(\"UPDATE\\thost_events SET kind = 'x'\"); }\n",
            "fn made() { db.execute(\"DELETE\\nFROM host_events\"); }\n",
            "fn made() { db.execute(\"DELETE FROM \\\n                host_events\"); }\n",
            "fn made() { db.execute(\"SELECT 1 -- note\\nDELETE FROM host_events\"); }\n",
            "fn made() { db.execute(\"DELETE FROM\\x20host_events\"); }\n",
            "fn made() { db.execute(\"DELETE FROM\\u{20}host_events\"); }\n",
            // Rust lets underscores stand among the digits of a unicode escape.
            "fn made() { db.execute(\"DELETE FROM\\u{2_0}host_events\"); }\n",
            "fn made() { db.execute(\"DELETE FROM\\u{00_2_0}host_events\"); }\n",
            "fn made() { db.execute(\"DELETE FROM \\\"host_events\\\"\"); }\n",
            // A raw literal is read as written, and a real line break in it ends a comment.
            "fn made() { db.execute(r\"SELECT 1 -- note\nDELETE FROM host_events\"); }\n",
            "fn made() { db.execute(r#\"DELETE FROM \"host_events\"\"#); }\n",
        ] {
            assert!(
                !refused_in("src/planted.rs", source).is_empty(),
                "{source:?} changes a row"
            );
        }
        // The same text in a raw literal keeps its backslashes: `\n` ends no comment and no
        // word, so it is no statement of the kinds the scan refuses.
        for source in [
            "fn made() { db.execute(r\"SELECT 1 -- note\\nDELETE FROM host_events\"); }\n",
            "fn made() { db.execute(r\"DELETE FROM\\nhost_events\"); }\n",
            "fn made() { db.execute(\"SELECT 1 -- note; DELETE FROM host_events\"); }\n",
        ] {
            assert!(
                refused_in("src/planted.rs", source).is_empty(),
                "{source:?} is no statement that changes a row"
            );
        }
        // Text in SQL quotes holds no comment: a `--` or a `/*` in it ends nothing.
        for source in [
            "fn made() { db.execute(\"SELECT '--'; DELETE FROM host_events\"); }\n",
            "fn made() { db.execute(\"SELECT '/*'; DELETE FROM host_events\"); }\n",
            "fn made() { db.execute(\"SELECT \\\"--\\\"; UPDATE host_events SET kind = 'x'\"); }\n",
            "fn made() { db.execute(\"SELECT 'it''s --'; DELETE FROM host_events\"); }\n",
            // SQLite reads a name in brackets as quoted text.
            "fn made() { db.execute(\"SELECT 1 AS [--]; DELETE FROM host_events\"); }\n",
            "fn made() { db.execute(\"SELECT 1 AS [/*]; DELETE FROM host_events\"); }\n",
        ] {
            assert!(
                !refused_in("src/planted.rs", source).is_empty(),
                "{source:?} changes a row"
            );
        }
        assert!(
            refused_in(
                "src/planted.rs",
                "fn made() { db.execute(\"SELECT 'a' -- it's; DELETE FROM host_events\"); }\n"
            )
            .is_empty(),
            "while a comment that follows quoted text still ends at the end of its line"
        );
        assert!(
            refused_in(
                "src/planted.rs",
                "fn made() { db.execute(\"SELECT [a] -- it's; DELETE FROM host_events\"); }\n"
            )
            .is_empty(),
            "and so does one that follows a name in brackets"
        );
    }

    #[test]
    fn a_verb_that_a_quote_or_a_bracket_follows_still_names_its_table() {
        for statement in [
            "UPDATE\"host_events\" SET kind = 'x'",
            "DELETE FROM\"host_events\" WHERE sequence = 1",
            "UPDATE[host_events] SET kind = 'x'",
            "UPDATE`host_events` SET kind = 'x'",
            "DELETE FROM[host_events] WHERE sequence = 1",
            "REPLACE INTO\"host_events\" (kind) VALUES ('a')",
            "INSERT INTO\"host_events\" (kind) VALUES ('a') ON CONFLICT (sequence) DO NOTHING",
            "UPDATE\\\"host_events\\\" SET kind = 'x'",
            "UPDATE OR REPLACE\"host_events\" SET kind = 'x'",
            // SQLite reads a name in single quotes too.
            "UPDATE 'host_events' SET kind = 'x'",
            "DELETE FROM 'host_events' WHERE sequence = 1",
            "DELETE FROM'host_events'",
            "UPDATE main.'host_events' SET kind = 'x'",
            "REPLACE INTO 'host_events' (kind) VALUES ('a')",
            "INSERT INTO 'host_events' (kind) VALUES ('a') ON CONFLICT (sequence) DO NOTHING",
        ] {
            assert!(
                changes_a_row_of(statement, "host_events"),
                "{statement:?} changes a row"
            );
        }
        for statement in [
            "UPDATE 'host_events_archive' SET kind = 'x'",
            "DELETE FROM 'question_events' WHERE sequence = 1",
            "UPDATE\"host_events_archive\" SET kind = 'x'",
            "DELETE FROM[question_events] WHERE sequence = 1",
            "UPDATE\"privacy\" SET host_events_head = 4",
            "INSERT INTO\"host_events\" (kind) VALUES ('a')",
        ] {
            assert!(
                !changes_a_row_of(statement, "host_events"),
                "{statement:?} changes no row of host_events"
            );
        }
        assert!(
            !refused_in(
                "src/planted.rs",
                "fn made() { db.execute(\"UPDATE[host_events] SET kind = 'x'\"); }\n"
            )
            .is_empty(),
            "and the scan of a source refuses it"
        );
    }

    #[test]
    fn dropping_a_table_or_a_column_of_the_two_event_tables_is_refused() {
        for table in ["host_events", "question_events"] {
            for statement in [
                format!("DROP TABLE {table}"),
                format!("drop table if exists {table}"),
                format!("DROP TABLE main.{table}"),
                format!("DROP TABLE \"{table}\""),
                format!("DROP TABLE[{table}]"),
                format!("ALTER TABLE {table} DROP COLUMN produced_boot_ms"),
                format!("ALTER TABLE {table} DROP produced_boot_ms"),
                format!("alter table main.\"{table}\" drop column produced_boot_ms"),
                format!("SELECT 1; ALTER TABLE {table} DROP COLUMN produced_boot_ms"),
                // A rename takes the table or its column from the name the readers use.
                format!("ALTER TABLE {table} RENAME TO {table}_old"),
                format!("alter table main.\"{table}\" rename to moved"),
                format!("ALTER TABLE '{table}' RENAME COLUMN produced_boot_ms TO moved"),
                format!("DROP TABLE '{table}'"),
            ] {
                assert!(
                    changes_a_row_of(&statement, table),
                    "{statement:?} drops what the table holds"
                );
            }
            for statement in [
                format!("DROP TABLE {table}_archive"),
                "DROP TABLE privacy".to_owned(),
                "ALTER TABLE privacy DROP COLUMN host_events_head".to_owned(),
                "ALTER TABLE privacy RENAME TO moved".to_owned(),
                format!("ALTER TABLE {table}_archive RENAME TO moved"),
                format!("ALTER TABLE {table} ADD COLUMN produced_boot_ms INTEGER"),
                format!("ALTER TABLE {table} ADD produced_boot_ms INTEGER"),
                format!("DROP INDEX {table}_by_kind"),
            ] {
                assert!(
                    !changes_a_row_of(&statement, table),
                    "{statement:?} drops nothing of {table}"
                );
            }
        }
        assert!(
            !refused_in(
                "src/planted.rs",
                "fn made() { db.execute_batch(\"DROP TABLE host_events;\"); }\n"
            )
            .is_empty(),
            "and the scan of a source refuses it"
        );
    }

    /// A source that holds the one allowed site, with `list` as the array of its loop.
    fn prune_site(list: &str) -> String {
        format!(
            "fn prune() {{\n    for table in [{list}] {{\n        transaction.execute(\n            \
             &format!(\"DELETE FROM {{table}} WHERE (actor_id, action_id) IN ({{SELECT}})\"),\n            \
             params![],\n        );\n    }}\n}}\n"
        )
    }

    #[test]
    fn a_changing_statement_that_names_its_table_at_run_time_is_refused_except_at_its_one_site() {
        let planted =
            |statement: &str| format!("fn run() {{ db.execute(&format!(\"{statement}\")); }}\n");
        for statement in [
            "DELETE FROM {table} WHERE sequence = 1",
            "UPDATE {} SET kind = 'x'",
            "UPDATE {TABLE} SET kind = 'x'",
            "UPDATE OR REPLACE {table} SET kind = 'x'",
            "DELETE FROM main.{table}",
            "DELETE FROM [{table}] WHERE sequence = 1",
            "REPLACE INTO {table} (kind) VALUES (?1)",
            "INSERT INTO {table} (kind) VALUES (?1) ON CONFLICT (sequence) DO NOTHING",
            "DROP TABLE {table}",
            "DROP TABLE IF EXISTS {table}",
            "ALTER TABLE {table} DROP COLUMN kind",
            "ALTER TABLE {table} {action}",
        ] {
            assert!(
                !refused_in("src/planted.rs", &planted(statement)).is_empty(),
                "{statement:?} names its table at run time"
            );
        }
        // A name that stands outside the literal is built at run time too.
        for source in [
            "fn run() { db.execute(&(\"DELETE FROM \".to_owned() + table)); }\n",
            "const STATEMENT: &str = concat!(\"DELETE FROM \", \"host_events\");\n",
        ] {
            assert!(
                !refused_in("src/planted.rs", source).is_empty(),
                "{source:?} builds the name of its table"
            );
        }
        // The controls: a statement that changes no row, or that has no table to name, passes.
        for statement in [
            "ALTER TABLE {table} ADD COLUMN {column} {kind};",
            "SELECT kind FROM {table} WHERE sequence = 1",
            "INSERT INTO {table} (kind) VALUES (?1)",
            "a failure to update the journal",
        ] {
            assert!(
                refused_in("src/planted.rs", &planted(statement)).is_empty(),
                "{statement:?} is no changing statement with a table built at run time"
            );
        }

        // The one site: a loop over a list of tables whose statement is the text below.
        let site = prune_site;
        let others = "\"results\", \"receipt_events\", \"observations\"";
        assert_eq!(
            run_time_site_tables(&site(others)),
            ["results", "receipt_events", "observations"],
            "the helper reads the list in front of the statement"
        );
        assert!(
            refused_in("src/journal.rs", &site(others)).is_empty(),
            "the control: the site as it stands, with a list of other tables, is allowed"
        );
        assert_eq!(
            run_time_site_tables(&site("\"Results\", \"Observations\"")),
            ["results", "observations"],
            "the helper reads each name in lower case, as SQLite compares them"
        );
        assert!(
            run_time_site_tables(&site("\"results\", EVENTS")).is_empty(),
            "and no list that holds an element that is not a string literal"
        );
        // Each element names a table with a bare name: a schema or a quote in a literal is a
        // table that SQLite reads under another name.
        for element in [
            "\"main.host_events\"",
            "\"\\\"host_events\\\"\"",
            "\"[host_events]\"",
            "\"\"",
        ] {
            assert!(
                run_time_site_tables(&site(&format!("\"results\", {element}"))).is_empty(),
                "{element} is no bare name"
            );
        }
        assert_eq!(
            run_time_site_tables(&site("\"results_2\", \"Table1\"")),
            ["results_2", "table1"],
            "a bare name holds letters, digits and underscores"
        );
        // The call that holds the statement ends right after its text, so that no argument names
        // the table in another way, and white space anywhere in it changes nothing.
        assert!(
            refused_in(
                "src/journal.rs",
                &site(others).replace("IN ({SELECT})\"),\n", "IN ({SELECT})\"\n            ),\n")
            )
            .is_empty(),
            "the site with its call broken across lines is the site as it stands"
        );
        for (index, refused) in [
            refused_in("src/other.rs", &site(others)),
            refused_in("src/journal.rs", &site("\"results\", \"host_events\"")),
            refused_in("src/journal.rs", &site("\"question_events\"")),
            // SQLite reads names without regard to case.
            refused_in("src/journal.rs", &site("\"results\", \"HOST_EVENTS\"")),
            refused_in("src/journal.rs", &site("\"Question_Events\"")),
            // Every element of the list is a string literal.
            refused_in("src/journal.rs", &site("\"results\", EVENTS")),
            refused_in("src/journal.rs", &site("\"results\".to_owned()")),
            refused_in(
                "src/journal.rs",
                &site("\"results\", \"observations\", table_of(1)"),
            ),
            // A bare name is the whole of an element.
            refused_in("src/journal.rs", &site("\"results\", \"main.host_events\"")),
            refused_in(
                "src/journal.rs",
                &site("\"results\", \"\\\"host_events\\\"\""),
            ),
            // And an argument after the statement's text names the table in another way.
            refused_in(
                "src/journal.rs",
                &site(others).replace(
                    "IN ({SELECT})\"),",
                    "IN ({SELECT})\", table = \"host_events\"),",
                ),
            ),
            refused_in(
                "src/journal.rs",
                &site(others).replace("IN ({SELECT})\"),", "IN ({SELECT})\", SELECT = \"\"),"),
            ),
            // And the loop's table is the one the statement names.
            refused_in(
                "src/journal.rs",
                &site(others).replace(
                    "{\n        transaction.execute(",
                    "{\n        let table = \"host_events\";\n        transaction.execute(",
                ),
            ),
            refused_in("src/journal.rs", &site("")),
            refused_in(
                "src/journal.rs",
                &planted("DELETE FROM {table} WHERE (actor_id, action_id) IN ({SELECT})"),
            ),
            refused_in(
                "src/journal.rs",
                &site(others).replace("IN ({SELECT})", "IN ({OTHER})"),
            ),
        ]
        .into_iter()
        .enumerate()
        {
            assert!(
                !refused.is_empty(),
                "the site is allowed only as it stands, and element {index} of this list (counted \
                 from 0, comments aside) is not refused"
            );
        }
    }

    #[test]
    fn the_allowed_site_is_found_by_its_path_on_every_platform() {
        let source = prune_site("\"results\", \"receipt_events\", \"observations\"");
        // The site's file is named by the last two components of its path, whichever separator
        // the path holds: a path of a Windows checkout reads the same as one of a Unix checkout.
        for path in [
            "src/journal.rs",
            "crates/kr-worker/src/journal.rs",
            "C:\\work\\crates\\kr-worker\\src\\journal.rs",
            "crates\\kr-worker/src\\journal.rs",
        ] {
            assert!(
                refused_in(path, &source).is_empty(),
                "{path:?} is the file of the allowed site"
            );
        }
        for path in [
            "src/other.rs",
            "C:\\work\\crates\\kr-worker\\src\\other.rs",
            "C:\\work\\crates\\kr-worker\\journal.rs",
            "C:\\work\\crates\\kr-worker\\mysrc\\journal.rs",
            "crates/kr-worker/mysrc/journal.rs",
            "C:\\work\\crates\\kr-worker\\src\\journal.rs.bak",
            "journal.rs",
            "",
        ] {
            assert!(
                !refused_in(path, &source).is_empty(),
                "{path:?} is not the file of the allowed site"
            );
        }
    }

    #[test]
    fn the_scan_of_statements_reads_each_way_to_change_a_row() {
        for statement in [
            "UPDATE host_events SET kind = 'x'",
            "update\n    host_events\n    set kind = 'x'",
            "DELETE FROM host_events WHERE sequence = 1",
            "INSERT OR REPLACE INTO host_events (kind) VALUES ('a')",
            "REPLACE INTO host_events (kind) VALUES ('a')",
            "\"INSERT INTO host_events (kind) VALUES ('a')\n ON CONFLICT (sequence) DO UPDATE SET kind = 'b'\"",
            "UPDATE OR REPLACE host_events SET kind = 'x'",
            "update or ignore\n    host_events\n    set kind = 'x'",
            "UPDATE OR ABORT main.host_events SET kind = 'x'",
            "UPDATE main.host_events SET kind = 'x'",
            "UPDATE \"main\".\"host_events\" SET kind = 'x'",
            "UPDATE \\\"host_events\\\" SET kind = 'x'",
            "UPDATE \"host_events\" SET kind = 'x'",
            "UPDATE `host_events` SET kind = 'x'",
            "UPDATE [host_events] SET kind = 'x'",
            "UPDATE main . host_events SET kind = 'x'",
            "UPDATE /* note */ host_events SET kind = 'x'",
            "DELETE FROM -- note\n host_events WHERE sequence = 1",
            "DELETE FROM \\\n host_events WHERE sequence = 1",
            "INSERT OR IGNORE INTO host_events (kind) VALUES ('a')\n ON CONFLICT (sequence) DO UPDATE SET kind = 'b'",
            "DELETE FROM main.host_events WHERE sequence = 1",
            "DELETE FROM \"host_events\" WHERE sequence = 1",
            "INSERT OR REPLACE INTO \"host_events\" (kind) VALUES ('a')",
            "REPLACE INTO [host_events] (kind) VALUES ('a')",
            "\"INSERT INTO `host_events` (kind) VALUES ('a')\n ON CONFLICT (sequence) DO UPDATE SET kind = 'b'\"",
            "\"INSERT INTO main.\\\"host_events\\\" (kind) VALUES ('a')\n ON CONFLICT (sequence) DO NOTHING\"",
        ] {
            assert!(
                changes_a_row_of(statement, "host_events"),
                "{statement:?} changes a row"
            );
        }
        for statement in [
            "INSERT INTO host_events (kind, detail) VALUES (?1, ?2)",
            "SELECT kind FROM host_events WHERE sequence = ?1",
            "ALTER TABLE host_events ADD COLUMN produced_boot_ms INTEGER",
            "UPDATE privacy SET host_events_head = 4",
            "DELETE FROM host_events_archive",
            "UPDATE question_events SET kind = 'x'",
            "UPDATE \"host_events_archive\" SET kind = 'x'",
            "UPDATE main.privacy SET host_events_head = 4",
            "UPDATE OR REPLACE privacy SET host_events_head = 4",
            "DELETE FROM [host_events_archive]",
            "INSERT OR IGNORE INTO host_events (kind) VALUES ('a')",
            "INSERT INTO main.\"host_events\" (kind) VALUES (?1)",
            "UPDATE /* host_events */ privacy SET host_events_head = 4",
            "SELECT kind FROM host_events -- UPDATE host_events SET kind = 'x'",
            "INSERT OR IGNORE INTO host_events (kind) VALUES ('a') -- ON CONFLICT DO NOTHING",
        ] {
            assert!(
                !changes_a_row_of(statement, "host_events"),
                "{statement:?} changes no row of host_events"
            );
        }
        let source = "fn made() {}\n#[cfg(test)]\nmod tests {\n    const STATEMENT: &str = \
                      \"UPDATE host_events SET kind = 'x'\";\n}\n";
        assert!(
            refused_in("src/planted.rs", &production_part(source)).is_empty(),
            "a statement in a test module is not production"
        );
        assert!(
            !refused_in(
                "src/planted.rs",
                &production_part("fn made() { run(\"DELETE FROM host_events\"); }\n")
            )
            .is_empty(),
            "a statement before the first test module is"
        );
    }

    /// An open of the journal at `path` that a thread of its own can run: it says whether the
    /// journal opened.
    fn opening_the_journal(
        path: &std::path::Path,
    ) -> impl FnOnce() -> std::result::Result<(), String> + Send + 'static {
        let path = path.to_path_buf();
        move || {
            Journal::open(&path)
                .map(drop)
                .map_err(|error| error.to_string())
        }
    }

    /// An open of the question ledger in the file at `path` that a thread of its own can run: it
    /// says whether the ledger opened.
    fn opening_the_ledger(
        path: &std::path::Path,
    ) -> impl FnOnce() -> std::result::Result<(), String> + Send + 'static {
        let path = path.to_path_buf();
        move || {
            crate::questions::store::Store::open(
                Some(&path),
                kr_protocol::ids::SessionId::new(kr_ipc::new_uuid()),
                kr_protocol::ids::SessionEpoch::V1,
            )
            .map(drop)
            .map_err(|error| error.to_string())
        }
    }

    /// Two openers of one store that is without the evidence columns, held so that the second is
    /// at the add before the first has added anything: the first stands where it has found the
    /// first column absent, and the second is started then. Each is let go in turn, and what each
    /// open returned is given back.
    ///
    /// A second opener that can reach the add while the first stands has found the column absent
    /// as well; one that waits for the write lock has not.
    fn two_openers_held_at_the_add<Open>(
        open: impl Fn() -> Open,
    ) -> (
        std::result::Result<(), String>,
        std::result::Result<(), String>,
    )
    where
        Open: FnOnce() -> std::result::Result<(), String> + Send + 'static,
    {
        use crate::testing::evidence_add::{Held, Place};

        let absent = Place::FoundAbsent("produced_boot_epoch");
        let first = Held::start(Some(absent), open());
        assert_eq!(
            first.until_at_one_of(&[absent]),
            Some(absent),
            "the first opener found the first column absent and stands before it adds it"
        );
        let second = Held::start(Some(absent), open());
        assert!(
            second
                .until_at_one_of(&[absent, Place::WaitsForTheLock])
                .is_some(),
            "the second opener reached the add, or waits for the lock the first one holds"
        );
        first.let_go();
        let first = first.finish();
        second.let_go();
        (first, second.finish())
    }

    #[test]
    fn two_openers_of_an_earlier_journal_that_both_find_a_column_absent_both_open() {
        let (path, directory) = a_journal_file();
        drop(Journal::open(&path).expect("a journal"));
        without_the_evidence_columns(&path, "host_events");

        let (first, second) = two_openers_held_at_the_add(|| opening_the_journal(&path));
        assert_eq!(first, Ok(()), "the first opener opens the journal");
        assert_eq!(
            second,
            Ok(()),
            "the second opener opens it too, whatever it found before the first one added"
        );
        assert_eq!(
            evidence_columns_of(&path, "host_events"),
            EVIDENCE_COLUMNS,
            "each column is there once"
        );
        std::fs::remove_dir_all(&directory).ok();
    }

    #[test]
    fn two_openers_of_an_earlier_ledger_that_both_find_a_column_absent_both_open() {
        let (path, directory) = a_journal_file();
        drop(Journal::open(&path).expect("a journal"));
        drop(the_ledger(&path));
        without_the_evidence_columns(&path, "question_events");

        let (first, second) = two_openers_held_at_the_add(|| opening_the_ledger(&path));
        assert_eq!(first, Ok(()), "the first opener opens the ledger");
        assert_eq!(
            second,
            Ok(()),
            "the second opener opens it too, whatever it found before the first one added"
        );
        assert_eq!(
            evidence_columns_of(&path, "question_events"),
            EVIDENCE_COLUMNS,
            "each column is there once"
        );
        std::fs::remove_dir_all(&directory).ok();
    }

    /// The add of the second column fails here, because the table already holds a column of that
    /// name written in another letter case, which the check for the name does not see and the
    /// statement does.
    #[test]
    fn an_add_that_fails_on_its_second_column_leaves_the_table_as_it_was() {
        let connection = Connection::open_in_memory().expect("a connection");
        connection
            .execute_batch(
                "CREATE TABLE host_events (
                     sequence INTEGER PRIMARY KEY AUTOINCREMENT,
                     PRODUCED_BOOT_MS INTEGER
                 );",
            )
            .expect("a table that holds the second column under another case");

        let added = add_production_evidence_columns(&connection, "host_events");
        assert!(
            added.is_err(),
            "the second statement fails: the column is there already"
        );
        assert_eq!(
            columns_in(&connection, "host_events"),
            ["sequence INTEGER", "PRODUCED_BOOT_MS INTEGER"],
            "and the first column the add made is gone with it, so the table has neither of the two"
        );
        assert!(
            connection.is_autocommit(),
            "and the connection holds no transaction"
        );
    }

    /// Writes a value of any storage class into the two evidence columns of a row, through a
    /// connection of the test's own.
    fn stamp_raw(
        path: &std::path::Path,
        table: &str,
        sequence: i64,
        epoch: &rusqlite::types::Value,
        ms: &rusqlite::types::Value,
    ) {
        Connection::open(path)
            .expect("the file opens")
            .execute(
                &format!(
                    "UPDATE {table} SET produced_boot_epoch = ?1, produced_boot_ms = ?2
                     WHERE sequence = ?3"
                ),
                params![epoch, ms, sequence],
            )
            .expect("the row takes its evidence");
    }

    /// One cell of a storage class the format does not keep in its column, beside a right one in
    /// the other: what it is, the epoch's cell and the reading's cell.
    fn cells_of_the_wrong_class()
    -> Vec<(&'static str, rusqlite::types::Value, rusqlite::types::Value)> {
        use rusqlite::types::Value;

        let eight = || Value::Blob(0x0102_u64.to_be_bytes().to_vec());
        vec![
            (
                "an epoch stored as text",
                Value::Text("abcdefgh".to_owned()),
                Value::Integer(5),
            ),
            (
                "an epoch stored as an integer",
                Value::Integer(5),
                Value::Integer(5),
            ),
            (
                "an epoch stored as a real",
                Value::Real(1.5),
                Value::Integer(5),
            ),
            (
                "a reading stored as text",
                eight(),
                Value::Text("abc".to_owned()),
            ),
            ("a reading stored as a real", eight(), Value::Real(1.5)),
            ("a reading stored as bytes", eight(), Value::Blob(vec![5])),
        ]
    }

    #[test]
    fn a_host_event_cell_of_the_wrong_storage_class_is_no_evidence_and_leaves_the_journal_healthy()
    {
        let (path, directory) = a_journal_file();
        let mut journal = Journal::open(&path).expect("a journal");
        journal
            .record_host_events(
                (1..=7).map(bell).collect::<Vec<_>>().iter(),
                TimestampMs::new(7),
            )
            .expect("records seven host events");
        let cells = cells_of_the_wrong_class();
        for (sequence, (_, cell_epoch, cell_ms)) in (1_i64..).zip(&cells) {
            stamp_raw(&path, "host_events", sequence, cell_epoch, cell_ms);
        }
        stamp(&path, "host_events", 7, epoch(0x0102), Some(5));

        assert_eq!(
            as_numbers(journal.host_event_evidence(7)),
            Ok(Some((0x0102, 5))),
            "the control: a row whose cells are of the right class gives its evidence"
        );
        for (sequence, (name, _, _)) in (1_u64..).zip(&cells) {
            assert_eq!(
                as_numbers(journal.host_event_evidence(sequence)),
                Ok(None),
                "{name} is no evidence, and no failure of the read"
            );
        }
        assert!(
            journal.health.is_healthy(),
            "and no cell of the wrong class faults the journal"
        );
        assert!(
            journal.host_event(1).expect("reads").is_some(),
            "the row itself is served whatever its cells hold"
        );
        drop(journal);
        std::fs::remove_dir_all(&directory).ok();
    }

    #[test]
    fn a_question_transition_cell_of_the_wrong_storage_class_is_no_evidence_and_leaves_the_journal_healthy()
     {
        let (path, directory) = a_journal_file();
        let journal = Journal::open(&path).expect("a journal");
        drop(the_ledger(&path));
        transitions_of_an_earlier_ledger(&path, 7);
        let cells = cells_of_the_wrong_class();
        for (sequence, (_, cell_epoch, cell_ms)) in (1_i64..).zip(&cells) {
            stamp_raw(&path, "question_events", sequence, cell_epoch, cell_ms);
        }
        stamp(&path, "question_events", 7, epoch(0x0304), Some(11));

        assert_eq!(
            as_numbers(journal.question_event_evidence(7)),
            Ok(Some((0x0304, 11))),
            "the control: a transition whose cells are of the right class gives its evidence"
        );
        for (sequence, (name, _, _)) in (1_u64..).zip(&cells) {
            assert_eq!(
                as_numbers(journal.question_event_evidence(sequence)),
                Ok(None),
                "{name} is no evidence, and no failure of the read"
            );
        }
        assert!(
            journal.health.is_healthy(),
            "and no cell of the wrong class faults the journal"
        );
        drop(journal);
        std::fs::remove_dir_all(&directory).ok();
    }

    #[test]
    fn a_sequence_above_the_largest_integer_names_no_host_event_row() {
        let (path, directory) = a_journal_file();
        let journal = Journal::open(&path).expect("a journal");
        Connection::open(&path)
            .expect("the file opens")
            .execute(
                "INSERT INTO host_events
                     (sequence, kind, detail, output_cursor, recorded_at_ms,
                      produced_boot_epoch, produced_boot_ms)
                 VALUES (?1, 'bell', '', 0, 1, ?2, 5)",
                params![i64::MAX, 0x0102_u64.to_be_bytes().to_vec()],
            )
            .expect("a row at the largest sequence a row can have");
        let largest = u64::try_from(i64::MAX).expect("it fits");

        assert_eq!(
            as_numbers(journal.host_event_evidence(largest)),
            Ok(Some((0x0102, 5))),
            "the control: the row at the largest sequence gives its evidence"
        );
        for above in [largest + 1, u64::MAX] {
            assert_eq!(
                as_numbers(journal.host_event_evidence(above)),
                Ok(None),
                "sequence {above} names no row, and not the one at the largest sequence"
            );
        }
        drop(journal);
        std::fs::remove_dir_all(&directory).ok();
    }

    #[test]
    fn a_sequence_above_the_largest_integer_names_no_question_transition() {
        let (path, directory) = a_journal_file();
        let journal = Journal::open(&path).expect("a journal");
        drop(the_ledger(&path));
        Connection::open(&path)
            .expect("the file opens")
            .execute(
                "INSERT INTO question_events
                     (sequence, kind, question_id, record, recorded_at_ms,
                      produced_boot_epoch, produced_boot_ms)
                 VALUES (?1, 'question.created', ?2, x'a0', 1, ?3, 11)",
                params![
                    i64::MAX,
                    [3_u8; 16].as_slice(),
                    0x0304_u64.to_be_bytes().to_vec()
                ],
            )
            .expect("a transition at the largest sequence a row can have");
        let largest = u64::try_from(i64::MAX).expect("it fits");

        assert_eq!(
            as_numbers(journal.question_event_evidence(largest)),
            Ok(Some((0x0304, 11))),
            "the control: the transition at the largest sequence gives its evidence"
        );
        for above in [largest + 1, u64::MAX] {
            assert_eq!(
                as_numbers(journal.question_event_evidence(above)),
                Ok(None),
                "sequence {above} names no transition, and not the one at the largest sequence"
            );
        }
        drop(journal);
        std::fs::remove_dir_all(&directory).ok();
    }

    #[test]
    fn a_sequence_above_the_largest_integer_reads_no_host_event_row() {
        let (path, directory) = a_journal_file();
        let journal = Journal::open(&path).expect("a journal");
        Connection::open(&path)
            .expect("the file opens")
            .execute(
                "INSERT INTO host_events (sequence, kind, detail, output_cursor, recorded_at_ms)
                 VALUES (?1, 'bell', 'the largest', 0, 1)",
                params![i64::MAX],
            )
            .expect("a row at the largest sequence a row can have");
        let largest = u64::try_from(i64::MAX).expect("it fits");

        assert_eq!(
            journal
                .host_event(largest)
                .expect("reads")
                .map(|event| event.detail),
            Some("the largest".to_owned()),
            "the control: the row at the largest sequence is read"
        );
        for above in [largest + 1, u64::MAX] {
            assert!(
                journal.host_event(above).expect("reads").is_none(),
                "sequence {above} names no row, and not the one at the largest sequence"
            );
        }
        drop(journal);
        std::fs::remove_dir_all(&directory).ok();
    }

    #[test]
    fn a_sequence_above_the_largest_integer_reads_no_question_transition() {
        let (path, directory) = a_journal_file();
        let journal = Journal::open(&path).expect("a journal");
        drop(the_ledger(&path));
        // A record that is no transition: reading the row at the largest sequence fails, which is
        // how the control shows that a request above it must not reach that row.
        Connection::open(&path)
            .expect("the file opens")
            .execute(
                "INSERT INTO question_events (sequence, kind, question_id, record, recorded_at_ms)
                 VALUES (?1, 'question.created', ?2, x'a0', 1)",
                params![i64::MAX, [3_u8; 16].as_slice()],
            )
            .expect("a transition at the largest sequence a row can have");
        let largest = u64::try_from(i64::MAX).expect("it fits");

        assert!(
            journal.question_event(largest).is_err(),
            "the control: the row at the largest sequence is the one that is read"
        );
        for above in [largest + 1, u64::MAX] {
            let read = journal.question_event(above);
            assert!(
                matches!(read, Ok(None)),
                "sequence {above} names no transition, and not the one at the largest sequence: {read:?}"
            );
        }
        drop(journal);
        std::fs::remove_dir_all(&directory).ok();
    }

    #[test]
    fn the_production_part_of_a_source_leaves_out_its_test_modules_and_nothing_else() {
        let statement = |verb: &str| format!("fn run() {{ query(\"{verb} host_events\"); }}\n");
        let module = |body: &str| format!("#[cfg(test)]\nmod tests {{\n    {body}\n}}\n");

        // A test module in the middle of a file: what follows it is production.
        let middle = format!(
            "fn before() {{}}\n{}{}",
            module("const S: &str = \"UPDATE host_events SET kind = 'x'\";"),
            statement("DELETE FROM")
        );
        assert!(
            !refused_in("src/planted.rs", &production_part(&middle)).is_empty(),
            "a statement after a test module in the middle of a file is production"
        );
        assert!(
            production_part(&middle).contains("fn before"),
            "and so is what comes before it"
        );
        assert!(
            !production_part(&middle).contains("UPDATE host_events"),
            "while the statement inside the test module is not"
        );

        // Two test modules, each followed by production.
        let two = format!(
            "{}{}{}{}",
            module("const A: &str = \"UPDATE host_events SET a = 1\";"),
            "fn between() {}\n",
            module("const B: &str = \"UPDATE host_events SET b = 2\";"),
            statement("REPLACE INTO")
        );
        let production = production_part(&two);
        assert!(production.contains("fn between"), "{production:?}");
        assert!(
            production.contains("REPLACE INTO host_events"),
            "{production:?}"
        );
        assert!(!production.contains("UPDATE host_events"), "{production:?}");

        // A test module that lives in a file of its own is declared, and its text is not here.
        let declared = format!("#[cfg(test)]\nmod tests;\n{}", statement("DELETE FROM"));
        assert!(
            !refused_in("src/planted.rs", &production_part(&declared)).is_empty(),
            "a statement after the declaration of an out-of-line test module is production"
        );
    }

    /// The real tree has a file whose first test module is followed by production items, and the
    /// scans have to read those: the cut leaves out the test modules and nothing after them.
    #[test]
    fn the_production_part_of_a_real_file_holds_the_items_that_follow_its_first_test_module() {
        let sources = this_crates_sources();
        let (_, text) = sources
            .iter()
            .find(|(path, _)| path.ends_with("src/input_domain.rs"))
            .expect("the input domain's source");
        let production = production_part(text);
        assert!(
            production.contains("pub struct InputGuard"),
            "a production item that follows the file's first test module is in the production part"
        );
        assert!(
            !production.contains("type Probe = Box<dyn Fn"),
            "while the first test module's own text is not"
        );
    }

    /// Each column of a table of a journal file as its position, name, declared type, whether it
    /// must hold a value, its default and whether it is part of the key, in order.
    fn shape_of(path: &std::path::Path, table: &str) -> Vec<String> {
        let connection = Connection::open(path).expect("the file opens");
        let mut statement = connection
            .prepare(
                "SELECT cid || ' ' || name || ' ' || type || ' ' || \"notnull\" || ' '
                        || COALESCE(dflt_value, '-') || ' ' || pk
                 FROM pragma_table_info(?1) ORDER BY cid",
            )
            .expect("prepares");
        statement
            .query_map(params![table], |row| row.get::<_, String>(0))
            .expect("reads")
            .collect::<std::result::Result<Vec<_>, _>>()
            .expect("the columns")
    }

    /// The evidence columns a table of the file at `path` has at the moment an opener comes to the
    /// add of the columns, before the opener has asked the store for anything there.
    fn evidence_columns_where_the_add_is_entered<Open>(
        path: &std::path::Path,
        table: &str,
        open: Open,
    ) -> Vec<String>
    where
        Open: FnOnce() -> std::result::Result<(), String> + Send + 'static,
    {
        use crate::testing::evidence_add::{Held, Place};

        let held = Held::start(Some(Place::Entered), open);
        assert_eq!(
            held.until_at_one_of(&[Place::Entered]),
            Some(Place::Entered),
            "the opener came to the add"
        );
        let found = evidence_columns_of(path, table);
        held.let_go();
        assert_eq!(held.finish(), Ok(()), "and then opened the store");
        found
    }

    #[test]
    fn the_statement_that_creates_the_host_events_defines_the_evidence_columns() {
        // The explicit importer makes its target with the journal's creation statements and no
        // add, so a journal it makes has the columns only if those statements define them.
        let connection = Connection::open_in_memory().expect("a connection");
        create_current_objects(&connection).expect("the journal's tables are made");
        assert_eq!(
            columns_in(&connection, "host_events")
                .into_iter()
                .filter(|column| column.starts_with("produced_"))
                .collect::<Vec<_>>(),
            EVIDENCE_COLUMNS,
            "the host events the creation statements make have both columns"
        );
    }

    #[test]
    fn a_journal_made_fresh_has_the_evidence_columns_before_the_add_runs() {
        let (path, directory) = a_journal_file();
        assert_eq!(
            evidence_columns_where_the_add_is_entered(
                &path,
                "host_events",
                opening_the_journal(&path)
            ),
            EVIDENCE_COLUMNS,
            "a journal made fresh defines both columns, so the add finds them there"
        );
        std::fs::remove_dir_all(&directory).ok();
    }

    #[test]
    fn a_ledger_made_fresh_has_the_evidence_columns_before_the_add_runs() {
        let (path, directory) = a_journal_file();
        drop(Journal::open(&path).expect("a journal"));
        assert_eq!(
            evidence_columns_where_the_add_is_entered(
                &path,
                "question_events",
                opening_the_ledger(&path)
            ),
            EVIDENCE_COLUMNS,
            "a ledger made fresh defines both columns, so the add finds them there"
        );
        std::fs::remove_dir_all(&directory).ok();
    }

    /// A control: it holds before the columns are in the definitions, because the add gives an
    /// earlier store the same columns in the same place.
    #[test]
    fn a_store_made_fresh_and_a_store_brought_forward_have_the_same_event_tables() {
        let (fresh, fresh_directory) = a_journal_file();
        drop(Journal::open(&fresh).expect("a journal"));
        drop(the_ledger(&fresh));

        let (earlier, earlier_directory) = a_journal_file();
        drop(Journal::open(&earlier).expect("a journal"));
        drop(the_ledger(&earlier));
        for table in ["host_events", "question_events"] {
            without_the_evidence_columns(&earlier, table);
            assert_eq!(
                evidence_columns_of(&earlier, table),
                Vec::<String>::new(),
                "the control: the {table} are as an earlier build left them"
            );
        }
        drop(Journal::open(&earlier).expect("the earlier journal opens"));
        drop(the_ledger(&earlier));

        for table in ["host_events", "question_events"] {
            assert_eq!(
                shape_of(&earlier, table),
                shape_of(&fresh, table),
                "a store brought forward has the {table} a fresh store has"
            );
        }
        std::fs::remove_dir_all(&fresh_directory).ok();
        std::fs::remove_dir_all(&earlier_directory).ok();
    }

    /// The two columns, each with the one the store holds when it holds that one alone.
    const ONE_COLUMN_LEFT: [(&str, &str); 2] = [
        ("produced_boot_epoch", "produced_boot_ms"),
        ("produced_boot_ms", "produced_boot_epoch"),
    ];

    /// A control: a store that holds one of the two columns, which this build's add cannot leave (it
    /// is one transaction) but another writer can, gets the other when it is opened for writing.
    #[test]
    fn a_journal_that_holds_one_evidence_column_gets_the_other_when_it_is_opened_for_writing() {
        for (kept, lost) in ONE_COLUMN_LEFT {
            let (path, directory) = a_journal_file();
            drop(Journal::open(&path).expect("a journal"));
            without_the_evidence_column(&path, "host_events", lost);
            assert_eq!(
                evidence_columns_of(&path, "host_events").len(),
                1,
                "the control: the journal holds {kept} and not {lost}"
            );

            drop(Journal::open(&path).expect("the journal opens for writing"));
            let mut found = evidence_columns_of(&path, "host_events");
            found.sort();
            assert_eq!(
                found, EVIDENCE_COLUMNS,
                "a journal that held {kept} alone has both columns once it is opened for writing"
            );
            std::fs::remove_dir_all(&directory).ok();
        }
    }

    /// A control, as the journal's: the same for the ledger's feed.
    #[test]
    fn a_ledger_that_holds_one_evidence_column_gets_the_other_when_it_is_opened_for_writing() {
        for (kept, lost) in ONE_COLUMN_LEFT {
            let (path, directory) = a_journal_file();
            drop(Journal::open(&path).expect("a journal"));
            drop(the_ledger(&path));
            without_the_evidence_column(&path, "question_events", lost);
            assert_eq!(
                evidence_columns_of(&path, "question_events").len(),
                1,
                "the control: the feed holds {kept} and not {lost}"
            );

            drop(the_ledger(&path));
            let mut found = evidence_columns_of(&path, "question_events");
            found.sort();
            assert_eq!(
                found, EVIDENCE_COLUMNS,
                "a feed that held {kept} alone has both columns once the ledger is opened"
            );
            std::fs::remove_dir_all(&directory).ok();
        }
    }
}
