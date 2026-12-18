//! The search path this daemon looks for programs on.
//!
//! The daemon keeps one record of the person's search path: the absolute directories in their
//! order, where the report came from and when it came. A `kr` command that the user ran reports it,
//! and a later report replaces the earlier whole. The record is also kept in `search-path.json` in
//! the environment's state directory, written at each accepted report and read when the daemon
//! starts, so a restart keeps it. A window that opens a session sends no report of its own, and the
//! person's own directories would otherwise be lost to the daemon at each sign-in until the next
//! typed `kr`.
//!
//! The file holds a format number, the directories and the time of the report on the wall clock, so
//! that the age the doctor shows after a restart is the time since the report and not since the
//! start. A file that cannot be read, or records another format, is left as it is and read as no
//! report; the next report replaces it. A report that cannot be written is still kept in memory, and
//! the host's log says that a restart will forget it.
//!
//! [`SearchPath::directories`] is the one place a search path comes from. The doctor's report of
//! command integrations, its launch probes, the native bridge's version check and the look for
//! agent programs all read it: the record's directories where a record stands, and otherwise the
//! directories of the daemon's own `PATH`. Relative and empty entries are dropped in both cases,
//! because a relative entry names a place that depends on where the daemon happens to be.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use kr_protocol::agent_programs::{
    MAX_SEARCH_PATH_BYTES, MAX_SEARCH_PATH_ENTRIES, SearchPathRecord, SearchPathSource,
};
use kr_protocol::scalars::U64;

/// The name this store has in a release's list of the stores it reads, which the updater looks for
/// before it switches to a release.
pub const STORE_NAME: &str = "search-path";

/// The format of the file this build writes, recorded in it as `version`. A file that records
/// another is not read.
pub const RECORD_VERSION: u32 = 1;

/// The file's name in the environment's state directory.
pub const FILE_NAME: &str = "search-path.json";

/// The most of the file this daemon reads: the bounds of a report, with room for the way JSON
/// writes them.
const MAX_FILE_LEN: u64 = 256 * 1024;

/// What the file holds of the last report.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    version: u32,
    /// The directories of the report that were absolute, in their order.
    directories: Vec<String>,
    /// When the daemon received the report, in seconds since 1970 on the wall clock.
    received_at: u64,
}

/// What the daemon holds of one report.
#[derive(Clone, Debug)]
struct Record {
    generation: kr_protocol::scalars::Uuid,
    directories: Vec<PathBuf>,
    source: SearchPathSource,
    received: Instant,
}

/// Why a report was refused whole.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// The report names more directories than the bound allows.
    TooManyEntries,
    /// The directories of the report add up to more bytes than the bound allows.
    TooManyBytes,
    /// Setup holds the current path for publication.
    Busy,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Busy => "a plugin setup is using the search path; try again",
            Self::TooManyEntries => "a search path report holds at most 256 directories",
            Self::TooManyBytes => "a search path report holds at most 16,384 bytes of directories",
        })
    }
}

/// What a kept report came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Kept {
    /// How many directories the record now holds.
    pub kept: usize,
    /// How many entries of the report were dropped, being empty or relative.
    pub dropped: usize,
}

/// The directories of a `PATH` value, in order, with empty and relative entries dropped; none where
/// the variable is not set.
fn absolute_directories(path: Option<&std::ffi::OsStr>) -> Vec<PathBuf> {
    path.map(|path| {
        std::env::split_paths(path)
            .filter(|directory| directory.is_absolute())
            .collect()
    })
    .unwrap_or_default()
}

/// The wall clock's time, in seconds since 1970, at the instant `received` of this run.
fn wall_clock_at(received: Instant) -> u64 {
    SystemTime::now()
        .checked_sub(Instant::now().saturating_duration_since(received))
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |since| since.as_secs())
}

/// The instant of this run that the wall clock's time `received_at` was, with the wall clock at
/// `wall` when the run's clock was at `now`. A time that is not in the past is now: the clock was
/// set back, and an age is never negative.
fn instant_of(received_at: u64, wall: SystemTime, now: Instant) -> Instant {
    let age = wall
        .duration_since(UNIX_EPOCH)
        .map_or(Duration::ZERO, |since| {
            since.saturating_sub(Duration::from_secs(received_at))
        });
    now.checked_sub(age).unwrap_or(now)
}

/// Reads the report the last run kept in `file`: `None` where there is no file.
///
/// # Errors
///
/// Returns why a file that is there is not read.
fn read(file: &Path, wall: SystemTime, now: Instant) -> Result<Option<Record>, String> {
    let Some(bytes) = kr_ipc::paths::read_owner_only_file(file, MAX_FILE_LEN)
        .map_err(|error| error.to_string())?
    else {
        return Ok(None);
    };
    let stored: Stored = serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
    if stored.version != RECORD_VERSION {
        return Err(format!(
            "it is of format {}, and this build reads format {RECORD_VERSION}",
            stored.version
        ));
    }
    if stored.directories.len() > MAX_SEARCH_PATH_ENTRIES
        || stored.directories.iter().map(String::len).sum::<usize>() > MAX_SEARCH_PATH_BYTES
    {
        return Err("it holds more than a report may".to_owned());
    }
    Ok(Some(Record {
        generation: kr_ipc::new_uuid(),
        directories: stored
            .directories
            .iter()
            .map(PathBuf::from)
            .filter(|directory| directory.is_absolute())
            .collect(),
        source: SearchPathSource::KrCommand,
        received: instant_of(stored.received_at, wall, now),
    }))
}

/// Writes the report to `file`, replacing the one before it whole. A write that fails is said in the
/// host's log and changes nothing else: the report stands in memory.
fn keep(file: &Path, directories: Vec<String>, received: Instant) {
    let stored = Stored {
        version: RECORD_VERSION,
        directories,
        received_at: wall_clock_at(received),
    };
    let written = serde_json::to_vec_pretty(&stored)
        .map_err(|error| error.to_string())
        .and_then(|bytes| {
            kr_ipc::paths::write_owner_only_file(file, &bytes).map_err(|error| error.to_string())
        });
    if let Err(error) = written {
        eprintln!(
            "the search path of the last report was not kept in {}: {error}; a restart forgets it",
            file.display()
        );
    }
}

/// The daemon's record of the person's search path. A clone shares the record.
#[derive(Clone, Debug, Default)]
pub struct SearchPath {
    record: Arc<Mutex<Option<Arc<Record>>>>,
    /// Where each accepted report is kept; none for a search path that keeps nothing.
    file: Option<Arc<PathBuf>>,
}

pub(crate) struct Snapshot {
    source: SearchPath,
    record: Option<Arc<Record>>,
    pub(crate) directories: Vec<PathBuf>,
}

impl Snapshot {
    pub(crate) fn generation(&self) -> kr_protocol::scalars::Uuid {
        self.record
            .as_ref()
            .map_or(kr_protocol::scalars::Uuid::NIL, |record| record.generation)
    }

    // Apply the report bounds to the daemon's own PATH too, before setup
    // repeats the search under registration.
    pub(crate) fn fits_setup(&self) -> bool {
        self.directories.len() <= MAX_SEARCH_PATH_ENTRIES
            && self
                .directories
                .iter()
                .map(|path| path.as_os_str().len())
                .sum::<usize>()
                <= MAX_SEARCH_PATH_BYTES
    }

    pub(crate) fn while_current<T>(
        &self,
        commit: impl FnOnce() -> T,
    ) -> Result<Option<T>, Refused> {
        let held = match self.source.record.try_lock() {
            Ok(held) => held,
            Err(std::sync::TryLockError::WouldBlock) => return Err(Refused::Busy),
            Err(std::sync::TryLockError::Poisoned(_)) => return Ok(None),
        };
        let current = match (&*held, &self.record) {
            (Some(actual), Some(expected)) => actual.generation == expected.generation,
            (None, None) => {
                absolute_directories(std::env::var_os("PATH").as_deref()) == self.directories
            }
            _ => false,
        };
        Ok(current.then(commit))
    }
}

impl SearchPath {
    /// A search path with no record, which reads the daemon's own `PATH`, and keeps nothing.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A search path that keeps its record in `state_dir`: the report the last run was given
    /// stands as the record from the start, with the age it has by then, and each report this run
    /// accepts replaces it in the file. A file that cannot be read leaves no record, is said in the
    /// host's log, and stays as it is until a report replaces it.
    #[must_use]
    pub fn kept_in(state_dir: &Path) -> Self {
        let file = state_dir.join(FILE_NAME);
        let record = match read(&file, SystemTime::now(), Instant::now()) {
            Ok(record) => record.map(Arc::new),
            Err(error) => {
                eprintln!(
                    "the search path kept in {} was not read: {error}; the daemon's own \
                     search path is used until the next report",
                    file.display()
                );
                None
            }
        };
        Self {
            record: Arc::new(Mutex::new(record)),
            file: Some(Arc::new(file)),
        }
    }

    /// Keeps `report` in place of the record the daemon held, at `now`. Empty and relative entries
    /// are dropped at the door; a report over either bound is refused whole and changes nothing.
    ///
    /// # Errors
    ///
    /// Returns which bound the report is over.
    pub fn report_at(&self, report: &[String], now: Instant) -> Result<Kept, Refused> {
        if report.len() > MAX_SEARCH_PATH_ENTRIES {
            return Err(Refused::TooManyEntries);
        }
        if report.iter().map(String::len).sum::<usize>() > MAX_SEARCH_PATH_BYTES {
            return Err(Refused::TooManyBytes);
        }
        let directories: Vec<PathBuf> = report
            .iter()
            .map(PathBuf::from)
            .filter(|directory| directory.is_absolute())
            .collect();
        let kept = Kept {
            kept: directories.len(),
            dropped: report.len() - directories.len(),
        };
        // Reports run under registration. Never wait behind setup, which takes
        // the path lock before registration.
        let mut held = match self.record.try_lock() {
            Ok(held) => held,
            Err(std::sync::TryLockError::Poisoned(error)) => error.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return Err(Refused::Busy),
        };
        // The file is written under the lock, so that it holds the report the record holds and not
        // one that a second report replaced while the first was being written.
        if let Some(file) = &self.file {
            keep(
                file,
                directories
                    .iter()
                    .map(|directory| directory.to_string_lossy().into_owned())
                    .collect(),
                now,
            );
        }
        *held = Some(Arc::new(Record {
            generation: held
                .as_ref()
                .filter(|current| current.directories == directories)
                .map_or_else(kr_ipc::new_uuid, |current| current.generation),
            directories,
            source: SearchPathSource::KrCommand,
            received: now,
        }));
        Ok(kept)
    }

    /// The directories to look for programs in: the record's where one stands, and otherwise the
    /// daemon's own `PATH`, which is read afresh at each call. Relative and empty entries are
    /// dropped from both.
    #[must_use]
    pub fn directories(&self) -> Vec<PathBuf> {
        self.view_at(Instant::now()).0
    }

    /// The directories to look for programs in, as [`SearchPath::directories`] gives them, and what
    /// the record says of itself at `now`, or `None` where none stands, both taken under one lock:
    /// a report that arrives meanwhile cannot give the directories of one record and the facts of
    /// another. The record's facts hold no directory.
    #[must_use]
    pub fn view_at(&self, now: Instant) -> (Vec<PathBuf>, Option<SearchPathRecord>) {
        let (view, record) = self.snapshot_at(now);
        (view.directories, record)
    }

    pub(crate) fn snapshot_at(&self, now: Instant) -> (Snapshot, Option<SearchPathRecord>) {
        let record = self
            .record
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let directories = record.as_ref().map_or_else(
            || absolute_directories(std::env::var_os("PATH").as_deref()),
            |entry| entry.directories.clone(),
        );
        let report = record.as_ref().map(|entry| SearchPathRecord {
            source: entry.source,
            age_seconds: U64::new(now.saturating_duration_since(entry.received).as_secs()),
        });
        (
            Snapshot {
                source: self.clone(),
                record,
                directories,
            },
            report,
        )
    }

    /// Whether a record stands.
    #[must_use]
    pub fn has_record(&self) -> bool {
        self.record
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some()
    }

    /// Holds the report lock while a test submits a competing request.
    #[cfg(feature = "testing")]
    pub fn hold_report(&self) -> Option<impl Drop + '_> {
        self.record.try_lock().ok()
    }

    /// A search path whose record holds `directories`, for this crate's own tests and those of the
    /// crates that stand a host up.
    #[cfg(any(test, feature = "testing"))]
    #[must_use]
    pub fn of(directories: Vec<PathBuf>) -> Self {
        let path = Self::new();
        *path.record.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(Record {
            generation: kr_ipc::new_uuid(),
            directories,
            source: SearchPathSource::KrCommand,
            received: Instant::now(),
        }));
        path
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    /// The directory `name` below the root, in this platform's own absolute form: `/name` on Unix
    /// and `C:\name` on Windows, short enough for the byte bound to hold 256 of them.
    fn dir(name: &str) -> PathBuf {
        PathBuf::from(if cfg!(windows) { r"C:\" } else { "/" }).join(name)
    }

    /// A report of `directories`, as the text the daemon is sent, in the order given.
    fn text(directories: &[PathBuf]) -> Vec<String> {
        directories
            .iter()
            .map(|directory| directory.display().to_string())
            .collect()
    }

    #[test]
    fn a_report_is_kept_in_its_order_and_a_second_report_replaces_the_first() {
        let path = SearchPath::new();
        let now = Instant::now();
        let kept = path
            .report_at(&text(&[dir("one"), dir("two")]), now)
            .expect("kept");
        assert_eq!(
            kept,
            Kept {
                kept: 2,
                dropped: 0
            }
        );
        assert_eq!(path.directories(), vec![dir("one"), dir("two")]);
        path.report_at(&text(&[dir("three")]), now).expect("kept");
        assert_eq!(path.directories(), vec![dir("three")]);
    }

    #[test]
    fn an_empty_or_relative_entry_is_dropped_at_the_door() {
        let path = SearchPath::new();
        let kept = path
            .report_at(
                &text(&[
                    PathBuf::new(),
                    PathBuf::from("relative/bin"),
                    PathBuf::from("./bin"),
                    dir("one"),
                ]),
                Instant::now(),
            )
            .expect("kept");
        assert_eq!(
            kept,
            Kept {
                kept: 1,
                dropped: 3
            }
        );
        assert_eq!(path.directories(), vec![dir("one")]);
    }

    #[test]
    fn a_report_over_either_bound_is_refused_whole_and_the_record_stands() {
        let path = SearchPath::new();
        let now = Instant::now();
        let entries = |count: usize| -> Vec<String> {
            text(
                &(0..count)
                    .map(|index| dir(&format!("d{index}")))
                    .collect::<Vec<_>>(),
            )
        };
        // One directory of exactly `bytes` bytes, in the platform's absolute form.
        let of_bytes = |bytes: usize| -> Vec<String> {
            let root = text(&[dir("")]).remove(0);
            vec![format!("{root}{}", "a".repeat(bytes - root.len()))]
        };
        path.report_at(&text(&[dir("one")]), now).expect("kept");
        let later = now + Duration::from_secs(3);
        let held = path.view_at(later);

        // A refusal leaves the directories and the record's facts as they were.
        let many = entries(MAX_SEARCH_PATH_ENTRIES + 1);
        assert_eq!(path.report_at(&many, now), Err(Refused::TooManyEntries));
        assert_eq!(path.view_at(later), held, "an entry count over the bound");
        let long = of_bytes(MAX_SEARCH_PATH_BYTES + 1);
        assert_eq!(path.report_at(&long, now), Err(Refused::TooManyBytes));
        assert_eq!(path.view_at(later), held, "a byte count over the bound");

        // The bounds themselves are kept: the entry bound and the exact byte limit.
        let at_the_bound = entries(MAX_SEARCH_PATH_ENTRIES);
        assert!(path.report_at(&at_the_bound, now).is_ok());
        assert_eq!(path.directories().len(), MAX_SEARCH_PATH_ENTRIES);
        let exact = of_bytes(MAX_SEARCH_PATH_BYTES);
        assert_eq!(
            path.report_at(&exact, now),
            Ok(Kept {
                kept: 1,
                dropped: 0
            })
        );
        assert_eq!(path.directories().len(), 1);
    }

    #[test]
    fn the_record_says_its_age_and_none_stands_before_a_report() {
        let path = SearchPath::new();
        let now = Instant::now();
        assert!(!path.has_record());
        assert_eq!(path.view_at(now).1, None);
        path.report_at(&text(&[dir("one")]), now).expect("kept");
        let later = now + Duration::from_secs(90);
        let (directories, record) = path.view_at(later);
        let record = record.expect("a record stands");
        assert_eq!(record.age_seconds, U64::new(90));
        assert_eq!(record.source, SearchPathSource::KrCommand);
        assert_eq!(directories, vec![dir("one")]);
    }

    /// One view is the directories and the facts of ONE report: a second report replaces both, and
    /// where none stands the view is the daemon's own directories and no record.
    #[test]
    fn a_view_holds_the_directories_and_the_facts_of_one_report() {
        let path = SearchPath::new();
        let now = Instant::now();
        let (own, none) = path.view_at(now);
        assert_eq!(none, None);
        assert_eq!(own, path.directories());
        path.report_at(&text(&[dir("one")]), now).expect("kept");
        let later = now + Duration::from_secs(10);
        path.report_at(&text(&[dir("two"), dir("three")]), later)
            .expect("kept");
        let (directories, record) = path.view_at(later + Duration::from_secs(5));
        assert_eq!(directories, vec![dir("two"), dir("three")]);
        assert_eq!(
            record.expect("a record stands").age_seconds,
            U64::new(5),
            "the facts are those of the second report"
        );
    }

    /// The daemon's own `PATH`, where no record stands, is held to the rule the record is held to:
    /// an empty or relative entry names a place that depends on where the daemon happens to be, so
    /// it is dropped.
    #[cfg(unix)]
    #[test]
    fn an_empty_or_relative_entry_of_the_daemons_own_path_is_dropped() {
        let own = std::env::join_paths(["", "relative/bin", "/opt/one", "./bin", "/opt/two"])
            .expect("a path value");
        assert_eq!(
            absolute_directories(Some(own.as_os_str())),
            vec![PathBuf::from("/opt/one"), PathBuf::from("/opt/two")]
        );
        assert_eq!(absolute_directories(None), Vec::<PathBuf>::new());
    }

    #[test]
    fn a_clone_shares_the_record() {
        let path = SearchPath::new();
        let other = path.clone();
        path.report_at(&text(&[dir("one")]), Instant::now())
            .expect("kept");
        assert!(other.has_record());
        assert_eq!(other.directories(), vec![dir("one")]);
    }
    #[test]
    fn setup_never_blocks_a_report_under_registration() {
        let path = SearchPath::new();
        let now = Instant::now();
        let (snapshot, _) = path.snapshot_at(now);
        assert_eq!(
            snapshot.while_current(|| path.report_at(&[], now)),
            Ok(Some(Err(Refused::Busy)))
        );
        assert!(path.report_at(&[], now).is_ok());
        assert_eq!(snapshot.while_current(|| true), Ok(None));
        let (empty, _) = path.snapshot_at(now);
        let later = now + Duration::from_secs(12);
        path.report_at(&[], later).expect("refresh");
        assert_eq!(empty.while_current(|| true), Ok(Some(true)));
        let (refreshed, report) = path.snapshot_at(later);
        assert_eq!(refreshed.generation(), empty.generation());
        assert_eq!(report.expect("refreshed").age_seconds, U64::new(0));
        path.report_at(&text(&[dir("one")]), later)
            .expect("changed");
        path.report_at(&[], later).expect("back");
        assert_eq!(empty.while_current(|| true), Ok(None));
    }

    /// The wall clock's seconds since 1970, now.
    fn wall_seconds() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("the clock is after 1970")
            .as_secs()
    }

    /// Writes a file of the shape the daemon keeps, by hand, as the daemon writes its own.
    fn write_kept(state: &Path, version: u32, directories: &[&str], received_at: u64) {
        let bytes = serde_json::json!({
            "version": version,
            "directories": directories,
            "received_at": received_at,
        })
        .to_string();
        kr_ipc::paths::write_owner_only_file(&state.join(FILE_NAME), bytes.as_bytes())
            .expect("the file is written");
    }

    /// A restart keeps the last report: the first start has none, the second has the report of the
    /// first, and a later report replaces the file whole.
    #[test]
    fn a_report_is_kept_across_a_restart() {
        let state = kr_ipc::testing::PrivateTempDir::create();
        let first = SearchPath::kept_in(state.path());
        assert!(!first.has_record(), "no file, no record");
        first
            .report_at(&text(&[dir("one"), dir("two")]), Instant::now())
            .expect("kept");
        drop(first);
        let second = SearchPath::kept_in(state.path());
        assert!(second.has_record());
        assert_eq!(second.directories(), vec![dir("one"), dir("two")]);
        second
            .report_at(&text(&[dir("three")]), Instant::now())
            .expect("kept");
        let third = SearchPath::kept_in(state.path());
        assert_eq!(
            third.directories(),
            vec![dir("three")],
            "a later report replaced the earlier whole"
        );
    }

    /// What the doctor shows after a restart is the time since the report on the wall clock, not
    /// the time since the start; a report dated after now, the clock having been set back, is of
    /// this moment.
    #[test]
    fn the_age_after_a_restart_is_the_time_since_the_report() {
        let state = kr_ipc::testing::PrivateTempDir::create();
        write_kept(state.path(), RECORD_VERSION, &["/one"], wall_seconds() - 90);
        let age = SearchPath::kept_in(state.path())
            .view_at(Instant::now())
            .1
            .expect("the kept report stands")
            .age_seconds
            .get();
        assert!(
            (90..100).contains(&age),
            "the report is ninety seconds old: {age}"
        );

        write_kept(
            state.path(),
            RECORD_VERSION,
            &["/one"],
            wall_seconds() + 3600,
        );
        let age = SearchPath::kept_in(state.path())
            .view_at(Instant::now())
            .1
            .expect("the kept report stands")
            .age_seconds
            .get();
        assert!(age < 5, "an age is never negative: {age}");
    }

    /// A file is read as the report reads: relative entries are dropped, and a file that cannot be
    /// used leaves no record and stays as it is until a report replaces it.
    #[test]
    fn a_kept_file_that_cannot_be_used_leaves_no_record_until_a_report_replaces_it() {
        let state = kr_ipc::testing::PrivateTempDir::create();
        let file = state.path().join(FILE_NAME);

        write_kept(
            state.path(),
            RECORD_VERSION,
            &["relative/bin", "/one", ""],
            1,
        );
        assert_eq!(
            SearchPath::kept_in(state.path()).directories(),
            vec![PathBuf::from("/one")],
            "an entry that is not absolute is dropped as it is from a report"
        );

        write_kept(state.path(), RECORD_VERSION + 1, &["/one"], 1);
        let before = std::fs::read(&file).expect("the file stands");
        assert!(!SearchPath::kept_in(state.path()).has_record());
        assert_eq!(std::fs::read(&file).expect("still there"), before);

        kr_ipc::paths::write_owner_only_file(&file, b"not a record").expect("written");
        assert!(!SearchPath::kept_in(state.path()).has_record());
        let too_many: Vec<String> = (0..=MAX_SEARCH_PATH_ENTRIES)
            .map(|index| format!("/d{index}"))
            .collect();
        let too_many: Vec<&str> = too_many.iter().map(String::as_str).collect();
        write_kept(state.path(), RECORD_VERSION, &too_many, 1);
        assert!(
            !SearchPath::kept_in(state.path()).has_record(),
            "a file over the bounds of a report is not read"
        );

        let path = SearchPath::kept_in(state.path());
        path.report_at(&text(&[dir("two")]), Instant::now())
            .expect("kept");
        assert_eq!(
            SearchPath::kept_in(state.path()).directories(),
            vec![dir("two")],
            "the report replaced the file that could not be read"
        );
    }

    /// A report that is refused changes nothing, the file included.
    #[test]
    fn a_refused_report_leaves_the_kept_file_as_it_was() {
        let state = kr_ipc::testing::PrivateTempDir::create();
        let path = SearchPath::kept_in(state.path());
        path.report_at(&text(&[dir("one")]), Instant::now())
            .expect("kept");
        let before = std::fs::read(state.path().join(FILE_NAME)).expect("the file stands");
        let many: Vec<String> = (0..=MAX_SEARCH_PATH_ENTRIES)
            .map(|index| text(&[dir(&format!("d{index}"))]).remove(0))
            .collect();
        assert_eq!(
            path.report_at(&many, Instant::now()),
            Err(Refused::TooManyEntries)
        );
        assert_eq!(
            std::fs::read(state.path().join(FILE_NAME)).expect("still there"),
            before
        );
    }

    /// The host's own search path keeps its report in the environment's state directory, and the
    /// one a test makes keeps none.
    #[test]
    fn the_host_keeps_its_report_in_the_state_directory() {
        let state = kr_ipc::testing::PrivateTempDir::create();
        let host = crate::catalogue::native_bridge::BridgeHost::discover(state.path());
        host.search_path
            .report_at(&text(&[dir("one")]), Instant::now())
            .expect("kept");
        assert!(state.path().join(FILE_NAME).exists());
        let quiet = kr_ipc::testing::PrivateTempDir::create();
        let path = SearchPath::new();
        path.report_at(&text(&[dir("one")]), Instant::now())
            .expect("kept");
        assert!(
            std::fs::read_dir(quiet.path())
                .expect("a directory")
                .next()
                .is_none()
        );
    }
}
