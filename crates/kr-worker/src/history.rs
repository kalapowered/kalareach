//! Retained terminal output: a resident window and an indexed spool behind it.
//!
//! Output is a byte stream with one monotonically increasing cursor. A client subscribes from a
//! cursor and the worker serves everything after it, so a reconnecting attachment can ask for
//! exactly what it missed.
//!
//! What the worker cannot do is keep everything. Section 8 puts a resident cache of 8 MiB per
//! session on the in-memory side, and section 24 makes the rest a bounded indexed spool. So there
//! are two layers: a ring in memory, and fixed-size segment files on disk named by the cursor they
//! start at. When the spool passes its own bound the oldest segments are deleted, and the range
//! they held becomes a **gap**.
//!
//! A gap is reported, never smoothed over. A page that cannot start where the caller asked says
//! so and names the range it lost; a client that receives one discards its partial state and
//! installs a fresh snapshot. Returning a shorter page as though it were complete would leave the
//! client's screen silently wrong.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use kr_protocol::recovery::{
    HistoryGap, HistoryGapCause, HistoryPageResult, MAX_HISTORY_PAGE_BYTES,
};
use kr_protocol::scalars::{Bytes, Nullable, TimestampMs, U64};

use crate::output_times::TimeIndex;
use crate::persistence::retention::{Eviction, OutputRetention, Pressure, RetentionLimit};

use crate::error::{Result, WorkerError};

/// A stop in the next write the output ingest makes to the spool with the session let go, for this
/// host's own tests. Compiled away in every shipped build.
///
/// A test cannot otherwise stand in the one moment a session's output waits on the disk: the file
/// has taken the call and has not answered it.
#[cfg(feature = "testing")]
#[derive(Clone, Debug, Default)]
pub(crate) struct SpoolPause(std::sync::Arc<std::sync::Mutex<Option<ArmedPause>>>);

/// The ends of an armed pause: the one that says a write has arrived, and the one that lets it go.
#[cfg(feature = "testing")]
type ArmedPause = (
    tokio::sync::oneshot::Sender<()>,
    std::sync::mpsc::Receiver<()>,
);

#[cfg(feature = "testing")]
impl SpoolPause {
    /// Arms the pause, and returns the end that says a write has arrived and the end that lets it
    /// go.
    pub(crate) fn arm(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        let (arrived, watch) = tokio::sync::oneshot::channel();
        let (release, go) = std::sync::mpsc::channel();
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((arrived, go));
        (watch, release)
    }

    /// Waits here, where a pause is armed. It fires once.
    pub(crate) fn wait(&self) {
        let armed = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some((arrived, go)) = armed {
            let _ = arrived.send(());
            let _ = go.recv();
        }
    }
}

/// The resident history cache of one session, in bytes.
pub const DEFAULT_RESIDENT_BYTES: usize = 8 * 1024 * 1024;

/// One interval of the resident window, and when its output arrived.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ResidentMark {
    /// The cursor this interval starts at.
    cursor: u64,
    /// When the interval began, which is what bounds how long it may go on for.
    started_at_ms: u64,
    /// When the newest byte in it arrived, which is what expiry reads.
    last_at_ms: u64,
}

/// How much of a session's retained output a reader may be served.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    /// All of it, whether or not the time it was produced at is known.
    Whole,
    /// The output from this cursor on, and none before it.
    From(u64),
    /// None of the output that exists: the reader reaches only what is produced after `end`.
    Nothing {
        /// The cursor after the last byte of output when the reader's reach was worked out.
        end: u64,
    },
}

/// Whether a reader of retained output is given what a terminal takes for a file or a picture, and
/// the text of what the live policy delivers to the attachment that holds the input lease alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Files {
    /// The output as it was written.
    Served,
    /// The output with each control string of the extension class or the side-effect class, and
    /// each whose payload a terminal could frame differently from the engine, replaced by NUL, byte
    /// for byte, so that no cursor moves, and with no sequence that has begun and not ended:
    /// nothing yet says what it is.
    Withheld,
}

/// What discarding a session's retained output took, and what it could not.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Discarded {
    /// Bytes of retained output that went.
    pub bytes: u64,
    /// Spool segments that went.
    pub segments: u64,
    /// Why some of it is still there, when some of it is.
    pub left_behind: Option<String>,
}

/// What a reader of the retained range is told ([`OutputHistory::standing`]).
#[derive(Clone, Copy, Debug)]
struct Standing {
    /// Whether the history is read as it stands once an owed discard is done.
    discarded: bool,
    /// The oldest cursor that is served.
    oldest: u64,
    /// The cursor the spool stopped at, while it has stopped.
    suspended_at: Option<u64>,
}

/// How coarse the resident window's own record of when its output arrived is.
///
/// One mark per minute bounds the record at a few entries for a window of any size, and bounds
/// how much output past the retention period the window can still be serving to one minute of it.
pub const RESIDENT_MARK_MS: u64 = 60 * 1000;

/// How long one spool segment accepts output before the next one starts.
///
/// It bounds how far a segment's oldest byte can be behind its newest, which is what stops a
/// session that produces a line an hour from holding a week of output in a segment retention
/// would never collect.
pub const SEGMENT_ROTATION_MS: u64 = 60 * 60 * 1000;

/// How many evictions a session remembers the reason for.
///
/// A reader is told which bound took the range it asked for, and the answer is only useful while
/// anything before it is still retained. A small number is enough, and it keeps the record from
/// growing on a host that evicts often.
pub const MAX_RECORDED_EVICTIONS: usize = 32;

/// How a session's spool is laid out on disk.
///
/// Eviction works in whole segments, so the segment size decides how coarse the retained boundary
/// is: a smaller segment loses less history when the bound is reached, and a larger one keeps the
/// directory small. How many segments a session has is bounded by the capacity for a session
/// producing output steadily, and by [`SEGMENT_ROTATION_MS`] and the retention period for one
/// producing a little at a time: an hour's rotation over seven days is at most 168 mostly empty
/// segments before age collection takes them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpoolLayout {
    /// Bytes one segment holds before the next one starts.
    pub segment_bytes: u64,
    /// The bound on the whole spool.
    pub capacity_bytes: u64,
}

impl SpoolLayout {
    /// The layout a session uses unless it is configured otherwise.
    ///
    /// The capacity is section 20's per-session cap, so the bound holds between maintenance
    /// passes as well as at them: a session that produced a gigabyte in a minute would otherwise
    /// keep every byte of it until the next tick. The host-wide bound cannot be kept by a layout
    /// constant at all, because nothing accounts for a write against what the other sessions have
    /// already spent; it is applied by the maintenance tick reading the whole spool directory, so
    /// the host-wide total can stand over that bound between two ticks.
    pub const DEFAULT: Self = Self {
        segment_bytes: 8 * 1024 * 1024,
        capacity_bytes: crate::persistence::retention::SESSION_CAP_BYTES,
    };

    /// Builds a layout, keeping the segment size within the capacity.
    ///
    /// A segment larger than the capacity could not be written without standing over it, so the
    /// segment is cut to the capacity; and a spool holds at least one byte, because one that could
    /// hold nothing would be a spool that makes room it can never use.
    #[must_use]
    pub const fn new(segment_bytes: u64, capacity_bytes: u64) -> Self {
        let capacity_bytes = if capacity_bytes == 0 {
            1
        } else {
            capacity_bytes
        };
        let segment_bytes = if segment_bytes == 0 {
            1
        } else if segment_bytes > capacity_bytes {
            capacity_bytes
        } else {
            segment_bytes
        };
        Self {
            segment_bytes,
            capacity_bytes,
        }
    }
}

/// The most ranges of retained output [`WithheldStrings`] keeps apart.
///
/// A range costs 16 bytes, and a session that prints one string at every prompt reaches the bound
/// after as many prompts, so it is set well above what a session does in a week of retention.
const MAX_WITHHELD_RANGES: usize = 65_536;

/// Where the retained output holds a control string that no reader of the raw stream may be given
/// as written, as ranges of cursors, oldest first.
///
/// The engine names each such string when it ends, so a range is as long as the string and begins
/// where it did. The ranges are bounded: past the bound the nearer half of the pairs of neighbours
/// become one range each, in one pass, so a stream of one-byte strings costs a constant for each.
/// A pair joined withholds the text between them as well and never less.
#[derive(Debug, Default)]
struct WithheldStrings {
    ranges: VecDeque<(u64, u64)>,
}

/// Whether a pair `gap` apart is joined: it is when it is narrower than the median, or as wide
/// as it while `ties` pairs of that width are still to be joined.
fn joins(gap: u64, median: u64, ties: &mut usize) -> bool {
    if gap < median {
        return true;
    }
    if gap == median && *ties > 0 {
        *ties -= 1;
        return true;
    }
    false
}

impl WithheldStrings {
    /// Notes one range, which begins no earlier than the one noted before it.
    fn note(&mut self, start: u64, end: u64) {
        if start >= end {
            return;
        }
        match self.ranges.back_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => self.ranges.push_back((start, end)),
        }
        if self.ranges.len() > MAX_WITHHELD_RANGES {
            self.join_the_nearest();
        }
    }

    /// Joins the nearer half of the pairs of neighbours: those whose gap is narrower than the
    /// median gap, and, of those exactly as wide as it, the first as many as bring the pairs joined
    /// to half.
    ///
    /// The record is at most about half as long afterwards, and the work of the pass is spread
    /// over the notes it made room for.
    fn join_the_nearest(&mut self) {
        let mut gaps: Vec<u64> = self
            .ranges
            .iter()
            .zip(self.ranges.iter().skip(1))
            .map(|(earlier, later)| later.0.saturating_sub(earlier.1))
            .collect();
        let middle = gaps.len() / 2;
        let median = *gaps.select_nth_unstable(middle).1;
        // Pairs wider than the median stay apart. Of the pairs exactly as wide, only as many are
        // joined as bring the count to half, so a record of evenly spaced strings does not
        // become one range that withholds all the text between them.
        let below = gaps.iter().filter(|&&gap| gap < median).count();
        let mut ties = (middle + 1).saturating_sub(below);
        let mut joined = VecDeque::with_capacity(self.ranges.len() / 2 + 1);
        for &(start, end) in &self.ranges {
            match joined.back_mut() {
                Some((_, last_end))
                    if joins(start.saturating_sub(*last_end), median, &mut ties) =>
                {
                    *last_end = (*last_end).max(end);
                }
                _ => joined.push_back((start, end)),
            }
        }
        self.ranges = joined;
    }

    /// Forgets the ranges that lie wholly before `cursor`, which output no longer holds.
    fn forget_before(&mut self, cursor: u64) {
        while self.ranges.front().is_some_and(|range| range.1 <= cursor) {
            self.ranges.pop_front();
        }
    }

    /// Replaces with NUL what `bytes`, which begins at `from`, holds of a range.
    fn replace_in(&self, from: u64, bytes: &mut [u8]) {
        let end = from.saturating_add(bytes.len() as u64);
        let first = self.ranges.partition_point(|range| range.1 <= from);
        for &(start, stop) in self.ranges.iter().skip(first) {
            if start >= end {
                break;
            }
            let low = usize::try_from(start.max(from) - from).unwrap_or(usize::MAX);
            let high = usize::try_from(stop.min(end) - from).unwrap_or(usize::MAX);
            if let Some(held) = bytes.get_mut(low..high) {
                held.fill(0);
            }
        }
    }
}

/// The retention epoch at the start of a terminal read. Odd epochs withhold output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReadMark(u64);

/// The session changes this under its lock. The terminal thread only samples it.
#[derive(Clone, Debug, Default)]
pub(crate) struct ReadPrivacy(Arc<AtomicU64>);

impl ReadPrivacy {
    pub(crate) fn mark(&self) -> ReadMark {
        ReadMark(self.0.load(Ordering::Acquire))
    }

    fn retaining(&self) -> bool {
        self.mark().0.is_multiple_of(2)
    }

    fn set_retaining(&self, keep: bool) {
        if keep != self.retaining() {
            self.0.fetch_add(1, Ordering::AcqRel);
        }
    }
}

/// Retained output for one session.
#[derive(Debug)]
pub struct OutputHistory {
    resident: VecDeque<u8>,
    resident_capacity: usize,
    resident_start: u64,
    next_cursor: u64,
    spool: Option<Spool>,
    /// The resident window's own record of when its output arrived, oldest first.
    ///
    /// The window is what a session serves when its spool has nothing left, so section 20's seven
    /// days has to reach it as well, and bytes carry no timestamps. Each entry is one interval:
    /// the cursor it starts at, the instant it started and the instant of its *newest* byte. Every
    /// byte in it was written at or before that newest instant, and reading the newest rather
    /// than the oldest is what makes the answer safe: a range is removed only when this host can
    /// say every byte in it had expired.
    ///
    /// A new interval starts once [`RESIDENT_MARK_MS`] has passed *since the interval began*,
    /// not since its last byte. Measuring from the last byte would let one byte a minute extend
    /// one interval for a week, and the whole of it would then be held by the newest byte in it.
    resident_marks: VecDeque<ResidentMark>,
    read_privacy: ReadPrivacy,
    /// A parser span starting before this cursor includes input from an earlier epoch.
    public_from: u64,
    /// The ranges the spool could not take while it was stopped, newest last.
    ///
    /// A stopped spool keeps what it holds and takes nothing more, so the output that arrives
    /// meanwhile is retained only as far as the resident window can keep it within the cap. A
    /// range that ended up held by neither is a range this host lost to its storage rather than to
    /// a bound, and a reader asking for it is told that, even after the spool takes output again.
    unretained: VecDeque<(u64, u64)>,
    /// Why the last retention pass left output it was asked to remove, when it did.
    left_behind: Option<String>,
    /// What retention took, newest last.
    ///
    /// A gap is reported by the cursors a page carries, and those say what is gone. This says
    /// which bound took it, which is what section 20 asks eviction to leave explicit: a person
    /// looking at a gap can tell their own session's size from a busy host.
    evictions: VecDeque<Eviction>,
    /// When the output was produced, where this history keeps that.
    ///
    /// Nothing is recorded while the history is not retaining, and nothing is noted for a range the
    /// history does not hold.
    times: Option<TimeIndex>,
    /// Where the retained output holds a control string no reader of the raw stream may be given
    /// as written.
    withheld: WithheldStrings,
    /// Whether the wall clock could be proved at the last append, which the rows record.
    clock_proven: bool,
    /// What the environment's spools held when they were last measured for the host-wide cap.
    host_reading: Option<HostReading>,
    /// Whether the last pass found the host over its cap and another session holding the lock on
    /// it, so that this one gave up nothing for the cap and is to look again soon.
    awaits_the_host_cap_lock: bool,
    /// Whether a discard of everything retained is owed, so that every reader is told the history
    /// as it stands once the discard is done ([`Self::standing`]).
    ///
    /// The session raises it where it owes the discard: when privacy mode is turned on and the
    /// removal is not finished, when a session opens under privacy mode, and when a session cannot
    /// read whether privacy mode is on. It falls with the discard, or, for a session that could
    /// not read its state and then reads that privacy mode is off, with the history whole.
    discard_owed: bool,
    /// Waited at by a test after the host has been read and before anything is decided from the
    /// reading, so that the passes of several sessions read the same total.
    #[cfg(test)]
    after_host_reading: Option<Arc<std::sync::Barrier>>,
    /// Called by a test just before the lock on the host's cap is taken, so that a pass can be
    /// made to take it after another pass has removed output, holding the reading it made before.
    #[cfg(test)]
    before_host_cap_lock: Option<TestHook>,
    /// Called by a test just before a pass gives up output for a byte cap, so that it can look at
    /// what the pass holds while the output goes.
    #[cfg(test)]
    while_giving_up_for_a_cap: Option<TestHook>,
}

/// A call a test makes at a point of a pass.
#[cfg(test)]
struct TestHook(Arc<dyn Fn() + Send + Sync>);

#[cfg(test)]
impl std::fmt::Debug for TestHook {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("TestHook")
    }
}

/// A measure of what every session on the host retains, and when it was taken.
#[derive(Clone, Copy, Debug)]
struct HostReading {
    at: std::time::Instant,
    /// Where this session's output had reached then.
    output_end: u64,
    /// What the host retained then, this session included.
    host_bytes: u64,
}

/// How long a measure of the host's retained output stands for the next passes of a session that
/// has taken no output since.
///
/// Measuring means listing every session's spool and asking each file its size, and every live
/// session does it on every pass of its maintenance, so twenty sessions made twenty times as many
/// reads of the same directory each minute. A session that has taken no output since has nothing
/// new to give up for the host's cap unless another session has grown past it, and that session
/// measures the host itself, on every pass after it took output. What says a session has taken
/// output is the cursor its output has reached, and not its retained byte count: after an eviction
/// its resident window still holds bytes the spool gave up, so new output that fills the window
/// again leaves the count where it was while the files grow. A reading that found the host over
/// its cap, or was taken while the files lacked bytes the spool counts as held, does not stand.
const HOST_READING_STANDS_FOR: std::time::Duration = std::time::Duration::from_secs(5 * 60);

/// Whether the host's retained output is to be measured again: it has not been, the session has
/// taken output since, the measure is over the cap now in force, or it is no longer one that
/// stands.
///
/// A standing measure is never over the cap it was taken under, so the pass that uses it never
/// removes output for the host's total, and a pass that does takes the lock. (A session that alone
/// holds more than the cap gives up its own excess whatever the host holds; the session cap keeps
/// a shipped host from it.)
fn host_reading_due(
    last: Option<HostReading>,
    output_end: u64,
    host_cap_bytes: u64,
    now: std::time::Instant,
) -> bool {
    last.is_none_or(|last| {
        last.output_end != output_end
            || last.host_bytes > host_cap_bytes
            || now.saturating_duration_since(last.at) >= HOST_READING_STANDS_FOR
    })
}

impl OutputHistory {
    /// Builds a history with a resident window and no spool.
    ///
    /// Without a spool the retained range is the resident window, and anything older is a gap.
    #[must_use]
    pub fn in_memory(resident_capacity: usize) -> Self {
        Self {
            resident: VecDeque::new(),
            resident_capacity,
            resident_start: 0,
            next_cursor: 0,
            spool: None,
            read_privacy: ReadPrivacy::default(),
            public_from: 0,
            unretained: VecDeque::new(),
            left_behind: None,
            resident_marks: VecDeque::new(),
            evictions: VecDeque::new(),
            times: None,
            withheld: WithheldStrings::default(),
            clock_proven: false,
            host_reading: None,
            awaits_the_host_cap_lock: false,
            discard_owed: false,
            #[cfg(test)]
            after_host_reading: None,
            #[cfg(test)]
            before_host_cap_lock: None,
            #[cfg(test)]
            while_giving_up_for_a_cap: None,
        }
    }

    /// Keeps the time each part of the output was produced at in the index file at `path`.
    ///
    /// The file is made when there is output to record. It lies beside the spool and not in it
    /// ([`kr_ipc::paths::output_times_beside`]), so a release that reads the spool by its own rules
    /// never meets it.
    #[must_use]
    pub fn with_time_index(mut self, path: impl Into<PathBuf>) -> Self {
        self.times = Some(TimeIndex::new(path));
        self
    }

    /// Says whether the wall clock can be proved as of now, which the next output's time records.
    pub fn set_clock_proven(&mut self, proven: bool) {
        self.clock_proven = proven;
    }

    /// Returns the handle to the time index, when this history keeps one.
    ///
    /// A pass of maintenance holds it beyond the session's lock to write it: the write is a call to
    /// the disk, and the output path waits for the lock.
    ///
    /// While a discard is owed there is none to give: a completed discard has taken the index's
    /// rows, and a reader that was handed them would work out a different reach than one that finds
    /// none.
    #[must_use]
    pub fn time_index(&self) -> Option<TimeIndex> {
        if self.standing().discarded {
            return None;
        }
        self.times.clone()
    }

    /// Writes the time index, with nothing else held.
    ///
    /// Nothing is written while a discard is owed: the rows are about to be removed.
    ///
    /// # Errors
    ///
    /// Returns why the index could not be written; its intervals are kept for the next write.
    pub fn flush_times(&self) -> std::result::Result<(), String> {
        if self.standing().discarded {
            return Ok(());
        }
        self.times.as_ref().map_or(Ok(()), TimeIndex::flush)
    }

    /// Opens an existing spool, without creating or repairing anything.
    ///
    /// The archive reads a session's retained output after the session is gone, and a read is a
    /// read: it does not create the directory it was asked about, and it does not narrow the
    /// permissions of one that is already there. The archive also collects a closed session's
    /// output through it, under recovery ownership: collection removes what is past its bounds,
    /// and a directory that is not there is not one it makes.
    ///
    /// # Errors
    ///
    /// Returns an error when the directory cannot be read.
    pub fn read_spool(directory: impl Into<PathBuf>, layout: SpoolLayout) -> Result<Self> {
        let mut history = Self::in_memory(0);
        let spool = Spool::read_existing(directory.into(), layout)?;
        history.next_cursor = spool.next_cursor();
        history.resident_start = history.next_cursor;
        history.spool = Some(spool);
        Ok(history)
    }

    /// Builds a history backed by a spool directory.
    ///
    /// # Errors
    ///
    /// Returns an error when the spool directory cannot be created.
    pub fn with_spool(
        resident_capacity: usize,
        directory: impl Into<PathBuf>,
        layout: SpoolLayout,
    ) -> Result<Self> {
        Self::open_spool(resident_capacity, directory.into(), layout).map(|(history, _)| history)
    }

    /// Claims a fresh spool for a new execution without touching an existing directory.
    pub(crate) fn create_spool(
        resident_capacity: usize,
        directory: PathBuf,
        layout: SpoolLayout,
    ) -> Result<Self> {
        create_owner_only(&directory)
            .map_err(|error| WorkerError::storage("create the output spool", error))?;
        let mut history = Self::in_memory(resident_capacity);
        history.spool = Some(Spool::empty(directory, layout));
        Ok(history)
    }

    /// Returns whether this open created the directory. An empty spool may have lost output.
    pub(crate) fn open_spool(
        resident_capacity: usize,
        directory: PathBuf,
        layout: SpoolLayout,
    ) -> Result<(Self, bool)> {
        let mut history = Self::in_memory(resident_capacity);
        let created = match create_owner_only(&directory) {
            Ok(()) => true,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                // A directory an earlier build created may have wider permissions.
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt as _;
                    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700))
                        .map_err(|error| WorkerError::storage("secure the output spool", error))?;
                }
                false
            }
            Err(error) => return Err(WorkerError::storage("create the output spool", error)),
        };
        let spool = Spool::read_existing(directory, layout)?;
        // The cursor continues from what is already retained; it does not restart at zero and
        // rewrite history a client may already have read.
        history.next_cursor = spool.next_cursor();
        history.resident_start = history.next_cursor;
        history.spool = Some(spool);
        Ok((history, created))
    }

    /// Returns the cursor after the last byte written.
    #[must_use]
    pub const fn next_cursor(&self) -> u64 {
        self.next_cursor
    }

    /// Returns the oldest cursor that can still be served.
    ///
    /// The two layers are both readable, so it is the older of them: a spool whose every segment
    /// has been evicted still leaves the resident window, and a restarted session whose resident
    /// window is empty still leaves whatever the spool holds. A session that has just restarted
    /// over a spool with nothing left starts its cursor at the boundary the spool wrote down
    /// rather than at nought, so the range that went is a gap rather than output that never
    /// existed.
    ///
    /// While a discard is owed it is where the output ends, which is what a completed discard
    /// leaves.
    #[must_use]
    pub fn oldest_retained_cursor(&self) -> u64 {
        self.standing().oldest
    }

    /// Returns the oldest cursor the window or the spool holds, whether or not a reader may be
    /// told of it. The history's own passes work from this.
    fn oldest_held_cursor(&self) -> u64 {
        match &self.spool {
            Some(spool) => spool.oldest_cursor().map_or(self.resident_start, |oldest| {
                oldest.min(self.resident_start)
            }),
            None => self.resident_start,
        }
    }

    /// Says that a discard of everything retained is owed, or no longer is.
    ///
    /// While one is owed every reader is told the history as it stands once the discard is done:
    /// the window and the spool are still there, and nothing of them is read or counted.
    pub(crate) fn set_discard_owed(&mut self, owed: bool) {
        self.discard_owed = owed;
    }

    /// Whether a discard met a write in flight and has not been made since, which is the reason
    /// the appender asks for it again at its next append. A discard that left output behind for
    /// any other reason is not owed by the appender: the maintenance pass takes that one.
    #[must_use]
    pub fn discard_deferred(&self) -> bool {
        self.spool
            .as_ref()
            .is_some_and(|spool| spool.owed.discard_deferred())
    }

    /// Returns the handle that watches the spool's writes, when a discard has met one in flight
    /// and is waiting for it to end.
    #[must_use]
    pub fn deferred_discard_watch(&self) -> Option<SpoolWriteWatch> {
        self.spool
            .as_ref()
            .filter(|spool| spool.owed.discard_deferred())
            .map(|spool| SpoolWriteWatch(Arc::clone(&spool.owed)))
    }

    /// What a reader of the retained range is told, from the one place that says so.
    ///
    /// The history as it stands, or, while a discard is owed, as it stands once the discard is
    /// done: the oldest cursor is where the output ends, no window or segment holds a byte, and the
    /// spool takes output again, because a completed discard clears the stop. Every reader asks
    /// this and answers from it; the history's own passes do not, because they work on what is held.
    fn standing(&self) -> Standing {
        if self.discard_owed {
            Standing {
                discarded: true,
                oldest: self.next_cursor,
                suspended_at: None,
            }
        } else {
            Standing {
                discarded: false,
                oldest: self.oldest_held_cursor(),
                suspended_at: self.spool.as_ref().and_then(Spool::suspended_at),
            }
        }
    }

    /// Appends output and returns the cursor those bytes start at.
    ///
    /// The write to the spool is made before this returns. A caller that cannot wait for the disk
    /// uses [`Self::append_deferred`] and makes the write itself.
    ///
    /// # Errors
    ///
    /// Returns an error if the output would exceed the cursor range.
    pub fn append(&mut self, bytes: &[u8]) -> Result<u64> {
        let (start, owed) = self.append_deferred(bytes, self.read_privacy.mark())?;
        if let Some(write) = owed
            && !write.perform(bytes)
        {
            self.settle_spool_write();
        }
        Ok(start)
    }

    /// Appends output, and returns the cursor those bytes start at and the write to the spool that
    /// is still owed, when there is one.
    ///
    /// The session cap holds before the write, not after it: the spool gives up its oldest
    /// segments to make room for each piece of an append before that piece is written, so one
    /// large append never stands over the bound, and the range it gave up reads as a gap that
    /// names the session cap.
    ///
    /// A spool that cannot make room, write a segment or publish its
    /// boundary stops taking output at that cursor and keeps everything it holds: indexed, served,
    /// counted against the cap and tried again by every retention pass. A boundary that could not
    /// be written is tried again by the next append as well, which does not wait for it: another
    /// program can hold it for a moment. What arrives while the spool is stopped is retained in the
    /// resident window only as far as the spool's remaining room allows, so the two layers
    /// together stay within the cap, and the range neither holds reads as a gap whose cause is the
    /// spool rather than a bound.
    ///
    /// The write that is owed is the one an append that continues the newest segment needs, and it
    /// is the caller's to make with [`SpoolWrite::perform`] once it has let go of whatever it holds
    /// that the disk should not be able to keep waiting. The resident window holds the bytes until
    /// it is made, so a reader finds them there. A write that fails is settled with
    /// [`Self::settle_spool_write`].
    ///
    /// There is at most one write owed. An append that finds one in flight waits for it, which
    /// needs nothing of the session, and settles what it left before it plans its own.
    ///
    /// # Errors
    ///
    /// Returns an error before any change if the output would exceed the cursor range.
    pub fn append_deferred(
        &mut self,
        bytes: &[u8],
        read: ReadMark,
    ) -> Result<(u64, Option<SpoolWrite>)> {
        let end = self
            .next_cursor
            .checked_add(bytes.len() as u64)
            .ok_or_else(|| {
                WorkerError::storage(
                    "append output",
                    std::io::Error::new(std::io::ErrorKind::InvalidInput, "output cursor overflow"),
                )
            })?;
        self.wait_for_owed_write();
        self.settle_spool_write();
        let start = self.next_cursor;
        if bytes.is_empty() {
            return Ok((start, None));
        }
        if read != self.read_privacy.mark() || !self.read_privacy.retaining() {
            self.public_from = end;
            // Privacy mode has disabled retention. The cursor still advances, because it is the
            // session's own position and a client that asked for what it missed is told the range
            // is gone rather than served later output under an earlier cursor.
            // The window ends where the output does, so the output it does not keep empties it:
            // left in place, its bytes would be read at cursors they were never written at.
            self.next_cursor = end;
            self.resident.clear();
            self.resident_marks.clear();
            self.resident_start = self.next_cursor;
            if let Some(spool) = self.spool.as_mut() {
                spool.note_position(self.next_cursor);
            }
            return Ok((start, None));
        }
        // A spool stopped for want of its boundary is tried again before this append takes its
        // bytes: one write that is never waited for, so a boundary that is still held costs the
        // output path a refused write and no wait, and one that has been let go is written and the
        // eviction made.
        if self.spool.as_ref().is_some_and(Spool::awaits_boundary) {
            self.try_resume();
        }
        let boot_before = kr_ipc::clock::boot_elapsed_ms();
        let now = kr_ipc::now_ms();
        if let Some(times) = self.times.as_ref() {
            times.note(
                start,
                bytes.len() as u64,
                now.get(),
                self.clock_proven,
                boot_before,
            );
        }
        let mut owed = None;
        if let Some(spool) = self.spool.as_mut() {
            owed = spool.take_plain_append(start, bytes, now.get());
            if owed.is_none()
                && let Some((from_cursor, to_cursor, gone)) = spool.append(start, bytes)
            {
                self.record_eviction(Eviction {
                    limit: RetentionLimit::SessionCap,
                    from_cursor,
                    to_cursor,
                    bytes: gone,
                    at_ms: now,
                });
            }
        }
        self.resident.extend(bytes.iter().copied());
        self.next_cursor = end;
        if let Some(spool) = self.spool.as_mut() {
            spool.note_position(self.next_cursor);
        }
        let now_ms = now.get();
        match self.resident_marks.back_mut() {
            // Still inside the current interval, measured from when the interval began.
            Some(mark) if now_ms.saturating_sub(mark.started_at_ms) < RESIDENT_MARK_MS => {
                mark.last_at_ms = now_ms;
            }
            _ => self.resident_marks.push_back(ResidentMark {
                cursor: start,
                started_at_ms: now_ms,
                last_at_ms: now_ms,
            }),
        }
        while self.resident.len() > self.resident_capacity {
            let mut excess = self.resident.len() - self.resident_capacity;
            if owed.is_some() {
                // What the spool has not been written yet is held by the window alone, so the
                // window does not move past it: a reader of the cursors before the window is
                // served from the spool, and the spool has them.
                excess = excess.min(usize::try_from(start - self.resident_start).unwrap_or(0));
                if excess == 0 {
                    break;
                }
            }
            self.resident.drain(..excess);
            self.resident_start += excess as u64;
        }
        self.bound_past_suspension();
        self.trim_marks();
        Ok((start, owed))
    }

    /// Waits until the write [`Self::append_deferred`] owed has been made, if one is in flight, for
    /// this host's own tests.
    #[cfg(feature = "testing")]
    pub(crate) fn wait_for_the_spool_write(&self) {
        self.wait_for_owed_write();
    }

    /// Waits until the write [`Self::append_deferred`] owed has been made, if one is in flight.
    ///
    /// Only the appender waits, at the head of an append, for the write it owed before. A discard
    /// does not: it leaves the window and the spool where they are while a write is in flight and
    /// is made again when that write ends.
    fn wait_for_owed_write(&self) {
        if let Some(spool) = self.spool.as_ref() {
            spool.owed.wait_idle();
        }
    }

    /// Settles the failure of a write [`Self::append_deferred`] owed and the disk did not take.
    ///
    /// The spool stops where the write began, as it does for a write it makes itself, and keeps
    /// everything it holds. A write that has not failed leaves nothing to settle.
    pub fn settle_spool_write(&mut self) {
        if let Some(spool) = self.spool.as_mut() {
            spool.settle_finished_write();
        }
        self.bound_past_suspension();
    }

    /// Keeps the output a stopped spool could not take within the room the spool has left.
    ///
    /// The session cap is on what the session retains, which is the spool and the resident window
    /// together. While the spool takes everything, the window is the newest part of it and adds
    /// nothing; once the spool has stopped, the window holds output the spool does not, and that
    /// output fits only in the room the spool has left. What does not fit is not retained: the
    /// terminal still shows it and every attachment still receives it.
    fn bound_past_suspension(&mut self) {
        let Some(spool) = self.spool.as_ref() else {
            return;
        };
        let Some(stopped) = spool.suspended_at() else {
            return;
        };
        let room = spool
            .layout
            .capacity_bytes
            .saturating_sub(spool.total_bytes);
        let past = self.resident_start.max(stopped);
        if self.next_cursor.saturating_sub(past) <= room {
            return;
        }
        let keep_from = self.next_cursor - room;
        let excess = usize::try_from(keep_from.saturating_sub(self.resident_start))
            .unwrap_or(usize::MAX)
            .min(self.resident.len());
        self.resident.drain(..excess);
        self.resident_start += excess as u64;
    }

    /// Records one eviction, keeping the newest [`MAX_RECORDED_EVICTIONS`].
    fn record_eviction(&mut self, eviction: Eviction) {
        self.evictions.push_back(eviction);
        while self.evictions.len() > MAX_RECORDED_EVICTIONS {
            self.evictions.pop_front();
        }
    }

    /// Returns where the spool stopped taking output, and why, while it has.
    #[must_use]
    ///
    /// A completed discard clears the stop, so none is reported while one is owed.
    pub fn suspended(&self) -> Option<(u64, &str)> {
        if self.standing().discarded {
            return None;
        }
        self.spool.as_ref().and_then(Spool::suspension)
    }

    /// Returns whether the last pass against the host's spools found the host over its cap and
    /// another session holding the lock on it, so that it gave up nothing for the cap and is to
    /// look again soon rather than at its next pass in a minute.
    #[must_use]
    pub const fn awaits_the_host_cap_lock(&self) -> bool {
        self.awaits_the_host_cap_lock
    }

    /// Returns why the last retention pass left output it was asked to remove, when it did.
    ///
    /// A pass that could not remove a segment says so here rather than reporting what it managed
    /// as though it were everything: the segment is still on the disk, still counted and still
    /// served, and the next pass tries it again.
    #[must_use]
    pub fn left_behind(&self) -> Option<&str> {
        self.left_behind.as_deref()
    }

    /// Lets a stopped spool take output again, once it can.
    ///
    /// Each retention pass asks. The spool makes room for what the resident window holds past the
    /// point it stopped and writes that; only when both succeed does it take output again, from
    /// where the window's copy begins. The range before that is output neither layer kept, and it
    /// is recorded as that. A spool that still cannot make room or write stays stopped where it
    /// first stopped.
    fn try_resume(&mut self) {
        let Some(spool) = self.spool.as_mut() else {
            return;
        };
        let Some(stopped) = spool.suspended_at() else {
            return;
        };
        let from = self.resident_start.max(stopped);
        let offset = usize::try_from(from.saturating_sub(self.resident_start)).unwrap_or(0);
        let pending: Vec<u8> = self.resident.iter().skip(offset).copied().collect();
        let (resumption, evicted) = spool.resume(from, &pending);
        if let Some((from_cursor, to_cursor, gone)) = evicted {
            self.record_eviction(Eviction {
                limit: RetentionLimit::SessionCap,
                from_cursor,
                to_cursor,
                bytes: gone,
                at_ms: kr_ipc::now_ms(),
            });
        }
        // Once the spool has written from `from`, whether it then kept going or stopped again
        // further on, the range before `from` is output neither layer kept.
        if resumption != Resumption::Stopped && from > stopped {
            self.unretained.push_back((stopped, from));
            while self.unretained.len() > MAX_RECORDED_EVICTIONS {
                self.unretained.pop_front();
            }
        }
    }

    /// Dates the single segment in a disk-only retention test.
    #[cfg(feature = "testing")]
    pub(crate) fn set_segment_time(&mut self, at: TimestampMs) {
        assert_eq!(self.resident_capacity, 0);
        let spool = self.spool.as_mut().expect("disk spool");
        assert_eq!(spool.segments.len(), 1);
        let segment = spool.segments.front_mut().expect("one segment");
        segment.started_at_ms = at.get();
        segment.written_at_ms = at.get();
    }

    /// Stops the next write to the spool that is made with the session let go, for this host's own
    /// tests.
    ///
    /// Returns the end that says a write has arrived, and the end that lets it go. The pause fires
    /// once. A history with no spool is never written to, so it never arrives.
    #[cfg(feature = "testing")]
    pub(crate) fn pause_next_spool_write(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        match self.spool.as_ref() {
            Some(spool) => spool.pause.arm(),
            None => SpoolPause::default().arm(),
        }
    }

    /// Returns the most bytes this session's spool has held at once since it was opened.
    ///
    /// Room is made before each write, so it never passes the spool's capacity, which is the
    /// session cap. It is what lets a caller confirm that rather than take it on trust.
    #[must_use]
    pub fn spool_peak_bytes(&self) -> u64 {
        self.spool.as_ref().map_or(0, |spool| spool.peak_bytes)
    }

    /// Drops the marks for output the resident window no longer holds.
    ///
    /// An interval the window has moved into keeps its instant and starts where the window now
    /// starts, because what it says about the bytes still in it has not changed.
    fn trim_marks(&mut self) {
        while self
            .resident_marks
            .get(1)
            .is_some_and(|mark| mark.cursor <= self.resident_start)
        {
            self.resident_marks.pop_front();
        }
        if let Some(mark) = self.resident_marks.front_mut()
            && mark.cursor < self.resident_start
        {
            mark.cursor = self.resident_start;
        }
    }

    /// Returns the ranges inside the retained range that nothing retained holds.
    ///
    /// Retained output is one run of cursors, and the spool is meant to hold every byte of it that
    /// the resident window does not. A segment that has gone - deleted from under the session, or
    /// lost with its disk - leaves a range between its neighbours that nothing holds, and so does a
    /// newest segment that went after the spool recorded a boundary past it. Each is output this
    /// host cannot account for, and each is reported rather than read as a quiet stretch: a page
    /// that reaches one says so, and the archive's own account names it.
    ///
    /// It reads the spool's index. A file that goes while the index still names it is found when
    /// a page reaches it, and is forgotten by the next retention pass.
    ///
    /// While a discard is owed there is none, as after it.
    #[must_use]
    pub fn holes(&self) -> Vec<(u64, u64)> {
        if self.standing().discarded {
            return Vec::new();
        }
        self.spool
            .as_ref()
            .map_or_else(Vec::new, |spool| spool.uncovered(self.resident_start))
    }

    /// Returns how many bytes of output this session retains.
    ///
    /// It is what the two layers hold together, counted once. The resident window is normally the
    /// newest part of what the spool holds, so adding the two would read a session as larger than
    /// it is; and a range the spool no longer holds is not retained, whatever the distance from
    /// the oldest cursor to the newest says.
    ///
    /// While a discard is owed it is nought, as after it.
    #[must_use]
    pub fn retained_bytes(&self) -> u64 {
        if self.standing().discarded {
            return 0;
        }
        self.held_bytes()
    }

    /// Returns how many bytes the window and the spool hold together, whether or not a reader may
    /// be told of them. The history's own passes work from this.
    fn held_bytes(&self) -> u64 {
        let resident = self.resident.len() as u64;
        let Some(spool) = self.spool.as_ref() else {
            return resident;
        };
        spool.total_bytes
            + resident.saturating_sub(spool.covered(self.resident_start, self.next_cursor))
    }

    /// Returns when the oldest retained output was last written.
    ///
    /// The spool's oldest segment when it has one, and otherwise the resident window's own
    /// oldest mark: a session serving from memory alone still has an age.
    ///
    /// While a discard is owed there is none, as after it.
    #[must_use]
    pub fn oldest_written_at_ms(&self) -> Option<TimestampMs> {
        if self.standing().discarded {
            return None;
        }
        self.oldest_held_written_at_ms()
    }

    /// Returns when the oldest output the window or the spool holds was last written, whether or
    /// not a reader may be told of it. The history's own passes work from this.
    fn oldest_held_written_at_ms(&self) -> Option<TimestampMs> {
        self.spool
            .as_ref()
            .and_then(Spool::oldest_written_at_ms)
            .or_else(|| self.resident_marks.front().map(|mark| mark.last_at_ms))
            .map(TimestampMs::new)
    }

    pub(crate) fn read_privacy(&self) -> &ReadPrivacy {
        &self.read_privacy
    }

    pub(crate) fn private_at(&self, cursor: u64) -> bool {
        cursor < self.public_from || !self.read_privacy.retaining()
    }

    /// Stops retaining output.
    ///
    /// What is already held stays until [`Self::discard_retained`] takes it; what arrives after
    /// this is not retained at all. Privacy mode fences before it removes, so the two are
    /// separate: a capture still running while the removal walked the spool would write behind
    /// the cleanup.
    pub fn stop_retaining(&mut self) {
        self.read_privacy.set_retaining(false);
        self.public_from = self.next_cursor;
    }

    /// Starts retaining output again, from this moment.
    ///
    /// Nothing before it is reconstructed.
    pub fn resume_retaining(&mut self) {
        self.read_privacy.set_retaining(true);
    }

    /// Removes every byte of retained output, and returns what went.
    ///
    /// The bytes are the resident window and the spool together; the records are the spool
    /// segments that were deleted. The boundary is published first, as every other eviction
    /// publishes it, so a session reopened over the emptied directory still says where its output
    /// had reached rather than starting again at nought.
    ///
    /// This is logical cleanup. The files are unlinked and the window is dropped; nothing here
    /// claims the bytes are unrecoverable from the device they were on.
    ///
    /// It never waits. While a write to the spool is in flight the window and the spool are left
    /// where they are, and the answer says that some of the output is still there; the time index
    /// does not depend on that write and is removed at once. The caller asks again once the write
    /// has ended.
    pub fn discard_retained(&mut self) -> Discarded {
        let mut discarded = self.discard_window_and_spool();
        self.discard_times(&mut discarded);
        discarded
    }

    /// Removes the resident window and the spool's segments, and says what went and what could not.
    fn discard_window_and_spool(&mut self) -> Discarded {
        // A write in flight is not waited for, and nothing is taken away under it: the bytes it
        // lays down would land in a segment this removal had just counted. The window and the
        // spool stay as they are, the answer says so, and the discard is made again when that
        // write ends. The mark is set with the look, so a write that ends right after it is seen.
        if let Some(spool) = self.spool.as_ref()
            && spool.owed.defer_discard_if_in_flight()
        {
            return Discarded {
                bytes: 0,
                segments: 0,
                left_behind: Some(WRITE_IN_FLIGHT.to_owned()),
            };
        }
        if let Some(spool) = self.spool.as_ref() {
            spool.owed.clear_discard_deferred();
        }
        // What a write that failed left is settled before anything is taken away, so that what
        // the index counts is in the file when a removal that fails leaves it where it was.
        self.settle_spool_write();
        let resident = self.resident.len() as u64;
        self.resident.clear();
        self.resident_marks.clear();
        self.resident_start = self.next_cursor;
        let mut discarded = Discarded {
            bytes: resident,
            segments: 0,
            left_behind: None,
        };
        // A spool that stopped taking output still indexes every segment it wrote, so the purge
        // reaches all of them through the index: nothing it wrote is out of its account.
        let Some(spool) = self.spool.as_mut() else {
            return discarded;
        };
        if !spool.record_boundary() {
            discarded.left_behind = Some(
                "this session's spool boundary could not be written, so its retained output \
                      was left where it was"
                    .to_owned(),
            );
            return discarded;
        }
        while !spool.segments.is_empty() {
            match spool.drop_oldest() {
                Ok(went) => {
                    discarded.bytes += went;
                    discarded.segments += 1;
                }
                Err(reason) => {
                    // A segment this host could not unlink is content it was asked to remove and
                    // has not. It stays in the accounting and the failure is reported rather than
                    // the removal being called complete over a file a reader can still be served.
                    discarded.left_behind = Some(format!(
                        "{} of this session's spool segments could not be removed: {reason}",
                        spool.segments.len()
                    ));
                    break;
                }
            }
        }
        if discarded.left_behind.is_none() {
            // An empty spool is owed nothing, so one that had stopped takes output again once
            // retention does.
            spool.clear_suspension();
        }
        discarded
    }

    /// Removes the time index with the output it describes, and says so when it cannot.
    fn discard_times(&mut self, discarded: &mut Discarded) {
        let Some(times) = self.times.as_ref() else {
            return;
        };
        if let Err(why) = times.discard() {
            discarded.left_behind = Some(match discarded.left_behind.take() {
                Some(earlier) => format!("{earlier}; {why}"),
                None => why,
            });
        }
    }

    /// Returns whether this session recorded where its output got to and cannot read it back.
    ///
    /// A host in that condition does not know what it is missing, which is a different answer
    /// from knowing that it is missing nothing.
    #[must_use]
    pub fn boundary_unreadable(&self) -> bool {
        self.spool
            .as_ref()
            .is_some_and(|spool| spool.unreadable_boundary)
    }

    /// Returns what retention has taken from this session, oldest first.
    #[must_use]
    pub fn evictions(&self) -> Vec<Eviction> {
        self.evictions.iter().copied().collect()
    }

    /// Applies section 20's retention, and returns what it took.
    ///
    /// `host_bytes` is what every session on this host retains, including this one. The host cap
    /// is not divided between sessions, so a session well inside its own 128 MiB is still evicted
    /// when the host is over 1 GiB: the caps are simultaneous upper bounds, not reserved
    /// capacity. Each pass records the bound that forced it, and a reader asking for a cursor
    /// inside the range is told which one.
    ///
    /// `age_permitted` is the host time contract's answer. Removing output because it is old is
    /// expiry-based collection, and section 9 stops that while the wall clock cannot be proved:
    /// collecting against an unproved clock is how a rollback deletes something that had not
    /// expired. The caps do not depend on a clock and are applied either way.
    pub fn apply_retention(
        &mut self,
        retention: OutputRetention,
        host_bytes: u64,
        now_ms: TimestampMs,
        age_permitted: bool,
    ) -> Vec<Eviction> {
        // What a write that failed left is settled before retention reads the index. One still in
        // flight is not waited for: retention does not take bytes the window holds.
        self.settle_spool_write();
        let mut taken = Vec::new();
        let expires_before = retention.expires_before(now_ms).get();
        let mut files_removed = 0;
        self.left_behind = None;
        // A segment whose file has gone is not retained, and a pass that counted it would evict
        // output this session did not need to give up.
        if let Some(spool) = self.spool.as_mut() {
            spool.forget_vanished();
        }

        // The age bound first, which is the order section 20 states the three in.
        if age_permitted {
            let (eviction, file_bytes) = self.evict_expired(expires_before, now_ms);
            files_removed += file_bytes;
            if let Some(eviction) = eviction {
                taken.push(eviction);
            }
        }

        // Then the two caps, which hold at once. Whichever asks for more bytes decides how many
        // go; which one applies decides what the reader is told. The host figure is what the age
        // pass left of it, and only the bytes that left the filesystem count against a figure
        // measured from files.
        let session_bytes = self.held_bytes();
        let pressure = Pressure {
            session_bytes,
            host_bytes: host_bytes.saturating_sub(files_removed).max(session_bytes),
            oldest_at_ms: self.oldest_held_written_at_ms(),
        };
        let over = retention.bytes_over_cap(&pressure);
        if over > 0
            && let Some(spool) = self.spool.as_mut()
        {
            // The cause is chosen from the caps alone. The age bound is not what is running here,
            // and a host whose clock cannot be proved would otherwise report a range as expired
            // when what took it was a byte cap.
            let limit = if retention.applies(RetentionLimit::HostCap, &pressure, now_ms) {
                RetentionLimit::HostCap
            } else {
                RetentionLimit::SessionCap
            };
            let start = spool.oldest_cursor().unwrap_or(self.resident_start);
            #[cfg(test)]
            if let Some(hook) = self.while_giving_up_for_a_cap.as_ref() {
                (hook.0)();
            }
            let (dropped, left_behind) = spool.drop_at_least(over);
            if dropped > 0 {
                let after = spool.oldest_cursor().unwrap_or(self.resident_start);
                taken.push(Eviction {
                    limit,
                    from_cursor: start,
                    to_cursor: after,
                    bytes: dropped,
                    at_ms: now_ms,
                });
            }
            if left_behind.is_some() {
                self.left_behind = left_behind;
            }
        }

        for eviction in &taken {
            self.record_eviction(*eviction);
        }
        if let Some(spool) = self.spool.as_mut() {
            // The directory says where the session's output reached, even where the spool did not
            // take it - privacy mode's output, or a stopped spool's - so a spool reopened over it,
            // and the archive reading it after the session has gone, continue from there rather
            // than from where the spool stopped. Best effort: a directory that cannot be written
            // is one the next pass tries again.
            let _ = spool.publish_position();
        }
        // A spool that stopped taking output is asked each pass whether it can take it again.
        self.try_resume();
        // The rows of output that is no longer retained go with it, at the next write of the index.
        if let Some(times) = self.times.as_ref() {
            times.forget_before(self.oldest_held_cursor());
        }
        taken
    }

    /// Applies section 20's retention with the host's figure measured from the environment's
    /// spools, which is what a live session's maintenance pass does.
    ///
    /// The figure is a reading of `spools`, the directory that holds every session's spool, and
    /// not an authority. If the reading fails, this pass reports the failure and
    /// applies only the session's own bounds. A reading that found the
    /// host under its cap stands for five minutes while the session has taken no output, since only
    /// a session that takes output can take the host over its cap, and it measures the host
    /// itself.
    ///
    /// A session that finds the host over its cap gives up output under a lock that every session
    /// of the host takes, so that sessions whose passes fall together give up the excess once and
    /// not once each. It reads the host again with the lock held, since whoever held it before may
    /// have given up what the first reading found over. A session that does not get the lock gives
    /// up nothing for the host's cap on this pass and says so in
    /// [`Self::awaits_the_host_cap_lock`], and its caller looks again after a short delay, until it
    /// gets the lock or the cap is met. The holder gives up only its own output. When that is less
    /// than the excess, the rest goes to the sessions that did not get the lock and look again;
    /// where none lost it, the rest stays until the pass of a session that has output to give up
    /// finds the host over its cap. A lock that cannot be opened or taken at all is not another
    /// session holding it: the pass says why in [`Self::left_behind`], beside any other reason its
    /// own bounds left output behind for. A worker from before the lock takes none, so the
    /// exclusion is among the workers that take it. The control daemon applies the same cap to the
    /// sessions that have closed, from a reading of its own.
    pub fn apply_retention_to_host(
        &mut self,
        spools: &Path,
        retention: OutputRetention,
        now_ms: TimestampMs,
        age_permitted: bool,
    ) -> Vec<Eviction> {
        let session_bytes = self.held_bytes();
        let output_end = self.next_cursor;
        let now = std::time::Instant::now();
        self.awaits_the_host_cap_lock = false;
        if !host_reading_due(self.host_reading, output_end, retention.host_cap_bytes, now) {
            let host_bytes = self
                .host_reading
                .map_or(session_bytes, |reading| reading.host_bytes);
            return self.apply_retention(retention, host_bytes, now_ms, age_permitted);
        }
        // Asked before the files are read. The session is held, so no write is owed after this
        // and one that is in flight now is counted here, whether or not it ends while the files
        // are read.
        let files_hold_the_count = self.spool.as_ref().is_none_or(Spool::files_hold_the_count);
        let host_bytes = match retained_bytes_under(spools) {
            Ok(bytes) => bytes,
            Err(error) => return self.without_host_total(retention, now_ms, age_permitted, &error),
        };
        #[cfg(test)]
        if let Some(barrier) = self.after_host_reading.as_ref() {
            barrier.wait();
        }
        if host_bytes <= retention.host_cap_bytes {
            // A reading stands only when the next pass can rely on it. One taken while the files
            // lack bytes the spool counts as held leaves them out, and they arrive with the
            // session taking no output.
            self.host_reading = files_hold_the_count.then_some(HostReading {
                at: now,
                output_end,
                host_bytes,
            });
            return self.apply_retention(retention, host_bytes, now_ms, age_permitted);
        }
        // A reading that finds the host over its cap is not kept: the pass that gives output up may
        // find nothing it can give, and the next pass looks again.
        self.host_reading = None;
        // Only a session whose spool holds output has any to give up, so only it takes the lock.
        let can_give_up = self
            .spool
            .as_ref()
            .is_some_and(|spool| spool.total_bytes > 0);
        #[cfg(test)]
        if can_give_up && let Some(before) = self.before_host_cap_lock.as_ref() {
            (before.0)();
        }
        let _lock = match can_give_up.then(|| take_host_cap_lock(spools)) {
            Some(Ok(lock)) => lock,
            refused => {
                // Another session is giving up output for the cap, or this one has none to give:
                // this pass applies the session's own bounds, and the host's cap is left to the
                // next. A lock that cannot be taken at all is not another session holding it, so
                // the pass says why it left output it was asked to remove, beside the reason its
                // own bounds left output behind for when they did: either one alone would leave
                // the other unsaid.
                let taken = self.apply_retention(retention, session_bytes, now_ms, age_permitted);
                match refused {
                    Some(Err(HostCapLockRefused::Held)) => self.awaits_the_host_cap_lock = true,
                    Some(Err(HostCapLockRefused::Unavailable(detail))) => {
                        let lock = format!(
                            "the lock for the host's output cap could not be taken, so no output \
                             was removed for the host's total: {detail}"
                        );
                        self.left_behind = Some(match self.left_behind.take() {
                            Some(earlier) => format!("{earlier}; {lock}"),
                            None => lock,
                        });
                    }
                    _ => {}
                }
                return taken;
            }
        };
        let host_bytes = match retained_bytes_under(spools) {
            Ok(bytes) => bytes,
            Err(error) => return self.without_host_total(retention, now_ms, age_permitted, &error),
        };
        self.apply_retention(retention, host_bytes, now_ms, age_permitted)
    }

    fn without_host_total(
        &mut self,
        mut retention: OutputRetention,
        now_ms: TimestampMs,
        age_permitted: bool,
        error: &std::io::Error,
    ) -> Vec<Eviction> {
        self.host_reading = None;
        retention.host_cap_bytes = u64::MAX;
        let removed = self.apply_retention(retention, 0, now_ms, age_permitted);
        let failure = format!("could not measure retained host output: {error}");
        self.left_behind = Some(match self.left_behind.take() {
            Some(earlier) => format!("{earlier}. {failure}"),
            None => failure,
        });
        removed
    }

    /// Removes every byte this host can prove was produced before `expires_before`.
    ///
    /// Both layers, because the resident window is what a session serves when its spool has
    /// nothing left, and output past the retention period is not something a host may keep
    /// serving because it happens to be the newest it has.
    ///
    /// It is conservative in both. A spool segment goes only when its *newest* byte is past the
    /// deadline, and the window advances only to a mark whose own instant is past it, so every
    /// byte removed is one this host can say was expired. What that leaves is output that is
    /// expired and still retained, bounded by [`SEGMENT_ROTATION_MS`] for the spool and
    /// [`RESIDENT_MARK_MS`] for the window; the bound is an approximation of section 20's seven
    /// days from the safe side rather than an exact line.
    ///
    /// Returns the eviction and, separately, how many bytes left the filesystem. The two differ:
    /// output evicted from both layers is one range and two counts, and only the spool's bytes
    /// were ever part of a host-wide measurement taken from files.
    fn evict_expired(
        &mut self,
        expires_before: u64,
        now_ms: TimestampMs,
    ) -> (Option<Eviction>, u64) {
        let before = self.oldest_held_cursor();
        let held_before = self.held_bytes();
        let mut file_bytes = 0;
        if let Some(spool) = self.spool.as_mut() {
            let (dropped, left_behind) = spool.drop_older_than(expires_before);
            file_bytes += dropped;
            if left_behind.is_some() {
                self.left_behind = left_behind;
            }
        }
        // The window's own marks say how far this host can prove the expired output reaches.
        // Every byte before the first interval whose newest byte is *not* expired is one this
        // host can say had expired; a window with no such interval has expired entirely.
        let expired_to = self
            .resident_marks
            .iter()
            .find(|mark| mark.last_at_ms >= expires_before)
            .map_or(self.next_cursor, |mark| mark.cursor);
        {
            let to = expired_to;
            let excess =
                usize::try_from(to.saturating_sub(self.resident_start)).unwrap_or(usize::MAX);
            let take = excess.min(self.resident.len());
            if take > 0 {
                self.resident.drain(..take);
                self.resident_start += take as u64;
                self.trim_marks();
            }
        }
        let after = self.oldest_held_cursor();
        if after <= before {
            return (None, file_bytes);
        }
        (
            Some(Eviction {
                limit: RetentionLimit::Age,
                from_cursor: before,
                to_cursor: after,
                bytes: held_before.saturating_sub(self.held_bytes()),
                at_ms: now_ms,
            }),
            file_bytes,
        )
    }

    /// Returns why a cursor is no longer retained, when this host recorded a reason.
    ///
    /// Whether the spool stopped before it is what `standing` says, so that a history that is owed
    /// a discard is not told to stop where the discard will have let it go on.
    fn cause_of(&self, standing: Standing, cursor: u64) -> Option<HistoryGapCause> {
        let spool_stopped_before = standing
            .suspended_at
            .is_some_and(|stopped| cursor >= stopped);
        if spool_stopped_before
            || self
                .unretained
                .iter()
                .any(|&(from, to)| cursor >= from && cursor < to)
            || self
                .spool
                .as_ref()
                .is_some_and(|spool| spool.unreadable_boundary)
        {
            // The spool stopped taking output before this cursor, or it recorded where its output
            // got to and this host cannot read it back. Both leave a range this host cannot
            // account for, and both are a different answer from a bound being reached.
            return Some(HistoryGapCause::SpoolUnavailable);
        }
        self.evictions
            .iter()
            .rev()
            .find(|eviction| cursor >= eviction.from_cursor && cursor < eviction.to_cursor)
            .map(|eviction| match eviction.limit {
                RetentionLimit::Age => HistoryGapCause::Retention,
                RetentionLimit::HostCap => HistoryGapCause::HostCapacity,
                RetentionLimit::SessionCap => HistoryGapCause::SessionCapacity,
            })
    }

    /// Reads one page of retained output.
    ///
    /// # Errors
    ///
    /// Returns an error when a spool segment cannot be read.
    pub fn page(&self, from_cursor: u64, max_bytes: u64) -> Result<HistoryPageResult> {
        let standing = self.standing();
        let oldest = standing.oldest;
        let limit = max_bytes.clamp(1, MAX_HISTORY_PAGE_BYTES);
        let unaccounted = self.boundary_unreadable();
        let (mut start, mut gap) = if unaccounted {
            // This host recorded where its output got to and cannot read it back, so it does not
            // know what it is missing. A page that reported no gap would be saying there is
            // nothing before this, which is the one thing it cannot say.
            (
                oldest.max(from_cursor),
                Some(HistoryGap {
                    from_cursor: U64::new(0),
                    to_cursor: U64::new(oldest),
                    cause: Some(HistoryGapCause::SpoolUnavailable),
                }),
            )
        } else if from_cursor < oldest {
            (
                oldest,
                Some(HistoryGap {
                    from_cursor: U64::new(from_cursor),
                    to_cursor: U64::new(oldest),
                    cause: self.cause_of(standing, from_cursor),
                }),
            )
        } else {
            (from_cursor.min(self.next_cursor), None)
        };
        let bytes = match self.read_held(start, limit)? {
            Held::Bytes(bytes) => bytes,
            Held::Missing { to } => match gap.as_mut() {
                // A host that cannot say where its output got to cannot account for this range
                // either. The gap it already reports reaches over it, which is what moves the
                // reader past it rather than asking the same cursor again.
                Some(reported) if unaccounted => {
                    reported.to_cursor = U64::new(to);
                    start = to;
                    self.read_held(start, limit)?.into_bytes()
                }
                // One page carries one gap, and this one already reports the range before the
                // oldest cursor. The reader asks again from here and is told about this one.
                Some(_) => Vec::new(),
                // A range inside the retained range that nothing holds. It is reported with the
                // cause this host recorded for it, or as a range it cannot account for, and the
                // page goes on to what comes after it.
                None => {
                    gap = Some(HistoryGap {
                        from_cursor: U64::new(start),
                        to_cursor: U64::new(to),
                        cause: Some(
                            self.cause_of(standing, start)
                                .unwrap_or(HistoryGapCause::ArchiveIncomplete),
                        ),
                    });
                    start = to;
                    self.read_held(start, limit)?.into_bytes()
                }
            },
        };
        Ok(HistoryPageResult {
            from_cursor: U64::new(start),
            next_cursor: U64::new(start + bytes.len() as u64),
            bytes: Bytes::new(bytes),
            oldest_retained_cursor: U64::new(oldest),
            gap: Nullable(gap),
        })
    }

    /// Reads one page of retained output for a reader that reaches `reach` of it.
    ///
    /// A reader of the whole range is served as [`Self::page`] serves it. One that reaches the
    /// output from a cursor on is served from there and never before it: the oldest retained
    /// cursor it is told is the later of the two, and a request that begins before its reach is
    /// answered with a gap from where it began to where its reach does. That gap carries the cause
    /// this host recorded only where the range it reports reaches into the reader's reach, as when
    /// retention, a hole or a boundary this host cannot read took some of it, and none when the
    /// reader's reach is what ends it, since nothing took the range before and what a reader may
    /// not see is not a fact about the output. One that reaches none of the output that exists is
    /// told the output ends where it does, and is served nothing; the output that follows is
    /// served once a reach begins within it.
    ///
    /// # Errors
    ///
    /// Returns an error when a spool segment cannot be read.
    pub fn page_within(
        &self,
        from_cursor: u64,
        max_bytes: u64,
        reach: Reach,
    ) -> Result<HistoryPageResult> {
        let floor = match reach {
            Reach::Whole => return self.page(from_cursor, max_bytes),
            Reach::From(floor) => floor,
            Reach::Nothing { end } => {
                let end = end.min(self.next_cursor);
                return Ok(HistoryPageResult {
                    from_cursor: U64::new(end),
                    next_cursor: U64::new(end),
                    bytes: Bytes::new(Vec::new()),
                    oldest_retained_cursor: U64::new(end),
                    gap: Nullable((from_cursor < end).then(|| HistoryGap {
                        from_cursor: U64::new(from_cursor),
                        to_cursor: U64::new(end),
                        cause: None,
                    })),
                });
            }
        };
        let mut page = self.page(from_cursor.max(floor), max_bytes)?;
        let oldest = page.oldest_retained_cursor.get();
        page.oldest_retained_cursor = U64::new(oldest.max(floor));
        // What the page's own gap says about output before the reach is not the reader's to be
        // told: it begins no earlier than the reach, and a gap wholly before it says nothing.
        if let Some(gap) = page.gap.0.as_mut() {
            gap.from_cursor = U64::new(gap.from_cursor.get().max(floor));
        }
        page.gap = Nullable(
            page.gap
                .0
                .filter(|gap| gap.from_cursor.get() < gap.to_cursor.get()),
        );
        if from_cursor < floor {
            // The reader began before its reach, so nothing of what it asked for first is served:
            // the page begins at the reach, or later where retention or a hole took more, and the
            // gap runs from where the reader began to where the page does. It names a cause only
            // when what this host recorded took some of what the reach covers.
            let cause = page
                .gap
                .0
                .as_ref()
                .and_then(|gap| gap.cause.filter(|_| gap.to_cursor.get() > floor));
            page.gap = Nullable(Some(HistoryGap {
                from_cursor: U64::new(from_cursor),
                to_cursor: page.from_cursor,
                cause,
            }));
        }
        Ok(page)
    }

    /// Notes the control strings the terminal engine named as withheld from the raw stream, as the
    /// ranges of cursors it gave when each ended.
    pub fn note_withheld_strings(&mut self, ranges: &[(u64, u64)]) {
        for &(start, end) in ranges {
            self.withheld.note(start, end);
        }
        self.withheld.forget_before(self.oldest_held_cursor());
    }

    /// Reads one page of retained output for a reader that reaches `reach` of it and is not given
    /// what a terminal takes for a file or a picture, nor the text of a clipboard write or a
    /// notification ([`Files::Withheld`]).
    ///
    /// The page is [`Self::page_within`]'s with each such control string replaced by NUL, byte for
    /// byte, so every cursor in it is where it was, and cut where `settled` is when it reaches
    /// further: the sequence the engine is part way through is not known for what it is until it
    /// ends, and what the page leaves out is read from `next_cursor` once it has. A page that
    /// would begin beyond `settled` and carries no gap begins there instead, or at the oldest
    /// retained cursor when that is later, so that a reader that asks where the output ends is
    /// told where it may read to.
    ///
    /// # Errors
    ///
    /// Returns an error when a spool segment cannot be read.
    pub fn page_without_files(
        &self,
        from_cursor: u64,
        max_bytes: u64,
        reach: Reach,
        settled: u64,
    ) -> Result<HistoryPageResult> {
        let mut page = self.page_within(from_cursor, max_bytes, reach)?;
        let mut start = page.from_cursor.get();
        if start > settled && page.gap.0.is_none() {
            start = start.min(settled.max(page.oldest_retained_cursor.get()));
            page.from_cursor = U64::new(start);
        }
        let mut bytes = core::mem::replace(&mut page.bytes, Bytes::new(Vec::new())).into_vec();
        let settled_len = usize::try_from(settled.saturating_sub(start)).unwrap_or(usize::MAX);
        bytes.truncate(settled_len);
        self.withheld.replace_in(start, &mut bytes);
        page.next_cursor = U64::new(start + bytes.len() as u64);
        page.bytes = Bytes::new(bytes);
        Ok(page)
    }

    /// Reads what this history holds from `start`, up to `limit` bytes.
    fn read_held(&self, start: u64, limit: u64) -> Result<Held> {
        if self.discard_owed {
            // No byte is copied out while a discard is owed. The cursors a page reads from are at
            // or past where the output ends then, so this is what the read would find anyway.
            return Ok(Held::Bytes(Vec::new()));
        }
        if start >= self.next_cursor {
            return Ok(Held::Bytes(Vec::new()));
        }
        let available = self.next_cursor - start;
        let wanted = usize::try_from(available.min(limit)).unwrap_or(usize::MAX);
        if start >= self.resident_start {
            let offset = usize::try_from(start - self.resident_start).unwrap_or(usize::MAX);
            let take = wanted.min(self.resident.len().saturating_sub(offset));
            return Ok(Held::Bytes(
                self.resident
                    .iter()
                    .skip(offset)
                    .take(take)
                    .copied()
                    .collect(),
            ));
        }
        let Some(spool) = self.spool.as_ref() else {
            // A cursor before the resident window with no spool behind it is before the oldest
            // retained cursor, which a page reports before it reads anything.
            return Ok(Held::Missing {
                to: self.resident_start,
            });
        };
        // Stop at the resident boundary: the caller pages forward and the next request is served
        // from memory.
        let take = wanted.min(usize::try_from(self.resident_start - start).unwrap_or(usize::MAX));
        spool.read_at(start, take, self.resident_start)
    }
}

// Substitute only the reported lengths of the chosen files on the calling thread.
#[cfg(test)]
std::thread_local! {
    static SEGMENT_LENGTHS: std::cell::RefCell<std::collections::BTreeMap<PathBuf, u64>> =
        const { std::cell::RefCell::new(std::collections::BTreeMap::new()) };
}

/// Returns how many bytes of retained output live under one directory of spools.
///
/// One level of session directories, each holding fixed-size segments, so the walk is bounded by
/// the number of sessions and the segments each keeps rather than by how much output they have
/// produced. The total excludes output held only in the resident window.
///
/// What is counted is the output: the segment files, which are what `Spool` holds against its own
/// cap. The file that records where a spool's output got to is a few bytes about the output, and
/// counting it would hold a host that has given up every byte of a session over its cap by the
/// size of the record.
///
/// Each segment is sized by asking the file itself. A directory entry's size is what the file
/// system last wrote into the directory, which Windows does not bring up to date while a handle to
/// the file is open, so a segment still being written would read shorter than it is, and the host
/// would hold more than its cap.
///
/// # Errors
///
/// Returns an error if any segment cannot be measured or the total overflows.
pub fn retained_bytes_under(root: &Path) -> std::io::Result<u64> {
    let entries = match std::fs::read_dir(root) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        result => result?,
    };
    let mut total = 0_u64;
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        for file in std::fs::read_dir(entry.path())? {
            let path = file?.path();
            if path.extension().is_some_and(|extension| extension == "out") {
                let metadata = std::fs::symlink_metadata(&path)?;
                if !metadata.is_file() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "invalid output segment",
                    ));
                }
                let length = metadata.len();
                #[cfg(test)]
                let length = SEGMENT_LENGTHS
                    .with_borrow(|sizes| sizes.get(&path).copied().unwrap_or(length));
                total = total.checked_add(length).ok_or_else(|| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "host output size overflow",
                    )
                })?;
            }
        }
    }
    Ok(total)
}

/// The file in the spools' directory that a session holds the lock on while it gives up output for
/// the host's cap.
///
/// It is a plain file beside the sessions' spool directories, which [`retained_bytes_under`] does
/// not count.
const HOST_CAP_LOCK: &str = "host-cap.lock";

/// The lock on the host's output cap, held until this is dropped.
///
/// Dropping it lets go of the lock at once. A copy of the descriptor that a child process made
/// keeps the open file description, and so the lock, alive after this session closes its own, so
/// the lock is released and not left to the close.
struct HostCapLock {
    file: std::fs::File,
}

impl Drop for HostCapLock {
    fn drop(&mut self) {
        let _ = kr_flush::lock::release(&self.file);
    }
}

/// Why the lock on the host's output cap was not taken.
enum HostCapLockRefused {
    /// Another session holds it, and is giving up output for the cap.
    Held,
    /// The lock file could not be opened or locked. Nothing says that no one holds the lock.
    Unavailable(String),
}

/// Takes the lock that one session at a time holds while it gives up output for the host's cap,
/// without waiting.
fn take_host_cap_lock(spools: &Path) -> std::result::Result<HostCapLock, HostCapLockRefused> {
    let path = spools.join(HOST_CAP_LOCK);
    let unavailable = |error: &dyn std::fmt::Display| {
        HostCapLockRefused::Unavailable(format!("{}: {error}", path.display()))
    };
    let file = kr_ipc::paths::open_lock_file(&path).map_err(|error| unavailable(&error))?;
    match kr_flush::lock::try_exclusive(&file) {
        Ok(()) => Ok(HostCapLock { file }),
        Err(std::fs::TryLockError::WouldBlock) => Err(HostCapLockRefused::Held),
        Err(std::fs::TryLockError::Error(error)) => Err(unavailable(&error)),
    }
}

/// What a history holds at one cursor.
#[derive(Debug)]
enum Held {
    /// Bytes from the cursor, up to the first range nothing holds.
    Bytes(Vec<u8>),
    /// Nothing is held from the cursor up to `to`.
    Missing {
        /// The first cursor after the one asked for that something holds, or the end of the range
        /// that was asked about.
        to: u64,
    },
}

impl Held {
    /// The bytes, or none for a range nothing holds.
    fn into_bytes(self) -> Vec<u8> {
        match self {
            Self::Bytes(bytes) => bytes,
            Self::Missing { .. } => Vec::new(),
        }
    }
}

/// The file a spool records its boundary in, beside its segments.
///
/// A spool whose every segment has been evicted still has to say where its output got to.
/// Without this, reopening an empty directory would start the cursor again at nought, a client
/// asking for what it missed would be served the new output as though it were the old, and the
/// archive would have nothing to report a gap from.
const BOUNDARY_FILE: &str = "boundary";

/// What a retention pass says when it could not publish the boundary, and so removed nothing.
const BOUNDARY_UNWRITTEN: &str =
    "this session's spool boundary could not be written, so nothing it supports was removed";

/// What a discard says when a write of this session's output to its spool is still in flight, and
/// so it removed nothing yet.
const WRITE_IN_FLIGHT: &str = "this session's retained output is still being written to its spool, so it was left where it was";

/// Fixed-size segment files holding output older than the resident window.
#[derive(Debug)]
struct Spool {
    directory: PathBuf,
    layout: SpoolLayout,
    segments: VecDeque<Segment>,
    total_bytes: u64,
    /// The cursor after the last byte this spool has ever been given.
    ///
    /// It is written down before eviction deletes anything, and read back when the spool opens,
    /// so an empty directory is a spool that has lost its history rather than one that has none.
    boundary: u64,
    /// Whether a boundary was recorded and could not be read back.
    unreadable_boundary: bool,
    /// The most bytes this spool has held at once since it was opened.
    ///
    /// Room is made before each write, so it never passes the capacity; it is what lets a caller
    /// see that rather than take it on trust.
    peak_bytes: u64,
    /// The boundary this spool last wrote down, or read back when it opened.
    ///
    /// A position ahead of both this and the newest segment is one only memory holds, and each
    /// retention pass writes it down, so a spool reopened after output it did not take - privacy
    /// mode's, or a stopped spool's - continues the session's cursor rather than reusing it.
    published: u64,
    /// The segment being written, held open.
    ///
    /// Terminal output arrives in small batches — often one line at a time — and opening and
    /// closing a file for each of them makes the session's own output path the slowest thing in
    /// the host. The handle is kept for as long as the segment is the one being appended to.
    open_segment: Option<(PathBuf, Arc<std::fs::File>)>,
    /// Where this spool stopped taking output, and why, when it has.
    ///
    /// A spool that could not make room, open or write a segment, or publish its boundary takes
    /// nothing more until a retention pass finds that it can, or, for a boundary that could not be
    /// written, until an append does, and keeps everything it already holds: dropping it would
    /// take its files out of the account while they were still on the disk, and out of reach of
    /// the passes that collect them.
    suspended: Option<Suspension>,
    /// The write to the open segment that is owed and not yet made, if there is one.
    owed: Arc<OwedWrite>,
    /// The stop a test arranges in the next write made with the session let go.
    #[cfg(feature = "testing")]
    pause: SpoolPause,
    /// A write that stops part way, which a test arranges: the next write lays down this many
    /// bytes and then fails.
    #[cfg(test)]
    short_write: Option<usize>,
    /// Whether a test has arranged that a file cannot be cut back after a failed write.
    #[cfg(test)]
    refuse_cut: bool,
    /// Whether a test has arranged that a segment cannot be removed.
    #[cfg(test)]
    refuse_remove: bool,
}

/// Where a spool stopped taking output, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Suspension {
    /// The first cursor the spool did not take.
    at: u64,
    /// What stops it now, in words a person can act on: the obstacle the last attempt to take
    /// output again found, which is the one `boundary` says whether it is.
    reason: String,
    /// Whether a later pass may let it take output again.
    ///
    /// False when a write failed and this host could neither cut the file back to what it counted
    /// nor read how much the file holds: past that, where the next byte would land in the file is
    /// not something this host knows, so nothing more is written to this spool.
    resumable: bool,
    /// Whether what stops it now is a boundary that could not be written.
    ///
    /// Another program can hold the boundary for a moment, and the output path does not wait for
    /// it, so the next append tries it again, as a retention pass does. The other stops - a
    /// segment that could not be removed, opened or written - wait for a retention pass.
    boundary: bool,
}

/// Why a spool could not make room for a write.
#[derive(Clone, Debug, PartialEq, Eq)]
struct NoRoom {
    /// What went wrong, in words a person can act on.
    reason: String,
    /// Whether the boundary that has to be written before anything goes could not be written.
    boundary: bool,
}

/// Why a write into the newest segment failed, and how much of it the segment now holds.
#[derive(Clone, Debug, PartialEq, Eq)]
struct WriteFailure {
    /// How many of the bytes the segment is counted as holding.
    kept: u64,
    /// What went wrong, in words a person can act on.
    reason: String,
    /// Whether a later pass may let the spool take output again.
    resumable: bool,
}

/// Where an attempt to let a stopped spool take output again left it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Resumption {
    /// Still stopped where it first stopped: nothing was written.
    Stopped,
    /// Taking output again.
    Taking,
    /// It wrote from where it was asked to and stopped again, at the first cursor it did not take.
    StoppedLater,
}

/// Joins the ranges two steps of one append gave up, the earlier first.
fn joined(
    earlier: Option<(u64, u64, u64)>,
    later: Option<(u64, u64, u64)>,
) -> Option<(u64, u64, u64)> {
    match (earlier, later) {
        (Some((from, _, before)), Some((_, to, gone))) => Some((from, to, before + gone)),
        (earlier, later) => earlier.or(later),
    }
}

#[derive(Clone, Debug)]
struct Segment {
    start: u64,
    len: u64,
    path: PathBuf,
    /// When this segment was first written.
    ///
    /// It bounds how much older than its newest byte a segment's oldest byte can be, because a
    /// segment is rotated once it reaches [`SEGMENT_ROTATION_MS`] whether or not it is full.
    /// Without that, one slow session could hold a month of output in a segment whose newest byte
    /// was written this minute and never be collected.
    started_at_ms: u64,
    /// When this segment was last written, as the host reads it back after a restart.
    ///
    /// Section 20's seven-day bound is about when output was produced, and a spool that survives
    /// a restart has to answer that without a record of its own. The file's own modification time
    /// is what the filesystem already keeps, so it is what this reads. Eviction reads the newest
    /// byte rather than the oldest, which is the direction that cannot delete output too early.
    written_at_ms: u64,
    /// Whether this segment takes no more bytes.
    ///
    /// A segment a write failed on is closed to further writes, whatever the failure left in it:
    /// the next byte starts a new segment, so no write lands after bytes this host did not count.
    sealed: bool,
    /// Bytes a failed write may have left in the file beyond what it counted.
    ///
    /// Nought unless a write failed and neither cutting the file back nor reading its length
    /// answered. They are counted against the cap until the segment goes, because a byte that may
    /// be on the disk is not one to count as free.
    uncertain: u64,
}

impl Segment {
    /// Recovery validates each range. An append checks the whole write before it extends one.
    const fn end(&self) -> u64 {
        self.start + self.len
    }
}

/// The write to the spool that is in flight, and the failure it left, shared between the spool and
/// the write.
///
/// The spool counts the bytes of a write as held when the write is owed, and the file has them
/// only when it is made. Until then nothing else may write to the segment, so an appender waits for
/// the write that is in flight, and a failure the write left is settled by the next thing that
/// enters the history. Each write has a number, so that a write that was made and is dropped later
/// cannot end the one that came after it.
#[derive(Debug, Default)]
struct OwedWrite {
    state: std::sync::Mutex<OwedState>,
    done: std::sync::Condvar,
}

#[derive(Debug, Default)]
struct OwedState {
    /// The number of the write in flight, or none.
    in_flight: Option<u64>,
    /// The number the next write is given.
    next: u64,
    failed: Option<SpoolWriteFailed>,
    /// The segment's file and the handle a write opened it with, for the spool to keep writing
    /// through.
    reopened: Option<(PathBuf, Arc<std::fs::File>)>,
    /// Whether a discard of the retained output met a write in flight and left the window and the
    /// spool where they were, so that whoever sees that write end owes the discard.
    ///
    /// It is set under the same lock that says whether a write is in flight, so a write that ends
    /// just after a discard looked at it is never missed. A discard that is made clears it.
    discard_deferred: bool,
}

impl OwedWrite {
    fn lock(&self) -> std::sync::MutexGuard<'_, OwedState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Notes that a write is owed, and gives it its number. There is at most one.
    fn begin(&self) -> u64 {
        let mut state = self.lock();
        debug_assert!(
            state.in_flight.is_none(),
            "an appender waits for the write in flight before it plans another"
        );
        state.next += 1;
        let ticket = state.next;
        state.in_flight = Some(ticket);
        ticket
    }

    /// Whether every write the spool owed has been made and settled: none is in flight, and none
    /// has failed and left its failure for the next pass to settle.
    fn settled(&self) -> bool {
        let state = self.lock();
        state.in_flight.is_none() && state.failed.is_none()
    }

    /// Says that a discard of the retained output is owed, when a write is in flight.
    ///
    /// The look and the mark are one step under the lock the write ends under, so a write either
    /// is in flight and is marked, or has ended and the caller may discard.
    fn defer_discard_if_in_flight(&self) -> bool {
        let mut state = self.lock();
        if state.in_flight.is_some() {
            state.discard_deferred = true;
            true
        } else {
            false
        }
    }

    /// Whether a discard met a write in flight and has not been made since.
    fn discard_deferred(&self) -> bool {
        self.lock().discard_deferred
    }

    /// Notes that the discard is being made now.
    fn clear_discard_deferred(&self) {
        self.lock().discard_deferred = false;
    }

    /// Waits until no write is in flight. This is the one wait of the output path: the appender
    /// makes it at the head of an append, where the write it waits for is its own earlier one and
    /// none is in flight. Nothing that reads, discards or collects waits here.
    fn wait_idle(&self) {
        let mut state = self.lock();
        while state.in_flight.is_some() {
            state = self
                .done
                .wait(state)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    /// Waits until no write is in flight, for at most `bound`, and says whether none is. It holds
    /// no lock but the one the write ends under, which the wait lets go of.
    fn wait_idle_for(&self, bound: std::time::Duration) -> bool {
        let state = self.lock();
        let (state, _) = self
            .done
            .wait_timeout_while(state, bound, |state| state.in_flight.is_some())
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.in_flight.is_none()
    }

    /// Ends write number `ticket`, leaving its failure when it failed and the handle it opened
    /// when it opened one. A write that is no longer the one in flight has nothing to end.
    fn finish(
        &self,
        ticket: u64,
        failed: Option<SpoolWriteFailed>,
        reopened: Option<(PathBuf, Arc<std::fs::File>)>,
    ) {
        let mut state = self.lock();
        if state.in_flight != Some(ticket) {
            return;
        }
        state.in_flight = None;
        if failed.is_some() {
            state.failed = failed;
        }
        if reopened.is_some() {
            state.reopened = reopened;
        }
        self.done.notify_all();
    }

    /// Ends write number `ticket` as a failure if it is still the one in flight, which is a write
    /// that was dropped without being made. A write that was made, or that a later write has
    /// replaced, is left alone.
    fn abandon(&self, ticket: u64, failed: impl FnOnce() -> SpoolWriteFailed) {
        let mut state = self.lock();
        if state.in_flight == Some(ticket) {
            state.in_flight = None;
            state.failed = Some(failed());
            self.done.notify_all();
        }
    }

    fn take_outcome(
        &self,
    ) -> (
        Option<SpoolWriteFailed>,
        Option<(PathBuf, Arc<std::fs::File>)>,
    ) {
        let mut state = self.lock();
        (state.failed.take(), state.reopened.take())
    }
}

/// A write of output to the newest spool segment that has been counted and not yet made.
///
/// The history hands it to its caller, who makes it with the session let go: the write is a call
/// to the disk, and everything that waits for the session waits for it otherwise. A write that is
/// dropped unmade is a write that failed.
#[derive(Debug)]
#[must_use = "the spool counts these bytes as held, so the write has to be made"]
pub struct SpoolWrite {
    /// The handle the segment is written through, or none where the write opens the segment first
    /// because a retention pass let go of the handle.
    file: Option<Arc<std::fs::File>>,
    /// The segment's file.
    path: PathBuf,
    /// The cursor the segment starts at, which says which segment this write belongs to.
    segment_start: u64,
    /// The cursor the bytes start at.
    cursor: u64,
    /// How many bytes the segment held before this write.
    counted: u64,
    /// How many bytes this write lays down.
    len: u64,
    owed: Arc<OwedWrite>,
    /// This write's number among the writes the spool has owed.
    ticket: u64,
    #[cfg(feature = "testing")]
    pause: SpoolPause,
    #[cfg(test)]
    short: Option<usize>,
}

/// A write that did not reach the file, and what the history needs to settle it.
#[derive(Debug)]
struct SpoolWriteFailed {
    segment_start: u64,
    cursor: u64,
    counted: u64,
    attempted: u64,
    reason: String,
    /// The file the write was made to, kept here because the spool lets go of its own handle on
    /// every retention pass; none where the segment could not be opened and nothing was written.
    file: Option<Arc<std::fs::File>>,
}

impl SpoolWrite {
    /// Makes the write. `bytes` are the ones the history was given. Returns whether it reached
    /// the file; a failure is left in the spool, and the history settles it
    /// ([`OutputHistory::settle_spool_write`]).
    pub fn perform(&self, bytes: &[u8]) -> bool {
        debug_assert_eq!(
            bytes.len() as u64,
            self.len,
            "the write is made with the bytes it was counted for"
        );
        #[cfg(feature = "testing")]
        self.pause.wait();
        let (file, reopened) = match &self.file {
            Some(file) => (Arc::clone(file), None),
            None => match open_segment(&self.path, false) {
                Ok(file) => {
                    let file = Arc::new(file);
                    (Arc::clone(&file), Some((self.path.clone(), file)))
                }
                Err(error) => {
                    let failed = self.failed(
                        None,
                        format!(
                            "segment {} could not be opened: {error}",
                            segment_name(&self.path)
                        ),
                    );
                    self.owed.finish(self.ticket, Some(failed), None);
                    return false;
                }
            },
        };
        #[cfg(test)]
        let written = match self.short {
            Some(keep) => append_open(&file, &bytes[..keep.min(bytes.len())])
                .and_then(|()| Err(std::io::Error::other("the write stopped part way"))),
            None => append_open(&file, bytes),
        };
        #[cfg(not(test))]
        let written = append_open(&file, bytes);
        let failed = written.err().map(|error| {
            self.failed(
                Some(Arc::clone(&file)),
                format!(
                    "segment {} could not be written: {error}",
                    segment_name(&self.path)
                ),
            )
        });
        let made = failed.is_none();
        self.owed.finish(self.ticket, failed, reopened);
        made
    }

    fn failed(&self, file: Option<Arc<std::fs::File>>, reason: String) -> SpoolWriteFailed {
        SpoolWriteFailed {
            segment_start: self.segment_start,
            cursor: self.cursor,
            counted: self.counted,
            attempted: self.len,
            reason,
            file,
        }
    }
}

impl Drop for SpoolWrite {
    fn drop(&mut self) {
        self.owed.abandon(self.ticket, || {
            self.failed(
                self.file.clone(),
                "the write to the spool was dropped before it was made".to_owned(),
            )
        });
    }
}

/// A handle on the write a spool owes, which says whether a discard met that write in flight and
/// waits for the write to end.
///
/// It holds no lock of the session's, and nothing waits on it with one: it is what the task that
/// made the write, and the privacy call, keep once the session is let go.
#[derive(Clone, Debug)]
pub struct SpoolWriteWatch(Arc<OwedWrite>);

impl SpoolWriteWatch {
    /// Whether a discard of the retained output met a write in flight and has not been made since.
    #[must_use]
    pub fn discard_deferred(&self) -> bool {
        self.0.discard_deferred()
    }

    /// Waits until no write is in flight, for at most `bound`, and says whether none is.
    #[must_use]
    pub fn wait_idle_for(&self, bound: std::time::Duration) -> bool {
        self.0.wait_idle_for(bound)
    }
}

impl SpoolWrite {
    /// Returns the handle that watches this write and the ones after it.
    pub fn watch(&self) -> SpoolWriteWatch {
        SpoolWriteWatch(Arc::clone(&self.owed))
    }
}

impl Spool {
    /// Opens a spool that is already there, creating and repairing nothing.
    fn read_existing(directory: PathBuf, layout: SpoolLayout) -> Result<Self> {
        // A spool that already has segments is this session's own history from before a restart.
        // Starting with an empty index would report it as a gap while the bytes sat on disk.
        let mut segments: Vec<Segment> = Vec::new();
        let entries = std::fs::read_dir(&directory)
            .map_err(|error| WorkerError::storage("read the output spool", error))?;
        for entry in entries {
            let entry =
                entry.map_err(|error| WorkerError::storage("read the output spool", error))?;
            let path = entry.path();
            let Some(stem) = path.file_stem().and_then(std::ffi::OsStr::to_str) else {
                continue;
            };
            if path.extension().is_none_or(|extension| extension != "out") {
                continue;
            }
            let Ok(start) = stem.parse::<u64>() else {
                continue;
            };
            // The size and the time come from the file itself, not from `DirEntry::metadata`: on
            // Windows that reads what NTFS keeps in the directory entry, which it does not bring
            // up to date while a handle to the file is open, so a segment still being written
            // would read shorter than it is. A segment that went between the listing and this
            // read is a range the spool no longer holds.
            let metadata = match std::fs::metadata(&path) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(WorkerError::storage("read the output spool", error)),
            };
            let len = metadata.len();
            let written_at_ms = metadata
                .modified()
                .ok()
                .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |since| {
                    u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
                });
            segments.push(Segment {
                start,
                len,
                path,
                // A restart cannot tell when a segment was started, and the modification time is
                // the later of the two, so both read it: the segment is treated as if every byte
                // in it were as new as its newest, which keeps rather than deletes.
                started_at_ms: written_at_ms,
                written_at_ms,
                // The index is the file's own length, so a write may continue it.
                sealed: false,
                uncertain: 0,
            });
        }
        segments.sort_by_key(|segment| segment.start);
        let (total_bytes, from_segments) = Self::segment_bounds(&segments)?;
        let recorded = read_boundary(&directory);
        let boundary = match recorded {
            RecordedBoundary::At(at) => at.max(from_segments),
            RecordedBoundary::None | RecordedBoundary::Unreadable => from_segments,
        };
        Ok(Self {
            segments: segments.into(),
            total_bytes,
            boundary,
            unreadable_boundary: recorded == RecordedBoundary::Unreadable,
            peak_bytes: total_bytes,
            published: match recorded {
                RecordedBoundary::At(at) => at,
                RecordedBoundary::None | RecordedBoundary::Unreadable => 0,
            },
            ..Self::empty(directory, layout)
        })
    }

    fn segment_bounds(segments: &[Segment]) -> Result<(u64, u64)> {
        let overflow = || {
            WorkerError::storage(
                "read the output spool",
                std::io::Error::new(std::io::ErrorKind::InvalidData, "output range overflow"),
            )
        };
        let mut total = 0_u64;
        let mut boundary = 0;
        for segment in segments {
            let end = segment
                .start
                .checked_add(segment.len)
                .ok_or_else(overflow)?;
            total = total.checked_add(segment.len).ok_or_else(overflow)?;
            boundary = boundary.max(end);
        }
        Ok((total, boundary))
    }

    fn empty(directory: PathBuf, layout: SpoolLayout) -> Self {
        Self {
            directory,
            layout,
            segments: VecDeque::new(),
            total_bytes: 0,
            boundary: 0,
            unreadable_boundary: false,
            peak_bytes: 0,
            published: 0,
            open_segment: None,
            suspended: None,
            owed: Arc::default(),
            #[cfg(feature = "testing")]
            pause: SpoolPause::default(),
            #[cfg(test)]
            short_write: None,
            #[cfg(test)]
            refuse_cut: false,
            #[cfg(test)]
            refuse_remove: false,
        }
    }

    fn next_cursor(&self) -> u64 {
        self.boundary
    }

    fn oldest_cursor(&self) -> Option<u64> {
        self.segments.front().map(|segment| segment.start)
    }

    /// Remembers where the session's output has reached, whether this spool took it or not.
    ///
    /// It is what the boundary publishes. A spool that stopped, or that retention was turned off
    /// for, did not take everything; its boundary still says where the output got to, so a spool
    /// reopened over this directory continues the session's cursor rather than reusing cursors
    /// already given out, and a reader is told the range it does not hold.
    fn note_position(&mut self, cursor: u64) {
        self.boundary = self.boundary.max(cursor);
    }

    /// Writes one append, making room for each piece before it is written, and returns the range
    /// the append gave up to make that room: its first cursor, the first cursor still held, and
    /// how many bytes went.
    ///
    /// A piece never needs more than one segment of room, and the layout keeps a segment within
    /// the capacity, so once the older segments have gone the room is there; the segment a piece
    /// is written into is never the one given up for it. A cursor that does not continue the
    /// newest segment starts a new one, because a segment's bytes are the cursors from its start
    /// in order, and so does a segment a write failed on.
    ///
    /// Nothing here stands over the capacity. When the room cannot be made, or a segment cannot be
    /// opened or written, the spool stops at the first cursor it did not take, keeps everything it
    /// holds, and takes nothing more until a retention pass finds that it can, or, when the
    /// boundary could not be written, until the next append does.
    fn append(&mut self, start: u64, bytes: &[u8]) -> Option<(u64, u64, u64)> {
        if self.suspended.is_some() {
            return None;
        }
        let mut evicted: Option<(u64, u64, u64)> = None;
        let mut written = 0_usize;
        while written < bytes.len() {
            let cursor = start + written as u64;
            let now_ms = kr_ipc::now_ms().get();
            let rotate = self.segments.back().is_none_or(|segment| {
                segment.sealed
                    || segment.len >= self.layout.segment_bytes
                    || now_ms.saturating_sub(segment.started_at_ms) >= SEGMENT_ROTATION_MS
                    || segment.end() != cursor
            });
            let room = if rotate {
                self.layout.segment_bytes
            } else {
                self.segments
                    .back()
                    .map_or(self.layout.segment_bytes, |segment| {
                        self.layout.segment_bytes.saturating_sub(segment.len)
                    })
            };
            let take = usize::try_from(room)
                .unwrap_or(usize::MAX)
                .min(bytes.len() - written);
            let (made, failure) = self.make_room(take as u64, !rotate, cursor);
            evicted = joined(evicted, made);
            if let Some(no_room) = failure {
                self.suspend(cursor, no_room.reason, true, no_room.boundary);
                break;
            }
            if rotate {
                let path = self.directory.join(format!("{cursor:020}.out"));
                match open_segment(&path, true) {
                    Ok(file) => {
                        self.open_segment = Some((path.clone(), Arc::new(file)));
                        self.segments.push_back(Segment {
                            start: cursor,
                            len: 0,
                            path,
                            started_at_ms: now_ms,
                            written_at_ms: now_ms,
                            sealed: false,
                            uncertain: 0,
                        });
                    }
                    Err(error) => {
                        self.suspend(
                            cursor,
                            format!(
                                "segment {} could not be opened: {error}",
                                segment_name(&path)
                            ),
                            true,
                            false,
                        );
                        break;
                    }
                }
            }
            if let Err(failed) = self.write_newest(&bytes[written..written + take]) {
                self.suspend(cursor + failed.kept, failed.reason, failed.resumable, false);
                break;
            }
            written += take;
        }
        evicted
    }

    /// Writes bytes at the end of the newest segment, and counts them once they are there.
    fn write_newest(&mut self, bytes: &[u8]) -> std::result::Result<(), WriteFailure> {
        let Some(segment) = self.segments.back() else {
            return Err(WriteFailure {
                kept: 0,
                reason: "no segment was open to write into".to_owned(),
                resumable: true,
            });
        };
        let path = segment.path.clone();
        let counted = segment.len;
        // A segment that holds bytes is opened again only where it still is. Creating it again
        // would put the next bytes at the start of an empty file, where a reader of the cursors
        // the index gives the segment would find them in place of what was there.
        let holds_bytes = counted > 0 || segment.uncertain > 0;
        // Borrowed separately from the segment, because the handle lives beside the index rather
        // than inside it: a segment that is evicted takes its entry, not this handle.
        let handle = match self.open_segment.as_ref() {
            Some((open, file)) if *open == path => Arc::clone(file),
            _ => match open_segment(&path, !holds_bytes) {
                Ok(file) => {
                    let file = Arc::new(file);
                    self.open_segment = Some((path.clone(), Arc::clone(&file)));
                    file
                }
                Err(error) => {
                    return Err(WriteFailure {
                        kept: 0,
                        reason: format!(
                            "segment {} could not be opened: {error}",
                            segment_name(&path)
                        ),
                        resumable: true,
                    });
                }
            },
        };
        #[cfg(test)]
        let written = match self.short_write.take() {
            Some(keep) => append_open(&handle, &bytes[..keep.min(bytes.len())])
                .and_then(|()| Err(std::io::Error::other("the write stopped part way"))),
            None => append_open(&handle, bytes),
        };
        #[cfg(not(test))]
        let written = append_open(&handle, bytes);
        if let Err(error) = written {
            let reason = format!(
                "segment {} could not be written: {error}",
                segment_name(&path)
            );
            return Err(self.settle_failed_write(
                &path,
                &handle,
                counted,
                bytes.len() as u64,
                reason,
            ));
        }
        self.count_written(bytes.len() as u64);
        Ok(())
    }

    /// Counts bytes as held by the newest segment.
    fn count_written(&mut self, len: u64) {
        let segment = self.segments.back_mut().expect("a segment exists");
        segment.len += len;
        self.boundary = self.boundary.max(segment.end());
        // The newest byte's time, not the oldest: a segment is past its retention only when
        // everything in it is, which is the direction that cannot delete output too early.
        segment.written_at_ms = kr_ipc::now_ms().get();
        self.total_bytes += len;
        self.peak_bytes = self.peak_bytes.max(self.total_bytes);
    }

    /// Takes an append that needs nothing but a write to the newest segment, and leaves the write
    /// to the caller.
    ///
    /// That is nearly every append: the bytes continue the newest segment, fit in it, and fit
    /// within the capacity, so no segment has to be created and none given up. The caller makes the
    /// write when it has let go of whatever it was holding, because a write to a disk that is busy
    /// with other work can take as long as the disk likes. The bytes are counted as held now, as
    /// they will be once the write is made, and [`Spool::settle_failed_write_of`] takes them back
    /// if it fails. Anything else - a segment to create, room to make, a spool that has stopped -
    /// returns `None` and is made by [`Spool::append`] as before.
    fn take_plain_append(&mut self, start: u64, bytes: &[u8], now_ms: u64) -> Option<SpoolWrite> {
        if self.suspended.is_some() {
            return None;
        }
        let segment = self.segments.back()?;
        let len = bytes.len() as u64;
        if segment.sealed
            || segment.end() != start
            || len > self.layout.segment_bytes.saturating_sub(segment.len)
            || now_ms.saturating_sub(segment.started_at_ms) >= SEGMENT_ROTATION_MS
            || self.total_bytes.saturating_add(len) > self.layout.capacity_bytes
        {
            return None;
        }
        let file = match self.open_segment.as_ref() {
            Some((open, file)) if *open == segment.path => Some(Arc::clone(file)),
            // A pass let go of the handle. A segment that holds bytes is opened again where it
            // still is, by the write itself; one that holds none is created, which an append that
            // is not owed does.
            _ if segment.len > 0 || segment.uncertain > 0 => None,
            _ => return None,
        };
        let write = SpoolWrite {
            file,
            path: segment.path.clone(),
            segment_start: segment.start,
            cursor: start,
            counted: segment.len,
            len,
            owed: Arc::clone(&self.owed),
            ticket: self.owed.begin(),
            #[cfg(feature = "testing")]
            pause: self.pause.clone(),
            #[cfg(test)]
            short: self.short_write.take(),
        };
        self.count_written(len);
        Some(write)
    }

    /// Whether the files hold what the spool counts as held. A write still to be made, one that
    /// failed and is not yet settled, and a spool that has stopped taking output while its window
    /// holds the bytes it could not write, are each bytes the count has and the files do not, and
    /// the files take them without the count moving.
    fn files_hold_the_count(&self) -> bool {
        self.suspended.is_none() && self.owed.settled()
    }

    /// Settles the failure the last owed write left, if it left one.
    fn settle_finished_write(&mut self) {
        let (failed, reopened) = self.owed.take_outcome();
        if let Some((path, file)) = reopened
            && self.open_segment.is_none()
            && self
                .segments
                .back()
                .is_some_and(|segment| segment.path == path)
        {
            self.open_segment = Some((path, file));
        }
        if let Some(failed) = failed {
            self.settle_failed_write_of(failed);
        }
    }

    /// Takes back the bytes of a write that was counted and did not reach the file, and settles
    /// the failure as [`Spool::append`] settles one it makes itself.
    ///
    /// A segment that retention has removed since is not written to, and there is nothing left to
    /// settle; neither is one a newer segment has followed.
    fn settle_failed_write_of(&mut self, failed: SpoolWriteFailed) {
        let Some(segment) = self.segments.back_mut() else {
            return;
        };
        if segment.start != failed.segment_start || segment.sealed {
            return;
        }
        debug_assert_eq!(
            segment.len,
            failed.counted + failed.attempted,
            "nothing wrote to the segment between the plan and the settlement"
        );
        segment.len = segment.len.saturating_sub(failed.attempted);
        let path = segment.path.clone();
        self.total_bytes = self.total_bytes.saturating_sub(failed.attempted);
        let Some(file) = failed.file else {
            // The segment could not be opened, so nothing reached it: the bytes are taken back and
            // the spool stops where they began, as it does for an open it makes itself.
            self.suspend(failed.cursor, failed.reason, true, false);
            return;
        };
        let outcome = self.settle_failed_write(
            &path,
            &file,
            failed.counted,
            failed.attempted,
            failed.reason,
        );
        self.suspend(
            failed.cursor + outcome.kept,
            outcome.reason,
            outcome.resumable,
            false,
        );
    }

    /// Settles a write that failed part way, so that the index and the file agree again.
    ///
    /// The file is cut back to what the index counts, and the cut is checked. Where it cannot be
    /// made, the file's own length says how many of the bytes it holds, and those are counted: a
    /// write lays its bytes down in order, so what reached the file is the start of them, at the
    /// cursors the index expects. Where neither answers, the whole piece is counted as possibly
    /// there and the spool writes nothing more. Either way the segment takes no further bytes, and
    /// one that holds none leaves the index.
    ///
    /// `path` and `file` are the segment's path and the handle the write was made through, which
    /// the caller names because the spool's own handle is not always the one.
    fn settle_failed_write(
        &mut self,
        path: &Path,
        file: &std::fs::File,
        counted: u64,
        attempted: u64,
        reason: String,
    ) -> WriteFailure {
        #[cfg(test)]
        let may_cut = !self.refuse_cut;
        #[cfg(not(test))]
        let may_cut = true;
        let (kept, uncertain) = if may_cut && cut_back(path, counted) {
            (0, 0)
        } else {
            match file.metadata() {
                Ok(metadata) => (metadata.len().saturating_sub(counted).min(attempted), 0),
                Err(_) => (0, attempted),
            }
        };
        self.open_segment = None;
        let segment = self.segments.back_mut().expect("the segment being written");
        segment.sealed = true;
        segment.len += kept;
        segment.uncertain += uncertain;
        let end = segment.end();
        let empty = segment.len == 0 && segment.uncertain == 0;
        self.total_bytes += kept + uncertain;
        self.peak_bytes = self.peak_bytes.max(self.total_bytes);
        self.boundary = self.boundary.max(end);
        if empty {
            // Nothing of it is on the disk, so the next segment to start at this cursor is the only
            // entry that names its file.
            if let Some(gone) = self.segments.pop_back() {
                let _ = std::fs::remove_file(&gone.path);
            }
        }
        let resumable = uncertain == 0;
        WriteFailure {
            kept,
            reason: if resumable {
                reason
            } else {
                format!("{reason}, and how much of it reached the file could not be read back")
            },
            resumable,
        }
    }

    /// Gives up the oldest segments until `needed` more bytes fit within the capacity.
    ///
    /// The boundary is published before the first segment goes, as every eviction publishes it.
    /// `keep_newest` keeps the segment the bytes are about to be written into. Returns the range
    /// that went, and why the room could not be made when it could not: a boundary that could not
    /// be written, or a segment that could not be removed and is still counted. What went before a
    /// failure is still returned, so a reader is told which bound took it.
    fn make_room(
        &mut self,
        needed: u64,
        keep_newest: bool,
        cursor: u64,
    ) -> (Option<(u64, u64, u64)>, Option<NoRoom>) {
        if self.total_bytes.saturating_add(needed) <= self.layout.capacity_bytes {
            return (None, None);
        }
        if !self.record_boundary() {
            return (
                None,
                Some(NoRoom {
                    reason: "this session's spool boundary could not be written, so nothing was \
                             removed to make room"
                        .to_owned(),
                    boundary: true,
                }),
            );
        }
        let from = self.oldest_cursor().unwrap_or(cursor);
        let mut gone = 0;
        let mut failure = None;
        while self.total_bytes.saturating_add(needed) > self.layout.capacity_bytes {
            if self.segments.is_empty() || (keep_newest && self.segments.len() == 1) {
                failure = Some(NoRoom {
                    reason: format!(
                        "{needed} bytes do not fit within this session's spool capacity of {} \
                         bytes",
                        self.layout.capacity_bytes
                    ),
                    boundary: false,
                });
                break;
            }
            match self.drop_oldest() {
                Ok(went) => gone += went,
                Err(reason) => {
                    failure = Some(NoRoom {
                        reason,
                        boundary: false,
                    });
                    break;
                }
            }
        }
        let made = (gone > 0).then(|| (from, self.oldest_cursor().unwrap_or(cursor), gone));
        (made, failure)
    }

    /// Stops taking output at `at`, for `reason`, unless it has already stopped.
    ///
    /// The first stop is the one kept, because it is where the output this spool did not take
    /// begins.
    fn suspend(&mut self, at: u64, reason: String, resumable: bool, boundary: bool) {
        if self.suspended.is_none() {
            self.suspended = Some(Suspension {
                at,
                reason,
                resumable,
                boundary,
            });
        }
    }

    /// Whether what stops the spool now is a boundary that could not be written.
    fn awaits_boundary(&self) -> bool {
        self.suspended
            .as_ref()
            .is_some_and(|suspension| suspension.boundary)
    }

    /// Returns the first cursor this spool did not take, while it has stopped.
    fn suspended_at(&self) -> Option<u64> {
        self.suspended.as_ref().map(|suspension| suspension.at)
    }

    /// Returns where this spool stopped taking output, and why.
    fn suspension(&self) -> Option<(u64, &str)> {
        self.suspended
            .as_ref()
            .map(|suspension| (suspension.at, suspension.reason.as_str()))
    }

    /// Takes output again, because nothing it held is left to be owed anything.
    fn clear_suspension(&mut self) {
        self.suspended = None;
    }

    /// Takes output again from `from`, writing `pending` there first, when it can.
    ///
    /// Room is made for what is pending, and for at least one byte, before anything is written,
    /// so a spool whose oldest segment still cannot be removed stays stopped where it first
    /// stopped rather than stopping again at the next append. A write that stops part way keeps
    /// what it wrote: the spool stops again at the first cursor it did not take, and the next
    /// attempt starts there, never before it, so no byte is written twice. Returns where that left
    /// the spool, and the range it gave up to make room, whatever it came to.
    fn resume(&mut self, from: u64, pending: &[u8]) -> (Resumption, Option<(u64, u64, u64)>) {
        let Some(held) = self.suspended.take() else {
            return (Resumption::Taking, None);
        };
        if !held.resumable {
            self.suspended = Some(held);
            return (Resumption::Stopped, None);
        }
        let (made, failure) = self.make_room((pending.len() as u64).max(1), false, from);
        if let Some(no_room) = failure {
            // Still stopped where it first stopped, and for what it has found this time: an append
            // tries the boundary again, and only a retention pass tries anything else.
            self.suspended = Some(Suspension {
                reason: no_room.reason,
                boundary: no_room.boundary,
                ..held
            });
            return (Resumption::Stopped, made);
        }
        let written = self.append(from, pending);
        let evicted = joined(made, written);
        if self.suspended.is_some() {
            return (Resumption::StoppedLater, evicted);
        }
        (Resumption::Taking, evicted)
    }

    /// Removes the oldest segment and returns how many bytes went.
    ///
    /// The boundary is on disk before this is called, because the segment being deleted is part
    /// of what says where the output got to: a crash between the delete and the write would put
    /// the spool back in the condition the boundary exists to prevent.
    ///
    /// A file this host could not remove stays in the accounting, and the refusal names it.
    /// Dropping the entry while the bytes were still on disk would make the spool report less than
    /// it holds, and the next capacity pass would then delete something it did not need to.
    fn drop_oldest(&mut self) -> std::result::Result<u64, String> {
        let Some(segment) = self.segments.front().cloned() else {
            return Ok(0);
        };
        // The newest segment can also be the oldest, and retention may take it: the handle it is
        // being written through is dropped with it, so the next append opens a new one.
        if self
            .open_segment
            .as_ref()
            .is_some_and(|(path, _)| *path == segment.path)
        {
            self.open_segment = None;
        }
        #[cfg(test)]
        if self.refuse_remove {
            return Err(format!(
                "segment {} could not be removed: a test refuses it",
                segment_name(&segment.path)
            ));
        }
        match std::fs::remove_file(&segment.path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!(
                    "segment {} could not be removed: {error}",
                    segment_name(&segment.path)
                ));
            }
        }
        self.segments.pop_front();
        let went = segment.len + segment.uncertain;
        self.total_bytes -= went;
        Ok(went)
    }

    /// Writes the position down when only memory holds it, and says whether the record is current.
    ///
    /// While the spool takes everything its newest segment says where the output reached, so
    /// nothing is written then. Output the spool did not take - privacy mode's, or a stopped
    /// spool's - moves the position past it, and the record written here is what lets a spool
    /// reopened over this directory continue from there.
    fn publish_position(&mut self) -> bool {
        let shown = self
            .published
            .max(self.segments.back().map_or(0, Segment::end));
        if self.boundary <= shown {
            return true;
        }
        self.record_boundary()
    }

    /// Publishes the boundary before anything that supports it is deleted.
    ///
    /// Returns false when it could not be written, and then nothing is deleted: the retained
    /// output stays and the bound is breached until the next pass, which is the lesser of the two
    /// failures. Losing the record of where the output reached is the greater one.
    fn record_boundary(&mut self) -> bool {
        if !write_boundary(&self.directory, self.boundary) {
            return false;
        }
        self.published = self.boundary;
        true
    }

    /// Removes the segments that are entirely past the retention period, and says what it could
    /// not remove.
    ///
    /// Retention runs between appends rather than inside one, so it may take every segment: the
    /// next append starts a new one, and what stays readable meanwhile is the resident window.
    /// The room an append makes keeps its own guard, because there the newest segment is the one
    /// being written to.
    fn drop_older_than(&mut self, expires_before: u64) -> (u64, Option<String>) {
        if self
            .segments
            .front()
            .is_none_or(|segment| segment.written_at_ms >= expires_before)
        {
            return (0, None);
        }
        if !self.record_boundary() {
            // The boundary could not be published, so nothing that supports it is deleted.
            return (0, Some(BOUNDARY_UNWRITTEN.to_owned()));
        }
        let mut dropped = 0;
        while self
            .segments
            .front()
            .is_some_and(|segment| segment.written_at_ms < expires_before)
        {
            match self.drop_oldest() {
                Ok(went) => dropped += went,
                Err(reason) => return (dropped, Some(reason)),
            }
        }
        (dropped, None)
    }

    /// Removes the oldest segments until at least `bytes` have gone, and says what it could not
    /// remove.
    fn drop_at_least(&mut self, bytes: u64) -> (u64, Option<String>) {
        if bytes == 0 || self.segments.is_empty() {
            return (0, None);
        }
        if !self.record_boundary() {
            // The boundary could not be published, so nothing that supports it is deleted.
            return (0, Some(BOUNDARY_UNWRITTEN.to_owned()));
        }
        let mut dropped = 0;
        while dropped < bytes && !self.segments.is_empty() {
            match self.drop_oldest() {
                Ok(went) => dropped += went,
                Err(reason) => return (dropped, Some(reason)),
            }
        }
        (dropped, None)
    }

    /// Returns when the oldest retained segment was last written.
    fn oldest_written_at_ms(&self) -> Option<u64> {
        self.segments.front().map(|segment| segment.written_at_ms)
    }

    /// Reads what the spool holds from `start`, up to `wanted` bytes and never past `end`.
    ///
    /// It stops at the first range it does not hold, so one page never carries bytes from both
    /// sides of a hole as though they were one run. A cursor inside such a range is answered with
    /// where the range ends: the next segment the index has, or `end`. A segment whose file has
    /// gone from under the index, or holds less than the index says, is a range it does not hold.
    fn read_at(&self, start: u64, wanted: usize, end: u64) -> Result<Held> {
        let Some(first) = self
            .segments
            .iter()
            .position(|segment| start >= segment.start && start < segment.end())
        else {
            let to = self
                .segments
                .iter()
                .map(|segment| segment.start)
                .find(|&next| next > start)
                .map_or(end, |next| next.min(end));
            return Ok(Held::Missing { to });
        };
        let mut out = Vec::with_capacity(wanted);
        let mut cursor = start;
        let mut at = first;
        while out.len() < wanted && cursor < end {
            // The next segment continues this run only when it starts where the last one ended.
            let Some(segment) = self
                .segments
                .get(at)
                .filter(|segment| cursor >= segment.start && cursor < segment.end())
            else {
                break;
            };
            let offset = cursor - segment.start;
            let take = (segment.len - offset)
                .min((wanted - out.len()) as u64)
                .min(end - cursor);
            let chunk = match read_file_range(&segment.path, offset, take) {
                Ok(chunk) => chunk,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
                Err(error) => {
                    return Err(WorkerError::storage("read an output spool segment", error));
                }
            };
            cursor += chunk.len() as u64;
            out.extend_from_slice(&chunk);
            if (chunk.len() as u64) < take {
                break;
            }
            at += 1;
        }
        if out.is_empty() {
            let segment = &self.segments[first];
            return Ok(Held::Missing {
                to: segment.end().min(end),
            });
        }
        Ok(Held::Bytes(out))
    }

    /// Returns the ranges from the oldest segment up to `until` that no segment covers.
    ///
    /// The end is the boundary this spool reached, which is what makes a newest segment that has
    /// gone a range rather than a spool that simply ended earlier.
    fn uncovered(&self, until: u64) -> Vec<(u64, u64)> {
        let mut holes = Vec::new();
        let Some(first) = self.segments.front() else {
            return holes;
        };
        let mut reached = first.start;
        for segment in &self.segments {
            if segment.start >= until {
                break;
            }
            if segment.start > reached {
                holes.push((reached, segment.start));
            }
            reached = reached.max(segment.end());
        }
        let end = self.next_cursor().min(until);
        if reached < end {
            holes.push((reached, end));
        }
        holes
    }

    /// Returns how many bytes of the cursors from `from` to `to` the segments hold.
    fn covered(&self, from: u64, to: u64) -> u64 {
        self.segments
            .iter()
            .map(|segment| {
                segment
                    .end()
                    .min(to)
                    .saturating_sub(segment.start.max(from))
            })
            .sum()
    }

    /// Forgets the segments whose files have gone.
    ///
    /// A file that went from under the index is a range this host no longer holds, and counting it
    /// would make the session look larger than it is: the next capacity pass would evict output it
    /// did not need to. The range reads as a hole afterwards, as it did to any reader that reached
    /// it before. The newest segment is no exception, and the handle it is written through goes
    /// first: where the platform keeps a removed file until its last handle closes, as Windows
    /// does, the file is still there while this spool holds it open, and would be counted as held.
    /// The next write opens the newest segment again, and only where it still is; one that has gone
    /// is forgotten here, and the next byte starts a new segment.
    fn forget_vanished(&mut self) {
        self.open_segment = None;
        let mut kept = 0;
        self.segments.retain(|segment| {
            let gone = matches!(
                std::fs::symlink_metadata(&segment.path),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound
            );
            if !gone {
                kept += segment.len + segment.uncertain;
            }
            !gone
        });
        self.total_bytes = kept;
    }
}

/// What a spool's recorded boundary says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RecordedBoundary {
    /// No boundary has been written, which is a spool that has never evicted.
    None,
    /// The cursor after the last byte this spool was given.
    At(u64),
    /// A boundary was written and cannot be read back.
    ///
    /// What this host then cannot say is where its output got to, so it says that rather than
    /// guessing: the range reads as lost for a reason of its own.
    Unreadable,
}

/// Reads the boundary a spool recorded.
fn read_boundary(directory: &Path) -> RecordedBoundary {
    match std::fs::read_to_string(directory.join(BOUNDARY_FILE)) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => RecordedBoundary::None,
        Err(_) => RecordedBoundary::Unreadable,
        Ok(text) => text
            .trim()
            .parse::<u64>()
            .map_or(RecordedBoundary::Unreadable, RecordedBoundary::At),
    }
}

/// Writes the boundary down, replacing it in one step, and says whether it is published.
///
/// The temporary file and the rename are what make it one step: a crash during the write leaves
/// either the previous boundary or the new one, never half of either.
///
/// The answer matters. A full disk can refuse this write and still allow the deletions that
/// follow it, and a spool that deleted its segments over an unpublished boundary would come back
/// from a restart with no record of where its output had reached. So the answer is returned, and
/// the caller does not delete what the boundary describes until it is true.
///
/// The rename is made once and never waited for, although on Windows another program can hold the
/// boundary for a moment and refuse it: this runs on the session's output path, under the
/// session's lock, which must not pause. A refusal keeps every segment, and the next pass writes
/// the boundary again.
fn write_boundary(directory: &Path, boundary: u64) -> bool {
    let staging = directory.join("boundary.writing");
    if std::fs::write(&staging, boundary.to_string()).is_err() {
        let _ = std::fs::remove_file(&staging);
        return false;
    }
    if std::fs::rename(&staging, directory.join(BOUNDARY_FILE)).is_err() {
        let _ = std::fs::remove_file(&staging);
        return false;
    }
    true
}

/// A new spool is owner-only. On Windows it inherits the environment's access list.
fn create_owner_only(directory: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    use std::os::unix::fs::DirBuilderExt as _;

    if let Some(parent) = directory.parent() {
        std::fs::create_dir_all(parent)?;
    }
    #[cfg(unix)]
    let builder = {
        let mut builder = std::fs::DirBuilder::new();
        builder.mode(0o700);
        builder
    };
    #[cfg(not(unix))]
    let builder = std::fs::DirBuilder::new();
    builder.create(directory)
}

/// Opens a segment to append to it, creating it only when `create` says so.
fn open_segment(path: &Path, create: bool) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .create(create)
        .append(true)
        .open(path)
}

/// Cuts a segment back to `len` bytes, and says whether its file now holds exactly that many.
///
/// It opens a handle of its own to do it: the one the spool appends through may add to a file
/// and not shorten it, which is what a Windows handle opened to append is.
fn cut_back(path: &Path, len: u64) -> bool {
    std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .and_then(|file| {
            file.set_len(len)?;
            file.metadata()
        })
        .is_ok_and(|metadata| metadata.len() == len)
}

fn append_open(file: &std::fs::File, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;

    crate::input_domain::assert_not_held("a write to the spool");
    let mut file = file;
    file.write_all(bytes)
}

/// Names a segment by its file, which is what a person looking at the spool directory sees.
fn segment_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// Reads up to `len` bytes of a segment from `offset`, fewer only where the file ends.
fn read_file_range(path: &Path, offset: u64, len: u64) -> std::io::Result<Vec<u8>> {
    use std::io::{Read as _, Seek as _, SeekFrom};

    let mut file = std::fs::File::open(path)?;
    file.seek(SeekFrom::Start(offset))?;
    let mut buffer = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
    file.take(len).read_to_end(&mut buffer)?;
    Ok(buffer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursors_increase_by_the_bytes_written() {
        let mut history = OutputHistory::in_memory(1024);
        assert_eq!(history.append(b"hello").expect("append output"), 0);
        assert_eq!(history.append(b" world").expect("append output"), 5);
        assert_eq!(history.next_cursor(), 11);
    }

    #[test]
    fn a_page_returns_what_was_written_from_the_requested_cursor() {
        let mut history = OutputHistory::in_memory(1024);
        history.append(b"hello world").expect("append output");
        let page = history.page(6, 64).expect("pages");
        assert_eq!(page.bytes.as_slice(), b"world");
        assert_eq!(page.from_cursor.get(), 6);
        assert_eq!(page.next_cursor.get(), 11);
        assert!(!page.gap.is_present());
    }

    /// A reader that is not given files has every control string the engine named replaced by NUL,
    /// byte for byte, however many it named: past the bound the record keeps apart, the ranges
    /// nearest each other become one, which withholds the text between them as well and never
    /// less.
    #[test]
    fn a_page_without_files_withholds_every_range_named_even_past_the_bound_kept_apart() {
        let ranges = MAX_WITHHELD_RANGES as u64 + 1_000;
        let mut history = OutputHistory::in_memory(1 << 20);
        let mut written = Vec::new();
        for _ in 0..ranges {
            written.extend_from_slice(b"ab;;cd");
        }
        history.append(&written).expect("append output");
        let named: Vec<(u64, u64)> = (0..ranges).map(|n| (n * 6 + 2, n * 6 + 4)).collect();
        history.note_withheld_strings(&named);

        let end = written.len() as u64;
        let page = history
            .page_without_files(0, u64::MAX, Reach::Whole, end)
            .expect("pages");
        assert_eq!(page.bytes.len(), written.len(), "no byte moves");
        assert_eq!(page.next_cursor.get(), end);
        for &(start, stop) in &named {
            assert!(
                page.bytes.as_slice()[start as usize..stop as usize]
                    .iter()
                    .all(|&byte| byte == 0),
                "the range {start}..{stop} is withheld"
            );
        }
        // Strings spaced evenly do not all join: the text between two of the newer ones stays.
        let newer = (ranges * 3 / 4) as usize * 6 + 4;
        assert_eq!(&page.bytes.as_slice()[newer..newer + 4], b"cdab");
        // And the record is bounded, which the bytes alone do not show.
        assert!(
            history.withheld.ranges.len() <= MAX_WITHHELD_RANGES,
            "the record holds {} ranges",
            history.withheld.ranges.len()
        );
    }

    /// Past the bound the nearer half of the pairs of neighbours join and the farther half do not:
    /// the text between two strings that lie far apart is paged, and the text between two that lie
    /// near is not. Of the pairs exactly as far apart as the median, only as many join as bring the
    /// joined pairs to half, so the first of them join and the rest do not.
    #[test]
    fn past_the_bound_the_nearer_half_of_the_ranges_join_and_the_farther_half_stay_apart() {
        let ranges = MAX_WITHHELD_RANGES as u64 + 1;
        let widths = [2_u64, 4, 6, 8];
        let mut history = OutputHistory::in_memory(1 << 22);
        let mut written = Vec::new();
        let mut named = Vec::new();
        // The text between range `n` and the next, as the cursors it lies between.
        let mut between = Vec::new();
        for n in 0..ranges {
            let start = written.len() as u64;
            written.extend_from_slice(b"RR");
            named.push((start, start + 2));
            if n + 1 < ranges {
                let width = widths[(n % 4) as usize];
                between.push((n, start + 2, start + 2 + width));
                written.extend(std::iter::repeat_n(b'g', width as usize));
            }
        }
        history.append(&written).expect("append output");
        history.note_withheld_strings(&named);
        assert!(
            history.withheld.ranges.len() <= MAX_WITHHELD_RANGES / 2,
            "one pass leaves half the record: it holds {} ranges",
            history.withheld.ranges.len()
        );

        let end = written.len() as u64;
        let page = history
            .page_without_files(0, u64::MAX, Reach::Whole, end)
            .expect("pages");
        assert_eq!(page.bytes.len(), written.len(), "no byte moves");
        for &(start, stop) in &named {
            assert!(
                page.bytes.as_slice()[start as usize..stop as usize]
                    .iter()
                    .all(|&byte| byte == 0),
                "the range {start}..{stop} is withheld"
            );
        }
        // Gaps of 2 and 4 are narrower than the median, 6. One gap of 6 is joined, the first, since
        // half the pairs are joined once it is, and no gap of 8 is.
        for (n, from, to) in between {
            let width = to - from;
            let joined = width < 6 || (width == 6 && n == 2);
            let text = &page.bytes.as_slice()[from as usize..to as usize];
            if joined {
                assert!(
                    text.iter().all(|&byte| byte == 0),
                    "the text {from}..{to} between two near ranges is withheld"
                );
            } else {
                assert!(
                    text.iter().all(|&byte| byte == b'g'),
                    "the text {from}..{to} between two far ranges is paged"
                );
            }
        }
    }

    /// A page asked for past the output the engine has settled, when what is retained begins after
    /// the settled point, begins where what is retained does and never before it.
    #[test]
    fn a_page_past_a_settled_point_that_output_has_left_begins_at_the_oldest_retained_cursor() {
        let mut history = OutputHistory::in_memory(8);
        history.append(b"0123456789abcdef").expect("append output");
        let oldest = history.oldest_retained_cursor();
        let settled = 4;
        assert!(
            oldest > settled,
            "the settled point is before what is retained"
        );
        let page = history
            .page_without_files(100, 64, Reach::Whole, settled)
            .expect("pages");
        assert_eq!(page.from_cursor.get(), oldest);
        assert_eq!(page.next_cursor.get(), oldest);
        assert!(page.bytes.is_empty());
    }

    /// A range that reaches past the oldest retained cursor keeps its tail withheld: output that
    /// went does not take with it what a string that began in it still covers.
    #[test]
    fn a_range_that_crosses_the_oldest_retained_cursor_keeps_its_tail_withheld() {
        let mut history = OutputHistory::in_memory(8);
        history.append(b"0123456789abcdef").expect("append output");
        history.note_withheld_strings(&[(4, 12)]);
        let page = history
            .page_without_files(0, 64, Reach::Whole, 16)
            .expect("pages");
        assert_eq!(page.from_cursor.get(), 8);
        assert_eq!(page.bytes.as_slice(), b"\0\0\0\0cdef");
    }

    /// A spool directory on the internal disk, named so two tests never share one.
    fn spool_directory(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("kr-spool-{name}-{}", kr_ipc::new_uuid()))
    }

    #[test]
    fn output_older_than_the_resident_window_is_an_explicit_gap() {
        let mut history = OutputHistory::in_memory(8);
        history.append(b"0123456789abcdef").expect("append output");
        assert_eq!(history.oldest_retained_cursor(), 8);
        let page = history.page(0, 64).expect("pages");
        let gap = page.gap.as_ref().expect("a gap is reported");
        assert_eq!(gap.from_cursor.get(), 0);
        assert_eq!(gap.to_cursor.get(), 8);
        assert_eq!(page.from_cursor.get(), 8);
        assert_eq!(page.bytes.as_slice(), b"89abcdef");
    }

    #[test]
    fn a_page_is_bounded_even_when_more_is_asked_for() {
        let mut history = OutputHistory::in_memory(4 * 1024 * 1024);
        history
            .append(&vec![b'x'; 2 * 1024 * 1024])
            .expect("append output");
        let page = history.page(0, u64::MAX).expect("pages");
        assert_eq!(page.bytes.len() as u64, MAX_HISTORY_PAGE_BYTES);
        assert_eq!(page.next_cursor.get(), MAX_HISTORY_PAGE_BYTES);
    }

    #[test]
    fn a_page_at_the_end_is_empty_rather_than_an_error() {
        let mut history = OutputHistory::in_memory(64);
        history.append(b"abc").expect("append output");
        let page = history.page(3, 64).expect("pages");
        assert!(page.bytes.is_empty());
        assert_eq!(page.next_cursor.get(), 3);
    }

    #[test]
    fn the_spool_serves_output_that_has_left_the_resident_window() {
        let directory = std::env::temp_dir().join(format!("kr-spool-{}", kr_ipc::new_uuid()));
        let mut history =
            OutputHistory::with_spool(8, &directory, SpoolLayout::DEFAULT).expect("opens a spool");
        history.append(b"0123456789abcdef").expect("append output");
        assert_eq!(history.oldest_retained_cursor(), 0);
        let page = history.page(0, 64).expect("pages");
        assert!(!page.gap.is_present());
        assert_eq!(page.bytes.as_slice(), b"01234567");
        let next = history.page(page.next_cursor.get(), 64).expect("pages");
        assert_eq!(next.bytes.as_slice(), b"89abcdef");
        std::fs::remove_dir_all(&directory).ok();
    }

    /// On Windows a boundary file that another program holds without sharing its deletion, as a
    /// scanner holds a file it has just seen written, is not waited for on the output path. The
    /// append that needs an eviction returns at once and keeps every segment, since nothing may go
    /// before the boundary that accounts for it is written, and the first append after that
    /// program lets go writes the boundary and evicts.
    #[cfg(windows)]
    #[test]
    fn a_held_boundary_leaves_the_eviction_to_a_later_append_without_waiting() {
        use std::os::windows::fs::OpenOptionsExt as _;

        /// Reading and writing are shared; deleting is not.
        const FILE_SHARE_READ_WRITE: u32 = 0x0001 | 0x0002;

        let directory = spool_directory("held-boundary");
        let mut history = OutputHistory::with_spool(4, &directory, SpoolLayout::new(8, 16))
            .expect("opens a spool");
        for _ in 0..4 {
            history.append(&[b'z'; 8]).expect("append output");
        }
        let boundary = directory.join(BOUNDARY_FILE);
        assert!(boundary.is_file(), "an eviction wrote the boundary");
        let oldest = history.oldest_retained_cursor();
        let holding = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ_WRITE)
            .open(&boundary)
            .expect("the boundary is held");
        let started = std::time::Instant::now();
        history.append(&[b'z'; 8]).expect("append output");
        let took = started.elapsed();
        assert!(
            took < std::time::Duration::from_secs(1),
            "the output path does not wait for the boundary: {took:?}"
        );
        assert_eq!(
            history.oldest_retained_cursor(),
            oldest,
            "nothing goes while its boundary cannot be written"
        );
        drop(holding);
        history.append(&[b'z'; 8]).expect("append output");
        assert!(
            history.oldest_retained_cursor() > oldest,
            "the next append writes the boundary and evicts"
        );
        std::fs::remove_dir_all(&directory).ok();
    }

    /// A spool's boundary file held out of its reach, as another program holds it: on Windows by an
    /// open handle that shares reading and writing but not deletion, as a scanner holds a file it
    /// has just seen written, and elsewhere by a directory in its place, which no file can be
    /// renamed over. Letting go gives the name back.
    struct HeldBoundary {
        #[cfg(windows)]
        handle: std::fs::File,
        #[cfg(not(windows))]
        path: std::path::PathBuf,
    }

    impl HeldBoundary {
        #[cfg(windows)]
        fn take(path: &std::path::Path) -> Self {
            use std::os::windows::fs::OpenOptionsExt as _;

            /// Reading and writing are shared; deleting is not.
            const FILE_SHARE_READ_WRITE: u32 = 0x0001 | 0x0002;

            let handle = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ_WRITE)
                .open(path)
                .expect("the boundary is held");
            Self { handle }
        }

        #[cfg(not(windows))]
        fn take(path: &std::path::Path) -> Self {
            std::fs::remove_file(path).expect("takes the boundary's file away");
            std::fs::create_dir(path).expect("puts a directory in its place");
            Self {
                path: path.to_owned(),
            }
        }

        #[cfg(windows)]
        fn let_go(self) {
            drop(self.handle);
        }

        #[cfg(not(windows))]
        fn let_go(self) {
            std::fs::remove_dir(&self.path).expect("gives the name back");
        }
    }

    /// A boundary that stays held across several appends stops nothing on the output path and
    /// leaves the cap where it is, and the first append after it is let go writes it and gives up
    /// what the cap needs. Where the test above lets go after one append, this holds it across two,
    /// which is what a stopped spool has to survive without taking the next append's bytes for its
    /// own or waiting for the file.
    #[test]
    fn a_boundary_held_across_appends_is_written_by_the_first_append_after_it_is_let_go() {
        let directory = spool_directory("held-boundary-across");
        let mut history = OutputHistory::with_spool(4, &directory, SpoolLayout::new(8, 16))
            .expect("opens a spool");
        // Each append has bytes of its own, so what is read back says which append it came from.
        for byte in *b"abcd" {
            history.append(&[byte; 8]).expect("append output");
        }
        let boundary = directory.join(BOUNDARY_FILE);
        assert!(boundary.is_file(), "an eviction wrote the boundary");
        let oldest = history.oldest_retained_cursor();
        assert_eq!(history.retained_bytes(), 16);
        let held = HeldBoundary::take(&boundary);
        for byte in *b"ef" {
            let started = std::time::Instant::now();
            history.append(&[byte; 8]).expect("append output");
            let took = started.elapsed();
            assert!(
                took < std::time::Duration::from_secs(1),
                "the output path does not wait for the boundary: {took:?}"
            );
            assert_eq!(
                history.oldest_retained_cursor(),
                oldest,
                "nothing goes while its boundary cannot be written"
            );
            assert_eq!(history.retained_bytes(), 16, "and the cap holds meanwhile");
            assert_eq!(
                history.suspended().map(|(at, _)| at),
                Some(32),
                "the spool stopped at the first cursor it did not take, and stays there"
            );
        }
        held.let_go();
        history.append(&[b'g'; 8]).expect("append output");
        assert!(
            history.oldest_retained_cursor() > oldest,
            "the first append after the boundary is let go writes it and evicts"
        );
        assert!(
            history.suspended().is_none(),
            "and the spool takes output again"
        );
        assert!(history.retained_bytes() <= 16, "the cap holds");
        assert_eq!(
            read_boundary(&directory),
            RecordedBoundary::At(48),
            "the boundary says where the output had reached when it was written"
        );
        // What the spool could not take while the boundary was held is a gap that says why and
        // ends where the spool took output again, and what follows it is the append that did.
        let (gap, bytes) = read_to_end(&history, 32);
        let gap = gap.expect("the range the stopped spool did not take is a gap");
        assert_eq!(
            (gap.from_cursor.get(), gap.to_cursor.get()),
            (32, 48),
            "the two appends made while the boundary was held"
        );
        assert_eq!(gap.cause, Some(HistoryGapCause::SpoolUnavailable));
        assert_eq!(bytes, [b'g'; 8]);
        // What it gave up when it could is one range that names the cap, and what is left is the
        // newest segment it held and the one it wrote.
        let taken = history.evictions();
        let last = taken.last().expect("the eviction was recorded");
        assert_eq!(
            (last.limit, last.from_cursor, last.bytes),
            (RetentionLimit::SessionCap, oldest, 8)
        );
        let (given_up, kept) = read_to_end(&history, oldest);
        assert_eq!(
            given_up.map(|gap| (gap.from_cursor.get(), gap.to_cursor.get())),
            Some((oldest, oldest + 8)),
            "the segment given up is a gap"
        );
        assert_eq!(
            kept,
            [[b'd'; 8], [b'g'; 8]].concat(),
            "and what is served is the newest segment it held and the one it wrote"
        );
        std::fs::remove_dir_all(&directory).ok();
    }

    /// A spool stopped for want of its boundary is tried again by the next append only while it is
    /// the boundary that stops it. When the boundary is written and the oldest segment then cannot
    /// be removed, the stop is a segment's, which waits for a retention pass: the appends that
    /// follow neither try it again nor let the spool take output before the pass does.
    #[test]
    fn a_stop_that_moves_from_the_boundary_to_a_segment_waits_for_a_retention_pass() {
        let directory = spool_directory("held-boundary-then-segment");
        let mut history = OutputHistory::with_spool(4, &directory, SpoolLayout::new(8, 16))
            .expect("opens a spool");
        for byte in *b"abcd" {
            history.append(&[byte; 8]).expect("append output");
        }
        let boundary = directory.join(BOUNDARY_FILE);
        let oldest = history.oldest_retained_cursor();
        let held = HeldBoundary::take(&boundary);
        history.append(&[b'e'; 8]).expect("append output");
        assert_eq!(history.suspended().map(|(at, _)| at), Some(32));
        held.let_go();
        // The boundary can be written now, but the oldest segment cannot be removed: a directory
        // with something in it stands where its file was, so no platform removes it as a file.
        let segment = directory.join(format!("{oldest:020}.out"));
        std::fs::remove_file(&segment).expect("takes the oldest segment's file away");
        std::fs::create_dir(&segment).expect("puts a directory in its place");
        std::fs::write(segment.join("in-the-way"), b"x").expect("and something in it");
        history.append(&[b'f'; 8]).expect("append output");
        assert_eq!(
            read_boundary(&directory),
            RecordedBoundary::At(40),
            "the append wrote the boundary that was let go"
        );
        assert_eq!(
            history.suspended().map(|(at, _)| at),
            Some(32),
            "and the spool is still stopped where it stopped, for the segment now"
        );
        assert!(
            history
                .suspended()
                .is_some_and(|(_, reason)| reason.contains("could not be removed")),
            "and says so: {:?}",
            history.suspended()
        );
        assert_eq!(history.oldest_retained_cursor(), oldest);
        // The way is clear, and the next append does not take it: only a retention pass does.
        std::fs::remove_dir_all(&segment).expect("clears the way");
        history.append(&[b'g'; 8]).expect("append output");
        assert_eq!(
            history.suspended().map(|(at, _)| at),
            Some(32),
            "a stop that is not the boundary's is left to a retention pass"
        );
        history.apply_retention(
            OutputRetention::DEFAULT,
            history.retained_bytes(),
            kr_ipc::now_ms(),
            true,
        );
        assert!(
            history.suspended().is_none(),
            "the pass lets the spool take output again"
        );
        assert!(history.retained_bytes() <= 16, "the cap holds");
        std::fs::remove_dir_all(&directory).ok();
    }

    /// A spool directory and the time index that goes beside it, as an environment lays them out.
    fn spool_with_times(name: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        let state = std::env::temp_dir().join(format!("kr-times-{name}-{}", kr_ipc::new_uuid()));
        let session = kr_ipc::new_uuid();
        let spool = state.join("spool").join(format!("{session}.log"));
        let times = kr_ipc::paths::output_times_beside(&spool).expect("an index beside the spool");
        (spool, times)
    }

    #[test]
    fn output_is_timed_when_it_is_written_and_the_times_are_read_back_by_a_reader_of_the_spool() {
        let (spool, times) = spool_with_times("timed");
        let before = kr_ipc::now_ms().get();
        {
            let mut history =
                OutputHistory::with_spool(4, &spool, SpoolLayout::new(8, 1024 * 1024))
                    .expect("a spool")
                    .with_time_index(&times);
            history.set_clock_proven(true);
            history.append(&[b'a'; 12]).expect("append output");
            history.append(&[b'b'; 12]).expect("append output");
            history.flush_times().expect("writes the times");
        }
        let after = kr_ipc::now_ms().get();
        // The session is gone. What reads its output reads its times from the file.
        let read = crate::output_times::read(&times, 0, 24, 16).expect("the times");
        assert!(read.complete);
        // How many intervals the two appends make depends on the time between them, which this
        // does not control: an interval closes after two seconds. What does not depend on it is
        // that the intervals cover every byte, one after the other, each timed inside the run.
        let mut covered = 0;
        for mark in &read.marks {
            assert_eq!(mark.from, covered, "the intervals leave no byte untimed");
            covered = mark.to;
            assert!(mark.proven);
            assert!(
                (before..=after).contains(&mark.at_ms),
                "{} is not in {before}..={after}",
                mark.at_ms
            );
        }
        assert_eq!(covered, 24, "the intervals cover all the output");
        std::fs::remove_dir_all(
            spool
                .parent()
                .and_then(std::path::Path::parent)
                .expect("a root"),
        )
        .ok();
    }

    #[test]
    fn output_that_is_evicted_takes_its_times_with_it() {
        let (spool, times) = spool_with_times("evicted");
        let mut history = OutputHistory::with_spool(4, &spool, SpoolLayout::new(8, 16))
            .expect("a spool")
            .with_time_index(&times);
        for _ in 0..8 {
            history.append(&[b'z'; 8]).expect("append output");
        }
        let oldest = history.oldest_retained_cursor();
        assert!(oldest > 0, "the oldest segments were dropped");
        history.apply_retention(
            OutputRetention::DEFAULT,
            history.retained_bytes(),
            kr_ipc::now_ms(),
            true,
        );
        history.flush_times().expect("writes the times");
        let read = crate::output_times::read(&times, 0, history.next_cursor(), 16).expect("times");
        assert!(
            read.marks.iter().all(|mark| mark.to > oldest),
            "no row is wholly before the oldest retained cursor {oldest}: {:?}",
            read.marks
        );
        std::fs::remove_dir_all(
            spool
                .parent()
                .and_then(std::path::Path::parent)
                .expect("a root"),
        )
        .ok();
    }

    #[test]
    fn privacy_mode_removes_the_times_with_the_output_and_nothing_is_recorded_while_it_is_on() {
        let (spool, times) = spool_with_times("privacy");
        let mut history = OutputHistory::with_spool(4, &spool, SpoolLayout::new(8, 1024 * 1024))
            .expect("a spool")
            .with_time_index(&times);
        history.append(&[b'a'; 8]).expect("append output");
        history.flush_times().expect("writes the times");
        assert!(times.exists());
        history.stop_retaining();
        let discarded = history.discard_retained();
        assert_eq!(discarded.left_behind, None);
        assert!(!times.exists(), "the file went with the output");
        history.append(&[b'b'; 8]).expect("append output");
        history.flush_times().expect("nothing to write");
        assert!(
            !times.exists(),
            "nothing is recorded while retention is off"
        );
        history.resume_retaining();
        history.append(&[b'c'; 8]).expect("append output");
        history.flush_times().expect("writes the times");
        let read = crate::output_times::read(&times, 0, 64, 16).expect("times");
        let spans: Vec<_> = read.marks.iter().map(|mark| (mark.from, mark.to)).collect();
        assert_eq!(
            spans,
            vec![(16, 24)],
            "only the output kept after retention resumed"
        );
        std::fs::remove_dir_all(
            spool
                .parent()
                .and_then(std::path::Path::parent)
                .expect("a root"),
        )
        .ok();
    }

    #[test]
    fn the_spool_drops_its_oldest_segments_and_reports_the_gap() {
        let directory = std::env::temp_dir().join(format!("kr-spool-{}", kr_ipc::new_uuid()));
        // Segments and a bound small enough that the eviction rule runs within one test.
        let mut history = OutputHistory::with_spool(4, &directory, SpoolLayout::new(8, 16))
            .expect("opens a spool");
        for _ in 0..8 {
            history.append(&[b'z'; 8]).expect("append output");
        }
        let oldest = history.oldest_retained_cursor();
        assert!(oldest > 0, "the oldest segments were dropped");
        let page = history.page(0, 64).expect("pages");
        assert!(page.gap.is_present());
        assert_eq!(page.from_cursor.get(), oldest);
        std::fs::remove_dir_all(&directory).ok();
    }

    #[test]
    fn output_past_the_retention_period_goes_and_the_gap_says_it_was_its_age() {
        let directory = spool_directory("retention-age");
        let mut history =
            OutputHistory::with_spool(4, directory.clone(), SpoolLayout::new(8, 1024 * 1024))
                .expect("a spool");
        history.append(&[b'a'; 8]).expect("append output");
        history.append(&[b'b'; 8]).expect("append output");
        history.append(&[b'c'; 8]).expect("append output");
        // Everything written so far is older than the retention period.
        let now = TimestampMs::new(kr_ipc::now_ms().get() + 8 * 24 * 60 * 60 * 1000);
        let taken = history.apply_retention(OutputRetention::DEFAULT, 0, now, true);
        assert_eq!(taken.len(), 1);
        assert_eq!(taken[0].limit, RetentionLimit::Age);
        assert_eq!(taken[0].from_cursor, 0);
        let page = history.page(0, 64).expect("a page");
        let gap = page.gap.0.expect("the evicted range is reported");
        assert_eq!(gap.from_cursor.get(), 0);
        assert_eq!(gap.cause, Some(HistoryGapCause::Retention));
        std::fs::remove_dir_all(&directory).ok();
    }

    #[test]
    fn a_session_inside_its_own_cap_still_gives_bytes_up_when_the_host_is_over_its() {
        let directory = spool_directory("retention-host-cap");
        let mut history =
            OutputHistory::with_spool(4, directory.clone(), SpoolLayout::new(8, 1024 * 1024))
                .expect("a spool");
        for _ in 0..4 {
            history.append(&[b'x'; 8]).expect("append output");
        }
        let retention =
            OutputRetention::new(std::time::Duration::from_secs(7 * 24 * 60 * 60), 40, 1024);
        let now = kr_ipc::now_ms();
        // This session holds 32 bytes, well inside its own 1,024-byte cap, and the host holds 64.
        let taken = history.apply_retention(retention, 64, now, true);
        assert_eq!(taken.len(), 1);
        assert_eq!(taken[0].limit, RetentionLimit::HostCap);
        assert_eq!(taken[0].bytes, 24);
        let page = history.page(0, 64).expect("a page");
        let gap = page.gap.0.expect("the evicted range is reported");
        assert_eq!(gap.cause, Some(HistoryGapCause::HostCapacity));
        std::fs::remove_dir_all(&directory).ok();
    }

    #[test]
    fn a_session_over_its_own_cap_is_told_which_cap_it_was() {
        let directory = spool_directory("retention-session-cap");
        let mut history =
            OutputHistory::with_spool(4, directory.clone(), SpoolLayout::new(8, 1024 * 1024))
                .expect("a spool");
        for _ in 0..4 {
            history.append(&[b'x'; 8]).expect("append output");
        }
        let retention =
            OutputRetention::new(std::time::Duration::from_secs(7 * 24 * 60 * 60), 1024, 16);
        let taken = history.apply_retention(retention, 32, kr_ipc::now_ms(), true);
        assert_eq!(taken.len(), 1);
        assert_eq!(taken[0].limit, RetentionLimit::SessionCap);
        let page = history.page(0, 64).expect("a page");
        assert_eq!(
            page.gap.0.expect("a gap").cause,
            Some(HistoryGapCause::SessionCapacity)
        );
        std::fs::remove_dir_all(&directory).ok();
    }

    /// Reads everything a spool directory holds from `from`, as a reader opening it would.
    fn read_back(directory: &std::path::Path, from: u64) -> (Option<HistoryGap>, Vec<u8>) {
        let reopened =
            OutputHistory::read_spool(directory, SpoolLayout::DEFAULT).expect("reads the spool");
        read_to_end(&reopened, from)
    }

    /// Reads a history from `from` to its end, page by page: the first gap it reports and the
    /// bytes it serves.
    fn read_to_end(history: &OutputHistory, from: u64) -> (Option<HistoryGap>, Vec<u8>) {
        let mut cursor = from;
        let mut gap = None;
        let mut bytes = Vec::new();
        while cursor < history.next_cursor() {
            let page = history.page(cursor, 64).expect("a page");
            gap = gap.or(page.gap.0);
            bytes.extend_from_slice(page.bytes.as_slice());
            assert!(
                page.next_cursor.get() > cursor,
                "every page moves the reader on"
            );
            cursor = page.next_cursor.get();
        }
        (gap, bytes)
    }

    #[test]
    fn a_reader_with_a_reach_is_served_from_it_and_told_of_nothing_before_it() {
        let mut history = OutputHistory::in_memory(64);
        history.append(b"aaaa").expect("append output");
        history.append(b"bbbb").expect("append output");
        history.append(b"cccc").expect("append output");

        // Asking from before the reach: the page begins at the reach, and the gap says only that
        // what came before is not served, with no cause since none took it.
        for from in [0, 2] {
            let page = history
                .page_within(from, 64, Reach::From(4))
                .expect("a page");
            assert_eq!(page.bytes.as_slice(), b"bbbbcccc");
            assert_eq!(page.from_cursor.get(), 4);
            assert_eq!(page.oldest_retained_cursor.get(), 4);
            let gap = page.gap.0.expect("the page says what it left out");
            assert_eq!((gap.from_cursor.get(), gap.to_cursor.get()), (from, 4));
            assert_eq!(gap.cause, None);
        }

        // From the reach on, a page is whole.
        for from in [4, 6] {
            let page = history
                .page_within(from, 64, Reach::From(4))
                .expect("a page");
            assert_eq!(page.bytes.as_slice(), &b"bbbbcccc"[(from - 4) as usize..]);
            assert_eq!(page.from_cursor.get(), from);
            assert!(page.gap.0.is_none());
        }

        // A reader of the whole range is served what the page serves.
        assert_eq!(
            history.page_within(0, 64, Reach::Whole).expect("a page"),
            history.page(0, 64).expect("a page")
        );
    }

    #[test]
    fn a_reader_that_reaches_none_of_the_output_is_told_where_it_ends() {
        let mut history = OutputHistory::in_memory(64);
        history.append(b"aaaabbbb").expect("append output");
        let page = history
            .page_within(0, 64, Reach::Nothing { end: 8 })
            .expect("a page");
        assert!(page.bytes.as_slice().is_empty());
        assert_eq!(
            (page.from_cursor.get(), page.next_cursor.get()),
            (8, 8),
            "the next request is from the end"
        );
        assert_eq!(page.oldest_retained_cursor.get(), 8);
        let gap = page.gap.0.expect("what came before is not served");
        assert_eq!(
            (gap.from_cursor.get(), gap.to_cursor.get(), gap.cause),
            (0, 8, None)
        );

        // Asked from the end, or from past it, there is nothing to say.
        for from in [8, 20] {
            let page = history
                .page_within(from, 64, Reach::Nothing { end: 8 })
                .expect("a page");
            assert!(page.bytes.as_slice().is_empty() && page.gap.0.is_none());
        }

        // Once a reach begins at the old end, as one does when a later interval starts there, the
        // output written after it is served.
        history.append(b"cccc").expect("append output");
        let page = history.page_within(8, 64, Reach::From(8)).expect("a page");
        assert_eq!(page.bytes.as_slice(), b"cccc");
    }

    #[test]
    fn the_gap_of_a_reader_with_a_reach_names_a_cause_only_where_retention_took_the_reach_too() {
        let directory = spool_directory("reach-cause");
        let mut history = OutputHistory::with_spool(4, directory.clone(), SpoolLayout::new(8, 16))
            .expect("a spool");
        for _ in 0..8 {
            history.append(&[b'z'; 8]).expect("append output");
        }
        let oldest = history.oldest_retained_cursor();
        assert!(oldest > 8, "retention took the first segments: {oldest}");

        // The reach is inside what retention took: the reader is told as any reader is.
        let page = history.page_within(0, 64, Reach::From(8)).expect("a page");
        let ordinary = history.page(0, 64).expect("a page");
        assert_eq!(page, ordinary);
        assert!(
            ordinary
                .gap
                .0
                .as_ref()
                .is_some_and(|gap| gap.cause.is_some())
        );

        // The reach is inside what is retained: the reader's own reach is the gap's end.
        let reach = oldest + 8;
        let page = history
            .page_within(0, 64, Reach::From(reach))
            .expect("a page");
        assert_eq!(page.from_cursor.get(), reach);
        assert_eq!(page.oldest_retained_cursor.get(), reach);
        let gap = page.gap.0.expect("a gap");
        assert_eq!((gap.from_cursor.get(), gap.to_cursor.get()), (0, reach));
        assert_eq!(gap.cause, None, "nothing took what the reach leaves out");
        std::fs::remove_dir_all(&directory).ok();
    }

    #[test]
    fn a_hole_inside_the_readers_reach_is_named_in_the_gap_that_runs_to_the_page() {
        let directory = spool_directory("reach-hole");
        let mut history =
            OutputHistory::with_spool(4, directory.clone(), SpoolLayout::new(8, 1 << 20))
                .expect("a spool");
        for _ in 0..8 {
            history.append(&[b'z'; 8]).expect("append output");
        }
        // The file of the third segment goes from under the index, so nothing holds [16, 24).
        std::fs::remove_file(directory.join(format!("{:020}.out", 16)))
            .expect("takes the segment's file away");

        // The reach begins inside the hole: the gap runs to the end of it, and the hole is named.
        let page = history.page_within(0, 64, Reach::From(20)).expect("a page");
        assert_eq!(page.from_cursor.get(), 24);
        let gap = page.gap.0.expect("a gap");
        assert_eq!((gap.from_cursor.get(), gap.to_cursor.get()), (0, 24));
        assert!(
            gap.cause.is_some(),
            "the hole is part of what the reach covers"
        );

        // The reach begins after the hole: nothing the reader's reach covers was lost.
        let page = history.page_within(0, 64, Reach::From(24)).expect("a page");
        assert_eq!(page.from_cursor.get(), 24);
        let gap = page.gap.0.expect("a gap");
        assert_eq!((gap.from_cursor.get(), gap.to_cursor.get()), (0, 24));
        assert_eq!(gap.cause, None);
        std::fs::remove_dir_all(&directory).ok();
    }

    #[test]
    fn a_range_this_host_cannot_account_for_is_named_only_where_it_reaches_into_the_readers_reach()
    {
        let directory = spool_directory("reach-unaccounted");
        let mut history =
            OutputHistory::with_spool(4, directory.clone(), SpoolLayout::new(8, 1 << 20))
                .expect("a spool");
        history.append(&[b'z'; 64]).expect("append output");
        history.spool.as_mut().expect("a spool").unreadable_boundary = true;

        // The host cannot say what lies before its oldest cursor, which is before the reach: the
        // reader is told what its own reach leaves out and nothing of the range it could not read.
        let page = history.page_within(0, 64, Reach::From(16)).expect("a page");
        let gap = page
            .gap
            .0
            .expect("the reader's reach begins after the start");
        assert_eq!((gap.from_cursor.get(), gap.to_cursor.get()), (0, 16));
        assert_eq!(gap.cause, None);
        // Asked from inside its reach, the same host has nothing to say of what lies before it.
        let page = history
            .page_within(20, 64, Reach::From(16))
            .expect("a page");
        assert!(page.gap.0.is_none(), "{:?}", page.gap);
        assert_eq!(page.from_cursor.get(), 20);
        std::fs::remove_dir_all(&directory).ok();
    }

    #[test]
    fn a_write_that_stops_part_way_is_cut_back_and_the_spool_goes_on_from_there() {
        // The file is cut back to what the index counts, so the index and the file agree, and
        // the next pass writes the rest from the resident window into a new segment.
        let directory = spool_directory("short-write-cut");
        let mut history =
            OutputHistory::with_spool(64, directory.clone(), SpoolLayout::new(8, 1 << 20))
                .expect("a spool");
        history.append(b"abcd").expect("append output");
        history.spool.as_mut().expect("a spool").short_write = Some(2);
        history.append(b"efgh").expect("append output");
        assert_eq!(history.suspended().map(|(at, _)| at), Some(4));
        assert_eq!(history.spool.as_ref().expect("a spool").total_bytes, 4);
        history.apply_retention(OutputRetention::DEFAULT, 8, kr_ipc::now_ms(), true);
        assert!(
            history.suspended().is_none(),
            "the next pass lets it take output again"
        );
        history.append(b"ij").expect("append output");
        let (gap, bytes) = read_back(&directory, 0);
        assert!(gap.is_none(), "{gap:?}");
        assert_eq!(bytes, b"abcdefghij", "every byte once, and in its place");
        std::fs::remove_dir_all(&directory).ok();
    }

    #[test]
    fn a_write_that_stops_part_way_and_cannot_be_cut_back_counts_what_the_file_holds() {
        // Where the file cannot be cut back, its own length says how much of the write reached
        // it: those bytes are the start of the write, at the cursors the index expects, so they
        // are counted, and the spool goes on after them rather than writing them again.
        let directory = spool_directory("short-write-kept");
        let mut history =
            OutputHistory::with_spool(64, directory.clone(), SpoolLayout::new(8, 1 << 20))
                .expect("a spool");
        history.append(b"abcd").expect("append output");
        {
            let spool = history.spool.as_mut().expect("a spool");
            spool.short_write = Some(2);
            spool.refuse_cut = true;
        }
        history.append(b"efgh").expect("append output");
        assert_eq!(
            history.suspended().map(|(at, _)| at),
            Some(6),
            "it stopped after the bytes the file holds"
        );
        assert_eq!(history.spool.as_ref().expect("a spool").total_bytes, 6);
        history.apply_retention(OutputRetention::DEFAULT, 8, kr_ipc::now_ms(), true);
        assert!(history.suspended().is_none());
        history.append(b"ij").expect("append output");
        let (gap, bytes) = read_back(&directory, 0);
        assert!(gap.is_none(), "{gap:?}");
        assert_eq!(bytes, b"abcdefghij", "every byte once, and in its place");
        std::fs::remove_dir_all(&directory).ok();
    }

    #[test]
    fn output_whose_write_to_the_disk_is_owed_is_served_from_the_window_and_then_from_the_file() {
        // The write to the spool is made after the session is let go, so for a while the output is
        // only in the resident window. The window does not move past it, and a reader finds every
        // byte in its place before the write and after it, even where the output is larger than
        // the window.
        let directory = spool_directory("owed-write");
        let mut history =
            OutputHistory::with_spool(4, directory.clone(), SpoolLayout::new(8, 1 << 20))
                .expect("a spool");
        history.append(b"ab").expect("append output");
        let (start, owed) = history
            .append_deferred(b"cdefgh", history.read_privacy.mark())
            .expect("append output");
        assert_eq!(start, 2);
        let write = owed.expect("the bytes continue the newest segment, so their write is owed");
        let (gap, bytes) = read_to_end(&history, 0);
        assert!(gap.is_none(), "{gap:?}");
        assert_eq!(bytes, b"abcdefgh", "before the write is made");
        assert!(write.perform(b"cdefgh"), "the write is made");
        let (gap, bytes) = read_to_end(&history, 0);
        assert!(gap.is_none(), "{gap:?}");
        assert_eq!(bytes, b"abcdefgh", "after it");
        let (gap, bytes) = read_back(&directory, 0);
        assert!(gap.is_none(), "{gap:?}");
        assert_eq!(bytes, b"abcdefgh", "and the file holds them");
        std::fs::remove_dir_all(&directory).ok();
    }

    #[cfg(unix)]
    #[test]
    fn a_write_owed_to_a_segment_that_has_gone_is_settled_without_it() {
        // The segment's file is removed from under the spool, and a retention pass forgets the
        // segment while a write to it is owed. The write then reaches a file nobody indexes, and
        // failing there has nothing left to settle: the spool is not stopped for a segment it no
        // longer has.
        let directory = spool_directory("owed-write-gone");
        let mut history =
            OutputHistory::with_spool(64, directory.clone(), SpoolLayout::new(64, 1 << 20))
                .expect("a spool");
        history.append(b"ab").expect("append output");
        let (_, owed) = history
            .append_deferred(b"cd", history.read_privacy.mark())
            .expect("append output");
        let mut write = owed.expect("the write is owed");
        std::fs::remove_file(directory.join(format!("{:020}.out", 0))).expect("removes the file");
        history.apply_retention(OutputRetention::DEFAULT, 4, kr_ipc::now_ms(), true);
        write.short = Some(1);
        assert!(!write.perform(b"cd"), "the write stops part way");
        history.settle_spool_write();
        assert!(history.suspended().is_none());
        assert_eq!(history.spool.as_ref().expect("a spool").total_bytes, 0);
        std::fs::remove_dir_all(&directory).ok();
    }

    #[test]
    fn the_write_after_a_retention_pass_opens_the_segment_again_without_the_session() {
        // A pass lets go of the handle the newest segment is written through. The next write is
        // owed like any other, and makes the write itself open the segment again; the spool keeps
        // the handle it opened, so the one after that is owed with a handle of its own.
        let directory = spool_directory("owed-write-reopened");
        let mut history =
            OutputHistory::with_spool(64, directory.clone(), SpoolLayout::new(64, 1 << 20))
                .expect("a spool");
        history.append(b"abcd").expect("append output");
        history.apply_retention(OutputRetention::DEFAULT, 4, kr_ipc::now_ms(), true);
        assert!(
            history
                .spool
                .as_ref()
                .expect("a spool")
                .open_segment
                .is_none()
        );
        let (_, owed) = history
            .append_deferred(b"efgh", history.read_privacy.mark())
            .expect("append output");
        let write = owed.expect("the write that opens the segment again is owed too");
        assert!(write.perform(b"efgh"));
        history.settle_spool_write();
        assert!(
            history
                .spool
                .as_ref()
                .expect("a spool")
                .open_segment
                .is_some(),
            "the spool writes through the handle the write opened"
        );
        let (_, owed) = history
            .append_deferred(b"ij", history.read_privacy.mark())
            .expect("append output");
        let write = owed.expect("and so is the next");
        assert!(write.file.is_some(), "which is made through that handle");
        assert!(write.perform(b"ij"));
        let (gap, bytes) = read_back(&directory, 0);
        assert!(gap.is_none(), "{gap:?}");
        assert_eq!(bytes, b"abcdefghij", "every byte once, and in its place");
        std::fs::remove_dir_all(&directory).ok();
    }

    #[test]
    fn a_write_owed_across_a_retention_pass_that_fails_is_cut_back_and_the_spool_goes_on() {
        // A retention pass lets go of the handle the newest segment is written through, and a
        // write that is owed when it runs fails afterwards. It is settled against the segment it
        // was owed to, as a write the spool makes itself is: the file is cut back to what the
        // index counted, and the next pass lets the spool take output again.
        let directory = spool_directory("owed-write-pass");
        let mut history =
            OutputHistory::with_spool(64, directory.clone(), SpoolLayout::new(64, 1 << 20))
                .expect("a spool");
        history.append(b"abcd").expect("append output");
        let (_, owed) = history
            .append_deferred(b"efgh", history.read_privacy.mark())
            .expect("append output");
        let mut write = owed.expect("the write is owed");
        history.apply_retention(OutputRetention::DEFAULT, 8, kr_ipc::now_ms(), true);
        write.short = Some(2);
        assert!(!write.perform(b"efgh"), "the write stops part way");
        history.settle_spool_write();
        assert_eq!(history.suspended().map(|(at, _)| at), Some(4));
        assert_eq!(
            history.spool.as_ref().expect("a spool").total_bytes,
            4,
            "the file was cut back to what the index counted"
        );
        history.apply_retention(OutputRetention::DEFAULT, 8, kr_ipc::now_ms(), true);
        assert!(
            history.suspended().is_none(),
            "the next pass lets it take output again: the stop was one a pass can end"
        );
        history.append(b"ij").expect("append output");
        let (gap, bytes) = read_back(&directory, 0);
        assert!(gap.is_none(), "{gap:?}");
        assert_eq!(bytes, b"abcdefghij", "every byte once, and in its place");
        std::fs::remove_dir_all(&directory).ok();
    }

    #[test]
    fn a_write_dropped_unmade_is_a_write_that_failed() {
        // The spool counts the bytes of an owed write as held. A write that is lost before it is
        // made leaves the index counting bytes the file does not have, so losing it is a failure
        // like any other: the file is cut back, the spool stops where the write began, and a pass
        // lets it go on.
        let directory = spool_directory("owed-write-dropped");
        let mut history =
            OutputHistory::with_spool(64, directory.clone(), SpoolLayout::new(64, 1 << 20))
                .expect("a spool");
        history.append(b"abcd").expect("append output");
        let (_, owed) = history
            .append_deferred(b"efgh", history.read_privacy.mark())
            .expect("append output");
        drop(owed);
        history.settle_spool_write();
        assert_eq!(history.suspended().map(|(at, _)| at), Some(4));
        assert_eq!(history.spool.as_ref().expect("a spool").total_bytes, 4);
        history.apply_retention(OutputRetention::DEFAULT, 8, kr_ipc::now_ms(), true);
        assert!(history.suspended().is_none());
        history.append(b"ij").expect("append output");
        let (gap, bytes) = read_back(&directory, 0);
        assert!(gap.is_none(), "{gap:?}");
        assert_eq!(bytes, b"abcdefghij", "every byte once, and in its place");
        std::fs::remove_dir_all(&directory).ok();
    }

    #[test]
    fn an_append_waits_for_the_write_in_flight_so_the_file_keeps_the_order_of_the_cursors() {
        // A second appender while a write is owed would put its bytes in the file before the
        // owed ones. It waits for the write instead, which needs nothing of the session.
        let directory = spool_directory("owed-write-order");
        let mut history =
            OutputHistory::with_spool(64, directory.clone(), SpoolLayout::new(64, 1 << 20))
                .expect("a spool");
        history.append(b"ab").expect("append output");
        let (_, owed) = history
            .append_deferred(b"cd", history.read_privacy.mark())
            .expect("append output");
        let write = owed.expect("the write is owed");
        let making = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(100));
            assert!(write.perform(b"cd"));
        });
        history.append(b"ef").expect("append output");
        making.join().expect("the write is made");
        let (gap, bytes) = read_back(&directory, 0);
        assert!(gap.is_none(), "{gap:?}");
        assert_eq!(bytes, b"abcdef", "every byte once, and in its place");
        std::fs::remove_dir_all(&directory).ok();
    }

    /// Plans a write of `cd` after `ab`, and arranges for another thread to make it once told to.
    ///
    /// The thread says whether it was told before it made the write, and makes it anyway after ten
    /// seconds, so that a discard that waited for it ends the case with a failed assertion and not
    /// with a hang.
    fn write_made_when_told(
        history: &mut OutputHistory,
    ) -> (std::sync::mpsc::Sender<()>, std::thread::JoinHandle<bool>) {
        history.append(b"ab").expect("append output");
        let (_, owed) = history
            .append_deferred(b"cd", history.read_privacy.mark())
            .expect("append output");
        let write = owed.expect("the write is owed");
        let (tell, told) = std::sync::mpsc::channel();
        let making = std::thread::spawn(move || {
            let was_told = told
                .recv_timeout(std::time::Duration::from_secs(10))
                .is_ok();
            assert!(write.perform(b"cd"));
            was_told
        });
        (tell, making)
    }

    #[test]
    fn a_discard_does_not_wait_for_the_write_in_flight_and_removes_nothing_under_it() {
        let directory = spool_directory("owed-write-discard");
        let mut history =
            OutputHistory::with_spool(64, directory.clone(), SpoolLayout::new(64, 1 << 20))
                .expect("a spool");
        let (tell, making) = write_made_when_told(&mut history);
        let discarded = history.discard_retained();
        tell.send(()).expect("the write is waiting to be told");
        assert!(
            making.join().expect("the write is made"),
            "the discard returned before the write was made"
        );
        assert_eq!(
            discarded,
            Discarded {
                bytes: 0,
                segments: 0,
                left_behind: Some(WRITE_IN_FLIGHT.to_owned()),
            },
            "nothing was removed under the write in flight"
        );
        assert_eq!(
            history.page(0, 64).expect("a page").bytes.as_slice(),
            b"abcd",
            "the window and the spool were left where they were"
        );
        assert!(
            history
                .spool
                .as_ref()
                .expect("a spool")
                .owed
                .discard_deferred(),
            "the write that ended owes the discard"
        );
        std::fs::remove_dir_all(&directory).ok();
    }

    #[test]
    fn a_discard_made_after_the_write_ended_removes_it_and_a_removal_that_fails_leaves_it_readable()
    {
        // A discard whose removal fails leaves the index where it was, and the output it counts is
        // read from the file, so the write that was in flight has to have landed there.
        let directory = spool_directory("owed-write-discard-after");
        let mut history =
            OutputHistory::with_spool(64, directory.clone(), SpoolLayout::new(64, 1 << 20))
                .expect("a spool");
        let (tell, making) = write_made_when_told(&mut history);
        let deferred = history.discard_retained();
        assert!(deferred.left_behind.is_some(), "{deferred:?}");
        tell.send(()).expect("the write is waiting to be told");
        making.join().expect("the write is made");
        history.spool.as_mut().expect("a spool").refuse_remove = true;
        let refused = history.discard_retained();
        assert!(
            refused.left_behind.is_some(),
            "the removal was refused: {refused:?}"
        );
        assert!(
            !history
                .spool
                .as_ref()
                .expect("a spool")
                .owed
                .discard_deferred(),
            "a discard that was made is not owed because of the write"
        );
        let page = history.page(2, 64).expect("a page");
        assert!(page.gap.0.is_none(), "{:?}", page.gap.0);
        assert_eq!(
            page.bytes.as_slice(),
            b"cd",
            "the output the index counts is there"
        );
        history.spool.as_mut().expect("a spool").refuse_remove = false;
        let done = history.discard_retained();
        assert_eq!(done.left_behind, None, "{done:?}");
        assert_eq!(done.bytes, 4, "every byte went once: {done:?}");
        std::fs::remove_dir_all(&directory).ok();
    }

    /// Everything a reader of a history is told, as text, so that two histories can be compared
    /// field by field and a difference names the reader.
    fn told(history: &OutputHistory) -> Vec<String> {
        let mut told = Vec::new();
        for from in [0, 5, 12, 20, 25, 31, 32, 40] {
            told.push(format!("page {from}: {:?}", history.page(from, 64)));
            for reach in [Reach::Whole, Reach::From(10), Reach::Nothing { end: 32 }] {
                told.push(format!(
                    "within {from} {reach:?}: {:?}",
                    history.page_within(from, 64, reach)
                ));
                told.push(format!(
                    "without files {from} {reach:?}: {:?}",
                    history.page_without_files(from, 64, reach, 30)
                ));
            }
        }
        told.push(format!("oldest {}", history.oldest_retained_cursor()));
        told.push(format!("retained {}", history.retained_bytes()));
        told.push(format!("holes {:?}", history.holes()));
        told.push(format!("written {:?}", history.oldest_written_at_ms()));
        told.push(format!("suspended {:?}", history.suspended()));
        told.push(format!("evictions {:?}", history.evictions()));
        told.push(format!("next {}", history.next_cursor()));
        told.push(format!(
            "reach {:?}",
            history
                .time_index()
                .and_then(|times| times.first_cursor_from(0))
        ));
        told
    }

    /// A history over a spool that holds thirty-two bytes in two segments with the last eight in
    /// the window too, whose output was timed on a clock that could be proved, and which has
    /// recorded that the first eight bytes went to the session cap.
    fn history_to_discard(name: &str, how: &str) -> (OutputHistory, std::path::PathBuf) {
        let directory = spool_directory(name);
        let mut history =
            OutputHistory::with_spool(8, directory.clone(), SpoolLayout::new(16, 1 << 20))
                .expect("a spool")
                .with_time_index(directory.join("times"));
        history.set_clock_proven(true);
        for chunk in [b"aaaaaaaa", b"bbbbbbbb", b"cccccccc", b"dddddddd"] {
            history.append(chunk).expect("append output");
        }
        history.record_eviction(Eviction {
            limit: RetentionLimit::SessionCap,
            from_cursor: 0,
            to_cursor: 8,
            bytes: 8,
            at_ms: TimestampMs::new(1),
        });
        let spool = history.spool.as_mut().expect("a spool");
        match how {
            "unreadable boundary" => spool.unreadable_boundary = true,
            "stopped spool" => {
                spool.suspended = Some(Suspension {
                    at: 20,
                    reason: "a test stopped it".to_owned(),
                    resumable: true,
                    boundary: false,
                });
            }
            _ => {}
        }
        (history, directory)
    }

    #[test]
    fn while_a_discard_is_owed_every_reader_is_told_what_it_is_told_after_the_discard() {
        for how in ["plain", "unreadable boundary", "stopped spool"] {
            let (mut owing, owing_directory) = history_to_discard("fence-owing", how);
            let (mut done, done_directory) = history_to_discard("fence-done", how);
            assert_eq!(
                owing.page(0, 64).expect("a page").bytes.as_slice().len(),
                24,
                "{how}: the output is read before the discard"
            );
            owing.set_discard_owed(true);
            let discarded = done.discard_retained();
            assert_eq!(discarded.left_behind, None, "{how}: {discarded:?}");
            assert_eq!(told(&owing), told(&done), "{how}");
            std::fs::remove_dir_all(&owing_directory).ok();
            std::fs::remove_dir_all(&done_directory).ok();
        }
    }

    #[test]
    fn the_time_index_is_removed_in_the_first_hold_of_a_discard_that_meets_a_write() {
        let directory = spool_directory("owed-write-times");
        let mut history =
            OutputHistory::with_spool(64, directory.clone(), SpoolLayout::new(64, 1 << 20))
                .expect("a spool")
                .with_time_index(directory.join("times"));
        history.set_clock_proven(true);
        history.append(b"ab").expect("append output");
        let (_, owed) = history
            .append_deferred(b"cd", history.read_privacy.mark())
            .expect("append output");
        let write = owed.expect("the write is owed");
        let times = history.time_index().expect("an index");
        assert_eq!(times.first_cursor_from(0), Some(0), "the output is timed");
        let discarded = history.discard_retained();
        assert_eq!(discarded.left_behind.as_deref(), Some(WRITE_IN_FLIGHT));
        assert_eq!(
            times.first_cursor_from(0),
            None,
            "the index went with the first hold, not with the write"
        );
        assert!(write.perform(b"cd"));
        std::fs::remove_dir_all(&directory).ok();
    }

    #[test]
    fn a_history_that_is_not_owed_a_discard_is_read_whole() {
        let (mut history, directory) = history_to_discard("fence-whole", "plain");
        history.set_discard_owed(true);
        history.set_discard_owed(false);
        let page = history.page(0, 64).expect("a page");
        assert_eq!(
            page.bytes.as_slice(),
            b"aaaaaaaabbbbbbbbcccccccc",
            "the spool serves what it holds"
        );
        assert_eq!(history.retained_bytes(), 32);
        assert!(history.time_index().is_some());
        std::fs::remove_dir_all(&directory).ok();
    }

    #[test]
    fn a_write_that_was_made_and_is_dropped_later_leaves_the_next_write_alone() {
        // The first write is made and kept; the second is planned; the first is dropped. Dropping
        // it must not end the second as a failure.
        let directory = spool_directory("owed-write-ticket");
        let mut history =
            OutputHistory::with_spool(64, directory.clone(), SpoolLayout::new(64, 1 << 20))
                .expect("a spool");
        history.append(b"ab").expect("append output");
        let (_, owed) = history
            .append_deferred(b"cd", history.read_privacy.mark())
            .expect("append output");
        let first = owed.expect("the first write is owed");
        assert!(first.perform(b"cd"));
        let (_, owed) = history
            .append_deferred(b"ef", history.read_privacy.mark())
            .expect("append output");
        let second = owed.expect("the second write is owed");
        drop(first);
        history.settle_spool_write();
        assert!(history.suspended().is_none(), "nothing failed");
        assert!(second.perform(b"ef"));
        history.append(b"gh").expect("append output");
        let (gap, bytes) = read_back(&directory, 0);
        assert!(gap.is_none(), "{gap:?}");
        assert_eq!(bytes, b"abcdefgh", "every byte once, and in its place");
        std::fs::remove_dir_all(&directory).ok();
    }

    #[test]
    fn output_that_is_not_kept_leaves_no_bytes_at_the_wrong_cursors() {
        // The resident window ends where the output does. Output privacy mode does not keep moves
        // that end on, so the window is emptied rather than left holding bytes that would then be
        // read as the output at cursors they were never written at.
        let mut history = OutputHistory::in_memory(64);
        history.append(b"kept").expect("append output");
        history.stop_retaining();
        history.append(b"private").expect("append output");
        history.resume_retaining();
        history.append(b"after").expect("append output");
        assert_eq!(history.next_cursor(), 16);
        let page = history.page(0, 64).expect("a page");
        assert_eq!(page.from_cursor.get(), 11);
        assert_eq!(page.bytes.as_slice(), b"after");
        let gap = page.gap.0.expect("what was not kept is a gap");
        assert_eq!((gap.from_cursor.get(), gap.to_cursor.get()), (0, 11));
    }

    #[test]
    fn retention_that_nothing_breaches_takes_nothing_and_leaves_no_gap() {
        let directory = spool_directory("retention-quiet");
        let mut history =
            OutputHistory::with_spool(4, directory.clone(), SpoolLayout::new(8, 1024 * 1024))
                .expect("a spool");
        history.append(&[b'x'; 8]).expect("append output");
        let taken = history.apply_retention(OutputRetention::DEFAULT, 8, kr_ipc::now_ms(), true);
        assert!(taken.is_empty());
        assert!(history.evictions().is_empty());
        assert!(!history.page(0, 64).expect("a page").gap.is_present());
        std::fs::remove_dir_all(&directory).ok();
    }

    /// KR-PERF-003: a session that is idle measures the host's retained output once in a while and
    /// not on every pass of its maintenance, and measures again at once when its own output moved.
    #[test]
    fn kr_perf_003_the_host_is_measured_again_when_the_session_has_changed_or_the_measure_is_old() {
        let started = std::time::Instant::now();
        let cap = 2_000_000;
        let reading = HostReading {
            at: started,
            output_end: 4_096,
            host_bytes: 1_000_000,
        };
        assert!(
            host_reading_due(None, 4_096, cap, started),
            "a session that has not measured the host does"
        );
        assert!(
            !host_reading_due(
                Some(reading),
                4_096,
                cap,
                started + HOST_READING_STANDS_FOR / 2
            ),
            "an idle session does not, on the passes between"
        );
        assert!(
            host_reading_due(
                Some(reading),
                4_097,
                cap,
                started + std::time::Duration::from_secs(1)
            ),
            "a session whose output has changed does at once"
        );
        assert!(
            host_reading_due(
                Some(reading),
                4_096,
                cap / 4,
                started + std::time::Duration::from_secs(1)
            ),
            "and so does one whose measure is over a lower cap than it was taken under"
        );
        assert!(
            host_reading_due(Some(reading), 4_096, cap, started + HOST_READING_STANDS_FOR),
            "and an idle one does when the measure has stood long enough"
        );
    }

    /// KR-PERF-003: through the retention a live session applies, a session whose own output has
    /// not moved does not measure the host again, and one whose output moves does.
    #[test]
    fn kr_perf_003_a_session_measures_the_host_again_only_when_its_own_output_has_moved() {
        let root = spool_directory("host-reading");
        let retention = OutputRetention::new(
            std::time::Duration::from_secs(7 * 24 * 60 * 60),
            100,
            1 << 20,
        );
        let layout = || SpoolLayout::new(8, 1 << 20);
        let mut quiet =
            OutputHistory::with_spool(8, root.join("quiet.log"), layout()).expect("a spool");
        quiet.append(&[b'q'; 8]).expect("append output");
        let mut busy =
            OutputHistory::with_spool(8, root.join("busy.log"), layout()).expect("a spool");
        busy.append(&[b'b'; 64]).expect("append output");
        let now = kr_ipc::now_ms();
        assert!(
            quiet
                .apply_retention_to_host(&root, retention, now, true)
                .is_empty(),
            "72 bytes are under a cap of 100"
        );
        assert!(
            !root.join(HOST_CAP_LOCK).exists(),
            "a pass that finds the host under its cap takes no lock"
        );
        // Another session grows past the cap. It measures the host itself, so the quiet one,
        // whose own output has not moved, does not.
        busy.append(&[b'b'; 60]).expect("append output");
        assert!(
            quiet
                .apply_retention_to_host(&root, retention, now, true)
                .is_empty(),
            "the reading stands while the session's own output has not moved"
        );
        quiet.append(&[b'q'; 1]).expect("append output");
        assert!(
            !quiet
                .apply_retention_to_host(&root, retention, now, true)
                .is_empty(),
            "and its own output moving is measured at once, over the cap now"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// Output a session appends is measured at once even when its retained byte count
    /// has not moved. After an eviction for the host cap the resident window still holds the bytes
    /// the spool gave up, so new output that fills the window again leaves the count where it was
    /// while the files grow.
    #[test]
    fn a_session_measures_again_when_output_arrived_though_its_count_did_not_move() {
        let root = spool_directory("host-reading-window");
        let retention = OutputRetention::new(
            std::time::Duration::from_secs(7 * 24 * 60 * 60),
            100,
            1 << 20,
        );
        let layout = || SpoolLayout::new(8, 1 << 20);
        let mut other =
            OutputHistory::with_spool(8, root.join("other.log"), layout()).expect("a spool");
        other.append(&[b'o'; 96]).expect("append output");
        let mut this =
            OutputHistory::with_spool(8, root.join("this.log"), layout()).expect("a spool");
        this.append(&[b't'; 8]).expect("append output");
        let now = kr_ipc::now_ms();
        let taken = this.apply_retention_to_host(&root, retention, now, true);
        assert_eq!(
            taken.len(),
            1,
            "the files hold 104 bytes under a cap of 100, and this session gives up its segment"
        );
        assert_eq!(
            retained_bytes_under(&root).expect("host total"),
            96,
            "the window still holds those 8 bytes, so the session's own count is still 8"
        );
        assert!(
            this.apply_retention_to_host(&root, retention, now, true)
                .is_empty(),
            "the files hold 96 bytes, under the cap, and the reading of them stands"
        );
        this.append(&[b'u'; 8]).expect("append output");
        assert_eq!(
            this.retained_bytes(),
            8,
            "the window holds the newest 8 bytes, so the count has not moved"
        );
        assert_eq!(
            retained_bytes_under(&root).expect("host total"),
            104,
            "and the files hold 104"
        );
        assert!(
            !this
                .apply_retention_to_host(&root, retention, now, true)
                .is_empty(),
            "output that arrived is measured at once, whatever the count says"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// KR-REQ-20.20: sessions whose passes fall together give up the host's excess
    /// once. Six sessions of 64 bytes hold 384 under a cap of 360. Every pass reads the 384 before
    /// any pass gives anything up, as passes on one beat can, and each session on its own would
    /// give up the 24 bytes the host is over by.
    #[test]
    fn passes_that_find_the_host_over_its_cap_together_give_up_its_excess_once() {
        let root = spool_directory("host-cap-together");
        let retention = OutputRetention::new(
            std::time::Duration::from_secs(7 * 24 * 60 * 60),
            360,
            1 << 20,
        );
        let sessions = 6;
        let together = Arc::new(std::sync::Barrier::new(sessions));
        let mut histories: Vec<OutputHistory> = (0..sessions)
            .map(|number| {
                let mut history = OutputHistory::with_spool(
                    8,
                    root.join(format!("session-{number}.log")),
                    SpoolLayout::new(8, 1 << 20),
                )
                .expect("a spool");
                history.append(&[b'x'; 64]).expect("append output");
                history.after_host_reading = Some(Arc::clone(&together));
                history
            })
            .collect();
        assert_eq!(retained_bytes_under(&root).expect("host total"), 384);
        let now = kr_ipc::now_ms();
        let spools = root.as_path();
        let given_up: u64 = std::thread::scope(|scope| {
            histories
                .iter_mut()
                .map(|history| {
                    scope.spawn(move || {
                        history
                            .apply_retention_to_host(spools, retention, now, true)
                            .iter()
                            .map(|eviction| eviction.bytes)
                            .sum::<u64>()
                    })
                })
                .collect::<Vec<_>>()
                .into_iter()
                .map(|pass| pass.join().expect("the pass ran"))
                .sum()
        });
        assert_eq!(
            retained_bytes_under(&root).expect("host total"),
            360,
            "the host is brought to its cap and not below it"
        );
        assert_eq!(given_up, 24, "and the excess was given up once");
        std::fs::remove_dir_all(&root).ok();
    }

    /// KR-REQ-20.20: a session that takes the lock after another removed output reads
    /// the host again, and finds nothing to give up. Both sessions read the 128 bytes the host
    /// holds under a cap of 100 before either removes anything; the second takes the lock only
    /// after the first has removed what it was over by and let go.
    #[test]
    fn a_session_that_takes_the_lock_after_another_removed_output_gives_up_nothing() {
        use std::sync::{Condvar, Mutex};

        let root = spool_directory("host-cap-second-reader");
        let retention = OutputRetention::new(
            std::time::Duration::from_secs(7 * 24 * 60 * 60),
            100,
            1 << 20,
        );
        let layout = || SpoolLayout::new(8, 1 << 20);
        let mut first =
            OutputHistory::with_spool(8, root.join("first.log"), layout()).expect("a spool");
        first.append(&[b'f'; 64]).expect("append output");
        let mut second =
            OutputHistory::with_spool(8, root.join("second.log"), layout()).expect("a spool");
        second.append(&[b's'; 64]).expect("append output");
        assert_eq!(retained_bytes_under(&root).expect("host total"), 128);

        let both_read = Arc::new(std::sync::Barrier::new(2));
        first.after_host_reading = Some(Arc::clone(&both_read));
        second.after_host_reading = Some(both_read);
        let first_has_removed = Arc::new((Mutex::new(false), Condvar::new()));
        second.before_host_cap_lock = Some(TestHook(Arc::new({
            let first_has_removed = Arc::clone(&first_has_removed);
            move || {
                let (done, signal) = &*first_has_removed;
                let mut done = done.lock().expect("not poisoned");
                while !*done {
                    done = signal.wait(done).expect("not poisoned");
                }
            }
        })));

        let now = kr_ipc::now_ms();
        let spools = root.as_path();
        let (given_by_first, given_by_second) = std::thread::scope(|scope| {
            let first = scope.spawn(move || {
                let taken = first.apply_retention_to_host(spools, retention, now, true);
                let (done, signal) = &*first_has_removed;
                *done.lock().expect("not poisoned") = true;
                signal.notify_all();
                taken.iter().map(|eviction| eviction.bytes).sum::<u64>()
            });
            let second = scope.spawn(move || {
                second
                    .apply_retention_to_host(spools, retention, now, true)
                    .iter()
                    .map(|eviction| eviction.bytes)
                    .sum::<u64>()
            });
            (
                first.join().expect("the first pass ran"),
                second.join().expect("the second pass ran"),
            )
        });
        assert_eq!(
            given_by_first, 32,
            "the first gives up the 28 it is over by, to the segment: four segments of 8"
        );
        assert_eq!(
            given_by_second, 0,
            "and the second, reading the host again under the lock, finds it under its cap"
        );
        assert_eq!(retained_bytes_under(&root).expect("host total"), 96);
        std::fs::remove_dir_all(&root).ok();
    }

    /// The lock on the host's cap as another worker holds it, until this is dropped.
    ///
    /// Dropping it releases the lock itself and not only this handle, as the host's own guard does.
    /// A program that another case of this test binary starts meanwhile holds a copy of the open
    /// file description until it replaces itself, and with it the lock, so a lock let go by closing
    /// the handle can still be held for a moment.
    struct HeldElsewhere(std::fs::File);

    impl Drop for HeldElsewhere {
        fn drop(&mut self) {
            let _ = kr_flush::lock::release(&self.0);
        }
    }

    /// The lock on the host's cap, held as a worker of another build holds it: by the name every
    /// build agrees on, since workers of different builds run side by side.
    fn the_host_cap_lock_held_elsewhere(spools: &Path) -> HeldElsewhere {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(spools.join("host-cap.lock"))
            .expect("the lock file");
        kr_flush::lock::try_exclusive(&file).expect("nobody holds the lock");
        HeldElsewhere(file)
    }

    /// KR-REQ-20.20: a session that does not get the host-wide lock gives up nothing
    /// for the host's cap on that pass, and looks at the host again on its next, since what it read
    /// may be gone by then.
    #[test]
    fn a_session_that_cannot_take_the_host_cap_lock_gives_up_nothing_and_looks_again() {
        let root = spool_directory("host-cap-held");
        let retention = OutputRetention::new(
            std::time::Duration::from_secs(7 * 24 * 60 * 60),
            100,
            1 << 20,
        );
        let layout = || SpoolLayout::new(8, 1 << 20);
        let mut other =
            OutputHistory::with_spool(8, root.join("other.log"), layout()).expect("a spool");
        other.append(&[b'o'; 80]).expect("append output");
        let mut this =
            OutputHistory::with_spool(8, root.join("this.log"), layout()).expect("a spool");
        this.append(&[b't'; 64]).expect("append output");
        let now = kr_ipc::now_ms();

        // Another session is giving up output for the cap.
        let held = the_host_cap_lock_held_elsewhere(&root);
        assert!(
            this.apply_retention_to_host(&root, retention, now, true)
                .is_empty(),
            "the host holds 144 bytes under a cap of 100, and this session leaves it to the holder"
        );
        assert!(
            this.awaits_the_host_cap_lock(),
            "and says it is to look again soon"
        );
        assert!(
            this.left_behind().is_none(),
            "a lock that is held is not a lock that cannot be taken, and leaves no reason"
        );
        assert_eq!(retained_bytes_under(&root).expect("host total"), 144);

        // The host grows meanwhile, and the lock is let go.
        other.append(&[b'o'; 16]).expect("append output");
        drop(held);
        let given_up: u64 = this
            .apply_retention_to_host(&root, retention, now, true)
            .iter()
            .map(|eviction| eviction.bytes)
            .sum();
        assert_eq!(
            given_up, 64,
            "the next pass reads the host as it is now, 160 bytes, and gives up the 60 it is over by \
             to the segment"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// KR-REQ-20.20: the holder of the lock gives up only its own output. When that is
    /// less than the excess, the sessions that did not get the lock look again, and the excess is
    /// gone within a few rounds of looking, with no session having waited for the lock: each pass
    /// below returns at once, with the lock held elsewhere or not.
    #[test]
    fn a_small_holder_that_wins_the_lock_first_leaves_the_rest_to_those_that_look_again() {
        let root = spool_directory("host-cap-small-holder");
        let retention = OutputRetention::new(
            std::time::Duration::from_secs(7 * 24 * 60 * 60),
            100,
            1 << 20,
        );
        let layout = || SpoolLayout::new(8, 1 << 20);
        let mut sessions: Vec<OutputHistory> = [("small", 16), ("large", 64), ("larger", 64)]
            .into_iter()
            .map(|(name, bytes)| {
                let mut history =
                    OutputHistory::with_spool(8, root.join(format!("{name}.log")), layout())
                        .expect("a spool");
                history.append(&vec![b'x'; bytes]).expect("append output");
                history
            })
            .collect();
        assert_eq!(
            retained_bytes_under(&root).expect("host total"),
            144,
            "44 bytes over a cap of 100"
        );
        let now = kr_ipc::now_ms();
        let given_up =
            |taken: Vec<Eviction>| taken.iter().map(|eviction| eviction.bytes).sum::<u64>();

        // The two large sessions pass while another session is giving up output for the cap.
        let held = the_host_cap_lock_held_elsewhere(&root);
        for session in &mut sessions[1..] {
            assert_eq!(
                given_up(session.apply_retention_to_host(&root, retention, now, true)),
                0
            );
            assert!(session.awaits_the_host_cap_lock());
        }
        drop(held);

        // The small session gets the lock, and gives up all it has, which is less than the excess.
        assert_eq!(
            given_up(sessions[0].apply_retention_to_host(&root, retention, now, true)),
            16
        );
        assert!(!sessions[0].awaits_the_host_cap_lock());
        assert_eq!(
            retained_bytes_under(&root).expect("host total"),
            128,
            "still 28 bytes over"
        );

        // The two that did not get the lock look again, as the host's maintenance has them do,
        // until none is waiting.
        let mut rounds = 0;
        while sessions.iter().any(OutputHistory::awaits_the_host_cap_lock) {
            rounds += 1;
            assert!(rounds <= 3, "the excess is gone within a few rounds");
            for session in &mut sessions {
                if session.awaits_the_host_cap_lock() {
                    session.apply_retention_to_host(&root, retention, now, true);
                }
            }
        }
        assert_eq!(
            retained_bytes_under(&root).expect("host total"),
            96,
            "the host is under its cap, having given up only what it was over by to the segment"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    fn overflowing_host(
        locked: bool,
        session_cap: u64,
    ) -> (OutputHistory, Vec<Eviction>, tempfile::TempDir) {
        let root = tempfile::tempdir().expect("spools");
        let mut history =
            OutputHistory::with_spool(8, root.path().join("live"), SpoolLayout::new(8, 1 << 20))
                .expect("spool");
        history.append(&[b'x'; 32]).expect("append");
        let paths = ["first", "second"].map(|name| {
            let dir = root.path().join(name);
            std::fs::create_dir(&dir).expect("another spool");
            let file = dir.join("0.out");
            std::fs::write(&file, [0; 35]).expect("segment");
            file
        });
        // Each file length fits in an i64, but together with the live
        // segments the host total exceeds u64::MAX.
        let lengths = paths.clone();
        let overflow = move || {
            SEGMENT_LENGTHS.with_borrow_mut(|sizes| {
                for path in &lengths {
                    sizes.insert(path.clone(), i64::MAX as u64);
                }
            });
        };
        if locked {
            history.before_host_cap_lock = Some(TestHook(Arc::new(overflow)));
        } else {
            overflow();
        }
        let retention =
            OutputRetention::new(std::time::Duration::from_secs(3600), 100, session_cap);
        let removed =
            history.apply_retention_to_host(root.path(), retention, kr_ipc::now_ms(), false);
        history.before_host_cap_lock = None;
        SEGMENT_LENGTHS.with_borrow_mut(|sizes| sizes.clear());
        std::fs::write(&paths[0], [0]).expect("back inside the cap");
        (history, removed, root)
    }

    #[test]
    fn a_host_total_overflow_invalidates_the_measurement_until_a_clean_pass() {
        let (mut history, removed, root) = overflowing_host(false, 100);
        assert!(
            history
                .left_behind()
                .is_some_and(|s| s.contains("overflow")),
            "missing host overflow"
        );
        assert!(history.host_reading.is_none() && removed.is_empty());
        assert_eq!(history.oldest_retained_cursor(), 0);
        let retention = OutputRetention::new(std::time::Duration::from_secs(3600), 100, 100);
        assert!(
            history
                .apply_retention_to_host(root.path(), retention, kr_ipc::now_ms(), false)
                .is_empty()
        );
        assert!(history.left_behind().is_none());
        assert_eq!(
            history.host_reading.expect("valid measurement").host_bytes,
            68
        );
    }

    #[test]
    fn a_host_total_overflow_under_the_lock_cannot_evict_a_session() {
        let (history, removed, _root) = overflowing_host(true, 100);
        assert!(
            history
                .left_behind()
                .is_some_and(|s| s.contains("overflow")),
            "missing locked overflow"
        );
        assert!(history.host_reading.is_none() && removed.is_empty());
        assert_eq!(history.oldest_retained_cursor(), 0);
    }

    #[test]
    fn a_host_total_overflow_still_enforces_the_session_cap() {
        let (history, removed, _root) = overflowing_host(false, 16);
        assert_eq!(removed.iter().map(|entry| entry.bytes).sum::<u64>(), 16);
        assert_eq!(history.oldest_retained_cursor(), 16);
        assert!(
            history
                .left_behind()
                .is_some_and(|s| s.contains("overflow")),
            "lost overflow beside session cap"
        );
    }

    /// KR-REQ-20.20: a session that cannot take the lock at all, as opposed to finding
    /// it held, says why it left the host over its cap, and gives up output again once it can.
    #[test]
    fn a_session_that_cannot_open_the_host_cap_lock_says_so_and_recovers() {
        let root = spool_directory("host-cap-unavailable");
        let retention = OutputRetention::new(
            std::time::Duration::from_secs(7 * 24 * 60 * 60),
            100,
            1 << 20,
        );
        let layout = || SpoolLayout::new(8, 1 << 20);
        let mut other =
            OutputHistory::with_spool(8, root.join("other.log"), layout()).expect("a spool");
        other.append(&[b'o'; 80]).expect("append output");
        let mut this =
            OutputHistory::with_spool(8, root.join("this.log"), layout()).expect("a spool");
        this.append(&[b't'; 64]).expect("append output");
        let now = kr_ipc::now_ms();

        // A directory where the lock file goes: the file can be neither made nor opened.
        std::fs::create_dir(root.join("host-cap.lock")).expect("a directory in its place");
        assert!(
            this.apply_retention_to_host(&root, retention, now, true)
                .is_empty(),
            "nothing is removed for the host's cap without the lock"
        );
        assert!(
            this.left_behind()
                .is_some_and(|reason| reason.contains("host-cap.lock")),
            "and the pass says why: {:?}",
            this.left_behind()
        );

        std::fs::remove_dir(root.join("host-cap.lock")).expect("the place is free again");
        let given_up: u64 = this
            .apply_retention_to_host(&root, retention, now, true)
            .iter()
            .map(|eviction| eviction.bytes)
            .sum();
        assert_eq!(
            given_up, 48,
            "the next pass takes the lock and gives up the 44 it is over by"
        );
        assert!(this.left_behind().is_none());
        std::fs::remove_dir_all(&root).ok();
    }

    /// A pass that cannot take the host-cap lock at all says so beside the reason its own bounds
    /// already left output behind for, and does not leave it unsaid because another stands.
    #[test]
    fn a_lock_that_cannot_be_taken_is_said_beside_a_reason_that_already_stands() {
        let root = spool_directory("host-cap-unavailable-beside");
        // A session cap below what this session holds, so that its own bounds give up output.
        let retention =
            OutputRetention::new(std::time::Duration::from_secs(7 * 24 * 60 * 60), 100, 32);
        let layout = || SpoolLayout::new(8, 1 << 20);
        let mut other =
            OutputHistory::with_spool(8, root.join("other.log"), layout()).expect("a spool");
        other.append(&[b'o'; 80]).expect("append output");
        let mut this =
            OutputHistory::with_spool(8, root.join("this.log"), layout()).expect("a spool");
        this.append(&[b't'; 64]).expect("append output");
        this.spool.as_mut().expect("a spool").refuse_remove = true;
        let now = kr_ipc::now_ms();

        std::fs::create_dir(root.join("host-cap.lock")).expect("a directory in its place");
        this.apply_retention_to_host(&root, retention, now, true);
        let reason = this.left_behind().expect("the pass left output behind");
        assert!(
            reason.contains("could not be removed"),
            "the segment that could not go is said: {reason}"
        );
        assert!(
            reason.contains("host-cap.lock"),
            "and so is the lock that could not be taken: {reason}"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// KR-REQ-20.20: a session whose spool holds no output has none to give up for the
    /// host's cap, so it does not take the lock the sessions that have some need.
    #[test]
    fn a_session_with_no_output_in_its_spool_takes_no_host_cap_lock() {
        let root = spool_directory("host-cap-empty");
        let retention = OutputRetention::new(
            std::time::Duration::from_secs(7 * 24 * 60 * 60),
            100,
            1 << 20,
        );
        let layout = || SpoolLayout::new(8, 1 << 20);
        let mut other =
            OutputHistory::with_spool(8, root.join("other.log"), layout()).expect("a spool");
        other.append(&[b'o'; 120]).expect("append output");
        let mut empty =
            OutputHistory::with_spool(8, root.join("empty.log"), layout()).expect("a spool");
        let now = kr_ipc::now_ms();
        assert!(
            empty
                .apply_retention_to_host(&root, retention, now, true)
                .is_empty(),
            "the host holds 120 bytes over a cap of 100, and this session has none of them"
        );
        assert!(
            !root.join("host-cap.lock").exists(),
            "and it took no lock to find that out"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// KR-REQ-20.20: a session lets go of the lock on the host's cap by releasing the lock itself,
    /// and not only by closing its own handle. A program started meanwhile holds a copy of the open
    /// file description until it replaces itself, and would hold the lock with it.
    #[test]
    fn the_host_cap_lock_is_released_whatever_copies_of_its_descriptor_remain() {
        let root = spool_directory("host-cap-copies");
        std::fs::create_dir_all(&root).expect("a directory");
        let lock = take_host_cap_lock(&root)
            .ok()
            .expect("nobody holds the lock");
        let copy = lock.file.try_clone().expect("a copy of the descriptor");
        drop(lock);
        assert!(
            take_host_cap_lock(&root).is_ok(),
            "another session takes the lock though a copy of the descriptor remains"
        );
        drop(copy);
        std::fs::remove_dir_all(&root).ok();
    }

    /// KR-REQ-20.20: the lock on the host's cap is held while the session gives up output for it,
    /// so that no other session gives up output for the same excess meanwhile, and is let go once
    /// the output has gone.
    #[test]
    fn a_session_holds_the_host_cap_lock_while_it_gives_up_output_for_the_cap() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let root = spool_directory("host-cap-held-while-removing");
        let retention = OutputRetention::new(
            std::time::Duration::from_secs(7 * 24 * 60 * 60),
            100,
            1 << 20,
        );
        let layout = || SpoolLayout::new(8, 1 << 20);
        let mut other =
            OutputHistory::with_spool(8, root.join("other.log"), layout()).expect("a spool");
        other.append(&[b'o'; 80]).expect("append output");
        let mut this =
            OutputHistory::with_spool(8, root.join("this.log"), layout()).expect("a spool");
        this.append(&[b't'; 64]).expect("append output");

        // Another session's handle on the lock file, which asks for the lock as output goes.
        let asking = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(root.join(HOST_CAP_LOCK))
            .expect("the lock file");
        let asked = Arc::new(AtomicUsize::new(0));
        let hook_asking = asking.try_clone().expect("a second handle");
        this.while_giving_up_for_a_cap = Some(TestHook(Arc::new({
            let asked = Arc::clone(&asked);
            move || {
                asked.fetch_add(1, Ordering::SeqCst);
                let got = kr_flush::lock::try_exclusive(&hook_asking);
                assert!(
                    matches!(got, Err(std::fs::TryLockError::WouldBlock)),
                    "no other session can take the lock while output goes for the cap: {got:?}"
                );
            }
        })));

        let given_up: u64 = this
            .apply_retention_to_host(&root, retention, kr_ipc::now_ms(), true)
            .iter()
            .map(|eviction| eviction.bytes)
            .sum();
        assert_eq!(given_up, 48, "the 44 the host is over by, to the segment");
        assert_eq!(
            asked.load(Ordering::SeqCst),
            1,
            "and the other session asked while it went"
        );
        assert!(
            kr_flush::lock::try_exclusive(&asking).is_ok(),
            "the lock is let go once the output has gone"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// A spool of two segments of 8 bytes: the first was last written eight days ago, the second
    /// now. Returns a history over it.
    fn history_over_an_old_and_a_new_segment(spool: &Path) -> OutputHistory {
        std::fs::create_dir_all(spool).expect("a spool directory");
        for (start, days_ago) in [(0_u64, 8_u64), (8, 0)] {
            let segment =
                std::fs::File::create(spool.join(format!("{start:020}.out"))).expect("a segment");
            segment.set_len(8).expect("its bytes");
            segment
                .set_modified(
                    std::time::SystemTime::now()
                        - std::time::Duration::from_secs(days_ago * 24 * 60 * 60),
                )
                .expect("a segment of that age");
        }
        OutputHistory::with_spool(8, spool, SpoolLayout::new(8, 1 << 20)).expect("a spool")
    }

    /// KR-REQ-20.20, section 9: a pass that is not to remove output by age removes none where the
    /// host is under its cap, whether it measures the host or a reading stands. The first segment
    /// is eight days old, and goes by age once the pass may.
    #[test]
    fn a_pass_not_to_remove_output_by_age_removes_none_where_the_host_is_under_its_cap() {
        let root = spool_directory("age-withheld-under-cap");
        let retention = OutputRetention::new(
            std::time::Duration::from_secs(7 * 24 * 60 * 60),
            1000,
            1 << 20,
        );
        let mut this = history_over_an_old_and_a_new_segment(&root.join("this.log"));
        let now = kr_ipc::now_ms();

        assert!(
            this.apply_retention_to_host(&root, retention, now, false)
                .is_empty(),
            "a pass that measures the host and finds it under its cap"
        );
        assert!(
            this.apply_retention_to_host(&root, retention, now, false)
                .is_empty(),
            "and one that finds the reading standing"
        );
        assert_eq!(retained_bytes_under(&root).expect("host total"), 16);

        let taken = this.apply_retention_to_host(&root, retention, now, true);
        assert_eq!(
            taken
                .iter()
                .map(|eviction| (eviction.limit, eviction.bytes))
                .collect::<Vec<_>>(),
            vec![(RetentionLimit::Age, 8)],
            "the pass that may takes the old segment by age, and the new one stays"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// KR-REQ-20.20, section 9: a pass that is not to remove output by age removes none for its age
    /// where the host is over its cap, with the lock held elsewhere or held by the pass. Output
    /// that goes for the cap is told by the bound that took it, and not by its age: the first
    /// segment is eight days old and is the one the cap takes too.
    #[test]
    fn a_pass_not_to_remove_output_by_age_removes_output_for_the_cap_alone() {
        let root = spool_directory("age-withheld-over-cap");
        let retention = OutputRetention::new(
            std::time::Duration::from_secs(7 * 24 * 60 * 60),
            100,
            1 << 20,
        );
        let mut other =
            OutputHistory::with_spool(8, root.join("other.log"), SpoolLayout::new(8, 1 << 20))
                .expect("a spool");
        other.append(&[b'o'; 90]).expect("append output");
        let mut this = history_over_an_old_and_a_new_segment(&root.join("this.log"));
        let now = kr_ipc::now_ms();
        assert_eq!(
            retained_bytes_under(&root).expect("host total"),
            106,
            "6 bytes over a cap of 100"
        );

        let held = the_host_cap_lock_held_elsewhere(&root);
        assert!(
            this.apply_retention_to_host(&root, retention, now, false)
                .is_empty(),
            "the lock is held elsewhere, and nothing is removed for the cap or for its age"
        );
        assert!(this.awaits_the_host_cap_lock());
        drop(held);

        let taken = this.apply_retention_to_host(&root, retention, now, false);
        assert_eq!(
            taken
                .iter()
                .map(|eviction| (eviction.limit, eviction.bytes))
                .collect::<Vec<_>>(),
            vec![(RetentionLimit::HostCap, 8)],
            "with the lock the old segment goes for the cap"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// A reading taken while a write to the spool is still to be made does not stand.
    /// The session counts the bytes of that write as held and the files do not have them yet, so
    /// the files outgrow the reading once it is made, with the session taking no output.
    #[test]
    fn a_reading_taken_with_a_write_still_to_be_made_does_not_stand() {
        let root = spool_directory("host-reading-owed");
        let retention = OutputRetention::new(
            std::time::Duration::from_secs(7 * 24 * 60 * 60),
            100,
            1 << 20,
        );
        let layout = || SpoolLayout::new(8, 1 << 20);
        let mut other =
            OutputHistory::with_spool(8, root.join("other.log"), layout()).expect("a spool");
        other.append(&[b'o'; 86]).expect("append output");
        let mut owing =
            OutputHistory::with_spool(8, root.join("owing.log"), layout()).expect("a spool");
        owing.append(&[b'a'; 12]).expect("append output");
        let (_, owed) = owing
            .append_deferred(b"efgh", owing.read_privacy.mark())
            .expect("append output");
        let write = owed.expect("the bytes continue the newest segment, so their write is owed");
        let now = kr_ipc::now_ms();
        assert!(
            owing
                .apply_retention_to_host(&root, retention, now, true)
                .is_empty(),
            "the files hold 98 bytes, under a cap of 100"
        );
        assert!(write.perform(b"efgh"), "the write is made");
        assert!(
            !owing
                .apply_retention_to_host(&root, retention, now, true)
                .is_empty(),
            "the files hold 102 bytes, which the next pass finds although the session has taken no \
             output"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// Nor does a reading taken after a write to the spool failed and before the
    /// failure is settled. The spool then stops, and takes the output its window holds when the
    /// pass resumes it, which grows the files with the session taking no output.
    #[test]
    fn a_reading_taken_before_a_failed_write_is_settled_does_not_stand() {
        let root = spool_directory("host-reading-failed");
        let retention = OutputRetention::new(
            std::time::Duration::from_secs(7 * 24 * 60 * 60),
            100,
            1 << 20,
        );
        let layout = || SpoolLayout::new(8, 1 << 20);
        let mut other =
            OutputHistory::with_spool(8, root.join("other.log"), layout()).expect("a spool");
        other.append(&[b'o'; 86]).expect("append output");
        let mut failing =
            OutputHistory::with_spool(8, root.join("failing.log"), layout()).expect("a spool");
        failing.append(&[b'a'; 12]).expect("append output");
        let (_, owed) = failing
            .append_deferred(b"efgh", failing.read_privacy.mark())
            .expect("append output");
        // The write is dropped without being made, which is how one that cannot be made ends.
        drop(owed.expect("the bytes continue the newest segment, so their write is owed"));
        let now = kr_ipc::now_ms();
        assert!(
            failing
                .apply_retention_to_host(&root, retention, now, true)
                .is_empty(),
            "the files hold 98 bytes, under a cap of 100, and the pass settles the failure and \
             writes the bytes its window held"
        );
        assert!(
            !failing
                .apply_retention_to_host(&root, retention, now, true)
                .is_empty(),
            "the files hold 102 bytes, which the next pass finds although the session has taken \
             no output"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// Nor does a reading taken while the spool is stopped. A write to the spool that
    /// stopped part way leaves the spool stopped with the bytes it could not write in the window,
    /// and the pass that reads the host resumes it, which writes those bytes to the files while the
    /// session takes no output.
    #[test]
    fn a_reading_taken_while_the_spool_is_stopped_does_not_stand() {
        let root = spool_directory("host-reading-stopped");
        let retention = OutputRetention::new(
            std::time::Duration::from_secs(7 * 24 * 60 * 60),
            100,
            1 << 20,
        );
        let layout = || SpoolLayout::new(8, 1 << 20);
        let mut other =
            OutputHistory::with_spool(8, root.join("other.log"), layout()).expect("a spool");
        other.append(&[b'o'; 94]).expect("append output");
        let mut stopped =
            OutputHistory::with_spool(64, root.join("stopped.log"), layout()).expect("a spool");
        stopped.append(b"abcd").expect("append output");
        stopped.spool.as_mut().expect("a spool").short_write = Some(2);
        stopped.append(b"efgh").expect("append output");
        assert!(stopped.suspended().is_some(), "the write stopped part way");
        let now = kr_ipc::now_ms();
        assert!(
            stopped
                .apply_retention_to_host(&root, retention, now, true)
                .is_empty(),
            "the files hold 98 bytes, under a cap of 100"
        );
        assert!(
            stopped.suspended().is_none(),
            "and the pass lets the spool take output again, which writes the window's bytes"
        );
        assert_eq!(retained_bytes_under(&root).expect("host total"), 102);
        assert!(
            !stopped
                .apply_retention_to_host(&root, retention, now, true)
                .is_empty(),
            "the files hold 102 bytes, which the next pass finds although the session has taken no \
             output"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// A pass that finds the host over its cap and can give nothing up leaves no
    /// reading behind. Here the boundary cannot be written, so nothing is removed, and the host
    /// grows before the next pass, which has to give up what it is over by then.
    #[test]
    fn a_pass_that_finds_the_host_over_its_cap_and_gives_nothing_up_looks_again() {
        let root = spool_directory("host-reading-nothing");
        let retention = OutputRetention::new(
            std::time::Duration::from_secs(7 * 24 * 60 * 60),
            100,
            1 << 20,
        );
        let layout = || SpoolLayout::new(8, 1 << 20);
        let mut other =
            OutputHistory::with_spool(8, root.join("other.log"), layout()).expect("a spool");
        other.append(&[b'o'; 80]).expect("append output");
        let mut this =
            OutputHistory::with_spool(8, root.join("this.log"), layout()).expect("a spool");
        this.append(&[b't'; 64]).expect("append output");
        let now = kr_ipc::now_ms();

        // Something holds the place of the boundary, so the pass cannot write it.
        let boundary = root.join("this.log").join(BOUNDARY_FILE);
        std::fs::create_dir(&boundary).expect("a directory where the boundary goes");
        assert!(
            this.apply_retention_to_host(&root, retention, now, true)
                .is_empty(),
            "the host holds 144 bytes under a cap of 100, and nothing may be removed"
        );
        assert_eq!(retained_bytes_under(&root).expect("host total"), 144);

        std::fs::remove_dir(&boundary).expect("the place is free again");
        other.append(&[b'o'; 16]).expect("append output");
        let given_up: u64 = this
            .apply_retention_to_host(&root, retention, now, true)
            .iter()
            .map(|eviction| eviction.bytes)
            .sum();
        assert_eq!(
            given_up, 64,
            "the next pass reads the host as it is now, 160 bytes, and gives up the 60 it is over by \
             to the segment"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// KR-REQ-20.20, the part about the host cap's measure on Windows: a segment held open and
    /// written through its handle is sized by the bytes written to it, so the retained output the
    /// 1 GiB host cap is held against is not undercounted while a spool is being written. Not shown
    /// here: the cap being applied to that figure.
    #[test]
    fn the_host_measure_sizes_a_segment_that_is_open_for_append_by_the_bytes_written_to_it() {
        use std::io::Write as _;

        // A segment held open and written through the handle it was opened with: a directory
        // entry's size is not brought up to date on Windows while such a handle exists, and the
        // measure asks the file.
        let root = spool_directory("measure");
        let session = root.join("one.log");
        std::fs::create_dir_all(&session).expect("a spool directory");
        let mut open = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(session.join("0.out"))
            .expect("a segment");
        open.write_all(&[b'x'; 100]).expect("writes");
        let mut sibling = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(session.join("100.out"))
            .expect("another segment");
        sibling.write_all(&[b'y'; 28]).expect("writes");
        assert_eq!(retained_bytes_under(&root).expect("host total"), 128);
        drop((open, sibling));
        std::fs::remove_dir_all(&root).ok();
    }

    /// KR-REQ-20.20, the part about what the host cap's measure counts: the output segments and
    /// nothing beside them, not the record of where a spool got to, a stray file in a session's
    /// directory or a file outside one. Not shown here: the cap being applied to that figure.
    #[test]
    fn the_host_measure_counts_the_segments_and_nothing_beside_them() {
        let root = spool_directory("measure-beside");
        let session = root.join("one.log");
        std::fs::create_dir_all(&session).expect("a spool directory");
        std::fs::write(session.join("0.out"), [b'x'; 64]).expect("a segment");
        std::fs::write(session.join(BOUNDARY_FILE), [b'b'; 16]).expect("the boundary");
        std::fs::write(session.join("stray"), [b's'; 32]).expect("a file beside them");
        std::fs::write(root.join("loose.out"), [b'l'; 8]).expect("a file outside a session");
        std::fs::write(root.join(HOST_CAP_LOCK), [b'k'; 4]).expect("the lock file");
        assert_eq!(retained_bytes_under(&root).expect("host total"), 64);
        std::fs::remove_dir_all(&root).ok();
    }
}

#[cfg(test)]
mod cursor_bounds {
    use super::*;

    fn check_invalid_segment(another: bool) {
        let temp = tempfile::tempdir().expect("temporary spool");
        let root = temp.path();
        let path = root.join(format!("{}.out", u64::MAX - 1));
        std::fs::write(&path, b"ab").expect("segment");
        if another {
            std::fs::write(root.join(format!("{}.out", u64::MAX)), b"").expect("empty segment");
        }
        for result in [
            OutputHistory::read_spool(root, SpoolLayout::DEFAULT),
            OutputHistory::with_spool(8, root, SpoolLayout::DEFAULT),
        ] {
            assert!(matches!(result, Err(WorkerError::Storage { source, .. })
                if source.kind() == std::io::ErrorKind::InvalidData));
        }
        assert_eq!(std::fs::read(path).expect("original segment"), b"ab");
        assert!(!root.join(BOUNDARY_FILE).exists());
    }

    #[test]
    fn invalid_final_segment() {
        check_invalid_segment(false);
    }

    #[test]
    fn invalid_earlier_segment() {
        check_invalid_segment(true);
    }

    #[test]
    fn invalid_total_size() {
        let segment = |len| Segment {
            start: 0,
            len,
            path: PathBuf::new(),
            started_at_ms: 0,
            written_at_ms: 0,
            sealed: false,
            uncertain: 0,
        };
        assert!(matches!(
            Spool::segment_bounds(&[segment(u64::MAX), segment(1)]),
            Err(WorkerError::Storage { source, .. }) if source.kind() == std::io::ErrorKind::InvalidData
        ));
    }

    fn check_append(retain: bool) {
        let temp = tempfile::tempdir().expect("temporary spool");
        let root = temp.path();
        let cursor = u64::MAX - 1;
        assert!(write_boundary(root, cursor));
        let mut history = OutputHistory::with_spool(8, root, SpoolLayout::DEFAULT).expect("open");
        if !retain {
            history.stop_retaining();
        }
        let result = history.append(b"ab");
        assert_eq!(history.next_cursor(), cursor);
        assert_eq!(history.resident_start, cursor);
        assert!(history.resident.is_empty());
        assert_eq!(history.retained_bytes(), 0);
        assert_eq!(read_boundary(root), RecordedBoundary::At(cursor));
        assert_eq!(std::fs::read_dir(root).expect("spool").take(2).count(), 1);
        assert!(matches!(result, Err(WorkerError::Storage { source, .. })
            if source.kind() == std::io::ErrorKind::InvalidInput));
        assert_eq!(history.append(b"a").expect("last byte"), cursor);
        assert_eq!(history.append(b"").expect("empty append"), u64::MAX);
        assert!(
            history
                .append_deferred(b"b", history.read_privacy.mark())
                .is_err()
        );
        assert_eq!(history.next_cursor(), u64::MAX);
        assert_eq!(history.retained_bytes(), u64::from(retain));
        if retain {
            let archive = OutputHistory::read_spool(root, SpoolLayout::DEFAULT).expect("archive");
            assert_eq!(archive.next_cursor(), u64::MAX);
            assert_eq!(
                archive.page(cursor, 2).expect("tail").bytes.as_slice(),
                b"a"
            );
        }
    }

    #[test]
    fn retained_append() {
        check_append(true);
    }

    #[test]
    fn private_append() {
        check_append(false);
    }

    #[test]
    fn exclusive_spool() {
        let temp = tempfile::tempdir().expect("temporary parent");
        let root = temp.path().join("new");
        let create = || OutputHistory::create_spool(8, root.clone(), SpoolLayout::DEFAULT);
        let mut history = create().expect("first claim");
        assert_eq!(history.next_cursor(), 0);
        #[cfg(unix)]
        std::fs::set_permissions(&root, {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::Permissions::from_mode(0o750)
        })
        .expect("existing mode");
        assert!(matches!(create(), Err(WorkerError::Storage { source, .. })
            if source.kind() == std::io::ErrorKind::AlreadyExists));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                root.metadata().expect("directory").permissions().mode() & 0o777,
                0o750
            );
        }
        history.append(b"old").expect("first output");
        drop(history);
        assert!(create().is_err());
        let archive = OutputHistory::read_spool(root, SpoolLayout::DEFAULT).expect("archive");
        assert_eq!(archive.page(0, 3).expect("page").bytes.as_slice(), b"old");
    }
}
