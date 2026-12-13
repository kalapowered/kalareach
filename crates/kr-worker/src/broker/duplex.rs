//! One supervised owner per live connection.
//!
//! A native connection has two ends and traffic in both directions, and the whole of this module
//! exists so that nothing confuses one direction for the other or one stage of a write for a
//! later one.
//!
//! * The **upstream** is the process this host launched. It sends requests it wants answered, and
//!   responses to the requests this host sent it.
//! * The **client** is the native terminal the person is looking at, which reached this host
//!   through the bound endpoint and the `kr-hook` forwarder.
//!
//! Three separations are the contract.
//!
//! **Direction.** Both parties mint request identifiers, and neither knows what the other has
//! used. The upstream's request `7` and this host's request `7` are different requests, and a
//! response carrying `7` answers exactly one of them. Every identifier this host mints carries the
//! [`HOST_REQUEST_PREFIX`], so the two sets are disjoint before anything is looked up, and the
//! upstream is refused if it ever mints one in this host's namespace.
//!
//! **Stages of a write.** Queueing a frame, writing its bytes and the upstream acting on it are
//! three facts and this module never reports a later one for an earlier one.
//! [`Sink::queue`] says the owner has taken the frame; [`Queued::delivered`] says what actually
//! reached the socket; and for a request, the upstream's own reply is what says it was acted on.
//! A frame that goes out in part leaves [`Delivery::Partial`], which is uncertainty and never a
//! success — section 11 forbids opening a second backend or replaying an unknown request, so a
//! partial write is never retried.
//!
//! **Queue bounds in bytes.** A queue bounded by frame count accepts an unbounded number of
//! bytes. [`MAX_QUEUED_BYTES`] bounds what is waiting for one end, and a connection whose peer has
//! stopped draining becomes `UPSTREAM_UNAVAILABLE` rather than a growing buffer.
//!
//! Everything here is core code: nothing calls a component, which is why a component fault cannot
//! stall native traffic.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use kr_protocol::broker::ActionProvenance;
use kr_protocol::gateway::{PendingState, ReverseOperation};
use kr_protocol::ids::{
    ApplicationInstanceId, GatewayConnectionId, PendingResourceId, UpstreamMethod,
    UpstreamRequestId,
};
use kr_protocol::metrics::{Adapter, MetricOutcome};
use kr_protocol::scalars::TimestampMs;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};

use crate::broker::error::{BrokerError, Result};
use crate::broker::framing::{Framing, MAX_CLIENT_IDENTIFIER_BYTES};
use crate::broker::host::Performed;
use crate::broker::ledger::ClientRequestOutcome;
use crate::broker::methods::{
    PendingTransmission, UpstreamBody, UpstreamDispatch, UpstreamOutcome, UpstreamRequest,
};
use crate::broker::observation::PrivacyMark;
use crate::broker::reading::Unwritable;
use crate::broker::splice;
use crate::broker::{Broker, settled};

/// How many bytes may be waiting to be written to one end of a connection.
///
/// Section 9 bounds outstanding work, and section 11 bounds broker I/O. A count of frames bounds
/// neither: two hundred and fifty-six frames of a megabyte each is a quarter of a gigabyte of
/// buffer held for a peer that has stopped reading.
///
/// An empty queue takes one frame the connection may carry whatever its size, so the bound on
/// bytes never refuses a frame at the frame bound for the newline or the identifier that come with
/// it; a queue that already holds anything takes a frame only if the two together fit.
pub const MAX_QUEUED_BYTES: usize = 1 << 20;

/// How long one frame has to reach the socket before the connection cannot safely continue.
pub const WRITE_DEADLINE: std::time::Duration = std::time::Duration::from_secs(5);

/// How long the upstream has to answer one operation this host sent it.
///
/// It is shorter than the worker's own submission deadline, so a caller that is waiting is told
/// what happened by the transport rather than by an outer timer that knows nothing about the
/// connection.
pub const ACKNOWLEDGEMENT_DEADLINE: std::time::Duration = std::time::Duration::from_secs(8);

/// How many resolutions one observer may fall behind before its subscription is withdrawn.
pub const MAX_QUEUED_OBSERVATIONS: usize = 64;

/// How many of the native client's own requests may be awaiting an upstream reply at once.
///
/// Each one holds the client's identifier until the upstream answers it. An upstream that reads
/// requests and never replies would otherwise grow that map for as long as the terminal kept
/// asking, so the bound is what a terminal can have outstanding and the rest are refused in place.
pub const MAX_FORWARDED_CLIENT_REQUESTS: usize = 256;

/// How long one of the client's own requests waits for the upstream before it is given up.
///
/// It is generous, because an agent answering a person's request may be thinking for a long time,
/// and it is finite, because an entry nothing will ever answer is an entry nothing will ever
/// remove. When it passes, the client is told rather than left waiting on a reply that is not
/// coming.
pub const CLIENT_REPLY_DEADLINE: std::time::Duration = std::time::Duration::from_secs(120);

/// How often the owner looks for client requests whose deadline has passed.
///
/// It is short because it is also how long a teardown waits for this work to notice that the
/// connection is going, and a teardown that timed out would abandon the requests it should have
/// given back. Scanning a bounded map once a second costs nothing.
const SWEEP_INTERVAL: std::time::Duration = std::time::Duration::from_secs(1);

/// What every request identifier this host mints begins with.
///
/// The upstream mints identifiers for the requests it sends and this host mints identifiers for
/// the requests it sends. Without a namespace those are one counter kept by two parties that never
/// compare notes: a response carrying `7` would resolve whichever request the reader looked up
/// first. The prefix makes the two sets disjoint, so a response says which direction it belongs to
/// before anything is correlated.
pub const HOST_REQUEST_PREFIX: &str = "kr-";

/// What became of one frame that was queued for writing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    /// Every byte of the frame reached the socket and was flushed.
    Transmitted,
    /// Some of the frame reached the peer and the rest did not.
    ///
    /// The peer has seen a fragment, so nothing about this frame can be replayed and nothing about
    /// it succeeded.
    Partial,
    /// Nothing of the frame reached the peer.
    Unsent,
}

impl Delivery {
    /// Turns what happened into the refusal a caller is owed, or nothing when it went.
    fn refusal(self) -> Option<BrokerError> {
        match self {
            Self::Transmitted => None,
            Self::Partial => Some(BrokerError::UpstreamUnavailable {
                detail: "part of this frame reached the upstream and the rest did not, so whether \
                         it read the operation cannot be established and nothing sends it again"
                    .to_owned(),
            }),
            Self::Unsent => Some(BrokerError::UpstreamUnavailable {
                detail: "the framing connection could not carry this frame".to_owned(),
            }),
        }
    }
}

/// One frame the owner has taken responsibility for writing.
#[derive(Debug)]
pub struct Queued {
    report: tokio::sync::oneshot::Receiver<Delivery>,
}

impl Queued {
    /// Waits for the owner to say what reached the socket.
    ///
    /// The owner holds the write deadline, so this answers whether or not the peer is draining.
    pub async fn delivered(self) -> Delivery {
        // The owner reports every frame it took, including the ones it could not write, so a
        // dropped sender means the owner itself went before this frame's turn came.
        self.report.await.unwrap_or(Delivery::Unsent)
    }
}

/// What the owner does once one frame's fate is known, however it becomes known.
///
/// It runs in the writer's own task, in the order the frames were written, so the work that
/// depends on a write finishing does not happen in whichever reader queued it. That is what keeps
/// a reader reading: a frame the peer is not draining holds up the writer and nothing else.
///
/// It runs exactly once and it always runs. Dropping it is a fate too: a frame the queue refused,
/// a frame left behind when the writer ended, a writer that was cancelled. All of those are
/// `Unsent`, and running the work for them is what stops a resource being left claimed by an
/// answer nobody wrote or a client request being left in a map nothing will empty.
struct Completion {
    work: Option<Box<dyn FnOnce(Delivery) + Send>>,
}

impl Completion {
    /// Wraps work that must happen once this frame's fate is known.
    fn new(work: impl FnOnce(Delivery) + Send + 'static) -> Self {
        Self {
            work: Some(Box::new(work)),
        }
    }

    /// Runs the work for what actually happened, and says whether it finished.
    ///
    /// A panic in one frame's work is caught here rather than unwinding the writer that is
    /// running it. Letting it through would take the writer down between a frame and its
    /// accounting: the bytes would stay reserved, the frames behind it would never be told what
    /// became of them, and the owner would never be stopped. So the panic ends here, and the
    /// caller ends the connection instead, because the work this frame depended on did not
    /// happen and nothing can say what the peer now believes.
    fn run(mut self, delivery: Delivery) -> Ran {
        self.work.take().map_or(Ran::Finished, |work| {
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(delivery))).is_ok() {
                Ran::Finished
            } else {
                Ran::Panicked
            }
        })
    }
}

/// Whether one frame's work finished or panicked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ran {
    /// It ran to the end.
    Finished,
    /// It panicked, and the panic was caught rather than taking the writer with it.
    Panicked,
}

impl Drop for Completion {
    fn drop(&mut self) {
        if let Some(work) = self.work.take() {
            // A frame that never went, dropped rather than reported: the same rule applies, and a
            // panic here must not turn an unwind into an abort.
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                work(Delivery::Unsent);
            }));
        }
    }
}

impl std::fmt::Debug for Completion {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Completion")
    }
}

/// One queued frame waiting to be written.
///
/// It holds its byte reservation and reporting channel. When dropped through destruction
/// (e.g. if the queue receiver is dropped on cancellation or shutdown), it unconditionally
/// refunds its byte reservation, delivers [`Delivery::Unsent`] to its reporter, and runs any
/// completion work.
struct QueuedFrame {
    body: Vec<u8>,
    queued: Arc<AtomicUsize>,
    report: Option<tokio::sync::oneshot::Sender<Delivery>>,
    after: Option<Completion>,
}

impl Drop for QueuedFrame {
    fn drop(&mut self) {
        if let Some(report) = self.report.take() {
            self.queued.fetch_sub(self.body.len(), Ordering::Release);
            let _ = report.send(Delivery::Unsent);
            if let Some(after) = self.after.take() {
                let _ = after.run(Delivery::Unsent);
            }
        }
    }
}

/// One thing on its way to one end of a connection.
enum Outbound {
    /// A frame to write.
    Frame(QueuedFrame),
    /// The end of this end's admission.
    ///
    /// It travels in the queue rather than beside it, so the boundary is exact: everything queued
    /// before it is written, and nothing queued after it exists, because admission was closed
    /// before it was sent.
    Close,
}

impl std::fmt::Debug for Outbound {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Frame(frame) => formatter
                .debug_struct("Frame")
                .field("bytes", &frame.body.len())
                .finish(),
            Self::Close => formatter.write_str("Close"),
        }
    }
}

/// One end of a connection, as something frames are queued on.
///
/// Queueing is not writing. What this returns says the owner has the frame and has reserved the
/// bytes for it; [`Queued::delivered`] is what says whether the bytes went.
#[derive(Clone, Debug)]
pub struct Sink {
    frames: tokio::sync::mpsc::UnboundedSender<Outbound>,
    framing: Framing,
    queued: Arc<AtomicUsize>,
    /// Admission, and the boundary the close sits on.
    ///
    /// Taking a frame and closing admission are one decision each, under one lock, so a frame is
    /// either ahead of the close in the queue or was never taken. Checking a flag and then sending
    /// would let a frame land behind the close, where nothing would ever write it.
    admission: Arc<std::sync::Mutex<bool>>,
    limit: usize,
}

impl Sink {
    /// Queues one body for writing, framed.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UpstreamUnavailable`] when this end has stopped taking frames, when
    /// the owner has gone, or when this end already holds [`MAX_QUEUED_BYTES`] waiting to be
    /// written. Section 11: if the framing connection cannot safely continue, say so; do not open
    /// a hidden second backend.
    pub fn queue(&self, body: &[u8]) -> Result<Queued> {
        self.queue_then(body, None)
    }

    /// The same, with work the owner does once it knows what reached the socket.
    ///
    /// # Errors
    ///
    /// Returns what [`Sink::queue`] does. A frame refused here is a frame that did not go, so the
    /// work runs, as it does for any frame that did not go: with [`Delivery::Unsent`].
    fn queue_then(&self, body: &[u8], after: Option<Completion>) -> Result<Queued> {
        if body.len() > self.framing.largest_body() {
            return Err(BrokerError::invalid(format!(
                "this frame is {} bytes and this connection carries at most {}",
                body.len(),
                self.framing.largest_body()
            )));
        }
        let framed = self.framing.encode(body);
        self.reserve(framed.len())?;
        let (report, receiver) = tokio::sync::oneshot::channel();
        let frame = QueuedFrame {
            body: framed,
            queued: Arc::clone(&self.queued),
            report: Some(report),
            after,
        };
        // The refused frame comes back out of the lock rather than being dropped inside it.
        // Dropping it runs the work that waited on it, and that work may close this very end; a
        // drop under the guard would be this thread waiting for itself.
        let refused = {
            let closed = self.admitting();
            if *closed {
                Some((
                    frame,
                    BrokerError::UpstreamUnavailable {
                        detail: "this connection has stopped taking frames".to_owned(),
                    },
                ))
            } else {
                match self.frames.send(Outbound::Frame(frame)) {
                    Ok(()) => None,
                    Err(tokio::sync::mpsc::error::SendError(Outbound::Frame(frame))) => Some((
                        frame,
                        BrokerError::UpstreamUnavailable {
                            detail: "this connection is no longer being written".to_owned(),
                        },
                    )),
                    Err(tokio::sync::mpsc::error::SendError(Outbound::Close)) => unreachable!(),
                }
            }
        };
        match refused {
            None => Ok(Queued { report: receiver }),
            Some((frame, error)) => {
                // Drop the frame outside the lock: QueuedFrame::drop refunds the bytes,
                // sends Delivery::Unsent, and runs Completion.
                drop(frame);
                Err(error)
            }
        }
    }

    /// Stops this end taking frames, and lets the writer finish what it already holds.
    ///
    /// A teardown that left admission open would take an answer this host had admitted, reserve
    /// its bytes and never write them, while its resource said it had gone.
    pub fn close(&self) {
        let mut closed = self.admitting();
        if *closed {
            return;
        }
        *closed = true;
        // Inside the lock, so nothing can be taken after it: everything ahead of this sentinel was
        // admitted and is written, and nothing behind it exists.
        let _ = self.frames.send(Outbound::Close);
    }

    /// Returns true when this end has stopped taking frames.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        *self.admitting()
    }

    /// Returns the most bytes one body may have on this end.
    #[must_use]
    pub const fn largest_body(&self) -> usize {
        self.framing.largest_body()
    }

    fn admitting(&self) -> std::sync::MutexGuard<'_, bool> {
        self.admission
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Returns how many bytes are waiting to be written to this end.
    #[must_use]
    pub fn queued_bytes(&self) -> usize {
        self.queued.load(Ordering::Acquire)
    }

    fn reserve(&self, bytes: usize) -> Result<()> {
        let mut held = self.queued.load(Ordering::Acquire);
        loop {
            let wanted = held.saturating_add(bytes);
            // An empty queue takes one frame the connection may carry, so the bound on bytes is
            // never the reason a frame at the frame bound cannot cross.
            if wanted > self.limit && held != 0 {
                return Err(BrokerError::UpstreamUnavailable {
                    detail: format!(
                        "this connection already holds {held} bytes waiting to be written and one \
                         end may hold {}, so it cannot safely carry {bytes} more",
                        self.limit
                    ),
                });
            }
            match self.queued.compare_exchange_weak(
                held,
                wanted,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Ok(()),
                Err(seen) => held = seen,
            }
        }
    }
}

/// Builds one end's sink and the task that empties it.
///
/// `failing` is the owner's own stop: a write that does not finish is a connection this host
/// cannot go on using, and the owner is told rather than left to discover it one lost frame at a
/// time.
/// Builds the error one client request is refused with, in the connection's own framing.
///
/// It is a free function because the writer's own work needs it too: a request whose bytes never
/// went is answered from inside the writer that established that, where there is no owner to
/// borrow.
fn refusal_frame(
    broker: &Broker,
    connection: GatewayConnectionId,
    id: &UpstreamRequestId,
    client: &ClientId,
    why: &str,
) -> Option<Vec<u8>> {
    let held = broker.connection(connection)?;
    let error = serde_json::json!({
        "code": -32_603,
        "message": format!("{why} ({id})"),
    });
    let body = format!(
        "{{{}:{},{}:{}}}",
        serde_json::to_string(&held.table.response_id_field).ok()?,
        client.0,
        serde_json::to_string(&held.table.error_field).ok()?,
        error
    );
    Some(body.into_bytes())
}

/// A request identifier as the client wrote it: the text of its JSON value, kept as it came so
/// that the reply carries back the very identifier the client sent, whatever its spelling.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ClientId(String);

/// The end one writer closes when it has finished with its own.
///
/// It reaches the connection's ends weakly. A writer that outlives its owner has nothing to
/// close: both ends went with the owner.
#[derive(Clone)]
struct Peer {
    ends: Arc<std::sync::OnceLock<std::sync::Weak<Ends>>>,
    side: Side,
}

/// Which end of a connection something is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Side {
    /// The end the upstream reads.
    Upstream,
    /// The end the terminal reads.
    Client,
}

impl Peer {
    /// The terminal's end, which the upstream's writer closes when it ends.
    fn client(ends: &Arc<std::sync::OnceLock<std::sync::Weak<Ends>>>) -> Self {
        Self {
            ends: Arc::clone(ends),
            side: Side::Client,
        }
    }

    /// The upstream's end, which the terminal's writer closes when it ends.
    fn upstream(ends: &Arc<std::sync::OnceLock<std::sync::Weak<Ends>>>) -> Self {
        Self {
            ends: Arc::clone(ends),
            side: Side::Upstream,
        }
    }

    /// Closes it, if the owner is still there to hold it.
    fn close(&self) {
        let Some(ends) = self.ends.get().and_then(std::sync::Weak::upgrade) else {
            return;
        };
        match self.side {
            Side::Upstream => ends.upstream.close(),
            Side::Client => ends.client.close(),
        }
    }
}

fn sink<W>(
    framing: Framing,
    writer: W,
    failing: Stopping,
    peer: Peer,
) -> (Sink, impl std::future::Future<Output = ()> + Send)
where
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (frames, queue) = tokio::sync::mpsc::unbounded_channel();
    let queued = Arc::new(AtomicUsize::new(0));
    let admission = Arc::new(std::sync::Mutex::new(false));
    let sink = Sink {
        frames,
        framing,
        queued: Arc::clone(&queued),
        admission: Arc::clone(&admission),
        limit: MAX_QUEUED_BYTES,
    };
    (sink, drain(writer, queue, admission, failing, peer))
}

/// How an end tells the owner it can no longer be used.
#[derive(Clone, Debug)]
struct Stopping {
    stopping: Arc<tokio::sync::Notify>,
    stopped: Arc<std::sync::atomic::AtomicBool>,
}

impl Stopping {
    /// Ends the owner's reading.
    fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        self.stopping.notify_waiters();
    }
}

/// An RAII guard for the writer loop, ensuring that queue cleanup, byte refunds,
/// admission closure, and peer closing run unconditionally on normal exit, break, unwind, or cancellation.
struct DrainGuard {
    queue: tokio::sync::mpsc::UnboundedReceiver<Outbound>,
    admission: Arc<std::sync::Mutex<bool>>,
    failing: Stopping,
    peer: Peer,
}

impl DrainGuard {
    fn close(&self) {
        *self
            .admission
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
        self.failing.stop();
    }
}

impl Drop for DrainGuard {
    fn drop(&mut self) {
        // 1. Close admission first so no more frames are accepted into this end.
        self.close();

        // 2. Whatever is left in the queue: none of them went, each one's sender is told so,
        // and the bytes they reserved are given back.
        // Importantly, this happens BEFORE closing the peer so that any callbacks (e.g. telling
        // the client that a forwarded request could not be carried) can queue their refusal
        // frames to the client before the client end is closed.
        while let Ok(outbound) = self.queue.try_recv() {
            drop(outbound);
        }

        // 3. This end is finished, so the other one is too. It is closed AFTER everything
        // this writer was holding has been reported.
        self.peer.close();
    }
}

/// Writes one end's frames, one at a time, and says what happened to each.
async fn drain<W: AsyncWrite + Unpin>(
    mut writer: W,
    queue: tokio::sync::mpsc::UnboundedReceiver<Outbound>,
    admission: Arc<std::sync::Mutex<bool>>,
    failing: Stopping,
    peer: Peer,
) {
    let mut guard = DrainGuard {
        queue,
        admission,
        failing,
        peer,
    };
    while let Some(outbound) = guard.queue.recv().await {
        let Outbound::Frame(mut frame) = outbound else {
            // Admission closed, and everything that was queued before it has been written.
            break;
        };
        // The frame in flight is held by a guard, so the bytes it reserved are released and its
        // own work runs whether this writer finishes the frame, is dropped mid-frame, or unwinds
        // through a panic in some earlier frame's work.
        let body = std::mem::take(&mut frame.body);
        let mut flight = InFlight {
            length: body.len(),
            queued: Arc::clone(&frame.queued),
            report: frame.report.take(),
            after: frame.after.take(),
            progress: Arc::new(AtomicUsize::new(0)),
            ran: Ran::Finished,
        };
        let delivery = write_frame(&mut writer, &body, &flight.progress).await;
        let ran = flight.settle(delivery);
        if delivery != Delivery::Transmitted || ran == Ran::Panicked {
            // A connection with a half-written frame on it is one nothing can go on using: the
            // peer has seen a fragment and nothing can say what it made of it. A frame whose own
            // work panicked is the same: the record, the mapping or the settlement that had to
            // follow it did not happen. So admission ends here and the owner stops reading,
            // rather than every later frame being lost quietly.
            // Closing under the same lock a caller admits under is what makes the queue final: no
            // frame can be taken after this point, so what is in it now is all there will be.
            guard.close();
            break;
        }
    }
}

/// One frame the writer is part way through, and everything owed for it.
///
/// It exists so that none of what is owed depends on the writer reaching the end of the frame.
/// Dropping it, which is what a cancelled or unwinding writer does, releases the bytes and settles
/// the frame from how much of it actually went.
struct InFlight {
    length: usize,
    queued: Arc<AtomicUsize>,
    report: Option<tokio::sync::oneshot::Sender<Delivery>>,
    after: Option<Completion>,
    progress: Arc<AtomicUsize>,
    ran: Ran,
}

impl InFlight {
    /// Settles this frame for what the writer established, and says whether its work finished.
    fn settle(&mut self, delivery: Delivery) -> Ran {
        self.finish(delivery);
        self.ran
    }

    fn finish(&mut self, delivery: Delivery) {
        if let Some(report) = self.report.take() {
            self.queued.fetch_sub(self.length, Ordering::Release);
            let _ = report.send(delivery);
            if let Some(after) = self.after.take() {
                self.ran = after.run(delivery);
            }
        }
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        // What the writer got through before it was taken away. Bytes the peer has seen are not
        // bytes that never went, so this is `Partial` and not `Unsent`: nothing about a frame the
        // peer saw part of can be replayed.
        let delivery = if self.progress.load(Ordering::Acquire) == 0 {
            Delivery::Unsent
        } else {
            Delivery::Partial
        };
        self.finish(delivery);
    }
}

/// Writes one whole frame within the deadline, and says how much of it went.
async fn write_frame<W: AsyncWrite + Unpin>(
    writer: &mut W,
    body: &[u8],
    progress: &AtomicUsize,
) -> Delivery {
    let deadline = tokio::time::Instant::now() + WRITE_DEADLINE;
    let mut written = 0;
    while written < body.len() {
        let attempt = tokio::time::timeout_at(deadline, writer.write(&body[written..])).await;
        match attempt {
            Ok(Ok(0)) | Ok(Err(_)) | Err(_) => break,
            Ok(Ok(bytes)) => {
                written += bytes;
                // Recorded where a cancellation cannot take it with the stack. A writer that is
                // dropped mid-frame has still put those bytes in front of the peer, and the work
                // that settles the frame has to know that rather than assume nothing went.
                progress.store(written, Ordering::Release);
            }
        }
    }
    if written == 0 {
        return Delivery::Unsent;
    }
    if written < body.len() {
        return Delivery::Partial;
    }
    // Bytes accepted by a buffer the host still holds are bytes the peer has not seen. The flush
    // is part of the frame, and a flush that does not finish leaves a frame that partly went.
    match tokio::time::timeout_at(deadline, writer.flush()).await {
        Ok(Ok(())) => Delivery::Transmitted,
        _ => Delivery::Partial,
    }
}

/// What the upstream said went wrong with one operation.
///
/// An error answer is an answer, so the operation reached the upstream. Whether it *did* anything
/// is a different question, and the protocol answers it for exactly one family of errors: the ones
/// that say the frame was never a call this upstream could make. Everything else — an internal
/// error, an application code of the upstream's own — may have happened before the error, so
/// section 9 records it as an outcome nobody can establish rather than as a refusal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpstreamFailure {
    /// The code the upstream used.
    pub code: i64,
    /// What it said.
    pub message: String,
}

impl UpstreamFailure {
    /// Turns the upstream's error into the refusal or the uncertainty it actually proves.
    #[must_use]
    pub fn into_failure(self) -> BrokerError {
        // The reserved codes that describe the frame rather than its effect: a frame that was not
        // parsed, was not a request, named no such method, or carried parameters the method does
        // not take, was not acted on.
        const NOT_ACTED_ON: [i64; 4] = [-32_700, -32_600, -32_601, -32_602];
        if NOT_ACTED_ON.contains(&self.code) {
            return BrokerError::UpstreamRefused {
                detail: self.message,
            };
        }
        BrokerError::UpstreamUnavailable {
            detail: format!(
                "the upstream answered with {} ({}), which says the operation failed and not that \
                 it did not happen",
                self.code, self.message
            ),
        }
    }
}

/// What the upstream answered one of this host's own requests with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpstreamReply {
    /// The identifier this host sent the request under.
    pub upstream_request_id: UpstreamRequestId,
    /// The whole reply, for the request that sent it to read what it asked to be told: the turn an
    /// operation started is where the connector's table says the reply names it.
    pub body: serde_json::Value,
    /// What the upstream said went wrong, when it did not succeed.
    pub refusal: Option<UpstreamFailure>,
}

/// One request of the client's, waiting for the upstream to answer it.
#[derive(Clone, Debug)]
struct Forwarded {
    /// The identifier the client used, which its reply goes back under.
    client: ClientId,
    /// When this host stops waiting for the upstream to answer it.
    expires_at: tokio::time::Instant,
}

/// The requests this host has sent one upstream and not yet had answered.
///
/// It is the owner's, not a dispatch's: two dispatches of one connection that each kept their own
/// would put two requests under one identifier, and an answer to either would be read as an answer
/// to the other.
#[derive(Debug)]
struct Outstanding {
    next: AtomicU64,
    /// How long, in milliseconds, the upstream has to answer one operation after it was written.
    acknowledgement_ms: AtomicU64,
    /// The operations waiting for an answer, and what has become of the answers nobody was waiting
    /// for. One lock holds all of it, so that an answer is delivered to exactly one of the
    /// waiter, a claim and the table of answers that came late.
    waiting: std::sync::Mutex<Waiters>,
    /// The requests the native client made, by the identifier this host sent them under.
    ///
    /// The client mints its own identifiers and so does the upstream, so a client request is
    /// forwarded under an identifier of this host's and the client's own is kept here. The
    /// upstream's answer comes back under this host's identifier and is written to the client
    /// under the client's, which is what "preserve upstream IDs" means from the other side.
    ///
    /// It is bounded and each entry has a deadline, because the upstream decides whether a reply
    /// ever comes and this host cannot hold a map that only the upstream can empty.
    forwarded: std::sync::Mutex<BTreeMap<UpstreamRequestId, Forwarded>>,
}

impl Default for Outstanding {
    fn default() -> Self {
        Self {
            next: AtomicU64::new(0),
            acknowledgement_ms: AtomicU64::new(
                u64::try_from(ACKNOWLEDGEMENT_DEADLINE.as_millis()).unwrap_or(u64::MAX),
            ),
            waiting: std::sync::Mutex::default(),
            forwarded: std::sync::Mutex::default(),
        }
    }
}

/// How many answers to this host's own requests are kept for an operation that was given up on to
/// claim, and how many claims wait for an answer that has not come: each is bounded on its own,
/// per connection. The answers kept include one an operation's own wait took, because that wait can
/// end in the moment the answer comes. Past the bound the oldest kept answer goes, and a claim is
/// refused, which leaves an operation's receipt unknown, as it was. A claim stays until its answer
/// comes or the connection ends.
pub const MAX_LATE_ANSWERS: usize = 16;

/// The longest detail of an upstream's refusal that is kept with a late answer, in bytes.
const MAX_LATE_DETAIL_BYTES: usize = 256;

/// What an upstream's answer to one operation of this host's said, as the receipt needs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LateVerdict {
    /// The upstream answered with a result: it acted on the operation.
    Applied,
    /// The upstream answered with an error that says the frame was never a call it could make, so
    /// it did not act on it.
    Refused(String),
    /// The upstream answered with an error that says the operation failed and not that it did not
    /// happen.
    Failed,
}

impl LateVerdict {
    fn of(reply: &UpstreamReply) -> Self {
        match reply.refusal.clone().map(UpstreamFailure::into_failure) {
            None => Self::Applied,
            Some(BrokerError::UpstreamRefused { detail }) => {
                let kept = detail.floor_char_boundary(MAX_LATE_DETAIL_BYTES.min(detail.len()));
                Self::Refused(detail[..kept].to_owned())
            }
            Some(_) => Self::Failed,
        }
    }
}

/// The operations waiting for an answer, and the answers nobody was waiting for.
#[derive(Debug, Default)]
struct Waiters {
    /// The operations that wait for their answer, by the identifier they were sent under.
    waiting: BTreeMap<UpstreamRequestId, tokio::sync::oneshot::Sender<UpstreamReply>>,
    /// What the answers to operations this host sent said, oldest first, kept for the operation
    /// that was given up on to claim.
    answered: std::collections::VecDeque<(UpstreamRequestId, LateVerdict)>,
    /// The operations given up on that wait for their answer to come.
    claimed: BTreeMap<UpstreamRequestId, tokio::sync::oneshot::Sender<LateVerdict>>,
    /// True once the connection has ended: nothing the upstream says afterwards is read, so no
    /// claim is taken.
    ended: bool,
}

/// What claiming the answer to an operation that was given up on found.
#[derive(Debug)]
pub enum LateClaim {
    /// The upstream had already answered, and this is what it said.
    Ready(LateVerdict),
    /// The upstream has not answered. If it does, its answer comes here; if the connection ends
    /// first, nothing does.
    Waiting(tokio::sync::oneshot::Receiver<LateVerdict>),
    /// The operation stays unknown: this connection already holds as many claims as it keeps, or
    /// it holds one for this identifier already, or it has ended and reads nothing more.
    Refused,
}

/// One operation of this host's, sent under an identifier of this connection: what an operation
/// that was given up on uses to claim the upstream's answer if it comes.
///
/// It belongs to the connection it was made on, so an identifier of the same text on another
/// connection can never reach it.
#[derive(Clone, Debug)]
pub struct LateHandle {
    outstanding: Arc<Outstanding>,
    id: UpstreamRequestId,
}

impl LateHandle {
    /// Claims the answer to this operation: what the upstream said if it has said it, else a
    /// receiver for what it says, or a refusal ([`LateClaim::Refused`]). Each operation claims once.
    #[must_use]
    pub fn claim(&self) -> LateClaim {
        self.outstanding.claim(&self.id)
    }

    /// The identifier the operation was sent under.
    #[must_use]
    pub fn upstream_request_id(&self) -> &UpstreamRequestId {
        &self.id
    }
}

impl Outstanding {
    /// How long the upstream has to answer one operation after it was written.
    fn acknowledgement(&self) -> std::time::Duration {
        std::time::Duration::from_millis(self.acknowledgement_ms.load(Ordering::Acquire))
    }

    /// Mints the next identifier in this host's own namespace.
    fn allocate(&self) -> Result<UpstreamRequestId> {
        // The last number is never given twice: past it nothing is sent.
        let next = self
            .next
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |held| {
                held.checked_add(1)
            })
            .map_err(|_| {
                BrokerError::invalid("this connection has used every request identifier it has")
            })?
            + 1;
        // It is written in its own JSON form, as a string, so an upstream that echoes it back
        // returns the same identifier and nothing this host minted can equal a bare number the
        // upstream minted.
        let identifier = serde_json::Value::String(format!("{HOST_REQUEST_PREFIX}{next}"));
        UpstreamRequestId::new(identifier.to_string())
            .map_err(|error| BrokerError::invalid(format!("upstream request identifier: {error}")))
    }

    /// Records that this host is waiting for one identifier to be answered.
    ///
    /// What comes back forgets the identifier when it is dropped, however it is dropped: the end
    /// of the operation's own wait, an outer deadline, a connection that ended. A caller that gave
    /// up does not drop it, because the operation waits on a task of its own ([`detached`]).
    /// Nothing about this connection grows because a reply never came.
    fn expect(self: &Arc<Self>, id: &UpstreamRequestId) -> Waiting {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        self.held().waiting.insert(id.clone(), sender);
        Waiting {
            outstanding: Arc::clone(self),
            id: id.clone(),
            reply: receiver,
        }
    }

    /// Gives one reply to whatever is waiting for it, and says whether anything was.
    ///
    /// What the reply said is kept as well, for the operation to claim if it gave up on the reply
    /// before it came: the operation's own wait may still be open when the worker stops waiting
    /// for it, and may have ended in the same moment the reply was delivered to it. The waiter, the
    /// claim and the kept answer are decided under one lock, so an answer is never lost between
    /// them.
    fn answer(&self, reply: UpstreamReply) -> bool {
        let mut held = self.held();
        let id = reply.upstream_request_id.clone();
        let verdict = LateVerdict::of(&reply);
        let claimed = held
            .claimed
            .remove(&id)
            .is_some_and(|claim| claim.send(verdict.clone()).is_ok());
        // Only an identifier this connection has sent under is kept: an upstream that answered an
        // identifier it was never sent has nothing to say about an operation.
        if !claimed && self.issued(&id) {
            if held.answered.len() >= MAX_LATE_ANSWERS {
                held.answered.pop_front();
            }
            held.answered.push_back((id.clone(), verdict));
        }
        let awaited = held
            .waiting
            .remove(&id)
            .is_some_and(|waiting| waiting.send(reply).is_ok());
        awaited || claimed
    }

    /// Returns true when this host has sent a request under this identifier.
    fn issued(&self, id: &UpstreamRequestId) -> bool {
        serde_json::from_str::<serde_json::Value>(id.as_str())
            .ok()
            .and_then(|value| {
                value
                    .as_str()
                    .and_then(|text| text.strip_prefix(HOST_REQUEST_PREFIX))
                    .and_then(|number| number.parse::<u64>().ok())
            })
            .is_some_and(|number| number >= 1 && number <= self.next.load(Ordering::Relaxed))
    }

    /// Claims the upstream's answer to an operation that was given up on.
    ///
    /// The answer the upstream already gave is returned. Otherwise the answer is sent to the claim
    /// when it comes, and a claim is refused once the connection has ended. Each operation claims
    /// once.
    fn claim(&self, id: &UpstreamRequestId) -> LateClaim {
        let mut held = self.held();
        if held.ended {
            return LateClaim::Refused;
        }
        if let Some(at) = held.answered.iter().position(|(seen, _)| seen == id)
            && let Some((_, verdict)) = held.answered.remove(at)
        {
            return LateClaim::Ready(verdict);
        }
        if held.claimed.len() >= MAX_LATE_ANSWERS || held.claimed.contains_key(id) {
            return LateClaim::Refused;
        }
        let (sender, receiver) = tokio::sync::oneshot::channel();
        held.claimed.insert(id.clone(), sender);
        LateClaim::Waiting(receiver)
    }

    /// Lets go of every claim and every kept answer, because the connection is ending: nothing the
    /// upstream says afterwards is read.
    fn end_claims(&self) {
        let mut held = self.held();
        held.ended = true;
        held.claimed.clear();
        held.answered.clear();
    }

    /// Forgets one identifier, for a request that will never be answered.
    fn forget(&self, id: &UpstreamRequestId) {
        self.held().waiting.remove(id);
    }

    /// Records that one identifier this host minted carries a request of the client's.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UpstreamUnavailable`] when this connection already holds
    /// [`MAX_FORWARDED_CLIENT_REQUESTS`] requests the upstream has not answered.
    fn forwarding(&self, id: &UpstreamRequestId, client: ClientId) -> Result<()> {
        let mut mapped = self.mapped();
        if mapped.len() >= MAX_FORWARDED_CLIENT_REQUESTS {
            return Err(BrokerError::UpstreamUnavailable {
                detail: format!(
                    "this connection already has {MAX_FORWARDED_CLIENT_REQUESTS} requests the \
                     upstream has not answered, so it cannot carry another"
                ),
            });
        }
        mapped.insert(
            id.clone(),
            Forwarded {
                client,
                expires_at: tokio::time::Instant::now() + CLIENT_REPLY_DEADLINE,
            },
        );
        Ok(())
    }

    /// Returns the client's own identifier for one request this host forwarded.
    fn client_identifier(&self, id: &UpstreamRequestId) -> Option<ClientId> {
        self.mapped().remove(id).map(|forwarded| forwarded.client)
    }

    /// Takes every client request whose deadline has passed.
    fn expired(&self) -> Vec<(UpstreamRequestId, ClientId)> {
        let now = tokio::time::Instant::now();
        let mut mapped = self.mapped();
        let over: Vec<UpstreamRequestId> = mapped
            .iter()
            .filter(|(_, forwarded)| forwarded.expires_at <= now)
            .map(|(id, _)| id.clone())
            .collect();
        over.into_iter()
            .filter_map(|id| mapped.remove(&id).map(|forwarded| (id, forwarded.client)))
            .collect()
    }

    /// Takes every client request that is still waiting, because this connection is ending.
    fn abandon(&self) -> Vec<(UpstreamRequestId, ClientId)> {
        std::mem::take(&mut *self.mapped())
            .into_iter()
            .map(|(id, forwarded)| (id, forwarded.client))
            .collect()
    }

    /// Returns how many of the client's requests are waiting for the upstream.
    fn forwarded_count(&self) -> usize {
        self.mapped().len()
    }

    fn mapped(&self) -> std::sync::MutexGuard<'_, BTreeMap<UpstreamRequestId, Forwarded>> {
        self.forwarded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn held(&self) -> std::sync::MutexGuard<'_, Waiters> {
        self.waiting
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// One identifier this host is waiting for the upstream to answer.
///
/// It is a handle rather than a bare channel so that the entry cannot outlive the wait: the only
/// way to stop waiting is to drop this, and dropping it is what removes the entry.
#[derive(Debug)]
struct Waiting {
    outstanding: Arc<Outstanding>,
    id: UpstreamRequestId,
    reply: tokio::sync::oneshot::Receiver<UpstreamReply>,
}

impl Waiting {
    /// Waits for the reply, or says nothing arrived within the bound.
    async fn within(mut self, deadline: std::time::Duration) -> Option<UpstreamReply> {
        match tokio::time::timeout(deadline, &mut self.reply).await {
            Ok(Ok(reply)) => Some(reply),
            Ok(Err(_)) => None,
            Err(_) => {
                // The wait ends under the lock an answer is delivered under, and the channel is
                // read once more after it: an answer that came as the time ran out is read, and
                // one that comes after is kept for a claim.
                self.outstanding.forget(&self.id);
                self.reply.try_recv().ok()
            }
        }
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        self.outstanding.forget(&self.id);
    }
}

/// Returns true when this identifier is one this host minted.
#[must_use]
pub fn is_host_minted(id: &UpstreamRequestId) -> bool {
    serde_json::from_str::<serde_json::Value>(id.as_str())
        .ok()
        .and_then(|value| {
            value
                .as_str()
                .map(|text| text.starts_with(HOST_REQUEST_PREFIX))
        })
        .unwrap_or(false)
}

/// One resolution, as every authorised observer of the instance is told about it.
///
/// The sequence is the broker's own stream cursor, taken with the transition and written into the
/// event row in the same transaction. It is what makes a stale delivery something an observer can
/// see rather than something it has to believe: two transitions of one resource arrive in the
/// order they were committed in, and their sequences say so.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceTransition {
    /// This event's position in the broker's stream of transitions.
    pub sequence: u64,
    /// The event itself, which never changes and never repeats.
    pub event_id: kr_protocol::scalars::Uuid,
    /// The instance the resource belongs to.
    pub application_instance_id: ApplicationInstanceId,
    /// The resource.
    pub resource_id: PendingResourceId,
    /// The binding revision in force when it changed.
    pub binding_revision: kr_protocol::ids::AgentBindingRevision,
    /// What it became.
    pub state: PendingState,
    /// What class of content the resource holds, which is section 24's content classification.
    ///
    /// An observer reading the live stream is told what the outbox records, so a consumer that
    /// follows the resource back to its content knows what kind of content it would be reading
    /// before it asks for it.
    pub content: crate::persistence::stores::ContentClass,
    /// What the resource's own history is: durable, or lived through an evidence gap.
    ///
    /// A transition made while the journal is faulted is announced and not recorded, exactly as
    /// the resource itself is not, and this is what says so to an observer that is reading the
    /// live stream rather than the outbox.
    pub durability: kr_protocol::session::Durability,
    /// Which of the broker's paths decided it.
    pub cause: crate::broker::ledger::TransitionCause,
    /// The actor whose action caused it, where one did.
    pub actor_id: Option<kr_protocol::ids::ActorId>,
    /// The upstream request this resource belongs to, which is the root of its causal chain.
    pub causal_root: String,
    /// The previous event about this same resource, where there is one.
    pub parent_sequence: Option<u64>,
}

/// Where one authorised observer reads the resolutions of the instance it watches.
///
/// Its queue ends for two different reasons and the difference is the whole contract. An observer
/// that fell behind has its queue taken away and may take another one, because the resolutions it
/// missed are still the session's to deliver. A connection that has been torn down has its
/// observation ended, and no later queue may be registered for it: one that was would be a queue
/// nothing produces into and nothing closes, held for as long as the process runs.
#[derive(Debug)]
pub struct Observations {
    connection: GatewayConnectionId,
    events: tokio::sync::mpsc::Receiver<ResourceTransition>,
    /// Set when this connection's observation has been ended for good.
    ///
    /// It is shared with the registry's own entry, and the registry sets it while it holds its
    /// lock. That is what makes [`Observations::resubscribe`] a decision rather than a race: a
    /// withdrawal that happened before it is seen here, and one that happens after it finds the
    /// new queue and closes it.
    ended: Arc<std::sync::atomic::AtomicBool>,
    registry: Observatory,
}

impl Observations {
    /// Waits for the next resolution, or ends when this queue is taken away.
    pub async fn next(&mut self) -> Option<ResourceTransition> {
        self.events.recv().await
    }

    /// Takes the next resolution already queued, without waiting for one.
    ///
    /// A resolution is queued inside the transition that produces it, under the broker's own
    /// lock. So once every call that could produce one has returned, what this takes is all there
    /// is to read, and an empty answer is an absence rather than a quiet moment.
    pub fn try_next(&mut self) -> Option<ResourceTransition> {
        self.events.try_recv().ok()
    }

    /// Takes a fresh queue for the same connection, unless its observation has ended.
    ///
    /// Returns false when the connection has been torn down, which is the signal to stop
    /// delivering rather than an error.
    pub fn resubscribe(&mut self) -> bool {
        let Some(events) = self
            .registry
            .reinstate(self.connection, &Arc::clone(&self.ended))
        else {
            return false;
        };
        self.events = events;
        true
    }

    /// Returns the connection whose resolutions this reads.
    #[must_use]
    pub const fn connection(&self) -> GatewayConnectionId {
        self.connection
    }
}

/// Every connection that is watching, and the bounded queue each one reads.
///
/// Section 12 fans resolutions out to every authorised observer. Who is authorised is the broker's
/// answer (a connection observes the instance it was opened against) and this is the delivery: one
/// bounded queue per connection, withdrawn rather than grown when an observer stops reading.
///
/// There is one of these per broker, held by the broker itself and handed out by
/// [`Broker::observatory`](crate::broker::Broker::observatory). Every clone shares the one
/// registry, so a second gateway subscribing its own connections adds to what the first is
/// watching instead of taking delivery away from it.
#[derive(Clone, Debug, Default)]
pub struct Observatory {
    watching: Arc<std::sync::Mutex<BTreeMap<GatewayConnectionId, Watcher>>>,
}

/// One connection's place in the registry.
#[derive(Debug)]
struct Watcher {
    /// Where its resolutions go, while it has a queue.
    ///
    /// Absent between falling behind and taking a fresh queue: the entry stays so that a
    /// withdrawal in that interval still finds the connection and ends it.
    sender: Option<tokio::sync::mpsc::Sender<ResourceTransition>>,
    /// Set when this connection's observation has ended for good.
    ended: Arc<std::sync::atomic::AtomicBool>,
}

impl Observatory {
    /// An observatory nobody is watching yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Subscribes one connection, replacing whatever it had before.
    #[must_use]
    pub fn subscribe(&self, connection: GatewayConnectionId) -> Observations {
        let (sender, events) = tokio::sync::mpsc::channel(MAX_QUEUED_OBSERVATIONS);
        let ended = Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.held().insert(
            connection,
            Watcher {
                sender: Some(sender),
                ended: Arc::clone(&ended),
            },
        );
        Observations {
            connection,
            events,
            ended,
            registry: self.clone(),
        }
    }

    /// Ends one connection's observation.
    ///
    /// This is teardown, not a queue that filled: nothing may observe this connection again. The
    /// mark is set before the entry goes, and it is the same mark the holder of the subscription
    /// reads, so an observer that is in the middle of taking a fresh queue is refused one.
    pub fn withdraw(&self, connection: GatewayConnectionId) {
        let mut held = self.held();
        if let Some(watcher) = held.remove(&connection) {
            watcher
                .ended
                .store(true, std::sync::atomic::Ordering::Release);
        }
    }

    /// Gives one connection a fresh queue, unless its observation has ended.
    ///
    /// The check and the registration are one step under this lock, so a withdrawal cannot land
    /// between them and leave a queue behind that nothing will ever close.
    fn reinstate(
        &self,
        connection: GatewayConnectionId,
        ended: &Arc<std::sync::atomic::AtomicBool>,
    ) -> Option<tokio::sync::mpsc::Receiver<ResourceTransition>> {
        let mut held = self.held();
        if ended.load(std::sync::atomic::Ordering::Acquire) {
            return None;
        }
        let (sender, events) = tokio::sync::mpsc::channel(MAX_QUEUED_OBSERVATIONS);
        held.insert(
            connection,
            Watcher {
                sender: Some(sender),
                ended: Arc::clone(ended),
            },
        );
        Some(events)
    }

    /// Delivers one transition to every authorised observer of its instance.
    ///
    /// Who is authorised is the broker's answer and the broker passes it: a connection is told
    /// about an instance only if it is one of that instance's own connections. A subscriber that
    /// has fallen [`MAX_QUEUED_OBSERVATIONS`] behind loses its queue rather than being allowed to
    /// grow, because a queue that cannot be bounded is a queue that ends the session it belongs
    /// to. Its place in the registry stays, because losing a queue is not the end of the
    /// connection: what it missed is recovered from the outbox when it takes a fresh one.
    pub fn publish(&self, authorised: &[GatewayConnectionId], transition: &ResourceTransition) {
        let mut held = self.held();
        for connection in authorised {
            let Some(watcher) = held.get_mut(connection) else {
                continue;
            };
            let Some(sender) = watcher.sender.as_ref() else {
                continue;
            };
            if sender.try_send(transition.clone()).is_err() {
                watcher.sender = None;
            }
        }
    }

    /// Returns whether one connection has a place in this registry.
    #[must_use]
    pub fn is_watching(&self, connection: GatewayConnectionId) -> bool {
        self.held().contains_key(&connection)
    }

    fn held(&self) -> std::sync::MutexGuard<'_, BTreeMap<GatewayConnectionId, Watcher>> {
        self.watching
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// What the worker-owned transport carries prepared operations over.
///
/// This is the production [`UpstreamDispatch`]. It encodes what the core prepared, queues it on
/// the connection the broker admitted the operation against, and answers with what the upstream
/// actually did rather than with the fact that a queue accepted the bytes.
#[derive(Debug)]
pub struct Dispatch {
    connection: GatewayConnectionId,
    upstream: Sink,
    outstanding: Arc<Outstanding>,
    rich: kr_protocol::gateway::RichMethodTable,
    /// How the connector's table spells each of the core's operations.
    reading: Arc<crate::broker::reading::Reading>,
    params_field: String,
    request_id_field: String,
    method_field: String,
    /// Where this connection's adapter failures are counted, when its package is a bundled one.
    counted: Option<Counted>,
}

/// Where the failures of one connection's adapter are counted for the host's own metrics.
///
/// The broker holds the dispatch this belongs to, so it holds the broker weakly.
#[derive(Clone, Debug)]
pub(super) struct Counted {
    broker: std::sync::Weak<Broker>,
    adapter: Adapter,
}

impl Counted {
    /// The adapter a connection's package is, where it is one the product bundles.
    fn of(broker: &Arc<Broker>, connection: &crate::broker::gateway::Connection) -> Option<Self> {
        Self::of_package(broker, connection.table.plugin_id.as_str())
    }

    /// The adapter a package is, as `publisher/plugin`, where it is one the product bundles.
    pub(super) fn of_package(broker: &Arc<Broker>, package: &str) -> Option<Self> {
        Adapter::of_package(package).map(|adapter| Self {
            broker: Arc::downgrade(broker),
            adapter,
        })
    }

    pub(super) fn failed(&self, outcome: MetricOutcome) {
        if let Some(broker) = self.broker.upgrade() {
            broker.adapter_failed(self.adapter, outcome);
        }
    }

    /// Counts a refusal that says the adapter's connection could not carry a frame the host sent.
    ///
    /// Only that refusal counts: one that says the frame itself was invalid shows nothing of the
    /// adapter.
    pub(super) fn refused(&self, refusal: &BrokerError) {
        if matches!(refusal, BrokerError::UpstreamUnavailable { .. }) {
            self.failed(MetricOutcome::Unavailable);
        }
    }
}

/// Carries `work`, which ends in what the upstream did with one operation, on a task of its own
/// where there is a runtime to run one.
///
/// What the worker waits for is bounded by its own deadline, and a caller that stops waiting drops
/// what it was given. The wait for the upstream's answer and the count of an adapter that did not
/// give one belong to the operation and not to its caller, so neither is lost with it.
pub(super) fn detached(
    work: impl std::future::Future<Output = Result<UpstreamOutcome>> + Send + 'static,
) -> PendingTransmission {
    match tokio::runtime::Handle::try_current() {
        Ok(runtime) => {
            let task = runtime.spawn(work);
            PendingTransmission::carried(async move {
                task.await.unwrap_or_else(|_| {
                    Err(BrokerError::UpstreamUnavailable {
                        detail: "the task that carried this operation ended without saying what \
                                 the upstream did with it"
                            .to_owned(),
                    })
                })
            })
        }
        Err(_) => PendingTransmission::carried(work),
    }
}

/// What a connection writes for one prepared request of the core's own.
struct Planned {
    method: kr_protocol::ids::UpstreamMethod,
    params: serde_json::Value,
    /// Where the reply names the turn the request started, where the table says.
    reply_turn: Option<kr_plugin_sdk::connector::FieldPath>,
}

/// Returns the rights the effect class of one prepared operation carries, as the package contract
/// states them for that class.
fn class_rights(
    operation: kr_protocol::broker::PreparedOperation,
) -> &'static [kr_protocol::rights::ActionRight] {
    use kr_plugin_sdk::effect::EffectClass;
    use kr_protocol::broker::PreparedOperation;
    match operation {
        PreparedOperation::UpstreamSubmit => EffectClass::UpstreamPrompt,
        PreparedOperation::UpstreamCancel => EffectClass::UpstreamCancel,
        PreparedOperation::UpstreamAttachment => EffectClass::UpstreamAttachment,
        PreparedOperation::TerminalText => EffectClass::TerminalInput,
    }
    .required_rights()
}

impl Dispatch {
    /// Counts one failure of this connection's adapter, where its package is a bundled one.
    fn failed(&self, outcome: MetricOutcome) {
        if let Some(counted) = &self.counted {
            counted.failed(outcome);
        }
    }

    /// Returns the connection this dispatch writes to.
    #[must_use]
    pub const fn connection(&self) -> GatewayConnectionId {
        self.connection
    }

    /// Returns the upstream method this connection's closed rich table names for one operation.
    ///
    /// Each operation is looked up as itself. Submitting a prompt, queueing one and steering a
    /// turn need one right between them, so choosing by right would send any of the three as
    /// whichever the table happened to list first. A plugin action is named by the action the
    /// package declared: the table still has to list it, so an unknown rich mutation is rejected
    /// rather than guessed at, and once a plan names the operation, the right the listed method
    /// needs has to be one the class of that operation carries.
    ///
    /// Either way the method passes the closed table's own admission, so a method the table lists
    /// as unsupported is refused here rather than written to the socket.
    fn method_for(&self, request: &UpstreamRequest) -> Result<kr_protocol::ids::UpstreamMethod> {
        if let UpstreamBody::PluginAction {
            action, operation, ..
        } = &request.body
        {
            let method =
                kr_protocol::ids::UpstreamMethod::new(action.as_str()).map_err(|error| {
                    BrokerError::invalid(format!("this action is not a method name: {error}"))
                })?;
            let entry = self.rich.admit(&method).map_err(BrokerError::from)?;
            // The entry an action's name selects is the upstream's own method, with the right the
            // upstream asks of whoever calls it. The action goes as that method only when the
            // right is one the class of the operation it prepares carries: a prompt named like
            // the table's cancellation would otherwise cancel the turn. Before a plan names the
            // operation, the table listing the method is all there is to ask.
            if let Some(operation) = operation {
                let carried = class_rights(*operation);
                if !carried.contains(&entry.required_right) {
                    return Err(BrokerError::denied(format!(
                        "{action} would go out as {}, which needs {}, and the {operation} it \
                         prepares carries {}",
                        entry.method,
                        entry.required_right.as_str(),
                        carried
                            .iter()
                            .map(|right| right.as_str())
                            .collect::<Vec<_>>()
                            .join(" and ")
                    )));
                }
            }
            return Ok(entry.method.clone());
        }
        self.rich
            .for_operation(request.operation)
            .map(|entry| entry.method.clone())
            .map_err(BrokerError::from)
    }

    /// Builds the frame the host's own plugin action is carried as, for a connector whose table
    /// spells no operation.
    ///
    /// No connector installed from a package reaches this: such a package's table is compiled to a
    /// closed rich table that lists only what it spells, and an action is carried as the operation
    /// its plan names. What remains is the frame an action's attachment is written as, which no
    /// table spells yet. It is kept until a table can: when a connector declares an attachment
    /// template, this frame and the connections that still write it are deleted.
    ///
    /// The turn travels with an operation that names one. Section 12 binds observation and
    /// mutation to instance, execution owner, session **and turn**, and a cancellation that
    /// reached the upstream without its turn would act on whatever is running when it lands.
    fn legacy_action_parameters(request: &UpstreamRequest) -> Result<serde_json::Value> {
        let UpstreamBody::PluginAction {
            plugin_id,
            action,
            draft_id,
            draft_revision,
            attachment,
            parameters,
            operation,
            token,
        } = &request.body
        else {
            return Err(BrokerError::invalid(
                "only a plugin action is written as the host's own frame",
            ));
        };
        let mut parameters = {
            // The arguments the invocation was admitted with, read as they are. Substituting
            // anything for an encoding this host cannot read would send something other than
            // what the token's digest covers; the admission refuses such an invocation, and
            // this refuses it again rather than trusting that.
            let arguments: serde_json::Value =
                serde_json::from_slice(parameters).map_err(|error| {
                    BrokerError::invalid(format!(
                        "this invocation's parameters will not encode: {error}"
                    ))
                })?;
            // The operation the host validated, which is absent until a plan has been checked
            // against this invocation.
            let operation = operation.ok_or_else(|| {
                BrokerError::invalid(
                    "this invocation has no validated operation to name, so there is nothing \
                 to encode",
                )
            })?;
            // An action that names a draft names the revision this host checked it at. The
            // identifier on its own denotes whatever the draft holds when the frame lands,
            // and an upstream given only that would act on a draft nobody admitted.
            if draft_id.is_some() != draft_revision.is_some() {
                return Err(BrokerError::invalid(
                    "a draft-bearing action carries the revision its draft was admitted at",
                ));
            }
            let mut frame = serde_json::json!({
                "plugin_id": plugin_id.as_str(),
                "action": action.as_str(),
                "operation": operation.as_str(),
                "draft_id": draft_id.as_ref().map(ToString::to_string),
                "draft_revision": draft_revision.map(kr_protocol::scalars::U64::get),
                "parameters": arguments,
                // Section 11: the effect plan may use only what this invocation permits, and
                // the token is what says which invocation that is.
                "action_token": token.as_ref().map(|token| token.token_id.as_str()),
            });
            // An offered attachment travels as identifiers and the read grant over its file:
            // where it is, until when, and what its bytes must hash to. Its original name is
            // metadata and is not sent.
            if let Some(attachment) = attachment {
                if draft_id.is_none() {
                    return Err(BrokerError::invalid(
                        "an attachment is offered from a draft, and this action names none",
                    ));
                }
                frame["attachment"] = serde_json::json!({
                    "transfer_id": attachment.transfer_id.to_string(),
                    "media_type": attachment.media_type,
                    "byte_len": attachment.byte_len.get(),
                    "content_digest": serde_json::to_value(attachment.content_digest)
                        .map_err(|error| BrokerError::invalid(error.to_string()))?,
                    "read_grant": {
                        "path": attachment.path,
                        "expires_at_ms": attachment.expires_at_ms.get(),
                        "environment_id": attachment.environment_id.to_string(),
                    },
                });
            }
            frame
        };
        if let Some(turn_id) = request.turn_id.as_ref() {
            let Some(members) = parameters.as_object_mut() else {
                return Err(BrokerError::invalid(
                    "a prepared operation's parameters are a JSON object",
                ));
            };
            members.insert(
                "turn_id".to_owned(),
                serde_json::Value::String(turn_id.to_string()),
            );
        }
        Ok(parameters)
    }

    /// Queues an answer to one of the upstream's own requests.
    ///
    /// An answer is not a request: the upstream sends nothing back for it, so what the transport
    /// can establish is that the bytes went, and that is what it reports.
    fn answer(&self, request: &UpstreamRequest) -> Result<PendingTransmission> {
        let UpstreamBody::Approval { response, .. } = &request.body else {
            return Err(BrokerError::invalid("this operation is not an answer"));
        };
        // The prepared answer names the connection it was admitted on. Writing it anywhere else
        // would answer one upstream's resource on another's stream.
        if response.request().connection != self.connection {
            return Err(BrokerError::denied(format!(
                "this answer was admitted on {} and this transport speaks for {}",
                response.request().connection,
                self.connection
            )));
        }
        let queued = self
            .upstream
            .queue(response.frame())
            .inspect_err(|refusal| {
                if let Some(counted) = &self.counted {
                    counted.refused(refusal);
                }
            })?;
        let upstream_request_id = response.upstream_request_id().clone();
        let turn_id = request.turn_id.clone();
        let counted = self.counted.clone();
        // On a task of its own, as a request is: what the writer says of the answer is counted
        // whether or not the caller is still waiting for it.
        Ok(detached(async move {
            if let Some(refusal) = queued.delivered().await.refusal() {
                if let Some(counted) = &counted {
                    counted.refused(&refusal);
                }
                return Err(refusal);
            }
            Ok(UpstreamOutcome {
                upstream_request_id: Some(upstream_request_id),
                turn_id,
                provenance: ActionProvenance::UpstreamTypedRpc,
            })
        }))
    }

    /// Returns the operation of the connector's table that one prepared request is.
    ///
    /// A plugin action is the operation its validated plan names, and only a cancellation is one
    /// this table can spell for it: a component's submit carries text the table has no place for,
    /// and an attachment or terminal text is no operation of the table. Before a plan names the
    /// operation there is nothing to ask.
    fn operation_of(
        request: &UpstreamRequest,
    ) -> Result<Option<kr_protocol::gateway::RichOperation>> {
        use kr_protocol::broker::PreparedOperation;
        use kr_protocol::gateway::RichOperation;
        Ok(match &request.body {
            UpstreamBody::Prompt { .. } => Some(request.operation),
            UpstreamBody::Steer { .. } => Some(RichOperation::TurnSteer),
            UpstreamBody::Cancel => Some(RichOperation::TurnCancel),
            UpstreamBody::PluginAction {
                action, operation, ..
            } => match operation {
                None => None,
                Some(PreparedOperation::UpstreamCancel) => Some(RichOperation::TurnCancel),
                Some(other) => {
                    return Err(BrokerError::UnsupportedCapability {
                        detail: format!(
                            "{action} prepares {other}, and this connector's table spells no \
                             source for what that operation carries, so nothing is transmitted \
                             for it"
                        ),
                    });
                }
            },
            UpstreamBody::Approval { .. } => {
                return Err(BrokerError::invalid(
                    "an approval is answered with the frame the core prepared for it",
                ));
            }
        })
    }

    /// Returns what this connection writes for one prepared request, or why it writes nothing.
    ///
    /// The connector's table says how each operation is spelled: the method it travels as and a
    /// template for its parameters, with the thread, the turn and the text filled in by the core.
    /// An operation the table does not spell is one this host does not send. Everything that can
    /// refuse an operation refuses it here, which is what the admission asks before the marker:
    /// an operation the table does not declare, a prompt that names a draft, whose content would
    /// be left out, and a value the template needs that the core does not have.
    fn planned(&self, request: &UpstreamRequest) -> Result<Planned> {
        let legacy = matches!(request.body, UpstreamBody::PluginAction { .. })
            && self.reading.operations.is_empty();
        if legacy {
            return Ok(Planned {
                method: self.method_for(request)?,
                params: Self::legacy_action_parameters(request)?,
                reply_turn: None,
            });
        }
        let Some(operation) = Self::operation_of(request)? else {
            return Err(BrokerError::invalid(
                "this action has no validated operation to name, so there is nothing to encode",
            ));
        };
        // The closed table's own admission: an operation it does not list, or lists as
        // unsupported, is refused rather than written.
        let entry = self
            .rich
            .for_operation(operation)
            .map_err(BrokerError::from)?;
        let template = self.reading.operations.get(&operation).ok_or_else(|| {
            BrokerError::UnsupportedCapability {
                detail: format!(
                    "this connector's table does not spell {operation}, so the host sends nothing \
                     for it"
                ),
            }
        })?;
        let (text, files) = match &request.body {
            UpstreamBody::Prompt {
                draft_id: Some(_), ..
            } => {
                return Err(BrokerError::invalid(
                    "a prompt that names a draft is not carried: the connector's table writes the \
                     prompt's text, and the draft's content would be left out",
                ));
            }
            UpstreamBody::Prompt {
                text, attachments, ..
            } => (
                text.as_deref(),
                attachments
                    .iter()
                    .map(|attachment| attachment.path.as_str())
                    .collect::<Vec<_>>(),
            ),
            UpstreamBody::Steer { text } => (Some(text.as_str()), Vec::new()),
            _ => (None, Vec::new()),
        };
        let params = template
            .expand(crate::broker::reading::Fill {
                thread: request
                    .thread_id
                    .as_ref()
                    .map(kr_protocol::ids::AgentThreadId::as_str),
                turn: request
                    .turn_id
                    .as_ref()
                    .map(kr_protocol::ids::AgentTurnId::as_str),
                text,
                attachments: &files,
            })
            .map_err(|unwritable| match unwritable {
                Unwritable::NoValueFor(hole) => BrokerError::PreconditionFailed {
                    detail: format!(
                        "{operation} needs the {} and the host has none to write, so nothing is \
                         transmitted for it",
                        hole.as_str()
                    ),
                },
                Unwritable::NoPlaceForFiles => BrokerError::UnsupportedCapability {
                    detail: format!(
                        "this connector's table states no place for the files of {operation}, so \
                         a prompt that carries files is not sent"
                    ),
                },
                Unwritable::NoArrayForFiles => BrokerError::invalid(format!(
                    "the request for {operation} holds no array for its files where the table \
                     puts them, so nothing is transmitted for it"
                )),
            })?;
        Ok(Planned {
            method: entry.method.clone(),
            params,
            reply_turn: template.reply_turn.clone(),
        })
    }

    /// Writes one planned request as a frame under an identifier.
    fn encode(&self, identifier: serde_json::Value, planned: &Planned) -> Result<Vec<u8>> {
        let mut frame = serde_json::Map::new();
        frame.insert(self.request_id_field.clone(), identifier);
        frame.insert(
            self.method_field.clone(),
            serde_json::Value::String(planned.method.as_str().to_owned()),
        );
        frame.insert(self.params_field.clone(), planned.params.clone());
        serde_json::to_vec(&serde_json::Value::Object(frame)).map_err(|error| {
            BrokerError::invalid(format!("this operation will not encode: {error}"))
        })
    }

    /// Queues a request of this host's own and waits for the upstream to answer it.
    fn request(&self, request: &UpstreamRequest) -> Result<PendingTransmission> {
        let planned = self.planned(request)?;
        let upstream_request_id = self.outstanding.allocate()?;
        let identifier: serde_json::Value = serde_json::from_str(upstream_request_id.as_str())
            .map_err(|error| {
                BrokerError::invalid(format!("this identifier will not encode: {error}"))
            })?;
        let body = self.encode(identifier, &planned)?;
        let reply_turn = planned.reply_turn;
        // The waiter is registered before the bytes are queued. Registering it afterwards would
        // leave a window in which the upstream's answer arrived and nothing was listening for it.
        let answered = self.outstanding.expect(&upstream_request_id);
        let queued = self
            .upstream
            .queue(&body)
            .inspect_err(|_| self.failed(MetricOutcome::Unavailable))?;
        let turn_id = request.turn_id.clone();
        let acknowledgement = self.outstanding.acknowledgement();
        let counted = self.counted.clone();
        let failed = move |outcome| {
            if let Some(counted) = &counted {
                counted.failed(outcome);
            }
        };
        let late = LateHandle {
            outstanding: Arc::clone(&self.outstanding),
            id: upstream_request_id.clone(),
        };
        Ok(detached(async move {
            if let Some(refusal) = queued.delivered().await.refusal() {
                failed(MetricOutcome::Unavailable);
                return Err(refusal);
            }
            // The bytes went. What the upstream did with them is the upstream's to say, and until
            // it says so the operation is not one this host can record as applied.
            let Some(reply) = answered.within(acknowledgement).await else {
                failed(MetricOutcome::Timeout);
                return Err(BrokerError::UpstreamUnavailable {
                    detail: format!(
                        "the operation reached the upstream and it did not answer within {} \
                         seconds, so whether it acted on it cannot be established",
                        acknowledgement.as_secs()
                    ),
                });
            };
            if let Some(refusal) = reply.refusal {
                return Err(refusal.into_failure());
            }
            // The turn the operation started, where the table says where the reply names it.
            let named = reply_turn
                .as_ref()
                .and_then(|path| crate::broker::gateway::member_at(&reply.body, path))
                .and_then(serde_json::Value::as_str)
                .and_then(|text| kr_protocol::ids::AgentTurnId::new(text).ok());
            Ok(UpstreamOutcome {
                upstream_request_id: Some(upstream_request_id),
                turn_id: named.or(turn_id),
                provenance: ActionProvenance::UpstreamTypedRpc,
            })
        })
        .with_late(late))
    }

    /// Returns true when this connection's upstream sender has been closed.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.upstream.is_closed()
    }
}

impl UpstreamDispatch for Dispatch {
    fn admit(&self, request: &UpstreamRequest) -> Result<()> {
        if self.upstream.is_closed() {
            self.failed(MetricOutcome::Unavailable);
            return Err(BrokerError::UpstreamUnavailable {
                detail: "this connection has stopped taking frames".to_owned(),
            });
        }
        // An approval's answer is the frame the core prepared, which needs no method of this
        // table; it has to fit what this connection carries, since the writer refuses it after the
        // marker otherwise. Everything else needs a method, and the table has to spell it.
        if let UpstreamBody::Approval { response, .. } = &request.body {
            let most = self.upstream.largest_body();
            if response.frame().len() > most {
                return Err(BrokerError::invalid(format!(
                    "this answer is {} bytes and this connection carries at most {most}",
                    response.frame().len()
                )));
            }
            return Ok(());
        }
        // An action no plan has named yet has nothing to write; asking again once a plan names it
        // is what refuses an action this table does not spell.
        if matches!(
            request.body,
            UpstreamBody::PluginAction {
                operation: None,
                ..
            }
        ) {
            return Ok(());
        }
        let planned = self.planned(request)?;
        // The frame is written once, as it will be, so one the connection could not carry is
        // refused here and not after the marker. Its identifier is the longest this host mints.
        let longest = serde_json::Value::String(format!("{HOST_REQUEST_PREFIX}{}", u64::MAX));
        let frame = self.encode(longest, &planned)?;
        let most = self.upstream.largest_body();
        if frame.len() > most {
            return Err(BrokerError::invalid(format!(
                "this operation is {} bytes and this connection carries at most {most}",
                frame.len()
            )));
        }
        Ok(())
    }

    fn submit(&self, request: &UpstreamRequest) -> Result<PendingTransmission> {
        if self.upstream.is_closed() {
            self.failed(MetricOutcome::Unavailable);
            return Err(BrokerError::UpstreamUnavailable {
                detail: "this connection has stopped taking frames".to_owned(),
            });
        }
        if matches!(request.body, UpstreamBody::Approval { .. }) {
            return self.answer(request);
        }
        self.request(request)
    }
}

/// What the owner did with one frame, for a caller that watches it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Carried {
    /// A request the upstream sent, recorded and forwarded to the client.
    UpstreamRequest {
        /// The method it named.
        method: kr_protocol::ids::UpstreamMethod,
        /// The resource it created, when it expects a response.
        resource_id: Option<PendingResourceId>,
    },
    /// A reverse request the upstream asked this host to perform.
    ///
    /// It was recorded with its one answer admitted, and it runs away from this reader: its answer
    /// reaches the upstream when the operation has finished, been refused or overrun its deadline,
    /// and that answer's fate settles the resource.
    Reverse {
        /// What was asked for.
        operation: ReverseOperation,
        /// The resource the request was recorded as.
        resource_id: PendingResourceId,
    },
    /// A request the client made of the upstream, forwarded under an identifier of this host's.
    ClientRequest {
        /// The identifier this host sent it under.
        upstream_request_id: UpstreamRequestId,
        /// How the connection's own table classified the method it named.
        classification: kr_protocol::gateway::NativeClassification,
        /// True when admitting it suspended this instance's rich mutations.
        suspended_rich_mutations: bool,
    },
    /// A notification the client sent, forwarded as it is.
    ClientNotification {
        /// How the connection's own table classified the method it named.
        classification: kr_protocol::gateway::NativeClassification,
        /// True when admitting it suspended this instance's rich mutations.
        suspended_rich_mutations: bool,
    },
    /// A reply the upstream sent to a request the client made, returned to the client.
    ClientReply {
        /// The identifier this host had sent it under.
        upstream_request_id: UpstreamRequestId,
        /// True when the reply was queued for the client.
        returned: bool,
    },
    /// The client's own answer to a request that another answer had taken or that had ended, which
    /// was not forwarded.
    ///
    /// The connection goes on: the server's own word that the request was answered is what clears
    /// the terminal's prompt. This is a report of what became of the frame and nothing is
    /// recorded for it; the state is where the resource stands.
    ClientAnswerLate {
        /// The resource the answer was for.
        resource_id: PendingResourceId,
        /// Where it stands.
        state: PendingState,
    },
    /// The client's own answer, admitted and queued for the upstream.
    ///
    /// What the resource becomes is what the write turns out to be, which the owner settles: a
    /// frame that went resolves it and a frame that went in part leaves it uncertain.
    ClientAnswer {
        /// The resource it answers.
        resource_id: PendingResourceId,
    },
    /// A reply to one of this host's own requests, given to whatever was waiting for it.
    HostReply {
        /// The identifier this host sent the request under.
        upstream_request_id: UpstreamRequestId,
        /// True when something was still waiting for it.
        awaited: bool,
    },
    /// A response the upstream sent for a request of its own.
    UpstreamResponse,
}

/// Why one connection's owner stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Closure {
    /// An end closed.
    ///
    /// Closing an attachment is not an exit, and nothing of the upstream is stopped for it.
    Detached,
    /// The host asked the owner to stop.
    Shutdown,
}

/// The two ends of one connection, held once so that each writer can close the other.
///
/// A writer that ends - because its write did not finish, or because admission closed - leaves
/// the other end with a queue nothing will ever take. It closes that end once it has reported
/// every frame it was holding, which is what makes the whole owner finish when any part of it
/// does. It reaches the other end weakly, so this is the only strong hold on either: when the
/// owner goes, both senders go with it, and both writers end.
#[derive(Debug)]
struct Ends {
    upstream: Sink,
    client: Sink,
}

/// What is told of each frame a connection carries.
struct FrameNote(Arc<dyn Fn() + Send + Sync>);

impl std::fmt::Debug for FrameNote {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("FrameNote")
    }
}

/// One live connection, owned by one supervised task.
#[derive(Debug)]
pub struct Duplex {
    broker: Arc<Broker>,
    connection: GatewayConnectionId,
    framing: Framing,
    ends: Arc<Ends>,
    outstanding: Arc<Outstanding>,
    site: kr_protocol::ids::EnvironmentId,
    os_user: String,
    stopping: Arc<tokio::sync::Notify>,
    stopped: Arc<std::sync::atomic::AtomicBool>,
    /// How many reverse operations may run at once on this connection.
    ///
    /// A place is held until the platform returns from the operation, not until its deadline, so a
    /// stalled filesystem holds a bounded number of threads however many requests arrive.
    reverse_slots: Arc<tokio::sync::Semaphore>,
    /// How long one reverse operation has before the upstream is told it did not finish, in
    /// milliseconds.
    reverse_deadline_ms: AtomicU64,
    /// What is told of every frame this connection carries, once something has asked to be.
    activity: std::sync::OnceLock<FrameNote>,
    /// The method of the route of the agent's own words that the connection's table declares,
    /// where it declares one: kept from the day the connection opened, so that the test of a
    /// frame's method needs no lock.
    words_method: Option<UpstreamMethod>,
    /// A pause immediately before the next reverse operation touches the filesystem, which this
    /// host's own tests arm to stand at that point. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    reverse_pause: std::sync::Mutex<Option<ReversePause>>,
}

/// The two ends of one armed pause: what says the operation arrived, and what lets it go.
#[cfg(feature = "testing")]
type ReversePause = (
    std::sync::mpsc::SyncSender<()>,
    std::sync::mpsc::Receiver<()>,
);

impl Duplex {
    /// Builds one owner over an already-opened gateway connection and the two ends it writes to.
    ///
    /// The future it returns is the owner's own write work; it must be driven for anything to
    /// reach either end.
    #[allow(clippy::too_many_arguments)]
    pub fn new<U, C>(
        broker: Arc<Broker>,
        connection: GatewayConnectionId,
        framing: Framing,
        upstream: U,
        client: C,
        site: kr_protocol::ids::EnvironmentId,
        os_user: impl Into<String>,
    ) -> (Arc<Self>, impl std::future::Future<Output = ()> + Send)
    where
        U: AsyncWrite + Unpin + Send + 'static,
        C: AsyncWrite + Unpin + Send + 'static,
    {
        let failing = Stopping {
            stopping: Arc::new(tokio::sync::Notify::new()),
            stopped: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        };
        let ends: Arc<std::sync::OnceLock<std::sync::Weak<Ends>>> =
            Arc::new(std::sync::OnceLock::new());
        let (to_upstream, upstream_writes) =
            sink(framing, upstream, failing.clone(), Peer::client(&ends));
        let (to_client, client_writes) =
            sink(framing, client, failing.clone(), Peer::upstream(&ends));
        let both = Arc::new(Ends {
            upstream: to_upstream,
            client: to_client,
        });
        let _ = ends.set(Arc::downgrade(&both));
        let words_method = broker.words_method_of(connection);
        let owner = Arc::new(Self {
            broker,
            connection,
            framing,
            ends: both,
            outstanding: Arc::new(Outstanding::default()),
            site,
            os_user: os_user.into(),
            stopping: Arc::clone(&failing.stopping),
            stopped: Arc::clone(&failing.stopped),
            reverse_slots: Arc::new(tokio::sync::Semaphore::new(
                crate::broker::host::MAX_REVERSE_IN_FLIGHT,
            )),
            reverse_deadline_ms: AtomicU64::new(
                u64::try_from(crate::broker::host::REVERSE_DEADLINE.as_millis())
                    .unwrap_or(u64::MAX),
            ),
            activity: std::sync::OnceLock::new(),
            words_method,
            #[cfg(feature = "testing")]
            reverse_pause: std::sync::Mutex::new(None),
        });
        let sweeping = {
            // The sweep watches the owner rather than owning it. A strong reference here would
            // keep a connection alive after the last caller let go of it, so the supervisor would
            // be the only thing that could ever end one. Holding it weakly means the opposite: a
            // dropped owner drops both ends, the writers see their queues close and finish, and
            // this ends with them.
            let owner = Arc::downgrade(&owner);
            async move { Self::sweep_while_held(&owner).await }
        };
        let writes = async move {
            tokio::join!(upstream_writes, client_writes, sweeping);
        };
        (owner, writes)
    }

    /// Gives up the client requests the upstream has stopped answering, and tells the client.
    ///
    /// It runs beside the two writers and ends with them. A request nothing will ever answer is an
    /// entry nothing would ever remove, so the deadline is what removes it, and the client is told
    /// rather than left holding an identifier this host has forgotten.
    async fn sweep_while_held(owner: &std::sync::Weak<Self>) {
        loop {
            // Taken for the work and let go of before the wait, so a caller that drops the last
            // owner while this is waiting is not held up by this reference.
            let Some(held) = owner.upgrade() else {
                // Nothing holds the owner any more. There is no client end left to tell and no
                // map left to empty: both went with it.
                return;
            };
            if held.stopped.load(Ordering::Acquire) {
                break;
            }
            for (id, client) in held.outstanding.expired() {
                held.counted()
                    .inspect(|counted| counted.failed(MetricOutcome::Timeout));
                held.refuse_to_client(&id, &client, "the upstream did not answer this request");
            }
            let stopping = Arc::clone(&held.stopping);
            drop(held);
            tokio::select! {
                () = tokio::time::sleep(SWEEP_INTERVAL) => {}
                () = stopping.notified() => break,
            }
        }
        // The connection is ending while someone still holds it. Everything still waiting is
        // given up here rather than left in a map nobody will read again.
        let Some(held) = owner.upgrade() else {
            return;
        };
        for (id, client) in held.outstanding.abandon() {
            held.give_up(
                &id,
                &client,
                "this connection ended before the upstream answered",
            );
        }
    }

    /// Ends this connection, because something on it can no longer be carried.
    ///
    /// Nothing is replayed and nothing is retried: section 11 says a connection that cannot safely
    /// continue says so. Admission closes on both ends so nothing new is taken, and both readers
    /// stop, which is what tears the connection down.
    fn fail(&self, why: &str) {
        self.stopped.store(true, Ordering::Release);
        self.stopping.notify_waiters();
        self.abandon_client_requests(why);
        self.ends.upstream.close();
        self.ends.client.close();
    }

    /// Tells the client that one of its own requests will not be answered.
    ///
    /// Returns true when the terminal was told. A refusal that cannot be handed over is a person
    /// left waiting on a reply that is not coming, so its caller ends the connection instead.
    fn give_up(&self, id: &UpstreamRequestId, client: &ClientId, why: &str) -> bool {
        // The server may have read it, and nothing will say what it did.
        self.broker
            .client_request_given_up(self.connection, id, true);
        refusal_frame(&self.broker, self.connection, id, client, why)
            .is_some_and(|encoded| self.ends.client.queue(&encoded).is_ok())
    }

    /// Returns how many of the client's own requests are waiting for the upstream.
    #[must_use]
    pub fn forwarded_client_requests(&self) -> usize {
        self.outstanding.forwarded_count()
    }

    /// Returns the connection this owner speaks for.
    #[must_use]
    pub const fn connection(&self) -> GatewayConnectionId {
        self.connection
    }

    /// Where this connection's adapter failures are counted, when its package is a bundled one.
    fn counted(&self) -> Option<Counted> {
        let connection = self.broker.connection(self.connection)?;
        Counted::of(&self.broker, &connection)
    }

    /// Returns what carries prepared operations to this connection's upstream.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UnknownSubject`] when the connection is not one the broker holds.
    pub fn dispatch(&self) -> Result<Arc<Dispatch>> {
        let connection = self.broker.connection(self.connection).ok_or_else(|| {
            BrokerError::unknown(format!("no gateway connection {}", self.connection))
        })?;
        Ok(Arc::new(Dispatch {
            connection: self.connection,
            upstream: self.ends.upstream.clone(),
            outstanding: Arc::clone(&self.outstanding),
            rich: connection.rich.clone(),
            reading: connection.reading.clone().unwrap_or_default(),
            params_field: connection.table.params_field.clone(),
            request_id_field: connection.table.request_id_field.clone(),
            method_field: connection.table.method_field.clone(),
            counted: Counted::of(&self.broker, &connection),
        }))
    }

    /// Returns how many bytes are waiting to be written to the upstream.
    #[must_use]
    pub fn queued_to_upstream(&self) -> usize {
        self.ends.upstream.queued_bytes()
    }

    /// Asks this owner to stop reading both ends, and stops either end taking new frames.
    ///
    /// Frames already queued are still written: a shutdown that dropped them would leave an answer
    /// this host had admitted unsent while its resource said it had gone. Nothing new is taken,
    /// because a frame admitted into a connection that is going away is a frame whose bytes would
    /// never be written while its caller waited.
    pub fn shutdown(&self) {
        self.stopped.store(true, Ordering::Release);
        self.stopping.notify_waiters();
        // Given up while the client end is still taking frames, so the terminal is actually told
        // about the requests this connection is ending with rather than told into a closed end.
        self.abandon_client_requests("this connection ended before the upstream answered");
        self.outstanding.end_claims();
        self.ends.upstream.close();
        self.ends.client.close();
    }

    /// Gives up every request of the client's this connection is still holding, and says why.
    ///
    /// This runs as the connection ends, so a refusal the client end can no longer take changes
    /// nothing: there is nothing left to stop.
    fn abandon_client_requests(&self, why: &str) {
        for (id, client) in self.outstanding.abandon() {
            self.give_up(&id, &client, why);
        }
    }

    /// Tells the client one of its requests is refused, and ends the connection if it cannot be.
    fn refuse_to_client(&self, id: &UpstreamRequestId, client: &ClientId, why: &str) {
        if !self.give_up(id, client, why) {
            self.fail("a refusal could not be handed to the terminal");
        }
    }

    /// Returns true when this owner has been asked to stop.
    #[must_use]
    pub fn stopping(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    /// Refuses a frame that arrived after this connection was asked to stop.
    ///
    /// The admission is what the refusal is about. A frame admitted here would record an intent,
    /// retain a source and take a mapping for a connection whose writers have finished, and
    /// nothing would ever empty any of it.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UpstreamUnavailable`] when the owner has been asked to stop.
    fn still_serving(&self) -> Result<()> {
        if self.stopped.load(Ordering::Acquire) {
            return Err(BrokerError::UpstreamUnavailable {
                detail: "this connection has stopped serving".to_owned(),
            });
        }
        Ok(())
    }

    /// Carries one frame the upstream sent.
    ///
    /// # Errors
    ///
    /// Returns whatever the broker refuses, and [`BrokerError::UpstreamUnavailable`] when the
    /// client end cannot take the frame.
    pub async fn from_upstream(&self, frame: &[u8], now: TimestampMs) -> Result<Carried> {
        self.carry_upstream(frame, now, self.broker.observation.privacy_mark())
    }

    fn carry_upstream(
        &self,
        frame: &[u8],
        now: TimestampMs,
        privacy: PrivacyMark,
    ) -> Result<Carried> {
        self.still_serving()?;
        // A request names a method and a response does not, which is the one distinction the
        // qualified table guarantees. Asking the broker to correlate a request would resolve a
        // resource on the strength of a matching identifier alone.
        let arrival = match self.broker.receive_marked_upstream(
            self.connection,
            frame,
            self.site,
            &self.os_user,
            now,
            privacy,
        ) {
            Ok(arrival) => arrival,
            Err(_) => return self.upstream_response(frame, now, privacy),
        };
        let (forwarded, resource) = match arrival {
            crate::broker::UpstreamArrival::Forward {
                forwarded,
                resource,
            } => (forwarded, resource),
            // What the upstream asks this host to do was admitted with its one answer. It runs
            // away from this reader, so a slow or stalled file holds its own work and nothing the
            // upstream says behind it.
            crate::broker::UpstreamArrival::Reverse(admission) => {
                let operation = admission.reverse.operation;
                let resource_id = admission.resource_id;
                self.run_reverse(admission);
                return Ok(Carried::Reverse {
                    operation,
                    resource_id,
                });
            }
        };
        // Recorded first, forwarded second. Section 11 puts the record before the forwarding so
        // that a crash in between leaves a request this host knows about rather than one it does
        // not.
        //
        // Queued, not awaited. Waiting here for the client's own socket would hold this reader,
        // and everything the upstream said behind this frame, behind one end that is not
        // draining. What the write turns out to be is the owner's to act on.
        self.ends.client.queue(frame)?;
        let resource_id = resource.map(|resource| resource.resource_id);
        // Interpreted after it was recorded and forwarded, never before: the terminal's own
        // answer does not wait for a meaning, and a component that decodes it is asked later. A
        // request the connector's table does not answer, or one nothing may decode, stays opaque
        // and the terminal answers it.
        if let Some(resource_id) = resource_id {
            let _ = self.broker.interpret_request(resource_id, now);
        }
        self.broker.read_marked_upstream_frame(
            self.connection,
            &forwarded.method,
            frame,
            now,
            privacy,
        );
        // The agent's own words, from the frame the upstream sent, after it went on to the client.
        // The test of the method takes no lock; the frame is read under none either.
        if self.words_method.as_ref() == Some(&forwarded.method) {
            self.broker.read_agent_words(self.connection, frame, now);
        }
        Ok(Carried::UpstreamRequest {
            method: forwarded.method,
            resource_id,
        })
    }

    /// Carries one frame the upstream sent that is not a request.
    fn upstream_response(
        &self,
        frame: &[u8],
        now: TimestampMs,
        privacy: PrivacyMark,
    ) -> Result<Carried> {
        let request = self.broker.correlate_response(self.connection, frame)?;
        // This host's own namespace is looked at first and separately. A reply to something this
        // host asked for never reaches the arbitration, whatever identifier the upstream's own
        // pending requests happen to be using.
        if is_host_minted(&request.upstream) {
            // A reply to something the client asked for goes back to the client, under the
            // identifier the client used. It is never an answer to a request of this host's, and
            // it never reaches the arbitration.
            if let Some(client_identifier) = self.outstanding.client_identifier(&request.upstream) {
                // What the reply says about the terminal's conversation is read before the
                // terminal is given it.
                self.broker
                    .client_replied(self.connection, &request.upstream, frame, now, privacy);
                let returned = self.return_to_client(frame, &client_identifier);
                if returned.is_err() {
                    // The mapping has been taken and the reply cannot be handed over, so this
                    // client will never learn what its request did. That is a connection this host
                    // cannot go on serving rather than one reply to lose quietly.
                    self.fail("a reply to the terminal's own request could not be handed over");
                }
                return Ok(Carried::ClientReply {
                    upstream_request_id: request.upstream,
                    returned: returned?,
                });
            }
            let reply = read_reply(
                self.broker.as_ref(),
                self.connection,
                frame,
                &request.upstream,
            )?;
            let awaited = self.outstanding.answer(reply);
            return Ok(Carried::HostReply {
                upstream_request_id: request.upstream,
                awaited,
            });
        }
        self.broker.upstream_response(self.connection, frame, now)?;
        Ok(Carried::UpstreamResponse)
    }

    /// Carries one frame the native client sent.
    ///
    /// The answer is admitted before anything is queued, transmitted next, and recorded last. A
    /// frame that went out in part leaves the resource uncertain, because an answer whose fate
    /// nobody can establish is never answered a second time.
    ///
    /// # Errors
    ///
    /// Returns whatever the broker refuses, including the refusal of a second answer to one
    /// request.
    pub async fn from_client(&self, frame: &[u8], now: TimestampMs) -> Result<Carried> {
        self.carry_client(frame, now, self.broker.observation.privacy_mark())
            .await
    }

    async fn carry_client(
        &self,
        frame: &[u8],
        now: TimestampMs,
        privacy: PrivacyMark,
    ) -> Result<Carried> {
        self.still_serving()?;
        // A frame that names a method is the client asking the upstream for something, not the
        // client answering the upstream. Reading every client frame as an answer would leave the
        // native terminal's own requests and notifications with nowhere to go.
        if let Some(named) = self.client_request(frame)? {
            return self.forward_to_upstream(named, now, privacy).await;
        }
        // The admission is held by a guard that outlives this reader. Settling is what the write
        // finishing means, and the write finishing is the owner's to report: an answer whose fate
        // nobody establishes is one the guard settles uncertain, whether the reader is cancelled,
        // the connection ends, or the frame goes out in part.
        let answer = match self.broker.admit_native_answer(self.connection, frame, now) {
            Ok(answer) => answer,
            Err(error) => {
                // An answer to a request another answer already took, or that has ended, is not a
                // fault of the connection: it is not forwarded, and the connection goes on.
                if let Some((resource_id, state)) =
                    self.broker.answer_arrived_late(self.connection, frame)
                {
                    return Ok(Carried::ClientAnswerLate { resource_id, state });
                }
                return Err(error);
            }
        };
        let admitted = AdmittedAnswer {
            broker: Arc::clone(&self.broker),
            answer: Some(answer),
        };
        let resource_id = admitted.resource_id();
        let body = admitted.frame().to_vec();
        // The guard travels with the work that reports the write. If the frame is refused here it
        // is dropped instead, which settles the resource uncertain: the admission was spent and
        // no answer went.
        self.ends.upstream.queue_then(
            &body,
            Some(Completion::new(move |delivery| admitted.settle(delivery))),
        )?;
        Ok(Carried::ClientAnswer { resource_id })
    }

    /// Reads one frame the client sent, when it is a request or a notification of its own.
    fn client_request(&self, frame: &[u8]) -> Result<Option<ClientFrame>> {
        let held = self.broker.connection(self.connection).ok_or_else(|| {
            BrokerError::unknown(format!("no gateway connection {}", self.connection))
        })?;
        let body: serde_json::Value = serde_json::from_slice(frame).map_err(|error| {
            BrokerError::invalid(format!("this frame is not readable: {error}"))
        })?;
        let Some(members) = body.as_object() else {
            return Err(BrokerError::invalid("a native frame is a JSON object"));
        };
        if !members.contains_key(&held.table.method_field) {
            return Ok(None);
        }
        // The client is not the upstream, and it does not get to mint identifiers in this host's
        // namespace either: an identifier that looked like one of this host's would come back as
        // an answer to something this host asked for.
        let identifier = match members.get(&held.table.request_id_field) {
            None => None,
            Some(raw) => {
                // The spelling is bounded, not the text it decodes to: the reply carries the
                // spelling back, and one written in escapes is several times as long.
                let spelled = splice::find_member(frame, &held.table.request_id_field)?;
                let well_formed = match raw {
                    serde_json::Value::String(_) => spelled
                        .as_ref()
                        .is_some_and(|span| span.len() <= MAX_CLIENT_IDENTIFIER_BYTES),
                    serde_json::Value::Number(number) => number.is_i64() || number.is_u64(),
                    _ => false,
                };
                if !well_formed {
                    return Err(BrokerError::invalid(format!(
                        "a request identifier is an integer or a string spelled in at most \
                         {MAX_CLIENT_IDENTIFIER_BYTES} bytes"
                    )));
                }
                if serde_json::to_string(raw)
                    .ok()
                    .and_then(|text| UpstreamRequestId::new(text).ok())
                    .is_some_and(|id| is_host_minted(&id))
                {
                    return Err(BrokerError::invalid(format!(
                        "{raw} begins with {HOST_REQUEST_PREFIX}, which names the requests this \
                         host sends, and a client request cannot be one of those"
                    )));
                }
                // The text as the client wrote it, so the reply carries back the same one.
                let span = spelled.ok_or_else(|| {
                    BrokerError::invalid("this frame's identifier could not be read as written")
                })?;
                let text = std::str::from_utf8(&frame[span])
                    .map_err(|_| BrokerError::invalid("this frame's identifier is not text"))?;
                Some(ClientId(text.to_owned()))
            }
        };
        Ok(Some(ClientFrame {
            identifier,
            request_id_field: held.table.request_id_field.clone(),
            frame: frame.to_vec(),
        }))
    }

    /// Carries one request or notification of the client's to the upstream.
    ///
    /// The frame is admitted before it is queued. The client is the person's own terminal and the
    /// upstream is the agent, and a frame the terminal writes changes upstream state exactly as a
    /// frame the agent writes does; so it is classified with the table this host pinned, its bytes
    /// are retained (unless the method carries a credential, which is forwarded whole and kept
    /// nowhere), its intent is recorded, and a method the table does not classify suspends
    /// this instance's rich mutations before anything is written.
    ///
    /// A notification is then written as it is: there is nothing to correlate. A request is
    /// rewritten under an identifier of this host's own and the client's identifier is kept, so
    /// the upstream's answer comes back to the client under the identifier the client used.
    async fn forward_to_upstream(
        &self,
        named: ClientFrame,
        now: TimestampMs,
        privacy: PrivacyMark,
    ) -> Result<Carried> {
        let ClientFrame {
            identifier,
            request_id_field,
            frame,
        } = named;
        let Some(client_identifier) = identifier else {
            let admitted = self.broker.admit_marked_client_request(
                self.connection,
                &frame,
                None,
                now,
                privacy,
            )?;
            let carried = Carried::ClientNotification {
                classification: admitted.classification,
                suspended_rich_mutations: admitted.suspends_rich_mutations,
            };
            // A notification has nothing to rewrite, and goes out as the terminal wrote it.
            self.queue_client_frame(&frame, admitted, None)?;
            return Ok(carried);
        };
        let upstream_request_id = self.outstanding.allocate()?;
        let admitted = self.broker.admit_marked_client_request(
            self.connection,
            &frame,
            Some(&upstream_request_id),
            now,
            privacy,
        )?;
        let carried = Carried::ClientRequest {
            upstream_request_id: upstream_request_id.clone(),
            classification: admitted.classification,
            suspended_rich_mutations: admitted.suspends_rich_mutations,
        };
        // Only the identifier is replaced, in the bytes the terminal wrote. The rest of the frame,
        // the spelling of its numbers and the order of its members included, goes out as it was
        // written and as the source event retained it.
        let encoded =
            splice::replace_member(&frame, &request_id_field, upstream_request_id.as_str())?;
        // The mapping goes in before the bytes, so an answer that arrives at once finds it. It is
        // bounded: a client that asks more than this connection can have outstanding is refused
        // here, with its intent recorded as unsent, rather than growing a map only the upstream
        // could empty.
        if let Err(error) = self
            .outstanding
            .forwarding(&upstream_request_id, client_identifier.clone())
        {
            settled(
                self.broker
                    .client_request_settled(&admitted, ClientRequestOutcome::Unsent),
            );
            // Refused in place, and the terminal is told under its own identifier: a request this
            // connection cannot carry is an answer the person gets now rather than a wait that
            // never ends.
            self.refuse_to_client(
                &upstream_request_id,
                &client_identifier,
                "this connection cannot carry another request until the upstream answers one",
            );
            return Err(error);
        }
        // A refusal here is reported and nothing more. The frame's own work has already run for
        // the frame that never went: it gave the mapping back and answered the terminal under its
        // own identifier, and doing that again here would answer one request twice.
        self.queue_client_frame(&encoded, admitted, Some(upstream_request_id))?;
        Ok(carried)
    }

    /// Queues one frame of the client's and leaves the rest to the owner.
    ///
    /// Nothing here waits for the socket. What the write turns out to be is recorded against the
    /// intent by the writer itself, in the order the frames went, and a request whose bytes never
    /// went gives its identifier mapping back.
    fn queue_client_frame(
        &self,
        encoded: &[u8],
        admitted: crate::broker::ClientRequest,
        forwarded: Option<UpstreamRequestId>,
    ) -> Result<()> {
        let broker = Arc::clone(&self.broker);
        let outstanding = Arc::clone(&self.outstanding);
        let connection = self.connection;
        let client_end = self.ends.client.clone();
        let failing = Stopping {
            stopping: Arc::clone(&self.stopping),
            stopped: Arc::clone(&self.stopped),
        };
        let queued = self.ends.upstream.queue_then(
            encoded,
            Some(Completion::new(move |delivery| {
                settled(broker.client_request_settled(&admitted, outcome_of(delivery)));
                if delivery != Delivery::Transmitted
                    && let Some(id) = forwarded.as_ref()
                {
                    // The bytes did not go, so nothing will ever answer this. The terminal is
                    // waiting on it under its own identifier, so it is told here rather than left
                    // waiting; a refusal that cannot be handed over ends the connection, which is
                    // the same rule every other refusal follows.
                    if let Some(client) = outstanding.client_identifier(id) {
                        let told = refusal_frame(
                            &broker,
                            connection,
                            id,
                            &client,
                            "this connection could not carry the request",
                        )
                        .is_some_and(|encoded| client_end.queue(&encoded).is_ok());
                        if !told {
                            failing.stop();
                        }
                    }
                }
            })),
        );
        queued.map(|_| ())
    }

    /// Runs one admitted reverse request away from the reader, and answers it once.
    ///
    /// The admission was taken with the request's record and the marker is committed, so this is
    /// the only answer the request will get and a restart will not run it again. What remains is
    /// the order section 11 asks of any answer: the operation runs, its answer is queued on the
    /// upstream end, and the writer that establishes what reached the socket settles the resource.
    ///
    /// The operation holds one of this connection's [`MAX_REVERSE_IN_FLIGHT`] places until the
    /// platform returns from it. A request that finds none is refused without running. One that
    /// passes the deadline is answered at the deadline, and its outcome is recorded as unknown if
    /// it could have changed a file.
    ///
    /// [`MAX_REVERSE_IN_FLIGHT`]: crate::broker::host::MAX_REVERSE_IN_FLIGHT
    fn run_reverse(&self, admission: crate::broker::ReverseAdmission) {
        let crate::broker::ReverseAdmission {
            reverse,
            plan,
            shape,
            ..
        } = admission;
        let operation = reverse.operation;
        // The guard exists before anything can go wrong, so every path from here settles the
        // resource: an answer that went, one that did not, and work that was dropped half way.
        let answer = HostAnswer {
            broker: Arc::clone(&self.broker),
            request: Some(reverse.request.clone()),
        };
        let work = match plan {
            crate::broker::host::Plan::Refuse(refusal) => Run::Answer(Performed {
                answer: crate::broker::host::Answer::Refused(refusal),
                certain: true,
            }),
            crate::broker::host::Plan::Perform(performance) => {
                match Arc::clone(&self.reverse_slots).try_acquire_owned() {
                    Ok(slot) => Run::Perform(performance, slot),
                    Err(_) => Run::Answer(Performed::not_run(format!(
                        "this connection already has {} reverse operations running, so {} was \
                         not started",
                        crate::broker::host::MAX_REVERSE_IN_FLIGHT,
                        operation.as_str()
                    ))),
                }
            }
        };
        let deadline =
            std::time::Duration::from_millis(self.reverse_deadline_ms.load(Ordering::Acquire));
        let upstream = self.ends.upstream.clone();
        let failing = Stopping {
            stopping: Arc::clone(&self.stopping),
            stopped: Arc::clone(&self.stopped),
        };
        #[cfg(feature = "testing")]
        let pause = match &work {
            Run::Perform(..) => self.take_reverse_pause(),
            Run::Answer(_) => None,
        };
        let upstream_request_id = reverse.request.upstream;
        tokio::spawn(async move {
            let performed = match work {
                Run::Answer(performed) => performed,
                Run::Perform(performance, slot) => {
                    let running = tokio::task::spawn_blocking(move || {
                        // Held for as long as the platform has the operation, which can be past
                        // the deadline: the place is what bounds the threads a stalled file holds.
                        let _slot = slot;
                        #[cfg(feature = "testing")]
                        if let Some((arrived, go)) = pause {
                            let _ = arrived.send(());
                            if go.recv().is_err() {
                                return Performed::not_run(
                                    "this host stopped before the operation ran",
                                );
                            }
                        }
                        performance.perform()
                    });
                    match tokio::time::timeout(deadline, running).await {
                        Ok(Ok(performed)) => performed,
                        // The operation panicked part way. A read changed nothing; a write may
                        // have, and the answer says so.
                        Ok(Err(_)) => Performed::interrupted(operation),
                        Err(_) => Performed::overran(operation, deadline),
                    }
                }
            };
            let frame =
                crate::broker::host::answer_frame(&shape, &upstream_request_id, &performed.answer);
            let certain = performed.certain;
            let queued = upstream.queue_then(
                &frame,
                Some(Completion::new(move |delivery| {
                    answer.settle(delivery, certain);
                })),
            );
            if queued.is_err() {
                // The refused frame's own work has settled the resource uncertain. The upstream
                // is waiting on an answer this connection cannot carry, so the connection cannot
                // safely go on.
                failing.stop();
            }
        });
    }

    /// Returns how many reverse operations the platform has not yet returned from on this
    /// connection.
    ///
    /// An operation counts until the platform returns from it, which can be after its deadline and
    /// after its answer went: this is what bounds the threads a stalled file holds, and zero is the
    /// point after which no operation of this connection can do anything more.
    #[must_use]
    pub fn reverse_operations_running(&self) -> usize {
        crate::broker::host::MAX_REVERSE_IN_FLIGHT
            .saturating_sub(self.reverse_slots.available_permits())
    }

    /// Sets how long the upstream has to answer one operation of this host's after it was written.
    ///
    /// It exists so that this host's own tests can reach the deadline without waiting out the
    /// shipped one. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    pub fn set_acknowledgement_deadline(&self, deadline: std::time::Duration) {
        self.outstanding.acknowledgement_ms.store(
            u64::try_from(deadline.as_millis()).unwrap_or(u64::MAX),
            Ordering::Release,
        );
    }

    /// Sets how long this connection's reverse operations have before the upstream is told they
    /// did not finish.
    ///
    /// It exists so that this host's own tests can reach the deadline without waiting out the
    /// shipped one. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    pub fn set_reverse_deadline(&self, deadline: std::time::Duration) {
        self.reverse_deadline_ms.store(
            u64::try_from(deadline.as_millis()).unwrap_or(u64::MAX),
            Ordering::Release,
        );
    }

    /// Stops the next reverse operation this connection performs immediately before it touches
    /// the filesystem, for this host's own tests.
    ///
    /// The admission has been taken and the marker committed by then, and nothing of the
    /// operation has happened, which is the interval section 24 divides. Returns the end that says
    /// the operation has arrived there, and the end that lets it go. Dropping that end without
    /// sending abandons the operation, as a process that ended there would. The pause fires once.
    #[cfg(feature = "testing")]
    pub fn pause_before_reverse_operation(
        &self,
    ) -> (
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::SyncSender<()>,
    ) {
        let (arrived, watch) = std::sync::mpsc::sync_channel(1);
        let (release, go) = std::sync::mpsc::sync_channel(1);
        *self
            .reverse_pause
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((arrived, go));
        (watch, release)
    }

    /// Takes the armed pause, where one is armed.
    #[cfg(feature = "testing")]
    fn take_reverse_pause(&self) -> Option<ReversePause> {
        self.reverse_pause
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
    }

    /// Writes one upstream reply back to the client under the identifier the client used.
    fn return_to_client(&self, frame: &[u8], client_identifier: &ClientId) -> Result<bool> {
        let held = self.broker.connection(self.connection).ok_or_else(|| {
            BrokerError::unknown(format!("no gateway connection {}", self.connection))
        })?;
        // The reply goes back as the upstream wrote it, under the identifier the terminal wrote.
        let encoded =
            splice::replace_member(frame, &held.table.response_id_field, &client_identifier.0)?;
        // Queued, not awaited: this runs inside the upstream reader, and waiting here for the
        // client to drain would hold every frame behind it. The delivery is still watched, so a
        // reply that does not reach the client ends the connection rather than disappearing.
        let failing = Stopping {
            stopping: Arc::clone(&self.stopping),
            stopped: Arc::clone(&self.stopped),
        };
        let client = self.ends.client.clone();
        self.ends
            .client
            .queue_then(
                &encoded,
                Some(Completion::new(move |delivery| {
                    if delivery != Delivery::Transmitted {
                        client.close();
                        failing.stop();
                    }
                })),
            )
            .map(|_| true)
    }

    /// Has `note` called for every frame this connection takes from either end, before the frame is
    /// carried. It is set once: a second call changes nothing.
    ///
    /// The session uses it to look at the processes it owns while an agent is busy, since what an
    /// agent starts is started in answer to a frame.
    pub fn on_frame(&self, note: impl Fn() + Send + Sync + 'static) {
        let _ = self.activity.set(FrameNote(Arc::new(note)));
    }

    /// Reads one end for as long as it has frames, carrying each one.
    ///
    /// `upstream` says which end this is. The loop ends when the end closes, when the owner is
    /// asked to stop, when the end cannot be read, and when a frame it sent was taken and not
    /// carried. Those last two end the connection too: both ends close, and the terminal is told,
    /// under its own identifiers, about what it was waiting on. A frame refused in place and
    /// answered in place was carried, and does not end anything.
    pub async fn serve<R: AsyncRead + Unpin>(self: &Arc<Self>, reader: R, upstream: bool) {
        self.serve_after(reader, upstream, Vec::new()).await;
    }

    /// The same, continuing from bytes that were already read off this end.
    ///
    /// Authenticating a connection means reading its first frame, and one read can hand back more
    /// than one frame. What was read and not used is given back here rather than dropped, so the
    /// request a bridge wrote immediately after its hello is not lost.
    pub async fn serve_after<R: AsyncRead + Unpin>(
        self: &Arc<Self>,
        mut reader: R,
        upstream: bool,
        held: Vec<u8>,
    ) {
        let mut buffer = held;
        // The first frame can span reads. All subsequent frames in the buffer start in
        // the latest read, even if the first frame's callback changes privacy mode.
        let mut first = self.broker.observation.privacy_mark();
        let mut latest = first;
        let mut chunk = [0_u8; 8192];
        loop {
            loop {
                match self.framing.decode(&mut buffer) {
                    Ok(Some(frame)) => {
                        if let Some(note) = self.activity.get() {
                            (note.0)();
                        }
                        let now = kr_ipc::now_ms();
                        let privacy = std::mem::replace(&mut first, latest);
                        let carried = if upstream {
                            self.carry_upstream(&frame, now, privacy)
                        } else {
                            self.carry_client(&frame, now, privacy).await
                        };
                        // A frame this host took off the socket either reaches the other end or
                        // this connection ends. Nothing here can answer the peer under an
                        // identifier it would recognise for every failure - a notification has
                        // none, and an upstream has no path back at all - so a frame that was
                        // taken and not carried is a connection that cannot safely continue,
                        // which is what section 11 says to say out loud. What was refused in
                        // place, and answered in place, came back as carried.
                        if let Err(error) = carried {
                            self.fail(&format!("a frame could not be carried: {error}"));
                            return;
                        }
                    }
                    Ok(None) => break,
                    // The stream is no longer one this framing can read, so this end is done and
                    // so is the connection: the terminal is told about what it was waiting on.
                    Err(error) => {
                        self.fail(&format!(
                            "the connection sent something unreadable: {error}"
                        ));
                        return;
                    }
                }
            }
            // The notification is made before the flag is read: a stop sets the flag and then
            // wakes the waiters it finds, so a stop that lands between the two is seen by one of
            // them and cannot be slept through.
            let stop = self.stopping.notified();
            tokio::pin!(stop);
            if self.stopped.load(Ordering::Acquire) {
                return;
            }
            // Mark the poll that supplies bytes. An idle reader can wait through a
            // privacy change without receiving any part of the next frame.
            let reading = reader.read(&mut chunk);
            tokio::pin!(reading);
            let read = tokio::select! {
                read = std::future::poll_fn(|cx| {
                    latest = self.broker.observation.privacy_mark();
                    reading.as_mut().poll(cx)
                }) => read,
                () = &mut stop => return,
            };
            match read {
                Ok(0) => return,
                Err(error) => {
                    self.fail(&format!("the connection could not be read: {error}"));
                    return;
                }
                Ok(read) => {
                    if buffer.is_empty() {
                        first = latest;
                    }
                    buffer.extend_from_slice(&chunk[..read]);
                }
            }
        }
    }
}

impl Drop for Duplex {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// One frame the native client sent that is a request or a notification of its own.
#[derive(Debug)]
struct ClientFrame {
    identifier: Option<ClientId>,
    request_id_field: String,
    /// The bytes as the client wrote them, which is what the admission classifies and retains.
    frame: Vec<u8>,
}

/// Turns what reached the socket into what the client's intent is recorded as.
const fn outcome_of(delivery: Delivery) -> ClientRequestOutcome {
    match delivery {
        Delivery::Transmitted => ClientRequestOutcome::Transmitted,
        Delivery::Partial => ClientRequestOutcome::Uncertain,
        Delivery::Unsent => ClientRequestOutcome::Unsent,
    }
}

/// One admitted native answer, held until something says what happened to it.
///
/// Dropping it without saying leaves the resource uncertain, which is what an answer whose fate
/// nobody established is. That covers the writer's task ending, the reader being cancelled, and a
/// caller that returns early.
struct AdmittedAnswer {
    broker: Arc<Broker>,
    answer: Option<crate::broker::NativeAnswer>,
}

impl AdmittedAnswer {
    fn frame(&self) -> &[u8] {
        self.answer
            .as_ref()
            .map_or(&[][..], |answer| answer.frame.as_slice())
    }

    fn resource_id(&self) -> PendingResourceId {
        self.answer.as_ref().map_or_else(
            || PendingResourceId::new(kr_protocol::scalars::Uuid::from_bytes([0; 16])),
            |answer| answer.resource_id,
        )
    }

    /// Settles the resource from what actually reached the upstream.
    fn settle(mut self, delivery: Delivery) {
        let Some(answer) = self.answer.take() else {
            return;
        };
        let now = kr_ipc::now_ms();
        if delivery == Delivery::Transmitted {
            settled(self.broker.native_answer_sent(&answer, now));
        } else {
            settled(self.broker.native_answer_uncertain(&answer, now));
        }
    }
}

impl Drop for AdmittedAnswer {
    fn drop(&mut self) {
        let Some(answer) = self.answer.take() else {
            return;
        };
        settled(
            self.broker
                .native_answer_uncertain(&answer, kr_ipc::now_ms()),
        );
    }
}

/// What one admitted reverse request comes to before its answer is written.
enum Run {
    /// Perform the operation, in the place it holds.
    Perform(
        crate::broker::host::Performance,
        tokio::sync::OwnedSemaphorePermit,
    ),
    /// Answer without performing anything.
    Answer(Performed),
}

/// This host's own answer to one reverse request, held until something says what happened to it.
///
/// Dropping it without saying leaves the resource uncertain. That covers the work being dropped
/// before its answer was queued, a connection that ended first, and a writer that never reached the
/// frame: the marker says an answer may have gone, and nothing establishes that it did not.
struct HostAnswer {
    broker: Arc<Broker>,
    request: Option<kr_protocol::gateway::DownstreamRequestId>,
}

impl HostAnswer {
    /// Settles the resource from what reached the upstream and what the operation established.
    fn settle(mut self, delivery: Delivery, certain: bool) {
        let Some(request) = self.request.take() else {
            return;
        };
        let to = if delivery == Delivery::Transmitted && certain {
            PendingState::Resolved
        } else {
            PendingState::Uncertain
        };
        settled(self.broker.reverse_answered(&request, to, kr_ipc::now_ms()));
    }
}

impl Drop for HostAnswer {
    fn drop(&mut self) {
        let Some(request) = self.request.take() else {
            return;
        };
        settled(
            self.broker
                .reverse_answered(&request, PendingState::Uncertain, kr_ipc::now_ms()),
        );
    }
}

/// Reads one reply to a request this host sent.
fn read_reply(
    broker: &Broker,
    connection: GatewayConnectionId,
    frame: &[u8],
    upstream_request_id: &UpstreamRequestId,
) -> Result<UpstreamReply> {
    let held = broker
        .connection(connection)
        .ok_or_else(|| BrokerError::unknown(format!("no gateway connection {connection}")))?;
    let body: serde_json::Value = serde_json::from_slice(frame)
        .map_err(|error| BrokerError::invalid(format!("this reply is not readable: {error}")))?;
    let refusal = body
        .get(&held.table.error_field)
        .map(|error| UpstreamFailure {
            code: error
                .get("code")
                .and_then(serde_json::Value::as_i64)
                .unwrap_or(-32_603),
            message: error
                .get("message")
                .and_then(serde_json::Value::as_str)
                .map_or_else(|| error.to_string(), ToOwned::to_owned),
        });
    Ok(UpstreamReply {
        upstream_request_id: upstream_request_id.clone(),
        body,
        refusal,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The other end of a sink built on its own: there is no connection, so there is none.
    fn no_peer() -> Peer {
        Peer::client(&Arc::new(std::sync::OnceLock::new()))
    }

    /// A stop nothing is listening for, for a sink built on its own.
    fn stopping() -> Stopping {
        Stopping {
            stopping: Arc::new(tokio::sync::Notify::new()),
            stopped: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    /// One prepared plugin action, as an admission hands it to a transport.
    fn plugin_action(
        draft_id: Option<kr_protocol::ids::DraftId>,
        draft_revision: Option<kr_protocol::scalars::U64>,
    ) -> UpstreamRequest {
        UpstreamRequest {
            admitted: crate::broker::methods::Admitted::new(),
            application_instance_id: ApplicationInstanceId::new(
                kr_protocol::scalars::Uuid::from_bytes([2; 16]),
            ),
            binding_revision: kr_protocol::ids::AgentBindingRevision::new(1),
            operation: kr_protocol::gateway::RichOperation::PluginAction,
            thread_id: None,
            turn_id: None,
            body: UpstreamBody::PluginAction {
                plugin_id: kr_protocol::ids::PluginId::new("kalareach.codex").expect("valid"),
                action: kr_protocol::broker::ActionName::new("draft.attach").expect("valid"),
                draft_id,
                draft_revision,
                attachment: None,
                parameters: b"{}".to_vec(),
                operation: Some(kr_protocol::broker::PreparedOperation::UpstreamAttachment),
                token: None,
            },
        }
    }

    /// KR-REQ-23.30: what goes on the wire names the draft revision the host checked.
    ///
    /// A draft identifier denotes whatever the draft holds when the frame lands. The revision the
    /// admission was taken against travels with it, so the upstream acts on the draft this host
    /// admitted or on nothing.
    #[test]
    fn a_draft_bearing_action_encodes_the_revision_it_was_admitted_at() {
        let draft_id =
            kr_protocol::ids::DraftId::new(kr_protocol::scalars::Uuid::from_bytes([4; 16]));
        let encoded = Dispatch::legacy_action_parameters(&plugin_action(
            Some(draft_id),
            Some(kr_protocol::scalars::U64::new(7)),
        ))
        .expect("a validated action encodes");
        assert_eq!(
            encoded["draft_id"],
            serde_json::json!(draft_id.to_string()),
            "the draft it acts on"
        );
        assert_eq!(
            encoded["draft_revision"],
            serde_json::json!(7),
            "and the revision that draft stood at when it was admitted"
        );

        // An action that names no draft names no revision, and neither half travels alone.
        let none =
            Dispatch::legacy_action_parameters(&plugin_action(None, None)).expect("it encodes");
        assert_eq!(none["draft_id"], serde_json::Value::Null);
        assert_eq!(none["draft_revision"], serde_json::Value::Null);
        assert!(
            Dispatch::legacy_action_parameters(&plugin_action(Some(draft_id), None)).is_err(),
            "a draft with no checked revision is not something this host transmits"
        );
    }

    /// KR-REQ-12.13: the two directions mint identifiers in sets that cannot overlap.
    #[test]
    fn the_identifiers_this_host_mints_are_not_ones_an_upstream_could_mint() {
        let outstanding = Outstanding::default();
        let first = outstanding.allocate().expect("an identifier is minted");
        let second = outstanding.allocate().expect("and another");
        assert_ne!(first, second, "each request gets its own");
        assert!(is_host_minted(&first));
        assert!(is_host_minted(&second));

        // A bare number is what an upstream writes, and no number is in this host's namespace.
        for raw in ["1", "7", "\"7\"", "\"session-7\"", "null"] {
            let id = UpstreamRequestId::new(raw.to_owned()).expect("valid");
            assert!(
                !is_host_minted(&id),
                "{raw} is not an identifier this host minted"
            );
        }
    }

    /// KR-REQ-11.38: broker I/O has limits of its own, apart from a component's: the write queue
    /// is bounded in bytes, not in frames, and a full queue refuses rather than grows.
    #[tokio::test]
    async fn a_queue_that_is_full_refuses_rather_than_growing() {
        let (upstream, _client) = tokio::io::duplex(64);
        // Nothing drives the write task, so everything queued stays queued.
        let (sink, _writes) = sink(
            Framing::new(kr_protocol::gateway::NativeFraming::JsonLines),
            upstream,
            stopping(),
            no_peer(),
        );
        let body = vec![b'x'; 4096];
        let mut accepted = 0;
        while sink.queue(&body).is_ok() {
            accepted += 1;
            assert!(accepted < 10_000, "the bound is reached");
        }
        assert!(
            sink.queued_bytes() <= MAX_QUEUED_BYTES,
            "what is held never passes the bound"
        );
        assert!(
            sink.queued_bytes() + body.len() > MAX_QUEUED_BYTES,
            "and the refusal happened because the bound was reached"
        );
    }

    /// Work that panics does not take the writer with it, and the frame is still accounted for.
    ///
    /// A panic in one frame's work used to unwind the writer between the write and its
    /// accounting: the bytes stayed reserved, the frames behind it were never told what became of
    /// them, and nothing stopped the owner. Now the panic ends at the frame, the queue is given
    /// its bytes back, and the connection ends because the work that frame depended on did not
    /// happen.
    #[tokio::test]
    async fn work_that_panics_leaves_the_writer_accounting_and_stops_the_owner() {
        let (writer, mut reader) = tokio::io::duplex(1 << 16);
        let failing = stopping();
        let (sink, writes) = sink(
            Framing::new(kr_protocol::gateway::NativeFraming::JsonLines),
            writer,
            failing.clone(),
            no_peer(),
        );
        let driving = tokio::spawn(writes);
        let queued = sink
            .queue_then(
                b"{\"id\":1}",
                Some(Completion::new(|_| panic!("this frame's work panics"))),
            )
            .expect("it is queued");
        assert_eq!(
            queued.delivered().await,
            Delivery::Transmitted,
            "the frame itself went: it is the work after it that panicked"
        );
        // The bytes the frame reserved come back, whatever its work did.
        for _ in 0..200 {
            if sink.queued_bytes() == 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(sink.queued_bytes(), 0, "the frame's bytes are released");
        for _ in 0..200 {
            if failing.stopped.load(Ordering::Acquire) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(
            failing.stopped.load(Ordering::Acquire),
            "and the connection ends rather than going on without the work"
        );
        assert!(
            sink.queue(b"{\"id\":2}").is_err(),
            "nothing is admitted after it"
        );
        tokio::time::timeout(std::time::Duration::from_secs(5), driving)
            .await
            .expect("the writer finishes rather than unwinding")
            .expect("its task is joined");
        drop(reader.shutdown());
    }

    /// Everything admitted before a close is written; nothing admitted after it exists.
    ///
    /// The interesting frames are the ones admitted *while* the end is closing, so the close runs
    /// beside a burst of admissions rather than between two of them. Whatever the interleaving,
    /// one rule has to hold: a frame the sink accepted reaches the peer and a frame it refused
    /// never existed. The two deterministic cases are kept around the race, so the test proves
    /// both boundaries as well as the overlap.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_frame_admitted_as_the_end_closes_is_written_and_a_refused_one_is_not() {
        let (writer, reader) = tokio::io::duplex(1 << 20);
        let (sink, writes) = sink(
            Framing::new(kr_protocol::gateway::NativeFraming::JsonLines),
            writer,
            stopping(),
            no_peer(),
        );
        let driving = tokio::spawn(writes);
        let sink = Arc::new(sink);

        // Before the close, with nothing racing: every one of these is admitted.
        let mut outcomes: Vec<(u32, bool)> = Vec::new();
        for id in 0..8_u32 {
            let admitted = sink.queue(format!("{{\"id\":{id}}}").as_bytes()).is_ok();
            assert!(admitted, "a frame queued before the close is admitted");
            outcomes.push((id, admitted));
        }

        // The overlap: admissions and the close start together and run against each other.
        let start = Arc::new(tokio::sync::Barrier::new(2));
        let admitting = {
            let sink = Arc::clone(&sink);
            let start = Arc::clone(&start);
            tokio::spawn(async move {
                start.wait().await;
                let mut raced = Vec::new();
                for id in 8..40_u32 {
                    let admitted = sink.queue(format!("{{\"id\":{id}}}").as_bytes()).is_ok();
                    raced.push((id, admitted));
                    tokio::task::yield_now().await;
                }
                raced
            })
        };
        let closing = {
            let sink = Arc::clone(&sink);
            let start = Arc::clone(&start);
            tokio::spawn(async move {
                start.wait().await;
                sink.close();
            })
        };
        outcomes.extend(admitting.await.expect("the admitting task finished"));
        closing.await.expect("the closing task finished");

        // After the close has certainly happened: every one of these is refused.
        for id in 40..48_u32 {
            let admitted = sink.queue(format!("{{\"id\":{id}}}").as_bytes()).is_ok();
            assert!(!admitted, "a frame queued after the close is refused");
            outcomes.push((id, admitted));
        }

        tokio::time::timeout(std::time::Duration::from_secs(10), driving)
            .await
            .expect("the writer ends at the close")
            .expect("its task is joined");
        assert_eq!(
            sink.queued_bytes(),
            0,
            "and every reservation is given back once the writer has finished"
        );

        let mut written = String::new();
        let mut reader = tokio::io::BufReader::new(reader);
        tokio::io::AsyncReadExt::read_to_string(&mut reader, &mut written)
            .await
            .expect("what went is readable");
        let lines = written.lines().filter(|line| !line.is_empty()).count();
        let admitted = outcomes.iter().filter(|(_, ok)| *ok).count();
        assert_eq!(
            lines, admitted,
            "exactly the admitted frames went, and nothing else did"
        );
        for (id, ok) in &outcomes {
            let frame = format!("{{\"id\":{id}}}");
            assert_eq!(
                written.contains(&frame),
                *ok,
                "frame {id} was {} and {} the peer",
                if *ok { "admitted" } else { "refused" },
                if *ok {
                    "must reach"
                } else {
                    "must never reach"
                }
            );
        }
    }

    /// A writer that carries part of a frame and then stops, so a partial write is a fact.
    struct StallingWriter {
        allowance: usize,
        carried: Option<tokio::sync::oneshot::Sender<()>>,
    }

    impl tokio::io::AsyncWrite for StallingWriter {
        fn poll_write(
            mut self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            buf: &[u8],
        ) -> std::task::Poll<std::io::Result<usize>> {
            if self.allowance == 0 {
                return std::task::Poll::Pending;
            }
            let carried = buf.len().min(self.allowance);
            self.allowance -= carried;
            if self.allowance == 0
                && let Some(signal) = self.carried.take()
            {
                let _ = signal.send(());
            }
            std::task::Poll::Ready(Ok(carried))
        }

        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }

        fn poll_shutdown(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    /// A writer cancelled mid-frame reports what actually went, and gives everything else back.
    ///
    /// The frame under the writer has been partly carried before the cancellation, which is the
    /// case a caller cannot be told anything comfortable about: it is neither sent nor unsent, and
    /// saying "unsent" would be a claim the peer never saw bytes it may well have seen. So the
    /// transmission is confirmed first and `Partial` is then required, not merely allowed.
    #[tokio::test]
    async fn cancellation_during_partial_write_cleans_up_queue_and_peer() {
        let (carried, confirmed) = tokio::sync::oneshot::channel();
        let writer = StallingWriter {
            allowance: 64,
            carried: Some(carried),
        };
        let peer_ends = Arc::new(std::sync::OnceLock::new());
        let (other_sink, _other_writes) = sink(
            Framing::new(kr_protocol::gateway::NativeFraming::JsonLines),
            tokio::io::duplex(64).0,
            stopping(),
            Peer::client(&peer_ends),
        );
        let ends_struct = Arc::new(Ends {
            upstream: other_sink.clone(),
            client: other_sink.clone(),
        });
        let _ = peer_ends.set(Arc::downgrade(&ends_struct));

        let (sink, writes) = sink(
            Framing::new(kr_protocol::gateway::NativeFraming::JsonLines),
            writer,
            stopping(),
            Peer::upstream(&peer_ends),
        );
        let driving = tokio::spawn(writes);

        // A frame larger than what the peer will take before it stops.
        let carried_frame = sink.queue(&vec![b'a'; 4096]).expect("queued first");
        let behind_one = sink.queue(b"{\"id\":2}\n").expect("queued second");
        let behind_two = sink.queue(b"{\"id\":3}\n").expect("queued third");
        assert!(sink.queued_bytes() > 0);

        // Part of the first frame is on the wire. Only now is the writer cancelled.
        tokio::time::timeout(std::time::Duration::from_secs(5), confirmed)
            .await
            .expect("the writer carries part of the frame")
            .expect("the signal arrives");
        driving.abort();
        let _ = driving.await;

        assert_eq!(
            carried_frame.delivered().await,
            Delivery::Partial,
            "some of it went and the rest never will, and the caller is told exactly that"
        );
        assert_eq!(
            behind_one.delivered().await,
            Delivery::Unsent,
            "a frame behind it never went at all"
        );
        assert_eq!(behind_two.delivered().await, Delivery::Unsent);
        assert_eq!(
            sink.queued_bytes(),
            0,
            "and every reservation the cancelled writer held is given back"
        );
        assert!(sink.is_closed());
        assert!(other_sink.is_closed(), "the peer is closed with it");
    }

    /// A writer that takes every byte and then never finishes flushing them.
    ///
    /// It says when it reached the flush, so a test can cancel the writer at that point rather
    /// than after a delay that only usually gets there first.
    struct BlockingFlushWriter {
        written: usize,
        entered_flush: Option<tokio::sync::oneshot::Sender<usize>>,
    }

    impl tokio::io::AsyncWrite for BlockingFlushWriter {
        fn poll_write(
            mut self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            buf: &[u8],
        ) -> std::task::Poll<std::io::Result<usize>> {
            self.written += buf.len();
            std::task::Poll::Ready(Ok(buf.len()))
        }

        fn poll_flush(
            mut self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            let written = self.written;
            if let Some(entered) = self.entered_flush.take() {
                let _ = entered.send(written);
            }
            std::task::Poll::Pending
        }

        fn poll_shutdown(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    /// Cancellation during flush preserves partial delivery and refunds all queued bytes.
    #[tokio::test]
    async fn cancellation_during_flush_cleans_up_queue_and_peer() {
        let (entered_flush, flushing) = tokio::sync::oneshot::channel();
        let writer = BlockingFlushWriter {
            written: 0,
            entered_flush: Some(entered_flush),
        };
        let peer_ends = Arc::new(std::sync::OnceLock::new());
        let (other_sink, _other_writes) = sink(
            Framing::new(kr_protocol::gateway::NativeFraming::JsonLines),
            tokio::io::duplex(64).0,
            stopping(),
            Peer::client(&peer_ends),
        );
        let ends_struct = Arc::new(Ends {
            upstream: other_sink.clone(),
            client: other_sink.clone(),
        });
        let _ = peer_ends.set(Arc::downgrade(&ends_struct));

        let (sink, writes) = sink(
            Framing::new(kr_protocol::gateway::NativeFraming::JsonLines),
            writer,
            stopping(),
            Peer::upstream(&peer_ends),
        );
        let driving = tokio::spawn(writes);

        let q1 = sink.queue(b"{\"id\":1}\n").expect("queued first");
        let q2 = sink.queue(b"{\"id\":2}\n").expect("queued second");

        // The first frame's bytes are with the writer and its flush has begun. That is the
        // boundary this test is about, and it is waited for rather than slept through: a delay
        // long enough today is a test that passes for the wrong reason on a loaded machine.
        let written = tokio::time::timeout(std::time::Duration::from_secs(5), flushing)
            .await
            .expect("the writer reaches its flush")
            .expect("the signal arrives");
        assert!(
            written >= b"{\"id\":1}\n".len(),
            "the first frame's bytes went to the writer before it began flushing them"
        );

        // Cancel inside that flush.
        driving.abort();
        let _ = driving.await;

        // The frame whose bytes were written but flush did not complete resolves to Partial.
        assert_eq!(q1.delivered().await, Delivery::Partial);
        // Frame queued behind it resolves to Unsent.
        assert_eq!(q2.delivered().await, Delivery::Unsent);

        // Byte reservations are completely refunded.
        assert_eq!(sink.queued_bytes(), 0);

        // Both ends are closed.
        assert!(sink.is_closed());
        assert!(other_sink.is_closed());
    }

    /// A rich table that lists a prompt and a cancellation under the names a package's actions
    /// can have.
    fn named_rich_table() -> kr_protocol::gateway::RichMethodTable {
        let entry = |name: &str,
                     required_right: kr_protocol::rights::ActionRight,
                     operation: kr_protocol::gateway::RichOperation| {
            kr_protocol::gateway::RichMethodEntry {
                method: kr_protocol::ids::UpstreamMethod::new(name).expect("valid"),
                class: kr_protocol::gateway::NativeMethodClass::Mutation,
                required_right,
                operation: kr_protocol::scalars::Nullable::some(operation),
                provenance: ActionProvenance::UpstreamTypedRpc,
            }
        };
        kr_protocol::gateway::RichMethodTable {
            table_version: kr_protocol::ids::MethodTableVersion::new(1),
            upstream_protocol_version: "1".to_owned(),
            entries: vec![
                entry(
                    "prompt.send",
                    kr_protocol::rights::ActionRight::AgentPrompt,
                    kr_protocol::gateway::RichOperation::PromptSubmit,
                ),
                entry(
                    "turn.cancel",
                    kr_protocol::rights::ActionRight::AgentCancel,
                    kr_protocol::gateway::RichOperation::TurnCancel,
                ),
            ],
        }
    }

    /// The production transport for one connection, over a stream nothing reads, with the named
    /// rich table. The second value keeps the transport's queue open while it is held.
    fn named_dispatch() -> (Dispatch, impl std::future::Future<Output = ()> + Send) {
        let (upstream, _client) = tokio::io::duplex(64 * 1024);
        named_dispatch_over(upstream)
    }

    /// The same, over a stream the caller holds the other end of.
    fn named_dispatch_over(
        upstream: tokio::io::DuplexStream,
    ) -> (Dispatch, impl std::future::Future<Output = ()> + Send) {
        let (sink, writes) = sink(
            Framing::new(kr_protocol::gateway::NativeFraming::JsonLines),
            upstream,
            stopping(),
            no_peer(),
        );
        (
            Dispatch {
                connection: GatewayConnectionId::new(1),
                upstream: sink,
                outstanding: Arc::new(Outstanding::default()),
                rich: named_rich_table(),
                reading: Arc::default(),
                params_field: "params".to_owned(),
                request_id_field: "id".to_owned(),
                method_field: "method".to_owned(),
                counted: None,
            },
            writes,
        )
    }

    /// One plugin action as an admission hands it to its transport, before a plan names its
    /// operation or after.
    fn named_action(
        action: &str,
        operation: Option<kr_protocol::broker::PreparedOperation>,
    ) -> UpstreamRequest {
        let mut request = plugin_action(None, None);
        if let UpstreamBody::PluginAction {
            action: named,
            operation: prepared,
            ..
        } = &mut request.body
        {
            *named = kr_protocol::broker::ActionName::new(action).expect("valid");
            *prepared = operation;
        }
        request
    }

    /// KR-REQ-11.47: an action is carried as the rich method its name selects only when that
    /// method's right is one the class of the operation it prepares carries. A prompt named like
    /// the table's cancellation is not sent as a cancellation, where the transport is asked and
    /// where it builds the bytes; the cancellation and the prompt each go as themselves, and
    /// before a plan names the operation the table listing the method is what is asked.
    #[test]
    fn kr_req_11_47_an_action_named_like_another_class_s_method_is_not_carried_as_it() {
        use kr_protocol::broker::PreparedOperation;
        let (dispatch, _writes) = named_dispatch();
        let refusal = dispatch
            .admit(&named_action(
                "turn.cancel",
                Some(PreparedOperation::UpstreamSubmit),
            ))
            .expect_err("a prompt named like the cancellation is not sent as one");
        assert_eq!(
            refusal.code(),
            kr_protocol::error::ErrorCode::PermissionDenied,
            "{refusal}"
        );
        assert!(
            dispatch
                .submit(&named_action(
                    "turn.cancel",
                    Some(PreparedOperation::UpstreamSubmit),
                ))
                .is_err(),
            "and nothing is written for it"
        );
        assert_eq!(dispatch.upstream.queued_bytes(), 0);
        dispatch
            .admit(&named_action(
                "turn.cancel",
                Some(PreparedOperation::UpstreamCancel),
            ))
            .expect("a cancellation goes as the cancellation");
        dispatch
            .admit(&named_action(
                "prompt.send",
                Some(PreparedOperation::UpstreamSubmit),
            ))
            .expect("a prompt goes as the prompt");
        dispatch
            .admit(&named_action("turn.cancel", None))
            .expect("before a plan, the table listing the method is what is asked");
    }

    /// KR-REQ-11.47: a component's plan for an `upstream.prompt` action whose name selects the
    /// connection's cancellation is refused when the broker validates it, before anything could
    /// be marked or carried: the broker asks the transport about the operation the plan names.
    #[test]
    fn kr_req_11_47_a_plan_the_transport_would_carry_as_another_class_is_refused_at_validation() {
        use kr_protocol::broker::{
            BrokerGrant, BrokerGrants, IntegrationMode, PreparedEffect, PreparedOperation,
        };
        let session =
            kr_protocol::ids::SessionId::new(kr_protocol::scalars::Uuid::from_bytes([1; 16]));
        let instance = ApplicationInstanceId::new(kr_protocol::scalars::Uuid::from_bytes([2; 16]));
        let binding =
            kr_protocol::ids::BrokerBindingId::new(kr_protocol::scalars::Uuid::from_bytes([9; 16]));
        let broker = Broker::open(
            None,
            session,
            crate::persistence::fault::JournalHealth::shared(),
        )
        .expect("the broker opens");
        broker
            .register_instance(instance, IntegrationMode::Gateway, None, None)
            .expect("the instance is registered");
        broker
            .bind_descriptor(
                binding,
                instance,
                kr_protocol::ids::PluginId::new("kalareach.codex").expect("valid"),
                kr_protocol::ids::PublisherId::new("kalareach").expect("valid"),
                kr_protocol::scalars::Digest256::from_bytes([5; 32]),
                BrokerGrants::granted([BrokerGrant::UpstreamAction]),
                None,
                TimestampMs::new(1),
            )
            .expect("the package is bound");
        broker
            .record_capability(kr_protocol::broker::InstanceCapabilityRecord {
                capability_id: kr_protocol::ids::CapabilityId::new("agent.prompt").expect("valid"),
                capability_version: "1".to_owned(),
                application_instance_id: instance,
                identity: kr_protocol::broker::InstanceCapabilityIdentity::default(),
                revision: kr_protocol::ids::CapabilityRevision::new(1),
                state: kr_protocol::broker::InstanceCapabilityState::QualifiedAvailable,
                source: kr_protocol::broker::InstanceEvidenceSource::HostProbe,
                invalidated_by: [kr_protocol::broker::InstanceInvalidation::BindingChanged]
                    .into_iter()
                    .collect(),
                disabled_reason: kr_protocol::scalars::Nullable::null(),
                observed_at: TimestampMs::new(1),
            })
            .expect("the evidence is recorded");
        let (dispatch, _writes) = named_dispatch();
        let dispatch = Arc::new(dispatch);
        broker
            .bind_dispatch(instance, Arc::clone(&dispatch) as Arc<dyn UpstreamDispatch>)
            .expect("the transport is bound");
        let declared: kr_plugin_sdk::effect::ActionDeclaration =
            serde_json::from_value(serde_json::json!({
                "id": "turn.cancel",
                "label": "Send",
                "effect": "upstream.prompt",
                "implementation": { "type": "component" },
                "parameters": { "parameters": [] },
                "description": "A prompt its component prepares",
                "confirmation_required": false,
            }))
            .expect("a declaration the manifest format reads");
        broker
            .register_actions(binding, &[declared])
            .expect("the action is registered");
        let admitted = broker
            .admit_plugin_action(
                &crate::broker::methods::Caller {
                    actor_id: kr_protocol::ids::ActorId::new("device-1").expect("valid"),
                    grant_id: None,
                    ingress: kr_protocol::actor::ActorIngress::LocalIpc,
                    device_id: None,
                },
                binding,
                &kr_protocol::agent::PluginActionInvokeParams {
                    target: kr_protocol::agent::AgentMutationTarget {
                        subject: crate::broker::methods::subject(session, instance),
                        binding_revision: kr_protocol::ids::AgentBindingRevision::new(1),
                    },
                    plugin_id: kr_protocol::ids::PluginId::new("kalareach.codex").expect("valid"),
                    action: kr_protocol::broker::ActionName::new("turn.cancel").expect("valid"),
                    draft_id: kr_protocol::scalars::Nullable::null(),
                    resource_id: kr_protocol::scalars::Nullable::null(),
                    parameters: kr_protocol::scalars::Bytes::from(b"{}".to_vec()),
                },
                None,
                TimestampMs::new(2),
            )
            .expect("the invocation is admitted: the connection's table lists the method");
        let refusal = broker
            .validate_effect(
                &admitted,
                &PreparedEffect {
                    action: kr_protocol::broker::ActionName::new("turn.cancel").expect("valid"),
                    class: kr_protocol::authority::EffectClass::Write,
                    operation: PreparedOperation::UpstreamSubmit,
                    draft_id: kr_protocol::scalars::Nullable::null(),
                    argument_hash: kr_protocol::scalars::Digest256::from_bytes(kr_cbor::sha256(
                        b"{}",
                    )),
                },
            )
            .expect_err("the plan would go out as the cancellation");
        assert_eq!(
            refusal.code(),
            kr_protocol::error::ErrorCode::PermissionDenied,
            "{refusal}"
        );
        assert!(
            !admitted.carries_a_validated_plan(),
            "and there is no validated plan to carry"
        );
        assert_eq!(dispatch.upstream.queued_bytes(), 0, "nothing was written");
    }

    /// A dispatch that counts its adapter's failures in a broker of its own, and the broker.
    fn counting(mut dispatch: Dispatch) -> (Dispatch, Arc<Broker>) {
        let broker = Arc::new(
            Broker::open(
                None,
                kr_protocol::ids::SessionId::new(kr_protocol::scalars::Uuid::from_bytes([1; 16])),
                crate::persistence::fault::JournalHealth::shared(),
            )
            .expect("the broker opens"),
        );
        dispatch.counted = Some(Counted {
            broker: Arc::downgrade(&broker),
            adapter: Adapter::Codex,
        });
        (dispatch, broker)
    }

    /// What the broker has counted of its adapters' failures, as adapter, outcome and count.
    fn failures_counted(broker: &Broker) -> Vec<(Adapter, MetricOutcome, u64)> {
        broker
            .metrics()
            .adapter_failure
            .iter()
            .map(|series| (series.adapter, series.outcome, series.count.get()))
            .collect()
    }

    /// KR-REQ-26.43: an operation refused because its adapter's connection has stopped taking
    /// frames is one failure of that adapter, counted as unavailable.
    #[test]
    fn kr_req_26_43_a_connection_that_stopped_taking_frames_is_an_unavailable_adapter() {
        use kr_protocol::broker::PreparedOperation;
        let (dispatch, _writes) = named_dispatch();
        let (dispatch, broker) = counting(dispatch);
        dispatch.upstream.close();
        let cancel = || named_action("turn.cancel", Some(PreparedOperation::UpstreamCancel));
        dispatch
            .admit(&cancel())
            .expect_err("a connection that has stopped taking frames carries nothing");
        assert_eq!(
            failures_counted(&broker),
            vec![(Adapter::Codex, MetricOutcome::Unavailable, 1)]
        );
        dispatch
            .submit(&cancel())
            .expect_err("nor does it take an operation that was admitted before it stopped");
        assert_eq!(
            failures_counted(&broker),
            vec![(Adapter::Codex, MetricOutcome::Unavailable, 2)]
        );
    }

    /// KR-REQ-26.43: a frame that could not reach the adapter at all is counted as unavailable,
    /// and an adapter that took the request and never answered it as a timeout.
    #[tokio::test(start_paused = true)]
    async fn kr_req_26_43_a_request_that_does_not_reach_or_is_not_answered_by_its_adapter_is_counted()
     {
        use kr_protocol::broker::PreparedOperation;
        let cancel = || named_action("turn.cancel", Some(PreparedOperation::UpstreamCancel));

        // Nothing holds the other end, so the frame cannot be written.
        let (gone, _) = tokio::io::duplex(64 * 1024);
        let (dispatch, writes) = named_dispatch_over(gone);
        let (dispatch, broker) = counting(dispatch);
        let transmission = dispatch.submit(&cancel()).expect("the frame is queued");
        tokio::spawn(writes);
        transmission
            .outcome()
            .await
            .expect_err("a frame nothing can read is not carried");
        assert_eq!(
            failures_counted(&broker),
            vec![(Adapter::Codex, MetricOutcome::Unavailable, 1)]
        );

        // The other end reads and never answers.
        let (upstream, _peer) = tokio::io::duplex(64 * 1024);
        let (dispatch, writes) = named_dispatch_over(upstream);
        let (dispatch, broker) = counting(dispatch);
        let transmission = dispatch.submit(&cancel()).expect("the frame is queued");
        tokio::spawn(writes);
        transmission
            .outcome()
            .await
            .expect_err("an upstream that does not answer is not one that acted");
        assert_eq!(
            failures_counted(&broker),
            vec![(Adapter::Codex, MetricOutcome::Timeout, 1)]
        );
    }

    /// KR-REQ-26.43: an adapter that took a request and never answered it is counted as a timeout
    /// when the worker's own deadline ends the caller's wait first: the count is the operation's,
    /// and it is made at the adapter's deadline whether or not anyone is still waiting for it.
    #[tokio::test(start_paused = true)]
    async fn kr_req_26_43_an_unanswered_request_is_counted_though_its_caller_stopped_waiting() {
        use kr_protocol::broker::PreparedOperation;
        let (upstream, _peer) = tokio::io::duplex(64 * 1024);
        let (dispatch, writes) = named_dispatch_over(upstream);
        let (dispatch, broker) = counting(dispatch);
        let transmission = dispatch
            .submit(&named_action(
                "turn.cancel",
                Some(PreparedOperation::UpstreamCancel),
            ))
            .expect("the frame is queued");
        tokio::spawn(writes);

        // The caller gives up before the adapter's deadline.
        tokio::time::timeout(
            ACKNOWLEDGEMENT_DEADLINE - std::time::Duration::from_secs(5),
            transmission.outcome(),
        )
        .await
        .expect_err("the caller's own deadline passes first");
        assert_eq!(
            failures_counted(&broker),
            Vec::new(),
            "the adapter has not yet been given the time it was promised"
        );

        tokio::time::advance(std::time::Duration::from_secs(6)).await;
        // The count is made by the operation's own task, which the paused clock has now run on to
        // the adapter's deadline: wait for it to have made it.
        for _ in 0..1000 {
            if !failures_counted(&broker).is_empty() {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert_eq!(
            failures_counted(&broker),
            vec![(Adapter::Codex, MetricOutcome::Timeout, 1)]
        );
    }

    /// An answer to one operation of this host's, as the upstream's reader hands it over.
    fn upstream_answer(id: &UpstreamRequestId, refusal: Option<UpstreamFailure>) -> UpstreamReply {
        UpstreamReply {
            upstream_request_id: id.clone(),
            body: serde_json::json!({}),
            refusal,
        }
    }

    /// KR-REQ-09.05: an answer that came before its operation claimed it is read by the claim, and
    /// an answer that comes after is sent to it; each says what the upstream said.
    #[test]
    fn kr_req_09_05_a_claim_reads_the_answer_whether_it_came_before_or_after() {
        let outstanding = Outstanding::default();
        let early = outstanding.allocate().expect("an identifier");
        let late = outstanding.allocate().expect("an identifier");

        assert!(!outstanding.answer(upstream_answer(&early, None)));
        let LateClaim::Ready(verdict) = outstanding.claim(&early) else {
            panic!("the answer that came first is kept for the claim");
        };
        assert_eq!(verdict, LateVerdict::Applied);

        let LateClaim::Waiting(mut receiver) = outstanding.claim(&late) else {
            panic!("an operation the upstream has not answered waits");
        };
        let refusal = UpstreamFailure {
            code: -32_602,
            message: "invalid params".to_owned(),
        };
        assert!(outstanding.answer(upstream_answer(&late, Some(refusal))));
        assert_eq!(
            receiver
                .try_recv()
                .expect("the answer is sent to the claim"),
            LateVerdict::Refused("invalid params".to_owned())
        );
    }

    /// KR-REQ-09.05: an operation that is still waiting and has a claim registered is told once and
    /// its claim is told once; an answer to an identifier this connection never sent under is read
    /// by nobody.
    #[test]
    fn kr_req_09_05_a_waiter_and_a_claim_are_each_told_and_a_stranger_is_not_kept() {
        let outstanding = Arc::new(Outstanding::default());
        let id = outstanding.allocate().expect("an identifier");
        let mut waiting = outstanding.expect(&id);
        let LateClaim::Waiting(mut claim) = outstanding.claim(&id) else {
            panic!("the claim waits for the answer");
        };
        assert!(outstanding.answer(upstream_answer(&id, None)));
        assert_eq!(
            claim.try_recv().expect("the claim is told"),
            LateVerdict::Applied
        );
        assert!(
            waiting.reply.try_recv().is_ok(),
            "and so is the operation's own wait"
        );

        let never_sent =
            UpstreamRequestId::new("\"kr-99\"".to_owned()).expect("a valid identifier");
        assert!(!outstanding.answer(upstream_answer(&never_sent, None)));
        let LateClaim::Waiting(_) = outstanding.claim(&never_sent) else {
            panic!("an answer to an identifier nobody sent is not kept");
        };
    }

    /// KR-REQ-09.05: what a connection keeps for late claims is bounded: past the bound the oldest
    /// answer goes and a claim is refused, and a connection that ends keeps and waits for nothing.
    #[test]
    fn kr_req_09_05_the_answers_and_claims_a_connection_keeps_are_bounded_and_end_with_it() {
        let outstanding = Outstanding::default();
        let ids = (0..=MAX_LATE_ANSWERS)
            .map(|_| outstanding.allocate().expect("an identifier"))
            .collect::<Vec<_>>();
        for id in &ids {
            outstanding.answer(upstream_answer(id, None));
        }
        assert!(
            matches!(outstanding.claim(&ids[0]), LateClaim::Waiting(_)),
            "the oldest answer was dropped at the bound"
        );
        assert!(matches!(
            outstanding.claim(&ids[MAX_LATE_ANSWERS]),
            LateClaim::Ready(_)
        ));

        // The claim above is one; fill the rest and then ask for one more.
        let mut receivers = Vec::new();
        for _ in 1..MAX_LATE_ANSWERS {
            let id = outstanding.allocate().expect("an identifier");
            let LateClaim::Waiting(receiver) = outstanding.claim(&id) else {
                panic!("a claim within the bound waits");
            };
            receivers.push(receiver);
        }
        let over = outstanding.allocate().expect("an identifier");
        assert!(matches!(outstanding.claim(&over), LateClaim::Refused));

        outstanding.end_claims();
        for mut receiver in receivers {
            assert!(
                matches!(
                    receiver.try_recv(),
                    Err(tokio::sync::oneshot::error::TryRecvError::Closed)
                ),
                "a connection that ended lets go of every claim"
            );
        }
        assert!(
            matches!(outstanding.claim(&ids[1]), LateClaim::Refused),
            "and takes none afterwards"
        );
    }

    /// The reading of a server whose prompt takes files appended to its `input`, with the route
    /// the table states for them or without it.
    fn prompt_reading(with_files: bool) -> Arc<crate::broker::reading::Reading> {
        use kr_plugin_sdk::connector::{AttachmentRoute, FieldPath, FieldSegment};
        let into = |names: &[&str]| FieldPath {
            segments: names
                .iter()
                .map(|name| FieldSegment::Member {
                    name: (*name).to_owned(),
                })
                .collect(),
        };
        let template = crate::broker::reading::OperationTemplate {
            method: kr_protocol::ids::UpstreamMethod::new("prompt.send").expect("valid"),
            params: serde_json::json!({
                "threadId": { "$": "thread_id" },
                "input": [{ "type": "text", "text": { "$": "text" } }],
            }),
            reply_turn: None,
            attachments: with_files.then(|| AttachmentRoute {
                into: into(&["input"]),
                item: serde_json::json!({
                    "type": "localImage",
                    "path": { "$": "attachment_path" },
                }),
            }),
        };
        let mut reading = crate::broker::reading::Reading::default();
        reading
            .operations
            .insert(kr_protocol::gateway::RichOperation::PromptSubmit, template);
        Arc::new(reading)
    }

    /// The production transport over a stream nothing reads, spelling the prompt as
    /// [`prompt_reading`] says and carrying a body of at most `declared` bytes.
    fn prompt_dispatch(
        reading: Arc<crate::broker::reading::Reading>,
        declared: usize,
    ) -> (Dispatch, impl std::future::Future<Output = ()> + Send) {
        let (upstream, _client) = tokio::io::duplex(64 * 1024);
        let (sink, writes) = sink(
            Framing::within(kr_protocol::gateway::NativeFraming::JsonLines, declared),
            upstream,
            stopping(),
            no_peer(),
        );
        (
            Dispatch {
                connection: GatewayConnectionId::new(1),
                upstream: sink,
                outstanding: Arc::new(Outstanding::default()),
                rich: named_rich_table(),
                reading,
                params_field: "params".to_owned(),
                request_id_field: "id".to_owned(),
                method_field: "method".to_owned(),
                counted: None,
            },
            writes,
        )
    }

    /// One prompt of the host's own account that carries the files at `paths`.
    fn prompt_with_files(paths: &[&str]) -> UpstreamRequest {
        let claimed = |(number, path): (usize, &&str)| {
            let byte = u8::try_from(number).unwrap_or(u8::MAX);
            crate::broker::ClaimedAttachment {
                transfer_id: kr_protocol::ids::TransferId::new(
                    kr_protocol::scalars::Uuid::from_bytes([byte; 16]),
                ),
                media_type: "image/png".to_owned(),
                byte_len: kr_protocol::scalars::U64::new(10),
                content_digest: kr_protocol::scalars::Digest256::from_bytes([byte; 32]),
                path: (*path).to_owned(),
                expires_at_ms: kr_protocol::scalars::TimestampMs::new(1_700_000_000_000),
                environment_id: kr_protocol::ids::EnvironmentId::new(
                    kr_protocol::scalars::Uuid::NIL,
                ),
            }
        };
        UpstreamRequest {
            admitted: crate::broker::methods::Admitted::new(),
            application_instance_id: ApplicationInstanceId::new(
                kr_protocol::scalars::Uuid::from_bytes([2; 16]),
            ),
            binding_revision: kr_protocol::ids::AgentBindingRevision::new(1),
            operation: kr_protocol::gateway::RichOperation::PromptSubmit,
            thread_id: Some(kr_protocol::ids::AgentThreadId::new("thread-1").expect("valid")),
            turn_id: None,
            body: UpstreamBody::Prompt {
                draft_id: None,
                text: Some("look at these".to_owned()),
                sender: crate::broker::channel_prompt::PromptSender {
                    actor_id: kr_protocol::ids::ActorId::new("local:501").expect("an actor"),
                    ingress: kr_protocol::actor::ActorIngress::LocalIpc,
                    device_id: None,
                    grant_id: None,
                },
                attachments: paths.iter().enumerate().map(claimed).collect(),
            },
        }
    }

    /// KR-REQ-12.29: the files of a prompt are written where the table says, one value for each,
    /// in the order the person attached them, after what the array already held; a prompt that
    /// carries none is written as it was.
    #[test]
    fn kr_req_12_29_the_files_of_a_prompt_are_written_into_the_request_in_order() {
        let (dispatch, _writes) = prompt_dispatch(prompt_reading(true), 64 * 1024);
        let planned = dispatch
            .planned(&prompt_with_files(&["/grants/b.png", "/grants/a.png"]))
            .expect("a prompt with files is written");
        assert_eq!(
            planned.params,
            serde_json::json!({
                "threadId": "thread-1",
                "input": [
                    { "type": "text", "text": "look at these" },
                    { "type": "localImage", "path": "/grants/b.png" },
                    { "type": "localImage", "path": "/grants/a.png" },
                ],
            })
        );
        let none = dispatch
            .planned(&prompt_with_files(&[]))
            .expect("a prompt with no file is written");
        assert_eq!(
            none.params,
            serde_json::json!({
                "threadId": "thread-1",
                "input": [{ "type": "text", "text": "look at these" }],
            })
        );
    }

    /// KR-REQ-12.29: a prompt that carries files is refused where the table says no place for them,
    /// and its files are not dropped from a prompt that goes; the same table takes a prompt with
    /// none.
    #[test]
    fn kr_req_12_29_a_prompt_with_files_is_refused_where_the_table_has_no_place_for_them() {
        let (dispatch, _writes) = prompt_dispatch(prompt_reading(false), 64 * 1024);
        let request = prompt_with_files(&["/grants/a.png"]);
        let refusal = dispatch
            .admit(&request)
            .expect_err("the files have nowhere to go");
        assert_eq!(
            refusal.code(),
            kr_protocol::error::ErrorCode::UnsupportedCapability,
            "{refusal}"
        );
        assert!(
            dispatch.submit(&request).is_err(),
            "and nothing is written for it"
        );
        assert_eq!(dispatch.upstream.queued_bytes(), 0);
        let without = dispatch.admit(&prompt_with_files(&[]));
        assert!(
            without.is_ok(),
            "a prompt with no file goes as before: {without:?}"
        );
    }

    /// KR-REQ-12.29: the array the files go into is one of what the host wrote. A table whose
    /// route names none is refused when a prompt carries files, and the files are not dropped.
    #[test]
    fn kr_req_12_29_files_are_not_dropped_when_the_array_for_them_is_not_there() {
        let mut reading = (*prompt_reading(true)).clone();
        let template = reading
            .operations
            .get_mut(&kr_protocol::gateway::RichOperation::PromptSubmit)
            .expect("the prompt is spelled");
        template.attachments.as_mut().expect("a route").into =
            kr_plugin_sdk::connector::FieldPath {
                segments: vec![kr_plugin_sdk::connector::FieldSegment::Member {
                    name: "files".to_owned(),
                }],
            };
        let (dispatch, _writes) = prompt_dispatch(Arc::new(reading), 64 * 1024);
        let Err(refusal) = dispatch.planned(&prompt_with_files(&["/grants/a.png"])) else {
            panic!("no array holds the files, so the prompt is refused");
        };
        assert_eq!(
            refusal.code(),
            kr_protocol::error::ErrorCode::InvalidArgument,
            "{refusal}"
        );
        assert!(refusal.to_string().contains("files"), "{refusal}");
        let none = dispatch.planned(&prompt_with_files(&[]));
        assert!(
            none.is_ok(),
            "a prompt with none needs no array: {:?}",
            none.as_ref().err()
        );
    }

    /// KR-REQ-12.29: the request with its files is held to what the connection carries, before
    /// anything is marked: a prompt whose files make the frame larger than the connection's body
    /// is refused where the operation is admitted, and the same prompt with fewer files is not.
    #[test]
    fn kr_req_12_29_a_request_with_its_files_is_held_to_what_the_connection_carries() {
        let (dispatch, _writes) = prompt_dispatch(prompt_reading(true), 400);
        dispatch
            .admit(&prompt_with_files(&["/grants/a.png"]))
            .expect("one file fits");
        let many = ["/grants/0123456789012345678901234567890123456789.png"; 20];
        let refusal = dispatch
            .admit(&prompt_with_files(&many))
            .expect_err("twenty files do not fit in 400 bytes");
        assert!(
            refusal.to_string().contains("this operation is"),
            "{refusal}"
        );
    }
}
