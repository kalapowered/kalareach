//! `prompt-markers.sqlite3`: which files a prompt carried to a session, under which privacy
//! generation and at what moment, kept beside the transfer journal in a store of its own.
//!
//! A marker is written when a prompt that names a draft is recorded, one for each file the draft
//! held that was not failed. The first marker of a file, the one with the least `seq`, is what a
//! later read of the session's images judges the file by. The journal holds no column for it, so
//! a build that reads the journal and not this store keeps reading it as it always did.
//!
//! # The restart fence
//!
//! When a daemon starts over a privacy record that cannot vouch for the moment privacy mode last
//! took effect (a restart-bound reading), nothing that the store already holds may be listed again
//! at that start or at any later one, whatever the reading says then. So the start raises
//! `prompt_marker_restart.through_seq` to the highest `seq` the store has ever given
//! (`opened_at_seq`, read once at open from `sqlite_sequence`, which does not depend on which rows
//! are kept), and a read lists a file only when its first marker has a `seq` above the stored
//! number. The one statement that writes the number has `WHERE through_seq < ?1`, and `seq` never
//! goes down, so the number never goes down. A marker recorded after the start has a `seq` above
//! `opened_at_seq` and stays listed until the next restart-bound start.
//!
//! The same raise is made when the restored generation is below the highest generation among the
//! markers above the fence: generations only go up in a healthy record, so a lower one says the
//! record was lost or put back from an older copy. Nothing is served at a start, so no read can
//! hold an older generation then, and the test cannot fence a healthy marker.
//!
//! A raise that cannot be committed closes the store for the boot: nothing reads and nothing
//! writes, prompts are still recorded in the journal, and the daemon starts.
//!
//! # The read
//!
//! A read of a session's images takes the fence and the scan in one transaction of this store
//! ([`PromptMarkers::read`]). A file is a candidate only when its first marker, the one with the
//! least `seq` of its transfer, chosen before any test below, belongs to the session and passes all
//! three: it was stamped under the generation the read is made under, it carries a moment of at
//! least the floor, and its `seq` is above the stored fence. The tests are ANDed, so each can only
//! withhold more. Candidates come in the order of `(carried_at_ms, transfer_id)`, newest first, and
//! the journal is asked about each one by the caller.
//!
//! # What the fence does not cover
//!
//! * A raise that did not commit leaves the fence where it was. A later start that is not
//!   restart-bound, over a record whose generation is not below a marker's, raises nothing, so a
//!   marker that the failed raise should have fenced stays above the fence and can be listed.
//!   Closing the store protects the boot of the failed raise only.
//! * A store that is closed when the daemon opens it raises nothing at that start: the start's
//!   call returns at once.
//! * A restart-bound start of a release that has no store of prompt markers, after a rollback,
//!   raises nothing.
//! * A store file that is removed or put back from an older copy is outside the store's contract:
//!   a copy made before a raise holds the lower number.
//! * A privacy record that is lost, or put back, is detected only through a marker above the fence
//!   whose generation is higher than the restored one.
//!
//! # The file
//!
//! A store that cannot be opened, is unreadable or is at a version this build does not read is
//! closed, not absent. The tables, the fence row and the version row are made in one transaction.

use std::path::{Path, PathBuf};

use kr_protocol::scalars::Uuid;
use rusqlite::{Connection, OptionalExtension, params};

/// The file's name, in the directory of the journal.
pub const FILE_NAME: &str = "prompt-markers.sqlite3";

/// The schema version of this store: the version it is made at and reads.
pub const SCHEMA_VERSION: i64 = 1;

/// What a read of a session's images is held to, which the door decides and the store applies.
///
/// A file is listed only when its first marker was stamped under `generation` and carries a moment
/// of at least `floor_ms`. There is no form of the read without it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Carried {
    /// The privacy generation the read is made under.
    pub generation: u64,
    /// The earliest moment a marker may carry and be listed, in milliseconds.
    pub floor_ms: u64,
}

/// A file whose first marker passes the tests of a read: the journal is asked whether it is listed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Candidate {
    /// The file's transfer.
    pub(crate) transfer_id: Uuid,
    /// The draft whose prompt wrote the first marker.
    pub(crate) draft_id: Uuid,
    /// The moment of that prompt, in milliseconds.
    pub(crate) carried_at_ms: u64,
}

/// One read of the store: the fence and every batch of candidates come from one transaction.
#[derive(Debug)]
pub(crate) struct MarkerRead<'a> {
    transaction: rusqlite::Transaction<'a>,
    through_seq: i64,
}

impl MarkerRead<'_> {
    /// The next at most `limit` candidates of `session_id` under `carried`, newest first, strictly
    /// after the position `after` (a moment and a transfer) when there is one.
    ///
    /// # Errors
    ///
    /// Returns the reason when the batch cannot be read.
    pub(crate) fn batch(
        &self,
        session_id: Uuid,
        carried: Carried,
        after: Option<(u64, Uuid)>,
        limit: usize,
    ) -> Result<Vec<Candidate>, String> {
        let said = |error: rusqlite::Error| error.to_string();
        let mut statement = self
            .transaction
            .prepare_cached(
                "SELECT marker.transfer_id, marker.draft_id, marker.carried_at_ms
                 FROM prompt_markers AS marker
                 WHERE marker.session_id = ?1
                   AND marker.seq = (SELECT MIN(first.seq) FROM prompt_markers AS first
                                     WHERE first.transfer_id = marker.transfer_id)
                   AND marker.privacy_generation = ?2
                   AND marker.carried_at_ms >= ?3
                   AND marker.seq > ?4
                   AND (?5 IS NULL
                        OR marker.carried_at_ms < ?5
                        OR (marker.carried_at_ms = ?5 AND marker.transfer_id < ?6))
                 ORDER BY marker.carried_at_ms DESC, marker.transfer_id DESC
                 LIMIT ?7",
            )
            .map_err(said)?;
        let rows = statement
            .query_map(
                params![
                    crate::store::uuid_sql(session_id),
                    crate::store::as_i64(carried.generation),
                    crate::store::as_i64(carried.floor_ms),
                    self.through_seq,
                    after.map(|(at, _)| crate::store::as_i64(at)),
                    after.map(|(_, transfer)| crate::store::uuid_sql(transfer)),
                    i64::try_from(limit).unwrap_or(i64::MAX),
                ],
                |row| {
                    Ok(Candidate {
                        transfer_id: crate::store::uuid_column(row, 0)?,
                        draft_id: crate::store::uuid_column(row, 1)?,
                        carried_at_ms: u64::try_from(row.get::<_, i64>(2)?).unwrap_or(0),
                    })
                },
            )
            .map_err(said)?;
        rows.collect::<Result<_, _>>().map_err(said)
    }
}

/// The store, or the reason it is not open.
#[derive(Debug)]
pub(crate) struct PromptMarkers {
    side: Result<Connection, String>,
    /// The highest `seq` ever given when this store was opened; 0 when none was.
    opened_at_seq: i64,
}

impl PromptMarkers {
    /// Where the store of the journal at `journal` is.
    pub(crate) fn beside(journal: &Path) -> PathBuf {
        journal.with_file_name(FILE_NAME)
    }

    /// Opens the store at `path`, making it on first use. A store that cannot be opened or is at a
    /// version this build does not read is closed.
    pub(crate) fn open(path: &Path) -> Self {
        let opened = kr_flush::release::open_connection(path, None)
            .map_err(|error| kr_flush::release::describe(&error))
            .and_then(Self::prepare);
        Self::from(opened)
    }

    /// A store that exists only for the life of this process.
    pub(crate) fn in_memory() -> Self {
        let opened = Connection::open_in_memory()
            .map_err(|error| error.to_string())
            .and_then(Self::prepare);
        Self::from(opened)
    }

    fn from(opened: Result<(Connection, i64), String>) -> Self {
        match opened {
            Ok((connection, opened_at_seq)) => Self {
                side: Ok(connection),
                opened_at_seq,
            },
            Err(reason) => Self {
                side: Err(reason),
                opened_at_seq: 0,
            },
        }
    }

    fn prepare(connection: Connection) -> Result<(Connection, i64), String> {
        let said = |error: rusqlite::Error| error.to_string();
        connection
            .pragma_update(None, "journal_mode", "WAL")
            .map_err(said)?;
        connection
            .pragma_update(None, "synchronous", "FULL")
            .map_err(said)?;
        // The tables, the fence row and the version row are made in one transaction: the store is
        // never at a version with a table or the fence missing.
        let transaction = connection.unchecked_transaction().map_err(said)?;
        transaction
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS prompt_markers_schema (version INTEGER NOT NULL);
                 CREATE TABLE IF NOT EXISTS prompt_markers (
                     seq                INTEGER PRIMARY KEY AUTOINCREMENT,
                     draft_id           BLOB NOT NULL,
                     session_id         BLOB NOT NULL,
                     transfer_id        BLOB NOT NULL,
                     carried_at_ms      INTEGER NOT NULL,
                     privacy_generation INTEGER NOT NULL,
                     UNIQUE (draft_id, transfer_id)
                 );
                 CREATE INDEX IF NOT EXISTS prompt_markers_by_transfer
                     ON prompt_markers (transfer_id, seq);
                 CREATE INDEX IF NOT EXISTS prompt_markers_by_session
                     ON prompt_markers (session_id, carried_at_ms, transfer_id);
                 CREATE TABLE IF NOT EXISTS prompt_marker_restart (
                     only_row    INTEGER PRIMARY KEY CHECK (only_row = 1),
                     through_seq INTEGER NOT NULL
                 );",
            )
            .map_err(said)?;
        let recorded: Option<i64> = transaction
            .query_row("SELECT version FROM prompt_markers_schema", [], |row| {
                row.get(0)
            })
            .optional()
            .map_err(said)?;
        match recorded {
            None => {
                transaction
                    .execute(
                        "INSERT INTO prompt_markers_schema (version) VALUES (?1)",
                        params![SCHEMA_VERSION],
                    )
                    .map_err(said)?;
                transaction
                    .execute(
                        "INSERT INTO prompt_marker_restart (only_row, through_seq) VALUES (1, 0)",
                        [],
                    )
                    .map_err(said)?;
            }
            Some(SCHEMA_VERSION) => {}
            Some(version) => {
                return Err(format!(
                    "it is at schema version {version}; this build reads {SCHEMA_VERSION}"
                ));
            }
        }
        // The highest `seq` ever given: it does not depend on which rows are kept.
        let opened_at_seq: i64 = transaction
            .query_row(
                "SELECT seq FROM sqlite_sequence WHERE name = 'prompt_markers'",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(said)?
            .unwrap_or(0);
        transaction.commit().map_err(said)?;
        Ok((connection, opened_at_seq))
    }

    fn connection(&self) -> Result<&Connection, String> {
        self.side
            .as_ref()
            .map_err(|reason| format!("the store of prompt markers is closed: {reason}"))
    }

    /// Writes one marker for each of `transfers`, in one transaction, keeping the marker a file
    /// already has for this draft.
    ///
    /// # Errors
    ///
    /// Returns the reason when the store is closed or the write fails; nothing is then written.
    pub(crate) fn keep(
        &self,
        draft_id: Uuid,
        session_id: Uuid,
        transfers: &[Uuid],
        carried_at_ms: u64,
        privacy_generation: u64,
    ) -> Result<(), String> {
        let connection = self.connection()?;
        if transfers.is_empty() {
            return Ok(());
        }
        let said = |error: rusqlite::Error| error.to_string();
        let transaction = connection.unchecked_transaction().map_err(said)?;
        {
            let mut statement = transaction
                .prepare(
                    "INSERT OR IGNORE INTO prompt_markers
                         (draft_id, session_id, transfer_id, carried_at_ms, privacy_generation)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                )
                .map_err(said)?;
            for transfer in transfers {
                statement
                    .execute(params![
                        crate::store::uuid_sql(draft_id),
                        crate::store::uuid_sql(session_id),
                        crate::store::uuid_sql(*transfer),
                        crate::store::as_i64(carried_at_ms),
                        crate::store::as_i64(privacy_generation),
                    ])
                    .map_err(said)?;
            }
        }
        transaction.commit().map_err(said)
    }

    /// Raises the restart fence over every marker this store held at its open, when the daemon
    /// started over a reading that cannot vouch for the moment privacy mode last took effect
    /// (`restart_bound`), or over a privacy record whose `generation` is below the highest among
    /// the markers above the fence. It writes nothing when there is nothing to raise.
    ///
    /// A raise that cannot be committed closes the store for this boot.
    pub(crate) fn note_restart(&mut self, generation: u64, restart_bound: bool) {
        let Ok(connection) = &self.side else {
            return;
        };
        if let Err(error) =
            Self::raise_if_owed(connection, self.opened_at_seq, generation, restart_bound)
        {
            self.side = Err(format!("the restart fence could not be raised: {error}"));
        }
    }

    /// Begins one read: the fence is read, and the batches of candidates that follow are read from
    /// the same transaction.
    ///
    /// # Errors
    ///
    /// Returns the reason when the store is closed or the fence cannot be read; a closed store
    /// is not an empty one.
    pub(crate) fn read(&self) -> Result<MarkerRead<'_>, String> {
        let said = |error: rusqlite::Error| error.to_string();
        let transaction = self.connection()?.unchecked_transaction().map_err(said)?;
        let through_seq = transaction
            .query_row("SELECT through_seq FROM prompt_marker_restart", [], |row| {
                row.get(0)
            })
            .map_err(said)?;
        Ok(MarkerRead {
            transaction,
            through_seq,
        })
    }

    fn raise_if_owed(
        connection: &Connection,
        opened_at_seq: i64,
        generation: u64,
        restart_bound: bool,
    ) -> rusqlite::Result<()> {
        // The fence and the scan are read in one transaction.
        let transaction = connection.unchecked_transaction()?;
        let through_seq: i64 =
            transaction.query_row("SELECT through_seq FROM prompt_marker_restart", [], |row| {
                row.get(0)
            })?;
        if opened_at_seq <= through_seq {
            return Ok(());
        }
        let owed = restart_bound || {
            let highest: i64 = transaction.query_row(
                "SELECT COALESCE(MAX(privacy_generation), 0) FROM prompt_markers WHERE seq > ?1",
                params![through_seq],
                |row| row.get(0),
            )?;
            crate::store::as_i64(generation) < highest
        };
        if !owed {
            return Ok(());
        }
        // The only statement that writes the number: it never goes down.
        transaction.execute(
            "UPDATE prompt_marker_restart SET through_seq = ?1 WHERE through_seq < ?1",
            params![opened_at_seq],
        )?;
        transaction.commit()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn id(byte: u8) -> Uuid {
        Uuid::from_bytes([byte; 16])
    }

    fn through_seq(path: &Path) -> i64 {
        Connection::open(path)
            .expect("opens the store")
            .query_row("SELECT through_seq FROM prompt_marker_restart", [], |row| {
                row.get(0)
            })
            .expect("reads the fence")
    }

    /// A store with one marker, closed again and opened over the same file, with a second
    /// connection that holds the write lock. The store is prepared before the lock is taken, and
    /// its wait for the lock is short. The marker is recorded twice, so that the number the store
    /// has given (2) is above the highest marker it holds (1).
    struct Held {
        _folder: tempfile::TempDir,
        path: PathBuf,
        store: PromptMarkers,
        lock: Connection,
    }

    impl Held {
        fn new(name: &str) -> Self {
            let folder = tempfile::Builder::new()
                .prefix(&format!("prompt-markers-{name}-"))
                .tempdir()
                .expect("makes the folder");
            let path = folder.path().join(FILE_NAME);
            let first = PromptMarkers::open(&path);
            for _ in 0..2 {
                first
                    .keep(id(1), id(2), &[id(3)], 1_000, 2)
                    .expect("a marker is kept");
            }
            drop(first);
            let store = PromptMarkers::open(&path);
            store
                .connection()
                .expect("open")
                .busy_timeout(Duration::from_millis(50))
                .expect("sets the wait");
            let lock = Connection::open(&path).expect("opens a second connection");
            lock.execute_batch("BEGIN IMMEDIATE")
                .expect("holds the write lock");
            Self {
                _folder: folder,
                path,
                store,
                lock,
            }
        }

        fn release(&self) {
            self.lock.execute_batch("ROLLBACK").expect("releases");
        }
    }

    /// A raise that cannot commit closes the store for the boot, and a start that has nothing to
    /// raise writes nothing, so a held lock does not close it.
    #[test]
    fn a_failed_raise_closes_the_store_and_a_start_with_nothing_to_raise_writes_nothing() {
        // Step 1: a marker above the fence and a held write lock: the raise fails.
        let mut held = Held::new("failed-raise");
        held.store.note_restart(2, true);
        assert!(
            held.store.connection().is_err(),
            "a failed raise closes the store"
        );
        assert!(
            held.store.keep(id(1), id(2), &[id(4)], 1_100, 2).is_err(),
            "a closed store writes no marker"
        );
        held.release();
        assert_eq!(through_seq(&held.path), 0, "nothing raised the fence");
        // The store is opened again: the same start raises and the fence reads 1.
        held.store = PromptMarkers::open(&held.path);
        held.store.note_restart(2, true);
        assert!(held.store.connection().is_ok());
        assert_eq!(
            through_seq(&held.path),
            2,
            "the raise is to the number the store has given, not to the highest marker it holds"
        );

        // Step 2: the fence is raised, the lock is held again, and there is nothing to raise.
        held.store
            .connection()
            .expect("open")
            .busy_timeout(Duration::from_millis(50))
            .expect("sets the wait");
        held.lock
            .execute_batch("BEGIN IMMEDIATE")
            .expect("holds the write lock again");
        let mut again = PromptMarkers::open(&held.path);
        again
            .connection()
            .expect("open")
            .busy_timeout(Duration::from_millis(50))
            .expect("sets the wait");
        again.note_restart(2, true);
        assert!(
            again.connection().is_ok(),
            "a start with nothing to raise makes no write, so the held lock does not close the store"
        );
        held.release();
    }
}
