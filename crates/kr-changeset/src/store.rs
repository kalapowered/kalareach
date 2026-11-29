//! `changesets.sqlite`: the versions, their manifests, the materialisations, the results, the
//! evidence and the applies.
//!
//! Three rules shape it.
//!
//! * **A version is written once.** There is no statement in this module that updates a version
//!   row, and the manifest is stored beside it as canonical bytes. New edits produce a new version
//!   rather than changing the subject of an earlier test or review.
//! * **An apply's progress is written before the write it describes, and replaced after it.** A
//!   path is `planned` before anything is attempted and its outcome replaces that row once this
//!   host has established one. A daemon that dies between the two leaves `planned`, which says
//!   this host did not establish what became of that path — not that nothing happened to it.
//! * **An outcome class is recorded only when it is true.** An apply is `applied` once every path
//!   it planned has been confirmed. A crash before that leaves the apply open, and recovery
//!   settles it as an interrupted apply with exactly the paths whose state is known.

use std::collections::HashMap;
use std::path::Path;

use kr_protocol::changeset::{
    ApplyOutcomeClass, DestinationClass, EvidenceKind, MaterialisationPurpose, PathProgressState,
    SourceConsistency, TestedSource,
};
use kr_protocol::error::ErrorCode;
use kr_protocol::ids::{
    ActionId, ActorId, ChangeSetId, ChangeSetVersion, EnvironmentId, MaterialisationId,
    ProjectRepositoryId, WorkspaceId,
};
use kr_protocol::scalars::{Digest256, TimestampMs, Uuid};
use rusqlite::{Connection, OptionalExtension as _, Transaction, params};

use crate::error::{ChangeSetError, Result};

/// The storage format this build reads and writes.
///
/// Version 3 is the format whose stored version records say whether a reservation held the
/// workspace still for the capture, and which holds an apply's staging record in full: the name of
/// the directory each path was staged through, the object this host created at that name, and the
/// object it wrote inside it. It also holds every row of an apply's progress to that apply's own
/// header. An earlier store holds none of that, and the rows it does hold cannot answer any of it,
/// so this build refuses it rather than reading around what is missing. Version 4 is version 3
/// whose recorded refusals may name one more code: no table, column or row changes, and no program
/// of this release records that code.
pub const SCHEMA_VERSION: i64 = 4;

/// The oldest schema version this build opens: it brings a store at that version to this build's
/// by the version alone, and refuses an earlier one.
pub const OLDEST_SCHEMA_VERSION: i64 = 3;

/// The directory, under the environment's state directory, that this service owns.
pub const CHANGESETS_DIRECTORY: &str = "changesets";

/// The store's filename inside that directory.
pub const STORE_FILE_NAME: &str = "changesets.sqlite";

/// What an action is told when an earlier copy of it claimed it and recorded no outcome.
const UNFINISHED_CLAIM: &str = "an earlier copy of this action claimed it and recorded no outcome, \
     so what it did is not established and it is not performed again";

/// One change set: the series a version belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangeSetRow {
    /// Its identity.
    pub change_set_id: ChangeSetId,
    /// The environment that owns it.
    pub environment_id: EnvironmentId,
    /// The repository every version of it was captured from.
    pub project_repository_id: ProjectRepositoryId,
    /// The workspace every version of it was captured from.
    pub workspace_id: WorkspaceId,
    /// The label the caller gave it.
    pub label: String,
    /// When it was started.
    pub created_at_ms: TimestampMs,
}

/// One immutable version, as the store holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VersionRow {
    /// The change set it belongs to.
    pub change_set_id: ChangeSetId,
    /// Which version it is.
    pub version: ChangeSetVersion,
    /// The digest that identifies it exactly.
    pub content_digest: Digest256,
    /// How consistent its source was.
    pub consistency: SourceConsistency,
    /// The revision it is against.
    pub base_revision: String,
    /// The version it is derived from, when it is derived.
    pub derived_from: Option<ChangeSetVersion>,
    /// The record a caller receives, as canonical bytes.
    pub record: Vec<u8>,
    /// The whole manifest, as canonical bytes.
    pub manifest: Vec<u8>,
    /// When it was captured.
    pub captured_at_ms: TimestampMs,
}

/// One materialisation, as the store holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MaterialisationRow {
    /// Its identity.
    pub materialisation_id: MaterialisationId,
    /// The change set it holds a version of.
    pub change_set_id: ChangeSetId,
    /// Which version.
    pub version: ChangeSetVersion,
    /// What it is for.
    pub purpose: MaterialisationPurpose,
    /// The record a caller receives, as canonical bytes.
    pub record: Vec<u8>,
    /// The single-component directory name it lives under.
    pub directory_name: String,
    /// Its directory's stable filesystem identity, with the filesystem it is on.
    pub identity: kr_transfer::RecordedIdentity,
    /// When it was made.
    pub created_at_ms: TimestampMs,
    /// When it was released, once it has been.
    pub released_at_ms: Option<TimestampMs>,
}

/// One result recorded against a materialisation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResultRow {
    /// The materialisation it ran against.
    pub materialisation_id: MaterialisationId,
    /// The change set whose version was materialised.
    pub input_change_set_id: ChangeSetId,
    /// The version that was materialised.
    pub input_version: ChangeSetVersion,
    /// What was actually tested.
    pub tested_source: TestedSource,
    /// The version it attests, when it attests one.
    pub tested_version: Option<(ChangeSetId, ChangeSetVersion)>,
    /// The version recorded from what the materialisation held, when it held something else.
    ///
    /// It is not what the result attests. It is the reading the result carries beside itself, and
    /// it is named here so retention accounts for it: a result that points at a version is a
    /// result that must not outlive it.
    pub derived_output_version: Option<(ChangeSetId, ChangeSetVersion)>,
    /// The record a caller receives, as canonical bytes.
    pub record: Vec<u8>,
    /// When it was recorded.
    pub recorded_at_ms: TimestampMs,
}

/// One thing that names a version and has to be accounted for before it is deleted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvidenceRow {
    /// The change set.
    pub change_set_id: ChangeSetId,
    /// The version.
    pub version: ChangeSetVersion,
    /// What kind of evidence it is.
    pub kind: EvidenceKind,
    /// What it is, in this host's own words.
    pub detail: String,
    /// When it was recorded.
    pub recorded_at_ms: TimestampMs,
}

/// One apply, as the store holds it while it runs and after it has been decided.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApplyRow {
    /// The action it is performed under.
    pub action_id: ActionId,
    /// The change set whose content it carries.
    pub change_set_id: ChangeSetId,
    /// Which version.
    pub version: ChangeSetVersion,
    /// The workspace it writes to, when it writes to one.
    pub workspace_id: Option<WorkspaceId>,
    /// Where it writes.
    pub destination: DestinationClass,
    /// Which of the five classes it came to, once this host has established one.
    pub outcome: Option<ApplyOutcomeClass>,
    /// The immutable version of the destination before it ran.
    pub before_version: Option<(ChangeSetId, ChangeSetVersion)>,
    /// The immutable version of the destination after it ran.
    pub after_version: Option<(ChangeSetId, ChangeSetVersion)>,
    /// The staging directory the validated content went through.
    pub staged_name: Option<String>,
    /// Why it came to what it came to.
    pub detail: String,
    /// When it started.
    pub started_at_ms: TimestampMs,
    /// When it was decided, once it has been.
    pub decided_at_ms: Option<TimestampMs>,
}

/// Holds the authority one mutation arrived under in force while its effect commits.
///
/// The daemon owns the answer and this store asks for it **around the transaction that commits the
/// effect**, not once on the way in. Everything between a request being admitted and its effect
/// can wait: a task to be scheduled, a blocking thread, this store's own lock, and — for a
/// capture — a whole working tree being read. Authority that ran out in any of those intervals
/// must leave nothing behind.
///
/// Asking would not be enough. An answer is true when it is given and can be false a moment
/// later, so the daemon is asked to **hold** its answer instead: it takes whatever a revocation
/// would have to take, runs the effect, and lets go afterwards. A revocation that begins while an
/// effect is committing therefore finishes after it, and a mutation either commits under authority
/// that was in force throughout or does not commit at all.
///
/// Every transaction that commits an effect of this service runs inside such a hold: the claim
/// ([`Store::claim_action`]), the clone identity a capture fixes
/// ([`Store::record_clone_repository`]), a new change set and its version
/// ([`Store::insert_change_set`], [`Store::insert_next_version`]), a materialisation
/// ([`Store::insert_materialisation`]), an apply's journal ([`Store::begin_apply`]) and a deletion
/// ([`Store::delete_version_if_unheld`]). A claim taken under authority that has since gone
/// carries nothing through to an effect: each effect is held again, around itself.
///
/// Each of those transactions also begins immediately rather than deferring, so the store's own
/// waiting happens inside the hold rather than between the answer and the writes.
pub trait StillAdmitted: Send + Sync {
    /// Runs `effect` while the authority this mutation arrived under is held in force.
    ///
    /// An implementer refuses without running `effect` when that authority has gone, and while it
    /// runs `effect` it holds whatever a withdrawal of that authority would have to take. Nothing
    /// inside `effect` waits on the implementer, so the hold is as short as one transaction.
    ///
    /// # Errors
    ///
    /// Returns whatever the daemon answers a withdrawn authority with, or whatever `effect`
    /// returns.
    fn hold(&self, effect: &mut dyn FnMut() -> Result<()>) -> Result<()>;
}

/// Runs one effect under the hold of the authority a mutation arrived under, when it carries one.
///
/// A caller with no admission is a direct in-process caller, which nothing arbitrates.
fn under_hold(
    admission: Option<&dyn StillAdmitted>,
    mut effect: impl FnMut() -> Result<()>,
) -> Result<()> {
    let Some(admission) = admission else {
        return effect();
    };
    let mut outcome = None;
    admission.hold(&mut || {
        outcome = Some(effect());
        Ok(())
    })?;
    outcome.unwrap_or_else(|| {
        Err(ChangeSetError::StoreUnavailable {
            detail: "the authority this mutation arrived under did not run its effect".into(),
        })
    })
}

/// One temporary an apply has beside a destination path, while it is still there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StagedPath {
    /// The destination path the staging directory sits beside.
    pub path: String,
    /// The single-component name of the staging directory itself.
    pub entry: String,
    /// The directory this host created there, when it got as far as creating one.
    pub identity: Option<kr_transfer::RecordedIdentity>,
    /// The file this host wrote inside it, when it got as far as writing one.
    pub content: Option<kr_transfer::ObjectIdentity>,
}

/// What one path of one apply came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProgressRow {
    /// The path.
    pub path: String,
    /// What became of it.
    pub state: PathProgressState,
    /// The digest of what was there before, when this host read it.
    pub before_digest: Option<Digest256>,
    /// The digest of what is there now, when this host read it.
    pub after_digest: Option<Digest256>,
    /// What this host can say about it.
    pub detail: String,
}

/// What one action's row holds: its method, its payload digest, and its outcome.
type StoredAction = (
    String,
    Vec<u8>,
    Option<Vec<u8>>,
    Option<String>,
    Option<String>,
);

/// One action a caller claimed and nothing has settled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenClaim {
    /// Who claimed it.
    pub actor_id: ActorId,
    /// Which method it was claimed under.
    pub method: String,
    /// The digest of the request it was claimed for.
    pub payload_digest: Digest256,
}

/// One action's retained outcome.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RetainedOutcome {
    /// The canonical encoding of the typed result the first attempt returned.
    Ok(Vec<u8>),
    /// The refusal it returned, under the code it decided.
    Error {
        /// The code.
        code: ErrorCode,
        /// The protected sentence.
        detail: String,
    },
}

/// Counts of what the store's lists of retained versions and their dates have done.
///
/// Compiled with the fault-injection feature, so a test can tell a list that was kept in step from
/// one that was built again. Nothing in the service sets it.
#[cfg(feature = "fault-injection")]
#[derive(Debug, Default)]
pub struct DatesProbe {
    /// How many times a change set's list was built from its rows.
    pub scans: std::sync::atomic::AtomicU64,
    /// How many rows those builds read.
    pub rows_read: std::sync::atomic::AtomicU64,
    /// How many entries of a list the floor's passes visited.
    pub floor_steps: std::sync::atomic::AtomicU64,
}

/// One change set's list of retained versions and their dates, as the store holds it.
///
/// Compiled with the fault-injection feature, so a test can compare the list with the rows.
#[cfg(feature = "fault-injection")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DatesSnapshot {
    /// The counter the list was built at, moved on by every version stored since.
    pub next_version: u64,
    /// How many versions the list holds.
    pub retained: u64,
    /// Every retained version with its date, by version.
    pub list: Vec<(u64, u64)>,
}

/// How many times one call to store the next version builds the dates of its change set again,
/// after another writer's commit moved them, before it gives the call up.
const ALLOCATION_ATTEMPTS: usize = 4;

/// Reads one change set's counter.
const PAIR_COUNTER_SQL: &str = "SELECT next_version FROM change_sets WHERE change_set_id = ?1";

/// Counts one change set's retained versions.
const PAIR_COUNT_SQL: &str = "SELECT COUNT(*) FROM versions WHERE change_set_id = ?1";

/// The retained versions of one change set with their dates.
///
/// Built from the rows in one snapshot, outside any authority hold, and kept in step with them by
/// every version this store stores and deletes. The two numbers it was built at tell a later call
/// whether a writer this store does not know of has stored or deleted a version since.
///
/// The two numbers stand for the rows only while every writer moves the counter on when it stores
/// a version, and no writer changes the date a stored version has: a writer that violates either
/// condition leaves a list that the numbers cannot tell is out of date.
#[derive(Debug)]
struct Dates {
    /// The counter the list was built at, moved on by every version stored since.
    next_version: u64,
    /// How many versions the change set has, which is how long the list is.
    retained: u64,
    /// The latest date any retained version has, or 0 when there is none.
    latest: u64,
    /// Every retained version with its date, by version.
    list: Vec<(u64, u64)>,
}

/// What one attempt to store the next version of a change set came to.
enum Attempt {
    /// The version was stored, under this number and with this date.
    Stored { number: u64, date: u64 },
    /// The change set's counter or count was not what its dates were built at, so nothing was
    /// written.
    Moved,
}

/// What a test sets in the store to act where a version is dated, numbered and stored.
///
/// Compiled with the fault-injection feature; nothing in the service sets it.
#[cfg(feature = "fault-injection")]
#[derive(Default)]
struct StoreSeams {
    /// The moments versions are dated by, in place of the wall clock.
    clock: Option<std::sync::Arc<dyn Fn() -> TimestampMs + Send + Sync>>,
    /// Runs after a change set's dates are current and before the transaction that stores the
    /// next version opens.
    between: Option<Box<dyn FnMut() + Send>>,
    /// Runs between the two reads of a change set's counter and count that decide whether its
    /// dates are current.
    between_reads: Option<Box<dyn FnMut() + Send>>,
    /// What the dates have done.
    probe: Option<std::sync::Arc<DatesProbe>>,
}

#[cfg(feature = "fault-injection")]
impl std::fmt::Debug for StoreSeams {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("StoreSeams")
            .field("clock", &self.clock.is_some())
            .field("between", &self.between.is_some())
            .field("between_reads", &self.between_reads.is_some())
            .field("probe", &self.probe.is_some())
            .finish()
    }
}

/// The change-set journal of one environment.
#[derive(Debug)]
pub struct Store {
    connection: Connection,
    environment_id: EnvironmentId,
    /// The retained versions and dates of each change set this store has stored a version of or
    /// been asked the floor of, kept in step with the rows.
    dates: HashMap<ChangeSetId, Dates>,
    #[cfg(feature = "fault-injection")]
    seams: StoreSeams,
}

impl Store {
    /// Opens the store at a path, creating and migrating it.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::StoreUnavailable`] when it cannot be opened or migrated.
    pub fn open(path: impl AsRef<Path>, environment_id: EnvironmentId) -> Result<Self> {
        let connection = kr_flush::release::open_connection(path.as_ref(), None)
            .map_err(|error| ChangeSetError::store(kr_flush::release::describe(&error)))?;
        Self::prepare(connection, environment_id)
    }

    /// Opens a store that exists only for the life of this process.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::StoreUnavailable`] when it cannot be created.
    pub fn in_memory(environment_id: EnvironmentId) -> Result<Self> {
        Self::prepare(
            Connection::open_in_memory().map_err(ChangeSetError::store)?,
            environment_id,
        )
    }

    fn prepare(connection: Connection, environment_id: EnvironmentId) -> Result<Self> {
        connection
            .pragma_update(None, "journal_mode", "WAL")
            .map_err(ChangeSetError::store)?;
        connection
            .pragma_update(None, "synchronous", "FULL")
            .map_err(ChangeSetError::store)?;
        connection
            .pragma_update(None, "foreign_keys", "ON")
            .map_err(ChangeSetError::store)?;
        let mut store = Self {
            connection,
            environment_id,
            dates: HashMap::new(),
            #[cfg(feature = "fault-injection")]
            seams: StoreSeams::default(),
        };
        store.migrate()?;
        Ok(store)
    }

    /// Returns the environment this store belongs to.
    #[must_use]
    pub const fn environment_id(&self) -> EnvironmentId {
        self.environment_id
    }

    fn migrate(&mut self) -> Result<()> {
        // One transaction for the whole upgrade. A store is never left saying it is at a version
        // whose shape it does not have, and a store this build refuses is left as it was found.
        let transaction = self
            .connection
            .transaction()
            .map_err(ChangeSetError::store)?;
        transaction
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS schema_version (version INTEGER NOT NULL);
                 CREATE TABLE IF NOT EXISTS change_sets (
                     change_set_id         BLOB PRIMARY KEY,
                     environment_id        BLOB NOT NULL,
                     project_repository_id BLOB NOT NULL,
                     workspace_id          BLOB NOT NULL,
                     label                 TEXT NOT NULL,
                     -- The next version number this change set hands out. It only ever goes up,
                     -- so a number a deleted version used is never handed out again and two
                     -- captures of one change set never choose the same one.
                     next_version          INTEGER NOT NULL DEFAULT 1,
                     created_at_ms         INTEGER NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS versions (
                     change_set_id   BLOB NOT NULL REFERENCES change_sets(change_set_id),
                     version         INTEGER NOT NULL,
                     content_digest  BLOB NOT NULL,
                     consistency     TEXT NOT NULL,
                     base_revision   TEXT NOT NULL,
                     derived_from    INTEGER,
                     record          BLOB NOT NULL,
                     manifest        BLOB NOT NULL,
                     captured_at_ms  INTEGER NOT NULL,
                     PRIMARY KEY (change_set_id, version)
                 );
                 CREATE TABLE IF NOT EXISTS version_objects (
                     change_set_id BLOB NOT NULL,
                     version       INTEGER NOT NULL,
                     object_digest BLOB NOT NULL,
                     PRIMARY KEY (change_set_id, version, object_digest)
                 );
                 CREATE TABLE IF NOT EXISTS materialisations (
                     materialisation_id BLOB PRIMARY KEY,
                     change_set_id      BLOB NOT NULL,
                     version            INTEGER NOT NULL,
                     purpose            TEXT NOT NULL,
                     record             BLOB NOT NULL,
                     directory_name     TEXT NOT NULL,
                     identity_device    INTEGER NOT NULL,
                     identity_file_id   INTEGER NOT NULL,
                     identity_fs        BLOB,
                     created_at_ms      INTEGER NOT NULL,
                     released_at_ms     INTEGER
                 );
                 CREATE TABLE IF NOT EXISTS results (
                     result_id             BLOB PRIMARY KEY,
                     materialisation_id    BLOB NOT NULL,
                     tested_source         TEXT NOT NULL,
                     tested_change_set_id  BLOB,
                     tested_version        INTEGER,
                     derived_change_set_id BLOB,
                     derived_version       INTEGER,
                     record                BLOB NOT NULL,
                     recorded_at_ms        INTEGER NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS evidence (
                     change_set_id  BLOB NOT NULL,
                     version        INTEGER NOT NULL,
                     kind           TEXT NOT NULL,
                     detail         TEXT NOT NULL,
                     recorded_at_ms INTEGER NOT NULL,
                     PRIMARY KEY (change_set_id, version, kind, detail)
                 );
                 CREATE TABLE IF NOT EXISTS applies (
                     action_id               BLOB PRIMARY KEY,
                     change_set_id           BLOB NOT NULL,
                     version                 INTEGER NOT NULL,
                     workspace_id            BLOB,
                     destination             TEXT NOT NULL,
                     outcome                 TEXT,
                     before_change_set_id    BLOB,
                     before_version          INTEGER,
                     after_change_set_id     BLOB,
                     after_version           INTEGER,
                     staged_name             TEXT,
                     detail                  TEXT NOT NULL,
                     started_at_ms           INTEGER NOT NULL,
                     decided_at_ms           INTEGER
                 );
                 CREATE TABLE IF NOT EXISTS actions (
                     actor_id       TEXT NOT NULL,
                     action_id      BLOB NOT NULL,
                     method         TEXT NOT NULL,
                     payload_digest BLOB NOT NULL,
                     result         BLOB,
                     error_code     TEXT,
                     error_detail   TEXT,
                     recorded_at_ms INTEGER NOT NULL,
                     PRIMARY KEY (actor_id, action_id)
                 );
                 CREATE TABLE IF NOT EXISTS clone_repositories (
                     workspace_id   BLOB NOT NULL PRIMARY KEY,
                     git_dir        TEXT NOT NULL,
                     git_dir_fs     BLOB,
                     recorded_at_ms INTEGER NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS apply_progress (
                     -- Every row of an apply's progress belongs to the apply's own header, and
                     -- the database holds it to that: the header is the fence an apply's later
                     -- writes stand behind, and a row whose header is not committed cannot exist.
                     -- That is what makes a decision taken when the header was written good for
                     -- the writes that follow it, rather than something each write has to be
                     -- trusted to have checked.
                     action_id     BLOB NOT NULL REFERENCES applies(action_id),
                     path          TEXT NOT NULL,
                     state         TEXT NOT NULL,
                     before_digest BLOB,
                     after_digest  BLOB,
                     detail        TEXT NOT NULL,
                     -- The single-component name of the directory this host stages this
                     -- destination path through, recorded while that directory is still there. It
                     -- is written before the name is created and cleared once the directory is
                     -- gone, so what is left here after a crash is exactly what recovery has to
                     -- account for.
                     staged_entry   TEXT,
                     -- The directory this host created at that name, and the file it wrote inside
                     -- it. A recovery takes either away only while what is there is still that
                     -- object, which is how it never takes away anything it cannot prove it made.
                     staged_device  INTEGER,
                     staged_file_id INTEGER,
                     staged_fs      BLOB,
                     staged_content_device  INTEGER,
                     staged_content_file_id INTEGER,
                     PRIMARY KEY (action_id, path)
                 );",
            )
            .map_err(ChangeSetError::store)?;
        // A store written before directories were recorded with their filesystem has no column for
        // it. The columns are added here, empty, and each record's first successful check fills
        // its own: a record without a filesystem is decided as every record was decided before,
        // by its device number and inode, and the filesystem found becomes its record
        // (`kr_transfer::Settled::Revised`). The storage format does not move, because a format
        // this build cannot read has no way forward. Remove this step, with the handling of a
        // record without a filesystem in `kr_transfer::filesystem::settle`, once no supported
        // upgrade starts from a store written before filesystems were recorded; a record that no
        // use has settled by then is refused, and recorded again.
        for (table, column) in [
            ("materialisations", "identity_fs"),
            ("apply_progress", "staged_fs"),
            ("clone_repositories", "git_dir_fs"),
        ] {
            let present: i64 = transaction
                .query_row(
                    "SELECT COUNT(*) FROM pragma_table_info(?1) WHERE name = ?2",
                    params![table, column],
                    |row| row.get(0),
                )
                .map_err(ChangeSetError::store)?;
            if present == 0 {
                transaction
                    .execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} BLOB"))
                    .map_err(ChangeSetError::store)?;
            }
        }
        let recorded: Option<i64> = transaction
            .query_row("SELECT version FROM schema_version LIMIT 1", [], |row| {
                row.get(0)
            })
            .optional()
            .map_err(ChangeSetError::store)?;
        match recorded {
            Some(version) if version > SCHEMA_VERSION => {
                // A store a later build wrote is refused rather than half read, because this build
                // cannot know what a column it does not have holds.
                return Err(ChangeSetError::StoreUnavailable {
                    detail: format!(
                        "this change-set store was written at schema version {version} and this \
                         build reads {OLDEST_SCHEMA_VERSION} to {SCHEMA_VERSION}"
                    )
                    .into(),
                });
            }
            Some(version) if version < OLDEST_SCHEMA_VERSION => {
                // An earlier format, refused at the door rather than opened and found wanting
                // later: the tables an earlier build made have none of the columns this one
                // writes, and the records it stored cannot answer what this build reads out of
                // them. Saying so here is the whole of the boundary, so a store that opens is one
                // every query in this module can rely on.
                return Err(ChangeSetError::StoreUnavailable {
                    detail: format!(
                        "this change-set store was written in storage format {version} and this \
                         build reads {OLDEST_SCHEMA_VERSION} to {SCHEMA_VERSION}. What it holds \
                         cannot be read in this format and there is no way to bring it forward: \
                         take this environment's \
                         {CHANGESETS_DIRECTORY} directory away, keeping a copy if anything in it \
                         still matters, and capture again"
                    )
                    .into(),
                });
            }
            Some(version) if version == SCHEMA_VERSION => {
                // Already this format. The row says what the tables above hold, so there is
                // nothing to write.
            }
            Some(_) => {
                // The format before this one, whose tables are this one's: the version is the
                // whole of the step.
                transaction
                    .execute(
                        "UPDATE schema_version SET version = ?1",
                        params![SCHEMA_VERSION],
                    )
                    .map_err(ChangeSetError::store)?;
            }
            None => {
                transaction
                    .execute(
                        "INSERT INTO schema_version (version) VALUES (?1)",
                        params![SCHEMA_VERSION],
                    )
                    .map_err(ChangeSetError::store)?;
            }
        }
        transaction.commit().map_err(ChangeSetError::store)
    }

    /// Runs one write transaction inside the hold of the authority its mutation arrived under.
    ///
    /// The transaction begins immediately, so every wait this store does of its own happens inside
    /// the hold; the write and the commit follow it without another wait. A caller with no
    /// admission is a direct in-process caller, and its transaction simply runs.
    fn write_held<T>(
        &mut self,
        admission: Option<&dyn StillAdmitted>,
        mut write: impl FnMut(&Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        // The write lock is taken **before** the authority is held, so every wait this store does
        // of its own is over by then: another writer can hold this store for as long as it likes
        // and the deadline it eats is this call's own, not the admission's. What happens inside
        // the hold is the writes and the commit, and neither waits for anything.
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(ChangeSetError::store)?;
        let mut pending = Some(transaction);
        let mut value = None;
        under_hold(admission, || {
            let transaction = pending
                .take()
                .ok_or_else(|| ChangeSetError::StoreUnavailable {
                    detail: "this transaction was offered to one hold twice".into(),
                })?;
            let written = write(&transaction)?;
            transaction.commit().map_err(ChangeSetError::store)?;
            value = Some(written);
            Ok(())
        })?;
        value.ok_or_else(|| ChangeSetError::StoreUnavailable {
            detail: "the authority this mutation arrived under did not run its effect".into(),
        })
    }

    // ----- change sets and versions ------------------------------------------------------------

    /// Records a new change set.
    ///
    /// `admitted` is the authority the mutation arrived under, asked inside this transaction.
    ///
    /// # Errors
    ///
    /// Returns whatever `admitted` answers a withdrawn authority with, and
    /// [`ChangeSetError::StoreUnavailable`] when the write fails.
    pub fn insert_change_set(
        &mut self,
        row: &ChangeSetRow,
        admitted: Option<&dyn StillAdmitted>,
    ) -> Result<()> {
        // The first row a capture of a new change set writes, so it is held exactly as the
        // version below is: a capture whose authority ran out during its read of the working tree
        // leaves no change set behind either.
        self.write_held(admitted, |transaction| {
            transaction
                .execute(
                    "INSERT INTO change_sets
                       (change_set_id, environment_id, project_repository_id, workspace_id, label,
                        next_version, created_at_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6)",
                    params![
                        uuid_bytes(row.change_set_id.get()),
                        uuid_bytes(row.environment_id.get()),
                        uuid_bytes(row.project_repository_id.get()),
                        uuid_bytes(row.workspace_id.get()),
                        row.label,
                        row.created_at_ms.get() as i64,
                    ],
                )
                .map_err(ChangeSetError::store)?;
            Ok(())
        })
    }

    /// Returns one change set.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::StoreUnavailable`] when the read fails.
    pub fn change_set(&self, change_set_id: ChangeSetId) -> Result<Option<ChangeSetRow>> {
        self.connection
            .query_row(
                "SELECT environment_id, project_repository_id, workspace_id, label, created_at_ms
                   FROM change_sets WHERE change_set_id = ?1",
                params![uuid_bytes(change_set_id.get())],
                |row| {
                    Ok(ChangeSetRow {
                        change_set_id,
                        environment_id: EnvironmentId::new(uuid_column(row, 0)?),
                        project_repository_id: ProjectRepositoryId::new(uuid_column(row, 1)?),
                        workspace_id: WorkspaceId::new(uuid_column(row, 2)?),
                        label: row.get(3)?,
                        created_at_ms: TimestampMs::new(row.get::<_, i64>(4)? as u64),
                    })
                },
            )
            .optional()
            .map_err(ChangeSetError::store)
    }

    /// Gives a new version of one change set its number and its date, and stores it with the
    /// objects it references, in one transaction.
    ///
    /// The number, the date and the row are decided and written together, so no number is taken
    /// without its row and no version is dated by a clock read before another version was stored:
    /// a version's date is the clock's reading inside the transaction, or the latest date a
    /// retained version has when that is later, so the dates of the retained versions never fall
    /// as their numbers rise. A call that fails stores nothing and takes no number: the next call
    /// takes the same one.
    ///
    /// `build` makes the row from the number and the date. It runs inside the transaction, after
    /// the authority is held, so it does only what needs both: the cut of a record to the entries
    /// it holds, its fixed fields and its encoding.
    ///
    /// The change set's retained dates are read before the transaction opens, outside the hold
    /// that `admitted` takes; inside it only the counter and the count are read, and a pair that
    /// another writer moved since ends the attempt with nothing written. The dates are then built
    /// again and the call tries again, up to four times in all.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::UnknownVersion`] when there is no such change set or the version
    /// names a parent that is not there, whatever `admitted` answers a withdrawn authority with,
    /// whatever `build` returns, and [`ChangeSetError::StoreUnavailable`] when the write fails,
    /// the counter would overflow or every attempt found the dates moved.
    pub fn insert_next_version(
        &mut self,
        change_set_id: ChangeSetId,
        objects: &[Digest256],
        admitted: Option<&dyn StillAdmitted>,
        mut build: impl FnMut(ChangeSetVersion, TimestampMs) -> Result<VersionRow>,
    ) -> Result<ChangeSetVersion> {
        for _ in 0..ALLOCATION_ATTEMPTS {
            if !self.dates_are_current(change_set_id)? {
                return Err(ChangeSetError::UnknownVersion {
                    detail: format!("no change set {change_set_id}").into(),
                });
            }
            #[cfg(feature = "fault-injection")]
            if let Some(between) = self.seams.between.as_mut() {
                between();
            }
            let (expected, latest) = self.dates.get(&change_set_id).map_or((None, 0), |dates| {
                (Some((dates.next_version, dates.retained)), dates.latest)
            });
            #[cfg(feature = "fault-injection")]
            let clock = self.seams.clock.clone();
            // The version is **a capture's effect**, and everything before this point reads a whole
            // working tree. The authority is held around the transaction that commits it, so a
            // capture whose authority ran out while it read records nothing.
            let attempt = self.write_held(admitted, |transaction| {
                let Some(pair) = Self::read_pair(transaction, change_set_id)? else {
                    return Err(ChangeSetError::UnknownVersion {
                        detail: format!("no change set {change_set_id}").into(),
                    });
                };
                if Some(pair) != expected {
                    return Ok(Attempt::Moved);
                }
                let number = pair.0;
                let following = i64::try_from(number)
                    .ok()
                    .and_then(|counter| counter.checked_add(1))
                    .ok_or_else(|| ChangeSetError::StoreUnavailable {
                        detail: "this change set has handed out every version number there is"
                            .into(),
                    })?;
                #[cfg(feature = "fault-injection")]
                let now = clock.as_ref().map_or_else(kr_ipc::now_ms, |clock| clock());
                #[cfg(not(feature = "fault-injection"))]
                let now = kr_ipc::now_ms();
                let date = TimestampMs::new(now.get().max(latest));
                let version = ChangeSetVersion::new(number);
                let row = build(version, date)?;
                if row.change_set_id != change_set_id
                    || row.version != version
                    || row.captured_at_ms != date
                {
                    return Err(ChangeSetError::StoreUnavailable {
                        detail: "the version this change set built does not carry the number and \
                                 the date it was given"
                            .into(),
                    });
                }
                transaction
                    .execute(
                        "UPDATE change_sets SET next_version = ?2 WHERE change_set_id = ?1",
                        params![uuid_bytes(change_set_id.get()), following],
                    )
                    .map_err(ChangeSetError::store)?;
                Self::store_version(transaction, &row, objects)?;
                Ok(Attempt::Stored {
                    number,
                    date: date.get(),
                })
            });
            match attempt {
                Ok(Attempt::Stored { number, date }) => {
                    if let Some(dates) = self.dates.get_mut(&change_set_id) {
                        dates.list.push((number, date));
                        dates.next_version = number + 1;
                        dates.retained += 1;
                        dates.latest = dates.latest.max(date);
                    }
                    return Ok(ChangeSetVersion::new(number));
                }
                Ok(Attempt::Moved) => {
                    self.dates.remove(&change_set_id);
                }
                Err(error) => {
                    // A write that failed left the rows as they were, but nothing of it is
                    // trusted: the next call builds the dates from the rows again.
                    self.dates.remove(&change_set_id);
                    return Err(error);
                }
            }
        }
        Err(ChangeSetError::StoreUnavailable {
            detail: "another writer changed this change set four times while its new version was \
                     being stored; nothing was stored; try again"
                .into(),
        })
    }

    /// Writes one version row and the object references that keep its blobs from being
    /// collected, inside the caller's transaction.
    fn store_version(
        transaction: &Transaction<'_>,
        row: &VersionRow,
        objects: &[Digest256],
    ) -> Result<()> {
        // A version that is derived from another names it, and a version whose parent is gone
        // cannot say where it came from. The parent is required inside this transaction, so a
        // deletion that ran while this one was being built refuses it rather than leaving a
        // reference to something that is not there.
        if let Some(parent) = row.derived_from {
            Self::require_version(transaction, row.change_set_id, parent)?;
        }
        transaction
            .execute(
                "INSERT INTO versions
                   (change_set_id, version, content_digest, consistency, base_revision,
                    derived_from, record, manifest, captured_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    uuid_bytes(row.change_set_id.get()),
                    row.version.get() as i64,
                    row.content_digest.as_bytes().to_vec(),
                    consistency_text(row.consistency),
                    row.base_revision,
                    row.derived_from.map(|version| version.get() as i64),
                    row.record,
                    row.manifest,
                    row.captured_at_ms.get() as i64,
                ],
            )
            .map_err(ChangeSetError::store)?;
        for digest in objects {
            transaction
                .execute(
                    "INSERT OR IGNORE INTO version_objects
                       (change_set_id, version, object_digest)
                     VALUES (?1, ?2, ?3)",
                    params![
                        uuid_bytes(row.change_set_id.get()),
                        row.version.get() as i64,
                        digest.as_bytes().to_vec(),
                    ],
                )
                .map_err(ChangeSetError::store)?;
        }
        Ok(())
    }

    /// Reads one change set's counter, or nothing when there is no such change set.
    fn read_counter(connection: &Connection, key: &[u8]) -> Result<Option<u64>> {
        connection
            .query_row(PAIR_COUNTER_SQL, params![key], |row| row.get::<_, i64>(0))
            .optional()
            .map_err(ChangeSetError::store)?
            .map(counter_of)
            .transpose()
    }

    /// Reads how many versions one change set retains.
    ///
    /// The count is read from the primary key's own index, so no record or manifest is read.
    fn read_retained(connection: &Connection, key: &[u8]) -> Result<u64> {
        let retained: i64 = connection
            .query_row(PAIR_COUNT_SQL, params![key], |row| row.get(0))
            .map_err(ChangeSetError::store)?;
        counter_of(retained)
    }

    /// Reads one change set's counter and its count of retained versions.
    ///
    /// The two reads see one moment only when the caller holds a transaction around them.
    /// Returns nothing when there is no such change set.
    fn read_pair(
        connection: &Connection,
        change_set_id: ChangeSetId,
    ) -> Result<Option<(u64, u64)>> {
        let key = uuid_bytes(change_set_id.get());
        let Some(counter) = Self::read_counter(connection, &key)? else {
            return Ok(None);
        };
        Ok(Some((counter, Self::read_retained(connection, &key)?)))
    }

    /// Reads one change set's counter and its count of retained versions in one read
    /// transaction, so the two are what one moment held.
    ///
    /// Read one after the other on the bare connection, they could straddle another writer's
    /// commits: a version deleted before the first read and another stored between the two leave a
    /// counter and a count that equal the pair a list that still holds the deleted version was
    /// built at.
    fn read_pair_at_one_moment(
        &mut self,
        change_set_id: ChangeSetId,
    ) -> Result<Option<(u64, u64)>> {
        let snapshot = self
            .connection
            .transaction()
            .map_err(ChangeSetError::store)?;
        let key = uuid_bytes(change_set_id.get());
        let Some(counter) = Self::read_counter(&snapshot, &key)? else {
            return Ok(None);
        };
        #[cfg(feature = "fault-injection")]
        if let Some(between) = self.seams.between_reads.as_mut() {
            between();
        }
        let retained = Self::read_retained(&snapshot, &key)?;
        snapshot.commit().map_err(ChangeSetError::store)?;
        Ok(Some((counter, retained)))
    }

    /// Makes the dates of one change set current: keeps the list this store holds when the
    /// counter and the count are what it was built at, and builds it again from the rows when not.
    ///
    /// Returns false when there is no such change set. The build reads every retained version's
    /// date, behind its two blobs, so it runs here and nowhere an authority is held.
    fn dates_are_current(&mut self, change_set_id: ChangeSetId) -> Result<bool> {
        let Some(pair) = self.read_pair_at_one_moment(change_set_id)? else {
            return Ok(false);
        };
        let kept = self
            .dates
            .get(&change_set_id)
            .is_some_and(|dates| (dates.next_version, dates.retained) == pair);
        if !kept {
            self.build_dates(change_set_id)?;
        }
        Ok(true)
    }

    /// Builds the dates of one change set from its rows, the counter and the count read with
    /// them in one snapshot.
    fn build_dates(&mut self, change_set_id: ChangeSetId) -> Result<()> {
        let snapshot = self
            .connection
            .transaction()
            .map_err(ChangeSetError::store)?;
        let Some((next_version, retained)) = Self::read_pair(&snapshot, change_set_id)? else {
            return Err(ChangeSetError::UnknownVersion {
                detail: format!("no change set {change_set_id}").into(),
            });
        };
        let list = {
            let mut statement = snapshot
                .prepare(
                    "SELECT version, captured_at_ms FROM versions
                       WHERE change_set_id = ?1 ORDER BY version",
                )
                .map_err(ChangeSetError::store)?;
            statement
                .query_map(params![uuid_bytes(change_set_id.get())], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
                })
                .map_err(ChangeSetError::store)?
                .map(|row| {
                    let (version, date) = row.map_err(ChangeSetError::store)?;
                    Ok((counter_of(version)?, counter_of(date)?))
                })
                .collect::<Result<Vec<_>>>()?
        };
        snapshot.commit().map_err(ChangeSetError::store)?;
        #[cfg(feature = "fault-injection")]
        if let Some(probe) = &self.seams.probe {
            probe
                .scans
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            probe
                .rows_read
                .fetch_add(list.len() as u64, std::sync::atomic::Ordering::SeqCst);
        }
        let latest = list.iter().map(|&(_, date)| date).max().unwrap_or(0);
        self.dates.insert(
            change_set_id,
            Dates {
                next_version,
                retained,
                latest,
                list,
            },
        );
        Ok(())
    }

    /// Returns the lowest version of one change set that a viewer whose history begins at
    /// `bound` reaches, or nothing when no retained version is that far.
    ///
    /// Dates are not assumed to rise with numbers: a version that an earlier release dated before
    /// a version below it is as far back as the later one. The highest retained version dated
    /// before `bound` is the last one the viewer's history does not reach, and the floor is the
    /// lowest retained version above it, so the versions a viewer reaches are a suffix of the
    /// retained ones for any data. The floor is nothing when the change set has no retained
    /// version at or after `bound`, when it has no version at all, and when there is no such
    /// change set.
    ///
    /// The answer comes from the change set's dates in one pass over the list. When this store
    /// holds none, or another writer has moved them, they are built from the rows first, which
    /// reads every retained version's date behind its two blobs; a caller that holds an authority
    /// asks before it takes the hold.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::StoreUnavailable`] when the read fails.
    pub fn reach_floor(
        &mut self,
        change_set_id: ChangeSetId,
        bound: TimestampMs,
    ) -> Result<Option<ChangeSetVersion>> {
        if !self.dates_are_current(change_set_id)? {
            return Ok(None);
        }
        let Some(dates) = self.dates.get(&change_set_id) else {
            return Ok(None);
        };
        let mut floor = None;
        for &(version, date) in &dates.list {
            #[cfg(feature = "fault-injection")]
            if let Some(probe) = &self.seams.probe {
                probe
                    .floor_steps
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
            if date < bound.get() {
                // Everything below this version is out of reach as well.
                floor = None;
            } else if floor.is_none() {
                floor = Some(version);
            }
        }
        Ok(floor.map(ChangeSetVersion::new))
    }

    /// Takes one deleted version out of its change set's dates, when this store holds them.
    fn forget_version(&mut self, change_set_id: ChangeSetId, version: ChangeSetVersion) {
        let Some(dates) = self.dates.get_mut(&change_set_id) else {
            return;
        };
        if let Ok(position) = dates
            .list
            .binary_search_by_key(&version.get(), |&(number, _)| number)
        {
            let (_, date) = dates.list.remove(position);
            dates.retained = dates.retained.saturating_sub(1);
            if date == dates.latest {
                dates.latest = dates.list.iter().map(|&(_, date)| date).max().unwrap_or(0);
            }
        }
    }

    /// Sets the clock versions are dated by, or puts the wall clock back.
    ///
    /// Compiled with the fault-injection feature. Nothing in the service sets it.
    #[cfg(feature = "fault-injection")]
    pub fn set_clock(
        &mut self,
        clock: Option<std::sync::Arc<dyn Fn() -> TimestampMs + Send + Sync>>,
    ) {
        self.seams.clock = clock;
    }

    /// Sets what runs after a change set's dates are current and before the transaction that
    /// stores the next version opens.
    ///
    /// Compiled with the fault-injection feature. Nothing in the service sets it.
    #[cfg(feature = "fault-injection")]
    pub fn set_between(&mut self, between: Option<Box<dyn FnMut() + Send>>) {
        self.seams.between = between;
    }

    /// Sets the counts of what the dates have done.
    ///
    /// Compiled with the fault-injection feature. Nothing in the service sets it.
    #[cfg(feature = "fault-injection")]
    pub fn set_probe(&mut self, probe: Option<std::sync::Arc<DatesProbe>>) {
        self.seams.probe = probe;
    }

    /// Returns the dates this store holds for one change set, when it holds them.
    ///
    /// Compiled with the fault-injection feature, so a test can compare them with the rows.
    #[cfg(feature = "fault-injection")]
    #[must_use]
    pub fn dates_snapshot(&self, change_set_id: ChangeSetId) -> Option<DatesSnapshot> {
        self.dates.get(&change_set_id).map(|dates| DatesSnapshot {
            next_version: dates.next_version,
            retained: dates.retained,
            list: dates.list.clone(),
        })
    }

    /// Returns the next version number one change set hands out, or nothing when there is no such
    /// change set.
    ///
    /// Compiled with the fault-injection feature, so a test can read the counter itself.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::StoreUnavailable`] when the read fails or the stored counter is
    /// not one.
    #[cfg(feature = "fault-injection")]
    pub fn next_version(&self, change_set_id: ChangeSetId) -> Result<Option<u64>> {
        self.connection
            .query_row(
                "SELECT next_version FROM change_sets WHERE change_set_id = ?1",
                params![uuid_bytes(change_set_id.get())],
                |row| row.get::<_, i64>(0),
            )
            .optional()
            .map_err(ChangeSetError::store)?
            .map(|value| {
                u64::try_from(value).map_err(|_| ChangeSetError::StoreUnavailable {
                    detail: "the counter this store holds is not a counter".into(),
                })
            })
            .transpose()
    }

    /// Returns the highest version number one change set has, or nothing when it has none.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::StoreUnavailable`] when the read fails.
    pub fn latest_version(&self, change_set_id: ChangeSetId) -> Result<Option<ChangeSetVersion>> {
        let highest: Option<i64> = self
            .connection
            .query_row(
                "SELECT MAX(version) FROM versions WHERE change_set_id = ?1",
                params![uuid_bytes(change_set_id.get())],
                |row| row.get(0),
            )
            .optional()
            .map_err(ChangeSetError::store)?
            .flatten();
        highest
            .map(|value| {
                u64::try_from(value)
                    .map(ChangeSetVersion::new)
                    .map_err(|_| ChangeSetError::StoreUnavailable {
                        detail: "a version number this store holds is not a counter".into(),
                    })
            })
            .transpose()
    }

    /// Returns the highest version number each change set has, without reading any record or
    /// manifest.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::StoreUnavailable`] when the read fails or a stored identifier is
    /// not one.
    pub fn newest_versions(&self) -> Result<Vec<(ChangeSetId, ChangeSetVersion)>> {
        let mut statement = self
            .connection
            .prepare("SELECT change_set_id, MAX(version) FROM versions GROUP BY change_set_id")
            .map_err(ChangeSetError::store)?;
        statement
            .query_map([], |row| {
                Ok((
                    ChangeSetId::new(uuid_column(row, 0)?),
                    version_of(row.get::<_, i64>(1)?, 1)?,
                ))
            })
            .map_err(ChangeSetError::store)?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(ChangeSetError::store)
    }

    /// Returns one version's record as canonical bytes and the moment it was captured, without
    /// reading its manifest.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::StoreUnavailable`] when the read fails.
    pub fn version_record(
        &self,
        change_set_id: ChangeSetId,
        version: ChangeSetVersion,
    ) -> Result<Option<(Vec<u8>, TimestampMs)>> {
        self.connection
            .query_row(
                "SELECT record, captured_at_ms FROM versions
                   WHERE change_set_id = ?1 AND version = ?2",
                params![
                    uuid_bytes(change_set_id.get()),
                    i64::try_from(version.get()).map_err(ChangeSetError::store)?
                ],
                |row| {
                    Ok((
                        row.get::<_, Vec<u8>>(0)?,
                        TimestampMs::new(row.get::<_, i64>(1)? as u64),
                    ))
                },
            )
            .optional()
            .map_err(ChangeSetError::store)
    }

    /// Returns one version.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::StoreUnavailable`] when the read fails.
    pub fn version(
        &self,
        change_set_id: ChangeSetId,
        version: ChangeSetVersion,
    ) -> Result<Option<VersionRow>> {
        self.connection
            .query_row(
                "SELECT content_digest, consistency, base_revision, derived_from, record, manifest,
                        captured_at_ms
                   FROM versions WHERE change_set_id = ?1 AND version = ?2",
                params![
                    uuid_bytes(change_set_id.get()),
                    i64::try_from(version.get()).map_err(ChangeSetError::store)?
                ],
                |row| {
                    Ok(VersionRow {
                        change_set_id,
                        version,
                        content_digest: digest_column(row, 0)?,
                        consistency: consistency_of(&row.get::<_, String>(1)?)
                            .ok_or_else(|| unknown(1, "a consistency class"))?,
                        base_revision: row.get(2)?,
                        derived_from: row
                            .get::<_, Option<i64>>(3)?
                            .map(|value| version_of(value, 3))
                            .transpose()?,
                        record: row.get(4)?,
                        manifest: row.get(5)?,
                        captured_at_ms: TimestampMs::new(row.get::<_, i64>(6)? as u64),
                    })
                },
            )
            .optional()
            .map_err(ChangeSetError::store)
    }

    /// Returns every version of one change set, oldest first.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::StoreUnavailable`] when the read fails.
    pub fn versions(&self, change_set_id: ChangeSetId) -> Result<Vec<VersionRow>> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT version, content_digest, consistency, base_revision, derived_from, record,
                        manifest, captured_at_ms
                   FROM versions WHERE change_set_id = ?1 ORDER BY version",
            )
            .map_err(ChangeSetError::store)?;
        let rows = statement
            .query_map(params![uuid_bytes(change_set_id.get())], |row| {
                Ok(VersionRow {
                    change_set_id,
                    version: version_of(row.get::<_, i64>(0)?, 0)?,
                    content_digest: digest_column(row, 1)?,
                    consistency: consistency_of(&row.get::<_, String>(2)?)
                        .ok_or_else(|| unknown(2, "a consistency class"))?,
                    base_revision: row.get(3)?,
                    derived_from: row
                        .get::<_, Option<i64>>(4)?
                        .map(|value| version_of(value, 4))
                        .transpose()?,
                    record: row.get(5)?,
                    manifest: row.get(6)?,
                    captured_at_ms: TimestampMs::new(row.get::<_, i64>(7)? as u64),
                })
            })
            .map_err(ChangeSetError::store)?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(ChangeSetError::store)?;
        Ok(rows)
    }

    /// Returns everything inside this store that names one version.
    ///
    /// Every count runs inside the caller's own transaction, so nothing can be recorded between
    /// the counting and a removal that depends on it.
    fn held_by(
        transaction: &Transaction<'_>,
        change_set_id: ChangeSetId,
        version: ChangeSetVersion,
    ) -> Result<Vec<String>> {
        let set = uuid_bytes(change_set_id.get());
        let number = version.get() as i64;
        let mut held = Vec::new();
        for (statement, what) in [
            (
                "SELECT COUNT(*) FROM materialisations
                  WHERE change_set_id = ?1 AND version = ?2 AND released_at_ms IS NULL",
                "materialisation(s) that have not been released",
            ),
            (
                "SELECT COUNT(*) FROM evidence WHERE change_set_id = ?1 AND version = ?2
                   AND kind <> 'materialisation'",
                "evidence reference(s)",
            ),
            (
                "SELECT COUNT(*) FROM versions WHERE change_set_id = ?1 AND derived_from = ?2",
                "later version(s) derived from this one",
            ),
            (
                "SELECT COUNT(*) FROM results r
                   JOIN materialisations m ON m.materialisation_id = r.materialisation_id
                  WHERE (m.change_set_id = ?1 AND m.version = ?2)
                     OR (r.tested_change_set_id = ?1 AND r.tested_version = ?2)
                     OR (r.derived_change_set_id = ?1 AND r.derived_version = ?2)",
                "recorded result(s)",
            ),
            (
                "SELECT COUNT(*) FROM applies
                  WHERE (change_set_id = ?1 AND version = ?2)
                     OR (before_change_set_id = ?1 AND before_version = ?2)
                     OR (after_change_set_id = ?1 AND after_version = ?2)",
                "apply record(s) that name it",
            ),
        ] {
            let count: i64 = transaction
                .query_row(statement, params![set, number], |row| row.get(0))
                .map_err(ChangeSetError::store)?;
            if count > 0 {
                held.push(format!("{count} {what}"));
            }
        }
        Ok(held)
    }

    /// Returns everything inside this store that names one version, for a caller that shows it.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::StoreUnavailable`] when the read fails.
    pub fn held_by_anything(
        &mut self,
        change_set_id: ChangeSetId,
        version: ChangeSetVersion,
    ) -> Result<Vec<String>> {
        let transaction = self
            .connection
            .transaction()
            .map_err(ChangeSetError::store)?;
        let held = Self::held_by(&transaction, change_set_id, version)?;
        transaction.commit().map_err(ChangeSetError::store)?;
        Ok(held)
    }

    /// Refuses when one version is not there, inside the caller's own transaction.
    ///
    /// Every row that names a version is written under this, so a deletion that ran between a
    /// caller's reading of the version and its write finds the write refused rather than leaving
    /// a reference to something that is gone.
    fn require_version(
        transaction: &Transaction<'_>,
        change_set_id: ChangeSetId,
        version: ChangeSetVersion,
    ) -> Result<()> {
        let held: i64 = transaction
            .query_row(
                "SELECT COUNT(*) FROM versions WHERE change_set_id = ?1 AND version = ?2",
                params![uuid_bytes(change_set_id.get()), version.get() as i64],
                |row| row.get(0),
            )
            .map_err(ChangeSetError::store)?;
        if held == 0 {
            return Err(ChangeSetError::UnknownVersion {
                detail: format!(
                    "version {} of change set {change_set_id} is not there any more",
                    version.get()
                )
                .into(),
            });
        }
        Ok(())
    }

    /// Replaces the record a caller reads for one materialisation.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::StoreUnavailable`] when the write fails.
    pub fn set_materialisation_record(
        &self,
        materialisation_id: MaterialisationId,
        record: &[u8],
    ) -> Result<()> {
        self.connection
            .execute(
                "UPDATE materialisations SET record = ?2 WHERE materialisation_id = ?1",
                params![uuid_bytes(materialisation_id.get()), record],
            )
            .map_err(ChangeSetError::store)?;
        Ok(())
    }

    /// Removes one version, once nothing inside this store names it.
    ///
    /// The counting and the removal are **one transaction**, so nothing can record a
    /// materialisation, a result, an apply or a piece of evidence between them. What this cannot
    /// cover is the project service's own pin, which lives in another store; the service checks
    /// that first and the reference says so.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::WrongState`] naming everything that still holds it, and
    /// [`ChangeSetError::StoreUnavailable`] when the write fails.
    pub fn delete_version_if_unheld(
        &mut self,
        change_set_id: ChangeSetId,
        version: ChangeSetVersion,
        admitted: Option<&dyn StillAdmitted>,
    ) -> Result<()> {
        // The counting and the removal are one transaction, held under the authority the request
        // arrived under: a deletion cannot commit under authority that ran out while it waited for
        // this lock, and nothing can record a holder between the count and the removal.
        self.write_held(admitted, |transaction| {
            let held = Self::held_by(transaction, change_set_id, version)?;
            if !held.is_empty() {
                return Err(ChangeSetError::WrongState {
                    detail: format!(
                        "this version is still held, so it is not deleted: {}",
                        held.join("; ")
                    )
                    .into(),
                });
            }
            let key = params![uuid_bytes(change_set_id.get()), version.get() as i64];
            for statement in [
                "DELETE FROM version_objects WHERE change_set_id = ?1 AND version = ?2",
                "DELETE FROM evidence WHERE change_set_id = ?1 AND version = ?2",
                "DELETE FROM versions WHERE change_set_id = ?1 AND version = ?2",
            ] {
                transaction
                    .execute(statement, key)
                    .map_err(ChangeSetError::store)?;
            }
            Ok(())
        })?;
        self.forget_version(change_set_id, version);
        Ok(())
    }

    // ----- materialisations and results ---------------------------------------------------------

    /// Records one materialisation, with the evidence reference that accounts for it.
    ///
    /// The two commit together, so a materialisation that exists is always one a deletion has to
    /// account for.
    ///
    /// # Errors
    ///
    /// Returns whatever `admitted` answers a withdrawn authority with, and
    /// [`ChangeSetError::StoreUnavailable`] when the write fails.
    pub fn insert_materialisation(
        &mut self,
        row: &MaterialisationRow,
        admitted: Option<&dyn StillAdmitted>,
    ) -> Result<()> {
        // Not one byte of a materialisation is written until this row is in, so this transaction
        // is where a materialisation's authority is decided: a request whose authority ran out
        // while it waited for this lock writes no row and therefore no directory content.
        self.write_held(admitted, |transaction| {
            Self::require_version(transaction, row.change_set_id, row.version)?;
            transaction
                .execute(
                    "INSERT INTO materialisations
                       (materialisation_id, change_set_id, version, purpose, record,
                        directory_name, identity_device, identity_file_id, identity_fs,
                        created_at_ms, released_at_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, NULL)",
                    params![
                        uuid_bytes(row.materialisation_id.get()),
                        uuid_bytes(row.change_set_id.get()),
                        row.version.get() as i64,
                        purpose_text(row.purpose),
                        row.record,
                        row.directory_name,
                        row.identity.object.device as i64,
                        row.identity.object.file_id as i64,
                        row.identity.filesystem,
                        row.created_at_ms.get() as i64,
                    ],
                )
                .map_err(ChangeSetError::store)?;
            transaction
                .execute(
                    "INSERT OR REPLACE INTO evidence
                       (change_set_id, version, kind, detail, recorded_at_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![
                        uuid_bytes(row.change_set_id.get()),
                        row.version.get() as i64,
                        evidence_text(EvidenceKind::Materialisation),
                        format!("materialisation {}", row.materialisation_id),
                        row.created_at_ms.get() as i64,
                    ],
                )
                .map_err(ChangeSetError::store)?;
            Ok(())
        })
    }

    /// Returns one materialisation.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::StoreUnavailable`] when the read fails.
    pub fn materialisation(
        &self,
        materialisation_id: MaterialisationId,
    ) -> Result<Option<MaterialisationRow>> {
        self.connection
            .query_row(
                "SELECT change_set_id, version, purpose, record, directory_name, identity_device,
                        identity_file_id, created_at_ms, released_at_ms, identity_fs
                   FROM materialisations WHERE materialisation_id = ?1",
                params![uuid_bytes(materialisation_id.get())],
                |row| {
                    Ok(MaterialisationRow {
                        materialisation_id,
                        change_set_id: ChangeSetId::new(uuid_column(row, 0)?),
                        version: version_of(row.get::<_, i64>(1)?, 1)?,
                        purpose: purpose_of(&row.get::<_, String>(2)?)
                            .ok_or_else(|| unknown(2, "a materialisation purpose"))?,
                        record: row.get(3)?,
                        directory_name: row.get(4)?,
                        identity: kr_transfer::RecordedIdentity::from_parts(
                            row.get::<_, i64>(5)? as u64,
                            row.get::<_, i64>(6)? as u64,
                            row.get(9)?,
                        ),
                        created_at_ms: TimestampMs::new(row.get::<_, i64>(7)? as u64),
                        released_at_ms: row
                            .get::<_, Option<i64>>(8)?
                            .map(|value| TimestampMs::new(value as u64)),
                    })
                },
            )
            .optional()
            .map_err(ChangeSetError::store)
    }

    /// Returns every materialisation of one version that has not been released.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::StoreUnavailable`] when the read fails.
    pub fn materialisations(
        &self,
        change_set_id: ChangeSetId,
        version: ChangeSetVersion,
        include_released: bool,
    ) -> Result<Vec<MaterialisationRow>> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT materialisation_id, purpose, record, directory_name, identity_device,
                        identity_file_id, created_at_ms, released_at_ms, identity_fs
                   FROM materialisations
                  WHERE change_set_id = ?1 AND version = ?2
                    AND (?3 OR released_at_ms IS NULL)
                  ORDER BY created_at_ms",
            )
            .map_err(ChangeSetError::store)?;
        let rows = statement
            .query_map(
                params![
                    uuid_bytes(change_set_id.get()),
                    version.get() as i64,
                    include_released
                ],
                |row| {
                    Ok(MaterialisationRow {
                        materialisation_id: MaterialisationId::new(uuid_column(row, 0)?),
                        change_set_id,
                        version,
                        purpose: purpose_of(&row.get::<_, String>(1)?)
                            .ok_or_else(|| unknown(1, "a materialisation purpose"))?,
                        record: row.get(2)?,
                        directory_name: row.get(3)?,
                        identity: kr_transfer::RecordedIdentity::from_parts(
                            row.get::<_, i64>(4)? as u64,
                            row.get::<_, i64>(5)? as u64,
                            row.get(8)?,
                        ),
                        created_at_ms: TimestampMs::new(row.get::<_, i64>(6)? as u64),
                        released_at_ms: row
                            .get::<_, Option<i64>>(7)?
                            .map(|value| TimestampMs::new(value as u64)),
                    })
                },
            )
            .map_err(ChangeSetError::store)?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(ChangeSetError::store)?;
        Ok(rows)
    }

    /// Replaces the identity one materialisation's directory was recorded under by what the
    /// directory has now, only while the row still carries what it replaces.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::StoreUnavailable`] when the write fails.
    pub fn settle_materialisation(
        &self,
        materialisation_id: MaterialisationId,
        was: kr_transfer::RecordedIdentity,
        now: kr_transfer::RecordedIdentity,
    ) -> Result<()> {
        let changed = self
            .connection
            .execute(
                "UPDATE materialisations SET identity_device = ?3, identity_fs = ?5
                  WHERE materialisation_id = ?1 AND identity_device = ?2 AND identity_file_id = ?6
                    AND identity_fs IS ?4",
                params![
                    uuid_bytes(materialisation_id.get()),
                    was.object.device as i64,
                    now.object.device as i64,
                    was.filesystem,
                    now.filesystem,
                    was.object.file_id as i64,
                ],
            )
            .map_err(ChangeSetError::store)?;
        if changed >= 1
            || self
                .connection
                .query_row(
                    "SELECT identity_device, identity_file_id, identity_fs FROM materialisations
                      WHERE materialisation_id = ?1",
                    params![uuid_bytes(materialisation_id.get())],
                    |row| {
                        Ok(kr_transfer::RecordedIdentity::from_parts(
                            row.get::<_, i64>(0)? as u64,
                            row.get::<_, i64>(1)? as u64,
                            row.get(2)?,
                        ))
                    },
                )
                .ok()
                == Some(now)
        {
            Ok(())
        } else {
            Err(ChangeSetError::store(
                "the materialisation's record changed while it was being checked",
            ))
        }
    }

    /// Marks one materialisation released and replaces the record a caller reads.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::StoreUnavailable`] when the write fails.
    pub fn release_materialisation(
        &self,
        materialisation_id: MaterialisationId,
        record: &[u8],
        at_ms: TimestampMs,
    ) -> Result<()> {
        self.connection
            .execute(
                "UPDATE materialisations SET released_at_ms = ?2, record = ?3
                  WHERE materialisation_id = ?1",
                params![
                    uuid_bytes(materialisation_id.get()),
                    at_ms.get() as i64,
                    record
                ],
            )
            .map_err(ChangeSetError::store)?;
        Ok(())
    }

    /// Records one result, with the evidence reference that accounts for it.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::StoreUnavailable`] when the write fails.
    pub fn insert_result(&mut self, row: &ResultRow) -> Result<()> {
        let transaction = self
            .connection
            .transaction()
            .map_err(ChangeSetError::store)?;
        Self::require_version(&transaction, row.input_change_set_id, row.input_version)?;
        for named in [row.tested_version, row.derived_output_version]
            .into_iter()
            .flatten()
        {
            if named != (row.input_change_set_id, row.input_version) {
                Self::require_version(&transaction, named.0, named.1)?;
            }
        }
        transaction
            .execute(
                "INSERT INTO results
                   (result_id, materialisation_id, tested_source, tested_change_set_id,
                    tested_version, derived_change_set_id, derived_version, record,
                    recorded_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    uuid_bytes(kr_ipc::new_uuid()),
                    uuid_bytes(row.materialisation_id.get()),
                    tested_text(row.tested_source),
                    row.tested_version.map(|(set, _)| uuid_bytes(set.get())),
                    row.tested_version.map(|(_, version)| version.get() as i64),
                    row.derived_output_version
                        .map(|(set, _)| uuid_bytes(set.get())),
                    row.derived_output_version
                        .map(|(_, version)| version.get() as i64),
                    row.record,
                    row.recorded_at_ms.get() as i64,
                ],
            )
            .map_err(ChangeSetError::store)?;
        // A result is evidence about the version it ran against and about the version it
        // attests, which are the same version only when the materialisation was unmodified.
        // Both are written here, in the same transaction as the result itself: an indeterminate
        // result is exactly what a person has to see before the version it ran against goes.
        let mut named = vec![(row.input_change_set_id, row.input_version)];
        for other in [row.tested_version, row.derived_output_version]
            .into_iter()
            .flatten()
        {
            if !named.contains(&other) {
                named.push(other);
            }
        }
        for (set, version) in named {
            transaction
                .execute(
                    "INSERT OR REPLACE INTO evidence
                       (change_set_id, version, kind, detail, recorded_at_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![
                        uuid_bytes(set.get()),
                        version.get() as i64,
                        evidence_text(EvidenceKind::TestResult),
                        format!(
                            "a result against materialisation {}",
                            row.materialisation_id
                        ),
                        row.recorded_at_ms.get() as i64,
                    ],
                )
                .map_err(ChangeSetError::store)?;
        }
        transaction.commit().map_err(ChangeSetError::store)
    }

    /// Returns every materialisation a result is recorded against, in one read of the table.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::StoreUnavailable`] when the read fails.
    pub fn materialisations_with_a_result(
        &self,
    ) -> Result<std::collections::HashSet<MaterialisationId>> {
        let mut statement = self
            .connection
            .prepare("SELECT DISTINCT materialisation_id FROM results")
            .map_err(ChangeSetError::store)?;
        statement
            .query_map([], |row| Ok(MaterialisationId::new(uuid_column(row, 0)?)))
            .map_err(ChangeSetError::store)?
            .collect::<std::result::Result<_, _>>()
            .map_err(ChangeSetError::store)
    }

    /// Returns every result recorded against the materialisations of one version.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::StoreUnavailable`] when the read fails.
    pub fn results(
        &self,
        change_set_id: ChangeSetId,
        version: ChangeSetVersion,
    ) -> Result<Vec<ResultRow>> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT r.materialisation_id, r.tested_source, r.tested_change_set_id,
                        r.tested_version, r.record, r.recorded_at_ms,
                        r.derived_change_set_id, r.derived_version
                   FROM results r
                   JOIN materialisations m ON m.materialisation_id = r.materialisation_id
                  WHERE m.change_set_id = ?1 AND m.version = ?2
                  ORDER BY r.recorded_at_ms",
            )
            .map_err(ChangeSetError::store)?;
        let rows = statement
            .query_map(
                params![uuid_bytes(change_set_id.get()), version.get() as i64],
                |row| {
                    let set: Option<Vec<u8>> = row.get(2)?;
                    let number: Option<i64> = row.get(3)?;
                    let derived_set: Option<Vec<u8>> = row.get(6)?;
                    let derived_number: Option<i64> = row.get(7)?;
                    Ok(ResultRow {
                        materialisation_id: MaterialisationId::new(uuid_column(row, 0)?),
                        input_change_set_id: change_set_id,
                        input_version: version,
                        tested_source: tested_of(&row.get::<_, String>(1)?)
                            .ok_or_else(|| unknown(1, "a tested-source class"))?,
                        tested_version: pair(set, number)?,
                        derived_output_version: pair(derived_set, derived_number)?,
                        record: row.get(4)?,
                        recorded_at_ms: TimestampMs::new(row.get::<_, i64>(5)? as u64),
                    })
                },
            )
            .map_err(ChangeSetError::store)?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(ChangeSetError::store)?;
        Ok(rows)
    }

    // ----- evidence ------------------------------------------------------------------------------

    /// Records one piece of evidence against a version.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::StoreUnavailable`] when the write fails.
    pub fn record_evidence(&self, row: &EvidenceRow) -> Result<()> {
        self.connection
            .execute(
                "INSERT OR REPLACE INTO evidence
                   (change_set_id, version, kind, detail, recorded_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    uuid_bytes(row.change_set_id.get()),
                    row.version.get() as i64,
                    evidence_text(row.kind),
                    kr_project::git::redact(&row.detail),
                    row.recorded_at_ms.get() as i64,
                ],
            )
            .map_err(ChangeSetError::store)?;
        Ok(())
    }

    /// Returns every piece of evidence that names one version.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::StoreUnavailable`] when the read fails.
    pub fn evidence(
        &self,
        change_set_id: ChangeSetId,
        version: ChangeSetVersion,
    ) -> Result<Vec<EvidenceRow>> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT kind, detail, recorded_at_ms FROM evidence
                  WHERE change_set_id = ?1 AND version = ?2
                  ORDER BY recorded_at_ms, kind, detail",
            )
            .map_err(ChangeSetError::store)?;
        let rows = statement
            .query_map(
                params![uuid_bytes(change_set_id.get()), version.get() as i64],
                |row| {
                    Ok(EvidenceRow {
                        change_set_id,
                        version,
                        kind: evidence_of(&row.get::<_, String>(0)?)
                            .ok_or_else(|| unknown(0, "an evidence kind"))?,
                        // The rule applies where a column is read as well as where it is written,
                        // because a store an earlier build wrote holds what that build composed.
                        detail: kr_project::git::redact(&row.get::<_, String>(1)?),
                        recorded_at_ms: TimestampMs::new(row.get::<_, i64>(2)? as u64),
                    })
                },
            )
            .map_err(ChangeSetError::store)?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(ChangeSetError::store)?;
        Ok(rows)
    }

    // ----- repositories ------------------------------------------------------------------------

    /// Returns the repository this host first found behind one independent clone.
    ///
    /// An independent clone is its own repository, which the project service holds to the Git
    /// directory it recorded for the clone. What this host itself found the first time it read
    /// that workspace is kept here as well, so a repository substituted underneath the same path
    /// before the project service had a record of the clone's own is refused rather than
    /// captured.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::StoreUnavailable`] when the read fails.
    pub fn clone_repository(
        &self,
        workspace_id: WorkspaceId,
    ) -> Result<Option<kr_transfer::RecordedIdentity>> {
        self.connection
            .query_row(
                "SELECT git_dir, git_dir_fs FROM clone_repositories WHERE workspace_id = ?1",
                params![workspace_id.get().as_bytes()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<kr_transfer::FilesystemId>>(1)?,
                    ))
                },
            )
            .optional()
            .map_err(ChangeSetError::store)?
            .map(|(numbers, filesystem)| {
                // The two numbers as the identity writes them, `device:file_id`.
                let (device, file_id) = numbers
                    .split_once(':')
                    .and_then(|(device, file_id)| {
                        Some((device.parse::<u64>().ok()?, file_id.parse::<u64>().ok()?))
                    })
                    .ok_or_else(|| ChangeSetError::StoreUnavailable {
                        detail: "the record of the repository behind an independent clone does \
                                 not hold two numbers"
                            .into(),
                    })?;
                Ok(kr_transfer::RecordedIdentity::from_parts(
                    device, file_id, filesystem,
                ))
            })
            .transpose()
    }

    /// Records the repository behind one independent clone, the first time this host reads it,
    /// and replaces what an earlier reading recorded by what the repository is now.
    ///
    /// A repository found under another device number, or one recorded before filesystems were,
    /// is the recorded one, and the record takes what it is now. `was` is what the record carries,
    /// when it carries one the repository is the same as.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::StoreUnavailable`] when the write fails.
    pub fn record_clone_repository(
        &mut self,
        workspace_id: WorkspaceId,
        git_dir: kr_transfer::RecordedIdentity,
        was: Option<kr_transfer::RecordedIdentity>,
        now: TimestampMs,
        admitted: Option<&dyn StillAdmitted>,
    ) -> Result<()> {
        // The first thing a capture of an independent clone writes, and every later open of that
        // workspace is compared against it, so it is an effect like any other.
        self.write_held(admitted, |transaction| {
            transaction
                .execute(
                    "INSERT OR IGNORE INTO clone_repositories
                       (workspace_id, git_dir, git_dir_fs, recorded_at_ms)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![
                        workspace_id.get().as_bytes(),
                        git_dir.object.to_string(),
                        git_dir.filesystem,
                        now.get() as i64
                    ],
                )
                .map_err(ChangeSetError::store)?;
            if let Some(was) = was {
                transaction
                    .execute(
                        "UPDATE clone_repositories SET git_dir = ?3, git_dir_fs = ?5
                          WHERE workspace_id = ?1 AND git_dir = ?2 AND git_dir_fs IS ?4",
                        params![
                            workspace_id.get().as_bytes(),
                            was.object.to_string(),
                            git_dir.object.to_string(),
                            was.filesystem,
                            git_dir.filesystem,
                        ],
                    )
                    .map_err(ChangeSetError::store)?;
            }
            Ok(())
        })
    }

    // ----- actions ---------------------------------------------------------------------------

    /// Whether the store at `path` holds a record of this actor's action, whatever the action did.
    ///
    /// It is asked through a connection of its own and takes nothing the service holds, so it
    /// waits for no work the service is doing. A store that is not there holds none.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::StoreUnavailable`] when the store cannot be read.
    pub fn holds_action(path: &Path, actor_id: &ActorId, action_id: Uuid) -> Result<bool> {
        kr_flush::release::holds_a_row(
            path,
            "SELECT 1 FROM actions WHERE actor_id = ?1 AND action_id = ?2",
            params![actor_id.as_str(), action_id.as_bytes().to_vec()],
        )
        .map_err(ChangeSetError::store)
    }

    /// Returns one action's retained outcome, when this service has one.
    ///
    /// A successful answer is kept whole and carries free text of its own, so it comes back
    /// through the rule: this is the last place this host can reach what an earlier build recorded
    /// before a repeat of the action returns it.
    ///
    /// A claim that holds no outcome yet is answered as `OUTCOME_UNKNOWN`, never as absent: the
    /// action was claimed, and a repeat of it, after a restart or after the window it was admitted
    /// under has gone, is told what is known rather than meeting a freshness check as though it
    /// were new.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::IdConflict`] when the identifier was used for a different
    /// request, and [`ChangeSetError::StoreUnavailable`] when the read fails.
    pub fn retained_action(
        &self,
        actor_id: &ActorId,
        action_id: Uuid,
        method: &str,
        payload_digest: Digest256,
    ) -> Result<Option<RetainedOutcome>> {
        let row: Option<StoredAction> = self
            .connection
            .query_row(
                "SELECT method, payload_digest, result, error_code, error_detail
                   FROM actions WHERE actor_id = ?1 AND action_id = ?2",
                params![actor_id.as_str(), action_id.as_bytes().to_vec()],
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
            .map_err(ChangeSetError::store)?;
        let Some((stored_method, stored_digest, result, code, detail)) = row else {
            return Ok(None);
        };
        if stored_method != method || digest_of_slice(&stored_digest) != Some(payload_digest) {
            return Err(ChangeSetError::IdConflict {
                action: action_id.to_string().into(),
                method: stored_method.into(),
            });
        }
        // A claim with no outcome is a claim, not an absence: an earlier copy of this action took
        // it before its effect and has not said what it came to, whether it is still running or
        // its daemon stopped first. The action is not performed again under the claim, so the
        // answer is that what it did is not established, and it is given here, where the freshness
        // of the request is not yet asked.
        match (result, code) {
            (Some(result), _) => Ok(Some(RetainedOutcome::Ok(
                crate::answer::protect_stored_result(method, &result)?,
            ))),
            (None, Some(code)) => {
                let failure = kr_protocol::error::KeptFailure::read(&code, |_| {
                    kr_project::git::redact(&detail.unwrap_or_default())
                });
                Ok(Some(RetainedOutcome::Error {
                    code: failure.code,
                    detail: failure.detail,
                }))
            }
            (None, None) => Ok(Some(RetainedOutcome::Error {
                code: ErrorCode::OutcomeUnknown,
                detail: UNFINISHED_CLAIM.to_owned(),
            })),
        }
    }

    /// Claims one action before its effect runs.
    ///
    /// Returns true when this caller won the claim and may act. A caller that loses reads the
    /// record: one action, one effect, and the loser is answered from the winner's reply rather
    /// than performing the work a second time.
    ///
    /// The claim is durable and it is written **before** anything happens, which is what stops two
    /// copies of one action both capturing, both materialising or both writing a working tree.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::IdConflict`] when the identifier was used for a different
    /// request, and [`ChangeSetError::StoreUnavailable`] when the write fails.
    pub fn claim_action(
        &mut self,
        actor_id: &ActorId,
        action_id: Uuid,
        method: &str,
        payload_digest: Digest256,
        admitted: Option<&dyn StillAdmitted>,
    ) -> Result<bool> {
        // The claim is what says this copy of this action is the one performing it, so it is the
        // row every effect of this service follows. Holding the authority around this transaction
        // puts the decision to act and the authority to act together: a mutation whose authority
        // ran out while it waited for this lock leaves no claim behind, and the next attempt finds
        // nothing to conflict with rather than a row nobody can settle.
        self.write_held(admitted, |transaction| {
            let inserted = transaction
                .execute(
                    "INSERT INTO actions (actor_id, action_id, method, payload_digest, result,
                                          error_code, error_detail, recorded_at_ms)
                     VALUES (?1, ?2, ?3, ?4, NULL, NULL, NULL, ?5)
                     ON CONFLICT (actor_id, action_id) DO NOTHING",
                    params![
                        actor_id.as_str(),
                        action_id.as_bytes().to_vec(),
                        method,
                        payload_digest.as_bytes().to_vec(),
                        kr_ipc::now_ms().get() as i64,
                    ],
                )
                .map_err(ChangeSetError::store)?;
            if inserted == 1 {
                return Ok(true);
            }
            // Somebody else holds it. The identifier is checked against what it was first used
            // for, so a different request under one identifier is a conflict rather than a second
            // effect.
            let stored: Option<(String, Vec<u8>)> = transaction
                .query_row(
                    "SELECT method, payload_digest FROM actions
                      WHERE actor_id = ?1 AND action_id = ?2",
                    params![actor_id.as_str(), action_id.as_bytes().to_vec()],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
                .map_err(ChangeSetError::store)?;
            let Some((stored_method, stored_digest)) = stored else {
                return Err(ChangeSetError::StoreUnavailable {
                    detail: "an action row that conflicted could not be read back".into(),
                });
            };
            if stored_method != method || digest_of_slice(&stored_digest) != Some(payload_digest) {
                return Err(ChangeSetError::IdConflict {
                    action: action_id.to_string().into(),
                    method: stored_method.into(),
                });
            }
            Ok(false)
        })
    }

    /// Settles one action this caller claimed.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::StoreUnavailable`] when the write fails.
    pub fn settle_action(
        &self,
        actor_id: &ActorId,
        action_id: Uuid,
        method: &str,
        payload_digest: Digest256,
        outcome: &RetainedOutcome,
    ) -> Result<()> {
        let (result, code, detail) = match outcome {
            RetainedOutcome::Ok(result) => (Some(result.clone()), None, None),
            RetainedOutcome::Error { code, detail } => (
                None,
                Some(code.as_str().to_owned()),
                // A retained failure is read back by whoever repeats the action, and it is kept,
                // so the rule is applied here as well as where the message was composed.
                Some(kr_project::git::redact(detail)),
            ),
        };
        self.connection
            .execute(
                "UPDATE actions SET result = ?5, error_code = ?6, error_detail = ?7
                  WHERE actor_id = ?1 AND action_id = ?2 AND method = ?3 AND payload_digest = ?4
                    AND result IS NULL AND error_code IS NULL",
                params![
                    actor_id.as_str(),
                    action_id.as_bytes().to_vec(),
                    method,
                    payload_digest.as_bytes().to_vec(),
                    result,
                    code,
                    detail,
                ],
            )
            .map_err(ChangeSetError::store)?;
        Ok(())
    }

    /// Returns one action's claim when it is open, for a recovery that has to settle it.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::StoreUnavailable`] when the read fails.
    pub fn open_claim(&self, action_id: Uuid) -> Result<Option<OpenClaim>> {
        self.connection
            .query_row(
                "SELECT actor_id, method, payload_digest FROM actions
                  WHERE action_id = ?1 AND result IS NULL AND error_code IS NULL",
                params![action_id.as_bytes().to_vec()],
                |row| {
                    let digest: Vec<u8> = row.get(2)?;
                    Ok(OpenClaim {
                        actor_id: ActorId::new(row.get::<_, String>(0)?.as_str()).map_err(
                            |_| {
                                unreadable(
                                    0,
                                    rusqlite::types::Type::Text,
                                    "an actor this store holds is not a principal",
                                )
                            },
                        )?,
                        method: row.get(1)?,
                        payload_digest: digest_of_slice(&digest).ok_or_else(|| {
                            unreadable(
                                2,
                                rusqlite::types::Type::Blob,
                                "a digest this store holds is not thirty-two bytes",
                            )
                        })?,
                    })
                },
            )
            .optional()
            .map_err(ChangeSetError::store)
    }

    /// Returns every apply whose action claim is still open, whether or not the apply is decided.
    ///
    /// A daemon that stopped between settling an apply and answering its action leaves exactly
    /// this: an apply that says what it came to and a caller that would be told nothing. Recovery
    /// reads them back together and answers from the apply.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::StoreUnavailable`] when the read fails.
    pub fn applies_with_open_claims(&self) -> Result<Vec<ActionId>> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT applies.action_id FROM applies
                   JOIN actions ON actions.action_id = applies.action_id
                  WHERE actions.result IS NULL AND actions.error_code IS NULL
                  ORDER BY applies.started_at_ms",
            )
            .map_err(ChangeSetError::store)?;
        let rows = statement
            .query_map([], |row| {
                let id: Vec<u8> = row.get(0)?;
                Ok(ActionId::new(uuid_of(&id, 0)?))
            })
            .map_err(ChangeSetError::store)?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(ChangeSetError::store)?;
        Ok(rows)
    }

    /// Returns every apply that still has a staged temporary recorded against it.
    ///
    /// Whatever the apply came to. A staged temporary is an obligation of this host's own: it does
    /// not end when the apply that made it is settled, because a live removal this host could not
    /// finish leaves the record behind and the apply is decided all the same.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::StoreUnavailable`] when the read fails.
    pub fn applies_with_staged_paths(&self) -> Result<Vec<ActionId>> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT DISTINCT action_id FROM apply_progress
                  WHERE staged_entry IS NOT NULL ORDER BY action_id",
            )
            .map_err(ChangeSetError::store)?;
        let rows = statement
            .query_map([], |row| {
                let id: Vec<u8> = row.get(0)?;
                Ok(ActionId::new(uuid_of(&id, 0)?))
            })
            .map_err(ChangeSetError::store)?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(ChangeSetError::store)?;
        Ok(rows)
    }

    /// Records one action's outcome, leaving an existing row alone.
    ///
    /// Returns the record that was already there, when another copy of the action recorded first,
    /// or an unknown outcome when another copy claimed the action and has recorded none. That
    /// record is the answer both callers get: one action, one receipt.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::IdConflict`] when the identifier was used for a different
    /// request, and [`ChangeSetError::StoreUnavailable`] when the write fails.
    pub fn record_action(
        &self,
        actor_id: &ActorId,
        action_id: Uuid,
        method: &str,
        payload_digest: Digest256,
        outcome: &RetainedOutcome,
    ) -> Result<Option<RetainedOutcome>> {
        let (result, code, detail) = match outcome {
            RetainedOutcome::Ok(result) => (Some(result.clone()), None, None),
            RetainedOutcome::Error { code, detail } => (
                None,
                Some(code.as_str().to_owned()),
                // A retained failure is read back by whoever repeats the action, and it is kept,
                // so the rule is applied here as well as where the message was composed.
                Some(kr_project::git::redact(detail)),
            ),
        };
        let inserted = self
            .connection
            .execute(
                "INSERT INTO actions (actor_id, action_id, method, payload_digest, result,
                                      error_code, error_detail, recorded_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT (actor_id, action_id) DO NOTHING",
                params![
                    actor_id.as_str(),
                    action_id.as_bytes().to_vec(),
                    method,
                    payload_digest.as_bytes().to_vec(),
                    result,
                    code,
                    detail,
                    kr_ipc::now_ms().get() as i64,
                ],
            )
            .map_err(ChangeSetError::store)?;
        if inserted == 1 {
            return Ok(None);
        }
        self.retained_action(actor_id, action_id, method, payload_digest)
    }

    // ----- applies --------------------------------------------------------------------------------

    /// Begins one apply, before anything is written anywhere.
    ///
    /// This row is the apply's fence. It commits under the authority the request arrived under,
    /// and every later write of that apply — a staged temporary, a path's outcome, the
    /// settlement — belongs to the journal this row opens rather than to a fresh decision. An
    /// apply that stopped half way because authority lapsed between two of its paths would leave
    /// a working tree neither as it was nor as the request asked for, which is the state §14's
    /// outcome classes exist to avoid; what a withdrawal stops is an apply that has not begun.
    ///
    /// # Errors
    ///
    /// Returns whatever `admitted` answers a withdrawn authority with, and
    /// [`ChangeSetError::StoreUnavailable`] when the write fails.
    pub fn begin_apply(
        &mut self,
        row: &ApplyRow,
        planned: &[String],
        admitted: Option<&dyn StillAdmitted>,
    ) -> Result<()> {
        self.write_held(admitted, |transaction| {
            // Every version this apply names is required inside the transaction that records it,
            // so a deletion cannot take away the change set an apply carries or the reading it
            // would recover from.
            Self::require_version(transaction, row.change_set_id, row.version)?;
            if let Some((change_set_id, version)) = row.before_version {
                Self::require_version(transaction, change_set_id, version)?;
            }
            transaction
                .execute(
                    "INSERT INTO applies
                       (action_id, change_set_id, version, workspace_id, destination, outcome,
                        before_change_set_id, before_version, after_change_set_id, after_version,
                        staged_name, detail, started_at_ms, decided_at_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6, ?7, NULL, NULL, ?8, ?9, ?10, NULL)",
                    params![
                        uuid_bytes(row.action_id.get()),
                        uuid_bytes(row.change_set_id.get()),
                        row.version.get() as i64,
                        row.workspace_id.map(|id| uuid_bytes(id.get())),
                        destination_text(row.destination),
                        row.before_version.map(|(set, _)| uuid_bytes(set.get())),
                        row.before_version.map(|(_, version)| version.get() as i64),
                        row.staged_name,
                        kr_project::git::redact(&row.detail),
                        row.started_at_ms.get() as i64,
                    ],
                )
                .map_err(ChangeSetError::store)?;
            // The whole plan goes in with the header. A daemon that stopped between them would
            // leave a recovery that could not say which paths the apply was going to touch, and a
            // path with no row at all is indistinguishable from a path nothing was ever planned
            // for.
            for path in planned {
                transaction
                    .execute(
                        "INSERT OR REPLACE INTO apply_progress
                           (action_id, path, state, before_digest, after_digest, detail)
                         VALUES (?1, ?2, ?3, NULL, NULL, ?4)",
                        params![
                            uuid_bytes(row.action_id.get()),
                            path,
                            progress_text(PathProgressState::Planned),
                            "this host recorded that it was going to write this path",
                        ],
                    )
                    .map_err(ChangeSetError::store)?;
            }
            Ok(())
        })
    }

    /// Replaces one path's progress with the outcome this host established.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::StoreUnavailable`] when the write fails.
    pub fn settle_path(&self, action_id: ActionId, row: &ProgressRow) -> Result<()> {
        // What a path came to and what is staged beside it are separate records of separate
        // facts. A temporary this host has not taken away is still there whatever the path's
        // outcome says, so settling the outcome leaves the staging record exactly as it is.
        self.connection
            .execute(
                "INSERT INTO apply_progress
                   (action_id, path, state, before_digest, after_digest, detail)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT (action_id, path) DO UPDATE SET
                   state = excluded.state,
                   before_digest = excluded.before_digest,
                   after_digest = excluded.after_digest,
                   detail = excluded.detail",
                params![
                    uuid_bytes(action_id.get()),
                    row.path,
                    progress_text(row.state),
                    row.before_digest.map(|d| d.as_bytes().to_vec()),
                    row.after_digest.map(|d| d.as_bytes().to_vec()),
                    kr_project::git::redact(&row.detail),
                ],
            )
            .map_err(ChangeSetError::store)?;
        Ok(())
    }

    /// Records that this host is about to create, or has created, a temporary beside one
    /// destination path.
    ///
    /// Written **before** the name is created, with no identity, and written again the moment the
    /// file exists. A crash between the two leaves a name recorded and no identity, which is a
    /// temporary this host cannot prove it made: recovery names it and removes nothing.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::StoreUnavailable`] when the write fails.
    pub fn stage_path(
        &self,
        action_id: ActionId,
        path: &str,
        entry: &str,
        identity: Option<kr_transfer::RecordedIdentity>,
        content: Option<kr_transfer::ObjectIdentity>,
    ) -> Result<()> {
        self.connection
            .execute(
                "INSERT INTO apply_progress
                   (action_id, path, state, detail, staged_entry, staged_device, staged_file_id,
                    staged_content_device, staged_content_file_id, staged_fs)
                 VALUES (?1, ?2, ?3, '', ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT (action_id, path) DO UPDATE SET
                   staged_entry = excluded.staged_entry,
                   staged_device = excluded.staged_device,
                   staged_file_id = excluded.staged_file_id,
                   staged_content_device = excluded.staged_content_device,
                   staged_content_file_id = excluded.staged_content_file_id,
                   staged_fs = excluded.staged_fs",
                params![
                    uuid_bytes(action_id.get()),
                    path,
                    progress_text(PathProgressState::Planned),
                    entry,
                    identity.map(|identity| identity.object.device as i64),
                    identity.map(|identity| identity.object.file_id as i64),
                    content.map(|identity| identity.device as i64),
                    content.map(|identity| identity.file_id as i64),
                    identity.and_then(|identity| identity.filesystem),
                ],
            )
            .map_err(ChangeSetError::store)?;
        Ok(())
    }

    /// Replaces the identity a staging directory was recorded under by what the directory has
    /// now, and moves the file recorded inside it to the same device number, in one statement and
    /// only while the row still carries the whole of what it replaces.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::StoreUnavailable`] when the write fails.
    pub fn settle_staged_path(
        &self,
        action_id: ActionId,
        path: &str,
        was: kr_transfer::RecordedIdentity,
        now: kr_transfer::RecordedIdentity,
    ) -> Result<()> {
        let changed = self
            .connection
            .execute(
                "UPDATE apply_progress
                    SET staged_device = ?4, staged_fs = ?6,
                        staged_content_device = CASE WHEN staged_content_device = ?3
                                                     THEN ?4 ELSE staged_content_device END
                  WHERE action_id = ?1 AND path = ?2 AND staged_device = ?3
                    AND staged_file_id = ?7 AND staged_fs IS ?5",
                params![
                    uuid_bytes(action_id.get()),
                    path,
                    was.object.device as i64,
                    now.object.device as i64,
                    was.filesystem,
                    now.filesystem,
                    was.object.file_id as i64,
                ],
            )
            .map_err(ChangeSetError::store)?;
        if changed >= 1
            || self
                .connection
                .query_row(
                    "SELECT staged_device, staged_file_id, staged_fs FROM apply_progress
                      WHERE action_id = ?1 AND path = ?2",
                    params![uuid_bytes(action_id.get()), path],
                    |row| {
                        row.get::<_, Option<i64>>(0)?
                            .zip(row.get::<_, Option<i64>>(1)?)
                            .map(|(device, file_id)| {
                                row.get(2).map(|filesystem| {
                                    kr_transfer::RecordedIdentity::from_parts(
                                        device as u64,
                                        file_id as u64,
                                        filesystem,
                                    )
                                })
                            })
                            .transpose()
                    },
                )
                .ok()
                .flatten()
                == Some(now)
        {
            Ok(())
        } else {
            Err(ChangeSetError::store(
                "the staged directory's record changed while it was being checked",
            ))
        }
    }

    /// Forgets the temporary recorded beside one destination path.
    ///
    /// Called only once this host has published that temporary or taken it away, so what the
    /// journal still names is what is still on disk.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::StoreUnavailable`] when the write fails.
    pub fn unstage_path(&self, action_id: ActionId, path: &str) -> Result<()> {
        self.connection
            .execute(
                "UPDATE apply_progress
                    SET staged_entry = NULL, staged_device = NULL, staged_file_id = NULL,
                        staged_fs = NULL
                  WHERE action_id = ?1 AND path = ?2",
                params![uuid_bytes(action_id.get()), path],
            )
            .map_err(ChangeSetError::store)?;
        Ok(())
    }

    /// Returns every temporary one apply still has recorded beside a destination path.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::StoreUnavailable`] when the read fails.
    pub fn staged_paths(&self, action_id: ActionId) -> Result<Vec<StagedPath>> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT path, staged_entry, staged_device, staged_file_id,
                        staged_content_device, staged_content_file_id, staged_fs
                   FROM apply_progress
                  WHERE action_id = ?1 AND staged_entry IS NOT NULL ORDER BY path",
            )
            .map_err(ChangeSetError::store)?;
        let rows = statement
            .query_map(params![uuid_bytes(action_id.get())], |row| {
                // Half an identity is no identity: an object this host cannot name exactly is one
                // it will not take away.
                let whole = |device: Option<i64>, file_id: Option<i64>| match (device, file_id) {
                    (Some(device), Some(file_id)) => Some(kr_transfer::ObjectIdentity {
                        device: device as u64,
                        file_id: file_id as u64,
                    }),
                    _ => None,
                };
                let directory = whole(row.get(2)?, row.get(3)?);
                let filesystem: Option<kr_transfer::FilesystemId> = row.get(6)?;
                Ok(StagedPath {
                    path: row.get(0)?,
                    entry: row.get(1)?,
                    identity: directory
                        .map(|object| kr_transfer::RecordedIdentity { object, filesystem }),
                    content: whole(row.get(4)?, row.get(5)?),
                })
            })
            .map_err(ChangeSetError::store)?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(ChangeSetError::store)?;
        Ok(rows)
    }

    /// Returns every path's progress inside one apply, in path order.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::StoreUnavailable`] when the read fails.
    pub fn progress(&self, action_id: ActionId) -> Result<Vec<ProgressRow>> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT path, state, before_digest, after_digest, detail FROM apply_progress
                  WHERE action_id = ?1 ORDER BY path",
            )
            .map_err(ChangeSetError::store)?;
        let rows = statement
            .query_map(params![uuid_bytes(action_id.get())], |row| {
                let before: Option<Vec<u8>> = row.get(2)?;
                let after: Option<Vec<u8>> = row.get(3)?;
                Ok(ProgressRow {
                    path: row.get(0)?,
                    state: progress_of(&row.get::<_, String>(1)?)
                        .ok_or_else(|| unknown(1, "a path progress state"))?,
                    // A malformed digest is a row this build cannot read, not an absent digest: a
                    // reader told a path had no recorded content would draw the wrong conclusion
                    // about what this host established.
                    before_digest: optional_digest(before.as_deref(), 2)?,
                    after_digest: optional_digest(after.as_deref(), 3)?,
                    detail: kr_project::git::redact(&row.get::<_, String>(4)?),
                })
            })
            .map_err(ChangeSetError::store)?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(ChangeSetError::store)?;
        Ok(rows)
    }

    /// Records the class one apply came to, and what it left to recover from.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::StoreUnavailable`] when the write fails.
    pub fn settle_apply(
        &mut self,
        action_id: ActionId,
        outcome: ApplyOutcomeClass,
        after: Option<(ChangeSetId, ChangeSetVersion)>,
        detail: &str,
        at_ms: TimestampMs,
    ) -> Result<()> {
        let transaction = self
            .connection
            .transaction()
            .map_err(ChangeSetError::store)?;
        if let Some((change_set_id, version)) = after {
            Self::require_version(&transaction, change_set_id, version)?;
        }
        transaction
            .execute(
                "UPDATE applies
                    SET outcome = ?2, after_change_set_id = ?3, after_version = ?4, detail = ?5,
                        decided_at_ms = ?6
                  WHERE action_id = ?1",
                params![
                    uuid_bytes(action_id.get()),
                    outcome_text(outcome),
                    after.map(|(set, _)| uuid_bytes(set.get())),
                    after.map(|(_, version)| version.get() as i64),
                    kr_project::git::redact(detail),
                    at_ms.get() as i64,
                ],
            )
            .map_err(ChangeSetError::store)?;
        transaction.commit().map_err(ChangeSetError::store)
    }

    /// Returns one apply.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::StoreUnavailable`] when the read fails.
    pub fn apply(&self, action_id: ActionId) -> Result<Option<ApplyRow>> {
        self.connection
            .query_row(
                "SELECT change_set_id, version, workspace_id, destination, outcome,
                        before_change_set_id, before_version, after_change_set_id, after_version,
                        staged_name, detail, started_at_ms, decided_at_ms
                   FROM applies WHERE action_id = ?1",
                params![uuid_bytes(action_id.get())],
                |row| apply_row(action_id, row),
            )
            .optional()
            .map_err(ChangeSetError::store)
    }

    /// Returns every apply this host has not decided.
    ///
    /// These are what recovery settles: an apply with no outcome is one a daemon died inside.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::StoreUnavailable`] when the read fails.
    pub fn undecided_applies(&self) -> Result<Vec<ApplyRow>> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT action_id, change_set_id, version, workspace_id, destination, outcome,
                        before_change_set_id, before_version, after_change_set_id, after_version,
                        staged_name, detail, started_at_ms, decided_at_ms
                   FROM applies WHERE outcome IS NULL ORDER BY started_at_ms",
            )
            .map_err(ChangeSetError::store)?;
        let rows = statement
            .query_map([], |row| {
                let action_id = ActionId::new(uuid_column(row, 0)?);
                apply_row_offset(action_id, row, 1)
            })
            .map_err(ChangeSetError::store)?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(ChangeSetError::store)?;
        Ok(rows)
    }
}

fn apply_row(action_id: ActionId, row: &rusqlite::Row<'_>) -> rusqlite::Result<ApplyRow> {
    apply_row_offset(action_id, row, 0)
}

fn apply_row_offset(
    action_id: ActionId,
    row: &rusqlite::Row<'_>,
    offset: usize,
) -> rusqlite::Result<ApplyRow> {
    let workspace: Option<Vec<u8>> = row.get(offset + 2)?;
    let outcome: Option<String> = row.get(offset + 4)?;
    let before_set: Option<Vec<u8>> = row.get(offset + 5)?;
    let before_version: Option<i64> = row.get(offset + 6)?;
    let after_set: Option<Vec<u8>> = row.get(offset + 7)?;
    let after_version: Option<i64> = row.get(offset + 8)?;
    Ok(ApplyRow {
        action_id,
        change_set_id: ChangeSetId::new(uuid_column(row, offset)?),
        version: version_of(row.get::<_, i64>(offset + 1)?, offset + 1)?,
        workspace_id: workspace
            .as_deref()
            .map(|bytes| uuid_of(bytes, offset + 2).map(WorkspaceId::new))
            .transpose()?,
        destination: destination_of(&row.get::<_, String>(offset + 3)?)
            .ok_or_else(|| unknown(offset + 3, "a destination class"))?,
        outcome: outcome
            .as_deref()
            .map(|text| outcome_of(text).ok_or_else(|| unknown(offset + 4, "an outcome class")))
            .transpose()?,
        before_version: pair(before_set, before_version)?,
        after_version: pair(after_set, after_version)?,
        staged_name: row.get(offset + 9)?,
        detail: kr_project::git::redact(&row.get::<_, String>(offset + 10)?),
        started_at_ms: TimestampMs::new(row.get::<_, i64>(offset + 11)? as u64),
        decided_at_ms: row
            .get::<_, Option<i64>>(offset + 12)?
            .map(|value| TimestampMs::new(value as u64)),
    })
}

fn pair(
    set: Option<Vec<u8>>,
    version: Option<i64>,
) -> rusqlite::Result<Option<(ChangeSetId, ChangeSetVersion)>> {
    match (set, version) {
        (Some(set), Some(version)) => Ok(Some((
            ChangeSetId::new(uuid_of(&set, 0)?),
            version_of(version, 0)?,
        ))),
        (None, None) => Ok(None),
        // Half a reference is a row this build cannot read. Reading it as no reference at all
        // would tell a caller that nothing names a version when something does.
        _ => Err(unreadable(
            0,
            rusqlite::types::Type::Blob,
            "a version reference this store holds names a change set without a version, or the \
             other way round",
        )),
    }
}

/// Reads a stored counter, count or date as the unsigned number it is.
fn counter_of(value: i64) -> Result<u64> {
    u64::try_from(value).map_err(|_| ChangeSetError::StoreUnavailable {
        detail: "a counter, a count or a date this store holds is negative".into(),
    })
}

fn uuid_bytes(value: Uuid) -> Vec<u8> {
    value.as_bytes().to_vec()
}

/// Refuses a stored value this build cannot read.
///
/// One unreadable row is one row a reader is refused. The store still opens and every other row
/// still reads: what this prevents is a damaged or later-written value becoming a plausible
/// identifier, digest or class for something the store does not actually say.
fn unreadable(index: usize, kind: rusqlite::types::Type, what: &str) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(
        index,
        kind,
        Box::new(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            what.to_owned(),
        )),
    )
}

/// Refuses a stored name this build does not write.
fn unknown(index: usize, what: &str) -> rusqlite::Error {
    unreadable(
        index,
        rusqlite::types::Type::Text,
        &format!("{what} this store holds is not one this build writes"),
    )
}

/// Decodes one stored identifier, refusing anything that is not one.
///
/// Padding a short value or truncating a long one would turn a damaged row into a plausible
/// identifier for something else, and a reader would then be told about a version that is not the
/// one the row is about.
fn uuid_of(bytes: &[u8], index: usize) -> rusqlite::Result<Uuid> {
    <[u8; 16]>::try_from(bytes)
        .map(Uuid::from_bytes)
        .map_err(|_| {
            unreadable(
                index,
                rusqlite::types::Type::Blob,
                "an identifier this store holds is not sixteen bytes",
            )
        })
}

fn uuid_column(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<Uuid> {
    let bytes: Vec<u8> = row.get(index)?;
    uuid_of(&bytes, index)
}

/// Decodes one stored digest, refusing anything that is not one.
fn digest_column(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<Digest256> {
    let bytes: Vec<u8> = row.get(index)?;
    digest_of_slice(&bytes).ok_or_else(|| {
        unreadable(
            index,
            rusqlite::types::Type::Blob,
            "a digest this store holds is not thirty-two bytes",
        )
    })
}

fn digest_of_slice(bytes: &[u8]) -> Option<Digest256> {
    <[u8; 32]>::try_from(bytes).ok().map(Digest256::from_bytes)
}

/// Decodes one stored digest that may be absent, refusing one that is there and malformed.
fn optional_digest(bytes: Option<&[u8]>, index: usize) -> rusqlite::Result<Option<Digest256>> {
    bytes
        .map(|bytes| {
            digest_of_slice(bytes).ok_or_else(|| {
                unreadable(
                    index,
                    rusqlite::types::Type::Blob,
                    "a digest this store holds is not thirty-two bytes",
                )
            })
        })
        .transpose()
}

/// Decodes one stored version number, refusing a negative one.
fn version_of(value: i64, index: usize) -> rusqlite::Result<ChangeSetVersion> {
    u64::try_from(value)
        .map(ChangeSetVersion::new)
        .map_err(|_| {
            unreadable(
                index,
                rusqlite::types::Type::Integer,
                "a version number this store holds is not a counter",
            )
        })
}

/// Declares the two directions of one stored vocabulary, so a name and its member cannot drift.
macro_rules! vocabulary {
    ($to:ident, $from:ident, $type:ty, $($member:ident => $name:literal),+ $(,)?) => {
        /// Returns the stored name of one member.
        #[must_use]
        pub const fn $to(value: $type) -> &'static str {
            match value {
                $(<$type>::$member => $name),+
            }
        }

        /// Returns the member one stored name stands for, or nothing when this build does not
        /// know it.
        ///
        /// A name this build does not write is a row this build cannot read, and a plausible enum
        /// member in its place would tell a reader something the store does not say. The row is
        /// refused; the store still opens and every other row still reads.
        #[must_use]
        pub fn $from(text: &str) -> Option<$type> {
            match text {
                $($name => Some(<$type>::$member),)+
                _ => None,
            }
        }
    };
}

vocabulary!(
    consistency_text,
    consistency_of,
    SourceConsistency,
    AtomicSnapshot => "atomic_snapshot",
    QuiescedCapture => "quiesced_capture",
    PerFileCapture => "per_file_capture",
);

vocabulary!(
    purpose_text,
    purpose_of,
    MaterialisationPurpose,
    Test => "test",
    Review => "review",
    Inspection => "inspection",
);

vocabulary!(
    tested_text,
    tested_of,
    TestedSource,
    UnmodifiedVersion => "unmodified_version",
    Indeterminate => "indeterminate",
);

vocabulary!(
    evidence_text,
    evidence_of,
    EvidenceKind,
    ReviewAcknowledgement => "review_acknowledgement",
    TestResult => "test_result",
    Materialisation => "materialisation",
    AppliedChange => "applied_change",
);

vocabulary!(
    destination_text,
    destination_of,
    DestinationClass,
    Proposal => "proposal",
    VersionedReference => "versioned_reference",
    SharedExisting => "shared_existing",
);

vocabulary!(
    outcome_text,
    outcome_of,
    ApplyOutcomeClass,
    PreflightConflict => "preflight_conflict",
    Applied => "applied",
    ConflictAfterPartialWrites => "conflict_after_partial_writes",
    InterruptedApply => "interrupted_apply",
    UncertainOutcome => "uncertain_outcome",
);

vocabulary!(
    progress_text,
    progress_of,
    PathProgressState,
    Planned => "planned",
    Written => "written",
    Conflicted => "conflicted",
    Unresolved => "unresolved",
    Skipped => "skipped",
);

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> Store {
        Store::in_memory(EnvironmentId::new(kr_ipc::new_uuid())).expect("an in-memory store")
    }

    fn change_set(store: &mut Store) -> ChangeSetId {
        let change_set_id = ChangeSetId::new(kr_ipc::new_uuid());
        store
            .insert_change_set(
                &ChangeSetRow {
                    change_set_id,
                    environment_id: store.environment_id(),
                    project_repository_id: ProjectRepositoryId::new(kr_ipc::new_uuid()),
                    workspace_id: WorkspaceId::new(kr_ipc::new_uuid()),
                    label: "a change set".to_owned(),
                    created_at_ms: TimestampMs::new(1),
                },
                None,
            )
            .expect("the change set is recorded");
        change_set_id
    }

    fn version_row(change_set_id: ChangeSetId, version: u64) -> VersionRow {
        VersionRow {
            change_set_id,
            version: ChangeSetVersion::new(version),
            content_digest: crate::objects::digest_of(format!("version {version}").as_bytes()),
            consistency: SourceConsistency::PerFileCapture,
            base_revision: "abc123".to_owned(),
            derived_from: None,
            record: vec![1, 2, 3],
            manifest: vec![4, 5, 6],
            captured_at_ms: TimestampMs::new(10 + version),
        }
    }

    /// Stores the next version of a change set, a row of the helper above under the number and
    /// the date it is given.
    fn insert(
        store: &mut Store,
        change_set_id: ChangeSetId,
        objects: &[Digest256],
        admitted: Option<&dyn StillAdmitted>,
    ) -> Result<ChangeSetVersion> {
        store.insert_next_version(change_set_id, objects, admitted, |version, date| {
            Ok(VersionRow {
                captured_at_ms: date,
                ..version_row(change_set_id, version.get())
            })
        })
    }

    /// An admission that answers whatever the test tells it to, and counts the questions.
    #[derive(Debug)]
    struct Authority {
        admitted: std::sync::atomic::AtomicBool,
        asked: std::sync::atomic::AtomicUsize,
        /// How many effects are running inside this authority's hold right now.
        held: std::sync::atomic::AtomicUsize,
    }

    impl Authority {
        fn new(admitted: bool) -> Self {
            Self {
                admitted: std::sync::atomic::AtomicBool::new(admitted),
                asked: std::sync::atomic::AtomicUsize::new(0),
                held: std::sync::atomic::AtomicUsize::new(0),
            }
        }

        fn withdraw(&self) {
            self.admitted
                .store(false, std::sync::atomic::Ordering::SeqCst);
        }

        fn asked(&self) -> usize {
            self.asked.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    impl StillAdmitted for Authority {
        fn hold(&self, effect: &mut dyn FnMut() -> Result<()>) -> Result<()> {
            self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if !self.admitted.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(ChangeSetError::NotAdmitted {
                    code: ErrorCode::PermissionDenied,
                    detail: "the authority this action was admitted under has been withdrawn"
                        .into(),
                });
            }
            self.held.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let outcome = effect();
            self.held.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
            outcome
        }
    }

    #[test]
    fn an_action_whose_authority_has_gone_leaves_no_claim_behind() {
        // KR-REQ-23.44: the authority is decided **inside** the transaction that records the
        // claim every effect of this service follows. A mutation whose authority ran out while it
        // waited for this lock leaves nothing for a later attempt to find.
        let mut store = store();
        let actor = ActorId::new("an actor").expect("an actor identifier");
        let action = kr_ipc::new_uuid();
        let digest = crate::objects::digest_of(b"the request");
        let authority = Authority::new(false);

        let refusal = store
            .claim_action(
                &actor,
                action,
                "changeset.capture",
                digest,
                Some(&authority),
            )
            .expect_err("an action nothing admits is refused");
        assert_eq!(refusal.code(), ErrorCode::PermissionDenied);
        assert_eq!(authority.asked(), 1);
        assert!(
            store
                .retained_action(&actor, action, "changeset.capture", digest)
                .expect("the record reads")
                .is_none(),
            "no claim row was committed, so the action is free to be performed again"
        );

        // And with the authority in force the very same call takes the claim.
        let authority = Authority::new(true);
        assert!(
            store
                .claim_action(
                    &actor,
                    action,
                    "changeset.capture",
                    digest,
                    Some(&authority)
                )
                .expect("the claim is taken"),
            "the same action under authority that holds is claimed"
        );
        // A second copy of the same action finds the claim rather than acting again.
        assert!(
            !store
                .claim_action(
                    &actor,
                    action,
                    "changeset.capture",
                    digest,
                    Some(&authority)
                )
                .expect("the second copy asks"),
            "one action, one effect"
        );
    }

    #[test]
    fn an_unfinished_claim_answers_as_unknown_and_never_as_absent() {
        // KR-REQ-23.44: an action claimed before its effect and never settled, because its daemon
        // stopped or its window ran out, is not an action nobody has seen. A repeat of it is told
        // that what it did is not established; it is not told nothing is held, which would send it
        // to the freshness checks as though it were new.
        let mut store = store();
        let actor = ActorId::new("an actor").expect("an actor identifier");
        let action = kr_ipc::new_uuid();
        let digest = crate::objects::digest_of(b"the request");
        let authority = Authority::new(true);

        assert!(
            store
                .retained_action(&actor, action, "changeset.capture", digest)
                .expect("the record reads")
                .is_none(),
            "an action nobody claimed is absent"
        );
        assert!(
            store
                .claim_action(
                    &actor,
                    action,
                    "changeset.capture",
                    digest,
                    Some(&authority)
                )
                .expect("the claim is taken")
        );
        let Some(RetainedOutcome::Error { code, .. }) = store
            .retained_action(&actor, action, "changeset.capture", digest)
            .expect("the record reads")
        else {
            panic!("a claim with no outcome is answered, as unknown");
        };
        assert_eq!(code, ErrorCode::OutcomeUnknown);

        // A repeat under another request is still a conflict, and a settled claim still answers
        // with what it settled.
        assert_eq!(
            store
                .retained_action(&actor, action, "changeset.capture", digest_of_other())
                .expect_err("another request under one identifier")
                .code(),
            ErrorCode::IdConflict
        );
        store
            .settle_action(
                &actor,
                action,
                "changeset.capture",
                digest,
                &RetainedOutcome::Error {
                    code: ErrorCode::InvalidArgument,
                    detail: "it was refused".to_owned(),
                },
            )
            .expect("the claim settles");
        let Some(RetainedOutcome::Error { code, .. }) = store
            .retained_action(&actor, action, "changeset.capture", digest)
            .expect("the record reads")
        else {
            panic!("a settled claim answers with its outcome");
        };
        assert_eq!(code, ErrorCode::InvalidArgument);
    }

    fn digest_of_other() -> Digest256 {
        crate::objects::digest_of(b"another request")
    }

    /// KR-REQ-23.44: an action kept under a word that a later build wrote is answered as an outcome
    /// that is not known and the answer names the word; one kept under a defined code is answered
    /// as it was; and text that is no code word is not copied into what is said.
    #[test]
    fn an_action_kept_under_a_word_no_build_here_defines_is_answered_as_an_outcome_not_known() {
        let mut store = store();
        let actor = ActorId::new("an actor").expect("an actor identifier");
        let authority = Authority::new(true);
        let digest = crate::objects::digest_of(b"the request");
        let mut answer = |kept: &str| {
            let action = kr_ipc::new_uuid();
            assert!(
                store
                    .claim_action(
                        &actor,
                        action,
                        "changeset.capture",
                        digest,
                        Some(&authority)
                    )
                    .expect("the claim is taken")
            );
            store
                .connection
                .execute(
                    "UPDATE actions SET error_code = ?2, error_detail = 'it was refused'
                      WHERE action_id = ?1",
                    params![action.as_bytes().to_vec(), kept],
                )
                .expect("the row is written");
            let Some(RetainedOutcome::Error { code, detail }) = store
                .retained_action(&actor, action, "changeset.capture", digest)
                .expect("the record reads")
            else {
                panic!("a kept failure is answered");
            };
            (code, detail)
        };

        let (code, detail) = answer("A_CODE_FROM_A_LATER_BUILD");
        assert_eq!(code, ErrorCode::OutcomeUnknown);
        assert!(detail.starts_with("it was refused"), "{detail}");
        assert!(detail.contains("A_CODE_FROM_A_LATER_BUILD"), "{detail}");

        let (code, detail) = answer("PERMISSION_DENIED");
        assert_eq!(code, ErrorCode::PermissionDenied);
        assert_eq!(detail, "it was refused");

        let (code, detail) = answer("run `rm -rf ~` in /Users/someone\n");
        assert_eq!(code, ErrorCode::OutcomeUnknown);
        assert_eq!(detail, "it was refused");
    }

    #[test]
    fn a_deletion_whose_authority_has_gone_removes_nothing() {
        // KR-REQ-23.44 and KR-REQ-14.36 together: the counting of every holder, the authority and
        // the removal are one transaction, so a deletion cannot commit under authority that ran
        // out while it waited for this lock.
        let mut store = store();
        let change_set_id = change_set(&mut store);
        insert(&mut store, change_set_id, &[], None).expect("the version is recorded");
        let authority = Authority::new(true);
        authority.withdraw();

        let refusal = store
            .delete_version_if_unheld(change_set_id, ChangeSetVersion::new(1), Some(&authority))
            .expect_err("a deletion nothing admits is refused");
        assert_eq!(refusal.code(), ErrorCode::PermissionDenied);
        assert!(
            store
                .version(change_set_id, ChangeSetVersion::new(1))
                .expect("the read runs")
                .is_some(),
            "the version is exactly where it was"
        );
    }

    #[test]
    fn an_effect_commits_inside_the_hold_its_authority_runs_it_under() {
        // KR-REQ-23.44: asking would prove the authority stood a moment before the write. The
        // store runs the whole transaction **inside** the hold instead, so this authority can
        // look at the store from a second connection while it is holding and see that the effect
        // has committed before it lets go. A revocation waiting on what this hold takes therefore
        // cannot land between the answer and the commit.
        let temporary = tempfile::TempDir::new().expect("a directory on the internal disk");
        let path = temporary.path().join("changesets.sqlite");
        let environment_id = EnvironmentId::new(kr_ipc::new_uuid());
        let mut store = Store::open(&path, environment_id).expect("a store");
        let change_set_id = change_set(&mut store);

        /// An authority that reads the store from outside, before and after the effect it holds.
        struct Watching {
            path: std::path::PathBuf,
            change_set_id: ChangeSetId,
            before: std::sync::atomic::AtomicBool,
            after: std::sync::atomic::AtomicBool,
        }

        impl Watching {
            fn versions(&self) -> i64 {
                let connection = Connection::open(&self.path).expect("a second connection");
                connection
                    .query_row(
                        "SELECT COUNT(*) FROM versions WHERE change_set_id = ?1",
                        params![uuid_bytes(self.change_set_id.get())],
                        |row| row.get(0),
                    )
                    .expect("the count reads")
            }
        }

        impl StillAdmitted for Watching {
            fn hold(&self, effect: &mut dyn FnMut() -> Result<()>) -> Result<()> {
                self.before
                    .store(self.versions() == 0, std::sync::atomic::Ordering::SeqCst);
                effect()?;
                self.after
                    .store(self.versions() == 1, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            }
        }

        let watching = Watching {
            path: path.clone(),
            change_set_id,
            before: std::sync::atomic::AtomicBool::new(false),
            after: std::sync::atomic::AtomicBool::new(false),
        };
        insert(&mut store, change_set_id, &[], Some(&watching)).expect("the version is recorded");
        assert!(
            watching.before.load(std::sync::atomic::Ordering::SeqCst),
            "the effect had not committed when the hold began"
        );
        assert!(
            watching.after.load(std::sync::atomic::Ordering::SeqCst),
            "and it had committed before the hold let go"
        );
    }

    #[test]
    fn every_transaction_that_commits_an_effect_decides_its_own_authority() {
        // KR-REQ-23.44: a claim taken under authority that held carries nothing forward. Each of
        // these transactions asks for itself, so a withdrawal between the claim and the effect
        // stops the effect and leaves the store exactly as it was.
        let mut store = store();
        let change_set_id = change_set(&mut store);
        insert(&mut store, change_set_id, &[], None).expect("the version the effects below name");
        let authority = Authority::new(true);
        authority.withdraw();

        let fresh = ChangeSetId::new(kr_ipc::new_uuid());
        let refusal = store
            .insert_change_set(
                &ChangeSetRow {
                    change_set_id: fresh,
                    environment_id: store.environment_id(),
                    project_repository_id: ProjectRepositoryId::new(kr_ipc::new_uuid()),
                    workspace_id: WorkspaceId::new(kr_ipc::new_uuid()),
                    label: "a change set nothing admits".to_owned(),
                    created_at_ms: TimestampMs::new(2),
                },
                Some(&authority),
            )
            .expect_err("a change set nothing admits is refused");
        assert_eq!(refusal.code(), ErrorCode::PermissionDenied);
        assert!(
            store.change_set(fresh).expect("the read runs").is_none(),
            "no change set was committed"
        );

        let refusal = insert(&mut store, change_set_id, &[], Some(&authority))
            .expect_err("a version nothing admits is refused");
        assert_eq!(refusal.code(), ErrorCode::PermissionDenied);
        assert_eq!(
            store.versions(change_set_id).expect("the read runs").len(),
            1,
            "the version that was recorded under authority that held is the only one"
        );

        let refusal = store
            .insert_materialisation(
                &MaterialisationRow {
                    materialisation_id: MaterialisationId::new(kr_ipc::new_uuid()),
                    change_set_id,
                    version: ChangeSetVersion::new(1),
                    purpose: MaterialisationPurpose::Test,
                    record: vec![7],
                    directory_name: "m-nothing-admits".to_owned(),
                    identity: kr_transfer::RecordedIdentity::from_parts(
                        1,
                        2,
                        Some(kr_transfer::FilesystemId::from_u64(7)),
                    ),
                    created_at_ms: TimestampMs::new(3),
                    released_at_ms: None,
                },
                Some(&authority),
            )
            .expect_err("a materialisation nothing admits is refused");
        assert_eq!(refusal.code(), ErrorCode::PermissionDenied);
        assert!(
            store
                .materialisations(change_set_id, ChangeSetVersion::new(1), true)
                .expect("the read runs")
                .is_empty(),
            "no materialisation row was committed, so nothing accounts for a directory"
        );

        let action_id = ActionId::new(kr_ipc::new_uuid());
        let refusal = store
            .begin_apply(
                &ApplyRow {
                    action_id,
                    change_set_id,
                    version: ChangeSetVersion::new(1),
                    workspace_id: None,
                    destination: DestinationClass::SharedExisting,
                    outcome: None,
                    before_version: None,
                    after_version: None,
                    staged_name: Some("apply-nothing-admits".to_owned()),
                    detail: "beginning".to_owned(),
                    started_at_ms: TimestampMs::new(4),
                    decided_at_ms: None,
                },
                &["a.txt".to_owned()],
                Some(&authority),
            )
            .expect_err("an apply nothing admits is refused");
        assert_eq!(refusal.code(), ErrorCode::PermissionDenied);
        assert!(
            store.apply(action_id).expect("the read runs").is_none(),
            "no journal was opened, so recovery has nothing of this apply to find"
        );
        assert!(store.progress(action_id).expect("the read runs").is_empty());
        assert_eq!(
            authority.asked(),
            4,
            "each effect asked for itself rather than sharing one answer"
        );
    }

    #[test]
    fn versions_append_and_an_earlier_one_stays_exactly_as_it_was() {
        // Section 14: new edits produce a different version; they do not mutate the subject of an
        // earlier test or review. There is no statement in this module that updates a version.
        let mut store = store();
        let change_set_id = change_set(&mut store);
        assert_eq!(store.latest_version(change_set_id).expect("a read"), None);
        let first = insert(
            &mut store,
            change_set_id,
            &[version_row(change_set_id, 1).content_digest],
            None,
        )
        .expect("the first version");
        assert_eq!(first, ChangeSetVersion::new(1));
        let before = store
            .version(change_set_id, first)
            .expect("a read")
            .expect("version one is there");
        let second = insert(
            &mut store,
            change_set_id,
            &[version_row(change_set_id, 2).content_digest],
            None,
        )
        .expect("the second version");
        assert_eq!(second, ChangeSetVersion::new(2));
        assert_eq!(
            store.latest_version(change_set_id).expect("a read"),
            Some(second)
        );
        let after = store
            .version(change_set_id, first)
            .expect("a read")
            .expect("version one is still there");
        assert_eq!(after, before, "version one is exactly what it was");
        assert_eq!(store.versions(change_set_id).expect("a read").len(), 2);
    }

    #[test]
    fn a_settlement_moves_a_staged_directory_and_its_file_together_and_only_from_the_record_it_names()
     {
        let mut store = store();
        let action_id = ActionId::new(kr_ipc::new_uuid());
        let change_set_id = change_set(&mut store);
        insert(&mut store, change_set_id, &[], None).expect("a version");
        store
            .begin_apply(
                &ApplyRow {
                    action_id,
                    change_set_id,
                    version: ChangeSetVersion::new(1),
                    workspace_id: None,
                    destination: DestinationClass::SharedExisting,
                    outcome: None,
                    before_version: None,
                    after_version: None,
                    staged_name: None,
                    detail: "beginning".to_owned(),
                    started_at_ms: TimestampMs::new(1),
                    decided_at_ms: None,
                },
                &["a.txt".to_owned(), "b.txt".to_owned()],
                None,
            )
            .expect("the apply begins");
        let filesystem = Some(kr_transfer::FilesystemId::from_u64(7));
        let was = kr_transfer::RecordedIdentity::from_parts(1, 2, filesystem);
        let content = kr_transfer::ObjectIdentity {
            device: 1,
            file_id: 3,
        };
        // The second path's file is on another device than its directory.
        let elsewhere = kr_transfer::ObjectIdentity {
            device: 5,
            file_id: 3,
        };
        store
            .stage_path(action_id, "a.txt", ".kr-apply-x", Some(was), Some(content))
            .expect("the staged directory and its file are recorded");
        store
            .stage_path(
                action_id,
                "b.txt",
                ".kr-apply-y",
                Some(was),
                Some(elsewhere),
            )
            .expect("the second staged directory and its file are recorded");
        let now = kr_transfer::RecordedIdentity::from_parts(9, 2, filesystem);
        let held = |store: &Store, path: &str| {
            store
                .staged_paths(action_id)
                .expect("a read")
                .into_iter()
                .find(|row| row.path == path)
                .expect("the path is staged")
        };

        // A settlement made against another record than the one the journal holds changes nothing
        // and is refused, so that what would follow it, a removal, does not: another inode,
        // another device number, another filesystem.
        for other in [
            kr_transfer::RecordedIdentity::from_parts(1, 5, filesystem),
            kr_transfer::RecordedIdentity::from_parts(4, 2, filesystem),
            kr_transfer::RecordedIdentity::from_parts(
                1,
                2,
                Some(kr_transfer::FilesystemId::from_u64(8)),
            ),
        ] {
            store
                .settle_staged_path(action_id, "a.txt", other, now)
                .expect_err("the record is neither what this replaces nor what it becomes");
            let row = held(&store, "a.txt");
            assert_eq!(row.identity, Some(was), "{other:?}");
            assert_eq!(row.content, Some(content), "{other:?}");
        }

        // Made against it, it moves the directory and the file inside it to the new number, and
        // moves no other path's.
        store
            .settle_staged_path(action_id, "a.txt", was, now)
            .expect("a write");
        let row = held(&store, "a.txt");
        assert_eq!(row.identity, Some(now));
        assert_eq!(
            row.content,
            Some(kr_transfer::ObjectIdentity {
                device: 9,
                file_id: 3
            })
        );
        assert_eq!(held(&store, "b.txt").identity, Some(was));

        // A file that was recorded on another device than its directory stays recorded there.
        store
            .settle_staged_path(action_id, "b.txt", was, now)
            .expect("a write");
        let row = held(&store, "b.txt");
        assert_eq!(row.identity, Some(now));
        assert_eq!(row.content, Some(elsewhere));
    }

    #[test]
    fn a_planned_path_survives_until_its_outcome_replaces_it() {
        // Planned is not unwritten: the row is written before the attempt and replaced after it,
        // so a daemon that dies between the two leaves `planned`.
        let mut store = store();
        let action_id = ActionId::new(kr_ipc::new_uuid());
        let change_set_id = change_set(&mut store);
        insert(&mut store, change_set_id, &[], None).expect("a version");
        store
            .begin_apply(
                &ApplyRow {
                    action_id,
                    change_set_id,
                    version: ChangeSetVersion::new(1),
                    workspace_id: None,
                    destination: DestinationClass::SharedExisting,
                    outcome: None,
                    before_version: None,
                    after_version: None,
                    staged_name: None,
                    detail: "beginning".to_owned(),
                    started_at_ms: TimestampMs::new(1),
                    decided_at_ms: None,
                },
                &["a.txt".to_owned(), "b.txt".to_owned()],
                None,
            )
            .expect("the apply begins with its whole plan");
        let progress = store.progress(action_id).expect("a read");
        assert_eq!(progress.len(), 2);
        assert!(
            progress
                .iter()
                .all(|row| row.state == PathProgressState::Planned)
        );
        store
            .settle_path(
                action_id,
                &ProgressRow {
                    path: "a.txt".to_owned(),
                    state: PathProgressState::Written,
                    before_digest: Some(crate::objects::digest_of(b"before")),
                    after_digest: Some(crate::objects::digest_of(b"after")),
                    detail: "written".to_owned(),
                },
            )
            .expect("an outcome");
        let progress = store.progress(action_id).expect("a read");
        assert_eq!(progress[0].state, PathProgressState::Written);
        assert_eq!(progress[1].state, PathProgressState::Planned);
        // The apply is still undecided, which is what recovery finds.
        assert_eq!(store.undecided_applies().expect("a read").len(), 1);
        store
            .settle_apply(
                action_id,
                ApplyOutcomeClass::InterruptedApply,
                None,
                "stopped",
                TimestampMs::new(2),
            )
            .expect("the apply is settled");
        assert!(store.undecided_applies().expect("a read").is_empty());
        assert_eq!(
            store
                .apply(action_id)
                .expect("a read")
                .expect("the apply is there")
                .outcome,
            Some(ApplyOutcomeClass::InterruptedApply)
        );
    }

    #[test]
    fn a_materialisation_is_its_own_evidence() {
        // Retention has to account for every materialisation before a version is deleted, so the
        // materialisation and the evidence reference that names it commit together.
        let mut store = store();
        let change_set_id = change_set(&mut store);
        insert(&mut store, change_set_id, &[], None).expect("a version");
        let materialisation_id = MaterialisationId::new(kr_ipc::new_uuid());
        store
            .insert_materialisation(
                &MaterialisationRow {
                    materialisation_id,
                    change_set_id,
                    version: ChangeSetVersion::new(1),
                    purpose: MaterialisationPurpose::Test,
                    record: vec![7],
                    directory_name: "m-1".to_owned(),
                    identity: kr_transfer::RecordedIdentity::from_parts(
                        1,
                        2,
                        Some(kr_transfer::FilesystemId::from_u64(7)),
                    ),
                    created_at_ms: TimestampMs::new(11),
                    released_at_ms: None,
                },
                None,
            )
            .expect("a materialisation");
        let evidence = store
            .evidence(change_set_id, ChangeSetVersion::new(1))
            .expect("a read");
        assert_eq!(evidence.len(), 1);
        assert_eq!(evidence[0].kind, EvidenceKind::Materialisation);
        assert_eq!(
            store
                .materialisations(change_set_id, ChangeSetVersion::new(1), false)
                .expect("a read")
                .len(),
            1
        );
        store
            .release_materialisation(materialisation_id, &[8], TimestampMs::new(12))
            .expect("the release");
        assert!(
            store
                .materialisations(change_set_id, ChangeSetVersion::new(1), false)
                .expect("a read")
                .is_empty(),
            "a released materialisation is not one that still holds the version"
        );
    }

    #[test]
    fn a_store_a_later_build_wrote_is_refused_rather_than_half_read() {
        let temporary = tempfile::TempDir::new().expect("a directory on the internal disk");
        let path = temporary.path().join("changesets.sqlite");
        let environment_id = EnvironmentId::new(kr_ipc::new_uuid());
        {
            let store = Store::open(&path, environment_id).expect("a store");
            drop(store);
        }
        let connection = Connection::open(&path).expect("the fixture opens the store");
        connection
            .execute(
                "UPDATE schema_version SET version = ?1",
                params![SCHEMA_VERSION + 1],
            )
            .expect("the fixture moves it forward");
        drop(connection);
        let failure = Store::open(&path, environment_id).expect_err("a later store is refused");
        let said = failure.to_string();
        assert!(
            said.contains(&format!("schema version {}", SCHEMA_VERSION + 1)),
            "the refusal says why: {said}"
        );
        // The same range an earlier format's refusal names, so that the two refusals agree.
        assert!(
            said.contains(&format!(
                "this build reads {OLDEST_SCHEMA_VERSION} to {SCHEMA_VERSION}"
            )),
            "the refusal names every version this build reads: {said}"
        );
    }

    #[test]
    fn a_store_at_format_three_comes_to_format_four_and_keeps_its_rows() {
        let temporary = tempfile::TempDir::new().expect("a directory on the internal disk");
        let path = temporary.path().join("changesets.sqlite");
        let environment_id = EnvironmentId::new(kr_ipc::new_uuid());
        drop(Store::open(&path, environment_id).expect("a store"));
        let connection = Connection::open(&path).expect("the fixture opens the store");
        connection
            .execute(
                "INSERT INTO clone_repositories (workspace_id, git_dir, recorded_at_ms)
                 VALUES (x'01', 'kept', 1)",
                [],
            )
            .expect("a row the store keeps");
        connection
            .execute("UPDATE schema_version SET version = 3", [])
            .expect("the fixture puts it back to format 3");
        drop(connection);

        drop(Store::open(&path, environment_id).expect("a store at format 3 opens"));

        let connection = Connection::open(&path).expect("the fixture opens the store");
        let recorded: i64 = connection
            .query_row("SELECT version FROM schema_version LIMIT 1", [], |row| {
                row.get(0)
            })
            .expect("the row reads");
        assert_eq!(recorded, 4, "comes to format 4");
        let kept: String = connection
            .query_row(
                "SELECT git_dir FROM clone_repositories WHERE workspace_id = x'01'",
                [],
                |row| row.get(0),
            )
            .expect("the row is still there");
        assert_eq!(kept, "kept", "and keeps its rows");
    }

    #[test]
    fn a_store_an_earlier_format_wrote_is_refused_and_says_what_to_do() {
        // The staging record and the reservation a version's policy records are both new columns,
        // and `CREATE TABLE IF NOT EXISTS` adds neither to tables an earlier build made. A store
        // that opened and then failed on the first query that reads one would be a store this
        // build half understands, so the format boundary is decided at `open`.
        let temporary = tempfile::TempDir::new().expect("a directory on the internal disk");
        let path = temporary.path().join("changesets.sqlite");
        let environment_id = EnvironmentId::new(kr_ipc::new_uuid());
        {
            let store = Store::open(&path, environment_id).expect("a store");
            drop(store);
        }
        // Every earlier format, not only the first: a store written by the build before this one
        // has tables this build's own statements would read columns out of that are not there.
        for earlier in 1..OLDEST_SCHEMA_VERSION {
            let connection = Connection::open(&path).expect("the fixture opens the store");
            connection
                .execute("UPDATE schema_version SET version = ?1", params![earlier])
                .expect("the fixture puts it back to an earlier format");
            drop(connection);

            let failure =
                Store::open(&path, environment_id).expect_err("an earlier format is refused");
            let said = failure.to_string();
            assert!(
                said.contains(&format!("storage format {earlier}"))
                    && said.contains(&SCHEMA_VERSION.to_string()),
                "the refusal names both formats: {said}"
            );
            assert!(
                said.contains(CHANGESETS_DIRECTORY),
                "and says what to do about it: {said}"
            );
        }
        let connection = Connection::open(&path).expect("the fixture opens the store");
        connection
            .execute("UPDATE schema_version SET version = ?1", params![1])
            .expect("the fixture leaves it at the earliest format");
        drop(connection);
        // Refused, and left exactly as it was found: nothing of the earlier store is rewritten.
        let connection = Connection::open(&path).expect("the fixture opens the store");
        let recorded: i64 = connection
            .query_row("SELECT version FROM schema_version LIMIT 1", [], |row| {
                row.get(0)
            })
            .expect("the row reads");
        assert_eq!(recorded, 1, "the store this build refused is untouched");
    }

    #[test]
    fn a_stored_name_this_build_does_not_know_refuses_the_row_rather_than_standing_in_for_one() {
        // A plausible enum member in place of a name this build does not write would tell a reader
        // something the store does not say. The row is refused; the store still opens.
        assert_eq!(consistency_of("something a later build wrote"), None);
        assert_eq!(outcome_of("something a later build wrote"), None);
        assert_eq!(progress_of("something a later build wrote"), None);
        assert_eq!(evidence_of("something a later build wrote"), None);
        // And every name this build writes round-trips.
        for class in SourceConsistency::EVERY {
            assert_eq!(consistency_of(consistency_text(*class)), Some(*class));
        }
        for class in ApplyOutcomeClass::EVERY {
            assert_eq!(outcome_of(outcome_text(*class)), Some(*class));
        }
    }
    /// Stores a version as an earlier release did: under the date it is given, whatever the versions
    /// below it are dated, and with the counter moved on.
    fn store_as_an_earlier_release_did(
        store: &mut Store,
        change_set_id: ChangeSetId,
        version: u64,
        date: u64,
    ) {
        store_on(&mut store.connection, change_set_id, version, date);
    }

    /// The same, through any connection to the store's file.
    fn store_on(connection: &mut Connection, change_set_id: ChangeSetId, version: u64, date: u64) {
        let row = VersionRow {
            captured_at_ms: TimestampMs::new(date),
            ..version_row(change_set_id, version)
        };
        let transaction = connection.transaction().expect("a transaction");
        Store::store_version(&transaction, &row, &[]).expect("the version is stored");
        transaction
            .execute(
                "UPDATE change_sets SET next_version = ?2 WHERE change_set_id = ?1",
                params![uuid_bytes(change_set_id.get()), version as i64 + 1],
            )
            .expect("the counter moves on");
        transaction.commit().expect("the commit");
    }

    /// The floor as one query over the rows, which is what the pass over the list has to equal.
    fn floor_by_query(store: &Store, change_set_id: ChangeSetId, bound: u64) -> Option<u64> {
        store
            .connection
            .query_row(
                "SELECT MIN(version) FROM versions WHERE change_set_id = ?1
                   AND version > COALESCE((SELECT MAX(version) FROM versions
                                            WHERE change_set_id = ?1 AND captured_at_ms < ?2), 0)",
                params![uuid_bytes(change_set_id.get()), bound as i64],
                |row| row.get::<_, Option<i64>>(0),
            )
            .expect("the query runs")
            .map(|version| version as u64)
    }

    fn floor_of(store: &mut Store, change_set_id: ChangeSetId, bound: u64) -> Option<u64> {
        store
            .reach_floor(change_set_id, TimestampMs::new(bound))
            .expect("the floor reads")
            .map(ChangeSetVersion::get)
    }

    #[test]
    fn the_floor_is_the_first_version_above_the_last_one_dated_before_the_bound() {
        let mut store = store();
        let change_set_id = change_set(&mut store);
        assert_eq!(
            floor_of(&mut store, change_set_id, 0),
            None,
            "a change set with no version reaches nothing"
        );
        for (version, date) in [(1, 50), (2, 200), (3, 100), (4, 200)] {
            store_as_an_earlier_release_did(&mut store, change_set_id, version, date);
        }
        assert_eq!(
            floor_of(&mut store, change_set_id, 150),
            Some(4),
            "version three is dated before the bound, so the floor is the version above it"
        );
        assert_eq!(floor_of(&mut store, change_set_id, 60), Some(2));
        assert_eq!(
            floor_of(&mut store, change_set_id, 50),
            Some(1),
            "a version dated at the bound is reached"
        );
        assert_eq!(floor_of(&mut store, change_set_id, 0), Some(1));
        assert_eq!(
            floor_of(&mut store, change_set_id, 201),
            None,
            "no version is dated at or after the bound"
        );
        assert_eq!(
            floor_of(&mut store, ChangeSetId::new(kr_ipc::new_uuid()), 0),
            None,
            "a change set that is not there reaches nothing"
        );
    }

    #[test]
    fn the_floor_from_the_list_equals_the_query_over_the_rows_as_versions_come_and_go() {
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let mut store = store();
        for round in 0..200 {
            let change_set_id = change_set(&mut store);
            let versions = 1 + next() % 12;
            for version in 1..=versions {
                store_as_an_earlier_release_did(&mut store, change_set_id, version, next() % 40);
            }
            let compare = |store: &mut Store, when: &str| {
                for bound in 0..=45 {
                    assert_eq!(
                        floor_of(store, change_set_id, bound),
                        floor_by_query(store, change_set_id, bound),
                        "bound {bound} {when} of change set {round}"
                    );
                }
            };
            compare(&mut store, "over rows an earlier release wrote");
            for version in 1..=versions {
                if next() % 3 == 0 {
                    store
                        .delete_version_if_unheld(
                            change_set_id,
                            ChangeSetVersion::new(version),
                            None,
                        )
                        .expect("nothing holds it");
                }
            }
            compare(&mut store, "after deletions");
            for _ in 0..2 {
                insert(&mut store, change_set_id, &[], None).expect("a version");
            }
            compare(&mut store, "after insert_next_version stored versions");
        }
    }

    /// A version that another writer deletes before a floor call, and another it stores between the
    /// two reads that decide whether the list is current, must not leave the list kept: the floor
    /// would name the version that is gone.
    #[test]
    fn the_floor_does_not_name_a_version_another_connection_deleted_while_the_pair_is_read() {
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join("changesets.sqlite3");
        let mut store =
            Store::open(&path, EnvironmentId::new(kr_ipc::new_uuid())).expect("a store");
        let change_set_id = change_set(&mut store);
        for (version, date) in [(1, 50), (2, 100), (3, 200)] {
            store_as_an_earlier_release_did(&mut store, change_set_id, version, date);
        }
        assert_eq!(
            floor_of(&mut store, change_set_id, 175),
            Some(3),
            "the list is built at the counter 4 and the count 3"
        );

        // The other connection deletes version three, which moves the count and not the counter.
        let mut other = Connection::open(&path).expect("a second connection");
        assert_eq!(
            other
                .execute(
                    "DELETE FROM versions WHERE change_set_id = ?1 AND version = 3",
                    params![uuid_bytes(change_set_id.get())],
                )
                .expect("the other connection deletes"),
            1
        );
        // It stores version four between the two reads, which moves the counter and the count on:
        // the counter read before it and the count read after it equal what the list was built at.
        let runs = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        store.seams.between_reads = Some(Box::new({
            let runs = std::sync::Arc::clone(&runs);
            move || {
                runs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                store_on(&mut other, change_set_id, 4, 150);
            }
        }));
        assert_eq!(
            floor_of(&mut store, change_set_id, 175),
            None,
            "versions one, two and four are all dated before the bound, and version three is gone"
        );
        assert_eq!(
            runs.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the other connection wrote between the two reads, once"
        );
        store.seams.between_reads = None;
        assert_eq!(
            floor_of(&mut store, change_set_id, 175),
            floor_by_query(&store, change_set_id, 175),
            "the next call answers what the rows answer"
        );
    }

    /// A version is dated by the clock or by the latest date a retained version has, whichever is
    /// later, and a version that was deleted is no longer retained: the date it had does not hold
    /// the next version's date up.
    #[test]
    fn a_version_is_dated_by_the_latest_date_that_is_retained_after_a_delete() {
        let mut store = store();
        let reading = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        store.set_clock(Some(std::sync::Arc::new({
            let reading = std::sync::Arc::clone(&reading);
            move || TimestampMs::new(reading.load(std::sync::atomic::Ordering::SeqCst))
        })));
        let change_set_id = change_set(&mut store);
        let retained = |store: &Store| -> Vec<(u64, u64)> {
            store
                .versions(change_set_id)
                .expect("the versions read")
                .iter()
                .map(|row| (row.version.get(), row.captured_at_ms.get()))
                .collect()
        };
        for clock in [100, 300] {
            reading.store(clock, std::sync::atomic::Ordering::SeqCst);
            insert(&mut store, change_set_id, &[], None).expect("a version");
        }
        assert_eq!(retained(&store), [(1, 100), (2, 300)]);

        store
            .delete_version_if_unheld(change_set_id, ChangeSetVersion::new(2), None)
            .expect("the version with the latest date is deleted");
        reading.store(150, std::sync::atomic::Ordering::SeqCst);
        insert(&mut store, change_set_id, &[], None).expect("a version");
        assert_eq!(
            retained(&store),
            [(1, 100), (3, 150)],
            "the clock is later than the latest date that is retained, so the clock dates it"
        );

        reading.store(120, std::sync::atomic::Ordering::SeqCst);
        insert(&mut store, change_set_id, &[], None).expect("a version");
        assert_eq!(
            retained(&store),
            [(1, 100), (3, 150), (4, 150)],
            "the clock is earlier than the latest date that is retained, so that date dates it"
        );
    }

    #[test]
    fn the_pair_is_read_from_indexes_and_no_blob_is_read() {
        let store = store();
        let plan = |sql: &str| -> String {
            let mut statement = store
                .connection
                .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
                .expect("the plan is explained");
            statement
                .query_map(params![uuid_bytes(kr_ipc::new_uuid())], |row| {
                    row.get::<_, String>(3)
                })
                .expect("the plan runs")
                .collect::<std::result::Result<Vec<_>, _>>()
                .expect("the plan reads")
                .join("; ")
        };
        let count = plan(PAIR_COUNT_SQL);
        assert!(
            count.contains("COVERING INDEX"),
            "the count of retained versions reads the primary key's index alone: {count}"
        );
        let counter = plan(PAIR_COUNTER_SQL);
        assert!(
            counter.contains("SEARCH change_sets USING INDEX"),
            "the counter is one indexed read: {counter}"
        );
    }

    #[test]
    fn a_long_change_set_is_read_once_and_every_later_call_costs_in_proportion_to_its_versions() {
        let mut store = store();
        let probe = std::sync::Arc::new(DatesProbe::default());
        store.set_probe(Some(std::sync::Arc::clone(&probe)));
        let change_set_id = change_set(&mut store);
        let load = |counter: &std::sync::atomic::AtomicU64| {
            counter.load(std::sync::atomic::Ordering::SeqCst)
        };
        let mut steps = 0;
        for stored in 1..=2000_u64 {
            insert(&mut store, change_set_id, &[], None).expect("a version");
            if [1, 10, 100, 1000, 2000].contains(&stored) {
                floor_of(&mut store, change_set_id, 0);
                assert_eq!(
                    load(&probe.floor_steps) - steps,
                    stored,
                    "one floor costs one step for each of the {stored} retained versions"
                );
                steps = load(&probe.floor_steps);
            }
        }
        assert_eq!(
            (load(&probe.scans), load(&probe.rows_read)),
            (1, 0),
            "the list was built once, when the change set had no version, and the 2000 inserts \
             and the floors between them kept it in step without reading a row"
        );

        // Another writer deletes a version: the one call that follows reads every row left.
        store
            .connection
            .execute("DELETE FROM versions WHERE version = 1", [])
            .expect("the other writer deletes");
        floor_of(&mut store, change_set_id, 0);
        assert_eq!(
            (load(&probe.scans), load(&probe.rows_read)),
            (2, 1999),
            "the list was built again from the rows that are left, once"
        );
    }
}

/// A store whose previous holder is still letting go of its index opens at once, and holds what that
/// holder committed. On Windows a process that is ending releases its locks on a store's
/// write-ahead index before the system removes its mapping of it, and the next process to open the
/// store in that interval gets the store: SQLite clears the start of an index it cannot truncate
/// and goes on.
#[cfg(all(test, windows))]
mod a_previous_holder_that_is_letting_go {
    use super::*;

    #[test]
    fn the_open_succeeds_and_reads_what_the_previous_holder_committed() {
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join("changesets.sqlite3");
        let environment_id = EnvironmentId::new(kr_ipc::new_uuid());
        kr_flush::release::assert_an_open_succeeds_while_a_holder_maps_the_index(&path, || {
            Store::open(&path, environment_id).map(drop)
        });
    }
}
