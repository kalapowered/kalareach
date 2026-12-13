//! The catalogue's records, and the one place they change.
//!
//! One SQLite database beside the repositories owns everything the catalogue must still know after
//! a restart: the enrolments with their roots and budgets, which generation each is on, the
//! installations with what each may do, the administrator's disable policy, and the receipt of
//! every catalogue action the daemon performed. It runs with a write-ahead log and full
//! synchronisation, so a change is on disk before the call that made it returns.
//!
//! Three rules follow from there being one owner.
//!
//! * **Every change reads what it changes inside its own transaction.** A second catalogue on the
//!   same directory, or a second request on this one, changes rows rather than rewriting a copy of
//!   everything it read earlier, so neither can lose the other's work.
//! * **A change to the catalogue's state needs a `Permit`.** `Pending::run` takes one, and a
//!   permit exists only inside the admitting authority's commit, so no state reaches disk without
//!   the admission standing at that moment. The write lock is taken first, by `Db::begin`, so no
//!   wait for another writer comes between the authority's answer and the change.
//! * **An action's effect and its receipt commit together.** The transaction that changes the
//!   state also records the result the action answered with, so no crash can leave an effect
//!   without its receipt or a receipt without its effect.
//!
//! The large objects are not in here. Verified index documents, payloads and package trees are
//! files named by their digests, written before a row names them and useless until one does.
//!
//! This is also where section 24's durable plugin and catalogue installation state lives
//! (KR-REQ-24.01): every enrolment and installation this host holds is a row here, committed with
//! full durability before anything is acknowledged.

use std::path::{Path, PathBuf};

use kr_plugin_sdk::capability::{CapabilityRequest, PluginCapability};
use kr_plugin_sdk::digest::PayloadDigest;
use kr_plugin_sdk::ids::{PluginId, PluginName, PublisherId};
use kr_plugin_sdk::version::PackageVersion;
use kr_protocol::error::ProtocolError;
use kr_protocol::ids::{EnvironmentId, RepositoryGeneration};
use kr_protocol::receipt::ReceiptState;
use rusqlite::{Connection, OpenFlags, OptionalExtension as _, TransactionBehavior, params};

use crate::admission::ReleaseOrigin;
use crate::authority::{Failure, Permit};
use crate::ceiling::{InstallationGrant, capability_from_str};
use crate::error::{CatalogueError, CatalogueResult};
use crate::install::{DisablePolicy, Installation};
use crate::repository::{CapabilityCeiling, Enrolment, EnrolmentKey, RepositoryId, RepositoryKind};
use crate::trust::{self, AcceptedTarget, MetadataVersions, TargetRecord};

/// The database file, beside the repositories' directories.
pub const DATABASE_FILE: &str = "catalogue.sqlite3";

/// The format the database is written in, recorded in the file as SQLite's `user_version`: the
/// highest this build writes.
///
/// It covers the tables and every value the catalogue keeps in them. A change to either raises it,
/// and the stored-format lock (`stored-formats.lock`) fails until it has been raised.
///
/// Only the first seed of a new catalogue can record package history.
pub const SCHEMA_VERSION: i64 = 4;

/// The first format with an allocation claim and package history.
pub const SETUP_SCHEMA_VERSION: i64 = 4;

/// The base format before a tester mark or package history.
pub const UNMARKED_SCHEMA_VERSION: i64 = 2;

/// The first format that can hold a tester mark or an environment-specific package decision.
pub const MARKED_SCHEMA_VERSION: i64 = 3;

/// The oldest format this build opens. A database that records none, as every one written before
/// the version was recorded does, reads as `0` and is the format this build writes.
///
/// Remove the step that stamps such a database, and raise this to `1`, once no supported upgrade
/// starts from a database written before the version was recorded.
pub const OLDEST_SCHEMA_VERSION: i64 = 0;

/// How long a writer waits for another writer's transaction before it reports the store busy.
const BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Which generation a repository is on, and what that generation is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ActiveGeneration {
    /// The generation number.
    pub generation: u64,
    /// The digest of the index's canonical rendering.
    ///
    /// A generation number names one immutable index. Holding the digest beside the number is what
    /// lets a later sync refuse different bytes under a number this host already accepted.
    pub index_digest: PayloadDigest,
    /// The exact length of the index document held.
    pub index_bytes: u64,
    /// How many entries the index carries.
    pub entries: u64,
    /// The metadata versions this generation was accepted at.
    pub versions: MetadataVersions,
}

/// One enrolment as the catalogue holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Enrolled {
    /// This host's identity for the enrolment.
    pub key: EnrolmentKey,
    /// What was enrolled.
    pub enrolment: Enrolment,
    /// Which generation it is on, where it has one.
    pub active: Option<ActiveGeneration>,
}

/// The identity of one action's receipt: the verified actor and its action identifier.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ReceiptKey {
    actor: String,
    action: String,
}

impl ReceiptKey {
    /// Names one action of one actor.
    #[must_use]
    pub fn new(actor: impl Into<String>, action: impl Into<String>) -> Self {
        Self {
            actor: actor.into(),
            action: action.into(),
        }
    }

    /// Returns the action identifier.
    #[must_use]
    pub fn action(&self) -> &str {
        &self.action
    }
}

/// What a caller claims before it performs an action.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReceiptClaim {
    /// Whose action, and which.
    pub key: ReceiptKey,
    /// The digest of what was submitted, so a reused identifier is told apart from a retry.
    pub digest: Vec<u8>,
    /// The method the action named.
    pub method: String,
    /// The method version the digest covers.
    pub method_version: u16,
    /// The deadline the action was accepted under, where it has one.
    pub deadline_ms: Option<u64>,
}

/// One action's receipt as the catalogue retains it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReceiptRecord {
    /// What was claimed.
    pub claim: ReceiptClaim,
    /// Where the action stands.
    pub state: ReceiptState,
    /// A revision that increases with every change to this receipt.
    pub revision: u64,
    /// The result the action answered with, where it applied.
    pub result: Option<Vec<u8>>,
    /// The refusal, or what made the outcome unknown.
    pub error: Option<ProtocolError>,
    /// When this revision was written.
    pub updated_at_ms: u64,
}

/// What a claim found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Claimed {
    /// Nothing held this action yet; the claim is now durable and the action may be performed.
    Fresh,
    /// This action was claimed before, and this is its receipt.
    Retained(Box<ReceiptRecord>),
}

/// The durability settings the store runs under.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Durability {
    /// The journal mode, which is `wal`.
    pub journal_mode: String,
    /// The synchronisation level, where 2 is full.
    pub synchronous: i64,
}

/// The catalogue's database, and the only thing that holds a connection to it.
#[derive(Debug)]
pub struct Db {
    allocation: Option<history::Allocation>,
    connection: Connection,
    path: PathBuf,
}

impl Db {
    /// Opens the catalogue's database under `root`, creating it where there is none.
    ///
    /// The database and the files SQLite keeps beside it are the catalogue's own, like the
    /// directory they are in, so none of them is opened through a link: a link at one of their
    /// names is refused before anything is read or written. On Unix the open itself follows no
    /// link as well, so one put there after that check fails the open too. On Windows the check is
    /// the whole of it: SQLite opens there by name, so a link put in place between the check and
    /// the open is followed. The directories above the catalogue's own are the host's, which is
    /// why the database is named through the canonical path of the catalogue's directory on Unix:
    /// a link the host keeps higher up is resolved first, and is no refusal.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when the database or a file beside it is a
    /// link or not a file, or when it cannot be opened or its tables cannot be created.
    #[cfg(test)]
    pub(crate) fn open(root: &Path) -> CatalogueResult<Self> {
        Self::open_reading_through(root, SCHEMA_VERSION, None)
    }

    /// Opens the database as a release that reads formats up to `newest` does, so that a case can
    /// say what a release from before a format was raised does with a store of this build.
    ///
    /// # Errors
    ///
    /// Returns what opening the catalogue returns, and [`CatalogueError::StorageUnavailable`] when the
    /// database records a format above `newest`; the database is left as it was.
    #[cfg(feature = "testing")]
    pub fn open_as_an_older_release(root: &Path, newest: i64) -> CatalogueResult<Self> {
        Self::open_reading_through(root, newest, None)
    }

    pub(crate) fn open_reading_through(
        root: &Path,
        newest: i64,
        allocation: Option<(EnvironmentId, &Path)>,
    ) -> CatalogueResult<Self> {
        let path = canonical(root)?.join(DATABASE_FILE);
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let mut name = path.clone().into_os_string();
            name.push(suffix);
            check_own_file(Path::new(&name))?;
        }
        let connection = kr_flush::release::open_connection(
            &path,
            Some(
                OpenFlags::SQLITE_OPEN_READ_WRITE
                    | OpenFlags::SQLITE_OPEN_CREATE
                    | OpenFlags::SQLITE_OPEN_NO_MUTEX
                    | OpenFlags::SQLITE_OPEN_NOFOLLOW,
            ),
        )
        .map_err(|source| failed(&path, &source))?;
        let mut db = Self {
            connection,
            path,
            allocation: allocation.map(|(id, root)| history::Allocation::new(id, root)),
        };
        db.connection
            .busy_timeout(BUSY_TIMEOUT)
            .map_err(|source| db.failure(&source))?;
        db.connection
            .pragma_update(None, "journal_mode", "WAL")
            .map_err(|source| db.failure(&source))?;
        db.connection
            .pragma_update(None, "synchronous", "FULL")
            .map_err(|source| db.failure(&source))?;
        db.connection
            .pragma_update(None, "foreign_keys", true)
            .map_err(|source| db.failure(&source))?;
        let tx = db
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|source| failed(&db.path, &source))?;
        let error = |source| failed(&db.path, &source);
        let recorded: i64 = tx
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .map_err(error)?;
        if !(OLDEST_SCHEMA_VERSION..=newest).contains(&recorded) {
            return Err(CatalogueError::StorageUnavailable {
                detail: format!(
                    "{} records format {recorded}, and this build reads formats \
                     {OLDEST_SCHEMA_VERSION} to {newest}",
                    db.path.display()
                ),
            });
        }
        let fresh = newest == SCHEMA_VERSION
            && recorded == 0
            && tx
                .query_row(
                    "SELECT NOT EXISTS(SELECT 1 FROM main.sqlite_schema)",
                    [],
                    |row| row.get::<_, bool>(0),
                )
                .map_err(error)?;
        tx.execute_batch(SCHEMA).map_err(error)?;
        if recorded < UNMARKED_SCHEMA_VERSION {
            tx.pragma_update(None, "user_version", UNMARKED_SCHEMA_VERSION)
                .map_err(error)?;
        }
        if newest == SCHEMA_VERSION {
            history::reconcile(&tx, db.allocation.as_ref()).map_err(|source| {
                if db.allocation.is_none() && matches!(source, rusqlite::Error::InvalidQuery) {
                    CatalogueError::StorageUnavailable {
                        detail:
                            "this catalogue requires its environment identity and state directory"
                                .to_owned(),
                    }
                } else {
                    error(source)
                }
            })?;
            history::prepare(&tx, db.allocation.as_ref(), fresh).map_err(error)?;
        }
        tx.commit().map_err(error)?;
        Ok(db)
    }

    // A retired release can be the only evidence of an uninstall before the first seed.
    // Recover it before any commit can collect it. A replacement leaves an installation.
    // Drop this check when no supported upgrade can bring such a catalogue.
    pub(crate) fn recover_uninstalls(
        &mut self,
        environment: Option<EnvironmentId>,
    ) -> CatalogueResult<()> {
        use crate::authority::{Effect, committed};
        use crate::seed::SeedAuthority;

        let missing = "SELECT decision, 'left' FROM (
                           SELECT ?1 || CASE WHEN ?2 IS NULL THEN r.environment_id || ':' ELSE '' END
                                     || r.plugin_id AS decision
                           FROM retired_releases r
                           WHERE (?2 IS NULL OR r.environment_id = ?2)
                             AND NOT EXISTS (SELECT 1 FROM installations i
                                             WHERE i.environment_id = r.environment_id
                                               AND i.plugin_id = r.plugin_id)
                       ) WHERE NOT EXISTS (SELECT 1 FROM settings WHERE name = decision)";
        let owner = environment.map(|id| id.to_string());
        let values = params![crate::seed::SEED_INSTALLED, owner];
        let needed: bool = self
            .connection
            .query_row(&format!("SELECT EXISTS ({missing})"), values, |row| {
                row.get(0)
            })
            .map_err(|source| self.failure(&source))?;
        if needed {
            let pending = self.begin()?;
            committed(&SeedAuthority, &Effect::Records, |permit| {
                pending.run(permit, |changes| {
                    let recovered = changes.execute(
                        &format!("INSERT OR IGNORE INTO settings (name, value) {missing}"),
                        values,
                    )?;
                    if recovered != 0 && environment.is_none() {
                        changes.require_current_format()?;
                    }
                    Ok(())
                })
            })?;
        }
        Ok(())
    }

    /// Returns the durability settings this connection runs under.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when they cannot be read.
    pub(crate) fn durability(&self) -> CatalogueResult<Durability> {
        let journal_mode: String = self
            .connection
            .pragma_query_value(None, "journal_mode", |row| row.get(0))
            .map_err(|source| self.failure(&source))?;
        let synchronous: i64 = self
            .connection
            .pragma_query_value(None, "synchronous", |row| row.get(0))
            .map_err(|source| self.failure(&source))?;
        Ok(Durability {
            journal_mode,
            synchronous,
        })
    }

    /// Reads several records as one consistent view.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when the store cannot be read, and whatever
    /// `read` returns.
    pub(crate) fn read<T>(
        &self,
        read: impl FnOnce(&Records<'_>) -> CatalogueResult<T>,
    ) -> CatalogueResult<T> {
        let transaction = self
            .connection
            .unchecked_transaction()
            .map_err(|source| self.failure(&source))?;
        let value = read(&Records {
            transaction: &transaction,
            allocation: self.allocation.as_ref(),
            path: &self.path,
        })?;
        transaction
            .finish()
            .map_err(|source| self.failure(&source))?;
        Ok(value)
    }

    /// Begins one change to the catalogue's state, taking the database's write lock now.
    ///
    /// The lock is taken before the admitting authority is asked for the last time, so no wait for
    /// another writer can come between that answer and the change: whatever wait there is happens
    /// here, first, and the authority is asked after it, inside [`Pending::run`]'s caller. What the
    /// change then reads is what it changes. Dropping the returned change without running it
    /// changes nothing.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when the write lock cannot be taken.
    pub(crate) fn begin(&mut self) -> CatalogueResult<Pending<'_>> {
        let transaction = self.locked_history()?;
        Ok(Pending {
            allocation: self.allocation.as_ref(),
            transaction,
            path: &self.path,
        })
    }

    /// Records what happened to an action, without changing the catalogue's state.
    ///
    /// A claim, a refusal and the recovery of an interrupted action are records about an action,
    /// not the change the action asked for, so they need no permit: a refusal is recorded even
    /// when the refusal is that the admission lapsed.
    ///
    /// # Errors
    ///
    /// Returns what `record` returns, and [`CatalogueError::StorageUnavailable`] when the record
    /// cannot be committed.
    pub(crate) fn receipts<T>(
        &mut self,
        record: impl FnOnce(&ReceiptChanges<'_>) -> CatalogueResult<T>,
    ) -> CatalogueResult<T> {
        let path = self.path.clone();
        let transaction = self.locked_history()?;
        let value = record(&ReceiptChanges(Records {
            transaction: &transaction,
            allocation: self.allocation.as_ref(),
            path: &path,
        }))?;
        transaction
            .commit()
            .map_err(|source| failed(&path, &source))?;
        Ok(value)
    }

    fn failure(&self, source: &rusqlite::Error) -> CatalogueError {
        failed(&self.path, source)
    }
}

/// One change to the catalogue's state, holding the write lock, not yet made.
pub(crate) struct Pending<'a> {
    transaction: rusqlite::Transaction<'a>,
    allocation: Option<&'a history::Allocation>,
    path: &'a Path,
}

impl Pending<'_> {
    /// Reads records under the write lock this change holds, before any change is made.
    ///
    /// What is read here cannot move before the change commits or is dropped: another writer
    /// waits for the lock. A reclaim reads what it protects this way, so a pin that commits
    /// elsewhere lands wholly before the read or wholly after the removal.
    ///
    /// # Errors
    ///
    /// Returns whatever `read` returns.
    pub(crate) fn read<T>(
        &self,
        read: impl FnOnce(&Records<'_>) -> CatalogueResult<T>,
    ) -> CatalogueResult<T> {
        read(&Records {
            transaction: &self.transaction,
            allocation: self.allocation,
            path: self.path,
        })
    }

    // Changes here are private until run commits them with a permit.
    pub(crate) fn prepare<T>(
        &self,
        change: impl FnOnce(&Changes<'_>) -> CatalogueResult<T>,
    ) -> CatalogueResult<T> {
        change(&Changes(Records {
            transaction: &self.transaction,
            allocation: self.allocation,
            path: self.path,
        }))
    }

    /// Makes the change under the admitting authority's permit and commits it.
    ///
    /// An error from `change` leaves nothing changed. A failure of the commit itself is
    /// [`CatalogueError::PublicationUncertain`]: SQLite may have written the change before it
    /// could confirm it, and a restart may find it applied.
    ///
    /// # Errors
    ///
    /// Returns what `change` returns, and [`CatalogueError::PublicationUncertain`] when the commit
    /// cannot be confirmed.
    pub(crate) fn run<T>(
        self,
        _permit: &Permit,
        change: impl FnOnce(&Changes<'_>) -> CatalogueResult<T>,
    ) -> CatalogueResult<T> {
        let value = self.prepare(change)?;
        if !matches!(self.advance()?, history::Publication::Ordinary) {
            return Err(CatalogueError::StorageUnavailable {
                detail: "a setup change requires its own publication check".to_owned(),
            });
        }
        self.commit()?;
        Ok(value)
    }

    fn advance(&self) -> CatalogueResult<history::Publication> {
        history::advance(&self.transaction, self.allocation)
            .map_err(|source| failed(self.path, &source))
    }

    fn commit(self) -> CatalogueResult<()> {
        let path = self.path;
        self.transaction
            .commit()
            .map_err(|source| CatalogueError::PublicationUncertain {
                detail: format!(
                    "{} did not confirm the change it was given: {source}",
                    path.display()
                ),
            })
    }

    // Only the final SQLite commit may follow the authority's last check. A
    // refusal before that callback leaves us holding the original write lock.
    pub(crate) fn publish_setup<T>(
        self,
        authority: &dyn crate::Authority,
        value: T,
    ) -> CatalogueResult<T> {
        match self.advance()? {
            history::Publication::Setup => {}
            history::Publication::Retired => {
                self.commit()?;
                return Err(CatalogueError::Unreconciled {
                    detail: "automatic setup is unavailable because the environment checkpoint could not be confirmed".to_owned(),
                });
            }
            history::Publication::Ordinary => {
                return Err(CatalogueError::StorageUnavailable {
                    detail: "the setup change has no checkpoint".to_owned(),
                });
            }
        }
        let mut pending = Some(self);
        let result = crate::committed(authority, &crate::Effect::Records, |_permit| {
            pending.take().expect("one commit callback").commit()?;
            Ok(value)
        });
        if let (Some(pending), Err(error)) = (pending, &result)
            && error.code() != kr_protocol::error::ErrorCode::OutcomeUnknown
        {
            history::abandon_setup(&pending.transaction, pending.allocation)
                .map_err(|source| failed(pending.path, &source))?;
            pending.commit()?;
        }
        result
    }
}

/// The tables. There is no earlier shape of them to migrate from.
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS enrolments (
    enrolment_key      TEXT PRIMARY KEY,
    repository_id      TEXT NOT NULL UNIQUE,
    kind               TEXT NOT NULL,
    metadata_url       TEXT NOT NULL,
    targets_url        TEXT NOT NULL,
    root               BLOB NOT NULL,
    budgets            TEXT NOT NULL,
    ceiling            TEXT NOT NULL,
    pinned_generation  INTEGER,
    active_generation  INTEGER,
    trust_reset        INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS accepted_generations (
    enrolment_key  TEXT NOT NULL REFERENCES enrolments(enrolment_key) ON DELETE CASCADE,
    generation     INTEGER NOT NULL,
    index_digest   TEXT NOT NULL,
    index_bytes    INTEGER NOT NULL,
    entries        INTEGER NOT NULL,
    versions       TEXT NOT NULL,
    PRIMARY KEY (enrolment_key, generation)
);
CREATE TABLE IF NOT EXISTS accepted_targets (
    enrolment_key  TEXT NOT NULL,
    generation     INTEGER NOT NULL,
    target         TEXT NOT NULL,
    digest         TEXT NOT NULL,
    length         INTEGER NOT NULL,
    location       TEXT NOT NULL,
    PRIMARY KEY (enrolment_key, generation, target),
    FOREIGN KEY (enrolment_key, generation)
        REFERENCES accepted_generations(enrolment_key, generation) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS installations (
    environment_id  TEXT NOT NULL,
    plugin_id       TEXT NOT NULL,
    enrolment_key   TEXT NOT NULL,
    repository_id   TEXT NOT NULL,
    publisher_id    TEXT NOT NULL,
    plugin_name     TEXT NOT NULL,
    version         TEXT NOT NULL,
    package_digest  TEXT NOT NULL,
    enabled         INTEGER NOT NULL,
    pinned          INTEGER NOT NULL,
    granted         TEXT NOT NULL,
    requested       TEXT NOT NULL,
    payloads        TEXT NOT NULL,
    ceiling         TEXT NOT NULL,
    PRIMARY KEY (environment_id, plugin_id)
);
CREATE TABLE IF NOT EXISTS settings (
    name   TEXT PRIMARY KEY,
    value  TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS retired_releases (
    environment_id  TEXT NOT NULL,
    plugin_id       TEXT NOT NULL,
    package_digest  TEXT NOT NULL,
    enrolment_key   TEXT NOT NULL,
    repository_id   TEXT NOT NULL,
    cap             TEXT NOT NULL,
    PRIMARY KEY (environment_id, plugin_id, package_digest, enrolment_key)
);
CREATE TABLE IF NOT EXISTS receipts (
    actor           TEXT NOT NULL,
    action          TEXT NOT NULL,
    digest          BLOB NOT NULL,
    method          TEXT NOT NULL,
    method_version  INTEGER NOT NULL,
    deadline_ms     INTEGER,
    state           TEXT NOT NULL,
    revision        INTEGER NOT NULL,
    result          BLOB,
    error           TEXT,
    updated_at_ms   INTEGER NOT NULL,
    PRIMARY KEY (actor, action)
);
";

/// The package history that the host can prove for one release.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i64)]
pub enum SetupHistory {
    /// The tracked bundle names a release with no previous installation.
    NeverInstalled = 0,
    /// The seed installed it and no writer has since touched it.
    UntouchedSeed = 1,
}

mod history;
pub use history::has_setup_state;

/// A release an installation left, with the most a binding still holding it may use.
///
/// An upgrade, a move to another repository and a removal each leave a release behind, which a
/// running binding may still hold. The row records the effective grants the installation held on
/// that release when it left it; a later grant change of the package in the environment only ever
/// takes grants away from it. It records no binding: the workers' own records say what is bound.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RetiredRelease {
    /// The environment the installation was in.
    pub environment_id: EnvironmentId,
    /// The package.
    pub plugin_id: PluginId,
    /// The release's exact package hash.
    pub package_digest: PayloadDigest,
    /// Where the release came from.
    pub origin: ReleaseOrigin,
    /// The most a binding on it may use.
    pub cap: std::collections::BTreeSet<PluginCapability>,
}

impl RetiredRelease {
    /// The key a release's state is found by: the package, its hash and where it came from.
    #[must_use]
    pub fn key(&self) -> (PluginId, PayloadDigest, ReleaseOrigin) {
        (
            self.plugin_id.clone(),
            self.package_digest,
            self.origin.clone(),
        )
    }
}

/// One accepted generation a repository keeps, and the index document that is its.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeptGeneration {
    /// The generation number.
    pub generation: u64,
    /// The digest its index document is named by.
    pub index_digest: PayloadDigest,
    /// The bytes that document holds.
    pub index_bytes: u64,
}

/// The records, read inside one transaction.
pub struct Records<'a> {
    transaction: &'a rusqlite::Transaction<'a>,
    allocation: Option<&'a history::Allocation>,
    path: &'a Path,
}

impl Records<'_> {
    fn failure(&self, source: &rusqlite::Error) -> CatalogueError {
        failed(self.path, source)
    }

    /// Returns every enrolment, in the order of their names.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when a record cannot be read.
    pub fn enrolments(&self) -> CatalogueResult<Vec<Enrolled>> {
        let mut statement = self
            .transaction
            .prepare(ENROLMENT_SELECT_ALL)
            .map_err(|source| self.failure(&source))?;
        let rows = statement
            .query_map([], EnrolmentRow::read)
            .map_err(|source| self.failure(&source))?;
        let mut enrolled = Vec::new();
        for row in rows {
            let row = row.map_err(|source| self.failure(&source))?;
            enrolled.push(row.into_enrolled()?);
        }
        Ok(enrolled)
    }

    /// Returns the enrolment of one repository, where it is enrolled.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when the record cannot be read.
    pub fn enrolment(&self, id: &RepositoryId) -> CatalogueResult<Option<Enrolled>> {
        self.transaction
            .query_row(
                ENROLMENT_SELECT_BY_NAME,
                params![id.as_str()],
                EnrolmentRow::read,
            )
            .optional()
            .map_err(|source| self.failure(&source))?
            .map(EnrolmentRow::into_enrolled)
            .transpose()
    }

    /// Returns true when a kept root advance changed the timestamp or snapshot keys and no verified
    /// checkpoint has been published since.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when the record cannot be read.
    pub fn trust_reset(&self, key: &EnrolmentKey) -> CatalogueResult<bool> {
        self.transaction
            .query_row(
                "SELECT trust_reset FROM enrolments WHERE enrolment_key = ?1",
                params![key.as_str()],
                |row| row.get::<_, i64>(0),
            )
            .optional()
            .map_err(|source| self.failure(&source))
            .map(|value| value.is_some_and(|reset| reset != 0))
    }

    /// Returns one target of one accepted generation, as it was accepted.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when the record cannot be read.
    pub fn accepted_target(
        &self,
        key: &EnrolmentKey,
        generation: u64,
        name: &str,
    ) -> CatalogueResult<Option<AcceptedTarget>> {
        let row: Option<(String, i64, String)> = self
            .transaction
            .query_row(
                "SELECT digest, length, location FROM accepted_targets
                  WHERE enrolment_key = ?1 AND generation = ?2 AND target = ?3",
                params![key.as_str(), number(generation)?, name],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .map_err(|source| self.failure(&source))?;
        row.map(|(digest, length, found_at)| {
            Ok(AcceptedTarget {
                name: name.to_owned(),
                record: TargetRecord {
                    digest: PayloadDigest::parse(&digest).map_err(unreadable)?,
                    length: unsigned(length)?,
                },
                location: location(&found_at)?,
            })
        })
        .transpose()
    }

    /// Returns the publishers one accepted generation lists: the first segment under `packages/`
    /// of every target it accepted.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when a record cannot be read.
    pub fn listed_publishers(
        &self,
        key: &EnrolmentKey,
        generation: u64,
    ) -> CatalogueResult<std::collections::BTreeSet<String>> {
        let mut statement = self
            .transaction
            .prepare_cached(
                "SELECT DISTINCT substr(target, 10, instr(substr(target, 10), '/') - 1)
                   FROM accepted_targets
                  WHERE enrolment_key = ?1 AND generation = ?2 AND target LIKE 'packages/%'",
            )
            .map_err(|source| self.failure(&source))?;
        let rows = statement
            .query_map(params![key.as_str(), number(generation)?], |row| {
                row.get::<_, String>(0)
            })
            .map_err(|source| self.failure(&source))?;
        let mut publishers = std::collections::BTreeSet::new();
        for row in rows {
            publishers.insert(row.map_err(|source| self.failure(&source))?);
        }
        Ok(publishers)
    }

    /// Returns every generation one enrolment keeps, the oldest first.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when a record cannot be read.
    pub fn kept_generations(&self, key: &EnrolmentKey) -> CatalogueResult<Vec<KeptGeneration>> {
        let mut statement = self
            .transaction
            .prepare_cached(
                "SELECT generation, index_digest, index_bytes FROM accepted_generations
                  WHERE enrolment_key = ?1 ORDER BY generation",
            )
            .map_err(|source| self.failure(&source))?;
        let rows = statement
            .query_map(params![key.as_str()], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })
            .map_err(|source| self.failure(&source))?;
        let mut kept = Vec::new();
        for row in rows {
            let (generation, digest, bytes) = row.map_err(|source| self.failure(&source))?;
            kept.push(KeptGeneration {
                generation: unsigned(generation)?,
                index_digest: PayloadDigest::parse(&digest).map_err(unreadable)?,
                index_bytes: unsigned(bytes)?,
            });
        }
        Ok(kept)
    }

    /// Returns every generation every enrolment keeps, by enrolment key, in a stable order.
    ///
    /// A generation's record goes before its index document does, so two reads of this that differ
    /// are how a reader tells that a document it was about to open may have been removed.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when a record cannot be read.
    pub fn kept_everywhere(&self) -> CatalogueResult<Vec<(String, u64)>> {
        let mut statement = self
            .transaction
            .prepare_cached(
                "SELECT enrolment_key, generation FROM accepted_generations
                  ORDER BY enrolment_key, generation",
            )
            .map_err(|source| self.failure(&source))?;
        let rows = statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })
            .map_err(|source| self.failure(&source))?;
        let mut kept = Vec::new();
        for row in rows {
            let (key, generation) = row.map_err(|source| self.failure(&source))?;
            kept.push((key, unsigned(generation)?));
        }
        Ok(kept)
    }

    /// Returns one enrolment by its key, where it is still enrolled.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when the record cannot be read.
    pub fn enrolment_by_key(&self, key: &EnrolmentKey) -> CatalogueResult<Option<Enrolled>> {
        self.transaction
            .query_row(
                ENROLMENT_SELECT_BY_KEY,
                params![key.as_str()],
                EnrolmentRow::read,
            )
            .optional()
            .map_err(|source| self.failure(&source))?
            .map(EnrolmentRow::into_enrolled)
            .transpose()
    }

    /// Returns every installation, in a stable order.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when a record cannot be read.
    pub fn installations(&self) -> CatalogueResult<Vec<Installation>> {
        let mut statement = self
            .transaction
            .prepare(INSTALLATION_SELECT_ALL)
            .map_err(|source| self.failure(&source))?;
        let rows = statement
            .query_map([], InstallationRow::read)
            .map_err(|source| self.failure(&source))?;
        let mut installations = Vec::new();
        for row in rows {
            let row = row.map_err(|source| self.failure(&source))?;
            installations.push(row.into_installation()?);
        }
        Ok(installations)
    }

    /// Returns one package's installation in one environment.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when the record cannot be read.
    pub fn installation(
        &self,
        environment_id: EnvironmentId,
        plugin_id: &PluginId,
    ) -> CatalogueResult<Option<Installation>> {
        self.transaction
            .query_row(
                INSTALLATION_SELECT_ONE,
                params![environment_id.to_string(), plugin_id.as_str()],
                InstallationRow::read,
            )
            .optional()
            .map_err(|source| self.failure(&source))?
            .map(InstallationRow::into_installation)
            .transpose()
    }

    // A damaged seed mark or decision still occupies its key. Keep it distinct from
    // absence and from every recognised value, even when SQLite stored binary data.
    fn setting_value(
        name: &str,
        row: &rusqlite::Row<'_>,
        column: usize,
    ) -> rusqlite::Result<String> {
        if name.starts_with(crate::seed::SEEDED)
            || name.starts_with(crate::seed::TESTER_ORIGIN)
            || name.starts_with(crate::seed::LEFT_TESTER)
            || name.starts_with("setup:decision:")
        {
            return Ok(row.get_ref(column)?.as_str().unwrap_or_default().to_owned());
        }
        row.get(column)
    }

    /// Returns one named setting, where it is set.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when the setting cannot be read.
    pub fn setting(&self, name: &str) -> CatalogueResult<Option<String>> {
        self.transaction
            .query_row(
                "SELECT value FROM settings WHERE name = ?1",
                params![name],
                |row| Self::setting_value(name, row, 0),
            )
            .optional()
            .map_err(|source| self.failure(&source))
    }

    pub(crate) fn has_setting(&self, name: &str) -> CatalogueResult<bool> {
        self.transaction
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM settings WHERE name=?1)",
                [name],
                |row| row.get(0),
            )
            .map_err(|source| self.failure(&source))
    }

    // Existence is enough to deny authority, even for an unreadable value.
    pub(crate) fn tester_departed(&self, key: &EnrolmentKey) -> CatalogueResult<bool> {
        self.transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM settings WHERE name IN ('tester_left:' || ?1, 'tester_origin:' || ?1))",
            [key.as_str()], |row| row.get(0),
        ).map_err(|source| self.failure(&source))
    }

    pub(crate) fn has_seed_decision(
        &self,
        environment: EnvironmentId,
        plugin: &PluginId,
    ) -> CatalogueResult<bool> {
        Ok(
            self.has_setting(&format!("{}{plugin}", crate::seed::SEED_INSTALLED))?
                || self.has_setting(&crate::seed::scoped_decision(environment, plugin))?,
        )
    }

    // Older shared stores have only the global key, even after an uninstall. Keep it
    // until upgrades from those stores end. A controller still uses the global key.
    pub(crate) fn seed_decided(
        &self,
        environment: EnvironmentId,
        plugin: &PluginId,
    ) -> CatalogueResult<bool> {
        Ok(self
            .setting(&format!("{}{plugin}", crate::seed::SEED_INSTALLED))?
            .is_some()
            || self
                .setting(&crate::seed::scoped_decision(environment, plugin))?
                .is_some())
    }

    /// Whether an installation or a retired release came through the enrolment whose key reads
    /// `key`: asked of the key column alone, so no row is read as a record.
    fn holds_key(&self, key: &str) -> CatalogueResult<bool> {
        self.transaction
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM installations WHERE enrolment_key = ?1)
                     OR EXISTS (SELECT 1 FROM retired_releases WHERE enrolment_key = ?1)",
                params![key],
                |row| row.get(0),
            )
            .map_err(|source| self.failure(&source))
    }

    /// Returns the format the database records.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when it cannot be read.
    pub(crate) fn format(&self) -> CatalogueResult<i64> {
        self.transaction
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .map_err(|source| self.failure(&source))
    }

    pub(crate) fn setting_names(&self, prefix: &str) -> CatalogueResult<Vec<String>> {
        let mut query = self
            .transaction
            .prepare("SELECT name FROM settings WHERE substr(name, 1, length(?1))=?1 ORDER BY name")
            .map_err(|source| self.failure(&source))?;
        query
            .query_map([prefix], |row| row.get(0))
            .and_then(Iterator::collect)
            .map_err(|source| self.failure(&source))
    }

    // These addresses can contradict a development mark even in a build
    // without tester keys. They never establish trust in a root.
    pub(crate) fn tester_address(&self, key: &EnrolmentKey) -> CatalogueResult<bool> {
        self.transaction
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM enrolments WHERE enrolment_key=?1
               AND (metadata_url=?2 OR targets_url=?3))",
                params![
                    key.as_str(),
                    crate::tester::UNSERVED_METADATA_URL,
                    crate::tester::UNSERVED_TARGETS_URL
                ],
                |row| row.get(0),
            )
            .map_err(|source| self.failure(&source))
    }

    /// Returns every setting whose name starts with `prefix`, by name.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when a setting cannot be read.
    pub fn settings_with_prefix(&self, prefix: &str) -> CatalogueResult<Vec<(String, String)>> {
        let mut statement = self
            .transaction
            .prepare(
                "SELECT name, value FROM settings WHERE substr(name, 1, ?2) = ?1 ORDER BY name",
            )
            .map_err(|source| self.failure(&source))?;
        let rows = statement
            .query_map(params![prefix, number(prefix.len() as u64)?], |row| {
                let name = row.get::<_, String>(0)?;
                let value = Self::setting_value(&name, row, 1)?;
                Ok((name, value))
            })
            .map_err(|source| self.failure(&source))?;
        let mut found = Vec::new();
        for row in rows {
            found.push(row.map_err(|source| self.failure(&source))?);
        }
        Ok(found)
    }

    /// Returns the administrator's disable policy.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when the setting cannot be read or is not
    /// one this build knows.
    pub fn disable_policy(&self) -> CatalogueResult<DisablePolicy> {
        let value: Option<String> = self
            .transaction
            .query_row(
                "SELECT value FROM settings WHERE name = 'disable_policy'",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(|source| self.failure(&source))?;
        match value.as_deref() {
            None => Ok(DisablePolicy::default()),
            Some(text) => DisablePolicy::parse(text).ok_or_else(|| unreadable(text)),
        }
    }

    /// Returns the admission revision: a counter every committed change that can alter what is
    /// admitted raises, zero before the first.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when the setting cannot be read.
    pub fn admission_revision(&self) -> CatalogueResult<u64> {
        let value: Option<String> = self
            .transaction
            .query_row(
                "SELECT value FROM settings WHERE name = 'admission_revision'",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(|source| self.failure(&source))?;
        value.map_or(Ok(0), |text| text.parse().map_err(unreadable))
    }

    /// Returns every release an installation in one environment left, with its cap.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when a record cannot be read.
    pub fn retired_releases(
        &self,
        environment_id: EnvironmentId,
    ) -> CatalogueResult<Vec<RetiredRelease>> {
        self.retired_where(Some(environment_id))
    }

    fn retired_where(
        &self,
        environment_id: Option<EnvironmentId>,
    ) -> CatalogueResult<Vec<RetiredRelease>> {
        let mut statement = self
            .transaction
            .prepare_cached(
                "SELECT environment_id, plugin_id, package_digest, enrolment_key, repository_id, cap
                   FROM retired_releases
                  WHERE ?1 IS NULL OR environment_id = ?1
                  ORDER BY environment_id, plugin_id, package_digest, enrolment_key",
            )
            .map_err(|source| self.failure(&source))?;
        let rows = statement
            .query_map(
                params![environment_id.map(|environment| environment.to_string())],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, String>(5)?,
                    ))
                },
            )
            .map_err(|source| self.failure(&source))?;
        let mut retired = Vec::new();
        for row in rows {
            let (environment_id, plugin_id, digest, key, repository_id, cap) =
                row.map_err(|source| self.failure(&source))?;
            retired.push(RetiredRelease {
                environment_id: environment(&environment_id)?,
                plugin_id: PluginId::new(plugin_id).map_err(unreadable)?,
                package_digest: PayloadDigest::parse(&digest).map_err(unreadable)?,
                origin: ReleaseOrigin {
                    repository_id: RepositoryId::new(repository_id).map_err(unreadable)?,
                    enrolment_key: EnrolmentKey::parse(&key)?,
                },
                cap: capabilities_from(&cap)?.into_iter().collect(),
            });
        }
        Ok(retired)
    }

    /// Returns one action's receipt.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when the record cannot be read.
    pub fn receipt(&self, key: &ReceiptKey) -> CatalogueResult<Option<ReceiptRecord>> {
        self.transaction
            .query_row(
                "SELECT actor, action, digest, method, method_version, deadline_ms, state,
                        revision, result, error, updated_at_ms
                   FROM receipts WHERE actor = ?1 AND action = ?2",
                params![key.actor, key.action],
                ReceiptRow::read,
            )
            .optional()
            .map_err(|source| self.failure(&source))?
            .map(ReceiptRow::into_record)
            .transpose()
    }
}

/// The records, inside a transaction that changes the catalogue's state.
pub struct Changes<'a>(Records<'a>);

impl<'a> core::ops::Deref for Changes<'a> {
    type Target = Records<'a>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Changes<'_> {
    fn execute(&self, sql: &str, parameters: impl rusqlite::Params) -> CatalogueResult<usize> {
        self.0
            .transaction
            .execute(sql, parameters)
            .map_err(|source| self.0.failure(&source))
    }

    /// Records a new enrolment.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::InvalidArgument`] when a repository of that name is already
    /// enrolled, and [`CatalogueError::StorageUnavailable`] when it cannot be written.
    pub fn enrol(&self, key: &EnrolmentKey, enrolment: &Enrolment) -> CatalogueResult<()> {
        if self.enrolment(&enrolment.id)?.is_some() {
            return Err(CatalogueError::InvalidArgument {
                detail: format!("{} is already enrolled", enrolment.id),
            });
        }
        self.execute(
            "INSERT INTO enrolments (enrolment_key, repository_id, kind, metadata_url, targets_url,
                                     root, budgets, ceiling, pinned_generation, active_generation)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, NULL)",
            params![
                key.as_str(),
                enrolment.id.as_str(),
                enrolment.kind.as_str(),
                enrolment.metadata_url.as_str(),
                enrolment.targets_url.as_str(),
                enrolment.root,
                json(&enrolment.budgets)?,
                json(&ceiling_names(&enrolment.ceiling))?,
                enrolment
                    .pinned_generation
                    .map(|pin| number(pin.get()))
                    .transpose()?,
            ],
        )?;
        Ok(())
    }

    /// Replaces what one enrolment says, keeping its identity and its generation.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::NotFound`] when the enrolment is gone, and
    /// [`CatalogueError::StorageUnavailable`] when it cannot be written.
    pub fn update_enrolment(
        &self,
        key: &EnrolmentKey,
        enrolment: &Enrolment,
    ) -> CatalogueResult<()> {
        let changed = self.execute(
            "UPDATE enrolments
                SET kind = ?2, metadata_url = ?3, targets_url = ?4, root = ?5, budgets = ?6,
                    ceiling = ?7, pinned_generation = ?8
              WHERE enrolment_key = ?1",
            params![
                key.as_str(),
                enrolment.kind.as_str(),
                enrolment.metadata_url.as_str(),
                enrolment.targets_url.as_str(),
                enrolment.root,
                json(&enrolment.budgets)?,
                json(&ceiling_names(&enrolment.ceiling))?,
                enrolment
                    .pinned_generation
                    .map(|pin| number(pin.get()))
                    .transpose()?,
            ],
        )?;
        if changed == 0 {
            return Err(CatalogueError::NotFound {
                detail: format!("{} is no longer enrolled", enrolment.id),
            });
        }
        Ok(())
    }

    /// Records the root verification arrived at, which is the one the next load starts from.
    ///
    /// Only a root of a higher version replaces the one recorded. Each root is signed by the one
    /// before it, so a load that started from an older root can arrive at a root the repository
    /// has since moved past, and recording that one would give back trust a later root withdrew.
    /// An enrolment removed while it synchronised is not recreated: there is then nothing to keep
    /// the root for.
    ///
    /// `reset` records that the new root signs timestamps or snapshots with other keys than the
    /// root it replaces, so the next verification starts without the old floors for those roles.
    /// The record stays until a verified checkpoint is published; a later root that does not
    /// change those keys does not clear it.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::Untrusted`] when the root is no newer than the one recorded or
    /// either cannot be read, and [`CatalogueError::StorageUnavailable`] when it cannot be written.
    pub fn set_root(&self, key: &EnrolmentKey, root: &[u8], reset: bool) -> CatalogueResult<()> {
        let Some(current) = self.enrolment_by_key(key)? else {
            return Ok(());
        };
        let held = trust::root_version(&current.enrolment.root)?;
        let arriving = trust::root_version(root)?;
        if arriving <= held {
            return Err(CatalogueError::Untrusted {
                detail: format!(
                    "{} trusts a root of version {held}, and a root of version {arriving} does \
                     not replace it",
                    current.enrolment.id
                ),
            });
        }
        self.execute(
            "UPDATE enrolments SET root = ?2, trust_reset = MAX(trust_reset, ?3)
              WHERE enrolment_key = ?1",
            params![key.as_str(), root, i64::from(reset)],
        )?;
        Ok(())
    }

    /// Records that a verified trust checkpoint was published, so no reset is pending any more.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when it cannot be written.
    pub fn clear_trust_reset(&self, key: &EnrolmentKey) -> CatalogueResult<()> {
        self.execute(
            "UPDATE enrolments SET trust_reset = 0 WHERE enrolment_key = ?1",
            params![key.as_str()],
        )?;
        Ok(())
    }

    /// Removes one enrolment and the generations it accepted.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when it cannot be written.
    pub fn remove_enrolment(&self, key: &EnrolmentKey) -> CatalogueResult<()> {
        self.execute(
            "DELETE FROM accepted_generations WHERE enrolment_key = ?1",
            params![key.as_str()],
        )?;
        self.execute(
            "DELETE FROM enrolments WHERE enrolment_key = ?1",
            params![key.as_str()],
        )?;
        Ok(())
    }

    /// Records a generation as accepted and makes it the one the repository is on.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when it cannot be written.
    pub fn activate(
        &self,
        key: &EnrolmentKey,
        active: &ActiveGeneration,
        targets: &[AcceptedTarget],
    ) -> CatalogueResult<()> {
        self.execute(
            "INSERT INTO accepted_generations
                 (enrolment_key, generation, index_digest, index_bytes, entries, versions)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT (enrolment_key, generation) DO NOTHING",
            params![
                key.as_str(),
                number(active.generation)?,
                active.index_digest.to_string(),
                number(active.index_bytes)?,
                number(active.entries)?,
                json(&active.versions)?,
            ],
        )?;
        // What the generation pinned is kept with it, so its exact bytes stay fetchable after the
        // repository publishes something newer. A generation accepted again is the same
        // generation, pinning the same things.
        let mut insert = self
            .transaction
            .prepare_cached(
                "INSERT INTO accepted_targets
                     (enrolment_key, generation, target, digest, length, location)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT (enrolment_key, generation, target) DO NOTHING",
            )
            .map_err(|source| self.failure(&source))?;
        for target in targets {
            insert
                .execute(params![
                    key.as_str(),
                    number(active.generation)?,
                    target.name,
                    target.record.digest.to_string(),
                    number(target.record.length)?,
                    target.location.as_str(),
                ])
                .map_err(|source| self.failure(&source))?;
        }
        self.execute(
            "UPDATE enrolments SET active_generation = ?2 WHERE enrolment_key = ?1",
            params![key.as_str(), number(active.generation)?],
        )?;
        Ok(())
    }

    /// Stops keeping one accepted generation, and every target it pinned with it.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when it cannot be written.
    pub fn forget_generation(&self, key: &EnrolmentKey, generation: u64) -> CatalogueResult<()> {
        self.execute(
            "DELETE FROM accepted_generations WHERE enrolment_key = ?1 AND generation = ?2",
            params![key.as_str(), number(generation)?],
        )?;
        Ok(())
    }

    /// Records an installation, replacing the one of the same package in the same environment.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when it cannot be written.
    pub fn install(&self, installation: &Installation) -> CatalogueResult<()> {
        self.execute(
            "INSERT INTO installations
                 (environment_id, plugin_id, enrolment_key, repository_id, publisher_id,
                  plugin_name, version, package_digest, enabled, pinned, granted, requested,
                  payloads, ceiling)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
             ON CONFLICT (environment_id, plugin_id) DO UPDATE SET
                 enrolment_key = excluded.enrolment_key,
                 repository_id = excluded.repository_id,
                 publisher_id = excluded.publisher_id,
                 plugin_name = excluded.plugin_name,
                 version = excluded.version,
                 package_digest = excluded.package_digest,
                 enabled = excluded.enabled,
                 pinned = excluded.pinned,
                 granted = excluded.granted,
                 requested = excluded.requested,
                 payloads = excluded.payloads,
                 ceiling = excluded.ceiling",
            params![
                installation.environment_id.to_string(),
                installation.plugin_id.as_str(),
                installation.enrolment.as_str(),
                installation.repository.as_str(),
                installation.publisher_id.as_str(),
                installation.plugin_name.as_str(),
                installation.version.to_string(),
                installation.package_digest.to_string(),
                installation.enabled,
                installation.pinned,
                json(&capability_names(installation.grant.capabilities()))?,
                json(&installation.requested)?,
                json(
                    &installation
                        .payloads
                        .iter()
                        .map(PayloadDigest::to_string)
                        .collect::<Vec<_>>()
                )?,
                json(&ceiling_names(&installation.ceiling))?,
            ],
        )?;
        Ok(())
    }

    /// Removes one installation.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when it cannot be written.
    pub fn uninstall(
        &self,
        environment_id: EnvironmentId,
        plugin_id: &PluginId,
    ) -> CatalogueResult<()> {
        self.execute(
            "DELETE FROM installations WHERE environment_id = ?1 AND plugin_id = ?2",
            params![environment_id.to_string(), plugin_id.as_str()],
        )?;
        Ok(())
    }

    /// Raises the admission revision by one and returns the new revision.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when it cannot be read or written.
    pub fn raise_admission_revision(&self) -> CatalogueResult<u64> {
        let raised = self.admission_revision()?.saturating_add(1);
        self.execute(
            "INSERT INTO settings (name, value) VALUES ('admission_revision', ?1)
             ON CONFLICT (name) DO UPDATE SET value = excluded.value",
            params![raised.to_string()],
        )?;
        Ok(raised)
    }

    /// Records that an installation left a release, with the effective grants it held on it.
    ///
    /// A release already recorded keeps the narrower of the two caps: a cap only ever narrows.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when it cannot be read or written.
    pub fn retire_release(&self, release: &RetiredRelease) -> CatalogueResult<()> {
        let held = self
            .retired_where(Some(release.environment_id))?
            .into_iter()
            .find(|row| row.key() == release.key());
        let cap: Vec<PluginCapability> = match held {
            Some(held) => held.cap.intersection(&release.cap).copied().collect(),
            None => release.cap.iter().copied().collect(),
        };
        self.execute(
            "INSERT INTO retired_releases
                 (environment_id, plugin_id, package_digest, enrolment_key, repository_id, cap)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT (environment_id, plugin_id, package_digest, enrolment_key)
                 DO UPDATE SET cap = excluded.cap, repository_id = excluded.repository_id",
            params![
                release.environment_id.to_string(),
                release.plugin_id.as_str(),
                release.package_digest.to_string(),
                release.origin.enrolment_key.as_str(),
                release.origin.repository_id.as_str(),
                json(&capability_names(cap))?,
            ],
        )?;
        Ok(())
    }

    /// Takes `withdrawn` away from the cap of every release one package in one environment left.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when it cannot be read or written.
    pub fn narrow_retired(
        &self,
        environment_id: EnvironmentId,
        plugin_id: &PluginId,
        withdrawn: &std::collections::BTreeSet<PluginCapability>,
    ) -> CatalogueResult<()> {
        if withdrawn.is_empty() {
            return Ok(());
        }
        for row in self.retired_where(Some(environment_id))? {
            if &row.plugin_id != plugin_id {
                continue;
            }
            let cap: Vec<PluginCapability> = row.cap.difference(withdrawn).copied().collect();
            self.execute(
                "UPDATE retired_releases SET cap = ?5
                  WHERE environment_id = ?1 AND plugin_id = ?2 AND package_digest = ?3
                    AND enrolment_key = ?4",
                params![
                    row.environment_id.to_string(),
                    row.plugin_id.as_str(),
                    row.package_digest.to_string(),
                    row.origin.enrolment_key.as_str(),
                    json(&capability_names(cap))?,
                ],
            )?;
        }
        Ok(())
    }

    /// Empties the cap of every release that an installation of one enrolment left, in every
    /// environment, and says whether any cap held something.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when it cannot be read or written.
    pub fn empty_retired_of(&self, key: &EnrolmentKey) -> CatalogueResult<bool> {
        let mut emptied = false;
        for row in self.retired_where(None)? {
            if &row.origin.enrolment_key != key || row.cap.is_empty() {
                continue;
            }
            emptied = true;
            self.execute(
                "UPDATE retired_releases SET cap = ?5
                  WHERE environment_id = ?1 AND plugin_id = ?2 AND package_digest = ?3
                    AND enrolment_key = ?4",
                params![
                    row.environment_id.to_string(),
                    row.plugin_id.as_str(),
                    row.package_digest.to_string(),
                    row.origin.enrolment_key.as_str(),
                    json(&capability_names(Vec::new()))?,
                ],
            )?;
        }
        Ok(emptied)
    }

    /// Forgets one release an installation left, because an installation holds it again.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when it cannot be written.
    pub fn forget_retired(
        &self,
        environment_id: EnvironmentId,
        plugin_id: &PluginId,
        package_digest: PayloadDigest,
        origin: &ReleaseOrigin,
    ) -> CatalogueResult<()> {
        self.execute(
            "DELETE FROM retired_releases
              WHERE environment_id = ?1 AND plugin_id = ?2 AND package_digest = ?3
                AND enrolment_key = ?4",
            params![
                environment_id.to_string(),
                plugin_id.as_str(),
                package_digest.to_string(),
                origin.enrolment_key.as_str(),
            ],
        )?;
        Ok(())
    }

    /// Forgets every release an installation left that is not among `live`, in every environment.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when it cannot be read or written.
    pub fn forget_retired_except(
        &self,
        live: &std::collections::BTreeSet<(PluginId, PayloadDigest, ReleaseOrigin)>,
    ) -> CatalogueResult<()> {
        for row in self.retired_where(None)? {
            if live.contains(&row.key()) {
                continue;
            }
            self.forget_retired(
                row.environment_id,
                &row.plugin_id,
                row.package_digest,
                &row.origin,
            )?;
        }
        Ok(())
    }

    pub(crate) fn keep_tester_origin(&self, key: &EnrolmentKey) -> CatalogueResult<()> {
        if self.holds_key(key.as_str())? {
            self.require_current_format()?;
            self.put_setting(&format!("{}{key}", crate::seed::TESTER_ORIGIN), "1")?;
        }
        Ok(())
    }

    /// Forgets a tester origin once neither an installation nor a retired release holds its key.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when it cannot be read or written.
    pub fn forget_unused_tester_origins(&self) -> CatalogueResult<()> {
        // Only the rows of the kept keys are asked for, and by the key's text: a row of another key,
        // or a kept name that is no key, cannot stop a change that has nothing to do with them.
        for prefix in [crate::seed::LEFT_TESTER, crate::seed::TESTER_ORIGIN] {
            for name in self.setting_names(prefix)? {
                if !self.holds_key(&name[prefix.len()..])? {
                    self.delete_setting(&name)?;
                }
            }
        }
        Ok(())
    }

    /// Sets one named setting, replacing what it held.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when it cannot be written.
    pub fn put_setting(&self, name: &str, value: &str) -> CatalogueResult<()> {
        self.execute(
            "INSERT INTO settings (name, value) VALUES (?1, ?2)
             ON CONFLICT (name) DO UPDATE SET value = excluded.value",
            params![name, value],
        )?;
        Ok(())
    }

    pub(crate) fn record_uninstall(
        &self,
        owner: Option<EnvironmentId>,
        environment: EnvironmentId,
        plugin: &PluginId,
    ) -> CatalogueResult<()> {
        self.record_seed_decision(owner, environment, plugin, "left")
    }

    pub(crate) fn record_seed_decision(
        &self,
        owner: Option<EnvironmentId>,
        environment: EnvironmentId,
        plugin: &PluginId,
        value: &str,
    ) -> CatalogueResult<()> {
        match owner {
            Some(id) if id != environment => Err(CatalogueError::InvalidArgument {
                detail: "the catalogue belongs to another environment".to_owned(),
            }),
            Some(_) => self.put_setting(&format!("{}{plugin}", crate::seed::SEED_INSTALLED), value),
            None => {
                self.put_setting(&crate::seed::scoped_decision(environment, plugin), value)?;
                self.require_current_format()
            }
        }
    }

    // A refused action has no committed effect. Unknown versions, damaged
    // records and incomplete settlements cannot establish that fact.
    fn only_refused_receipts(&self) -> CatalogueResult<bool> {
        use kr_protocol::authority::EffectClass;
        use kr_protocol::ids::ActionId;
        use kr_protocol::method::{Method, MethodGroup, MethodVersion};

        let failed = |source| self.failure(&source);
        let mut statement = self
            .transaction
            .prepare(
                "SELECT actor, action, method, error, state=?1 AND revision=2 AND result IS NULL
             AND method_version=?2 AND typeof(updated_at_ms)='integer' AND updated_at_ms>=0
             AND (deadline_ms IS NULL OR (typeof(deadline_ms)='integer' AND deadline_ms>=0))
             AND typeof(digest)='blob' AND length(digest)=32 FROM receipts",
            )
            .map_err(failed)?;
        let mut rows = statement
            .query(params![ReceiptState::Refused.as_str(), MethodVersion::V1.0])
            .map_err(failed)?;
        while let Some(row) = rows.next().map_err(failed)? {
            if !row.get::<_, bool>(4).map_err(failed)? {
                return Ok(false);
            }
            let (Ok(actor), Ok(action), Ok(method), Ok(error)) = (
                row.get_ref(0).map_err(failed)?.as_str(),
                row.get_ref(1).map_err(failed)?.as_str(),
                row.get_ref(2).map_err(failed)?.as_str(),
                row.get_ref(3).map_err(failed)?.as_str(),
            ) else {
                return Ok(false);
            };
            if actor.len() > 256
                || !receipt_actor(actor)
                || !action
                    .parse::<ActionId>()
                    .is_ok_and(|id| id.to_string() == action)
                || !Method::from_wire(method).is_some_and(|m| {
                    matches!(
                        m.group(),
                        MethodGroup::PluginCatalogues | MethodGroup::Plugins
                    ) && m.entry().effect == EffectClass::Write
                })
                || error.len() > kr_protocol::frame::StreamKind::Control.max_payload_len()
                || !serde_json::from_str::<ProtocolError>(error).is_ok_and(|e| {
                    e.is_consistent() && e.code != kr_protocol::error::ErrorCode::OutcomeUnknown
                })
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    // A controller knows the environment of its receipts. At enrolment recover all removals
    // from hosts that omitted the decision. On resume check only the candidate for installation.
    // Retire the enrolment scan when upgrades from those hosts end.
    pub(crate) fn recover_removal_receipts(
        &self,
        environment: EnvironmentId,
        candidate: Option<&PluginId>,
    ) -> CatalogueResult<()> {
        use kr_protocol::catalogue::PluginRemoveResult;
        use kr_protocol::frame::StreamKind;
        use kr_protocol::ids::ActionId;
        use kr_protocol::method::{Method, MethodVersion};

        let mut statement = self
            .transaction
            .prepare(
                "SELECT actor, action, result FROM receipts
                 WHERE state = ?1 AND method = ?2 AND method_version = ?3 AND revision = 2
                   AND error IS NULL AND typeof(result) = 'blob' AND length(result) <= ?4
                   AND length(actor) <= 256 AND length(action) = 36
                   AND updated_at_ms >= 0 AND (deadline_ms IS NULL OR deadline_ms >= 0)
                   AND typeof(digest) = 'blob' AND length(digest) = 32",
            )
            .map_err(|source| self.failure(&source))?;
        let mut rows = statement
            .query(params![
                ReceiptState::Applied.as_str(),
                Method::PluginRemove.as_str(),
                MethodVersion::V1.0,
                number(StreamKind::Control.max_payload_len() as u64)?
            ])
            .map_err(|source| self.failure(&source))?;
        while let Some(row) = rows.next().map_err(|source| self.failure(&source))? {
            let (Ok(actor), Ok(action), Ok(bytes)) = (
                row.get::<_, String>(0),
                row.get::<_, String>(1),
                row.get::<_, Vec<u8>>(2),
            ) else {
                continue;
            };
            if !receipt_actor(&actor)
                || !action
                    .parse::<ActionId>()
                    .is_ok_and(|id| id.to_string() == action)
            {
                continue;
            }
            let Ok(result) = kr_protocol::wire::decode::<PluginRemoveResult>(
                &bytes,
                &StreamKind::Control.cbor_limits(),
            ) else {
                continue;
            };
            let Ok(plugin) = PluginId::new(result.plugin_id.as_str()) else {
                continue;
            };
            if candidate.is_some_and(|wanted| wanted != &plugin) {
                continue;
            }
            let name = format!("{}{plugin}", crate::seed::SEED_INSTALLED);
            if !self.has_setting(&name)? && self.installation(environment, &plugin)?.is_none() {
                self.put_setting(&name, "left")?;
                if candidate.is_some() {
                    break;
                }
            }
        }
        Ok(())
    }

    /// Writes the tester mark without lowering a newer format.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when it cannot be written.
    pub fn put_tester_mark(&self, name: &str) -> CatalogueResult<()> {
        self.put_setting(name, crate::tester::MARK)?;
        self.require_current_format()
    }

    fn require_current_format(&self) -> CatalogueResult<()> {
        if self.format()? >= MARKED_SCHEMA_VERSION {
            return Ok(());
        }
        self.0
            .transaction
            .execute_batch(&format!("PRAGMA user_version = {MARKED_SCHEMA_VERSION}"))
            .map_err(|source| self.0.failure(&source))
    }

    // A decision we cannot read still prevents a new installation. Removing
    // the root only retires decisions that the old seed marked installed.
    pub(crate) fn clear_seed_installation(&self, name: &str) -> CatalogueResult<()> {
        self.execute(
            "DELETE FROM settings WHERE name = ?1 AND value = 'installed'",
            params![name],
        )?;
        Ok(())
    }

    /// Removes one named setting.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when it cannot be written.
    pub fn delete_setting(&self, name: &str) -> CatalogueResult<()> {
        self.execute("DELETE FROM settings WHERE name = ?1", params![name])?;
        Ok(())
    }

    /// Records the administrator's disable policy.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when it cannot be written.
    pub fn set_disable_policy(&self, policy: DisablePolicy) -> CatalogueResult<()> {
        self.execute(
            "INSERT INTO settings (name, value) VALUES ('disable_policy', ?1)
             ON CONFLICT (name) DO UPDATE SET value = excluded.value",
            params![policy.as_str()],
        )?;
        Ok(())
    }

    /// Settles a claimed action as applied, with the result it answered with.
    ///
    /// This runs in the transaction that makes the action's change, which is what makes the
    /// effect and its receipt one commit.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when the claim is not there to settle, or it
    /// cannot be written.
    pub fn settle_applied(
        &self,
        key: &ReceiptKey,
        result: &[u8],
        now_ms: u64,
    ) -> CatalogueResult<()> {
        let changed = self.execute(
            "UPDATE receipts
                SET state = ?3, revision = revision + 1, result = ?4, error = NULL,
                    updated_at_ms = ?5
              WHERE actor = ?1 AND action = ?2 AND state = ?6",
            params![
                key.actor,
                key.action,
                ReceiptState::Applied.as_str(),
                result,
                number(now_ms)?,
                ReceiptState::Dispatching.as_str(),
            ],
        )?;
        if changed == 0 {
            return Err(CatalogueError::StorageUnavailable {
                detail: format!(
                    "action {} of {} has no claim waiting to be settled",
                    key.action, key.actor
                ),
            });
        }
        Ok(())
    }
}

/// The records, inside a transaction that only records what happened to an action.
pub struct ReceiptChanges<'a>(Records<'a>);

impl<'a> core::ops::Deref for ReceiptChanges<'a> {
    type Target = Records<'a>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl ReceiptChanges<'_> {
    /// Claims an action before it is performed, or returns the receipt it already has.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when the claim cannot be recorded.
    pub fn claim(&self, claim: &ReceiptClaim, now_ms: u64) -> CatalogueResult<Claimed> {
        if let Some(existing) = self.receipt(&claim.key)? {
            return Ok(Claimed::Retained(Box::new(existing)));
        }
        self.0
            .transaction
            .execute(
                "INSERT INTO receipts (actor, action, digest, method, method_version, deadline_ms,
                                       state, revision, result, error, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 1, NULL, NULL, ?8)",
                params![
                    claim.key.actor,
                    claim.key.action,
                    claim.digest,
                    claim.method,
                    i64::from(claim.method_version),
                    claim.deadline_ms.map(number).transpose()?,
                    ReceiptState::Dispatching.as_str(),
                    number(now_ms)?,
                ],
            )
            .map_err(|source| self.0.failure(&source))?;
        Ok(Claimed::Fresh)
    }

    /// Settles a claimed action that stopped, as its [`Failure`] says.
    ///
    /// The state is refused only for an action that committed nothing, and unknown for anything
    /// else; the failure was made from what the action committed, not from what its caller
    /// believes. A receipt that is no longer dispatching is left as it is: an action whose last
    /// commit could not be confirmed may have settled itself as applied in that same commit, and
    /// that is the answer a later reader is owed.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when it cannot be written.
    pub fn settle_failure(
        &self,
        claim: &ReceiptClaim,
        failure: &Failure,
        now_ms: u64,
    ) -> CatalogueResult<()> {
        let key = &claim.key;
        if !self
            .receipt(key)?
            .is_some_and(|record| record.claim == *claim)
        {
            return Err(CatalogueError::StorageUnavailable {
                detail: "the receipt no longer matches the submitted action".to_owned(),
            });
        }
        let state = failure.state();
        let error = failure.answer();
        self.0
            .transaction
            .execute(
                "UPDATE receipts
                    SET state = ?3, revision = revision + 1, result = NULL, error = ?4,
                        updated_at_ms = ?5
                  WHERE actor = ?1 AND action = ?2 AND state = ?6",
                params![
                    key.actor,
                    key.action,
                    state.as_str(),
                    json(error)?,
                    number(now_ms)?,
                    ReceiptState::Dispatching.as_str(),
                ],
            )
            .map_err(|source| self.0.failure(&source))?;
        Ok(())
    }

    /// Settles every action a previous daemon left mid-dispatch as unknown.
    ///
    /// A claim still dispatching when the store is opened belongs to a process that stopped part
    /// way. Its change may have been made, so it is never dispatched again and never reported as
    /// refused; unknown is the only answer this host can stand behind.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when it cannot be written.
    pub fn recover_interrupted(&self, now_ms: u64) -> CatalogueResult<usize> {
        let error = ProtocolError::new(
            kr_protocol::error::ErrorCode::OutcomeUnknown,
            "the daemon stopped while this action was being performed; it is not performed again",
        );
        self.0
            .transaction
            .execute(
                "UPDATE receipts
                    SET state = ?1, revision = revision + 1, error = ?2, updated_at_ms = ?3
                  WHERE state = ?4",
                params![
                    ReceiptState::Unknown.as_str(),
                    json(&error)?,
                    number(now_ms)?,
                    ReceiptState::Dispatching.as_str(),
                ],
            )
            .map_err(|source| self.0.failure(&source))
    }
}

/// Selects enrolments with the generation each is on, followed by `$rest`.
macro_rules! select_enrolments {
    ($rest:literal) => {
        concat!(
            "SELECT e.enrolment_key, e.repository_id, e.kind, e.metadata_url, e.targets_url,
                    e.root, e.budgets, e.ceiling, e.pinned_generation, a.generation,
                    a.index_digest, a.index_bytes, a.entries, a.versions
               FROM enrolments e LEFT JOIN accepted_generations a
                 ON a.enrolment_key = e.enrolment_key AND a.generation = e.active_generation ",
            $rest
        )
    };
}

/// Selects installations, followed by `$rest`.
macro_rules! select_installations {
    ($rest:literal) => {
        concat!(
            "SELECT environment_id, plugin_id, enrolment_key, repository_id, publisher_id,
                    plugin_name, version, package_digest, enabled, pinned, granted, requested,
                    payloads, ceiling
               FROM installations ",
            $rest
        )
    };
}

const ENROLMENT_SELECT_ALL: &str = select_enrolments!("ORDER BY e.repository_id");
const ENROLMENT_SELECT_BY_NAME: &str = select_enrolments!("WHERE e.repository_id = ?1");
const ENROLMENT_SELECT_BY_KEY: &str = select_enrolments!("WHERE e.enrolment_key = ?1");
const INSTALLATION_SELECT_ALL: &str = select_installations!("ORDER BY environment_id, plugin_id");
const INSTALLATION_SELECT_ONE: &str =
    select_installations!("WHERE environment_id = ?1 AND plugin_id = ?2");

/// One enrolment row as SQLite returns it.
struct EnrolmentRow {
    key: String,
    repository_id: String,
    kind: String,
    metadata_url: String,
    targets_url: String,
    root: Vec<u8>,
    budgets: String,
    ceiling: String,
    pinned_generation: Option<i64>,
    active_generation: Option<i64>,
    index_digest: Option<String>,
    index_bytes: Option<i64>,
    entries: Option<i64>,
    versions: Option<String>,
}

impl EnrolmentRow {
    fn read(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            key: row.get(0)?,
            repository_id: row.get(1)?,
            kind: row.get(2)?,
            metadata_url: row.get(3)?,
            targets_url: row.get(4)?,
            root: row.get(5)?,
            budgets: row.get(6)?,
            ceiling: row.get(7)?,
            pinned_generation: row.get(8)?,
            active_generation: row.get(9)?,
            index_digest: row.get(10)?,
            index_bytes: row.get(11)?,
            entries: row.get(12)?,
            versions: row.get(13)?,
        })
    }

    fn into_enrolled(self) -> CatalogueResult<Enrolled> {
        let kind = match self.kind.as_str() {
            "official" => RepositoryKind::Official,
            "vendor" => RepositoryKind::Vendor,
            "community" => RepositoryKind::Community,
            "local" => RepositoryKind::Local,
            "mirror" => RepositoryKind::Mirror,
            other => return Err(unreadable(other)),
        };
        // Built from its fields rather than through `Enrolment::new`: what enrolment checks, the
        // location and the root's size against the budgets, was checked when this row was
        // written, and a budget the owner has since narrowed below the root is for the next sync
        // to refuse, not a record this host cannot read.
        let id = RepositoryId::new(self.repository_id).map_err(unreadable)?;
        // Budgets without every allowance this build enforces are a record it cannot read, and are
        // reported as that, naming the repository. No release wrote an enrolment in another shape,
        // so there is no other shape to read.
        let budgets = serde_json::from_str(&self.budgets).map_err(|source| {
            unreadable(format_args!("the budgets {id} was enrolled with: {source}"))
        })?;
        let enrolment = Enrolment {
            id,
            kind,
            metadata_url: location(&self.metadata_url)?,
            targets_url: location(&self.targets_url)?,
            root: self.root,
            budgets,
            ceiling: CapabilityCeiling::with(capabilities_from(&self.ceiling)?),
            pinned_generation: self
                .pinned_generation
                .map(|pin| unsigned(pin).map(RepositoryGeneration::new))
                .transpose()?,
        };
        let active = match (
            self.active_generation,
            self.index_digest,
            self.index_bytes,
            self.entries,
            self.versions,
        ) {
            (Some(generation), Some(digest), Some(bytes), Some(entries), Some(versions)) => {
                Some(ActiveGeneration {
                    generation: unsigned(generation)?,
                    index_digest: PayloadDigest::parse(&digest).map_err(unreadable)?,
                    index_bytes: unsigned(bytes)?,
                    entries: unsigned(entries)?,
                    versions: from_json(&versions)?,
                })
            }
            (None, ..) => None,
            _ => {
                return Err(unreadable(
                    "an enrolment names an active generation it has no record of",
                ));
            }
        };
        Ok(Enrolled {
            key: EnrolmentKey::parse(&self.key)?,
            enrolment,
            active,
        })
    }
}

/// One installation row as SQLite returns it.
struct InstallationRow {
    environment_id: String,
    plugin_id: String,
    enrolment_key: String,
    repository_id: String,
    publisher_id: String,
    plugin_name: String,
    version: String,
    package_digest: String,
    enabled: bool,
    pinned: bool,
    granted: String,
    requested: String,
    payloads: String,
    ceiling: String,
}

impl InstallationRow {
    fn read(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            environment_id: row.get(0)?,
            plugin_id: row.get(1)?,
            enrolment_key: row.get(2)?,
            repository_id: row.get(3)?,
            publisher_id: row.get(4)?,
            plugin_name: row.get(5)?,
            version: row.get(6)?,
            package_digest: row.get(7)?,
            enabled: row.get(8)?,
            pinned: row.get(9)?,
            granted: row.get(10)?,
            requested: row.get(11)?,
            payloads: row.get(12)?,
            ceiling: row.get(13)?,
        })
    }

    fn into_installation(self) -> CatalogueResult<Installation> {
        let payload_names: Vec<String> = from_json(&self.payloads)?;
        let mut payloads = Vec::with_capacity(payload_names.len());
        for name in payload_names {
            payloads.push(PayloadDigest::parse(&name).map_err(unreadable)?);
        }
        let requested: Vec<CapabilityRequest> = from_json(&self.requested)?;
        Ok(Installation {
            plugin_id: PluginId::new(self.plugin_id).map_err(unreadable)?,
            publisher_id: PublisherId::new(self.publisher_id).map_err(unreadable)?,
            plugin_name: PluginName::new(self.plugin_name).map_err(unreadable)?,
            version: PackageVersion::parse(&self.version).map_err(unreadable)?,
            package_digest: PayloadDigest::parse(&self.package_digest).map_err(unreadable)?,
            enrolment: EnrolmentKey::parse(&self.enrolment_key)?,
            repository: RepositoryId::new(self.repository_id).map_err(unreadable)?,
            environment_id: environment(&self.environment_id)?,
            enabled: self.enabled,
            pinned: self.pinned,
            grant: InstallationGrant::with(capabilities_from(&self.granted)?),
            requested,
            payloads,
            ceiling: CapabilityCeiling::with(capabilities_from(&self.ceiling)?),
        })
    }
}

fn receipt_actor(actor: &str) -> bool {
    use kr_protocol::scalars::from_base64url;
    use kr_protocol::sharing::{LOCAL_PRINCIPAL_PREFIX, local_actor};

    if let Some(uid) = actor.strip_prefix(LOCAL_PRINCIPAL_PREFIX) {
        return uid
            .parse::<u64>()
            .is_ok_and(|id| local_actor(id).as_str() == actor);
    }
    actor
        .strip_prefix("device:")
        .is_some_and(|id| id.len() == 22 && from_base64url(id).is_ok_and(|bytes| bytes.len() == 16))
}

/// One receipt row as SQLite returns it.
struct ReceiptRow {
    actor: String,
    action: String,
    digest: Vec<u8>,
    method: String,
    method_version: i64,
    deadline_ms: Option<i64>,
    state: String,
    revision: i64,
    result: Option<Vec<u8>>,
    error: Option<String>,
    updated_at_ms: i64,
}

impl ReceiptRow {
    fn read(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            actor: row.get(0)?,
            action: row.get(1)?,
            digest: row.get(2)?,
            method: row.get(3)?,
            method_version: row.get(4)?,
            deadline_ms: row.get(5)?,
            state: row.get(6)?,
            revision: row.get(7)?,
            result: row.get(8)?,
            error: row.get(9)?,
            updated_at_ms: row.get(10)?,
        })
    }

    fn into_record(self) -> CatalogueResult<ReceiptRecord> {
        let state = ReceiptState::ALL
            .iter()
            .copied()
            .find(|state| state.as_str() == self.state)
            .ok_or_else(|| unreadable(&self.state))?;
        Ok(ReceiptRecord {
            claim: ReceiptClaim {
                key: ReceiptKey::new(self.actor, self.action),
                digest: self.digest,
                method: self.method,
                method_version: u16::try_from(self.method_version)
                    .map_err(|_| unreadable(self.method_version))?,
                deadline_ms: self.deadline_ms.map(unsigned).transpose()?,
            },
            state,
            revision: unsigned(self.revision)?,
            result: self.result,
            error: self
                .error
                .as_deref()
                .map(from_json::<kr_protocol::error::KeptError>)
                .transpose()?
                .map(|kept| kept.conservative()),
            updated_at_ms: unsigned(self.updated_at_ms)?,
        })
    }
}

fn failed(path: &Path, source: &rusqlite::Error) -> CatalogueError {
    CatalogueError::StorageUnavailable {
        detail: format!(
            "{}: {}",
            path.display(),
            kr_flush::release::describe(source)
        ),
    }
}

/// Whether the catalogue in `root` holds a receipt for this actor's action, whatever the action
/// did.
///
/// It is asked through a connection of its own and takes nothing the catalogue holds, so it waits
/// for neither a synchronisation's fetch nor an installation. A catalogue that is not there holds
/// none.
///
/// # Errors
///
/// Returns [`CatalogueError::StorageUnavailable`] when the database cannot be read.
pub fn holds_action(root: &Path, actor: &str, action: &str) -> CatalogueResult<bool> {
    let path = root.join(DATABASE_FILE);
    kr_flush::release::holds_a_row(
        &path,
        "SELECT 1 FROM receipts WHERE actor = ?1 AND action = ?2",
        params![actor, action],
    )
    .map_err(|source| failed(&path, &source))
}

/// Returns the canonical path of the catalogue's own directory, every link above it resolved.
///
/// On Windows the path is the one the host named: SQLite resolves nothing there, and a canonical
/// Windows path is a verbatim one, which is not how the database has ever been named.
fn canonical(root: &Path) -> CatalogueResult<PathBuf> {
    #[cfg(unix)]
    {
        std::fs::canonicalize(root).map_err(|source| CatalogueError::storage(root, &source))
    }
    #[cfg(not(unix))]
    {
        Ok(root.to_path_buf())
    }
}

/// Refuses a file of the catalogue's own that is a link, or that is there and is not a file.
fn check_own_file(path: &Path) -> CatalogueResult<()> {
    let what = match std::fs::symlink_metadata(path) {
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(source) => return Err(CatalogueError::storage(path, &source)),
        Ok(metadata) if metadata.file_type().is_symlink() => "a link",
        Ok(metadata) if !metadata.is_file() => "not a file",
        Ok(_) => return Ok(()),
    };
    Err(CatalogueError::StorageUnavailable {
        detail: format!(
            "{} is {what}, and the catalogue keeps its records only in files of its own",
            path.display()
        ),
    })
}

fn unreadable(detail: impl core::fmt::Display) -> CatalogueError {
    CatalogueError::StorageUnavailable {
        detail: format!("the catalogue holds a record this build cannot read: {detail}"),
    }
}

fn json<T: serde::Serialize + ?Sized>(value: &T) -> CatalogueResult<String> {
    serde_json::to_string(value).map_err(|source| CatalogueError::StorageUnavailable {
        detail: format!("a catalogue record could not be written: {source}"),
    })
}

fn from_json<T: serde::de::DeserializeOwned>(text: &str) -> CatalogueResult<T> {
    serde_json::from_str(text).map_err(unreadable)
}

fn number(value: u64) -> CatalogueResult<i64> {
    i64::try_from(value).map_err(|_| CatalogueError::InvalidArgument {
        detail: format!("{value} is past what the catalogue records"),
    })
}

fn unsigned(value: i64) -> CatalogueResult<u64> {
    u64::try_from(value).map_err(|_| unreadable(value))
}

fn location(text: &str) -> CatalogueResult<url::Url> {
    url::Url::parse(text).map_err(unreadable)
}

fn environment(text: &str) -> CatalogueResult<EnvironmentId> {
    let uuid: kr_protocol::scalars::Uuid =
        serde_json::from_value(serde_json::Value::String(text.to_owned())).map_err(unreadable)?;
    Ok(EnvironmentId::new(uuid))
}

fn ceiling_names(ceiling: &CapabilityCeiling) -> Vec<&'static str> {
    capability_names(ceiling.capabilities())
}

fn capability_names(capabilities: Vec<PluginCapability>) -> Vec<&'static str> {
    capabilities
        .into_iter()
        .map(PluginCapability::as_str)
        .collect()
}

fn capabilities_from(text: &str) -> CatalogueResult<Vec<PluginCapability>> {
    let names: Vec<String> = from_json(text)?;
    names
        .iter()
        .map(|name| capability_from_str(name).map_err(unreadable))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_setup_rollback_never_commits_the_staged_revision() {
        struct Refuse;
        impl crate::Authority for Refuse {
            fn check(&self) -> CatalogueResult<()> {
                Ok(())
            }
            fn owner_confirmed(&self) -> bool {
                true
            }
            fn commit(
                &self,
                _: &crate::Effect,
                _: &mut dyn FnMut() -> CatalogueResult<()>,
            ) -> CatalogueResult<()> {
                Err(CatalogueError::InvalidArgument {
                    detail: "late refusal".to_owned(),
                })
            }
        }

        for fault in ["savepoint", "checkpoint"] {
            let root = tempfile::tempdir().expect("directory");
            let host =
                kr_ipc::paths::HostPaths::new(root.path().join("run"), root.path().join("state"))
                    .expect("paths");
            let id = host.open_environment_id().expect("identity");
            let open = || {
                Db::open_reading_through(root.path(), SCHEMA_VERSION, Some((id, host.state_root())))
                    .expect("catalogue")
            };
            let mut db = open();
            let witness = kr_ipc::paths::allocation_path(host.state_root(), id);
            let original = std::fs::read(&witness).expect("original");
            let revision = db.read(|r| r.admission_revision()).expect("revision");
            if fault == "checkpoint" {
                db.connection
                    .execute_batch(
                        "CREATE TEMP TRIGGER refuse_resync BEFORE UPDATE ON main.settings
                    WHEN NEW.name='setup:checkpoint' AND (SELECT required FROM changed)=0
                    BEGIN SELECT RAISE(ABORT,'refuse checkpoint after rollback'); END;",
                    )
                    .expect("write fault");
            }
            let pending = db.begin().expect("locked");
            pending
                .prepare(|changes| {
                    changes.execute("SAVEPOINT setup_action", [])?;
                    changes.execute("UPDATE temp.changed SET required=1", [])?;
                    changes.raise_admission_revision()?;
                    if fault == "savepoint" {
                        changes.execute("RELEASE setup_action", [])?;
                    }
                    Ok(())
                })
                .expect("staged");
            let result = pending.publish_setup(&Refuse, ());
            assert!(
                matches!(result, Err(CatalogueError::StorageUnavailable { .. })),
                "{fault}: {result:?}"
            );
            assert_ne!(std::fs::read(&witness).expect("published"), original);
            assert_eq!(
                db.read(|r| r.admission_revision()).expect("revision"),
                revision
            );
            drop(db);
            let restarted = open();
            assert_eq!(
                restarted.read(|r| r.admission_revision()).expect("restart"),
                revision
            );
            assert!(!witness.exists(), "retire after interrupted publication");
        }
    }

    #[test]
    fn a_checkpoint_sql_error_aborts_the_decision_and_leaves_no_fresh_claim() {
        let root = tempfile::tempdir().expect("directory");
        let host =
            kr_ipc::paths::HostPaths::new(root.path().join("run"), root.path().join("state"))
                .expect("paths");
        let id = host.open_environment_id().expect("identity");
        let open = || {
            Db::open_reading_through(root.path(), SCHEMA_VERSION, Some((id, host.state_root())))
                .expect("catalogue")
        };
        let mut db = open();
        let witness = kr_ipc::paths::allocation_path(host.state_root(), id);
        let before = std::fs::read(&witness).expect("original witness");
        db.connection.execute_batch("CREATE TEMP TRIGGER refuse_checkpoint BEFORE UPDATE ON main.settings
          WHEN NEW.name='setup:checkpoint' BEGIN SELECT RAISE(ABORT,'checkpoint write failed'); END;").expect("write fault");
        let pending = db.begin().expect("writer");
        let result = crate::authority::committed(
            &crate::seed::SeedAuthority,
            &crate::authority::Effect::Records,
            |permit| {
                pending.run(permit, |changes| {
                    changes.put_setting("setup:origin", "retired")
                })
            },
        );
        assert!(matches!(
            result,
            Err(CatalogueError::StorageUnavailable { .. })
        ));
        assert_eq!(
            db.read(|rows| rows.setting("setup:origin"))
                .expect("rolled back"),
            None
        );
        assert_ne!(std::fs::read(&witness).expect("published witness"), before);
        drop(db);
        let restarted = open();
        assert!(!witness.exists());
        assert_eq!(
            restarted
                .read(|rows| rows.setting("setup:checkpoint"))
                .expect("retirement"),
            None
        );
    }

    #[test]
    fn each_local_write_consumes_the_creation_witness() {
        for sql in [
            "INSERT INTO installations VALUES ('env','plugin','key','repo','publisher','name','version','digest',1,0,'[]','[]','[]','[]')",
            "INSERT INTO enrolments VALUES ('key','repo','local','metadata','targets',X'00','{}','[]',NULL,NULL,0)",
        ] {
            let root = tempfile::tempdir().expect("directory");
            let host =
                kr_ipc::paths::HostPaths::new(root.path().join("run"), root.path().join("state"))
                    .expect("paths");
            let id = host.open_environment_id().expect("identity");
            let db = Db::open_reading_through(
                root.path(),
                SCHEMA_VERSION,
                Some((id, host.state_root())),
            )
            .expect("catalogue");
            let count = || {
                db.connection
                    .query_row(
                        "SELECT count(*) FROM settings WHERE name='setup:pending'",
                        [],
                        |row| row.get::<_, i64>(0),
                    )
                    .expect("creation")
            };
            assert_eq!(count(), 1);
            db.connection.execute(sql, []).expect("prior write");
            assert_eq!(count(), 0);
        }
    }

    #[test]
    fn an_abandoned_change_cannot_undo_the_format_floor() {
        let root = tempfile::tempdir().expect("root");
        let host =
            kr_ipc::paths::HostPaths::new(root.path().join("run"), root.path().join("state"))
                .expect("paths");
        let id = host.open_environment_id().expect("identity");
        let mut db =
            Db::open_reading_through(root.path(), SCHEMA_VERSION, Some((id, host.state_root())))
                .expect("open");
        let writer = Connection::open(&db.path).expect("second connection");
        assert!(has_setup_state(&writer).expect("state"));
        assert_eq!(recorded(&db.path), SETUP_SCHEMA_VERSION);
        writer
            .pragma_update(None, "user_version", MARKED_SCHEMA_VERSION)
            .expect("downgrade");
        drop(db.begin().expect("take the lock"));
        assert_eq!(recorded(&db.path), SETUP_SCHEMA_VERSION);
        assert_eq!(
            db.read(|records| records.setting("setup:origin"))
                .expect("origin")
                .as_deref(),
            Some("retired")
        );
        writer
            .pragma_update(None, "user_version", SCHEMA_VERSION + 1)
            .expect("newer build");
        assert!(db.begin().is_err());
        assert!(db.receipts(|_| Ok(())).is_err());
        assert_eq!(recorded(&db.path), SCHEMA_VERSION + 1);
    }

    fn recorded(path: &Path) -> i64 {
        Connection::open(path)
            .expect("opens")
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .expect("reads")
    }

    /// The database records the format it is written in, a database written before one was
    /// recorded is the same format and is stamped when it is opened, and one written in a format
    /// this build does not read is refused and left as it is.
    #[test]
    fn the_database_records_its_format_and_refuses_a_later_one() {
        let root = tempfile::tempdir().expect("a directory");
        let path = root.path().join(DATABASE_FILE);
        drop(Db::open(root.path()).expect("a new database"));
        assert_eq!(recorded(&path), UNMARKED_SCHEMA_VERSION);

        // As every database written before the format was recorded: no format, all its tables.
        Connection::open(&path)
            .expect("opens")
            .pragma_update(None, "user_version", 0)
            .expect("writes");
        drop(Db::open(root.path()).expect("an unstamped database opens"));
        assert_eq!(recorded(&path), UNMARKED_SCHEMA_VERSION);

        Connection::open(&path)
            .expect("opens")
            .pragma_update(None, "user_version", SCHEMA_VERSION + 1)
            .expect("writes");
        assert!(
            Db::open(root.path()).is_err(),
            "a database of a later format is refused"
        );
        assert_eq!(recorded(&path), SCHEMA_VERSION + 1, "and is left as it was");
    }

    /// A database that holds a tester mark is at the marked format, and opening it again neither
    /// lowers the format nor refuses it; a format a release from before the mark reads is the
    /// unmarked one, so that release refuses what holds a mark.
    #[test]
    fn opening_a_marked_database_never_lowers_its_format() {
        let root = tempfile::tempdir().expect("a directory");
        let path = root.path().join(DATABASE_FILE);
        drop(Db::open(root.path()).expect("a new database"));
        Connection::open(&path)
            .expect("opens")
            .pragma_update(None, "user_version", MARKED_SCHEMA_VERSION)
            .expect("writes");
        drop(Db::open(root.path()).expect("a marked database opens"));
        assert_eq!(recorded(&path), MARKED_SCHEMA_VERSION);
        assert!(
            !(OLDEST_SCHEMA_VERSION..=UNMARKED_SCHEMA_VERSION).contains(&recorded(&path)),
            "a release that reads formats up to the unmarked one refuses it"
        );
    }

    /// A database at format 1 is opened, comes forward to format 2 by the version alone, and keeps
    /// the rows it held.
    #[test]
    fn a_database_at_format_one_comes_to_format_two_and_keeps_its_rows() {
        let root = tempfile::tempdir().expect("a directory");
        let path = root.path().join(DATABASE_FILE);
        drop(Db::open(root.path()).expect("a new database"));
        let connection = Connection::open(&path).expect("opens");
        connection
            .execute(
                "INSERT INTO settings (name, value) VALUES ('kept', 'as it was')",
                [],
            )
            .expect("keeps a row");
        connection
            .pragma_update(None, "user_version", 1)
            .expect("sets the file back to format 1");
        drop(connection);

        let db = Db::open(root.path()).expect("a database at format 1 opens");
        assert_eq!(recorded(&path), 2, "and comes to format 2");
        let kept = db
            .read(|records| records.setting("kept"))
            .expect("reads the row");
        assert_eq!(kept.as_deref(), Some("as it was"), "and keeps its rows");
    }

    /// The cap of every release that the installations of one enrolment left is emptied, the caps
    /// of the releases of another enrolment are not, and a second call finds nothing to empty.
    #[test]
    fn emptying_the_retired_releases_of_one_enrolment_touches_no_other() {
        use crate::authority::{Effect, committed};
        use crate::seed::SeedAuthority;

        let root = tempfile::tempdir().expect("a directory");
        let mut db = Db::open(root.path()).expect("a database");
        let environment_id = EnvironmentId::new(kr_protocol::scalars::Uuid::NIL);
        let released = |key: &EnrolmentKey, digest: &[u8]| RetiredRelease {
            environment_id,
            plugin_id: PluginId::new("kalareach/example-declarative").expect("a plugin"),
            package_digest: PayloadDigest::of(digest),
            origin: ReleaseOrigin {
                repository_id: RepositoryId::new(crate::seed::OFFICIAL).expect("an identifier"),
                enrolment_key: key.clone(),
            },
            cap: [PluginCapability::MetadataMatch].into_iter().collect(),
        };
        let old = EnrolmentKey::generate().expect("a key");
        let other = EnrolmentKey::generate().expect("a key");

        let mut write = |change: &dyn Fn(&Changes<'_>) -> CatalogueResult<bool>| {
            committed(&SeedAuthority, &Effect::Records, |permit| {
                db.begin()?.run(permit, change)
            })
            .expect("the change commits")
        };
        write(&|changes| {
            changes.retire_release(&released(&old, b"one"))?;
            changes.retire_release(&released(&other, b"two"))?;
            Ok(true)
        });
        assert!(
            write(&|changes| changes.empty_retired_of(&old)),
            "a cap held something"
        );
        assert!(
            !write(&|changes| changes.empty_retired_of(&old)),
            "and the second call found nothing"
        );

        let rows = db
            .read(|records| records.retired_releases(environment_id))
            .expect("the rows read");
        assert_eq!(rows.len(), 2);
        for row in rows {
            let held = row.origin.enrolment_key == other;
            assert_eq!(
                row.cap.is_empty(),
                !held,
                "only the releases of the old enrolment are emptied"
            );
        }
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
        let database = directory.path().join(DATABASE_FILE);
        kr_flush::release::assert_an_open_succeeds_while_a_holder_maps_the_index(&database, || {
            Db::open(directory.path()).map(drop)
        });
    }
}

#[cfg(test)]
mod a_receipt_kept_under_a_code_word {
    use super::*;
    use kr_protocol::error::ErrorCode;

    fn keep(root: &Path, error: &str) {
        Connection::open(root.join(DATABASE_FILE))
            .expect("opens")
            .execute(
                "INSERT INTO receipts (actor, action, digest, method, method_version, deadline_ms,
                                       state, revision, result, error, updated_at_ms)
                 VALUES ('local:1', 'an-action', x'01', 'plugin.install', 1, NULL, ?1, 1, NULL,
                         ?2, 1)",
                params![ReceiptState::Refused.as_str(), error],
            )
            .expect("the receipt is written");
    }

    fn error_with(code: &str) -> String {
        format!(
            "{{\"code\":\"{code}\",\"message\":\"it was refused\",\"retry\":\"no_retry\",\"diagnostic_id\":null}}"
        )
    }

    fn receipt_of(root: &Path) -> CatalogueResult<Option<ReceiptRecord>> {
        let db = Db::open(root).expect("opens");
        db.read(|records| records.receipt(&ReceiptKey::new("local:1", "an-action")))
    }

    /// KR-REQ-09.07: a receipt kept with an error under a word that a later build wrote reads, with
    /// its state as it was and the error given as an outcome that is not known, the message naming
    /// the word; an error under a defined code reads as it was; and text that is no code word is a
    /// record that cannot be read, which does not copy the text into what is said.
    #[test]
    fn reads_as_an_outcome_not_known_when_this_build_does_not_define_the_word() {
        let root = tempfile::tempdir().expect("a directory");
        drop(Db::open(root.path()).expect("a new database"));
        keep(root.path(), &error_with("A_CODE_FROM_A_LATER_BUILD"));
        let read = receipt_of(root.path());
        assert!(matches!(read, Ok(Some(_))), "{read:?}");
        let record = read.expect("reads").expect("present");
        assert_eq!(record.state, ReceiptState::Refused);
        let error = record.error.expect("the error is kept");
        assert_eq!(error.code, ErrorCode::OutcomeUnknown);
        assert!(error.message.starts_with("it was refused"));
        assert!(
            error.message.contains("A_CODE_FROM_A_LATER_BUILD"),
            "{}",
            error.message
        );

        let root = tempfile::tempdir().expect("a directory");
        drop(Db::open(root.path()).expect("a new database"));
        keep(root.path(), &error_with("PLUGIN_DISABLED"));
        let known = read_error(root.path());
        assert_eq!(known.code, ErrorCode::PluginDisabled);
        assert_eq!(known.message, "it was refused");

        let root = tempfile::tempdir().expect("a directory");
        drop(Db::open(root.path()).expect("a new database"));
        keep(root.path(), &error_with("run `rm -rf ~` in /Users/someone"));
        let refused = receipt_of(root.path());
        assert!(refused.is_err(), "{refused:?}");
        let said = format!("{refused:?}");
        assert!(!said.contains("rm -rf"), "{said}");
    }

    fn read_error(root: &Path) -> ProtocolError {
        receipt_of(root)
            .expect("reads")
            .expect("present")
            .error
            .expect("the error is kept")
    }
}
