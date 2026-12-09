//! The application scheduler: control and receipts ahead of bulk transfers.
//!
//! Section 23 asks for two related things: the host's application scheduler prioritises control and
//! receipts over bulk transfers, and the number and queued bytes of bulk streams are limited so
//! connection flow control cannot consume the entire send budget. This module is where the
//! application's half of both lives, and neither half is absolute.
//!
//! Priority is a QUIC stream property, so a class is a number given to
//! [`crate::codec::FrameWriter::set_priority`], and what that number decides is which stream the
//! connection sends from *while it has capacity*. Once the connection's send window is full, a
//! control frame waits for the peer to acknowledge, not for a scheduler decision. Admission is
//! ours: [`StreamBudget`] refuses a stream, or a write, that would push a connection past one of
//! its ceilings before anything is sent. One keystroke behind a file transfer is the case both
//! exist for.
//!
//! Two ceilings, because one would not do the job. Every data-stream write is charged against the
//! peer's whole send budget, so no combination of data streams can hand the connection more than
//! the peer said it would accept. Bulk writes are charged again against a lower ceiling, which
//! leaves a mebibyte of that budget that a transfer can never occupy.
//!
//! What is not charged: control frames. They are written through the connection's single control
//! writer, which holds its lock across the write, so at most one control frame is outstanding at a
//! time and the mebibyte above is what it is for. That is an exclusion, not an accounting: a
//! control write is never refused by this budget.
//!
//! What the budget counts is what the application has handed the connection and the connection has
//! not yet taken: each frame, its length prefix and its stream header included, for as long as its
//! write is in progress. A message's encoded payload is shrunk to its exact length before it is
//! charged, so the charge covers what is actually retained while the write is blocked rather than
//! whatever capacity the encoder happened to grow to.
//!
//! Two things it does not count. The encoder's own working memory, which is allocated and freed
//! inside one synchronous encode with no await in it, so it cannot accumulate across blocked
//! writes; an oversized message is refused by the canonical encoder before a byte of its encoding
//! is written, so it never costs a buffer the size of what it would have been. And bytes the
//! connection has accepted but the peer has not yet acknowledged, which sit in the QUIC send window
//! where nothing iroh exposes says when they leave. So this bounds what the application offers the
//! connection; it reserves no capacity inside the window.

#[cfg(any(test, feature = "testing"))]
use std::future::Future;
use std::sync::{Arc, Mutex};

use kr_protocol::error::{ErrorCode, ProtocolError};
use kr_protocol::frame::StreamKind;
use kr_protocol::hello::ReceiveLimits;
use kr_protocol::limits::{MAX_ATTACHMENT_FRAME_LEN, MAX_SEND_QUEUE_BYTES};

use crate::error::{Result, TransportError};

/// How a stream kind is scheduled.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum StreamClass {
    /// Small and latency-critical: control, receipts and terminal input.
    Interactive,
    /// Steady but not latency-critical: terminal output and semantic updates.
    Live,
    /// Large and interruptible: attachment chunks.
    Bulk,
}

/// The smallest send queue a peer can declare and still hold a usable connection.
///
/// A connection has to be able to hand the peer one complete attachment frame while the control
/// reserve is still intact. A peer that declares less could be sent smaller frames, but never the
/// full chunk allowance sections 14 and 23 define, so the handshake refuses it instead of
/// establishing a connection whose transfers would fail at the first full chunk.
pub const MIN_SEND_QUEUE_BYTES: usize = MAX_ATTACHMENT_FRAME_LEN + CONTROL_RESERVE_BYTES;

/// The smallest control frame bound a peer can negotiate.
///
/// Section 9 makes the 1 MiB control bound a configurable resource limit, so a peer may declare
/// less. What it may not do is declare less than the connection's own traffic needs: after `hello`
/// the transport still sends keepalives, action-window renewals and refusals of its own, and the
/// handshake's read bound is the largest frame this layer defines on a control stream.
pub const MIN_CONTROL_FRAME_LEN: usize = crate::handshake::MAX_OFFER_LEN;

/// The smallest input frame bound a peer can negotiate.
///
/// A kibibyte is a conservative minimum rather than a derived one: an input frame carries an actor
/// envelope, which is a few hundred bytes of identity at its largest, and this leaves the rest for
/// the keystrokes the frame exists to carry. A peer that wants smaller input frames than the
/// protocol default gets them; one that asks for less than this has left no room for the payload.
pub const MIN_INPUT_FRAME_LEN: usize = 1024;

/// Checks that negotiated limits leave a connection able to carry what the protocol requires.
///
/// Section 9 calls these configurable resource limits, so a peer is free to declare less than the
/// protocol default and this build holds it to what it declared. Each floor here is what the
/// connection itself could not work below, and each is conservative rather than minimal: the
/// control and input bounds leave room for the transport's own frames and for one envelope with
/// its keystrokes, the attachment bound is the complete chunk allowance sections 14 and 23 define,
/// and the send queue has to fit one such chunk beside the control reserve. A declaration above a floor is always accepted; this build clamps it to its own
/// codec maxima, which is how a later version raises a bound without breaking this one.
///
/// # Errors
///
/// Returns [`ErrorCode::InvalidArgument`] naming the field and the value that is too small. The
/// remedy is a configuration change on whichever side declared it.
pub fn check_negotiated(limits: ReceiveLimits) -> core::result::Result<(), ProtocolError> {
    check_negotiated_at(limits, MIN_CONTROL_FRAME_LEN)
}

/// Checks negotiated limits as [`check_negotiated`] does, for a connection whose control frame
/// bound must also be at least `control_floor`.
///
/// A `control_floor` above [`MIN_CONTROL_FRAME_LEN`] is the floor of a host that holds the peers of
/// its network connections to a larger control frame than the transport itself needs. A control
/// bound below it is refused first, in words that name the field, the value and that floor, and
/// every other check runs as [`check_negotiated`] runs it. A `control_floor` at or below
/// [`MIN_CONTROL_FRAME_LEN`] adds nothing: the transport's own floor and words apply.
///
/// # Errors
///
/// Returns [`ErrorCode::InvalidArgument`] naming the field and the value that is too small.
pub fn check_negotiated_at(
    limits: ReceiveLimits,
    control_floor: usize,
) -> core::result::Result<(), ProtocolError> {
    let declared_control = limits.max_control_frame_len.get();
    if control_floor > MIN_CONTROL_FRAME_LEN && declared_control < control_floor as u64 {
        return Err(ProtocolError::new(
            ErrorCode::InvalidArgument,
            format!(
                "max_control_frame_len is {declared_control}; this host needs at least \
                 {control_floor} for a network connection; raise it on the side that declared it"
            ),
        ));
    }
    let floors: [(&str, u64, u64); 5] = [
        (
            "max_control_frame_len",
            limits.max_control_frame_len.get(),
            MIN_CONTROL_FRAME_LEN as u64,
        ),
        (
            "max_input_frame_len",
            limits.max_input_frame_len.get(),
            MIN_INPUT_FRAME_LEN as u64,
        ),
        (
            "max_attachment_frame_len",
            limits.max_attachment_frame_len.get(),
            MAX_ATTACHMENT_FRAME_LEN as u64,
        ),
        (
            "max_outstanding_mutations",
            limits.max_outstanding_mutations.get(),
            1,
        ),
        (
            "max_send_queue_bytes",
            limits.max_send_queue_bytes.get(),
            MIN_SEND_QUEUE_BYTES as u64,
        ),
    ];
    for (field, declared, floor) in floors {
        if declared < floor {
            return Err(ProtocolError::new(
                ErrorCode::InvalidArgument,
                format!(
                    "a negotiated {field} of {declared} is below the {floor} this connection needs \
                     to carry its own traffic"
                ),
            ));
        }
    }
    Ok(())
}

/// The send priority of an interactive stream.
pub const PRIORITY_INTERACTIVE: i32 = 20;

/// The send priority of a live stream.
pub const PRIORITY_LIVE: i32 = 0;

/// The send priority of a bulk stream.
///
/// Negative, so a bulk transfer yields to everything else on the connection rather than merely
/// sharing the link with it.
pub const PRIORITY_BULK: i32 = -20;

/// Returns how a stream kind is scheduled.
#[must_use]
pub const fn class_of(kind: StreamKind) -> StreamClass {
    match kind {
        // Control carries requests, responses and receipts; input carries keystrokes. Both are
        // small and both are what a person is waiting on.
        StreamKind::Control | StreamKind::TerminalInput => StreamClass::Interactive,
        StreamKind::TerminalOutput | StreamKind::SemanticUpdates => StreamClass::Live,
        StreamKind::AttachmentChunks | StreamKind::DownloadChunks => StreamClass::Bulk,
    }
}

/// Returns the send priority of a stream kind.
#[must_use]
pub const fn priority_of(kind: StreamKind) -> i32 {
    match class_of(kind) {
        StreamClass::Interactive => PRIORITY_INTERACTIVE,
        StreamClass::Live => PRIORITY_LIVE,
        StreamClass::Bulk => PRIORITY_BULK,
    }
}

/// Default maximum concurrent bulk streams on one connection.
///
/// A configurable resource limit, not a subscription restriction. Four is enough for a device to
/// move several attachments at once and small enough that no single peer can fill the connection
/// with transfers.
pub const DEFAULT_MAX_BULK_STREAMS: usize = 4;

/// The bounds a connection places on what it hands the connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SendLimits {
    /// Maximum concurrent bulk streams.
    pub max_bulk_streams: usize,
    /// Maximum bytes the application is handing the connection across all bulk streams at once.
    pub max_bulk_queued_bytes: usize,
    /// Maximum bytes the application is handing the connection across all data streams at once.
    pub max_queued_bytes: usize,
}

/// How much of the peer's declared send budget the application never hands to a bulk transfer.
///
/// Section 23 requires that bulk streams cannot consume the entire send budget. This is the part of
/// that budget the application will not give them. It is not a reservation inside the connection:
/// bytes the connection has already accepted still occupy its window until the peer acknowledges
/// them, and the transport has no way to observe when they drain.
pub const CONTROL_RESERVE_BYTES: usize = 1024 * 1024;

impl Default for SendLimits {
    fn default() -> Self {
        Self {
            max_bulk_streams: DEFAULT_MAX_BULK_STREAMS,
            max_bulk_queued_bytes: MAX_SEND_QUEUE_BYTES - CONTROL_RESERVE_BYTES,
            max_queued_bytes: MAX_SEND_QUEUE_BYTES,
        }
    }
}

impl SendLimits {
    /// Returns the largest complete frame a write of `class` can ever be admitted with.
    ///
    /// A message is encoded under this as well as under its stream kind's bound, so a message that
    /// this connection could never queue is refused as too large before it costs a write. The
    /// encoder counts the encoding's length before it writes it, so the refusal costs neither the
    /// write, nor the charge, nor a buffer the size of the message.
    #[must_use]
    pub const fn ceiling_for(&self, class: StreamClass) -> usize {
        match class {
            StreamClass::Bulk if self.max_bulk_queued_bytes < self.max_queued_bytes => {
                self.max_bulk_queued_bytes
            }
            _ => self.max_queued_bytes,
        }
    }

    /// Checks that these limits leave a connection able to carry what the protocol requires.
    ///
    /// Configuration is checked where it is supplied rather than where it is used, so a host or
    /// client that was given limits it could not work within says so at startup instead of
    /// refusing a transfer later. [`StreamBudget::new`] itself stays unchecked, which is what lets
    /// a test drive admission with a few hundred bytes.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::Configuration`] naming the field that is too small.
    pub fn check(&self) -> Result<()> {
        let refuse = |reason: String| {
            Err(TransportError::Configuration {
                what: format!("{self:?}"),
                kind: "send budget",
                reason,
            })
        };
        if self.max_bulk_streams == 0 {
            return refuse("max_bulk_streams is zero, so no transfer could ever open".to_owned());
        }
        if self.max_queued_bytes < MIN_SEND_QUEUE_BYTES {
            return refuse(format!(
                "max_queued_bytes is {}, below the {MIN_SEND_QUEUE_BYTES} an attachment frame and \
                 the control reserve need",
                self.max_queued_bytes
            ));
        }
        if self.max_bulk_queued_bytes < MAX_ATTACHMENT_FRAME_LEN {
            return refuse(format!(
                "max_bulk_queued_bytes is {}, below the {MAX_ATTACHMENT_FRAME_LEN} one complete \
                 attachment frame needs",
                self.max_bulk_queued_bytes
            ));
        }
        // Subtraction rather than addition: the check above already put `max_queued_bytes` above
        // the control reserve, and a bulk ceiling near `usize::MAX` would make the addition wrap.
        if self.max_bulk_queued_bytes > self.max_queued_bytes - CONTROL_RESERVE_BYTES {
            return refuse(format!(
                "max_bulk_queued_bytes is {}, which leaves less than the {CONTROL_RESERVE_BYTES} \
                 control reserve inside a {} budget",
                self.max_bulk_queued_bytes, self.max_queued_bytes
            ));
        }
        Ok(())
    }

    /// Returns these limits held to what the connection negotiated.
    ///
    /// A peer that declared a smaller send queue than the protocol default is held to what it
    /// declared, and bulk traffic is held to that less the control reserve, so a transfer never
    /// fills the budget that peer said it would accept. Limits that passed [`SendLimits::check`]
    /// still pass it after this, because the declaration passed [`check_negotiated`] first.
    #[must_use]
    pub fn negotiated(self, limits: ReceiveLimits) -> Self {
        let declared = usize::try_from(limits.max_send_queue_bytes.get())
            .unwrap_or(usize::MAX)
            .max(1);
        Self {
            max_queued_bytes: declared.min(self.max_queued_bytes),
            max_bulk_queued_bytes: declared
                .saturating_sub(CONTROL_RESERVE_BYTES)
                .max(1)
                .min(self.max_bulk_queued_bytes),
            ..self
        }
    }
}

/// Tracks what the bulk streams of one connection are using.
///
/// A budget is shared by every task that writes on the connection, so it locks. The critical
/// section is an integer comparison; nothing is held across an await point.
#[derive(Debug)]
pub struct StreamBudget {
    limits: SendLimits,
    state: Mutex<BudgetState>,
    /// Woken each time a reservation is given back.
    released: tokio::sync::Notify,
}

#[derive(Debug, Default)]
struct BudgetState {
    open_bulk_streams: usize,
    queued_bytes: usize,
    bulk_queued_bytes: usize,
}

impl StreamBudget {
    /// Creates a budget with the given limits.
    #[must_use]
    pub fn new(limits: SendLimits) -> Self {
        Self {
            limits,
            state: Mutex::new(BudgetState::default()),
            released: tokio::sync::Notify::new(),
        }
    }

    /// Returns the limits in force.
    #[must_use]
    pub const fn limits(&self) -> SendLimits {
        self.limits
    }

    /// Admits one more bulk stream.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::LimitExceeded`] when the connection already has as many bulk
    /// streams as it is allowed.
    pub fn open_bulk(self: &Arc<Self>) -> Result<BulkStreamSlot> {
        let mut state = self.lock();
        if state.open_bulk_streams >= self.limits.max_bulk_streams {
            return Err(TransportError::LimitExceeded {
                what: "concurrent bulk streams",
                limit: self.limits.max_bulk_streams,
            });
        }
        state.open_bulk_streams += 1;
        drop(state);
        Ok(BulkStreamSlot {
            budget: Arc::clone(self),
        })
    }

    /// Reserves queue space for one write of `class`.
    ///
    /// Every data-stream write is charged against the peer's whole send budget; a bulk write is
    /// charged again against the lower bulk ceiling. Both have to fit, and neither is charged
    /// until both do.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::LimitExceeded`] naming whichever ceiling the write would pass.
    /// The caller waits and tries again; nothing is dropped.
    pub fn reserve(self: &Arc<Self>, class: StreamClass, bytes: usize) -> Result<QueueReservation> {
        let mut state = self.lock();
        let queued = state.queued_bytes.saturating_add(bytes);
        if queued > self.limits.max_queued_bytes {
            return Err(TransportError::LimitExceeded {
                what: "queued bytes",
                limit: self.limits.max_queued_bytes,
            });
        }
        let bulk = if class == StreamClass::Bulk {
            let bulk = state.bulk_queued_bytes.saturating_add(bytes);
            if bulk > self.limits.max_bulk_queued_bytes {
                return Err(TransportError::LimitExceeded {
                    what: "queued bulk bytes",
                    limit: self.limits.max_bulk_queued_bytes,
                });
            }
            Some(bulk)
        } else {
            None
        };
        state.queued_bytes = queued;
        if let Some(bulk) = bulk {
            state.bulk_queued_bytes = bulk;
        }
        drop(state);
        Ok(QueueReservation {
            budget: Arc::clone(self),
            class,
            bytes,
        })
    }

    /// Returns a wait that ends when a write's reservation is given back after this call.
    ///
    /// A writer that [`StreamBudget::reserve`] refused waits on this and tries again. It makes the
    /// wait before the attempt and awaits it only when the attempt is refused: the wait counts
    /// every reservation given back from the moment it is made, whether or not it has been polled,
    /// so room given back between the refusal and the await is not missed. Every writer that is
    /// waiting is woken, because each tries again and not each will fit. The wait can end when
    /// the room that came back is not the room this writer needs, so a writer whose attempt is
    /// refused again makes a new wait and waits again. A write larger than
    /// [`SendLimits::ceiling_for`] its class is refused for good: no room given back admits it, and
    /// its writer must not wait.
    pub fn released(&self) -> impl Future<Output = ()> + '_ {
        self.released.notified()
    }

    /// Returns how many bulk streams are open.
    #[must_use]
    #[cfg(any(test, feature = "testing"))]
    pub fn open_bulk_streams(&self) -> usize {
        self.lock().open_bulk_streams
    }

    /// Returns how many bytes the application is handing the connection.
    #[must_use]
    #[cfg(any(test, feature = "testing"))]
    pub fn queued_bytes(&self) -> usize {
        self.lock().queued_bytes
    }

    /// Returns how many of those bytes belong to bulk streams.
    #[must_use]
    #[cfg(any(test, feature = "testing"))]
    pub fn bulk_queued_bytes(&self) -> usize {
        self.lock().bulk_queued_bytes
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BudgetState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// One admitted bulk stream. The slot is returned when it is dropped.
#[derive(Debug)]
pub struct BulkStreamSlot {
    budget: Arc<StreamBudget>,
}

impl Drop for BulkStreamSlot {
    fn drop(&mut self) {
        let mut state = self.budget.lock();
        state.open_bulk_streams = state.open_bulk_streams.saturating_sub(1);
    }
}

/// Queue space reserved for one bulk write. It is released when the write completes.
#[derive(Debug)]
pub struct QueueReservation {
    budget: Arc<StreamBudget>,
    class: StreamClass,
    bytes: usize,
}

impl QueueReservation {
    /// Returns the reserved size.
    #[must_use]
    #[cfg(any(test, feature = "testing"))]
    pub const fn bytes(&self) -> usize {
        self.bytes
    }
}

impl Drop for QueueReservation {
    fn drop(&mut self) {
        let mut state = self.budget.lock();
        state.queued_bytes = state.queued_bytes.saturating_sub(self.bytes);
        if self.class == StreamClass::Bulk {
            state.bulk_queued_bytes = state.bulk_queued_bytes.saturating_sub(self.bytes);
        }
        // The room is given back before anyone is told: a writer that wakes and tries again has to
        // find it, or its new wait would not see this release.
        drop(state);
        self.budget.released.notify_waiters();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_and_input_outrank_bulk_transfers() {
        assert!(priority_of(StreamKind::Control) > priority_of(StreamKind::AttachmentChunks));
        assert!(priority_of(StreamKind::TerminalInput) > priority_of(StreamKind::AttachmentChunks));
        assert!(priority_of(StreamKind::Control) > priority_of(StreamKind::TerminalOutput));
        assert!(
            priority_of(StreamKind::TerminalOutput) > priority_of(StreamKind::AttachmentChunks)
        );
    }

    #[test]
    fn every_stream_kind_has_a_class() {
        for kind in StreamKind::ALL {
            let _ = class_of(*kind);
        }
        assert_eq!(class_of(StreamKind::AttachmentChunks), StreamClass::Bulk);
    }

    #[test]
    fn a_download_stream_is_bulk_and_yields_to_control_and_input() {
        assert_eq!(class_of(StreamKind::DownloadChunks), StreamClass::Bulk);
        assert_eq!(
            priority_of(StreamKind::DownloadChunks),
            priority_of(StreamKind::AttachmentChunks)
        );
        assert!(priority_of(StreamKind::Control) > priority_of(StreamKind::DownloadChunks));
        assert!(priority_of(StreamKind::TerminalInput) > priority_of(StreamKind::DownloadChunks));
    }

    #[test]
    fn a_connection_admits_no_more_bulk_streams_than_its_limit() {
        let budget = Arc::new(StreamBudget::new(SendLimits {
            max_bulk_streams: 2,
            max_bulk_queued_bytes: 1024,
            max_queued_bytes: 1024,
        }));
        let first = budget.open_bulk().expect("the first slot");
        let second = budget.open_bulk().expect("the second slot");
        assert!(matches!(
            budget.open_bulk(),
            Err(TransportError::LimitExceeded {
                what: "concurrent bulk streams",
                limit: 2
            })
        ));
        drop(second);
        let _third = budget.open_bulk().expect("a freed slot is reusable");
        drop(first);
        assert_eq!(budget.open_bulk_streams(), 1);
    }

    #[test]
    fn queued_bulk_bytes_stay_inside_the_bulk_ceiling() {
        let budget = Arc::new(StreamBudget::new(SendLimits {
            max_bulk_streams: 4,
            max_bulk_queued_bytes: 1000,
            max_queued_bytes: 4000,
        }));
        let first = budget
            .reserve(StreamClass::Bulk, 600)
            .expect("the first reservation");
        assert!(matches!(
            budget.reserve(StreamClass::Bulk, 600),
            Err(TransportError::LimitExceeded {
                what: "queued bulk bytes",
                ..
            })
        ));
        assert_eq!(first.bytes(), 600);
        drop(first);
        assert_eq!(budget.queued_bytes(), 0);
        assert_eq!(budget.bulk_queued_bytes(), 0);
        let _second = budget
            .reserve(StreamClass::Bulk, 1000)
            .expect("the whole bulk ceiling at once");
    }

    #[test]
    fn every_class_is_charged_against_the_whole_send_budget() {
        let budget = Arc::new(StreamBudget::new(SendLimits {
            max_bulk_streams: 4,
            max_bulk_queued_bytes: 1000,
            max_queued_bytes: 1500,
        }));
        let interactive = budget
            .reserve(StreamClass::Interactive, 800)
            .expect("an interactive write");
        let live = budget
            .reserve(StreamClass::Live, 600)
            .expect("a live write");
        assert_eq!(budget.queued_bytes(), 1400);
        // Nothing above the bulk ceiling was charged to it.
        assert_eq!(budget.bulk_queued_bytes(), 0);
        assert!(matches!(
            budget.reserve(StreamClass::Bulk, 200),
            Err(TransportError::LimitExceeded {
                what: "queued bytes",
                limit: 1500
            })
        ));
        drop(live);
        let _bulk = budget
            .reserve(StreamClass::Bulk, 200)
            .expect("room freed by the finished write");
        assert_eq!(budget.bulk_queued_bytes(), 200);
        drop(interactive);
        assert_eq!(budget.queued_bytes(), 200);
    }

    #[test]
    fn a_refused_bulk_write_charges_neither_ceiling() {
        let budget = Arc::new(StreamBudget::new(SendLimits {
            max_bulk_streams: 4,
            max_bulk_queued_bytes: 100,
            max_queued_bytes: 4000,
        }));
        assert!(budget.reserve(StreamClass::Bulk, 200).is_err());
        assert_eq!(budget.queued_bytes(), 0);
        assert_eq!(budget.bulk_queued_bytes(), 0);
    }

    #[test]
    fn a_smaller_negotiated_send_budget_lowers_both_ceilings() {
        use kr_protocol::scalars::U64;
        let negotiated = ReceiveLimits {
            max_send_queue_bytes: U64::new(3 * 1024 * 1024),
            ..ReceiveLimits::default()
        };
        let limits = SendLimits::default().negotiated(negotiated);
        assert_eq!(limits.max_queued_bytes, 3 * 1024 * 1024);
        assert_eq!(limits.max_bulk_queued_bytes, 2 * 1024 * 1024);
        // A larger declaration never raises either ceiling above the protocol default.
        let generous = ReceiveLimits {
            max_send_queue_bytes: U64::new(64 * 1024 * 1024),
            ..ReceiveLimits::default()
        };
        let raised = SendLimits::default().negotiated(generous);
        assert_eq!(
            raised.max_queued_bytes,
            SendLimits::default().max_queued_bytes
        );
        assert_eq!(
            raised.max_bulk_queued_bytes,
            SendLimits::default().max_bulk_queued_bytes
        );
    }

    #[test]
    fn a_send_queue_too_small_for_an_attachment_frame_is_refused() {
        use kr_protocol::scalars::U64;
        let workable = SendLimits::default().negotiated(ReceiveLimits {
            max_send_queue_bytes: U64::new(MIN_SEND_QUEUE_BYTES as u64),
            ..ReceiveLimits::default()
        });
        assert!(
            workable.ceiling_for(StreamClass::Bulk) >= MAX_ATTACHMENT_FRAME_LEN,
            "the floor is exactly what one complete attachment frame needs"
        );
        workable
            .check()
            .expect("negotiating down to the floor leaves workable limits");
        check_negotiated(ReceiveLimits {
            max_send_queue_bytes: U64::new(MIN_SEND_QUEUE_BYTES as u64),
            ..ReceiveLimits::default()
        })
        .expect("the floor itself is workable");
        let error = check_negotiated(ReceiveLimits {
            max_send_queue_bytes: U64::new(MIN_SEND_QUEUE_BYTES as u64 - 1),
            ..ReceiveLimits::default()
        })
        .expect_err("a queue one byte below the floor is refused");
        assert_eq!(error.code, ErrorCode::InvalidArgument);
        check_negotiated(ReceiveLimits::default()).expect("the protocol default is workable");
    }

    #[test]
    fn a_frame_bound_below_what_the_connection_needs_is_refused() {
        use kr_protocol::scalars::U64;
        for (name, smaller) in [
            (
                "control",
                ReceiveLimits {
                    max_control_frame_len: U64::new(MIN_CONTROL_FRAME_LEN as u64 - 1),
                    ..ReceiveLimits::default()
                },
            ),
            (
                "input",
                ReceiveLimits {
                    max_input_frame_len: U64::new(4),
                    ..ReceiveLimits::default()
                },
            ),
            (
                "attachment",
                ReceiveLimits {
                    max_attachment_frame_len: U64::new(MAX_ATTACHMENT_FRAME_LEN as u64 - 1),
                    ..ReceiveLimits::default()
                },
            ),
            (
                "mutations",
                ReceiveLimits {
                    max_outstanding_mutations: U64::new(0),
                    ..ReceiveLimits::default()
                },
            ),
        ] {
            let error = check_negotiated(smaller)
                .expect_err("a bound below what the connection needs is refused");
            assert_eq!(error.code, ErrorCode::InvalidArgument, "the {name} bound");
        }
    }

    #[test]
    fn a_peer_may_negotiate_frame_bounds_below_the_protocol_defaults() {
        use kr_protocol::scalars::U64;
        // Section 9 calls these configurable resource limits. A peer that wants smaller frames than
        // the defaults gets them, as long as the connection's own traffic still fits.
        check_negotiated(ReceiveLimits {
            max_control_frame_len: U64::new(MIN_CONTROL_FRAME_LEN as u64),
            max_input_frame_len: U64::new(MIN_INPUT_FRAME_LEN as u64),
            max_outstanding_mutations: U64::new(1),
            ..ReceiveLimits::default()
        })
        .expect("the floors themselves are workable");
        check_negotiated(ReceiveLimits {
            max_control_frame_len: U64::new(64 * 1024),
            max_input_frame_len: U64::new(1024),
            ..ReceiveLimits::default()
        })
        .expect("a smaller but workable declaration is accepted");
    }

    #[test]
    fn the_frame_floors_cover_the_traffic_the_connection_itself_sends() {
        use kr_protocol::envelope::{ControlEvent, ControlFrame};
        use kr_protocol::hello::ActionWindow;
        use kr_protocol::ids::{
            ActionWindowId, ActorId, BootEpoch, ConnectionId, ControllerGeneration,
            MAX_OPAQUE_ID_LEN,
        };
        use kr_protocol::scalars::{Nullable, TimestampMs, Uuid};

        let framed = |bytes: Vec<u8>| bytes.len() + kr_protocol::frame::FRAME_LENGTH_PREFIX_LEN;
        let renewal = ControlFrame::Event(ControlEvent::ActionWindowRenewed(ActionWindow {
            action_window_id: ActionWindowId::new("a".repeat(MAX_OPAQUE_ID_LEN))
                .expect("the longest identity the protocol allows"),
            connection_id: ConnectionId::new(Uuid::from_bytes([1; 16])),
            boot_epoch: BootEpoch::new(u64::MAX),
            issued_at_ms: TimestampMs::new(u64::MAX),
            valid_for_ms: kr_protocol::limits::MAX_ACTION_WINDOW,
        }));
        let keepalive = ControlFrame::Event(ControlEvent::Keepalive);
        for frame in [renewal, keepalive] {
            let encoded = framed(kr_cbor::to_canonical_vec(&frame).expect("a control frame"));
            assert!(
                encoded <= MIN_CONTROL_FRAME_LEN,
                "the control floor has to carry the connection's own frames: {encoded}"
            );
        }

        let envelope = kr_protocol::actor::ActorEnvelope {
            actor_id: ActorId::new("a".repeat(MAX_OPAQUE_ID_LEN))
                .expect("the longest identity the protocol allows"),
            ingress: kr_protocol::actor::ActorIngress::PairedDevice,
            device_id: Nullable::some(kr_protocol::ids::DeviceId::new(Uuid::from_bytes([2; 16]))),
            grant_id: Nullable::some(kr_protocol::ids::GrantId::new(Uuid::from_bytes([3; 16]))),
            grant_revision: Nullable::some(kr_protocol::ids::AuthorityRevision::new(u64::MAX)),
            controller_generation: ControllerGeneration::new(u64::MAX),
            connection_id: ConnectionId::new(Uuid::from_bytes([4; 16])),
        };
        let encoded = framed(kr_cbor::to_canonical_vec(&envelope).expect("an actor envelope"));
        assert!(
            encoded * 2 <= MIN_INPUT_FRAME_LEN,
            "the input floor has to leave room for keystrokes beside the envelope: {encoded}"
        );
    }

    #[test]
    fn local_limits_that_could_never_carry_a_transfer_are_refused() {
        let default = SendLimits::default();
        default.check().expect("the defaults are workable");
        assert!(
            SendLimits {
                max_bulk_streams: 0,
                ..default
            }
            .check()
            .is_err(),
            "no bulk stream means no transfer"
        );
        assert!(
            SendLimits {
                max_queued_bytes: MIN_SEND_QUEUE_BYTES - 1,
                max_bulk_queued_bytes: MAX_ATTACHMENT_FRAME_LEN,
                ..default
            }
            .check()
            .is_err(),
            "a budget below the floor could never carry a transfer"
        );
        assert!(
            SendLimits {
                max_bulk_queued_bytes: MAX_ATTACHMENT_FRAME_LEN - 1,
                ..default
            }
            .check()
            .is_err(),
            "a bulk ceiling below one attachment frame could never carry a chunk"
        );
        assert!(
            SendLimits {
                max_queued_bytes: 2 * 1024 * 1024,
                max_bulk_queued_bytes: 2 * 1024 * 1024,
                ..default
            }
            .check()
            .is_err(),
            "a bulk ceiling equal to the budget leaves nothing for control"
        );
        assert!(
            SendLimits {
                max_bulk_queued_bytes: usize::MAX,
                max_queued_bytes: MIN_SEND_QUEUE_BYTES,
                ..default
            }
            .check()
            .is_err(),
            "a ceiling at the top of the address space is refused, not wrapped"
        );
    }

    #[test]
    fn limits_that_pass_both_checks_still_pass_after_negotiation() {
        use kr_protocol::scalars::U64;
        let local = SendLimits::default();
        local.check().expect("the defaults are workable");
        for declared in [
            MIN_SEND_QUEUE_BYTES,
            MIN_SEND_QUEUE_BYTES + 1,
            3 * 1024 * 1024,
            MAX_SEND_QUEUE_BYTES,
            MAX_SEND_QUEUE_BYTES * 4,
        ] {
            let limits = ReceiveLimits {
                max_send_queue_bytes: U64::new(declared as u64),
                ..ReceiveLimits::default()
            };
            check_negotiated(limits).expect("the declaration is workable");
            local
                .negotiated(limits)
                .check()
                .expect("negotiation never produces limits the connection cannot use");
        }
    }

    #[test]
    fn the_default_queue_ceiling_leaves_room_for_control_traffic() {
        let limits = SendLimits::default();
        assert_eq!(limits.max_queued_bytes, MAX_SEND_QUEUE_BYTES);
        assert_eq!(limits.max_bulk_queued_bytes, 7 * 1024 * 1024);
        assert!(
            limits.max_bulk_queued_bytes + CONTROL_RESERVE_BYTES <= limits.max_queued_bytes,
            "the application never hands a transfer the whole send budget"
        );
    }

    /// A control size below the floor given is refused with the words that name the field, the
    /// value and the floor, and a size at the floor or above is accepted. The floor's question
    /// comes before every other: a size far below the floor gets the same words.
    #[test]
    fn a_control_size_below_the_floor_given_is_refused_in_the_words_that_name_it() {
        use kr_protocol::scalars::U64;
        let with_control = |bytes: u64| ReceiveLimits {
            max_control_frame_len: U64::new(bytes),
            ..ReceiveLimits::default()
        };
        assert_eq!(
            with_control(1_048_576),
            ReceiveLimits::default(),
            "the largest size is the protocol default"
        );
        let floor = 262_144;
        assert!(
            MIN_CONTROL_FRAME_LEN < floor,
            "the floor given is above the transport's own"
        );

        let error = check_negotiated_at(with_control(262_143), floor)
            .expect_err("a size one byte below the floor is refused");
        assert_eq!(error.code, ErrorCode::InvalidArgument);
        assert_eq!(
            error.message,
            "max_control_frame_len is 262143; this host needs at least 262144 for a network \
             connection; raise it on the side that declared it"
        );
        let error = check_negotiated_at(with_control(8_000), floor)
            .expect_err("a size far below the floor is refused");
        assert_eq!(error.code, ErrorCode::InvalidArgument);
        assert_eq!(
            error.message,
            "max_control_frame_len is 8000; this host needs at least 262144 for a network \
             connection; raise it on the side that declared it"
        );
        let at_floor = check_negotiated_at(with_control(262_144), floor);
        assert!(
            at_floor.is_ok(),
            "the floor itself is accepted: {at_floor:?}"
        );
        let largest = check_negotiated_at(with_control(1_048_576), floor);
        assert!(largest.is_ok(), "the largest size is accepted: {largest:?}");
        let input_at_its_floor = check_negotiated_at(
            ReceiveLimits {
                max_input_frame_len: U64::new(MIN_INPUT_FRAME_LEN as u64),
                ..ReceiveLimits::default()
            },
            floor,
        );
        assert!(
            input_at_its_floor.is_ok(),
            "the control floor is not the input member's floor: {input_at_its_floor:?}"
        );

        let error = check_negotiated_at(with_control(16_383), MIN_CONTROL_FRAME_LEN)
            .expect_err("a size below the transport's own floor is refused");
        assert_eq!(error.code, ErrorCode::InvalidArgument);
        assert_eq!(
            error.message,
            "a negotiated max_control_frame_len of 16383 is below the 16384 this connection \
             needs to carry its own traffic"
        );
        let at_transport_floor = check_negotiated_at(with_control(16_384), MIN_CONTROL_FRAME_LEN);
        assert!(
            at_transport_floor.is_ok(),
            "the transport's own floor is accepted: {at_transport_floor:?}"
        );
    }

    /// Each of the other four members is refused below its own floor, with the words it always
    /// had, whatever control floor is given, and is accepted at that floor.
    ///
    /// So the control floor given changes the question about the control member and no other.
    #[test]
    fn the_other_members_keep_their_floors_and_words_whatever_control_floor_is_given() {
        use kr_protocol::scalars::U64;
        let words = |field: &str, declared: usize, floor: usize| {
            format!(
                "a negotiated {field} of {declared} is below the {floor} this connection needs \
                 to carry its own traffic"
            )
        };
        let members = [
            (
                "max_input_frame_len",
                MIN_INPUT_FRAME_LEN,
                ReceiveLimits {
                    max_input_frame_len: U64::new(MIN_INPUT_FRAME_LEN as u64 - 1),
                    ..ReceiveLimits::default()
                },
                ReceiveLimits {
                    max_input_frame_len: U64::new(MIN_INPUT_FRAME_LEN as u64),
                    ..ReceiveLimits::default()
                },
            ),
            (
                "max_attachment_frame_len",
                MAX_ATTACHMENT_FRAME_LEN,
                ReceiveLimits {
                    max_attachment_frame_len: U64::new(MAX_ATTACHMENT_FRAME_LEN as u64 - 1),
                    ..ReceiveLimits::default()
                },
                ReceiveLimits {
                    max_attachment_frame_len: U64::new(MAX_ATTACHMENT_FRAME_LEN as u64),
                    ..ReceiveLimits::default()
                },
            ),
            (
                "max_outstanding_mutations",
                1,
                ReceiveLimits {
                    max_outstanding_mutations: U64::new(0),
                    ..ReceiveLimits::default()
                },
                ReceiveLimits {
                    max_outstanding_mutations: U64::new(1),
                    ..ReceiveLimits::default()
                },
            ),
            (
                "max_send_queue_bytes",
                MIN_SEND_QUEUE_BYTES,
                ReceiveLimits {
                    max_send_queue_bytes: U64::new(MIN_SEND_QUEUE_BYTES as u64 - 1),
                    ..ReceiveLimits::default()
                },
                ReceiveLimits {
                    max_send_queue_bytes: U64::new(MIN_SEND_QUEUE_BYTES as u64),
                    ..ReceiveLimits::default()
                },
            ),
        ];
        assert_eq!(members.len(), 4, "four members besides the control size");
        for control_floor in [MIN_CONTROL_FRAME_LEN, 262_144] {
            for (field, floor, below, at) in members {
                let error = check_negotiated_at(below, control_floor)
                    .expect_err("a member below its own floor is refused");
                assert_eq!(error.code, ErrorCode::InvalidArgument, "{field}");
                assert_eq!(
                    error.message,
                    words(field, floor.saturating_sub(1), floor),
                    "{field} at control floor {control_floor}"
                );
                check_negotiated_at(at, control_floor)
                    .expect("a member at its own floor is accepted");
            }
        }
    }

    /// `check_negotiated` is the check at the transport's own control floor: for every limits value
    /// it returns what `check_negotiated_at` returns at that floor, the error's code and words
    /// included.
    ///
    /// The comparison runs over four limits values: both sides of the transport's own floor, a
    /// size far below it and the default. A wrapper that passed a higher floor would refuse the
    /// size at the transport's floor, which the check at that floor accepts.
    #[test]
    fn the_transports_check_is_the_check_at_the_transports_control_floor() {
        use kr_protocol::scalars::U64;
        let shape = |outcome: core::result::Result<(), ProtocolError>| {
            outcome.map_err(|error| (error.code, error.message))
        };
        let table = [
            ReceiveLimits {
                max_control_frame_len: U64::new(MIN_CONTROL_FRAME_LEN as u64 - 1),
                ..ReceiveLimits::default()
            },
            ReceiveLimits {
                max_control_frame_len: U64::new(MIN_CONTROL_FRAME_LEN as u64),
                ..ReceiveLimits::default()
            },
            ReceiveLimits {
                max_control_frame_len: U64::new(8_000),
                ..ReceiveLimits::default()
            },
            ReceiveLimits::default(),
        ];
        assert_eq!(table.len(), 4);
        assert!(
            shape(check_negotiated(table[0])).is_err(),
            "the table holds a refused value"
        );
        assert!(
            shape(check_negotiated(table[1])).is_ok(),
            "the table holds an accepted value"
        );
        for limits in table {
            assert_eq!(
                shape(check_negotiated(limits)),
                shape(check_negotiated_at(limits, MIN_CONTROL_FRAME_LEN)),
                "{limits:?}"
            );
        }
        let refused = shape(check_negotiated(table[0])).expect_err("refused");
        assert_eq!(
            refused.1,
            "a negotiated max_control_frame_len of 16383 is below the 16384 this connection \
             needs to carry its own traffic"
        );
    }
}
