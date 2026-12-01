//! The journal's file: one for each invocation, every row written through to the disk before the
//! step it protects, and read back after a crash.
//!
//! A row is framed (a length, the bytes, a checksum), appended in one write to a file opened to
//! write through, and flushed before [`Journal::append`] returns. A write that fails leaves the
//! journal closed to further rows: a torn tail is cut away when the file is taken up again, and the
//! rows before it stand. The order the rows may come in is the [`Tracker`]'s: a row out of order is
//! refused here and never reaches the file.

use std::fs::{File, OpenOptions};
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::os::windows::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_WRITE_THROUGH, FILE_SHARE_READ};

use crate::filekey::FileKey;
use crate::journal::framing::{self, FramingError};
use crate::journal::limits::MAX_FILE;
use crate::journal::replay::{self, Applied, Invocation, OrderError, Reading, Standing, Tracker};
use crate::journal::rows::{RootName, Row};

use super::launch::{InvocationId, ResumePermit, SuspendedChild};
use super::root::{RootError, RootRows};

/// Seams for the test build.
#[cfg(feature = "testing")]
pub mod testing {
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use super::{InvocationId, Journal, JournalError, Tracker};

    static FAIL_NEXT_WRITE: AtomicBool = AtomicBool::new(false);
    static FAIL_NEXT_FLUSH: AtomicBool = AtomicBool::new(false);
    static WRITES: AtomicUsize = AtomicUsize::new(0);
    static SYNCS: AtomicUsize = AtomicUsize::new(0);

    /// Makes the next write of rows fail, after the tracker has taken them, as a full disk would:
    /// none of the rows reaches the file.
    pub fn fail_next_write() {
        FAIL_NEXT_WRITE.store(true, Ordering::SeqCst);
    }

    /// Makes the next flush of rows fail, after the tracker has taken them and the write has landed,
    /// as a disk that fails to flush would: the rows are in the file and the journal is closed.
    pub fn fail_next_flush() {
        FAIL_NEXT_FLUSH.store(true, Ordering::SeqCst);
    }

    pub(super) fn fail_write() -> std::io::Result<()> {
        if FAIL_NEXT_WRITE.swap(false, Ordering::SeqCst) {
            return Err(std::io::Error::other("a write failed, as a case asked"));
        }
        Ok(())
    }

    pub(super) fn fail_flush() -> std::io::Result<()> {
        if FAIL_NEXT_FLUSH.swap(false, Ordering::SeqCst) {
            return Err(std::io::Error::other("a flush failed, as a case asked"));
        }
        Ok(())
    }

    pub(super) fn count_write() {
        WRITES.fetch_add(1, Ordering::SeqCst);
    }

    pub(super) fn count_sync() {
        SYNCS.fetch_add(1, Ordering::SeqCst);
    }

    /// How many times a journal has written rows to its file and flushed them, in this process.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct FileCalls {
        /// Writes of rows.
        pub writes: usize,
        /// Flushes of rows.
        pub syncs: usize,
    }

    /// The counts so far. A case reads them before and after the call it watches and compares the
    /// difference; the counts are shared by every journal of the process, so such a case runs alone.
    #[must_use]
    pub fn file_calls() -> FileCalls {
        FileCalls {
            writes: WRITES.load(Ordering::SeqCst),
            syncs: SYNCS.load(Ordering::SeqCst),
        }
    }

    /// Makes the journal of an invocation whose tracker holds the rows of objects to `limit` bytes,
    /// so that a case reaches the refusal of a row for want of room with a few rows.
    ///
    /// # Errors
    ///
    /// Returns an error when the file cannot be made.
    pub fn create_with_budget(
        dir: &Path,
        invocation: InvocationId,
        limit: usize,
    ) -> Result<Journal, JournalError> {
        let mut journal = Journal::create(dir, invocation)?;
        journal.tracker = Tracker::bounded(limit);
        Ok(journal)
    }

    /// Sets the length of the journal's file without a row, as a file that something else made
    /// longer than the rows the journal knows would be.
    ///
    /// # Errors
    ///
    /// Returns the platform's error when the length cannot be set.
    pub fn set_file_length(journal: &super::Journal, length: u64) -> std::io::Result<()> {
        journal.file.set_len(length)
    }
}

/// The extension of a journal file.
const EXTENSION: &str = "journal";

/// Why a row was not written, or a file could not be taken up.
#[derive(Debug, thiserror::Error)]
pub enum JournalError {
    /// The journal's directory could not be listed, or a file in it could not be made, opened,
    /// read, written or flushed.
    // text: journal-1
    #[error("the journal's directory or a file in it: {0}")]
    Io(#[from] std::io::Error),
    /// The row could not be framed.
    #[error("the row could not be framed: {0}")]
    Framing(#[from] FramingError),
    /// The row may not come now.
    #[error("the row is out of order: {0}")]
    Order(#[from] OrderError),
    /// The child belongs to another invocation than this journal's.
    #[error("the child belongs to another invocation than this journal's")]
    OtherChild,
    /// The journal already says what the row says, so the row was not written. This is not a
    /// failure: the caller goes on.
    #[error("the journal already says this, so the row was not written")]
    AlreadyRecorded,
    /// The journal already says what the row says about the state, and the row has other content
    /// (another person's acceptance, another reason, another count), so the row was not written.
    /// The caller does not take it as recorded.
    #[error("the journal already says this with other content, so the row was not written")]
    DiffersFromRecorded,
    /// An earlier write failed, so no row is written until the file is taken up again.
    #[error("an earlier row could not be written, so the journal takes no more")]
    Closed,
    /// The file cannot be taken up again.
    #[error("the journal cannot be taken up: {0}")]
    Unusable(String),
}

/// Why a group of rows was not written whole.
#[derive(Debug)]
pub enum GroupError {
    /// A row may not come: the rows before it, `taken` of them, are on the disk, the row and those
    /// after it are not, and the journal is open.
    Refused {
        /// How many rows of the group are durable: the position of the refused row, counted from
        /// zero.
        taken: usize,
        /// Why the row was refused.
        error: JournalError,
    },
    /// The journal is closed, or the file's length could not be read, or a write or flush failed:
    /// nothing of the group is known to be durable. The journal is closed after a failed write or
    /// flush and stays open after a failed read of the length.
    Failed(JournalError),
}

impl GroupError {
    /// The error of the row or of the file.
    #[must_use]
    pub fn error(&self) -> &JournalError {
        match self {
            GroupError::Refused { error, .. } | GroupError::Failed(error) => error,
        }
    }
}

impl std::fmt::Display for GroupError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self.error(), formatter)
    }
}

impl std::error::Error for GroupError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.error())
    }
}

/// Proof that a row is on the disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DurableRow {
    /// How many rows the file holds, this one included.
    pub rows: usize,
}

/// The open journal of one invocation.
pub struct Journal {
    file: File,
    path: PathBuf,
    invocation: InvocationId,
    tracker: Tracker,
    rows: usize,
    closed: bool,
}

/// The file's name for an invocation.
#[must_use]
pub fn file_name(invocation: InvocationId) -> String {
    format!("{}.{EXTENSION}", hex::encode(invocation.0))
}

/// Reads a journal file, at most one byte more than the limit: the reader sees from the excess that
/// the file is too long and leaves the rest unread.
fn read_bounded(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_FILE as u64 + 1)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn open(path: &Path, create: bool) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options
        .write(true)
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_WRITE_THROUGH);
    if create {
        options.create_new(true);
    }
    options.open(path)
}

impl Journal {
    /// Makes the journal of an invocation in the directory. The file must not exist.
    ///
    /// # Errors
    ///
    /// Returns an error when the file cannot be made.
    pub fn create(dir: &Path, invocation: InvocationId) -> Result<Journal, JournalError> {
        let path = dir.join(file_name(invocation));
        let file = open(&path, true)?;
        Ok(Journal {
            file,
            path,
            invocation,
            tracker: Tracker::new(),
            rows: 0,
            closed: false,
        })
    }

    /// Takes up the journal of an invocation that did not end, cutting away a torn tail so that the
    /// rows that follow are read back, and returns what the file said.
    ///
    /// # Errors
    ///
    /// Returns an error when the file cannot be read, holds no row, or is damaged or out of order.
    pub fn resume(
        dir: &Path,
        invocation: InvocationId,
        current_boot: &str,
    ) -> Result<(Journal, Invocation), JournalError> {
        let path = dir.join(file_name(invocation));
        let bytes = read_bounded(&path)?;
        let id = hex::encode(invocation.0);
        let found = match replay::read_file(&id, &bytes, current_boot) {
            Reading::MadeNothing => {
                return Err(JournalError::Unusable("the file holds no row".to_owned()));
            }
            Reading::Invocation(found) => *found,
        };
        if found.standing == Standing::Unreadable {
            return Err(JournalError::Unusable(
                found
                    .damage
                    .clone()
                    .unwrap_or_else(|| "the file is damaged".to_owned()),
            ));
        }
        let mut file = open(&path, false)?;
        file.set_len(found.valid_len as u64)?;
        file.seek(SeekFrom::End(0))?;
        file.sync_all()?;
        let journal = Journal {
            file,
            path,
            invocation,
            tracker: found.tracker.clone().into_writer(),
            rows: found.rows.len(),
            closed: false,
        };
        Ok((journal, found))
    }

    /// The file's path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// What the rows written so far say.
    ///
    /// # Errors
    ///
    /// Returns [`JournalError::Closed`] after a write failed: the tracker had taken the row that
    /// was not written, so it may be ahead of the file, and the file is read again to know what it
    /// says.
    pub fn tracker(&self) -> Result<&Tracker, JournalError> {
        if self.closed {
            return Err(JournalError::Closed);
        }
        Ok(&self.tracker)
    }

    /// Writes a row through to the disk. The step the row protects comes after this returns.
    ///
    /// # Errors
    ///
    /// Returns an error, and writes nothing, when the row may not come now, is over a cap or would
    /// pass the file's budget (the caller then records a leftover), or is already recorded; and an
    /// error, with the journal closed, when the write or the flush fails.
    pub fn append(&mut self, row: &Row) -> Result<DurableRow, JournalError> {
        if self.closed {
            return Err(JournalError::Closed);
        }
        if let Row::Begin { invocation, .. } = row
            && *invocation != hex::encode(self.invocation.0)
        {
            return Err(OrderError::Order("the row begins another invocation".to_owned()).into());
        }
        let framed = framing::encode(&row.to_bytes())?;
        // The bound the reader reads up to is held here too, on the file itself and whatever the
        // tracker believes it holds: a row that would take the file past it is not written.
        let length = self.file.metadata()?.len();
        if length.saturating_add(framed.len() as u64) > MAX_FILE as u64 {
            return Err(OrderError::NoRoom(
                "the journal's file would be longer than the journal reads, so no more rows are written"
                    .to_owned(),
            )
            .into());
        }
        // The tracker is not copied for each row: a refused row changes nothing, and a row that
        // was applied and then not written closes the journal, which is taken up again from the
        // file before any row is written (the tracker of a closed journal may be ahead of the file
        // by that one row).
        match self.tracker.apply(row)? {
            Applied::Written => {}
            Applied::AlreadyRecorded => return Err(JournalError::AlreadyRecorded),
            Applied::Differs => return Err(JournalError::DiffersFromRecorded),
        }
        if let Err(error) = self.flush(&framed) {
            self.closed = true;
            return Err(error.into());
        }
        self.rows += 1;
        Ok(DurableRow { rows: self.rows })
    }

    /// Writes framed rows to the file in one write and flushes them to the disk.
    fn flush(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        #[cfg(feature = "testing")]
        testing::count_write();
        #[cfg(feature = "testing")]
        testing::fail_write()?;
        self.file.write_all(bytes)?;
        #[cfg(feature = "testing")]
        testing::count_sync();
        #[cfg(feature = "testing")]
        testing::fail_flush()?;
        self.file.sync_all()
    }

    /// Writes a group of rows through to the disk in one write and one flush. The step the rows
    /// protect comes after this returns. A group the caller cuts is as long as the caller makes it:
    /// the file's bound holds, and nothing else limits it.
    ///
    /// Each row meets the checks of [`Journal::append`] in order, the file's bound counting the
    /// bytes of the rows before it in the group. A row that may not come ends the group there: the
    /// rows before it are written and flushed, and the error says how many they are. An empty group
    /// writes nothing and returns the rows the file already holds.
    ///
    /// # Errors
    ///
    /// Returns [`GroupError::Refused`], with the journal open, when a row may not come, is over a
    /// cap, would pass the file's bound or would pass the file's budget (the caller then records a
    /// leftover), or is already recorded; the rows before it are durable and it and those after it
    /// are not. Returns [`GroupError::Failed`] when the journal is closed, when the file's length
    /// cannot be read (the journal stays open and nothing is written), and, with the journal closed,
    /// when the write or the flush fails: then nothing of the group is known to be durable, and the
    /// journal is taken up again from its file.
    pub fn append_group(&mut self, rows: &[Row]) -> Result<DurableRow, GroupError> {
        if self.closed {
            return Err(GroupError::Failed(JournalError::Closed));
        }
        if rows.is_empty() {
            return Ok(DurableRow { rows: self.rows });
        }
        let length = self
            .file
            .metadata()
            .map_err(|error| GroupError::Failed(error.into()))?
            .len();
        let mut buffer = Vec::new();
        let mut taken = 0;
        let mut refusal = None;
        for row in rows {
            match self.admit(row, length + buffer.len() as u64) {
                Ok(framed) => {
                    buffer.extend_from_slice(&framed);
                    taken += 1;
                }
                Err(error) => {
                    refusal = Some(error);
                    break;
                }
            }
        }
        if !buffer.is_empty() {
            if let Err(error) = self.flush(&buffer) {
                self.closed = true;
                return Err(GroupError::Failed(error.into()));
            }
            self.rows += taken;
        }
        match refusal {
            Some(error) => Err(GroupError::Refused { taken, error }),
            None => Ok(DurableRow { rows: self.rows }),
        }
    }

    /// Lets a row into the journal and has the tracker take it, and returns the row's framed bytes.
    /// `length` is the file's length with the framed bytes of the rows already taken in the group.
    fn admit(&mut self, row: &Row, length: u64) -> Result<Vec<u8>, JournalError> {
        if let Row::Begin { invocation, .. } = row
            && *invocation != hex::encode(self.invocation.0)
        {
            return Err(OrderError::Order("the row begins another invocation".to_owned()).into());
        }
        let framed = framing::encode(&row.to_bytes())?;
        // The bound the reader reads up to is held here too, on the file itself and whatever the
        // tracker believes it holds: a row that would take the file past it is not written.
        if length.saturating_add(framed.len() as u64) > MAX_FILE as u64 {
            return Err(OrderError::NoRoom(
                "the journal's file would be longer than the journal reads, so no more rows are written"
                    .to_owned(),
            )
            .into());
        }
        // The tracker is not copied for each row: a refused row changes nothing, and rows that were
        // applied and then not written close the journal, which is taken up again from the file
        // before any row is written (the tracker of a closed journal may be ahead of the file by
        // the rows of one group).
        match self.tracker.apply(row)? {
            Applied::Written => Ok(framed),
            Applied::AlreadyRecorded => Err(JournalError::AlreadyRecorded),
            Applied::Differs => Err(JournalError::DiffersFromRecorded),
        }
    }

    /// Writes the primary child's row and, once it is durable, makes the leave to resume that child.
    ///
    /// # Errors
    ///
    /// Returns an error when the child belongs to another invocation, and nothing is written; and
    /// an error when the row is not durable, and no leave is made.
    pub fn append_process_started(
        &mut self,
        child: &SuspendedChild,
    ) -> Result<ResumePermit, JournalError> {
        if child.invocation() != Some(self.invocation) {
            return Err(JournalError::OtherChild);
        }
        self.append(&Row::ProcessStarted {
            pid: child.pid,
            creation_time: child.creation_time,
        })?;
        Ok(ResumePermit::for_invocation(self.invocation, child))
    }
}

impl Journal {
    /// Makes the leave to resume a reader child: one of the children that read the configuration
    /// and the repository for the invocation before its primary child runs. **Nothing is written:**
    /// a reader changes nothing on the tree, and the end of every child of the invocation is
    /// proved by its logon session, which the first row records.
    ///
    /// # Errors
    ///
    /// Returns an error when the child belongs to another invocation, when an earlier write failed,
    /// and when the rows say a reader may not start now: the private root is not made, or the
    /// primary child, the end of the job or a release is recorded.
    pub fn permit_for_reader(&self, child: &SuspendedChild) -> Result<ResumePermit, JournalError> {
        if child.invocation() != Some(self.invocation) {
            return Err(JournalError::OtherChild);
        }
        if self.closed {
            return Err(JournalError::Closed);
        }
        self.tracker.reader_may_start()?;
        Ok(ResumePermit::for_invocation(self.invocation, child))
    }
}

impl RootRows for Journal {
    fn intent(&mut self, name: &RootName) -> Result<(), RootError> {
        self.append(&Row::RootIntent { name: name.clone() })
            .map(|_| ())
            .map_err(|error| RootError::Journal(error.to_string()))
    }

    fn made(&mut self, name: &RootName, key: &FileKey) -> Result<(), RootError> {
        self.append(&Row::RootMade {
            name: name.clone(),
            key: *key,
        })
        .map(|_| ())
        .map_err(|error| RootError::Journal(error.to_string()))
    }

    fn removed(&mut self) -> Result<(), RootError> {
        self.append(&Row::RootRemoved)
            .map(|_| ())
            .map_err(|error| RootError::Journal(error.to_string()))
    }
}

/// Reads every journal in the directory (each up to a bound) and returns the invocations that recovery
/// has something to do with: those that did not end, those that ended with a leftover that holds the
/// tree's slot, those whose end is not proved, those whose file cannot be read, and those that
/// ended with a leftover of the private root that the sweep still carries (their tree's slot is
/// free). A file whose first row is missing made nothing and is left out. `current_boot` is the
/// boot marker now, which each invocation's own is compared with.
///
/// # Errors
///
/// Returns an error when the directory cannot be listed or a file cannot be read.
pub fn replay(dir: &Path, current_boot: &str) -> Result<Vec<Invocation>, JournalError> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.extension().and_then(|e| e.to_str()) != Some(EXTENSION) {
            continue;
        }
        let Some(id) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let bytes = read_bounded(&path)?;
        if let Reading::Invocation(invocation) = replay::read_file(id, &bytes, current_boot)
            && invocation.needs_recovery()
        {
            found.push(*invocation);
        }
    }
    found.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(found)
}
