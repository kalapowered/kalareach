//! What the host has told the account service about its own listing, kept where a restart finds it.
//!
//! A listing is data that left this computer, and it stays at the service until the sign-in that
//! made it ends. So the record holds one row for each sign-in that has sent a request: the sign-in's
//! name, the service it asked, when the first request of that sign-in was about to leave, when the
//! latest one was, what the service last answered, and when it last accepted the listing.
//!
//! A row is written before every request is sent, with the time of that request. The first time is
//! set then and never changes. Every answer of the service writes the row again: a listing, a
//! removal, a full account and the refusal that asks for a new sign-in. A request that went
//! unanswered, because it failed or was cut, leaves what the row said of the service's last answer
//! as it was, and the record keeps no trace that a later request failed. A request whose row could
//! not be written is not sent.
//!
//! The record names a sign-in by the name the host's account gives it, which is a digest of the
//! grant's identifier and can be presented nowhere. A row that belongs to another sign-in than the
//! one the host holds says nothing about this one, and `kr doctor` does not read it as a result.
//! A row goes when the host holds no sign-in of that name and owes the service no ending for it:
//! until the service has acknowledged the ending, a copy of the listing may still stand there.

use std::path::Path;
use std::sync::{Mutex, PoisonError};

use rusqlite::{Connection, OptionalExtension, params};

use crate::error::{ControllerError, Result};

/// The file the environment's record of its listing lives in.
pub const MACHINE_LISTING_RECORD: &str = "machine-listing.sqlite3";

/// The schema version this build reads and writes.
pub const SCHEMA_VERSION: i64 = 1;

/// The oldest schema version this build opens: it reads no other.
pub const OLDEST_SCHEMA_VERSION: i64 = SCHEMA_VERSION;

/// What the service last answered to a request of this computer: every kind of answer it gives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Confirmed {
    /// The service lists this computer.
    Listed,
    /// The person removed this computer from the account's list.
    Removed,
    /// The account lists as many computers as it keeps, and this one is not among them.
    Full,
    /// The service asks for a new sign-in. It confirmed that, and not whether this computer is
    /// listed.
    SignInRefused,
}

/// The words a confirmed result is stored as, which the record matches stored text against.
pub const RESULTS: [&str; 4] = [LISTED, REMOVED, FULL, SIGN_IN_REFUSED];

const LISTED: &str = "listed";
const REMOVED: &str = "removed";
const FULL: &str = "full";
const SIGN_IN_REFUSED: &str = "sign-in-refused";

impl Confirmed {
    const fn text(self) -> &'static str {
        match self {
            Self::Listed => LISTED,
            Self::Removed => REMOVED,
            Self::Full => FULL,
            Self::SignInRefused => SIGN_IN_REFUSED,
        }
    }

    fn of_text(text: &str) -> Result<Self> {
        match text {
            LISTED => Ok(Self::Listed),
            REMOVED => Ok(Self::Removed),
            FULL => Ok(Self::Full),
            SIGN_IN_REFUSED => Ok(Self::SignInRefused),
            _ => Err(ControllerError::registry(
                "the record of this computer's listing holds a result it cannot read",
            )),
        }
    }
}

/// What the host holds for one sign-in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// The sign-in's name, as the host's account gives it.
    pub sign_in: String,
    /// The account service the requests went to.
    pub service: String,
    /// When the first request of this sign-in was about to leave, in UTC milliseconds on this
    /// host's clock. It never changes.
    pub first_sent_ms: u64,
    /// When the latest request was about to leave.
    pub last_sent_ms: u64,
    /// What the service last confirmed, or none while no answer of it has been kept.
    pub last_result: Option<Confirmed>,
    /// When the service last accepted this computer's listing, in UTC milliseconds on this host's
    /// clock.
    pub last_accepted_ms: Option<u64>,
}

/// The record of this computer's listing.
#[derive(Debug)]
pub struct Record {
    connection: Mutex<Connection>,
}

fn counter(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

fn moment(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

impl Record {
    /// Opens the record in `state_dir`.
    ///
    /// A database that holds a schema this build does not read is refused before anything is
    /// written to it.
    ///
    /// # Errors
    ///
    /// Returns an error when the file cannot be opened, or holds a schema this build does not read.
    pub fn open(state_dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(state_dir).map_err(ControllerError::registry)?;
        let connection =
            kr_flush::release::open_connection(&state_dir.join(MACHINE_LISTING_RECORD), None)
                .map_err(|error| ControllerError::registry(kr_flush::release::describe(&error)))?;
        connection
            .busy_timeout(std::time::Duration::from_secs(5))
            .map_err(ControllerError::registry)?;
        // The version is read before anything is written, so a database of a newer build is left
        // exactly as it is.
        let has_version_table: bool = connection
            .query_row(
                "SELECT count(*) > 0 FROM sqlite_master
                 WHERE type = 'table' AND name = 'machine_listing_schema'",
                [],
                |row| row.get(0),
            )
            .map_err(ControllerError::registry)?;
        let version: Option<i64> = if has_version_table {
            connection
                .query_row("SELECT version FROM machine_listing_schema", [], |row| {
                    row.get(0)
                })
                .optional()
                .map_err(ControllerError::registry)?
        } else {
            None
        };
        if let Some(found) = version
            && found != SCHEMA_VERSION
        {
            return Err(ControllerError::registry(format!(
                "the record of this computer's listing is at schema {found} and this build reads \
                 {SCHEMA_VERSION}"
            )));
        }
        // Every change is on the disk before it is reported: a request that left and was not
        // written down would be a listing the host could not say it had asked for.
        connection
            .execute_batch(
                "PRAGMA journal_mode = WAL;
                 PRAGMA synchronous = FULL;
                 CREATE TABLE IF NOT EXISTS machine_listing_schema (version INTEGER NOT NULL);
                 CREATE TABLE IF NOT EXISTS machine_listing (
                     sign_in          TEXT PRIMARY KEY NOT NULL,
                     service          TEXT NOT NULL,
                     first_sent_ms    INTEGER NOT NULL CHECK (first_sent_ms >= 0),
                     last_sent_ms     INTEGER NOT NULL CHECK (last_sent_ms >= 0),
                     last_result      TEXT CHECK (
                         last_result IN ('listed', 'removed', 'full', 'sign-in-refused')
                     ),
                     last_accepted_ms INTEGER CHECK (last_accepted_ms >= 0)
                 );",
            )
            .map_err(ControllerError::registry)?;
        if version.is_none() {
            connection
                .execute(
                    "INSERT INTO machine_listing_schema (version) VALUES (?1)",
                    params![SCHEMA_VERSION],
                )
                .map_err(ControllerError::registry)?;
        }
        Ok(Self {
            connection: Mutex::new(connection),
        })
    }

    fn with<T>(&self, body: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Result<T> {
        let connection = self
            .connection
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        body(&connection).map_err(ControllerError::registry)
    }

    /// Writes down that a request of `sign_in` to `service` is about to leave at `now_ms`. The
    /// first time of the sign-in is set by the first call and kept.
    ///
    /// # Errors
    ///
    /// Returns an error when the record cannot be written, and then no request is to be sent.
    pub fn sending(&self, sign_in: &str, service: &str, now_ms: u64) -> Result<()> {
        self.with(|connection| {
            connection.execute(
                "INSERT INTO machine_listing (sign_in, service, first_sent_ms, last_sent_ms)
                 VALUES (?1, ?2, ?3, ?3)
                 ON CONFLICT (sign_in) DO UPDATE
                 SET service = excluded.service, last_sent_ms = excluded.last_sent_ms",
                params![sign_in, service, counter(now_ms)],
            )?;
            Ok(())
        })
    }

    /// Writes down what the service confirmed to the latest request of `sign_in`, at `now_ms`. A
    /// listing is an acceptance; a removal and a full account are not.
    ///
    /// # Errors
    ///
    /// Returns an error when the record cannot be written.
    pub fn confirmed(&self, sign_in: &str, result: Confirmed, now_ms: u64) -> Result<()> {
        self.with(|connection| {
            connection.execute(
                "UPDATE machine_listing
                 SET last_result = ?2,
                     last_accepted_ms = CASE WHEN ?2 = 'listed' THEN ?3 ELSE last_accepted_ms END
                 WHERE sign_in = ?1",
                params![sign_in, result.text(), counter(now_ms)],
            )?;
            Ok(())
        })
    }

    /// The row of `sign_in`, if the host has sent a request under it.
    ///
    /// # Errors
    ///
    /// Returns an error when the record cannot be read.
    pub fn row_of(&self, sign_in: &str) -> Result<Option<Row>> {
        type Stored = (String, String, i64, i64, Option<String>, Option<i64>);
        let stored: Option<Stored> = self.with(|connection| {
            connection
                .query_row(
                    "SELECT sign_in, service, first_sent_ms, last_sent_ms, last_result,
                            last_accepted_ms
                     FROM machine_listing WHERE sign_in = ?1",
                    params![sign_in],
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                            row.get(5)?,
                        ))
                    },
                )
                .optional()
        })?;
        stored
            .map(
                |(sign_in, service, first_sent_ms, last_sent_ms, last_result, last_accepted_ms)| {
                    Ok(Row {
                        sign_in,
                        service,
                        first_sent_ms: moment(first_sent_ms),
                        last_sent_ms: moment(last_sent_ms),
                        last_result: last_result.as_deref().map(Confirmed::of_text).transpose()?,
                        last_accepted_ms: last_accepted_ms.map(moment),
                    })
                },
            )
            .transpose()
    }

    /// When the first request of the oldest sign-in that the record still holds was about to leave:
    /// when this computer's data first left for the account's list. None while nothing was sent.
    ///
    /// # Errors
    ///
    /// Returns an error when the record cannot be read.
    pub fn first_sent_ms(&self) -> Result<Option<u64>> {
        let first: Option<i64> = self.with(|connection| {
            connection.query_row(
                "SELECT min(first_sent_ms) FROM machine_listing",
                [],
                |row| row.get(0),
            )
        })?;
        Ok(first.map(moment))
    }

    /// Removes every row whose sign-in is not one of `kept`, and returns how many were removed.
    ///
    /// # Errors
    ///
    /// Returns an error when the record cannot be read or written.
    pub fn retain(&self, kept: &[String]) -> Result<usize> {
        self.with(|connection| {
            let signs: Vec<String> = connection
                .prepare("SELECT sign_in FROM machine_listing ORDER BY rowid")?
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            let mut removed = 0;
            for sign_in in signs.iter().filter(|sign_in| !kept.contains(sign_in)) {
                removed += connection.execute(
                    "DELETE FROM machine_listing WHERE sign_in = ?1",
                    params![sign_in],
                )?;
            }
            Ok(removed)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open() -> (tempfile::TempDir, Record) {
        let directory = tempfile::tempdir().expect("a directory");
        let record = Record::open(directory.path()).expect("a new store opens");
        (directory, record)
    }

    /// A new store is created at version 1, and a reopened one keeps its rows.
    #[test]
    fn a_new_store_is_created_at_version_1_and_keeps_its_rows_across_a_reopen() {
        let (directory, record) = open();
        record
            .sending("one", "https://a.example", 10)
            .expect("sends");
        record
            .confirmed("one", Confirmed::Listed, 12)
            .expect("confirms");
        drop(record);

        let again = Record::open(directory.path()).expect("reopens");
        assert_eq!(
            again.row_of("one").expect("reads"),
            Some(Row {
                sign_in: "one".to_owned(),
                service: "https://a.example".to_owned(),
                first_sent_ms: 10,
                last_sent_ms: 10,
                last_result: Some(Confirmed::Listed),
                last_accepted_ms: Some(12),
            })
        );
        let version: i64 = Connection::open(directory.path().join(MACHINE_LISTING_RECORD))
            .expect("opens")
            .query_row("SELECT version FROM machine_listing_schema", [], |row| {
                row.get(0)
            })
            .expect("a version");
        assert_eq!(version, 1);
    }

    /// A store at another version is refused before any write and left as it was.
    #[test]
    fn a_store_at_another_version_is_refused_before_any_write_and_left_as_it_was() {
        let directory = tempfile::tempdir().expect("a directory");
        let file = directory.path().join(MACHINE_LISTING_RECORD);
        {
            let connection = Connection::open(&file).expect("creates");
            connection
                .execute_batch(
                    "CREATE TABLE machine_listing_schema (version INTEGER NOT NULL);
                     INSERT INTO machine_listing_schema (version) VALUES (2);",
                )
                .expect("a store of a later build");
        }
        let before = std::fs::read(&file).expect("reads");

        let refused = Record::open(directory.path()).expect_err("a later schema is refused");

        assert!(refused.to_string().contains("schema 2"), "{refused}");
        assert_eq!(std::fs::read(&file).expect("reads"), before);
    }

    /// The first time of a sign-in is set by its first request and kept, and the last time moves.
    #[test]
    fn the_first_time_of_a_sign_in_is_kept_and_the_last_time_moves() {
        let (_directory, record) = open();
        record
            .sending("one", "https://a.example", 10)
            .expect("sends");
        record
            .sending("one", "https://a.example", 90)
            .expect("sends");

        let row = record.row_of("one").expect("reads").expect("a row");

        assert_eq!((row.first_sent_ms, row.last_sent_ms), (10, 90));
        assert_eq!((row.last_result, row.last_accepted_ms), (None, None));
    }

    /// An answer that is not a listing keeps the time of the last acceptance, and a request that
    /// went unanswered leaves what the row said.
    #[test]
    fn only_a_listing_is_an_acceptance_and_an_unanswered_request_leaves_the_result() {
        let (_directory, record) = open();
        record
            .sending("one", "https://a.example", 10)
            .expect("sends");
        record
            .confirmed("one", Confirmed::Listed, 11)
            .expect("confirms");
        record
            .sending("one", "https://a.example", 20)
            .expect("sends");
        let after_a_cut = record.row_of("one").expect("reads").expect("a row");
        assert_eq!(after_a_cut.last_result, Some(Confirmed::Listed));
        assert_eq!(after_a_cut.last_accepted_ms, Some(11));

        record
            .sending("one", "https://a.example", 30)
            .expect("sends");
        record
            .confirmed("one", Confirmed::Removed, 31)
            .expect("confirms");
        let removed = record.row_of("one").expect("reads").expect("a row");

        assert_eq!(removed.last_result, Some(Confirmed::Removed));
        assert_eq!(removed.last_accepted_ms, Some(11));
    }

    /// The service's last answer stands across a reopen, whatever its kind; a request that went
    /// unanswered changes nothing.
    #[test]
    fn the_last_answer_of_the_service_stands_across_a_reopen_whatever_its_kind() {
        let (directory, record) = open();
        record
            .sending("one", "https://a.example", 10)
            .expect("sends");
        record
            .confirmed("one", Confirmed::Listed, 11)
            .expect("confirms");
        record
            .sending("one", "https://a.example", 20)
            .expect("sends");
        drop(record);
        let record = Record::open(directory.path()).expect("reopens");
        let after_a_cut = record.row_of("one").expect("reads").expect("a row");
        assert_eq!(after_a_cut.last_result, Some(Confirmed::Listed));

        record
            .sending("one", "https://a.example", 30)
            .expect("sends");
        record
            .confirmed("one", Confirmed::SignInRefused, 31)
            .expect("confirms");
        drop(record);
        let record = Record::open(directory.path()).expect("reopens");
        let refused = record.row_of("one").expect("reads").expect("a row");
        assert_eq!(refused.last_result, Some(Confirmed::SignInRefused));
        assert_eq!(
            refused.last_accepted_ms,
            Some(11),
            "a refusal accepts nothing and leaves the last acceptance as it was"
        );
    }

    /// Every kind of answer the type holds has its word in the list of words, is accepted by the
    /// schema under that word, and reads back as the same answer after a reopen.
    #[test]
    fn every_answer_the_type_holds_is_stored_under_a_word_the_schema_accepts() {
        // The match has no wildcard arm, so a new kind of answer stops this case compiling until
        // someone gives it a place in the walk. A kind whose word is in the list of words but that
        // the walk does not reach leaves the list longer than the walk, which the comparison below
        // reports. A kind that the walk reaches is held against the list and the schema. A kind
        // that is given an arm but no place in the chain, and whose word is not in the list, is not
        // seen by this case.
        fn after(answer: Option<Confirmed>) -> Option<Confirmed> {
            match answer {
                None => Some(Confirmed::Listed),
                Some(Confirmed::Listed) => Some(Confirmed::Removed),
                Some(Confirmed::Removed) => Some(Confirmed::Full),
                Some(Confirmed::Full) => Some(Confirmed::SignInRefused),
                Some(Confirmed::SignInRefused) => None,
            }
        }
        let walked: Vec<Confirmed> =
            std::iter::successors(after(None), |answer| after(Some(*answer)))
                .take(RESULTS.len() + 1)
                .collect();
        let mut words: Vec<&str> = walked.iter().map(|answer| answer.text()).collect();
        words.sort_unstable();
        let mut listed = RESULTS.to_vec();
        listed.sort_unstable();
        assert_eq!(
            words, listed,
            "each kind of answer has one word in the list, and each word one kind"
        );

        let (directory, record) = open();
        for (number, answer) in walked.iter().enumerate() {
            let sign_in = format!("sign-in-{number}");
            record
                .sending(&sign_in, "https://a.example", 10)
                .expect("sends");
            record
                .confirmed(&sign_in, *answer, 11)
                .unwrap_or_else(|error| {
                    panic!("{answer:?} is stored as {:?}: {error}", answer.text())
                });
        }
        drop(record);
        let record = Record::open(directory.path()).expect("reopens");
        for (number, answer) in walked.iter().enumerate() {
            let row = record
                .row_of(&format!("sign-in-{number}"))
                .expect("reads")
                .expect("a row");
            assert_eq!(row.last_result, Some(*answer));
        }
    }

    /// A confirmed result is written for the sign-in that asked and for no other row.
    #[test]
    fn a_confirmed_result_belongs_to_its_own_sign_in() {
        let (_directory, record) = open();
        record
            .sending("one", "https://a.example", 10)
            .expect("sends");
        record
            .sending("two", "https://a.example", 20)
            .expect("sends");

        record
            .confirmed("two", Confirmed::Full, 21)
            .expect("confirms");

        let one = record.row_of("one").expect("reads").expect("a row");
        let two = record.row_of("two").expect("reads").expect("a row");
        assert_eq!(one.last_result, None);
        assert_eq!(two.last_result, Some(Confirmed::Full));
        assert_eq!(record.row_of("three").expect("reads"), None);
    }

    /// The data first left when the oldest row's first request was about to leave.
    #[test]
    fn the_first_departure_is_the_oldest_first_time_and_none_before_a_request() {
        let (_directory, record) = open();
        assert_eq!(record.first_sent_ms().expect("reads"), None);
        record
            .sending("two", "https://a.example", 50)
            .expect("sends");
        record
            .sending("one", "https://a.example", 10)
            .expect("sends");

        assert_eq!(record.first_sent_ms().expect("reads"), Some(10));
    }

    /// A row goes when its sign-in is not among those the host still holds or owes an ending for.
    #[test]
    fn a_row_goes_when_its_sign_in_is_not_kept() {
        let (_directory, record) = open();
        record
            .sending("one", "https://a.example", 10)
            .expect("sends");
        record
            .sending("two", "https://a.example", 20)
            .expect("sends");

        let removed = record.retain(&["two".to_owned()]).expect("retains");

        assert_eq!(removed, 1);
        assert_eq!(record.row_of("one").expect("reads"), None);
        assert!(record.row_of("two").expect("reads").is_some());
        assert_eq!(record.first_sent_ms().expect("reads"), Some(20));
    }
}
