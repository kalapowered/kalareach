//! The search path this daemon looks for programs on.
//!
//! The daemon keeps one record of the person's search path in memory: the absolute directories in
//! their order, where the report came from and when it came. A `kr` command that the user ran
//! reports it, and a later report replaces the earlier whole. The record is never written to
//! disk, so a restart forgets it.
//!
//! [`SearchPath::directories`] is the one place a search path comes from. The doctor's report of
//! command integrations, its launch probes, the native bridge's version check and the look for
//! agent programs all read it: the record's directories where a record stands, and otherwise the
//! directories of the daemon's own `PATH`. Relative and empty entries are dropped in both cases,
//! because a relative entry names a place that depends on where the daemon happens to be.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use kr_protocol::agent_programs::{
    MAX_SEARCH_PATH_BYTES, MAX_SEARCH_PATH_ENTRIES, SearchPathRecord, SearchPathSource,
};
use kr_protocol::scalars::U64;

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

/// The daemon's record of the person's search path. A clone shares the record.
#[derive(Clone, Debug, Default)]
pub struct SearchPath {
    record: Arc<Mutex<Option<Arc<Record>>>>,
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
    /// A search path with no record, which reads the daemon's own `PATH`.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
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
}
