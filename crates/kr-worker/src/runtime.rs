//! The tasks that drive one session.
//!
//! [`crate::session::Session`] holds the state and changes it one call at a time. This module is
//! what calls it: a blocking reader on the pseudo-terminal, a blocking writer for input, a timer
//! for the paste recogniser, the supervision of the root shell and what it owns, and the closure
//! sequence with its grace and drain periods.
//!
//! The reader is the part with a rule attached. It must never stop because a client is slow, and
//! it must never discard what it has read; both would make the worker's idea of the screen wrong.
//! So it reads, hands the bytes to the session, and goes back to reading. Everything that could
//! wait happens on the delivery side.
//!
//! Every wait here is on something that happens rather than on a clock, because a session sitting
//! idle has to cost nothing (KR-PERF-003): the reader waits on the terminal's own descriptor, the
//! writer on room in it, the recogniser on its one deadline, and the supervision on the events
//! [`crate::lifecycle`] describes. What is left on a clock is named there, with what it costs.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use kr_protocol::session::{ClosureReason, ClosureRecord, SessionState};
use kr_shell_integration::host::package::PUBLISH_COMMAND;
use tokio::sync::{Notify, mpsc};

use crate::error::{Result, WorkerError};
use crate::input_room::{Carried, Delivered, settle};
use crate::session::{
    CloseAcceptance, DRAIN_PERIOD, GRACE_PERIOD, InputBatch, PasteTransition, Session,
};
use crate::trace::Site;

/// How long a managed session waits for the user's startup files to finish.
///
/// It is a bound rather than a latency: the integration reports its hooks live the moment the
/// startup files are done, and this is only what stops a profile that blocks forever from leaving
/// a create request unanswered. The control daemon waits this long on top of the time a worker
/// takes to report itself otherwise, so that the reason the worker gives when the bound ends is
/// the answer the person gets.
pub const QUALIFICATION_DEADLINE: std::time::Duration = std::time::Duration::from_secs(30);

/// How long a worker whose launch failed gives its root shell to be seen to end before it stops
/// waiting for it.
///
/// The session's closure asks the shell to stop and forces it after five seconds, so a shell that
/// can be ended is gone well inside this. One that is not seen to end is not reported on, because
/// a failure is reported only of a shell that has ended. The control daemon adds this to the time it
/// waits for a managed session's worker, so that the reason the worker gives when the shell it
/// started never qualifies reaches the caller.
pub const SHELL_END_BOUND: std::time::Duration = std::time::Duration::from_secs(15);

/// How many read batches may wait for ingestion before the read loop slows down.
pub const READ_QUEUE_DEPTH: usize = 64;

/// What the trace notes of a supervision wake that copied out what an observation of the session's
/// processes works on.
pub const SUPERVISION_COPIED_OUT: u64 = 1;

/// What the trace notes of a supervision wake that put an observation's result back.
pub const SUPERVISION_PUT_BACK: u64 = 2;

/// The most input the writer offers the pseudo-terminal in one write, before any delimiter it has
/// to finish.
///
/// A whole batch in one call can wait for as long as the application takes to read it, and the
/// fence cannot be looked at while it does. This bounds how much of an ended lease's input can
/// still be in flight when a takeover succeeds, to this many bytes and at most one paste delimiter
/// beyond them. It is deliberately smaller than a terminal's own input queue, so a write the
/// terminal has room for is a write that finishes: what the writer spends its time in is the wait
/// below, where a takeover reaches it at once.
pub const WRITE_PIECE_BYTES: usize = 512;

/// How long the read loop waits on the terminal for the application to write something.
///
/// The wait ends by itself the moment output arrives, and again the moment the terminal goes: the
/// terminal's own descriptor is what it waits on, and both of those are events on it. So this is
/// neither latency nor how quickly an ended terminal is noticed. It is a safety net for a platform
/// that reports neither, and a session sitting idle should cost nothing, so it is long.
pub const READ_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

/// How often a read loop with nothing to wait on asks the terminal again.
///
/// This is the one wait here that *is* latency: a terminal with no descriptor to wait on cannot
/// wake anybody, so its output waits for the next read instead. No backend in this host's
/// repertoire is in that position, and the interval is short enough to be a fallback rather than a
/// behaviour.
pub const READ_RETRY: std::time::Duration = std::time::Duration::from_secs(1);

/// How long the writer keeps offering bytes the application must have where it cannot ask a waiter.
///
/// It applies only to a terminal that answers a write with "no room" and has no descriptor to wait
/// on, which is a combination no backend in the repertoire has: where there is a waiter, the
/// terminal itself says when it has gone, and that is the bound. This is what stands in for that
/// answer when nothing can be asked for one.
pub const INSIST_LIMIT: std::time::Duration = std::time::Duration::from_secs(30);

/// How long the writer waits for the terminal to have room before it looks at the fence again.
///
/// The wait ends by itself when the application reads, so this is only the interval at which a
/// writer that is waiting reconsiders whether the bytes it is holding are still wanted.
pub const WRITE_WAIT: std::time::Duration = std::time::Duration::from_millis(20);

/// How often a closing session is asked whether its processes have stopped.
pub const STOP_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(50);

/// How long the closure waits, after it has forced what was left, for the servers of its backends
/// to be ended.
///
/// A server that ignores the end of its input and a terminate is ended by force five seconds after
/// the closure's release, and has two seconds more to be gone, which is when the closure forces
/// what it owns and drains. A server still running ten seconds after that is one that cannot be
/// ended: the closure goes on, and its receipt names what survived.
#[cfg(unix)]
const SERVERS_ENDING_BOUND: std::time::Duration = std::time::Duration::from_secs(10);

/// The current lease's share of the queued input, and the epoch it belongs to, in one word.
///
/// The two have to move together. A lease change hands the count to the takeover receipt and leaves
/// the next epoch with nothing; a writer that is still finishing the previous lease's bytes finds an
/// epoch that is no longer its own and subtracts nothing, so it cannot debit the lease that
/// replaced it. Reading and updating them as two values leaves exactly that gap.
#[derive(Debug)]
pub struct LeaseBytes {
    /// The epoch in the high thirty-two bits, the byte count in the low thirty-two.
    ///
    /// A session's queued input is bounded far below four gibibytes and a lease epoch counts lease
    /// changes, so neither half is near its limit; both saturate rather than wrap if one ever is.
    packed: std::sync::atomic::AtomicU64,
}

impl LeaseBytes {
    /// Builds an empty count at epoch zero.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            packed: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// Returns how many bytes the current lease has queued and unwritten.
    #[must_use]
    pub fn load(&self) -> usize {
        Self::bytes(self.packed.load(std::sync::atomic::Ordering::Acquire))
    }

    /// Adds bytes queued under `epoch`, if that is still the epoch this count belongs to.
    pub fn add(&self, epoch: u64, bytes: usize) {
        let _ = self.packed.fetch_update(
            std::sync::atomic::Ordering::AcqRel,
            std::sync::atomic::Ordering::Acquire,
            |packed| {
                (Self::epoch(packed) == epoch)
                    .then(|| Self::pack(epoch, Self::bytes(packed).saturating_add(bytes)))
            },
        );
    }

    /// Gives back bytes that reached the application, if they were this lease's.
    pub fn release(&self, epoch: u64, bytes: usize) {
        let _ = self.packed.fetch_update(
            std::sync::atomic::Ordering::AcqRel,
            std::sync::atomic::Ordering::Acquire,
            |packed| {
                (Self::epoch(packed) == epoch)
                    .then(|| Self::pack(epoch, Self::bytes(packed).saturating_sub(bytes)))
            },
        );
    }

    /// Ends the current lease and returns what it had queued and unwritten.
    ///
    /// Everything that count names is discarded by the change, and the epoch it moves to starts
    /// from nothing, so the same bytes are never reported twice.
    #[must_use]
    pub fn take(&self, next_epoch: u64) -> usize {
        Self::bytes(self.packed.swap(
            Self::pack(next_epoch, 0),
            std::sync::atomic::Ordering::AcqRel,
        ))
    }

    /// The mask of the low half, which is where the byte count lives.
    const BYTES: u64 = 0xFFFF_FFFF;

    const fn pack(epoch: u64, bytes: usize) -> u64 {
        let epoch = if epoch > Self::BYTES {
            Self::BYTES
        } else {
            epoch
        };
        let bytes = bytes as u64;
        let bytes = if bytes > Self::BYTES {
            Self::BYTES
        } else {
            bytes
        };
        (epoch << 32) | bytes
    }

    const fn epoch(packed: u64) -> u64 {
        packed >> 32
    }

    const fn bytes(packed: u64) -> usize {
        (packed & Self::BYTES) as usize
    }
}

impl Default for LeaseBytes {
    fn default() -> Self {
        Self::new()
    }
}

/// Gives back what a counter was holding for bytes that have reached the application or gone.
pub(crate) fn release(counter: &std::sync::atomic::AtomicUsize, bytes: usize) {
    if bytes == 0 {
        return;
    }
    let _ = counter.fetch_update(
        std::sync::atomic::Ordering::AcqRel,
        std::sync::atomic::Ordering::Acquire,
        |held| Some(held.saturating_sub(bytes)),
    );
}

/// Returns whether an answer's lane deadline has passed before any of it reached the application.
///
/// It is asked before every attempt to write, so an answer that waits for room in a terminal that
/// has none is dropped once it has lapsed. One that has begun is finished: half an answer is worse
/// than either.
fn answer_lapsed(expires_at_ms: Option<u64>, delivered: usize, now_ms: u64) -> bool {
    delivered == 0 && expires_at_ms.is_some_and(|deadline| now_ms > deadline)
}

/// The lease's fence as the writer reads it: whether the lease a batch was accepted under has been
/// ended by a later epoch. Holding only an epoch and a reference to the published word, it is
/// what the writer reads inside its boundary.
struct LeaseFence<'a> {
    /// The epoch the batch belongs to, or none for a batch no lease owns, which no change of the
    /// lease ends.
    epoch: Option<u64>,
    /// The epoch the lease has published.
    published: &'a std::sync::atomic::AtomicU64,
}

impl LeaseFence<'_> {
    fn ended(&self) -> bool {
        self.epoch
            .is_some_and(|epoch| epoch < self.published.load(std::sync::atomic::Ordering::Acquire))
    }
}

/// What became of a batch the writer offered the terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Delivery {
    /// Every byte of it is with the application.
    Complete,
    /// The lease it belonged to ended, and the rest of it is not the application's to receive.
    Abandoned,
    /// The terminal takes nothing more.
    Gone,
}

/// Sets the session's latch when the writer thread ends, however it ends.
struct TerminalEnded(Arc<std::sync::atomic::AtomicBool>);

impl Drop for TerminalEnded {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::Release);
    }
}

/// The terminal a batch is written into, and what it is waited on with.
struct Terminal<'a, W: std::io::Write> {
    writer: &'a mut W,
    room: Option<&'a crate::pty::InputWaiter>,
}

/// Hands one batch to the terminal a piece at a time, and says how far it got.
///
/// `gate` is the boundary this shares with whatever changes the lease: inside it are the fence,
/// one write that refuses to wait, and the accounting for what that write sent. `fence` is the
/// lease's fence, read inside that boundary; `wrote` is told what the application now has that it
/// did not have before, which is what the write returned rather than what was offered, and it is
/// told inside the boundary too. No wait for a terminal's room and no look at storage is made while
/// the boundary is held, so a lease change never waits for either, and no write of an ended
/// lease's bytes can begin after that change.
///
/// `lapsed` says whether what the batch was accepted under has run out: the end of its authority
/// and the end of an answer's lane. It is asked outside the boundary, before each piece is
/// offered, because its answer can wait on storage: a UTC end is decided against a floor whose name
/// is looked at, and the end on the continuous clock is read again once that look has answered. A
/// change of the lease that happens meanwhile is caught by the fence read inside the boundary,
/// before anything is written. What the boundary does not make one step with the write is that
/// look, which still comes before every piece.
///
/// What makes this a boundary and not a wait is that the write inside it cannot wait. Every terminal
/// this host opens answers rather than waits - that is what the ConPTY module (`windows::conpty`)
/// exists for on Windows
/// - so a write takes what there is room for and says so, and what it took is what is released.
///
/// A piece is at most [`WRITE_PIECE_BYTES`], so a takeover reaches a writer between pieces instead
/// of behind a whole batch. `room` is waited on outside the boundary, and only after the terminal
/// has said it has none: the write is the thing that knows, and asking anything else first would
/// pay for room the terminal already had. A piece never *ends*
/// inside a paste delimiter: a terminal takes what it has room for, so a short write can stop in
/// the middle of one. Half a delimiter is the one thing an abandoned batch cannot leave behind,
/// because the next actor's first bytes would complete it and their paste would begin inside the
/// previous actor's.
///
/// So the rest of such a delimiter is committed inside the boundary that began it, by the same rule,
/// and written outside it with the patience of [`insist`]. Nothing else can reach the application
/// first: one writer serves this terminal, and it does not take another batch until these are with
/// it.
fn write_batch(
    terminal: &mut Terminal<'_, impl std::io::Write>,
    bytes: &[u8],
    transition: &crate::session::PasteTransition,
    gate: &std::sync::Mutex<()>,
    fence: &LeaseFence<'_>,
    lapsed: &mut impl FnMut() -> bool,
    wrote: &mut impl FnMut(usize),
) -> (usize, Delivery) {
    let Terminal { writer, room } = terminal;
    let room = *room;
    let mut delivered = 0_usize;
    while delivered < bytes.len() {
        // Decided before the boundary is taken: the fence first, so a batch of an ended lease costs
        // no look, and then what can wait on storage.
        if fence.ended() || lapsed() {
            return (delivered, Delivery::Abandoned);
        }
        // The rest of a delimiter the last piece stopped inside of, already counted as delivered
        // and not yet written. It goes before anything else this writer does.
        let mut owed: Option<std::ops::Range<usize>> = None;
        // One boundary for the fence, the write, the delimiter it may have stopped inside of, and
        // the accounting for every byte of that. A delimiter finished after the boundary was let go
        // would be bytes written after a takeover counted them as discarded, which is the one thing
        // the receipt must never say.
        let attempt = {
            let _boundary = gate.lock().expect("the input boundary is not poisoned");
            if fence.ended() {
                return (delivered, Delivery::Abandoned);
            }
            let offered = delivered.saturating_add(WRITE_PIECE_BYTES).min(bytes.len());
            let offered = transition
                .unfinished(offered)
                .unwrap_or(offered)
                .min(bytes.len());
            let attempt = writer.write(&bytes[delivered..offered]);
            if let Ok(written) = attempt.as_ref() {
                delivered += written;
                wrote(*written);
                // A write that stopped inside a delimiter commits the rest of it here, fence or no
                // fence: its first bytes are already with the application, and the next actor's
                // input must not be what completes them. Counting them now, on this boundary, is
                // what makes the count a takeover takes on the same boundary true of them.
                if let Some(end) = transition.unfinished(delivered) {
                    let end = end.min(bytes.len());
                    owed = Some(delivered..end);
                    wrote(end - delivered);
                    delivered = end;
                }
            }
            attempt
        };
        // Outside the boundary, because nothing here is still deciding anything: these bytes are
        // counted, they are this writer's to deliver, and a terminal that will not take them is one
        // that has gone rather than one that is slow.
        if let Some(owed) = owed
            && !insist(writer, &bytes[owed], room, gate)
        {
            return (delivered, Delivery::Gone);
        }
        match attempt {
            // A terminal that takes nothing and reports no error is one this writer cannot make
            // progress on.
            Ok(0) => return (delivered, Delivery::Gone),
            Ok(_) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock
                ) =>
            {
                // The terminal has no room for more. This is the only wait, it happens outside the
                // boundary, and it happens only after the terminal itself has said so: a writer
                // that waited before every piece would pay for room it already had.
                if !wait_for_room(room, gate, fence, lapsed) {
                    return (
                        delivered,
                        if room.is_some_and(|waiter| {
                            waiter.wait(std::time::Duration::ZERO) == crate::pty::Room::Gone
                        }) {
                            Delivery::Gone
                        } else {
                            Delivery::Abandoned
                        },
                    );
                }
            }
            Err(_) => return (delivered, Delivery::Gone),
        }
    }
    (delivered, Delivery::Complete)
}

/// Ends the paste the application is inside when it was a batch of `epoch` that opened it, and
/// returns whether the writer can go on.
///
/// The writer calls it at an epoch's first drop. The response lane reads the stream the session
/// accepted, which can say that a paste is closed while the batch that closed it was dropped; the
/// application is then still inside the paste, and the host's next answer would land in it. The
/// terminator is the writer's own correction and is never fenced, and nothing is written when the
/// application is not inside a paste of this epoch.
///
/// The latch is cleared, so the epoch's end writes no second terminator, and `ended` is marked
/// first, so that the end of the epoch finds that a paste was closed whether it reads the latch
/// before or after this: it reads the latch and then the mark.
fn end_the_open_paste_of(
    open: &std::sync::atomic::AtomicU64,
    ended: &std::sync::atomic::AtomicU64,
    epoch: u64,
    writer: &mut impl std::io::Write,
    room: Option<&crate::pty::InputWaiter>,
    gate: &std::sync::Mutex<()>,
) -> bool {
    use std::sync::atomic::Ordering;

    let ours = epoch.saturating_add(1);
    // Only the writer sets the latch, so what it reads here is still so when it clears it.
    if open.load(Ordering::Acquire) != ours {
        return true;
    }
    ended.store(ours, Ordering::Release);
    open.store(0, Ordering::Release);
    insist(writer, crate::input::PASTE_END, room, gate)
}

/// Writes a few bytes the application must have into a terminal that answers rather than waits.
///
/// No fence applies to these: a paste terminator is the one thing that can end a paste nothing else
/// is going to end, and a piece or a half-written delimiter committed under the boundary is already
/// counted as delivered. Both are bytes a terminal with any room at all takes whole.
///
/// What bounds the waiting is the terminal itself rather than a clock. An application that pauses
/// its reads is an ordinary application, and a writer that gave up on one would take the session's
/// whole input path with it; the waiter reports a terminal that has actually gone, and that is what
/// ends this. Where there is no waiter to ask, [`INSIST_LIMIT`] is the only bound there can be.
fn insist(
    writer: &mut impl std::io::Write,
    bytes: &[u8],
    room: Option<&crate::pty::InputWaiter>,
    gate: &std::sync::Mutex<()>,
) -> bool {
    let mut sent = 0_usize;
    let deadline = std::time::Instant::now() + INSIST_LIMIT;
    while sent < bytes.len() {
        let attempt = {
            let _boundary = gate.lock().expect("the input boundary is not poisoned");
            writer.write(&bytes[sent..])
        };
        match attempt {
            Ok(0) => return false,
            Ok(written) => sent += written,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock
                ) =>
            {
                match room {
                    Some(waiter) => {
                        if waiter.wait(WRITE_WAIT) == crate::pty::Room::Gone {
                            return false;
                        }
                    }
                    None => {
                        if std::time::Instant::now() >= deadline {
                            return false;
                        }
                        std::thread::sleep(WRITE_WAIT);
                    }
                }
            }
            Err(_) => return false,
        }
    }
    let _ = std::io::Write::flush(writer);
    true
}

/// Waits until the terminal will take more, and says whether the batch is still wanted.
///
/// Returns false when the batch should stop: the lease it belongs to has ended, what it was
/// accepted under has run out, or the terminal has gone. What can wait on storage is asked before
/// the boundary is taken, and only the fence inside it.
fn wait_for_room(
    room: Option<&crate::pty::InputWaiter>,
    gate: &std::sync::Mutex<()>,
    fence: &LeaseFence<'_>,
    lapsed: &mut impl FnMut() -> bool,
) -> bool {
    let Some(waiter) = room else {
        return true;
    };
    loop {
        match waiter.wait(WRITE_WAIT) {
            crate::pty::Room::Ready => return true,
            crate::pty::Room::NotYet => {
                if fence.ended() || lapsed() {
                    return false;
                }
                let _boundary = gate.lock().expect("the input boundary is not poisoned");
                if fence.ended() {
                    return false;
                }
            }
            crate::pty::Room::Gone => return false,
        }
    }
}

/// How much output the read loop has taken from the terminal, and how much of it has been ingested.
///
/// The two differ by what is waiting in the read queue and by the batch the read loop is still
/// filling, which together are at most [`READ_QUEUE_DEPTH`] batches and one more. On a busy machine
/// that is seconds of parsing: bytes that have left the terminal and have not yet reached any
/// attachment.
#[derive(Clone, Debug)]
struct ReadProgress {
    /// Bytes the read loop has taken from the terminal. A read and its count are one step under
    /// this lock; see [`ReadCounter::read`].
    read: Arc<Mutex<u128>>,
    /// Bytes the session has ingested, counted once each batch has been handed to every attachment.
    /// The ingestion owns the sending side, so this ends when the ingestion does.
    ingested: tokio::sync::watch::Receiver<u128>,
    /// The pauses this host's own tests arm inside a closure's drain.
    #[cfg(feature = "testing")]
    pauses: Arc<RuntimePauses>,
}

impl ReadProgress {
    /// Returns the read loop's side of this count.
    fn counter(&self) -> ReadCounter {
        ReadCounter {
            read: Arc::clone(&self.read),
            #[cfg(feature = "testing")]
            pauses: Arc::clone(&self.pauses),
        }
    }

    /// Waits until every byte read so far has been ingested.
    ///
    /// What is read after the measure is taken is not waited for. Nothing here waits for a client:
    /// ingesting hands each attachment its output and never waits for one to take it. What this
    /// waits for is the worker's own parsing, of a queue whose depth bounds it. An ingestion that
    /// has ended will ingest nothing more, and the wait ends with it.
    async fn ingested_what_was_read(&self) {
        let read = *self
            .read
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut ingested = self.ingested.clone();
        let _ = ingested.wait_for(|ingested| *ingested >= read).await;
    }
}

/// The read loop's side of [`ReadProgress`].
struct ReadCounter {
    read: Arc<Mutex<u128>>,
    #[cfg(feature = "testing")]
    pauses: Arc<RuntimePauses>,
}

impl ReadCounter {
    /// Reads what the terminal has and counts it, as one step.
    ///
    /// A closure measures what has been read under the same lock, so a read that returned output
    /// is either in that measure or began after it was taken: nothing can have left the terminal
    /// uncounted while a closure decided what it waits for. The read itself never waits, because
    /// the terminal is opened to answer rather than wait, so a measure waits here for one read at
    /// the most.
    fn read(&self, reader: &mut dyn std::io::Read, buffer: &mut [u8]) -> std::io::Result<usize> {
        let mut read = self
            .read
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let result = reader.read(buffer);
        if let Ok(taken) = result
            && taken > 0
        {
            #[cfg(feature = "testing")]
            self.pauses.after_read();
            // Pending reads can extend beyond the last representable session
            // cursor before ingestion refuses the overflowing batch.
            *read += taken as u128;
        }
        result
    }
}

/// Collect nonblocking reads into bounded batches. Count each byte before sending
/// it, even when the channel must wait for the parser.
fn read_terminal(
    mut reader: impl crate::pty::OutputReader,
    buffer: &mut [u8],
    privacy: &crate::history::ReadPrivacy,
    counter: &ReadCounter,
    output: &mpsc::Sender<ReadEvent>,
    mut wait: impl FnMut() -> crate::pty::Room,
) {
    let mut filled = 0;
    let mut mark = privacy.mark();
    loop {
        // ConPTY may collect a pending read or return the rest of its buffer.
        // Both belong to the read that started under the previous mark.
        let current = if reader.continues_read() {
            mark
        } else {
            privacy.mark()
        };
        if filled > 0 && mark != current {
            if output
                .blocking_send(ReadEvent::Bytes(buffer[..filled].to_vec(), mark))
                .is_err()
            {
                return;
            }
            filled = 0;
            continue;
        }
        mark = current;
        let blocked = match counter.read(&mut reader, &mut buffer[filled..]) {
            Ok(0) => break,
            Ok(taken) => {
                filled += taken;
                if filled < buffer.len() {
                    continue;
                }
                false
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => true,
            Err(_) => break,
        };
        if filled > 0 {
            if output
                .blocking_send(ReadEvent::Bytes(buffer[..filled].to_vec(), mark))
                .is_err()
            {
                return;
            }
            filled = 0;
        }
        if blocked && wait() == crate::pty::Room::Gone {
            break;
        }
    }
    if filled > 0 {
        let _ = output.blocking_send(ReadEvent::Bytes(buffer[..filled].to_vec(), mark));
    }
    let _ = output.blocking_send(ReadEvent::Ended);
}

#[cfg(test)]
mod output_reads;

/// The pauses this host's own tests arm inside a closure's drain and inside an observation of the
/// session's processes. Compiled away in every shipped build.
///
/// A test cannot otherwise stand in the two moments a closure's drain turns on: a read that has
/// returned and is not yet counted, and the end of the drain period, just before what has been
/// read is measured. Nor can it stand while the supervision is reading the processes the session
/// owns, which is the moment a keystroke's deadline is most exposed to a lock held for the
/// duration of a reading.
#[cfg(feature = "testing")]
#[derive(Debug, Default)]
struct RuntimePauses {
    /// Where the read loop says it has arrived after a read, and what lets it go on.
    after_read: Mutex<
        Option<(
            tokio::sync::oneshot::Sender<()>,
            std::sync::mpsc::Receiver<()>,
        )>,
    >,
    /// Where a closure says its drain period has ended, and the instant it ended at.
    drain_ended: Mutex<Option<tokio::sync::oneshot::Sender<Instant>>>,
    /// Where the supervision says it is reading the session's processes, and what lets it go on.
    in_observation: Mutex<
        Option<(
            tokio::sync::oneshot::Sender<()>,
            std::sync::mpsc::Receiver<()>,
        )>,
    >,
    /// Where the read loop says the write of a batch to the spool has ended, before it takes the
    /// session for the discard that write left owed, and what lets it go on.
    after_spool_write: Mutex<
        Option<(
            tokio::sync::oneshot::Sender<()>,
            tokio::sync::oneshot::Receiver<()>,
        )>,
    >,
    /// Where the recogniser's timer says its deadline has passed, and what lets it go on to
    /// forward what it held.
    at_timer_deadline: Mutex<
        Option<(
            tokio::sync::oneshot::Sender<()>,
            tokio::sync::oneshot::Receiver<()>,
        )>,
    >,
}

#[cfg(feature = "testing")]
impl RuntimePauses {
    /// Waits at the pause after a read, where one is armed.
    fn after_read(&self) {
        let armed = self
            .after_read
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some((arrived, go)) = armed {
            let _ = arrived.send(());
            let _ = go.recv();
        }
    }

    /// Waits at the pause inside an observation, where one is armed.
    fn in_observation(&self) {
        let armed = self
            .in_observation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some((arrived, go)) = armed {
            let _ = arrived.send(());
            let _ = go.recv();
        }
    }

    /// Waits at the pause after the write of a batch to the spool has ended, where one is armed.
    async fn after_spool_write(&self) {
        let armed = self
            .after_spool_write
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some((arrived, go)) = armed {
            let _ = arrived.send(());
            let _ = go.await;
        }
    }

    /// Waits at the pause the recogniser's timer takes when its deadline has passed, where one is
    /// armed.
    async fn at_timer_deadline(&self) {
        let armed = self
            .at_timer_deadline
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some((arrived, go)) = armed {
            let _ = arrived.send(());
            let _ = go.await;
        }
    }

    /// Says that a closure's drain period has ended, and when, where that is being watched for.
    fn drain_ended(&self) {
        let armed = self
            .drain_ended
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(ended) = armed {
            let _ = ended.send(Instant::now());
        }
    }
}

/// The terminal's writer with a record of what it wrote, for this host's own tests.
#[cfg(feature = "testing")]
struct RecordingWriter {
    inner: Box<dyn std::io::Write + Send>,
    log: Arc<crate::testing::TerminalWrites>,
}

#[cfg(feature = "testing")]
impl std::io::Write for RecordingWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if self.log.is_failing() {
            return Err(std::io::ErrorKind::BrokenPipe.into());
        }
        let written = self.inner.write(bytes)?;
        self.log.record(&bytes[..written]);
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// Runs work that waits on a lock or on the disk on a thread the executor can do without.
///
/// A task that blocks its worker thread in a commit, or in the wait for a lock a commit holds,
/// takes a thread from everything else on that runtime, the recogniser's timer among it. On a
/// multi-threaded runtime the worker hands what it was running to another thread before it blocks;
/// on any other the work runs where it is.
pub(crate) fn off_the_executor<R>(work: impl FnOnce() -> R) -> R {
    let several = tokio::runtime::Handle::try_current().is_ok_and(|runtime| {
        runtime.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread
    });
    if several {
        tokio::task::block_in_place(work)
    } else {
        work()
    }
}

/// Takes the session. When something else holds it, the wait is made off the executor.
pub(crate) fn lock_session(
    session: &Mutex<Session>,
) -> std::sync::LockResult<MutexGuard<'_, Session>> {
    #[cfg(debug_assertions)]
    crate::input_domain::assert_not_held("a wait for the session");
    match session.try_lock() {
        Ok(guard) => Ok(guard),
        Err(std::sync::TryLockError::Poisoned(poisoned)) => Err(poisoned),
        Err(std::sync::TryLockError::WouldBlock) => off_the_executor(|| session.lock()),
    }
}

/// Takes the session when nobody holds it, and never waits.
pub(crate) fn try_lock_session(session: &Mutex<Session>) -> Option<MutexGuard<'_, Session>> {
    match session.try_lock() {
        Ok(guard) => Some(guard),
        Err(std::sync::TryLockError::WouldBlock) => None,
        Err(std::sync::TryLockError::Poisoned(_)) => panic!("the session lock is not poisoned"),
    }
}

/// Takes a lock, waiting for it until `until` and no longer. The tries are a fixed step apart, so
/// a lock that is free is taken at once, even when `until` has passed, and one that is not is
/// looked at about every [`crate::published::TAKE_STEP`] until `until` has passed.
///
/// The wait blocks its thread, so it is made off the executor.
pub(crate) fn lock_until<T>(
    lock: &Mutex<T>,
    until: Instant,
) -> std::sync::LockResult<Option<MutexGuard<'_, T>>> {
    loop {
        match lock.try_lock() {
            Ok(guard) => return Ok(Some(guard)),
            Err(std::sync::TryLockError::Poisoned(poisoned)) => {
                return Err(std::sync::PoisonError::new(Some(poisoned.into_inner())));
            }
            Err(std::sync::TryLockError::WouldBlock) => {}
        }
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(None);
        }
        std::thread::sleep(left.min(crate::published::TAKE_STEP));
    }
}

/// Where batches for the terminal's writer are handed over, and who is told they were.
///
/// Whoever holds the input domain takes what it has queued and sends it here before letting the
/// domain go, so the order bytes reach the terminal in is the order they were accepted in.
#[derive(Clone, Debug)]
struct Sink {
    input: mpsc::UnboundedSender<Carried>,
    /// Woken when something new is held and the recogniser's timer has to look again.
    wake: Arc<Notify>,
    /// What tells the supervision that a process this session owns can have appeared.
    activity: Arc<crate::lifecycle::Activity>,
    /// What settles a batch that no writer will take.
    unwritten: Unwritten,
}

impl Sink {
    /// Hands batches the input domain's queue let go of to the terminal's writer.
    ///
    /// Only the flushes call it, with what [`InputDomain::take_pending`] returned, so every batch
    /// the writer is handed has come through the domain's queue. That queue is where a published
    /// fence holds back the input behind it, and a batch handed over any other way could reach the
    /// terminal ahead of its fence.
    fn send(&self, batches: Vec<Carried>) {
        let sent = !batches.is_empty();
        for batch in batches {
            // A writer that has ended takes nothing more. What it cannot take is given back here,
            // as the writer gives back a batch it drops.
            if let Err(mut unsent) = self.input.send(batch) {
                // Nothing of it was written, and the one who waits for it is told so.
                unsent.0.settle(Delivered::Cut { delivered: 0 });
                self.unwritten.give_back(unsent.0);
            }
        }
        // A new held prefix needs the timer to look again, and the permit has to survive the
        // moment between the timer reading "no deadline" and beginning to wait. Waking whoever is
        // already waiting is not enough: the timer that has just read an empty deadline is not
        // waiting yet, and a notice it missed would leave a lone Escape waiting for the next
        // keystroke, which is the one thing section 8 says it must never do. There is exactly one
        // consumer of this signal, so storing a permit for it is what this needs.
        self.wake.notify_one();
        if sent {
            // Input the session accepted is how a process it owns usually starts, so the
            // supervision looks at the boundary shortly after this rather than on a clock.
            self.activity.note();
        }
    }

    /// Takes what the domain has queued and sends it, in one hold of the domain.
    fn flush(&self, domain: &crate::input_domain::InputShared) {
        let mut input = domain.lock();
        self.send(input.take_pending());
        // The pump tops the lane's window up at every wake: it is the one task that is sure to
        // run after the writer has dropped what it was done with.
        input.top_up();
    }
}

/// What settles a batch that no writer will write: the debt it carries gives back the places it
/// was charged in the room, and, for one of the host's own answers, the count of answers that did
/// not reach the application is kept here.
#[derive(Clone, Debug)]
struct Unwritten {
    /// The bytes of answers queued for the terminal and neither written nor dropped.
    unwritten_replies: Arc<std::sync::atomic::AtomicUsize>,
    /// How many answers the writer has dropped.
    dropped_replies: Arc<std::sync::atomic::AtomicU64>,
}

impl Unwritten {
    /// Settles `carried`, which no writer will write, as the writer settles one it drops.
    fn give_back(&self, carried: Carried) {
        use std::sync::atomic::Ordering;

        let batch = &carried.batch;
        if matches!(batch, InputBatch::Reply { .. }) {
            // Counted before the room goes back, as the writer does: a reader of the counts that
            // sees nothing owed has to see the drop that settled it.
            self.dropped_replies.fetch_add(1, Ordering::AcqRel);
            release(&self.unwritten_replies, batch.len());
        }
        drop(carried);
    }
}

/// Settles every batch still waiting in `receiver`, which no writer will write now.
///
/// The channel is closed first: a batch sent after this finds nobody to take it, and the sender
/// gives it back itself. The loop ends when the channel says that it is disconnected and not at
/// its first empty read: a sender that passed the closed check before the close has counted its
/// batch and may not have put it in the channel yet, which the channel reports as empty until the
/// batch is there.
fn give_back_unwritten(receiver: &mut mpsc::UnboundedReceiver<Carried>, unwritten: &Unwritten) {
    receiver.close();
    loop {
        match receiver.try_recv() {
            Ok(mut carried) => {
                // The writer has ended, so nothing of what is left was written.
                carried.settle(Delivered::Cut { delivered: 0 });
                unwritten.give_back(carried);
            }
            Err(mpsc::error::TryRecvError::Empty) => std::thread::yield_now(),
            Err(mpsc::error::TryRecvError::Disconnected) => break,
        }
    }
}

/// The tasks a runtime started, which end when the runtime is dropped.
///
/// Each of them holds a clone of something the runtime owns, the session and its journal among
/// it. The paste timer and the pump have no end of their own, and the other two end only when the
/// terminal or the session has ended, which a session nobody closes never does. Dropping a handle
/// to a task leaves it running, so the runtime keeps their abort
/// handles and lets go of them here: nothing is waited for, and a task that is in the middle of
/// work it began without a wait finishes that work before the abort reaches it.
#[derive(Debug, Default)]
struct OwnedTasks(Vec<tokio::task::AbortHandle>);

impl Drop for OwnedTasks {
    fn drop(&mut self) {
        for task in &self.0 {
            task.abort();
        }
    }
}

/// A running session and the tasks around it.
#[derive(Debug)]
pub struct SessionRuntime {
    /// Ended with the runtime, so a closed session's files are not held open by a task that has
    /// nothing left to serve.
    tasks: OwnedTasks,
    session: Arc<Mutex<Session>>,
    /// What a keystroke touches, which is taken after the session and never before it.
    domain: Arc<crate::input_domain::InputShared>,
    /// The session's summary as it was last published, outside the session's lock.
    published: Arc<crate::published::PublishedSummary>,
    /// The machine's own continuous clock, shared with the writer and with whatever else in this
    /// process decides whether a forwarded deadline has passed. One reading of one clock answers
    /// the same question at both boundaries.
    shared_clock: Arc<dyn kr_ipc::clock::SharedClock>,
    sink: Sink,
    closed: Arc<Notify>,
    fence: Arc<std::sync::atomic::AtomicU64>,
    /// How far ingestion is behind the terminal, which the closure waits out.
    progress: ReadProgress,
    /// The instants of the session's acquisitions along a keystroke's path, which the input
    /// measurement records and nothing else does.
    trace: crate::trace::Shared,
    /// Held by the supervision from the moment it copies out what an observation of the session's
    /// processes works on until it has put the result back, and taken by each step of a closure
    /// that observes them. A closure step then falls wholly before or wholly after an observation,
    /// as it did when the observation kept the session: a process a reading found is in the record
    /// before the step that stops what the record names.
    observing: Arc<tokio::sync::Mutex<()>>,
    /// The epochs whose batches the writer dropped at their authority's deadline. The service
    /// takes the receiving end once and ends each lease from a task of its own: the writer never
    /// waits for the session.
    epoch_expiry: std::sync::Mutex<Option<tokio::sync::mpsc::UnboundedReceiver<u64>>>,
}

impl SessionRuntime {
    /// Takes the receiving end of the epochs whose batches the writer dropped at their deadline.
    /// There is one, and a second call finds it taken.
    pub fn take_epoch_expiry(&self) -> Option<tokio::sync::mpsc::UnboundedReceiver<u64>> {
        self.epoch_expiry
            .lock()
            .expect("the expiry channel is not poisoned")
            .take()
    }

    /// Starts the reader, the writer and the timers around an already launched session.
    ///
    /// `shared_clock` is the machine's own continuous clock, which is the clock a forwarded
    /// authority deadline is expressed on. The writer holds it because the writer is the last
    /// boundary before the application: a batch waiting there for a terminal to take it has to be
    /// measured against the authority that admitted it, not against the authority that held when
    /// it was queued.
    ///
    /// # Errors
    ///
    /// Returns an error when the terminal's reader or writer cannot be taken.
    pub fn start(
        session: Session,
        shared_clock: Arc<dyn kr_ipc::clock::SharedClock>,
    ) -> Result<Self> {
        Self::start_and_say_if_the_shell_ended(session, shared_clock)
            .map_err(|failure| failure.error)
    }

    /// Starts the runtime as [`Self::start`] does, and says of a start that fails whether the
    /// root shell the session had launched is known to have ended.
    fn start_and_say_if_the_shell_ended(
        mut session: Session,
        shared_clock: Arc<dyn kr_ipc::clock::SharedClock>,
    ) -> std::result::Result<Self, StartFailure> {
        // The shell is already launched, and a session that cannot take its terminal has nothing
        // that will close it: it is ended here, so the failure this returns is never reported while
        // the shell it started is still running.
        let (reader, writer) = match session
            .check_output(0)
            .and_then(|()| session.output_reader())
            .and_then(|reader| session.input_writer().map(|writer| (reader, writer)))
        {
            Ok(taken) => taken,
            Err(error) => {
                let shell_ended = session.end_launched_shell(SHELL_END_BOUND);
                return Err(StartFailure { error, shell_ended });
            }
        };
        // The session's time contract, which the writer reads UTC through when a batch carries a
        // UTC end.
        let writer_time = Arc::clone(session.time());
        // What the host owes the application is bounded by what has been *written*, not by what is
        // waiting in the session, because the session hands its queue over on every flush.
        let input_waiter = session.input_waiter();
        let output_waiter = session.output_waiter();
        // The boundary the writer and the lease share. What is inside it is the fence, one write
        // that refuses to wait, and the accounting for what that write sent; the waiting for the
        // terminal is outside it. A lease change takes the same boundary, so a write cannot begin
        // after the lease it belongs to has ended, and the count of what that lease left behind
        // cannot be taken while a write of its own is part way through.
        let domain = session.input();
        let published = session.published();
        let (
            gate,
            dropped_replies,
            unwritten_replies,
            queued_lease,
            delivered_paste_open,
            lease_change_queued,
            fence,
            terminal_gone,
        ) = {
            let input = domain.lock();
            let writer = input.writer();
            (
                Arc::clone(&writer.gate),
                Arc::clone(&writer.dropped_replies),
                Arc::clone(&writer.unwritten_replies),
                Arc::clone(&writer.queued_lease_bytes),
                Arc::clone(&writer.delivered_paste_open),
                Arc::clone(&writer.lease_change_queued),
                // What the writer compares every batch against. A takeover, a release, a detach or
                // a close moves the lease epoch, and this is how that reaches bytes already handed
                // over. The input domain owns it, because it publishes the change in the same
                // breath as making it, which is what lets the bytes that lease left behind be
                // counted once it can no longer be writing them.
                Arc::clone(&writer.input_fence),
                // Set when the writer ends. A terminal that will take nothing more is one this
                // session cannot accept input for, and saying so is better than acknowledging
                // bytes nothing writes.
                Arc::clone(&writer.terminal_gone),
            )
        };
        #[cfg(feature = "testing")]
        let terminal_writes = Arc::clone(&domain.lock().writer().terminal_writes);
        #[cfg(feature = "testing")]
        let writer_hold = Arc::clone(&domain.lock().writer().writer_hold);
        #[cfg(feature = "testing")]
        let drop_hold = Arc::clone(&domain.lock().writer().drop_hold);
        let paste_ended_at_a_drop = Arc::clone(&domain.lock().writer().paste_ended_at_a_drop);
        #[cfg(feature = "testing")]
        let writer: Box<dyn std::io::Write + Send> = Box::new(RecordingWriter {
            inner: writer,
            log: Arc::clone(&terminal_writes),
        });
        let mut writer = writer;
        // Input this session accepted and output it produced are what ask the supervision to look
        // at the boundary, and the adoption watch at the terminal's foreground; neither is proof
        // that a process started, and [`crate::lifecycle`] says what a session whose application
        // works in silence leaves out. Nothing here is on a clock that an idle session pays for.
        // The mark is the session's own, because a command its shell's integration reports
        // starting is marked there.
        let read_privacy = session.read_privacy().clone();
        let activity = session.activity();
        let idle_sweep = session.idle_sweep();
        // The pump decides when to look at the lane on the lane's own clock.
        let pump_clock = session.lane_clock();
        let trace = crate::trace::LockTrace::shared();
        session.record_into(trace.clone());
        let session = Arc::new(Mutex::new(session));
        let (input_sender, mut input_receiver) =
            mpsc::unbounded_channel::<crate::input_room::Carried>();
        // Bounded on purpose. Section 9 says a slow *client* must never hold the read loop, and it
        // also says the worker honours the operating system's own backpressure when parsing itself
        // cannot keep up, and never drops parser input. A bounded handoff does both: clients are
        // decoupled by their own queues, and a worker that cannot ingest stops reading rather than
        // growing without limit or discarding bytes.
        let (output_sender, mut output_receiver) = mpsc::channel::<ReadEvent>(READ_QUEUE_DEPTH);
        let (ingested_sender, ingested) = tokio::sync::watch::channel(0_u128);
        let progress = ReadProgress {
            read: Arc::new(Mutex::new(0)),
            ingested,
            #[cfg(feature = "testing")]
            pauses: Arc::default(),
        };
        let counter = progress.counter();
        let observing = Arc::new(tokio::sync::Mutex::new(()));
        let wake = Arc::new(Notify::new());
        let closed = Arc::new(Notify::new());
        let unwritten = Unwritten {
            unwritten_replies: Arc::clone(&unwritten_replies),
            dropped_replies: Arc::clone(&dropped_replies),
        };
        let sink = Sink {
            input: input_sender,
            wake,
            activity: Arc::clone(&activity),
            unwritten: unwritten.clone(),
        };

        std::thread::spawn(move || {
            let mut buffer = vec![0_u8; 64 * 1024];
            read_terminal(
                reader,
                &mut buffer,
                &read_privacy,
                &counter,
                &output_sender,
                || match &output_waiter {
                    Some(waiter) => waiter.wait(READ_WAIT),
                    None => {
                        std::thread::sleep(READ_RETRY);
                        crate::pty::Room::NotYet
                    }
                },
            );
        });

        let writer_fence = Arc::clone(&fence);
        let writer_gate = Arc::clone(&gate);
        let writer_unwritten = unwritten;
        let writer_dropped_replies = Arc::clone(&dropped_replies);
        let writer_unwritten_replies = Arc::clone(&unwritten_replies);
        let writer_lease = Arc::clone(&queued_lease);
        let writer_paste_open = Arc::clone(&delivered_paste_open);
        let writer_lease_change = Arc::clone(&lease_change_queued);
        let writer_gone = Arc::clone(&terminal_gone);
        let writer_clock = Arc::clone(&shared_clock);
        let (epoch_expired, epoch_expiry) = tokio::sync::mpsc::unbounded_channel::<u64>();
        #[cfg(feature = "testing")]
        let writer_log = Arc::clone(&terminal_writes);
        std::thread::spawn(move || {
            use std::sync::atomic::Ordering;

            // Set on every way out of the loop below. The writer ends for one reason - a terminal
            // that will take nothing more - and from then on this session refuses input rather than
            // acknowledging bytes nothing will write.
            let _ended = TerminalEnded(writer_gone);

            // What the application is actually inside, which is the only thing that decides
            // whether it needs a paste terminator. The framer says what the accepted stream means;
            // a batch this writer never wrote never happened to the application.
            let mut last_fence = writer_fence.load(Ordering::Acquire);
            // The epoch of the lease whose batch this writer last dropped at its authority's
            // deadline. Leases are numbered upward, so one epoch is all it ever needs to hold.
            let mut dropped_epoch: Option<u64> = None;
            while let Some(mut carried) = input_receiver.blocking_recv() {
                // What this batch holds in the room is given back however the writer is done with
                // it: by the bytes the terminal takes as they are written, and for the rest when
                // this goes out of scope with the debt it carries, whether the batch was written
                // whole, dropped as stale or expired, abandoned part way, or the writer ended. The
                // guard of its write goes after the debt, with the batch.
                let mut debt = carried.debt.take();
                // Who waits to be told what became of this batch, if anyone. Every place below that
                // is done with the batch before its first byte, or after some of it, tells them,
                // except the exit of the writer when it cannot write the end of a paste. A batch
                // that is dropped with no word says nothing, and the one who waits reads that as
                // not known.
                let mut settled = carried.settled.take();
                let batch = &carried.batch;
                #[cfg(feature = "testing")]
                writer_hold.stand();
                #[cfg(feature = "testing")]
                writer_log.of_a_lease(false);
                if matches!(batch, InputBatch::LeaseChanged) {
                    writer_lease_change.store(false, Ordering::Release);
                }
                let fence = writer_fence.load(Ordering::Acquire);
                // A lease has ended. Before anything from the next one reaches the application, a
                // paste the old lease started and never finished is closed, so the next actor's
                // input never lands inside somebody else's paste (KR-REQ-08.64). The terminator is
                // this writer's own correction and is never fenced: it is the one thing that can
                // end a paste nothing else is going to end.
                if fence != last_fence {
                    last_fence = fence;
                    if writer_paste_open.swap(0, Ordering::AcqRel) != 0
                        && !insist(
                            &mut writer,
                            crate::input::PASTE_END,
                            input_waiter.as_ref(),
                            &writer_gate,
                        )
                    {
                        break;
                    }
                }
                let (epoch, bytes, transition, authority_deadline, authority_utc_deadline) =
                    match &batch {
                        InputBatch::Lease {
                            epoch,
                            bytes,
                            paste,
                            authority_deadline_boot_ms,
                            authority_utc_deadline_ms,
                        } => (
                            Some(*epoch),
                            bytes.as_slice(),
                            paste.clone(),
                            *authority_deadline_boot_ms,
                            *authority_utc_deadline_ms,
                        ),
                        InputBatch::Reply { bytes, .. } => (
                            None,
                            bytes.as_slice(),
                            PasteTransition::default(),
                            // The host's own answer to a question the application asked belongs to the
                            // application, not to any caller's grant, so no grant's expiry withholds
                            // it. Its own deadline is the response lane's, looked at below.
                            None,
                            None,
                        ),
                        InputBatch::LeaseChanged => continue,
                    };
                #[cfg(feature = "testing")]
                writer_log.of_a_lease(epoch.is_some());
                // Stale keystrokes are dropped here rather than written. A takeover that only
                // stopped *new* input would still let the previous holder's last keystrokes land in
                // the new holder's command line. The host's own answer to a query the application
                // asked is not a keystroke and is never dropped: nothing else can supply it.
                if epoch.is_some_and(|epoch| epoch < fence) {
                    // Only the room is given back, by `debt` as this goes out of scope. The lease's
                    // own share was taken by the lease change that made these bytes stale, and
                    // reported there as discarded.
                    settle(settled.take(), Delivered::Cut { delivered: 0 });
                    continue;
                }
                let lease_epoch = epoch.unwrap_or_default();
                // After the first drop of an epoch nothing later of it is written, whatever that
                // batch's own deadline: a batch that was dropped leaves a gap in what the person
                // typed, and the application would get the end of it without its beginning. The
                // bytes stay in the lease's count, which the end of the epoch, asked for when the
                // first batch was dropped, reports. The fence is the epoch's own: the next epoch's
                // first batch is written.
                if epoch.is_some() && dropped_epoch == Some(lease_epoch) {
                    settle(settled.take(), Delivered::Cut { delivered: 0 });
                    continue;
                }
                // The response lane's deadline for an answer, when this batch is one. It is looked
                // at before every attempt to write until the first byte has reached the
                // application, so an answer that waits for room in the terminal is dropped once it
                // has lapsed, and one that has begun is finished: half an answer is worse than
                // either.
                let lane_deadline = match &batch {
                    InputBatch::Reply { expires_at_ms, .. } => *expires_at_ms,
                    _ => None,
                };
                let is_reply = matches!(batch, InputBatch::Reply { .. });
                // A second fence, independent of the lease's. The lease says who may write; this
                // says how long what they wrote stays admissible. A batch the session accepted a
                // moment before its caller's grant ran out can wait here, for the terminal and for
                // an application that is not reading, and the grant can end while it waits. No
                // piece of such a batch is offered to the terminal after the deadline. The one
                // thing that still goes is the rest of a paste delimiter whose first bytes are
                // already with the application: half a delimiter is what an abandoned batch can
                // never leave behind, because the next actor's input would complete it.
                let expired = |clock: &dyn kr_ipc::clock::SharedClock| {
                    let boot_passed = || {
                        authority_deadline
                            .is_some_and(|deadline| clock.boot_elapsed_ms() >= deadline)
                    };
                    boot_passed()
                        || authority_utc_deadline.is_some_and(|deadline| {
                            writer_time.check_utc_deadline(deadline)
                                != crate::action::time::UtcDeadline::Ahead
                                // What the look answers rests on readings taken before it, and it
                                // can stand on storage: the continuous clock is read again once it
                                // has answered.
                                || boot_passed()
                        })
                };
                if expired(writer_clock.as_ref()) {
                    // Only a lease batch carries an authority deadline. The bytes are not written,
                    // and they are not forgotten: the lease has not moved, so its count still
                    // holds them, and its end, which is asked for here, reports them as what it
                    // discarded to the view that typed them or, when that view has no stream
                    // left, to whoever takes the keys next. The room goes back as this goes out of
                    // scope. Nothing of this batch was written, and the one who waits for it is told
                    // so before the writer does anything else, the break below included.
                    settle(settled.take(), Delivered::Cut { delivered: 0 });
                    dropped_epoch = Some(lease_epoch);
                    let _ = epoch_expired.send(lease_epoch);
                    #[cfg(feature = "testing")]
                    drop_hold.stand();
                    // A paste an earlier batch of this epoch opened stays open at the application
                    // while the batch that was to close it is not written, so it is ended here,
                    // before anything else is written.
                    if !end_the_open_paste_of(
                        &writer_paste_open,
                        &paste_ended_at_a_drop,
                        lease_epoch,
                        &mut writer,
                        input_waiter.as_ref(),
                        &writer_gate,
                    ) {
                        break;
                    }
                    continue;
                }
                // Written in pieces, with the fence looked at before each one, so that a
                // takeover reaches this writer between pieces rather than behind a whole batch.
                let delivered_so_far = std::cell::Cell::new(0_usize);
                let (delivered, delivery) = write_batch(
                    &mut Terminal {
                        writer: &mut writer,
                        room: input_waiter.as_ref(),
                    },
                    bytes,
                    &transition,
                    &writer_gate,
                    &LeaseFence {
                        epoch,
                        published: &writer_fence,
                    },
                    &mut || {
                        expired(writer_clock.as_ref())
                            || answer_lapsed(
                                lane_deadline,
                                delivered_so_far.get(),
                                writer_clock.boot_elapsed_ms(),
                            )
                    },
                    &mut |written| {
                        // Released only once the application has it. Until then it is owed.
                        if let Some(debt) = debt.as_mut() {
                            debt.written(written);
                        }
                        if is_reply {
                            release(&writer_unwritten_replies, written);
                        }
                        // The lease's share only while these bytes are still the current lease's.
                        // The epoch travels with the count, so a lease change that happened while
                        // this write was in the terminal leaves nothing here to subtract from.
                        if epoch.is_some() {
                            writer_lease.release(lease_epoch, written);
                        }
                        // What the application's framing is, published as each piece reaches it
                        // rather than once the batch is done. A batch is written in pieces with
                        // waits between them, and a takeover that arrived in one of those gaps
                        // would otherwise read framing from before the batch began and report that
                        // no paste was interrupted when one was. The value names the lease, so a
                        // later lease change cannot mistake this paste for its own.
                        delivered_so_far.set(delivered_so_far.get().saturating_add(written));
                        if let Some(open) = transition.after(delivered_so_far.get()) {
                            writer_paste_open.store(
                                if open {
                                    lease_epoch.saturating_add(1)
                                } else {
                                    0
                                },
                                Ordering::Release,
                            );
                        }
                    },
                );
                let _ = std::io::Write::flush(&mut writer);
                if delivery == Delivery::Gone {
                    // The terminal is gone, and how much of the batch it took before is not
                    // known. This goes out before the writer ends: a batch dropped with no word
                    // would say less.
                    settle(settled.take(), Delivered::Gone);
                    break;
                }
                // What the application's framing is now is decided by the delimiters that reached
                // it, whether or not the rest of the batch did. The callback above has published
                // every piece already; this is the whole batch's answer, which is the same one.
                if let Some(open) = transition.after(delivered) {
                    writer_paste_open.store(
                        if open {
                            lease_epoch.saturating_add(1)
                        } else {
                            0
                        },
                        Ordering::Release,
                    );
                }
                // Told after the flush and after the framing is published, so the one who waits
                // reads the terminal's state as this batch left it. Complete says the terminal took
                // every byte; an abandoned batch says how many it took, which is none when the
                // authority ran out while the batch waited for room.
                match delivery {
                    Delivery::Complete => settle(settled.take(), Delivered::Complete),
                    Delivery::Abandoned => settle(settled.take(), Delivered::Cut { delivered }),
                    Delivery::Gone => {}
                }
                if delivery == Delivery::Abandoned {
                    // The rest of the batch belongs to a lease that has ended, or to authority
                    // that has run out, so it is not written. What was delivered is what the
                    // application has, and a takeover reports the remainder as discarded.
                    let remainder = bytes.len().saturating_sub(delivered);
                    // Counted before the bytes stop being owed, which they do when `debt` goes out of
                    // scope: a reader of the two counts that sees nothing owed has to see the drop
                    // that settled it.
                    if lane_deadline.is_some() && delivered == 0 {
                        writer_dropped_replies.fetch_add(1, Ordering::AcqRel);
                    }
                    if is_reply {
                        release(&writer_unwritten_replies, remainder);
                    }
                    // A lease change has already taken the count of its bytes, this remainder
                    // with them. When the lease has not moved the batch was abandoned because its
                    // authority ended: the remainder stays in the lease's count, and the lease's
                    // end, asked for here, reports it as discarded.
                    if epoch.is_some() && lease_epoch >= writer_fence.load(Ordering::Acquire) {
                        dropped_epoch = Some(lease_epoch);
                        let _ = epoch_expired.send(lease_epoch);
                        #[cfg(feature = "testing")]
                        drop_hold.stand();
                        // What reached the application is what it has, delimiters included: a
                        // paste that the delivered part of this batch or an earlier one opened is
                        // ended here, behind the delivered part and before anything else.
                        if !end_the_open_paste_of(
                            &writer_paste_open,
                            &paste_ended_at_a_drop,
                            lease_epoch,
                            &mut writer,
                            input_waiter.as_ref(),
                            &writer_gate,
                        ) {
                            break;
                        }
                    }
                }
            }
            // The terminal will take nothing more, so what is still waiting in the channel is never
            // written. Its places in the room go back as the writer gives back a batch it drops.
            give_back_unwritten(&mut input_receiver, &writer_unwritten);
        });

        let mut runtime = Self {
            tasks: OwnedTasks::default(),
            session: Arc::clone(&session),
            domain: Arc::clone(&domain),
            published: Arc::clone(&published),
            shared_clock: Arc::clone(&shared_clock),
            sink: sink.clone(),
            closed: Arc::clone(&closed),
            fence: Arc::clone(&fence),
            progress: progress.clone(),
            trace: trace.clone(),
            observing: Arc::clone(&observing),
            epoch_expiry: std::sync::Mutex::new(Some(epoch_expiry)),
        };

        let monitor_activity = Arc::clone(&activity);
        #[cfg(feature = "testing")]
        let timer_pauses = Arc::clone(&progress.pauses);
        // The reader and the monitor can both initiate a close. Share their
        // fence and drain machinery without retaining the owning task handles.
        let monitor = Arc::new(SessionRuntime {
            tasks: OwnedTasks::default(),
            session: Arc::clone(&session),
            domain: Arc::clone(&domain),
            published: Arc::clone(&published),
            shared_clock: Arc::clone(&shared_clock),
            sink: sink.clone(),
            closed: Arc::clone(&closed),
            fence: Arc::clone(&fence),
            progress,
            trace: trace.clone(),
            observing: Arc::clone(&observing),
            epoch_expiry: std::sync::Mutex::new(None),
        });
        let ingest = Arc::clone(&monitor);
        let task = tokio::spawn(async move {
            while let Some(event) = output_receiver.recv().await {
                match event {
                    ReadEvent::Bytes(bytes, mark) => {
                        // Something in this session is running. Whatever it is may be a process
                        // that was not there at the last observation.
                        ingest.sink.activity.note();
                        let length = bytes.len() as u128;
                        // The batch is recorded with the session held, and what is recorded can
                        // include a host event committed to the journal. That wait is made on a
                        // thread the executor can do without, so it takes nothing from the
                        // recogniser's timer.
                        let owed = off_the_executor(|| {
                            let mut acquisition = ingest.trace.acquisition(Site::Ingest);
                            if let Ok(mut session) = ingest.session.lock() {
                                acquisition.held();
                                let Ok((_, owed)) =
                                    session.ingest_output_deferring_the_spool(&bytes, mark)
                                else {
                                    // No byte of this batch was consumed. Fence input before
                                    // releasing the session, then use the normal stop and drain.
                                    let (_, gate) = ingest
                                        .close_locked(&mut session, ClosureReason::WorkerCrash);
                                    return Err(gate);
                                };
                                // Nothing else is waiting, so the terminal has gone quiet and the
                                // screen is settled. The engine holds the last scalar of a run back
                                // in case a combining mark follows it, and this is what releases
                                // it.
                                if output_receiver.is_empty() {
                                    session.quiesce_output();
                                }
                                // What the host owes the application goes back into its terminal
                                // input. An application that asked the terminal a question is
                                // waiting for the answer, and nothing else can supply it.
                                ingest.flush_input();
                                Ok(owed)
                            } else {
                                Ok(None)
                            }
                        });
                        let owed = match owed {
                            Ok(owed) => owed,
                            Err(gate) => {
                                gate.release();
                                break;
                            }
                        };
                        // The disk is waited for with the session let go, and on a thread for
                        // blocking work: a write to a disk that is busy with other work can take
                        // as long as the disk likes, and everything that needs the session, or
                        // the scheduler, would wait for it too. The output is in the session's
                        // resident window meanwhile, and the next batch is not taken until this
                        // one is written, so the spool receives the output in the order it came.
                        if let Some(write) = owed {
                            let writing_trace = ingest.trace.clone();
                            let watch = write.watch();
                            let made = tokio::task::spawn_blocking(move || {
                                let mut span = writing_trace.acquisition(Site::SpoolWrite);
                                let made = write.perform(&bytes);
                                span.held();
                                made
                            })
                            .await;
                            #[cfg(feature = "testing")]
                            ingest.progress.pauses.after_spool_write().await;
                            // A write that failed, or was lost with the thread that made it, left
                            // its settlement in the spool, and the session settles it. A discard
                            // of the retained output that met this write in flight left it owed
                            // and is made here, in the same hold, right after the write ended:
                            // the mark was set with the look at the write, so one that ended just
                            // after the look is seen, and the write is the only one in flight.
                            let failed = !matches!(made, Ok(true));
                            let discard_owed = watch.discard_deferred();
                            if failed || discard_owed {
                                off_the_executor(|| {
                                    if let Ok(mut session) = ingest.session.lock() {
                                        if failed {
                                            session.settle_spool_write();
                                        }
                                        if discard_owed {
                                            session.discard_history_if_owed();
                                        }
                                    }
                                });
                            }
                        }
                        // Every attachment has been handed this batch and the spool has it, so a
                        // closure recorded from here on follows it.
                        ingested_sender.send_modify(|ingested| *ingested += length);
                    }
                    ReadEvent::Ended => {
                        // The terminal is finished. Whether the root shell has ended is a separate
                        // question, answered by the child monitor: a descendant can hold the slave
                        // descriptor open after the shell exits, and a read error is not a death.
                        //
                        // Nothing more will arrive, so the screen settles now: the last character
                        // the engine held back for a mark that could have followed it goes to every
                        // attachment. The end is often queued straight behind the final output, and
                        // then the settling above, which waits for a quiet queue, never runs.
                        if let Ok(mut session) = lock_session(&ingest.session) {
                            session.quiesce_output();
                            ingest.flush_input();
                        }
                        ingest.closed.notify_waiters();
                        break;
                    }
                }
            }
        });
        runtime.tasks.0.push(task.abort_handle());

        // The root shell's status is watched independently of the terminal. An explicit exit, an
        // end of file at the root prompt and a crash all close the session, and KalaReach never
        // restarts the shell.
        let task = tokio::spawn(async move {
            let runtime = monitor;
            // Built here rather than by the caller: waiting for a child to end is the runtime's
            // own facility, and this is the task that does the waiting.
            let started = Instant::now();
            monitor_activity.anchor_beat(crate::lifecycle::wall_beat_start(started));
            let mut supervision =
                crate::lifecycle::Supervision::begin(monitor_activity, started, idle_sweep);
            // The shell is asked about once before anything is waited on, because the child signal
            // only reports what happens after it is open: a shell that ended in between is found
            // here instead. Nothing is observed on this first look; the boundary was recorded as it
            // was established.
            let mut wake = crate::lifecycle::Wake::Session;
            // One probe at a time. A reading that is still being taken is not asked for again,
            // whatever the cadence says: the platform is answering slowly, and a second question
            // would only wait beside the first.
            let mut probing: Option<
                tokio::task::JoinHandle<(
                    std::time::Instant,
                    crate::desktop::Probe,
                    crate::desktop::Sample,
                )>,
            > = None;
            loop {
                // The look this wake begins, which a test that must know the root shell has been
                // asked about waits to see end.
                #[cfg(feature = "testing")]
                let look = runtime.sink.activity.begin_look();
                // The set of processes the session owns is built up while it runs, on the cadence
                // [`crate::lifecycle`] describes: a process that starts and ends between two
                // observations is never recorded, and enumerating the boundary every time the
                // shell is asked about would cost more than the whole host is allowed to spend
                // while idle.
                //
                // They are read with the session let go. Reading them is a question to the kernel
                // about every process the session might own, and everything else that happens to
                // the session waits for the session meanwhile: a keystroke's write, the
                // recogniser's timer that forwards a held prefix at its deadline, the output the
                // application produces. A reading that kept the session would move a prefix's
                // deadline, or hold the prefix past it, by as long as the kernel took to answer.
                let mut observing = None;
                let observation = if wake == crate::lifecycle::Wake::Ownership {
                    observing = Some(runtime.observing.lock().await);
                    let copied = {
                        let mut acquisition = runtime.trace.acquisition(Site::SupervisionWake);
                        acquisition.note(SUPERVISION_COPIED_OUT);
                        lock_session(&runtime.session).ok().and_then(|session| {
                            acquisition.held();
                            session.begin_observation()
                        })
                    };
                    match copied {
                        // On a thread for blocking work: a host with one processor has one thread
                        // for the scheduler, and a reading made on it would hold the timer and
                        // the write up for as long as the kernel took, as holding the session did.
                        Some(mut observation) => {
                            let reading_trace = runtime.trace.clone();
                            #[cfg(feature = "testing")]
                            let pauses = Arc::clone(&runtime.progress.pauses);
                            tokio::task::spawn_blocking(move || {
                                #[cfg(feature = "testing")]
                                pauses.in_observation();
                                let mut reading = reading_trace.acquisition(Site::Observation);
                                observation.read();
                                reading.held();
                                observation
                            })
                            .await
                            .ok()
                        }
                        None => None,
                    }
                } else {
                    None
                };
                let mut wanted = None;
                let initiated = {
                    let mut acquisition = runtime.trace.acquisition(Site::SupervisionWake);
                    let Ok(mut session) = lock_session(&runtime.session) else {
                        break;
                    };
                    acquisition.held();
                    if session.state() == SessionState::Closed {
                        break;
                    }
                    if let Some(observation) = observation {
                        acquisition.note(SUPERVISION_PUT_BACK);
                        session.finish_observation(observation);
                    }
                    drop(observing.take());
                    // What the watch wants to be asked next, decided here, on the lock this pass
                    // already holds: a second acquisition per wake would put this loop in front of
                    // the pseudo-terminal's own reader that many more times. The reading itself is
                    // taken outside, because a session held while a login facility answered would
                    // keep the fence timer and the bridge reader out of it for as long as that
                    // took.
                    if probing.is_none() {
                        wanted = session.desktop_probe(Instant::now());
                    }
                    // A desktop-bound session belongs to one login. When that login ends the
                    // session ends with it, with the reason that says so.
                    let initiated = if session.desktop_lost() {
                        session.begin_close(ClosureReason::DesktopLost).initiated
                    } else {
                        session.poll_root_exit()
                    };
                    if initiated {
                        // Admission released the lease and may have produced a paste terminator.
                        // Both reach the writer here, under the lock that admitted the closure.
                        runtime.flush_input();
                    }
                    initiated
                };
                if let Some(probe) = wanted {
                    probing = Some(tokio::task::spawn_blocking(move || {
                        let sample = probe.take();
                        (Instant::now(), probe, sample)
                    }));
                }
                if initiated {
                    // A root shell that ended on its own goes through the same sequence a
                    // requested close does, so descendants are still stopped and output is still
                    // drained before the record is written.
                    CloseGate {
                        runtime: Arc::clone(&runtime),
                        initiated: true,
                    }
                    .release();
                    break;
                }
                #[cfg(feature = "testing")]
                drop(look);
                // The next wake, or the probe coming back first. A reading is applied as soon as
                // the platform answers rather than at whatever the cadence would next have woken
                // this loop for, so a desktop that has gone is found when it is said to have gone.
                // The wake this loop is on is unchanged by a probe: what the probe decides is the
                // watch, and the root shell is asked about on this loop's own schedule either way.
                wake = match probing.as_mut() {
                    Some(running) => {
                        tokio::select! {
                            biased;
                            taken = &mut *running => {
                                probing = None;
                                if let Ok((at, probe, sample)) = taken
                                    && let Ok(mut session) = lock_session(&runtime.session)
                                {
                                    session.apply_desktop_reading(at, &probe, &sample);
                                }
                                wake
                            }
                            next = supervision.next() => next,
                        }
                    }
                    None => supervision.next().await,
                };
            }
        });
        runtime.tasks.0.push(task.abort_handle());

        // The paste recogniser's deadline runs on the clock, not on the arrival of more input. The
        // timer takes the input domain and nothing else: whatever the session is busy with, a
        // held prefix is forwarded at its deadline.
        let timer_domain = Arc::clone(&domain);
        let timer_sink = sink.clone();
        let timer_trace = trace.clone();
        let task = tokio::spawn(async move {
            loop {
                let deadline = {
                    let input = timer_domain.lock_traced(timer_trace.acquisition(Site::TimerLook));
                    input.paste_deadline()
                };
                match deadline {
                    Some(deadline) => {
                        let now = Instant::now();
                        let wait = deadline.saturating_duration_since(now);
                        tokio::select! {
                            () = tokio::time::sleep(wait) => {}
                            () = timer_sink.wake.notified() => continue,
                        }
                        timer_trace.timer_woke(deadline);
                        #[cfg(feature = "testing")]
                        timer_pauses.at_timer_deadline().await;
                        let mut input =
                            timer_domain.lock_traced(timer_trace.acquisition(Site::TimerForward));
                        let (expired, owed) = input.expire_paste_prefix(Instant::now());
                        let steps_owed = !owed.is_empty();
                        input.owe(owed);
                        timer_sink.send(input.take_pending());
                        drop(input);
                        // The held prefix has gone, so a frame that was open is closed and the
                        // response lane's gate is open again. Letting out what the lane held back
                        // needs the session, which the pump takes.
                        if expired > 0 || steps_owed {
                            timer_domain.wake_pump();
                        }
                    }
                    None => timer_sink.wake.notified().await,
                }
            }
        });
        runtime.tasks.0.push(task.abort_handle());

        // The pump does what a keystroke and the timer cannot do for themselves, because they do
        // not take the session: letting out the replies the response lane held back while a paste
        // or a frame was open, and carrying out the steps the root editor's machine asked for that
        // need the session.
        let pump_session = Arc::clone(&session);
        let pump_domain = Arc::clone(&domain);
        let pump_sink = sink.clone();
        // The window's top-up. A guard or a debt that drops anywhere, the writer's thread among
        // them, asks for it without a lock; this task takes the input domain alone, never the
        // session, so a commit that holds the session cannot keep the credit from the host.
        let topup_domain = Arc::clone(&domain);
        let topup_room = topup_domain.lock().input_room();
        let topup = tokio::spawn(async move {
            loop {
                topup_room.topup().asked().await;
                topup_domain.lock().top_up();
            }
        });
        runtime.tasks.0.push(topup.abort_handle());
        let task = tokio::spawn(async move {
            loop {
                pump_domain.pump_asked(pump_clock.as_ref()).await;
                // Waited for off the executor: the session may be held by a commit.
                let served = off_the_executor(|| {
                    let Ok(mut session) = pump_session.lock() else {
                        return false;
                    };
                    session.serve_the_pump();
                    pump_sink.flush(&pump_domain);
                    true
                });
                // A session whose lock is poisoned can be served no more, and a pump that went on
                // would be asked for again at once by a deadline no pass can end.
                if !served {
                    break;
                }
            }
        });
        runtime.tasks.0.push(task.abort_handle());

        Ok(runtime)
    }

    /// Returns the machine's own continuous clock this session's boundaries read.
    #[must_use]
    pub fn shared_clock(&self) -> Arc<dyn kr_ipc::clock::SharedClock> {
        Arc::clone(&self.shared_clock)
    }

    /// Returns the recorder of the session's acquisitions along a keystroke's path, for the input
    /// measurement.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn trace(&self) -> &crate::trace::LockTrace {
        &self.trace
    }

    /// The same, without the feature: the recorder is there for the sites to call, and records
    /// nothing.
    #[cfg(not(feature = "testing"))]
    pub(crate) fn trace(&self) -> &crate::trace::LockTrace {
        &self.trace
    }

    /// Locks the session for one operation.
    ///
    /// # Panics
    ///
    /// Panics when the lock is poisoned, which means an earlier operation panicked while holding
    /// session state and the state can no longer be trusted.
    pub fn session(&self) -> MutexGuard<'_, Session> {
        lock_session(&self.session).expect("the session lock is not poisoned")
    }

    /// Locks the session for one operation when nobody holds it, and never waits.
    ///
    /// The clean-up of a connection whose peer has gone uses this: it does what it can at once and
    /// leaves the rest to the service's owner, so that no connection keeps its place in the
    /// worker's count while a holder of the session works.
    ///
    /// # Panics
    ///
    /// Panics when the lock is poisoned, as [`Self::session`] does.
    pub fn try_session(&self) -> Option<MutexGuard<'_, Session>> {
        try_lock_session(&self.session)
    }

    /// Locks the session for one operation, waiting for it no longer than `bound`.
    ///
    /// Returns `None` when something else still holds the session after `bound`, which is what a
    /// call that waits for a disk does to it. The wait blocks its thread, so it is made on a
    /// thread that the executor can do without, as a read's is.
    ///
    /// # Panics
    ///
    /// Panics when the lock is poisoned, as [`Self::session`] does.
    pub fn session_within(&self, bound: Duration) -> Option<MutexGuard<'_, Session>> {
        self.session_until(Instant::now() + bound)
    }

    /// Locks the session for one operation, waiting for it until `until` and no longer, so that
    /// one deadline can cover this wait and others. A session that is free is taken even when
    /// `until` has passed.
    ///
    /// # Panics
    ///
    /// Panics when the lock is poisoned, as [`Self::session`] does.
    pub fn session_until(&self, until: Instant) -> Option<MutexGuard<'_, Session>> {
        #[cfg(debug_assertions)]
        crate::input_domain::assert_not_held("a bounded wait for the session");
        lock_until(&self.session, until).expect("the session lock is not poisoned")
    }

    /// Returns the session's summary as it was last published, which is read without the session.
    #[must_use]
    pub const fn published(&self) -> &Arc<crate::published::PublishedSummary> {
        &self.published
    }

    /// Returns what a keystroke and the recogniser's timer touch.
    ///
    /// It is taken after the session when both are, and never before it.
    #[must_use]
    pub const fn input(&self) -> &Arc<crate::input_domain::InputShared> {
        &self.domain
    }

    /// Writes what the input domain has queued, under the hold of it the caller already has.
    ///
    /// The batches are sent before the domain is let go, so the order bytes reach the terminal in
    /// is the order they were accepted in.
    pub fn flush_locked(&self, input: &mut crate::input_domain::InputDomain) {
        self.sink.send(input.take_pending());
    }

    /// Writes whatever the session has queued for the pseudo-terminal.
    ///
    /// Call this after any operation that can produce input bytes.
    pub fn flush_input(&self) {
        // Sent while the input domain is still held, so two callers cannot interleave their
        // batches: the order bytes reach the terminal in is the order they were accepted in. The
        // fence is already published: the domain moves it as it changes the lease, which is
        // earlier than here and earlier than anything that counts what the lease left behind.
        self.sink.flush(&self.domain);
    }

    /// Notes that something happened that may have started a process the session owns, so the
    /// supervision looks at the boundary shortly after this rather than on a clock.
    pub fn note_activity(&self) {
        // The mark is flags and a wake-up that waits for nothing and takes none of the locks this
        // host orders, so it is made from wherever this is called, whatever the caller holds.
        self.sink.activity.note();
    }

    /// Admits a close and returns the acceptance, before anything is signalled.
    ///
    /// The returned gate starts the termination sequence. The caller releases it **after** the
    /// acceptance has reached the requester, because the requester is often a command running
    /// inside the process group that is about to be stopped.
    pub fn close(self: &Arc<Self>, reason: ClosureReason) -> (CloseAcceptance, CloseGate) {
        let mut session = self.session();
        let outcome = self.close_locked(&mut session, reason);
        drop(session);
        outcome
    }

    /// Admits a close on a session this caller already holds.
    ///
    /// A mutation runs inside the session's serial boundary and cannot take the lock again, so the
    /// admission happens on the guard it is already holding.
    pub fn close_locked(
        self: &Arc<Self>,
        session: &mut Session,
        reason: ClosureReason,
    ) -> (CloseAcceptance, CloseGate) {
        let acceptance = session.begin_close(reason);
        // Admission moved the input fence and may have produced a paste terminator. Publishing both
        // here is what makes "input is rejected from this moment" true of bytes that were already
        // handed to the writer, rather than only of bytes not yet accepted.
        self.flush_input();
        let gate = CloseGate {
            runtime: Arc::clone(self),
            initiated: acceptance.initiated,
        };
        (acceptance, gate)
    }

    /// Cancels the tasks of a closed test session and waits for them to stop.
    /// Call this on a blocking thread before shutting down the test executor.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn stop_tasks_for_tests(&self, deadline: Instant) -> bool {
        for task in &self.tasks.0 {
            task.abort();
        }
        while self.tasks.0.iter().any(|task| !task.is_finished()) {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        true
    }

    /// Whether the supervision is in the middle of a look at the session, for the host's own tests.
    /// It compiles to nothing without the `testing` feature, and no shipped build enables it.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn supervision_is_looking(&self) -> bool {
        self.sink.activity.supervision_is_looking()
    }

    /// Waits, for at most `within`, until the root shell has ended, and returns whether it has.
    /// A session that has none has ended it already.
    ///
    /// It does not wait for the rest of the closure, which drains the terminal and ends the
    /// session's servers.
    pub async fn root_ended_within(&self, within: std::time::Duration) -> bool {
        let wait = async {
            loop {
                if self.session().root_has_ended() {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        };
        tokio::time::timeout(within, wait).await.is_ok()
    }

    /// Waits until the session has finished closing and returns its record.
    pub async fn wait_closed(&self) -> ClosureRecord {
        loop {
            // Register interest before looking, so a notification that arrives between the two is
            // not lost.
            let notified = self.closed.notified();
            if let Some(record) = self.session().closure().cloned() {
                return record;
            }
            notified.await;
        }
    }

    /// Returns what is woken when the session has finished closing.
    ///
    /// It takes nothing that the session's lock guards, so a task that waits for the end of the
    /// session with it never waits behind a storage call that holds the session. A wake says to
    /// read the lifecycle state again, which the input domain holds.
    pub fn closure_notified(&self) -> impl std::future::Future<Output = ()> + '_ {
        self.closed.notified()
    }

    /// Waits, for at most `within`, until every attachment has been sent how the session closed.
    ///
    /// Returns whether all of them were. Each attachment is sent the record on its own stream,
    /// behind whatever output it was still owed, and a client that has stopped reading could hold
    /// that forever, so the wait is bounded. A client that has gone holds nothing: its notice goes
    /// with it. A session that has not closed owes nothing yet, and this returns at once.
    pub async fn closure_delivered(&self, within: std::time::Duration) -> bool {
        let deliveries = self.session().closure_deliveries();
        tokio::time::timeout(within, deliveries.settled())
            .await
            .is_ok()
    }

    /// Makes the supervision observe the session's processes now, for this host's own tests.
    #[cfg(feature = "testing")]
    pub fn observe_now(&self) {
        self.sink.activity.force_observation();
    }

    /// Stops the next observation of the session's processes while it is reading them, for this
    /// host's own tests.
    ///
    /// Returns the end that says the observation has arrived, and the end that lets it go. The
    /// pause fires once.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn pause_in_next_observation(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        let (arrived, watch) = tokio::sync::oneshot::channel();
        let (release, go) = std::sync::mpsc::channel();
        *self
            .progress
            .pauses
            .in_observation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((arrived, go));
        (watch, release)
    }

    /// Waits until the write of the session's output to its spool that is in flight has been
    /// made, for this host's own tests. The write needs nothing of the session, so the session is
    /// held while this waits.
    #[cfg(feature = "testing")]
    pub fn wait_for_the_spool_write(&self) {
        self.session().wait_for_the_spool_write();
    }

    /// Stops the next write of the session's output to its spool that the ingest makes with the
    /// session let go, while the write is being made, for this host's own tests.
    ///
    /// Returns the end that says the write has arrived, and the end that lets it go. The pause
    /// fires once. Only a write that the spool owes the caller is made with the session let go;
    /// every other write to the spool is made with the session held, and this stops none of them.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn pause_in_next_spool_write(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        self.session().pause_next_spool_write()
    }

    /// Stops the read loop after the next write of a batch to the spool has ended and before it
    /// takes the session for the discard that write left owed, for this host's own tests.
    ///
    /// Returns the end that says the loop has arrived, and the end that lets it go; dropping the
    /// second lets it go too. The pause fires once. While it holds, the loop makes no discard, so
    /// any that is made is made by somebody else.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn pause_after_next_spool_write(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (arrived, watch) = tokio::sync::oneshot::channel();
        let (release, go) = tokio::sync::oneshot::channel();
        *self
            .progress
            .pauses
            .after_spool_write
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((arrived, go));
        (watch, release)
    }

    /// Holds the session on a thread of its own until it is let go, for this host's own tests.
    ///
    /// It stands for whatever keeps the session busy for as long as it likes: a commit that waits
    /// on the disk, a pass of maintenance, a reading of the history. Returns the end that says the
    /// session is held, and the end that lets it go; dropping the second lets it go too.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn hold_the_session(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        let session = Arc::clone(&self.session);
        let (held, watch) = tokio::sync::oneshot::channel();
        let (release, go) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let guard = session
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let _ = held.send(());
            let _ = go.recv();
            drop(guard);
        });
        (watch, release)
    }

    /// Stops the recogniser's timer when its deadline has passed, before it takes anything to
    /// forward what it held, for this host's own tests.
    ///
    /// Returns the end that says the timer has arrived, and the end that lets it go on. The stop
    /// fires once. It is how a test makes a held prefix's deadline fall inside something else that
    /// begins afterwards.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn pause_the_timer_at_its_deadline(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (arrived, watch) = tokio::sync::oneshot::channel();
        let (release, go) = tokio::sync::oneshot::channel();
        *self
            .progress
            .pauses
            .at_timer_deadline
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((arrived, go));
        (watch, release)
    }

    /// Stops the read loop after its next read that returns output, before that output is
    /// counted, for this host's own tests.
    ///
    /// Returns the end that says the read loop has arrived, and the end that lets it go; dropping
    /// the second lets it go too. The pause fires once. The read loop holds the count while it
    /// waits here, so a closure that measures what has been read waits for it.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn pause_after_next_read(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        let (arrived, watch) = tokio::sync::oneshot::channel();
        let (release, go) = std::sync::mpsc::channel();
        *self
            .progress
            .pauses
            .after_read
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((arrived, go));
        (watch, release)
    }

    /// Says when the next closure's drain period ends, before what has been read is measured, for
    /// this host's own tests: the answer is the instant the worker took where the drain ended.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn watch_drain_end(&self) -> tokio::sync::oneshot::Receiver<Instant> {
        let (ended, watch) = tokio::sync::oneshot::channel();
        *self
            .progress
            .pauses
            .drain_ended
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(ended);
        watch
    }

    /// Applies one fence stimulus and everything that came of it, as one step.
    ///
    /// The session is taken first and the input domain inside it, as every other change to the
    /// lease or to what the root editor's machine holds is made: a mutation that validated the
    /// machine's state under the session is not overtaken by a stimulus from the bridge between
    /// its marker and its effect. The transition and its effects are one step of the domain, so
    /// another writer cannot put a batch in front of one the machine had just released, and a
    /// takeover cannot count neither.
    pub fn drive_fence<F>(self: &Arc<Self>, stimulate: F) -> crate::session::FenceOutcome
    where
        F: FnOnce(&mut crate::fence::FenceDriver) -> crate::fence::Effects,
    {
        let outcome = {
            let mut session = self.session();
            let Some(outcome) = session.stimulate_fence(stimulate) else {
                return crate::session::FenceOutcome::default();
            };
            self.flush_input();
            outcome
        };
        self.settle_fence(&outcome);
        outcome
    }

    /// Carries out what a fence outcome left for the runtime rather than the session.
    ///
    /// One thing: a loss before qualification closes the session that was being created and records
    /// why. Section 7 makes an explicit compatibility retry a new create request, never a silent
    /// substitution here.
    fn settle_fence(self: &Arc<Self>, outcome: &crate::session::FenceOutcome) {
        if outcome.close_session.is_some() {
            let (_, gate) = self.close(ClosureReason::RootLaunchFailed);
            gate.release();
        }
    }

    /// Forgets a caller that is no longer waiting.
    pub fn forget_launch(
        &self,
        transaction: kr_shell_integration::contract::requests::LaunchTransactionId,
    ) {
        self.session().forget_launch(transaction);
    }

    /// Returns the session's lifecycle state.
    pub fn state(&self) -> SessionState {
        self.session().state()
    }

    /// Waits until the root integration has qualified, or says why it did not.
    ///
    /// Waiting is on the phase rather than on a timer: the session is asked what it is, and a
    /// session that has closed in the meantime answers immediately rather than holding this for
    /// the bound. What the integration was refused for is asked first, because it outlives the
    /// closure that follows it: a create whose shell was refused says why, by the reason's name and
    /// the refusal's own words, and never that the session ended. The host records the same
    /// refusal, with where the module was loaded from, on the worker's diagnostics stream.
    ///
    /// # Errors
    ///
    /// Returns the answer the create fails with.
    pub async fn await_qualification(
        &self,
        within: std::time::Duration,
    ) -> std::result::Result<(), kr_protocol::error::ProtocolError> {
        use kr_protocol::error::{ErrorCode, ProtocolError};

        let powershell = names_powershell(self.session().shell_program());
        let deadline = tokio::time::Instant::now() + within;
        loop {
            {
                let session = self.session();
                // The refusal first, which survives the session's closure and is the answer a
                // create gets whatever became of the session; then whether the session is still
                // there, since a session that has begun to close is no answer to a create; and only
                // then whether the integration is ready.
                if let Some(refusal) = session
                    .fence()
                    .and_then(|driver| driver.qualification_refusal().cloned())
                {
                    crate::diagnostics::tell(format_args!(
                        "session {}: the root integration was refused ({}): {}; {}",
                        session.id(),
                        refusal.refused.reason.as_str(),
                        refusal.refused.error.message,
                        refusal.diagnostic
                    ));
                    return Err(qualification_answer(&refusal.refused, powershell));
                }
                if session.state() != SessionState::Live {
                    return Err(ProtocolError::new(
                        ErrorCode::ShellIntegrationUnsupported,
                        "the session ended before the create was answered",
                    ));
                }
                if let Some(driver) = session.fence() {
                    if driver.phase().reports_ready() {
                        return Ok(());
                    }
                    if !driver.phase().consumes_eligible_eof() {
                        return Err(ProtocolError::new(
                            ErrorCode::ShellIntegrationUnsupported,
                            "the root shell was replaced by something this build cannot qualify, \
                             so this session claims none of the managed contract",
                        ));
                    }
                }
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(not_qualified_in_time(within, powershell));
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }

    /// Returns the lease epoch the writer is comparing every queued batch against.
    ///
    /// It is [`Session::input_fence`] read from the outside: the session publishes it as it changes
    /// the lease, so it is never behind the lease the session itself holds.
    #[must_use]
    pub fn input_fence(&self) -> u64 {
        self.fence.load(std::sync::atomic::Ordering::Acquire)
    }
}

/// What a create fails with when the root integration has said nothing in the time it was given.
///
/// PowerShell's package qualifies the editor and the host the person has, so a wait that ends
/// without a hello has two causes the person can mend: no profile entry, or an editor or host
/// updated since the package was published, which the module declines by saying nothing.
fn not_qualified_in_time(
    within: std::time::Duration,
    powershell: bool,
) -> kr_protocol::error::ProtocolError {
    let mend = if powershell {
        format!(
            "; for PowerShell that is a profile without the entry (run `kr shell install`) or a \
             PowerShell or PSReadLine updated since the package was published (run \
             {PUBLISH_COMMAND} in PowerShell)"
        )
    } else {
        String::new()
    };
    kr_protocol::error::ProtocolError::new(
        kr_protocol::error::ErrorCode::ShellIntegrationUnsupported,
        format!(
            "the root integration did not qualify within {} seconds{mend}; the session is closed \
             and an explicit compatibility retry is a new create request",
            within.as_secs()
        ),
    )
}

/// Whether a session's root shell is PowerShell, which is the one shell whose package a person
/// publishes themselves and so the one whose refusals name that command.
fn names_powershell(program: &str) -> bool {
    let name = std::path::Path::new(program)
        .file_stem()
        .and_then(std::ffi::OsStr::to_str)
        .unwrap_or(program);
    name.eq_ignore_ascii_case("pwsh") || name.eq_ignore_ascii_case("powershell")
}

/// What a create fails with when the root integration was refused: the reason's own name, the
/// refusal's words, and the choices the person has. A capability failure is a configuration
/// answer, and the session reports it with the named choices rather than substituting a shell.
fn qualification_answer(
    refused: &kr_shell_integration::contract::transport::BridgeRefused,
    powershell: bool,
) -> kr_protocol::error::ProtocolError {
    use kr_shell_integration::contract::qualification::QualificationReason;

    let publish = format!(
        "run {PUBLISH_COMMAND} in PowerShell if it or PSReadLine was updated since the package \
         was published, or create the session with --shell-mode native_compat"
    );
    let choices = match refused.reason {
        QualificationReason::ModuleTreeUnsupported => {
            "rebuild the module for this reader, stop loading it in KalaReach sessions, or create \
             the session with --shell-mode native_compat; where a name is missing, load the module \
             that provides it before this one"
        }
        _ if powershell => publish.as_str(),
        _ => {
            "use a shell package this build qualifies, or create the session with --shell-mode native_compat"
        }
    };
    kr_protocol::error::ProtocolError::new(
        refused.code(),
        format!(
            "{}: {}; {choices}",
            refused.reason.as_str(),
            refused.error.message
        ),
    )
}

/// How long a worker waits for one acceptance to reach the transport it answers on.
///
/// A peer that has stopped reading must not hold a session closing for as long as it stays away,
/// and a write that cannot finish inside this is one nothing is reading: the connection carries
/// nothing more, and the close goes on, because it was admitted.
pub const ACCEPTANCE_WRITE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// How long a worker whose session has closed waits for its attachments to be sent the closure.
///
/// Every attachment that is still reading has it in moments. This bounds the one that is not: a
/// client that stopped reading must not keep a closed session's worker running for as long as it
/// stays away.
pub const CLOSURE_NOTICE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// The bounds of the steps a worker takes to end that do not depend on its servers: the grace
/// period, the drain, the wait for its attachments to be sent the closure, and the time its last
/// lines are given to be written.
const CLOSURE_STEPS: std::time::Duration = GRACE_PERIOD
    .saturating_add(DRAIN_PERIOD)
    .saturating_add(CLOSURE_NOTICE_TIMEOUT)
    .saturating_add(crate::diagnostics::EXIT_DRAIN);

/// The sum of the timed waits on a worker's way to end once it has admitted a close and the
/// acceptance has reached the requester, taken one after the other: the grace period, the drain,
/// the end of its servers, the wait for its attachments to be sent the closure and the time its
/// last lines are given to be written. It is no ceiling. The way also holds waits with no bound of
/// their own, the drop of the runtime among them, which waits for the blocking tasks in progress,
/// and timed waits that this sum leaves out. A caller that waits for the end of a worker it asked
/// to close takes its limit from here. A worker that is still running after it has outrun the waits
/// that are summed, which a slow wait outside the sum can cause as well as a hang.
#[cfg(unix)]
pub const CLOSURE_BOUND: std::time::Duration = CLOSURE_STEPS.saturating_add(SERVERS_ENDING_BOUND);

/// The sum of the timed waits on a worker's way to end once it has admitted a close and the
/// acceptance has reached the requester, taken one after the other: the grace period, the drain,
/// the wait for its attachments to be sent the closure and the time its last lines are given to be
/// written. It is no ceiling. The way also holds waits with no bound of their own, the drop of the
/// runtime among them, which waits for the blocking tasks in progress, and timed waits that this
/// sum leaves out. A caller that waits for the end of a worker it asked to close takes its limit
/// from here. A worker that is still running after it has outrun the waits that are summed, which a
/// slow wait outside the sum can cause as well as a hang.
#[cfg(not(unix))]
pub const CLOSURE_BOUND: std::time::Duration = CLOSURE_STEPS;

/// How long a worker waits for a proxy to confirm it delivered the acceptance.
///
/// A close that was admitted happens. Waiting for confirmation is what stops the requester's
/// process group being signalled before it has read its own answer; waiting for it forever would
/// let a proxy that went away leave a session closing and never closed.
pub const ACCEPTANCE_DELIVERY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// The right to start a session's termination sequence.
///
/// Holding one means a close has been admitted and nothing has been signalled yet.
#[derive(Debug)]
pub struct CloseGate {
    runtime: Arc<SessionRuntime>,
    initiated: bool,
}

impl CloseGate {
    /// Releases the gate when a proxy confirms delivery, or when the wait for it runs out.
    ///
    /// The requester of a proxied close is not the peer this worker replied to: the daemon still
    /// has to pass the acceptance on. Signalling before that would stop the very command that is
    /// waiting to read its answer.
    #[must_use]
    pub fn release_on_delivery(self, timeout: std::time::Duration) -> PendingDelivery {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            // Either answer releases the gate. A confirmation means the requester has its
            // acceptance; the deadline means nobody is going to confirm, and the close still
            // happens, because it was admitted.
            let _ = tokio::time::timeout(timeout, receiver).await;
            self.release();
        });
        PendingDelivery { sender }
    }

    /// Starts the grace period, the forced stop and the drain.
    ///
    /// Call this only after the acceptance has reached the requester, or after it has become clear
    /// that it will not.
    pub fn release(self) {
        if !self.initiated {
            return;
        }
        let runtime = self.runtime;
        tokio::spawn(async move {
            {
                let _observed = runtime.observing.lock().await;
                let mut session = runtime.session();
                let _ = session.request_stop();
            }
            // The graceful stop has begun: every process the session owns but a server's root,
            // the ones below its servers among them, has been asked. The five seconds are counted
            // from here, for the session's own forcing and for the servers' ending alike, so
            // nothing the request reached is forced before five seconds after it. A server's root
            // is asked a moment later, when its input closes, after the first reading of its
            // ending; its window is counted from here too.
            let begun = tokio::time::Instant::now();
            // The servers end beside the processes the session owns, now that the acceptance has
            // been delivered: a server is asked with the end of its input, which lets it end its
            // commands, and is forced only if it will not go.
            #[cfg(unix)]
            let servers = {
                let backends = runtime.session().command_backends();
                backends
                    .map(|backends| tokio::spawn(async move { backends.end_servers(begun).await }))
            };
            // The grace period is an allowance, not a delay. A session whose processes have all
            // stopped moves on immediately; one that still holds something is given the full five
            // seconds before anything is forced. Its bound is a term of `CLOSURE_BOUND`: change the
            // two together.
            let deadline = begun + GRACE_PERIOD;
            loop {
                let remaining = {
                    let session = runtime.session();
                    session
                        .owned()
                        .is_none_or(|owned| !owned.surviving().is_empty())
                };
                if !remaining || tokio::time::Instant::now() >= deadline {
                    break;
                }
                tokio::time::sleep(STOP_POLL_INTERVAL).await;
            }
            {
                // Whatever is left is forced. Which processes that reached is recorded there, while
                // the kernel still names them.
                let _observed = runtime.observing.lock().await;
                let mut session = runtime.session();
                let _ = session.force_close();
            }
            // The drain's bound is a term of `CLOSURE_BOUND`: change the two together.
            tokio::time::sleep(DRAIN_PERIOD).await;
            #[cfg(unix)]
            if let Some(servers) = servers {
                // Not under the session's lock: each step of an ending reads or changes the
                // record of the processes the session owns. The bound is a term of
                // `CLOSURE_BOUND` where a platform has servers: change the two together.
                let _ = tokio::time::timeout(SERVERS_ENDING_BOUND, servers).await;
            }
            #[cfg(feature = "testing")]
            runtime.progress.pauses.drain_ended();
            // The drain bounds how long the terminal is read, not how much of what was read
            // reaches the attachments. Each is sent its closure after all of its output, so what
            // the read loop has taken by now is ingested before the record is written, however far
            // behind a busy machine has left the parsing. What the terminal gives after this point
            // is past the drain.
            runtime.progress.ingested_what_was_read().await;
            {
                let _observed = runtime.observing.lock().await;
                let mut session = runtime.session();
                session.finish_close();
            }
            runtime.closed.notify_waiters();
        });
    }
}

/// A close waiting for its acceptance to be confirmed delivered.
#[derive(Debug)]
pub struct PendingDelivery {
    sender: tokio::sync::oneshot::Sender<()>,
}

impl PendingDelivery {
    /// Confirms that the requester has the acceptance, which starts the termination sequence.
    pub fn confirm(self) {
        let _ = self.sender.send(());
    }
}

#[derive(Debug)]
enum ReadEvent {
    Bytes(Vec<u8>, crate::history::ReadMark),
    Ended,
}

/// Starts a session: opens the terminal, launches the shell and starts the tasks.
///
/// # Errors
///
/// Returns an error when the terminal cannot be created or the shell cannot be launched.
pub fn start(
    config: crate::session::SessionConfig,
    shared_clock: Arc<dyn kr_ipc::clock::SharedClock>,
) -> Result<Arc<SessionRuntime>> {
    let mut session = Session::create(config)?;
    session.launch()?;
    SessionRuntime::start(session, shared_clock).map(Arc::new)
}

/// Why a session could not be started, and the record it left behind.
#[derive(Debug)]
pub struct LaunchFailure {
    /// What went wrong.
    pub error: WorkerError,
    /// The closure record, when the session got far enough to leave one.
    pub closure: Option<ClosureRecord>,
    /// Whether the root shell may still be running: the session launched one, its start then
    /// failed, and the shell is not seen to have ended. A failure that leaves it is not reported as
    /// a launch that failed.
    pub shell_may_run: bool,
}

/// Starts a session and reports a launch failure with its closure record.
///
/// `environment_sources` says where the variables its shell is started with came from. It is
/// applied before the shell starts, so that the description written when the shell starts and the
/// one its ready report carries both hold it.
///
/// `palette` is where the session's colours come from, and it is applied between opening the
/// session and launching its shell. That is the only moment it can be applied: section 8 fixes the
/// palette at creation, and the first byte the shell writes is already a screen somebody could be
/// looking at. `privacy` is the state the launch specification carries, and it is applied at the
/// same moment for the same reason: output a session prints before it knows privacy mode is on is
/// output it would retain ([`Session::take_launch_privacy`]).
///
/// `start` holds a session a workflow started to the terms the daemon accepted it under: its
/// process is created only before the moment they name on the machine's continuous clock, and a
/// session whose root is a command says so from its first summary on and runs it only in a
/// directory that is there ([`Session::start_under`]).
///
/// # Errors
///
/// Returns the launch failure. A session whose shell never started is already recorded as closed
/// with `root_launch_failed`, so a failed creation leaves a record rather than a stuck `creating`.
/// One that could not take the privacy state it was launched under never started its shell, and
/// leaves its journal and no closure record.
pub fn start_or_record(
    config: crate::session::SessionConfig,
    environment_sources: kr_protocol::session::SessionEnvironmentSources,
    palette: crate::snapshot::PaletteChoice,
    privacy: kr_protocol::worker::PrivacyLaunch,
    start: crate::session::StartTerms,
    shared_clock: Arc<dyn kr_ipc::clock::SharedClock>,
) -> std::result::Result<Arc<SessionRuntime>, Box<LaunchFailure>> {
    let mut session = match Session::open_for_launch(config, &privacy) {
        Ok(session) => session,
        Err(error) => {
            return Err(Box::new(LaunchFailure {
                error,
                closure: None,
                shell_may_run: false,
            }));
        }
    };
    // Before the shell starts, so the summary written when it does and the one its ready report
    // carries both say where its environment came from.
    session.set_environment_sources(environment_sources);
    session.start_under(start);
    if let Err(error) = session.set_initial_palette(palette) {
        return Err(Box::new(LaunchFailure {
            error,
            closure: session.closure().cloned(),
            shell_may_run: false,
        }));
    }
    // The privacy state the specification carries, before the shell can print its first byte.
    if let Err(error) = session.take_launch_privacy(&privacy) {
        return Err(Box::new(LaunchFailure {
            error,
            closure: session.closure().cloned(),
            shell_may_run: false,
        }));
    }
    if let Err(error) = session.launch() {
        let closure = session.closure().cloned();
        return Err(Box::new(LaunchFailure {
            error,
            closure,
            shell_may_run: false,
        }));
    }
    let shell = session.root_identity();
    SessionRuntime::start_and_say_if_the_shell_ended(session, shared_clock)
        .map(Arc::new)
        .map_err(|failure| {
            // A start that fails after the launch ends the shell, and a shell that is not shown to
            // have ended is one the failure is not reported over.
            let shell_may_run = shell_may_run(failure.shell_ended, || {
                shell
                    .as_ref()
                    .map_or(kr_ipc::identity::ProcessState::Ended, |shell| {
                        kr_ipc::identity::process_state(shell)
                    })
            });
            Box::new(LaunchFailure {
                error: failure.error,
                closure: None,
                shell_may_run,
            })
        })
}

/// Why a runtime could not be started over a session that had launched its shell, and whether that
/// shell is known to have ended.
struct StartFailure {
    error: WorkerError,
    /// Whether the session saw the root shell end after it was asked to stop.
    shell_ended: bool,
}

/// Whether the root shell of a session whose start failed may still be running.
///
/// A shell whose exit the session confirmed has ended, and the process table is not asked about
/// it: asked afterwards it can fail to answer, and an exit that was seen is not made unknown by
/// that. The table is asked only when the exit was not confirmed, and a shell it does not show to
/// have ended may be running.
fn shell_may_run(
    confirmed_ended: bool,
    state: impl FnOnce() -> kr_ipc::identity::ProcessState,
) -> bool {
    !confirmed_ended && !matches!(state(), kr_ipc::identity::ProcessState::Ended)
}

#[cfg(test)]
mod tests {
    use super::{Delivery, LeaseFence, Terminal, WRITE_PIECE_BYTES, answer_lapsed, write_batch};
    use crate::input::{Delimiter, PASTE_START};
    use crate::session::PasteTransition;

    /// A terminal that takes a fixed amount per write, which is what a real one does when its
    /// input queue is nearly full.
    struct Fills {
        taken: Vec<u8>,
        per_write: usize,
    }

    impl std::io::Write for Fills {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            let takes = bytes.len().min(self.per_write);
            self.taken.extend_from_slice(&bytes[..takes]);
            Ok(takes)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// A terminal that takes one piece and then has no room for the few bytes that finish the
    /// delimiter, which is what one whose input queue filled exactly there does.
    struct Grudging {
        taken: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
        per_write: usize,
        refuse_until: Option<std::time::Instant>,
        refusal: std::time::Duration,
    }

    impl std::io::Write for Grudging {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            match self.refuse_until {
                Some(until) if std::time::Instant::now() < until => {
                    return Err(std::io::Error::from(std::io::ErrorKind::WouldBlock));
                }
                Some(_) => {}
                None => self.refuse_until = Some(std::time::Instant::now() + self.refusal),
            }
            let takes = bytes.len().min(self.per_write);
            self.taken
                .lock()
                .expect("the record of what the application holds is not poisoned")
                .extend_from_slice(&bytes[..takes]);
            Ok(takes)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// A terminal that takes `first` bytes of the first write, then has no room for `refusals`
    /// attempts, each of which moves a clock the test reads forward, and then takes everything.
    ///
    /// The clock is the test's own and moves only when the terminal refuses, so when the deadline
    /// is reached is decided by what the terminal did and never by how long anything took.
    struct NoRoomFor {
        taken: Vec<u8>,
        first: usize,
        refusals: u32,
        clock: std::rc::Rc<std::cell::Cell<u64>>,
        per_refusal_ms: u64,
        first_done: bool,
    }

    impl std::io::Write for NoRoomFor {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if !self.first_done && self.first > 0 {
                self.first_done = true;
                let takes = bytes.len().min(self.first);
                self.taken.extend_from_slice(&bytes[..takes]);
                return Ok(takes);
            }
            self.first_done = true;
            if self.refusals > 0 {
                self.refusals -= 1;
                self.clock.set(self.clock.get() + self.per_refusal_ms);
                return Err(std::io::Error::from(std::io::ErrorKind::WouldBlock));
            }
            self.taken.extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Writes `bytes` as an answer with the given lane deadline into a terminal that has no room
    /// for a while, deciding when to stop the way the writer does: before every attempt.
    fn an_answer_into(
        terminal: &mut NoRoomFor,
        bytes: &[u8],
        deadline: Option<u64>,
    ) -> (usize, Delivery, usize) {
        let delivered_so_far = std::cell::Cell::new(0_usize);
        let clock = std::rc::Rc::clone(&terminal.clock);
        let (delivered, delivery) = write_batch(
            &mut Terminal {
                writer: terminal,
                room: None,
            },
            bytes,
            &PasteTransition::default(),
            &std::sync::Mutex::new(()),
            &unended(),
            &mut || answer_lapsed(deadline, delivered_so_far.get(), clock.get()),
            &mut |count| delivered_so_far.set(delivered_so_far.get() + count),
        );
        (delivered, delivery, delivered_so_far.get())
    }

    /// KR-REQ-08.49: an answer whose lane deadline passes while the terminal has no room for its
    /// first byte is dropped, and nothing of it is written.
    #[test]
    fn an_answer_that_lapses_while_the_terminal_has_no_room_is_dropped_whole() {
        let clock = std::rc::Rc::new(std::cell::Cell::new(100));
        let mut terminal = NoRoomFor {
            taken: Vec::new(),
            first: 0,
            refusals: 5,
            clock: std::rc::Rc::clone(&clock),
            per_refusal_ms: 60,
            first_done: false,
        };
        let (delivered, delivery, written) =
            an_answer_into(&mut terminal, b"\x1b[?62;22c", Some(150));

        assert_eq!(delivery, Delivery::Abandoned);
        assert_eq!(delivered, 0);
        assert_eq!(written, 0);
        assert!(
            terminal.taken.is_empty(),
            "the terminal was given nothing of an answer nobody is waiting for"
        );
        assert_eq!(
            terminal.refusals, 4,
            "it stopped at the attempt after the first refusal moved the clock past the deadline, not at the end of the refusals"
        );
    }

    /// The control: the same terminal and the same refusals, with the deadline further off than the
    /// refusals reach, gets the whole answer.
    #[test]
    fn an_answer_within_its_deadline_waits_for_room_and_is_written_whole() {
        let clock = std::rc::Rc::new(std::cell::Cell::new(100));
        let mut terminal = NoRoomFor {
            taken: Vec::new(),
            first: 0,
            refusals: 5,
            clock: std::rc::Rc::clone(&clock),
            per_refusal_ms: 60,
            first_done: false,
        };
        let (delivered, delivery, written) =
            an_answer_into(&mut terminal, b"\x1b[?62;22c", Some(10_000));

        assert_eq!(delivery, Delivery::Complete);
        assert_eq!(delivered, 9);
        assert_eq!(written, 9);
        assert_eq!(terminal.taken, b"\x1b[?62;22c");
    }

    /// An answer that has begun is finished after its deadline: half of one is worse than the
    /// whole or none.
    #[test]
    fn an_answer_whose_first_byte_reached_the_application_is_finished_past_its_deadline() {
        let clock = std::rc::Rc::new(std::cell::Cell::new(100));
        let mut terminal = NoRoomFor {
            taken: Vec::new(),
            first: 3,
            refusals: 5,
            clock: std::rc::Rc::clone(&clock),
            per_refusal_ms: 60,
            first_done: false,
        };
        let (delivered, delivery, written) =
            an_answer_into(&mut terminal, b"\x1b[?62;22c", Some(150));

        assert_eq!(delivery, Delivery::Complete);
        assert_eq!(delivered, 9);
        assert_eq!(written, 9);
        assert_eq!(terminal.taken, b"\x1b[?62;22c");
    }

    /// A batch that ends with a paste start a write of `WRITE_PIECE_BYTES` stops in the middle of.
    fn ends_in_a_delimiter() -> (Vec<u8>, PasteTransition) {
        let ordinary = WRITE_PIECE_BYTES - 2;
        let mut bytes = vec![b'a'; ordinary];
        bytes.extend_from_slice(PASTE_START);
        let end = u32::try_from(ordinary).expect("fits") + Delimiter::LEN;
        (
            bytes,
            PasteTransition {
                delimiters: vec![Delimiter { end, opens: true }],
            },
        )
    }

    /// A paste start that a write of `WRITE_PIECE_BYTES` stops in the middle of.
    fn split_delimiter() -> (Vec<u8>, PasteTransition) {
        let ordinary = WRITE_PIECE_BYTES - 2;
        let mut bytes = vec![b'a'; ordinary];
        bytes.extend_from_slice(PASTE_START);
        bytes.extend_from_slice(&[b'b'; 4096]);
        let end = u32::try_from(ordinary).expect("fits") + Delimiter::LEN;
        (
            bytes,
            PasteTransition {
                delimiters: vec![Delimiter { end, opens: true }],
            },
        )
    }

    /// A fence that no change of the lease ends.
    fn unended() -> LeaseFence<'static> {
        static PUBLISHED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        LeaseFence {
            epoch: None,
            published: &PUBLISHED,
        }
    }

    #[test]
    fn a_short_write_finishes_the_delimiter_it_stopped_inside_before_it_abandons() {
        let (bytes, transition) = split_delimiter();
        let mut terminal = Fills {
            taken: Vec::new(),
            per_write: WRITE_PIECE_BYTES,
        };
        // The lease ends while the first piece is with the terminal, which is the schedule a
        // takeover produces.
        let published = std::sync::atomic::AtomicU64::new(0);
        let mut written = 0_usize;
        let (delivered, delivery) = write_batch(
            &mut Terminal {
                writer: &mut terminal,
                room: None,
            },
            &bytes,
            &transition,
            &std::sync::Mutex::new(()),
            &LeaseFence {
                epoch: Some(0),
                published: &published,
            },
            &mut || false,
            &mut |count| {
                written += count;
                published.store(1, std::sync::atomic::Ordering::SeqCst);
            },
        );

        assert_eq!(
            delivery,
            Delivery::Abandoned,
            "the rest of the batch belongs to a lease that has ended"
        );
        assert_eq!(
            delivered,
            WRITE_PIECE_BYTES - 2 + PASTE_START.len(),
            "and the rest of the delimiter the write stopped inside of went with it"
        );
        assert_eq!(
            written, delivered,
            "every byte the terminal took is accounted"
        );
        assert!(
            terminal.taken.ends_with(PASTE_START),
            "the application holds a whole paste start, not half of one"
        );
    }

    #[test]
    fn the_rest_of_a_delimiter_is_with_the_application_before_a_takeover_can_count_it_lost() {
        use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

        let (bytes, transition) = ends_in_a_delimiter();
        let taken = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut terminal = Grudging {
            taken: std::sync::Arc::clone(&taken),
            per_write: WRITE_PIECE_BYTES,
            refuse_until: None,
            refusal: std::time::Duration::from_millis(100),
        };
        let gate = std::sync::Arc::new(std::sync::Mutex::new(()));
        let released = std::sync::Arc::new(AtomicUsize::new(0));
        let fence = std::sync::Arc::new(AtomicU64::new(0));
        let (announce, announced) = std::sync::mpsc::channel();

        // The takeover, doing what `Session::end_lease` does: take the boundary, publish the fence
        // and count what the ended lease left behind, in one step. It begins the moment the first
        // piece is with the terminal, which is where the delimiter is half written.
        let takeover = std::thread::spawn({
            let gate = std::sync::Arc::clone(&gate);
            let taken = std::sync::Arc::clone(&taken);
            let released = std::sync::Arc::clone(&released);
            let fence = std::sync::Arc::clone(&fence);
            move || {
                announced
                    .recv()
                    .expect("the writer announces its first piece");
                let _boundary = gate.lock().expect("the input boundary is not poisoned");
                let with_the_application = taken.lock().expect("the record is not poisoned").len();
                let counted = released.load(Ordering::SeqCst);
                fence.store(1, Ordering::SeqCst);
                (with_the_application, counted)
            }
        });

        let mut announce = Some(announce);
        let (delivered, delivery) = write_batch(
            &mut Terminal {
                writer: &mut terminal,
                room: None,
            },
            &bytes,
            &transition,
            &gate,
            &LeaseFence {
                epoch: Some(0),
                published: &fence,
            },
            &mut || false,
            &mut |count| {
                released.fetch_add(count, Ordering::SeqCst);
                if let Some(announce) = announce.take() {
                    announce.send(()).expect("the takeover is waiting");
                    // Long enough for the takeover to be waiting on the boundary, so that a writer
                    // which let go of it between the piece and the rest of the delimiter would
                    // hand the boundary over with half a delimiter delivered and uncounted.
                    std::thread::sleep(std::time::Duration::from_millis(30));
                }
            },
        );
        let (with_the_application, counted) =
            takeover.join().expect("the takeover thread does not panic");
        let held = taken.lock().expect("the record is not poisoned");

        assert_eq!(
            delivery,
            Delivery::Complete,
            "the terminal takes the whole batch in the end"
        );
        assert_eq!(delivered, bytes.len(), "and every byte of it is delivered");
        assert_eq!(
            counted,
            held.len(),
            "what the takeover counted as delivered already covered every byte the application \
             ends up holding, so none of them can also be reported as discarded"
        );
        assert!(
            with_the_application <= counted,
            "the terminal cannot hold more than was counted: {with_the_application} of {counted}"
        );
        assert!(
            held.ends_with(PASTE_START),
            "the application holds a whole paste start, not half of one"
        );
    }

    #[test]
    fn a_terminal_that_pauses_is_waited_for_rather_than_given_up_on() {
        // An application that stops reading for a moment is an ordinary application. A writer that
        // gave up on one would take the session's whole input path with it: nothing restarts this
        // writer, and input accepted afterwards would be acknowledged and never written.
        let (bytes, transition) = ends_in_a_delimiter();
        let taken = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut terminal = Grudging {
            taken: std::sync::Arc::clone(&taken),
            per_write: WRITE_PIECE_BYTES,
            refuse_until: None,
            refusal: std::time::Duration::from_millis(400),
        };
        let mut written = 0_usize;
        let (delivered, delivery) = write_batch(
            &mut Terminal {
                writer: &mut terminal,
                room: None,
            },
            &bytes,
            &transition,
            &std::sync::Mutex::new(()),
            &unended(),
            &mut || false,
            &mut |count| written += count,
        );

        assert_eq!(
            delivery,
            Delivery::Complete,
            "a pause is a pause, not a terminal that has gone"
        );
        assert_eq!(delivered, bytes.len());
        assert_eq!(written, bytes.len(), "and every byte of it is accounted");
        assert_eq!(
            taken.lock().expect("the record is not poisoned").len(),
            bytes.len(),
            "and the application has all of it once it reads again"
        );
    }

    #[test]
    fn what_the_terminal_took_is_what_is_released_not_what_was_offered() {
        let bytes = vec![b'a'; WRITE_PIECE_BYTES * 3];
        let mut terminal = Fills {
            taken: Vec::new(),
            per_write: 100,
        };
        let mut written = 0_usize;
        let (delivered, delivery) = write_batch(
            &mut Terminal {
                writer: &mut terminal,
                room: None,
            },
            &bytes,
            &PasteTransition::default(),
            &std::sync::Mutex::new(()),
            &unended(),
            &mut || false,
            &mut |count| written += count,
        );

        assert_eq!(delivery, Delivery::Complete);
        assert_eq!(delivered, bytes.len());
        assert_eq!(written, bytes.len());
        assert_eq!(terminal.taken, bytes);
    }

    #[test]
    fn a_terminal_that_takes_nothing_is_gone_rather_than_waited_on() {
        let mut terminal = Fills {
            taken: Vec::new(),
            per_write: 0,
        };
        let mut written = 0_usize;
        let (delivered, delivery) = write_batch(
            &mut Terminal {
                writer: &mut terminal,
                room: None,
            },
            b"kr",
            &PasteTransition::default(),
            &std::sync::Mutex::new(()),
            &unended(),
            &mut || false,
            &mut |count| written += count,
        );

        assert_eq!(delivery, Delivery::Gone);
        assert_eq!(delivered, 0);
        assert_eq!(written, 0);
    }

    /// A writer that ends leaves batches in its channel that nothing will write. The room they were
    /// charged is given back, and so is the room of a batch handed over after the writer has gone;
    /// an answer among them is counted as dropped and no longer owed to the application.
    #[test]
    fn a_writer_that_ends_gives_back_the_room_of_what_it_leaves_unwritten() {
        use std::sync::atomic::Ordering;

        let room = std::sync::Arc::new(crate::input_room::InputRoom::default());
        let unwritten = super::Unwritten {
            unwritten_replies: std::sync::Arc::default(),
            dropped_replies: std::sync::Arc::default(),
        };
        let (sender, mut receiver) =
            tokio::sync::mpsc::unbounded_channel::<crate::input_room::Carried>();
        let sink = super::Sink {
            input: sender,
            wake: std::sync::Arc::default(),
            activity: crate::lifecycle::Activity::new(),
            unwritten: unwritten.clone(),
        };
        let reply = |bytes: &[u8]| crate::session::InputBatch::Reply {
            bytes: bytes.to_vec(),
            expires_at_ms: None,
        };
        let queue = |batch: crate::session::InputBatch| {
            let debt = room.charge(&batch);
            unwritten
                .unwritten_replies
                .fetch_add(batch.len(), Ordering::AcqRel);
            crate::input_room::Carried {
                batch,
                debt: Some(debt),
                guard: None,
                settled: None,
            }
        };
        sink.send(vec![queue(reply(b"one")), queue(reply(b"two"))]);
        assert_eq!(room.held().frames, 2, "two batches wait for a writer");

        super::give_back_unwritten(&mut receiver, &unwritten);
        assert_eq!(room.held(), crate::input_room::Cost::default());
        assert_eq!(room.held_replies(), 0);
        assert_eq!(unwritten.unwritten_replies.load(Ordering::Acquire), 0);
        assert_eq!(unwritten.dropped_replies.load(Ordering::Acquire), 2);

        sink.send(vec![queue(reply(b"late"))]);
        assert_eq!(
            room.held(),
            crate::input_room::Cost::default(),
            "a batch sent to a writer that has gone is given back by the sender"
        );
        assert_eq!(unwritten.unwritten_replies.load(Ordering::Acquire), 0);
        assert_eq!(unwritten.dropped_replies.load(Ordering::Acquire), 3);
    }

    /// A batch that a writer which has ended leaves in its channel, or is handed after it has gone,
    /// tells the one who waits for it that none of it was written.
    #[test]
    fn a_batch_a_writer_that_ended_never_wrote_says_that_none_of_it_was_written() {
        use crate::input_room::{Carried, Delivered};
        use crate::session::{InputBatch, PasteTransition};

        let unwritten = super::Unwritten {
            unwritten_replies: std::sync::Arc::default(),
            dropped_replies: std::sync::Arc::default(),
        };
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel::<Carried>();
        let sink = super::Sink {
            input: sender,
            wake: std::sync::Arc::default(),
            activity: crate::lifecycle::Activity::new(),
            unwritten: unwritten.clone(),
        };
        let awaited = || {
            let (told, heard) = tokio::sync::oneshot::channel();
            let batch = Carried::plain(InputBatch::Lease {
                epoch: 0,
                bytes: b"x".to_vec(),
                paste: PasteTransition::default(),
                authority_deadline_boot_ms: None,
                authority_utc_deadline_ms: None,
            })
            .awaited(Some(told));
            (batch, heard)
        };

        let (batch, mut heard) = awaited();
        sink.send(vec![batch]);
        assert_eq!(
            heard.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty),
            "a batch that waits for a writer has no word yet"
        );
        super::give_back_unwritten(&mut receiver, &unwritten);
        assert_eq!(heard.try_recv(), Ok(Delivered::Cut { delivered: 0 }));

        let (batch, mut heard) = awaited();
        sink.send(vec![batch]);
        assert_eq!(
            heard.try_recv(),
            Ok(Delivered::Cut { delivered: 0 }),
            "a batch handed to a writer that has gone says so at once"
        );
    }

    /// A session of a program that echoes what it is given, on the internal disk.
    fn echoing_runtime() -> (
        kr_ipc::testing::TempHost,
        std::sync::Arc<super::SessionRuntime>,
    ) {
        use kr_protocol::identity::{DesktopBinding, WorkerProfile};
        use kr_protocol::ids::{SessionEpoch, SessionId};
        use kr_protocol::session::{Dimensions, DisplayNumber, ShellMode};

        let host = kr_ipc::testing::TempHost::create();
        let session_id = SessionId::new(kr_ipc::new_uuid());
        let config = crate::session::SessionConfig {
            session_id,
            session_epoch: SessionEpoch::V1,
            environment_id: host.environment_id(),
            display_number: DisplayNumber::new(1),
            shell: crate::testing::posix_script("exec cat"),
            shell_mode: ShellMode::NativeCompat,
            worker_profile: WorkerProfile::HeadlessUser,
            desktop: DesktopBinding::none(),
            dimensions: Dimensions::new(80, 24),
            journal_path: Some(host.environment().journal_database(session_id)),
            spool_directory: Some(host.environment().session_spool(session_id)),
            worker_endpoint: None,
            send_queue_bytes: 8 * 1024 * 1024,
            resident_bytes: 1024 * 1024,
            time: crate::action::time::TimeSources::system(),
            launch_profile: kr_protocol::session::LaunchProfile::default(),
        };
        let mut session = crate::session::Session::open(config).expect("opens the session");
        session.launch().expect("launches the program");
        let runtime = super::SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts the runtime");
        (host, std::sync::Arc::new(runtime))
    }

    /// Reads everything the session has retained from the terminal.
    fn retained_output(runtime: &super::SessionRuntime) -> Vec<u8> {
        let session = runtime.session();
        let mut seen = Vec::new();
        let mut cursor = 0_u64;
        loop {
            let page = session
                .history_page(cursor, 1024 * 1024)
                .expect("reads the retained output");
            if page.bytes.as_slice().is_empty() {
                return seen;
            }
            seen.extend_from_slice(page.bytes.as_slice());
            cursor = page.next_cursor.get();
        }
    }

    /// KR-REQ-08.49: an answer whose lane deadline passed while it waited for the terminal is dropped
    /// by the writer and never written, and one still within its deadline is.
    ///
    /// The deadlines are the lane's own clock's reading and a fixed distance either side of it, so
    /// nothing here is decided by how long anything took: the answer that is past its deadline is
    /// queued first, and the program echoes what it is given in order, so once the second answer
    /// has come back the first has either been written or been dropped.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_answer_that_outwaited_its_lane_deadline_is_dropped_and_one_within_it_is_written() {
        use crate::session::InputBatch;

        let (_host, runtime) = echoing_runtime();
        // The lane's deadlines are readings of the session's continuous clock, the clock the writer
        // holds.
        let now = runtime.shared_clock.boot_elapsed_ms();
        // Through the domain's queue, as every batch the writer takes comes: it is charged there,
        // and the writer gives back what it was charged.
        {
            let mut input = runtime.domain.lock();
            input.queue_input(InputBatch::Reply {
                bytes: b"kr-late\n".to_vec(),
                expires_at_ms: Some(now.saturating_sub(1)),
            });
            input.queue_input(InputBatch::Reply {
                bytes: b"kr-early\n".to_vec(),
                expires_at_ms: Some(now + 60_000),
            });
        }
        runtime.flush_input();
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            while !retained_output(&runtime)
                .windows(b"kr-early".len())
                .any(|window| window == b"kr-early")
            {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the answer within its deadline reached the terminal");
        let seen = retained_output(&runtime);
        assert!(
            !seen
                .windows(b"kr-late".len())
                .any(|window| window == b"kr-late"),
            "an answer past its deadline was written: {:?}",
            String::from_utf8_lossy(&seen)
        );
        assert_eq!(
            runtime.session().replies_dropped(),
            1,
            "and the writer says it dropped exactly that one"
        );
        runtime
            .close(kr_protocol::session::ClosureReason::CloseRequested)
            .1
            .release();
        let _ =
            tokio::time::timeout(std::time::Duration::from_secs(30), runtime.wait_closed()).await;
    }

    /// After a PowerShell update the refusal of a host that is not the one the
    /// package qualified names the command that qualifies the new one.
    #[test]
    fn the_refusal_of_a_stale_powershell_package_names_the_command_that_publishes_a_new_one() {
        use kr_shell_integration::contract::qualification::QualificationReason;
        use kr_shell_integration::contract::transport::BridgeRefused;
        use kr_shell_integration::host::package::PUBLISH_COMMAND;

        let refused = BridgeRefused::new(
            QualificationReason::PackageMismatch,
            "it says upstream 7.6.7 and this package is 7.6.6",
        );
        assert!(
            super::qualification_answer(&refused, true)
                .message
                .contains(PUBLISH_COMMAND)
        );
        assert!(
            !super::qualification_answer(&refused, false)
                .message
                .contains(PUBLISH_COMMAND),
            "a shell whose package a person does not publish is not told to"
        );
    }

    /// The wait that ends because PSReadLine changed and the module said nothing
    /// names the same command, and the profile entry it may be missing.
    #[test]
    fn the_wait_for_a_stale_powershell_package_names_the_command_that_publishes_a_new_one() {
        use kr_shell_integration::host::package::PUBLISH_COMMAND;

        let waited = std::time::Duration::from_secs(30);
        let powershell = super::not_qualified_in_time(waited, true).message;
        assert!(powershell.contains(PUBLISH_COMMAND), "{powershell}");
        assert!(powershell.contains("kr shell install"), "{powershell}");
        assert!(
            !super::not_qualified_in_time(waited, false)
                .message
                .contains(PUBLISH_COMMAND)
        );
        assert!(super::names_powershell(
            "/opt/microsoft/powershell/7/pwsh.EXE"
        ));
        assert!(super::names_powershell("/usr/local/bin/pwsh"));
        assert!(!super::names_powershell("/bin/zsh"));
    }

    /// A shell whose exit the session saw is not asked about again: asked afterwards the process
    /// table can fail to answer, and the failure that exit confirmed is not made unknown by it.
    #[test]
    fn a_shell_whose_exit_was_seen_is_not_asked_about_in_the_process_table() {
        let may_run = super::shell_may_run(true, || {
            panic!("the process table was asked about a shell whose exit was seen")
        });
        assert!(!may_run);
    }

    /// A shell whose exit was not seen may be running unless the process table shows it ended.
    #[test]
    fn a_shell_whose_exit_was_not_seen_has_ended_only_when_the_process_table_shows_it() {
        use kr_ipc::identity::ProcessState;

        assert!(!super::shell_may_run(false, || ProcessState::Ended));
        assert!(super::shell_may_run(false, || ProcessState::Running));
        assert!(super::shell_may_run(false, || ProcessState::Unknown {
            detail: "the process table did not answer".to_owned()
        }));
    }
}
