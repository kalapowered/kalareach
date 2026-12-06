//! The bounded queue a connection's notices wait in.
//!
//! A notice is something a binding produced without being asked: document nodes, a gap, a fault or
//! a disabling. Between the binding's thread and whoever reads the connection there has to be
//! somewhere for them to wait, and that somewhere has to be bounded: a component can emit a
//! mebibyte per call, and a reader that has stopped reading must not be able to make either process
//! grow without limit.
//!
//! # One bound, and nothing outside it
//!
//! [`MAX_NOTICE_BYTES`] covers everything this queue holds, the record of what it has already
//! dropped included. Three things follow from that.
//!
//! Presentation gives way first. A document a reader never collected is a document the component
//! can draw again, so an overflow drops the oldest documents and counts them.
//!
//! Losses coalesce rather than accumulate. Every loss against one registration of a binding --
//! observations the runtime's queue dropped, documents this queue dropped -- folds into one record
//! and travels as one gap, so a reader that has stopped reading cannot be given a backlog of gaps
//! either.
//!
//! A fault and a disabling are never dropped: nothing else tells a reader that a binding stopped
//! working. If even those will not fit once every document has gone, the queue says so and the
//! connection is over. A connection whose reliable news cannot be delivered is not one worth
//! keeping open, and pretending otherwise would be the unbounded growth this bound exists to
//! prevent.
//!
//! # What the fourth protocol adds
//!
//! A notice of the third protocol is the same notice on the fourth, and the fourth says more of
//! some: a gap names the first and last event it lost, and a fault names the event that trapped
//! ([`Beyond`]). The queue keeps that with the notice and folds the positions of losses into one
//! record as it folds their counts, so a gap bounds everything it counts.
//!
//! What an instance has consumed ([`ConsumedReport`]) is not a notice of the third protocol, and
//! only a reader of the fourth is given it ([`NoticeStream::recv_four`]). It is one for each
//! registration, a newer report replaces one that has not been taken, and it is taken after every
//! notice queued before it was made and before every notice queued after. A loss is still told
//! first, so a reader hears of what was lost before it hears what was consumed.
//!
//! # Whose a notice is
//!
//! A notice names its binding and nothing else, and an identifier can be registered, removed and
//! registered again while notices of the first registration are still waiting or in a reader's
//! hands. A producer that knows which registration a notice comes from says so
//! ([`NoticeSink::send_from`]), and the queue keeps that with the notice and with every record it
//! makes on the notice's account: a loss is a loss of one registration, and two registrations of
//! one identifier never share a record. What the queue hands a reader says whose it is
//! ([`Delivered`]), so that a reader can leave unwritten what a registration that has gone left
//! behind, and [`NoticeSink::retract`] takes out of the queue everything one registration put in.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use kr_protocol::ids::SourceEventHandle;
use kr_protocol::scalars::Uuid;

use crate::protocol::{Notice, WireNode};

/// How many bytes of notices one connection may hold.
///
/// The observation queue's figure, because it bounds the same thing from the other side: what one
/// binding's traffic may cost a process that is not reading it as fast as it arrives.
pub const MAX_NOTICE_BYTES: u64 = 4 * 1024 * 1024;

/// What one notice costs of the queue before its contents are counted.
///
/// A notice is a record with a binding identifier and a discriminant, and it occupies a place in
/// this queue and a frame on the wire whatever its strings say. A loss record costs the same: it is
/// a binding identifier and three counts, and it becomes a notice.
const NOTICE_OVERHEAD_BYTES: u64 = 64;

/// What one document node costs.
///
/// The runtime charges the same fixed cost per node against a call's output budget, so a document
/// that fitted that budget fits this queue's accounting too.
const NODE_OVERHEAD_BYTES: u64 = crate::vocabulary::NODE_OVERHEAD_BYTES;

/// How many dropped documents this queue remembers the identity of at once.
///
/// One per binding with an unfinished dropped document is what it takes in practice: a document's
/// pieces are produced by one call and offered one after another, so a record is made and released
/// within one pass. The bound is what keeps a pathological producer from making the record itself
/// the thing that grows. Past it the connection ends, because forgetting one of these records would
/// mean delivering the end of a document without its beginning.
const MAX_DROPPED_REMEMBERED: usize = 256;

/// Which registration of a binding produced a notice.
///
/// A number the producer chooses for each registration and never uses for another, as long as the
/// queue lives. The queue compares origins and nothing more.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Origin(u64);

impl Origin {
    /// Names the registration `number` stands for.
    #[must_use]
    pub const fn new(number: u64) -> Self {
        Self(number)
    }
}

/// What a notice says for the fourth plugin host protocol beyond what the third says.
///
/// The queue keeps it with the notice and never reads it, except to fold the positions of one
/// registration's losses into one record as it folds their counts. A producer for the third
/// protocol offers none, and every member is then empty.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Beyond {
    /// For a gap: the first event lost, in the order the events were offered to the binding.
    pub first: Option<Bound>,
    /// For a gap: the last event lost, in that order.
    pub last: Option<Bound>,
    /// For a fault: the event whose `observe` trapped, where the call was one.
    pub event: Option<SourceEventHandle>,
    /// For a fault: the generation the next call runs under.
    pub generation: u32,
}

impl Beyond {
    /// What the handles of this record cost of the queue.
    fn bytes(&self) -> u64 {
        let bounds = [&self.first, &self.last]
            .into_iter()
            .flatten()
            .map(|bound| bound.handle.as_str().len() as u64)
            .sum::<u64>();
        bounds
            + self
                .event
                .as_ref()
                .map_or(0, |handle| handle.as_str().len() as u64)
    }
}

/// An event that bounds a loss, and the place it held among the events offered to its binding.
///
/// Losses reach a queue in the order their producers report them, which is not always the order
/// their events were offered in: a request is never evicted, so one that was offered early can be
/// observed, and lost, after a later observation was evicted and reported. The place is what lets
/// the queue keep the earliest and the latest event of every loss it folds, whatever order the
/// losses came in. It is the binding's own count and is never written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bound {
    /// The event.
    pub handle: SourceEventHandle,
    /// Where it stood among the events offered, counted from one.
    pub place: u64,
}

impl Bound {
    /// Returns the one of two bounds that stood earlier, where there is one.
    #[must_use]
    pub fn earlier(this: Option<Self>, other: Option<Self>) -> Option<Self> {
        match (this, other) {
            (Some(this), Some(other)) => Some(if other.place < this.place {
                other
            } else {
                this
            }),
            (this, None) => this,
            (None, other) => other,
        }
    }

    /// Returns the one of two bounds that stood later, where there is one.
    #[must_use]
    pub fn later(this: Option<Self>, other: Option<Self>) -> Option<Self> {
        match (this, other) {
            (Some(this), Some(other)) => Some(if other.place > this.place {
                other
            } else {
                this
            }),
            (this, None) => this,
            (None, other) => other,
        }
    }
}

/// What one registration's instance has consumed, as a notice reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConsumedReport {
    /// The binding.
    pub binding_id: Uuid,
    /// How many times the instance has been replaced since the registration.
    pub generation: u32,
    /// Whether what it consumed is a prefix of what was offered.
    pub clean: bool,
    /// The last native event whose `observe` returned.
    pub native: Option<SourceEventHandle>,
    /// The last terminal event whose `observe` returned.
    pub terminal: Option<SourceEventHandle>,
    /// How many restores the binding had taken in when the report was made. A writer drops a
    /// report that names fewer than the binding has taken in since: it describes a state a restore
    /// replaced.
    pub restores: u32,
}

/// A notice taken from the queue, and the registration it came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Delivered {
    /// The registration that produced the notice, where its producer said so.
    pub origin: Option<Origin>,
    /// The notice.
    pub notice: Notice,
    /// What the fourth protocol adds to it.
    pub beyond: Beyond,
}

/// A report taken from the queue, and the registration it came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConsumedDelivered {
    /// The registration whose instance the report is about.
    pub origin: Option<Origin>,
    /// The report.
    pub report: ConsumedReport,
}

/// What a reader of the fourth protocol takes from the queue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Delivery {
    /// A notice of the third protocol, and what the fourth adds to it.
    Notice(Delivered),
    /// What an instance has consumed.
    Consumed(ConsumedDelivered),
}

/// What became of a notice this queue was offered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Offered {
    /// It is in the queue, or folded into a loss the reader will be told about.
    Kept,
    /// It was presentation and there was no room. The loss is recorded, and the binding it came
    /// from should be asked to rebuild its document.
    Dropped,
    /// What must arrive will not fit, even with every document gone. The connection is over.
    Overflowed,
    /// It was a document and documents are withheld ([`NoticeSink::withhold_documents`]). Nothing
    /// was queued and nothing is owed for it until they are no longer withheld.
    Withheld,
    /// The reader is gone.
    Closed,
}

/// Returns what one notice costs of the queue.
#[must_use]
pub fn notice_bytes(notice: &Notice) -> u64 {
    let contents = match notice {
        Notice::Document { call, nodes, .. } => {
            call.len() as u64 + nodes.iter().map(node_bytes).sum::<u64>()
        }
        Notice::Gap { .. } => 0,
        Notice::Fault { call, detail, .. } => (call.len() + detail.len()) as u64,
        Notice::Disabled { reason, .. } => reason.len() as u64,
    };
    NOTICE_OVERHEAD_BYTES + contents
}

/// Returns what one document node costs, in the queue and in a frame.
#[must_use]
pub fn node_bytes(node: &WireNode) -> u64 {
    NODE_OVERHEAD_BYTES + (node.node_id.len() + node.body_json.len()) as u64
}

/// What one registration of a binding has lost, waiting to be told.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Loss {
    events: u32,
    bytes: u64,
    documents: u64,
    /// The earliest event any loss folded into this record names, by the place it was offered at.
    first: Option<Bound>,
    /// The latest event any loss folded into this record names, by the place it was offered at.
    last: Option<Bound>,
}

/// One registration of a binding, which is whose records the queue keeps.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Subject {
    binding_id: Uuid,
    origin: Option<Origin>,
}

impl Subject {
    const fn new(binding_id: Uuid, origin: Option<Origin>) -> Self {
        Self { binding_id, origin }
    }
}

/// A notice waiting, and the registration it came from.
#[derive(Debug)]
struct Entry {
    origin: Option<Origin>,
    notice: Notice,
    beyond: Beyond,
    /// Where the entry stands among the entries queued: a report that follows it is due once no
    /// entry with a lower or equal number is left.
    sequence: u64,
}

impl Entry {
    fn subject(&self) -> Subject {
        Subject::new(self.notice.binding_id(), self.origin)
    }

    /// What the entry costs of the queue.
    fn bytes(&self) -> u64 {
        notice_bytes(&self.notice) + self.beyond.bytes()
    }
}

/// What one registration's instance has consumed, waiting to be reported once every notice that
/// was queued before it has been taken.
#[derive(Debug)]
struct Owed {
    subject: Subject,
    /// The number of the last entry queued when the report was made: the report is due when no
    /// entry that number or lower is left.
    after: u64,
    report: ConsumedReport,
}

/// The shared state behind a sink and its stream.
#[derive(Debug)]
struct Shared {
    queue: Mutex<Queued>,
    wake: tokio::sync::Notify,
}

#[derive(Debug, Default)]
struct Queued {
    waiting: VecDeque<Entry>,
    held: u64,
    /// The number the next entry is given.
    next_sequence: u64,
    /// What each registration's instance has consumed, waiting to be reported, oldest first: one
    /// for each registration, a newer one replacing an older one that has not been taken and
    /// standing behind everything queued since.
    owed: VecDeque<Owed>,
    /// What each registration has lost, waiting to be reported as one gap.
    lost: HashMap<Subject, Loss>,
    /// The order the losses are reported in, so the oldest loss is the first a reader hears about.
    lost_order: VecDeque<Subject>,
    /// The documents this queue has dropped whose last piece it has not seen.
    ///
    /// A document is dropped whole, and its later pieces have not all arrived yet: a component
    /// draws a document in one call, but the pieces reach this queue one at a time. Remembering
    /// which document went is what keeps a straggler from being queued after its own document was
    /// dropped, which would show a reader the last piece of something it never received the rest
    /// of. An entry goes when that document's last piece is seen, when its registration goes, or when
    /// there are more of them than this queue will keep.
    gone: std::collections::HashSet<(Subject, u64)>,
    /// The order those were recorded in, so the oldest is the first to go if there are too many.
    gone_order: VecDeque<(Subject, u64)>,
    /// Whether documents are withheld: none is queued or delivered until this is lifted.
    withhold: bool,
    /// The registrations a document was withheld for, and how many documents each lost, waiting to
    /// be reported as losses when documents are no longer withheld.
    withheld: HashMap<Subject, u64>,
    closed: bool,
    /// Set when what must arrive would not fit. The connection is over.
    overflowed: bool,
    /// How many documents this queue has dropped in its life, for the health report.
    dropped: u64,
}

/// Where notices are put. Cloneable: one per binding forwarder, and one for the reader.
#[derive(Clone, Debug)]
pub struct NoticeSink {
    shared: Arc<Shared>,
}

/// Where notices are taken from. One consumer.
#[derive(Debug)]
pub struct NoticeStream {
    shared: Arc<Shared>,
}

/// Builds a bounded notice queue.
#[must_use]
pub fn channel() -> (NoticeSink, NoticeStream) {
    let shared = Arc::new(Shared {
        queue: Mutex::new(Queued::default()),
        wake: tokio::sync::Notify::new(),
    });
    (
        NoticeSink {
            shared: Arc::clone(&shared),
        },
        NoticeStream { shared },
    )
}

impl NoticeSink {
    /// Offers one notice that comes with no word of which registration produced it, dropping
    /// presentation rather than growing or waiting.
    pub fn send(&self, notice: Notice) -> Offered {
        self.offer(None, notice, Beyond::default())
    }

    /// Offers one notice that `origin` produced, dropping presentation rather than growing or
    /// waiting.
    pub fn send_from(&self, origin: Origin, notice: Notice) -> Offered {
        self.offer(Some(origin), notice, Beyond::default())
    }

    /// Offers one notice that `origin` produced, with what the fourth protocol adds to it.
    ///
    /// A gap's positions fold into the positions of the loss record it folds into, and a fault's
    /// stay with it.
    pub fn send_from_with(&self, origin: Origin, notice: Notice, beyond: Beyond) -> Offered {
        self.offer(Some(origin), notice, beyond)
    }

    /// Offers one notice that no registration is named for, with what the fourth protocol adds to
    /// it.
    pub fn send_with(&self, notice: Notice, beyond: Beyond) -> Offered {
        self.offer(None, notice, beyond)
    }

    /// Offers what the instance of `origin`'s registration has consumed, replacing the report that
    /// registration has not been told yet.
    ///
    /// A reader of the fourth protocol is given it after every notice queued before it.
    pub fn send_consumed_from(&self, origin: Origin, report: ConsumedReport) -> Offered {
        self.consumed(Some(origin), report)
    }

    /// Offers what an instance has consumed, as [`Self::send_consumed_from`] does, for a producer
    /// that names no registration.
    pub fn send_consumed(&self, report: ConsumedReport) -> Offered {
        self.consumed(None, report)
    }

    fn consumed(&self, origin: Option<Origin>, report: ConsumedReport) -> Offered {
        let Ok(mut queue) = self.shared.queue.lock() else {
            return Offered::Closed;
        };
        if queue.closed {
            return Offered::Closed;
        }
        let offered = queue.report_consumed(origin, report);
        let offered = if queue.overflowed {
            Offered::Overflowed
        } else {
            offered
        };
        drop(queue);
        self.shared.wake.notify_one();
        offered
    }

    fn offer(&self, origin: Option<Origin>, notice: Notice, beyond: Beyond) -> Offered {
        let Ok(mut queue) = self.shared.queue.lock() else {
            return Offered::Closed;
        };
        if queue.closed {
            return Offered::Closed;
        }
        let offered = queue.admit(origin, notice, beyond);
        // Admitting can be what ends the connection -- too many unfinished dropped documents, or
        // something that had to arrive and would not fit. The caller is told by this answer rather
        // than by the next one it happens to make.
        let offered = if queue.overflowed {
            Offered::Overflowed
        } else {
            offered
        };
        drop(queue);
        // One waiter, so one wake-up, and it leaves a permit behind when nobody is waiting yet. A
        // wake-up that woke nobody would otherwise be lost between the reader looking at an empty
        // queue and the reader waiting on it.
        self.shared.wake.notify_one();
        offered
    }

    /// Takes out of this queue everything it holds for one binding, whichever registration
    /// produced it: the notices waiting, the losses it owes, the documents it dropped whose last
    /// piece had not come, and the documents it withheld.
    ///
    /// For a reader whose notices come with no word of their origin, when the binding's
    /// registration goes: a client does this once the host has answered the removal, and the host
    /// wrote everything the registration produced before it answered, so what the queue holds is
    /// the removed registration's and the identifier's next registration starts with a queue that
    /// knows nothing about it.
    pub fn forget(&self, binding_id: Uuid) {
        self.remove(|subject| subject.binding_id == binding_id);
    }

    /// Takes out of this queue everything one registration has put in it: the notices waiting, the
    /// losses it owes, the documents it dropped whose last piece had not come, and the documents it
    /// withheld.
    ///
    /// Called when a registration goes, by whoever stops its producer from sending more, so that no
    /// later registration of the identifier is given what the one that went left behind. The queue
    /// goes on taking what the origin sends: it is the producer that stops. What a reader already
    /// took from the queue is not the queue's to take back; it is for the reader to leave
    /// unwritten, as [`Delivered`] lets it.
    pub fn retract(&self, origin: Origin) {
        self.remove(|subject| subject.origin == Some(origin));
    }

    fn remove(&self, doomed: impl Fn(&Subject) -> bool) {
        if let Ok(mut queue) = self.shared.queue.lock() {
            queue.remove(doomed);
        }
    }

    /// Withholds documents, or stops withholding them.
    ///
    /// While they are withheld a document is not queued, and the documents already queued are
    /// removed: the queue stops holding what will not be sent. A document that is withheld is not
    /// one the queue lost for want of room, so nothing is owed for it while they are withheld. A
    /// piece of a document that is withheld and is not its last is remembered as a dropped one is,
    /// so that the rest of that document is dropped when it arrives after documents are no longer
    /// withheld, and a reader is never given the end of a document it did not receive the start of.
    /// When documents are no longer withheld, one loss of documents for each registration that had one
    /// withheld is reported as a gap, which is how the reader learns to expect a fresh document and
    /// how the component is asked to draw one.
    pub fn withhold_documents(&self, withhold: bool) {
        if let Ok(mut queue) = self.shared.queue.lock() {
            queue.set_withhold(withhold);
        }
        self.shared.wake.notify_one();
    }

    /// Returns true while documents are withheld.
    #[must_use]
    pub fn documents_withheld(&self) -> bool {
        self.shared.queue.lock().is_ok_and(|queue| queue.withhold)
    }

    /// Closes the queue, so a reader waiting on it stops waiting.
    pub fn close(&self) {
        if let Ok(mut queue) = self.shared.queue.lock() {
            queue.closed = true;
        }
        self.shared.wake.notify_one();
    }

    /// Returns true once the queue is closed.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.shared.queue.lock().is_ok_and(|queue| queue.closed)
    }

    /// Returns how many bytes the queue holds, for a health report.
    #[must_use]
    pub fn held_bytes(&self) -> u64 {
        self.shared.queue.lock().map_or(0, |queue| queue.held)
    }

    /// Returns how many documents this queue has dropped for want of room.
    #[must_use]
    pub fn dropped_documents(&self) -> u64 {
        self.shared.queue.lock().map_or(0, |queue| queue.dropped)
    }
}

impl NoticeStream {
    /// Waits for the next notice, or returns nothing once the queue is closed and empty.
    pub async fn recv(&mut self) -> Option<Notice> {
        self.recv_delivered()
            .await
            .map(|delivered| delivered.notice)
    }

    /// Waits for the next notice and the registration it came from, or returns nothing once the
    /// queue is closed and empty.
    pub async fn recv_delivered(&mut self) -> Option<Delivered> {
        let shared = Arc::clone(&self.shared);
        loop {
            // Registered before the queue is looked at, so a notice that arrives between the look
            // and the wait is not one this waits for ever on.
            let waiting = shared.wake.notified();
            if let Some(delivered) = self.try_recv_delivered() {
                return Some(delivered);
            }
            if self.is_closed() {
                return None;
            }
            waiting.await;
        }
    }

    /// Takes the next notice if one is waiting.
    pub fn try_recv(&mut self) -> Option<Notice> {
        self.try_recv_delivered().map(|delivered| delivered.notice)
    }

    /// Takes the next notice and the registration it came from, if one is waiting.
    pub fn try_recv_delivered(&mut self) -> Option<Delivered> {
        self.shared
            .queue
            .lock()
            .ok()
            .and_then(|mut queue| match queue.take(false) {
                Some(Delivery::Notice(delivered)) => Some(delivered),
                Some(Delivery::Consumed(_)) | None => None,
            })
    }

    /// Waits for the next notice or report, or returns nothing once the queue is closed and empty.
    ///
    /// For a reader of the fourth protocol: it is given what an instance has consumed as well.
    pub async fn recv_four(&mut self) -> Option<Delivery> {
        let shared = Arc::clone(&self.shared);
        loop {
            let waiting = shared.wake.notified();
            if let Some(delivery) = self.try_recv_four() {
                return Some(delivery);
            }
            if self.is_closed() {
                return None;
            }
            waiting.await;
        }
    }

    /// Takes the next notice or report if one is waiting.
    pub fn try_recv_four(&mut self) -> Option<Delivery> {
        self.shared
            .queue
            .lock()
            .ok()
            .and_then(|mut queue| queue.take(true))
    }

    /// Returns how many bytes the queue holds.
    #[must_use]
    pub fn held_bytes(&self) -> u64 {
        self.shared.queue.lock().map_or(0, |queue| queue.held)
    }

    /// Returns how many documents this queue has dropped for want of room.
    #[must_use]
    pub fn dropped_documents(&self) -> u64 {
        self.shared.queue.lock().map_or(0, |queue| queue.dropped)
    }

    /// Returns true once the queue is closed.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.shared.queue.lock().is_ok_and(|queue| queue.closed)
    }

    /// Returns true while documents are withheld.
    #[must_use]
    pub fn documents_withheld(&self) -> bool {
        self.shared.queue.lock().is_ok_and(|queue| queue.withhold)
    }

    /// Says whether a notice this reader took is one to leave unwritten, and if it is a document
    /// withheld, records it as withheld as the queue records one it never held.
    ///
    /// For the task that writes notices, which asks it holding the connection's writer: documents
    /// are withheld or not at the moment the writer is taken, and a document taken off the queue
    /// before documents were withheld is not written after.
    pub fn skips_withheld(&self, origin: Option<Origin>, notice: &Notice) -> bool {
        let Ok(mut queue) = self.shared.queue.lock() else {
            return false;
        };
        if !queue.withhold {
            return false;
        }
        let Notice::Document {
            binding_id,
            document,
            last,
            ..
        } = notice
        else {
            return false;
        };
        queue.withhold_piece(Subject::new(*binding_id, origin), *document, *last);
        true
    }

    /// Returns true when the queue closed because what had to arrive would not fit.
    #[must_use]
    pub fn overflowed(&self) -> bool {
        self.shared.queue.lock().is_ok_and(|queue| queue.overflowed)
    }
}

impl Drop for NoticeStream {
    /// A reader that is gone is a reader nothing should keep producing for.
    fn drop(&mut self) {
        if let Ok(mut queue) = self.shared.queue.lock() {
            queue.closed = true;
            queue.waiting.clear();
            queue.owed.clear();
            queue.lost.clear();
            queue.lost_order.clear();
            queue.gone.clear();
            queue.gone_order.clear();
            queue.withheld.clear();
            queue.held = 0;
        }
    }
}

impl Queued {
    /// Admits one notice, making room by dropping presentation.
    fn admit(&mut self, origin: Option<Origin>, notice: Notice, beyond: Beyond) -> Offered {
        // A gap is not queued: it folds into what its registration has already lost, so a reader
        // that has stopped reading cannot be given a backlog of them either.
        if let Notice::Gap {
            binding_id,
            events,
            bytes,
            documents,
        } = notice
        {
            return self.absorb(
                Subject::new(binding_id, origin),
                Loss {
                    events,
                    bytes,
                    documents,
                    first: beyond.first,
                    last: beyond.last,
                },
            );
        }

        // Documents are withheld: this one is neither queued nor owed.
        if self.withhold
            && let Notice::Document {
                binding_id,
                document,
                last,
                ..
            } = &notice
        {
            self.withhold_piece(Subject::new(*binding_id, origin), *document, *last);
            return Offered::Withheld;
        }

        // A piece of a document this queue has already dropped. Queueing it would leave a reader
        // with part of a document and no way to tell; it belongs to the loss that took the rest.
        if self.already_dropped(origin, &notice) {
            if let Notice::Document {
                binding_id,
                document,
                last,
                ..
            } = &notice
            {
                self.gave_up_on(Subject::new(*binding_id, origin), *document, *last);
            }
            return Offered::Dropped;
        }

        let cost = notice_bytes(&notice) + beyond.bytes();
        let droppable = matches!(notice, Notice::Document { .. });
        while self.held + cost > MAX_NOTICE_BYTES && self.evict_oldest_document() {}
        // Making room can drop the very document this piece belongs to, and a piece admitted after
        // its own document went would be the one thing this record exists to prevent.
        if self.already_dropped(origin, &notice) {
            if let Notice::Document {
                binding_id,
                document,
                last,
                ..
            } = &notice
            {
                self.gave_up_on(Subject::new(*binding_id, origin), *document, *last);
            }
            return Offered::Dropped;
        }
        if self.held + cost > MAX_NOTICE_BYTES {
            if droppable {
                // Nothing left to make room with, and this is presentation. It goes, and the
                // reader is told so it expects a fresh document. The document is remembered like
                // any other that went, so the pieces of it that follow go too: a reader given a
                // final piece whose beginning never arrived would be told a document was whole.
                if let Notice::Document {
                    binding_id,
                    document,
                    last,
                    ..
                } = &notice
                {
                    self.gave_up_on(Subject::new(*binding_id, origin), *document, *last);
                }
                return self.absorb(
                    Subject::new(notice.binding_id(), origin),
                    Loss {
                        documents: 1,
                        ..Loss::default()
                    },
                );
            }
            // What must arrive will not fit even with every document gone. Nothing this connection
            // could say next would be answerable, so it is over.
            self.closed = true;
            self.overflowed = true;
            return Offered::Overflowed;
        }
        self.held += cost;
        self.next_sequence += 1;
        self.waiting.push_back(Entry {
            origin,
            notice,
            beyond,
            sequence: self.next_sequence,
        });
        Offered::Kept
    }

    /// Records that one document has gone, and forgets the record once the document has ended.
    ///
    /// The record exists to catch the pieces of a dropped document that have not arrived yet. Its
    /// last piece is where that duty ends, so seeing that piece -- queued or rejected -- is what
    /// releases it. Without a release the record would outlive its binding, and an identifier used
    /// again would find its first documents refused by a loss that belonged to somebody else.
    fn gave_up_on(&mut self, subject: Subject, document: u64, last: bool) {
        if last {
            // Its last piece. Whatever this queue was watching for has now been accounted for.
            if self.gone.remove(&(subject, document)) {
                self.gone_order.retain(|held| *held != (subject, document));
            }
            return;
        }
        if self.gone.insert((subject, document)) {
            self.gone_order.push_back((subject, document));
            if self.gone_order.len() > MAX_DROPPED_REMEMBERED {
                // Forgetting one would let its remaining pieces be queued afterwards, and a reader
                // given the end of a document without its beginning is the one thing this record
                // exists to prevent. A connection that has this many unfinished dropped documents
                // is one whose presentation is already beyond saving, so it ends instead.
                self.closed = true;
                self.overflowed = true;
            }
        }
    }

    /// Returns true when this notice is a piece of a document this queue has already dropped.
    fn already_dropped(&self, origin: Option<Origin>, notice: &Notice) -> bool {
        let Notice::Document {
            binding_id,
            document,
            ..
        } = notice
        else {
            return false;
        };
        self.gone
            .contains(&(Subject::new(*binding_id, origin), *document))
    }

    /// Folds one loss into what its registration has already lost.
    fn absorb(&mut self, subject: Subject, loss: Loss) -> Offered {
        let dropped_document = loss.documents > 0;
        let answer = if dropped_document {
            Offered::Dropped
        } else {
            Offered::Kept
        };
        if self.merge(subject, &loss) {
            return answer;
        }
        // A registration this queue has no loss record for yet. The record is one more thing the
        // queue holds, so it is charged like anything else.
        while self.held + NOTICE_OVERHEAD_BYTES > MAX_NOTICE_BYTES && self.evict_oldest_document() {
        }
        // Making room may have created this registration's record, if what it evicted was this
        // registration's document. Merging again is what keeps one registration to one record and
        // one charge.
        if self.merge(subject, &loss) {
            return answer;
        }
        if self.held + NOTICE_OVERHEAD_BYTES > MAX_NOTICE_BYTES {
            self.closed = true;
            self.overflowed = true;
            return Offered::Overflowed;
        }
        self.charge_loss(subject, loss);
        answer
    }

    /// Adds one loss to a record this queue already holds, and says whether it did.
    ///
    /// The record keeps the earliest first event and the latest last event of every loss folded into
    /// it, by the place each was offered at and not by when its loss arrived, so the positions bound
    /// everything the record counts.
    fn merge(&mut self, subject: Subject, loss: &Loss) -> bool {
        let Some(held) = self.lost.get_mut(&subject) else {
            return false;
        };
        held.events = held.events.saturating_add(loss.events);
        held.bytes = held.bytes.saturating_add(loss.bytes);
        held.documents = held.documents.saturating_add(loss.documents);
        held.first = Bound::earlier(held.first.take(), loss.first.clone());
        held.last = Bound::later(held.last.take(), loss.last.clone());
        self.dropped = self.dropped.saturating_add(loss.documents);
        true
    }

    /// Starts one registration's loss record, and charges the queue for holding it.
    fn charge_loss(&mut self, subject: Subject, loss: Loss) {
        self.held += NOTICE_OVERHEAD_BYTES;
        self.dropped = self.dropped.saturating_add(loss.documents);
        self.lost.insert(subject, loss);
        self.lost_order.push_back(subject);
    }

    /// Records that one piece of a document was withheld.
    ///
    /// The document is remembered as dropped until its last piece is seen, and the registration is
    /// remembered as owed a loss of documents for when they are no longer withheld.
    fn withhold_piece(&mut self, subject: Subject, document: u64, last: bool) {
        self.gave_up_on(subject, document, last);
        let lost = self.withheld.entry(subject).or_insert(0);
        if last {
            *lost = lost.saturating_add(1);
        }
    }

    /// Starts or ends withholding documents.
    fn set_withhold(&mut self, withhold: bool) {
        if self.withhold == withhold {
            return;
        }
        self.withhold = withhold;
        if withhold {
            self.purge_documents();
            return;
        }
        // Each registration that had a document withheld has lost at least one, whatever pieces of
        // it this queue saw: the reader may hold the start of one.
        let owed: Vec<(Subject, u64)> = self.withheld.drain().collect();
        for (subject, documents) in owed {
            let _ = self.absorb(
                subject,
                Loss {
                    documents: documents.max(1),
                    ..Loss::default()
                },
            );
        }
    }

    /// Removes every document that is waiting, and remembers each as withheld.
    fn purge_documents(&mut self) {
        let mut freed = 0;
        let mut pieces: Vec<(Subject, u64, bool)> = Vec::new();
        self.waiting.retain(|entry| match &entry.notice {
            Notice::Document {
                binding_id,
                document,
                last,
                ..
            } => {
                freed += entry.bytes();
                pieces.push((Subject::new(*binding_id, entry.origin), *document, *last));
                false
            }
            _ => true,
        });
        self.held = self.held.saturating_sub(freed);
        for (subject, document, last) in pieces {
            self.withhold_piece(subject, document, last);
        }
    }

    /// Drops the oldest document, whole, and says whether it dropped anything.
    ///
    /// Whole, because half a document is worse than none: a reader that received some of a
    /// document's frames and not others could not tell which it was missing, and the last frame
    /// surviving would tell it the document was complete. Every frame of the oldest one goes
    /// together, and the loss is counted once.
    fn evict_oldest_document(&mut self) -> bool {
        let Some((subject, document)) = self.waiting.iter().find_map(|entry| match &entry.notice {
            Notice::Document { document, .. } => Some((entry.subject(), *document)),
            _ => None,
        }) else {
            return false;
        };
        let mut freed = 0;
        let mut ended = false;
        self.waiting.retain(|entry| {
            let theirs = matches!(
                &entry.notice,
                Notice::Document {
                    document: number,
                    ..
                } if entry.subject() == subject && *number == document
            );
            if theirs {
                freed += entry.bytes();
                if matches!(entry.notice, Notice::Document { last: true, .. }) {
                    ended = true;
                }
            }
            !theirs
        });
        self.held = self.held.saturating_sub(freed);
        // Remembered, so the pieces of this document that have not arrived yet are dropped with
        // the ones that had -- unless the piece that ended it was among the ones removed, in which
        // case there is nothing more of it to come and nothing to remember.
        self.gave_up_on(subject, document, ended);
        // Counted here rather than through `absorb`, which would try to make room again while it
        // is making room.
        let one = Loss {
            documents: 1,
            ..Loss::default()
        };
        if !self.merge(subject, &one) {
            self.charge_loss(subject, one);
        }
        true
    }

    /// Takes the next notice: a loss first, because a reader has to know before it reads on.
    ///
    /// A reader of the fourth protocol, which says so by `four`, is also given what an instance has
    /// consumed, and it is given it after every notice that was queued before the report was made
    /// and before every notice queued since. The third protocol has no such report, and a reader of
    /// it is given none.
    fn take(&mut self, four: bool) -> Option<Delivery> {
        if let Some(subject) = self.lost_order.pop_front()
            && let Some(loss) = self.lost.remove(&subject)
        {
            self.held = self.held.saturating_sub(NOTICE_OVERHEAD_BYTES);
            return Some(Delivery::Notice(Delivered {
                origin: subject.origin,
                notice: Notice::Gap {
                    binding_id: subject.binding_id,
                    events: loss.events,
                    bytes: loss.bytes,
                    documents: loss.documents,
                },
                beyond: Beyond {
                    first: loss.first,
                    last: loss.last,
                    ..Beyond::default()
                },
            }));
        }
        if four
            && let Some(due) = self.owed.front()
            && self
                .waiting
                .front()
                .is_none_or(|entry| entry.sequence > due.after)
            && let Some(Owed {
                subject, report, ..
            }) = self.owed.pop_front()
        {
            self.held = self.held.saturating_sub(NOTICE_OVERHEAD_BYTES);
            return Some(Delivery::Consumed(ConsumedDelivered {
                origin: subject.origin,
                report,
            }));
        }
        let entry = self.waiting.pop_front()?;
        self.held = self.held.saturating_sub(entry.bytes());
        Some(Delivery::Notice(Delivered {
            origin: entry.origin,
            notice: entry.notice,
            beyond: entry.beyond,
        }))
    }

    /// Records what one registration's instance has consumed, replacing the report it has not been
    /// told yet, and says what became of it.
    ///
    /// The report waits behind every notice queued so far, and a newer report moves to the back, so
    /// a reader is never told what an instance consumed before it is told what that pass lost or
    /// faulted on. It costs the queue what a loss record does and is never dropped for want of room:
    /// one that would not fit once every document is gone ends the connection, as a loss does.
    fn report_consumed(&mut self, origin: Option<Origin>, report: ConsumedReport) -> Offered {
        let subject = Subject::new(report.binding_id, origin);
        let replaced = self
            .owed
            .iter()
            .position(|owed| owed.subject == subject)
            .and_then(|place| self.owed.remove(place))
            .is_some();
        if !replaced {
            while self.held + NOTICE_OVERHEAD_BYTES > MAX_NOTICE_BYTES
                && self.evict_oldest_document()
            {}
            if self.held + NOTICE_OVERHEAD_BYTES > MAX_NOTICE_BYTES {
                self.closed = true;
                self.overflowed = true;
                return Offered::Overflowed;
            }
            self.held += NOTICE_OVERHEAD_BYTES;
        }
        self.owed.push_back(Owed {
            subject,
            after: self.next_sequence,
            report,
        });
        Offered::Kept
    }

    /// Removes everything held for the registrations `doomed` names, and what holding it cost.
    fn remove(&mut self, doomed: impl Fn(&Subject) -> bool) {
        let mut freed = 0;
        self.waiting.retain(|entry| {
            let theirs = doomed(&entry.subject());
            if theirs {
                freed += entry.bytes();
            }
            !theirs
        });
        let reports = self.owed.len();
        self.owed.retain(|owed| !doomed(&owed.subject));
        freed += NOTICE_OVERHEAD_BYTES * (reports - self.owed.len()) as u64;
        let losses = self.lost.len();
        self.lost.retain(|subject, _loss| !doomed(subject));
        freed += NOTICE_OVERHEAD_BYTES * (losses - self.lost.len()) as u64;
        self.lost_order.retain(|subject| !doomed(subject));
        self.gone.retain(|(subject, _document)| !doomed(subject));
        self.gone_order
            .retain(|(subject, _document)| !doomed(subject));
        self.withheld.retain(|subject, _lost| !doomed(subject));
        self.held = self.held.saturating_sub(freed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn document(binding_id: Uuid, bytes: usize) -> Notice {
        Notice::Document {
            binding_id,
            call: "observe".to_owned(),
            document: 1,
            last: true,
            nodes: vec![WireNode {
                node_id: "n0".to_owned(),
                node_revision: 1,
                body_json: "x".repeat(bytes),
            }],
        }
    }

    fn binding(byte: u8) -> Uuid {
        Uuid::from_bytes([byte; 16])
    }

    #[test]
    fn a_reader_that_keeps_up_gets_what_was_sent() {
        let (sink, mut stream) = channel();
        assert_eq!(sink.send(document(binding(1), 16)), Offered::Kept);
        assert!(matches!(stream.try_recv(), Some(Notice::Document { .. })));
        assert_eq!(stream.held_bytes(), 0);
        assert!(stream.try_recv().is_none());
    }

    #[test]
    fn a_reader_that_stops_reading_costs_a_bounded_amount_of_memory() {
        let (sink, mut stream) = channel();
        // Far more than the queue holds, from a component that keeps drawing.
        for _ in 0..64 {
            sink.send(document(binding(1), 256 * 1024));
        }
        assert!(
            stream.held_bytes() <= MAX_NOTICE_BYTES,
            "the queue held {} bytes",
            stream.held_bytes()
        );
        assert!(stream.dropped_documents() > 0);
        assert!(!stream.overflowed());

        // And the first thing the reader is told is that it missed documents, so it expects a
        // fresh one rather than a continuation.
        let first = stream.try_recv().expect("a notice");
        assert!(
            matches!(first, Notice::Gap { documents, .. } if documents > 0),
            "the reader was told {first:?}"
        );
    }

    #[test]
    fn gaps_coalesce_rather_than_accumulate() {
        let (sink, mut stream) = channel();
        for _ in 0..100_000 {
            sink.send(Notice::Gap {
                binding_id: binding(1),
                events: 1,
                bytes: 16,
                documents: 0,
            });
        }
        // One record, whatever the number of gaps: a reader that has stopped reading cannot be
        // given a backlog of them.
        assert!(stream.held_bytes() <= NOTICE_OVERHEAD_BYTES);
        let Some(Notice::Gap { events, bytes, .. }) = stream.try_recv() else {
            panic!("the losses were not reported");
        };
        assert_eq!(events, 100_000);
        assert_eq!(bytes, 1_600_000);
        assert!(stream.try_recv().is_none());
    }

    #[test]
    fn a_fault_is_never_dropped_to_make_room() {
        let (sink, mut stream) = channel();
        for _ in 0..64 {
            sink.send(document(binding(1), 256 * 1024));
        }
        assert_eq!(
            sink.send(Notice::Fault {
                binding_id: binding(1),
                call: "observe".to_owned(),
                detail: "the component trapped".to_owned(),
                faults_in_window: 1,
            }),
            Offered::Kept
        );
        assert_eq!(
            sink.send(Notice::Disabled {
                binding_id: binding(1),
                reason: "three faults in a minute".to_owned(),
            }),
            Offered::Kept
        );

        let mut faults = 0;
        let mut disabled = 0;
        while let Some(notice) = stream.try_recv() {
            match notice {
                Notice::Fault { .. } => faults += 1,
                Notice::Disabled { .. } => disabled += 1,
                Notice::Document { .. } | Notice::Gap { .. } => {}
            }
        }
        assert_eq!(faults, 1);
        assert_eq!(disabled, 1);
    }

    #[test]
    fn a_queue_that_cannot_hold_what_must_arrive_ends_the_connection() {
        let (sink, stream) = channel();
        // Faults alone, with nothing droppable to make room with. The queue says what it cannot do
        // rather than growing past its bound.
        let mut overflowed = false;
        for index in 0..200_000 {
            let offered = sink.send(Notice::Fault {
                binding_id: binding(1),
                call: "observe".to_owned(),
                detail: format!("fault {index} {}", "x".repeat(1024)),
                faults_in_window: 1,
            });
            if offered == Offered::Overflowed {
                overflowed = true;
                break;
            }
        }
        assert!(overflowed, "the queue grew past its bound");
        assert!(stream.overflowed());
        assert!(stream.is_closed());
        assert!(
            stream.held_bytes() <= MAX_NOTICE_BYTES,
            "the queue held {} bytes",
            stream.held_bytes()
        );
    }

    #[test]
    fn a_document_is_dropped_whole_or_not_at_all() {
        let (sink, mut stream) = channel();
        // One document in three pieces, then enough others to make room be needed. Half a document
        // would be worse than none: a reader that received the last piece would be told the
        // document was complete when it was not.
        let big = 512 * 1024;
        for piece in 0..3 {
            sink.send(Notice::Document {
                binding_id: binding(1),
                call: "snapshot".to_owned(),
                document: 1,
                last: piece == 2,
                nodes: vec![WireNode {
                    node_id: format!("n{piece}"),
                    node_revision: 1,
                    body_json: "x".repeat(big),
                }],
            });
        }
        for number in 2..12 {
            sink.send(Notice::Document {
                binding_id: binding(1),
                call: "observe".to_owned(),
                document: number,
                last: true,
                nodes: vec![WireNode {
                    node_id: "n0".to_owned(),
                    node_revision: 1,
                    body_json: "y".repeat(big),
                }],
            });
        }

        let mut pieces: std::collections::BTreeMap<u64, usize> = std::collections::BTreeMap::new();
        let mut lost = 0;
        while let Some(notice) = stream.try_recv() {
            match notice {
                Notice::Document { document, .. } => *pieces.entry(document).or_insert(0) += 1,
                Notice::Gap { documents, .. } => lost += documents,
                Notice::Fault { .. } | Notice::Disabled { .. } => {}
            }
        }
        assert!(lost > 0, "nothing was dropped, so nothing is under test");
        assert!(
            !pieces.contains_key(&1) || pieces[&1] == 3,
            "the three-piece document survived in pieces: {pieces:?}"
        );
    }

    #[test]
    fn a_piece_of_a_dropped_document_is_dropped_with_it() {
        let (sink, mut stream) = channel();
        let big = 512 * 1024;
        // The first piece of a document, then enough other documents to make room be needed, then
        // the last piece of the first one. A reader that received that last piece and not the first
        // would be told a document was complete when it never had its beginning.
        let piece = |number: u64, last: bool, index: usize| Notice::Document {
            binding_id: binding(1),
            call: "snapshot".to_owned(),
            document: number,
            last,
            nodes: vec![WireNode {
                node_id: format!("n{index}"),
                node_revision: 1,
                body_json: "x".repeat(big),
            }],
        };
        sink.send(piece(1, false, 0));
        for number in 2..12 {
            sink.send(piece(number, true, 0));
        }
        assert_eq!(sink.send(piece(1, true, 1)), Offered::Dropped);

        let mut first = 0;
        while let Some(notice) = stream.try_recv() {
            if let Notice::Document { document: 1, .. } = notice {
                first += 1;
            }
        }
        assert_eq!(first, 0, "a piece of the dropped document was delivered");
    }

    #[test]
    fn a_piece_that_makes_room_by_dropping_its_own_document_goes_with_it() {
        let (sink, mut stream) = channel();
        let big = 512 * 1024;
        let piece = |number: u64, last: bool, index: usize| Notice::Document {
            binding_id: binding(1),
            call: "snapshot".to_owned(),
            document: number,
            last,
            nodes: vec![WireNode {
                node_id: format!("n{index}"),
                node_revision: 1,
                body_json: "x".repeat(big),
            }],
        };
        // Fill the queue with one document's pieces until the next piece has to evict one of them
        // -- its own document's. The piece that forced that eviction must go with the document it
        // was part of, not be admitted after it.
        let mut admitted = 0;
        let mut dropped = false;
        for index in 0..16 {
            match sink.send(piece(1, index == 15, index)) {
                Offered::Kept => admitted += 1,
                Offered::Dropped => dropped = true,
                other => panic!("the queue answered {other:?}"),
            }
        }
        assert!(dropped, "nothing was dropped, so nothing is under test");

        let mut delivered = 0;
        while let Some(notice) = stream.try_recv() {
            if let Notice::Document { document: 1, .. } = notice {
                delivered += 1;
            }
        }
        assert_eq!(
            delivered, 0,
            "{delivered} of the {admitted} admitted pieces of a dropped document were delivered"
        );
    }

    #[test]
    fn a_document_nothing_dropped_is_delivered_whatever_went_before_it() {
        let (sink, mut stream) = channel();
        let big = 512 * 1024;
        let piece = |number: u64| Notice::Document {
            binding_id: binding(1),
            call: "observe".to_owned(),
            document: number,
            last: true,
            nodes: vec![WireNode {
                node_id: "n0".to_owned(),
                node_revision: 1,
                body_json: "x".repeat(big),
            }],
        };
        for number in 1..12 {
            sink.send(piece(number));
        }
        // What was dropped was other documents. This one is not one of them, so it is delivered:
        // the record is of documents rather than of bindings, and a binding that lost one is not a
        // binding whose later drawings are refused.
        let newest = 99;
        assert_eq!(sink.send(piece(newest)), Offered::Kept);
        let mut seen = false;
        while let Some(notice) = stream.try_recv() {
            if let Notice::Document { document, .. } = notice
                && document == newest
            {
                seen = true;
            }
        }
        assert!(seen, "the newest document was refused by an older loss");
    }

    #[test]
    fn a_gap_that_arrives_while_room_is_made_is_counted_once() {
        let (sink, mut stream) = channel();
        // Fill the queue, then offer that binding a gap. Making room creates the binding's loss
        // record; the gap has to find that record rather than replace it.
        for number in 0..16 {
            sink.send(Notice::Document {
                binding_id: binding(1),
                call: "observe".to_owned(),
                document: number,
                last: true,
                nodes: vec![WireNode {
                    node_id: "n0".to_owned(),
                    node_revision: 1,
                    body_json: "x".repeat(512 * 1024),
                }],
            });
        }
        sink.send(Notice::Gap {
            binding_id: binding(1),
            events: 7,
            bytes: 99,
            documents: 0,
        });

        let mut gaps = 0;
        let mut events = 0;
        let mut documents = 0;
        while let Some(notice) = stream.try_recv() {
            if let Notice::Gap {
                events: lost,
                documents: drawn,
                ..
            } = notice
            {
                gaps += 1;
                events += lost;
                documents += drawn;
            }
        }
        assert_eq!(gaps, 1, "one binding's losses became {gaps} gaps");
        assert_eq!(events, 7, "the observations the gap named were lost");
        assert!(
            documents > 0,
            "the documents that made room were not counted"
        );
        assert_eq!(
            stream.held_bytes(),
            0,
            "the queue kept a charge for nothing"
        );
    }

    #[test]
    fn a_loss_is_reported_against_the_binding_it_belonged_to() {
        let (sink, mut stream) = channel();
        for _ in 0..32 {
            sink.send(document(binding(1), 256 * 1024));
        }
        for _ in 0..32 {
            sink.send(document(binding(2), 256 * 1024));
        }
        let mut lost = Vec::new();
        while let Some(notice) = stream.try_recv() {
            if let Notice::Gap {
                binding_id,
                documents,
                ..
            } = notice
            {
                lost.push((binding_id, documents));
            }
        }
        assert!(lost.iter().any(|(id, _)| *id == binding(1)));
        assert!(lost.iter().all(|(_, documents)| *documents > 0));
    }

    #[tokio::test]
    async fn a_closed_queue_stops_a_reader_waiting_on_it() {
        let (sink, mut stream) = channel();
        sink.close();
        assert!(stream.recv().await.is_none());
        // And a sink whose reader is gone says so, which is what stops a forwarder.
        let (sink, stream) = channel();
        drop(stream);
        assert_eq!(sink.send(document(binding(1), 8)), Offered::Closed);
        assert!(sink.is_closed());
    }

    #[tokio::test]
    async fn a_reader_waiting_is_woken_by_what_arrives() {
        let (sink, mut stream) = channel();
        let sending = tokio::spawn(async move {
            tokio::time::sleep(core::time::Duration::from_millis(20)).await;
            sink.send(document(binding(3), 8));
        });
        let notice = tokio::time::timeout(core::time::Duration::from_secs(5), stream.recv())
            .await
            .expect("the reader was woken")
            .expect("a notice");
        assert_eq!(notice.binding_id(), binding(3));
        sending.await.expect("the sender finished");
    }

    #[tokio::test]
    async fn a_notice_that_arrives_before_the_reader_waits_still_wakes_it() {
        // The order that loses a wake-up if the queue only wakes whoever is already waiting: the
        // reader looks, finds nothing, and something arrives before it settles down to wait.
        let (sink, mut stream) = channel();
        assert!(stream.try_recv().is_none());
        sink.send(document(binding(4), 8));
        let notice = tokio::time::timeout(core::time::Duration::from_secs(5), stream.recv())
            .await
            .expect("the reader was not left waiting")
            .expect("a notice");
        assert_eq!(notice.binding_id(), binding(4));

        // And a queue closed the same way ends a reader rather than leaving it waiting.
        sink.close();
        assert!(
            tokio::time::timeout(core::time::Duration::from_secs(5), stream.recv())
                .await
                .expect("the reader was not left waiting")
                .is_none()
        );
    }

    fn piece(binding_id: Uuid, document: u64, last: bool) -> Notice {
        Notice::Document {
            binding_id,
            call: "snapshot".to_owned(),
            document,
            last,
            nodes: vec![WireNode {
                node_id: "n0".to_owned(),
                node_revision: 1,
                body_json: "x".repeat(32),
            }],
        }
    }

    #[test]
    fn documents_that_are_withheld_are_not_held_and_the_reader_is_told_when_they_are_not_withheld_any_more()
     {
        let (sink, mut stream) = channel();
        // Two documents waiting, one of them whole and one with a piece still to come.
        sink.send(piece(binding(1), 1, false));
        sink.send(piece(binding(2), 1, true));
        assert_ne!(stream.held_bytes(), 0);

        sink.withhold_documents(true);
        assert!(sink.documents_withheld());
        assert_eq!(
            stream.held_bytes(),
            0,
            "the queue went on holding what it will not send"
        );
        // What arrives while documents are withheld is neither queued nor lost for want of room,
        // and a fault is still told.
        assert_eq!(sink.send(piece(binding(1), 1, true)), Offered::Withheld);
        assert_eq!(sink.send(piece(binding(1), 2, true)), Offered::Withheld);
        assert_eq!(sink.send(piece(binding(1), 3, false)), Offered::Withheld);
        assert_eq!(
            sink.send(Notice::Fault {
                binding_id: binding(1),
                call: "decode-request".to_owned(),
                detail: "trapped".to_owned(),
                faults_in_window: 1,
            }),
            Offered::Kept
        );
        assert!(matches!(stream.try_recv(), Some(Notice::Fault { .. })));
        assert!(stream.try_recv().is_none());
        assert_eq!(stream.dropped_documents(), 0);

        // Documents are not withheld any more: each binding that had one withheld is told, once,
        // that documents were lost, and a fresh one is queued.
        sink.withhold_documents(false);
        let mut told = Vec::new();
        while let Some(notice) = stream.try_recv() {
            let Notice::Gap {
                binding_id,
                documents,
                ..
            } = notice
            else {
                panic!("{notice:?} was queued for documents that were withheld");
            };
            told.push((binding_id, documents));
        }
        told.sort();
        assert_eq!(told, [(binding(1), 2), (binding(2), 1)]);

        // The last piece of the document that was part withheld arrives now. A reader that was
        // given no start of it is not given its end.
        assert_eq!(sink.send(piece(binding(1), 3, true)), Offered::Dropped);
        assert!(stream.try_recv().is_none());
        assert_eq!(sink.send(piece(binding(1), 4, true)), Offered::Kept);
        assert!(matches!(
            stream.try_recv(),
            Some(Notice::Document { document: 4, .. })
        ));
    }

    fn gap(binding_id: Uuid, events: u32) -> Notice {
        Notice::Gap {
            binding_id,
            events,
            bytes: 0,
            documents: 0,
        }
    }

    #[test]
    fn what_a_registration_put_in_the_queue_goes_when_it_is_retracted_and_nothing_else_does() {
        let (sink, mut stream) = channel();
        let (first, second) = (Origin::new(1), Origin::new(2));
        // One binding, registered twice, and another binding that is not part of it.
        sink.send_from(first, document(binding(1), 16));
        sink.send_from(first, gap(binding(1), 3));
        sink.send_from(first, piece(binding(1), 7, false));
        sink.send_from(second, document(binding(1), 16));
        sink.send_from(first, document(binding(2), 16));
        sink.send(document(binding(1), 16));
        let others = notice_bytes(&document(binding(1), 16)) * 2;

        sink.retract(first);
        assert_eq!(
            stream.held_bytes(),
            others,
            "the queue went on holding what the retracted registration put in it"
        );
        let mut delivered = Vec::new();
        while let Some(next) = stream.try_recv_delivered() {
            delivered.push(next.origin);
        }
        assert_eq!(delivered, [Some(second), None]);
    }

    #[test]
    fn two_registrations_of_one_binding_do_not_share_a_loss() {
        let (sink, mut stream) = channel();
        let (first, second) = (Origin::new(1), Origin::new(2));
        sink.send_from(first, gap(binding(1), 3));
        sink.send_from(second, gap(binding(1), 5));
        sink.send_from(first, gap(binding(1), 1));
        let mut told = Vec::new();
        while let Some(Delivered { origin, notice, .. }) = stream.try_recv_delivered() {
            let Notice::Gap { events, .. } = notice else {
                panic!("{notice:?} was queued for a loss");
            };
            told.push((origin, events));
        }
        assert_eq!(told, [(Some(first), 4), (Some(second), 5)]);
    }

    #[test]
    fn a_document_is_remembered_as_dropped_for_the_registration_that_lost_it() {
        let (sink, mut stream) = channel();
        let (first, second) = (Origin::new(1), Origin::new(2));
        sink.withhold_documents(true);
        assert_eq!(
            sink.send_from(first, piece(binding(1), 1, false)),
            Offered::Withheld
        );
        sink.withhold_documents(false);
        // The registration after it draws its own first document, numbered from one again.
        assert_eq!(
            sink.send_from(second, piece(binding(1), 1, true)),
            Offered::Kept
        );
        let delivered: Vec<_> = std::iter::from_fn(|| stream.try_recv_delivered()).collect();
        assert!(
            delivered.iter().any(|next| next.origin == Some(second)
                && matches!(next.notice, Notice::Document { document: 1, .. })),
            "the second registration's first document was dropped for the first one's loss"
        );
    }

    #[test]
    fn a_client_forgets_everything_its_queue_holds_for_a_binding() {
        let (sink, mut stream) = channel();
        sink.send(document(binding(1), 16));
        sink.send(gap(binding(1), 2));
        sink.send(document(binding(2), 16));
        sink.forget(binding(1));
        assert_eq!(stream.held_bytes(), notice_bytes(&document(binding(2), 16)));
        assert!(matches!(
            stream.try_recv(),
            Some(Notice::Document { binding_id, .. }) if binding_id == binding(2)
        ));
        assert!(stream.try_recv().is_none());
    }

    fn handle(number: u32) -> SourceEventHandle {
        SourceEventHandle::new(format!("se-{number}")).expect("a handle")
    }

    fn fault(binding_id: Uuid) -> Notice {
        Notice::Fault {
            binding_id,
            call: "observe".to_owned(),
            detail: "trap".to_owned(),
            faults_in_window: 1,
        }
    }

    fn report(binding_id: Uuid, native: u32) -> ConsumedReport {
        ConsumedReport {
            binding_id,
            generation: 0,
            clean: true,
            native: Some(handle(native)),
            terminal: None,
            restores: 0,
        }
    }

    fn placed(number: u32) -> Bound {
        Bound {
            handle: handle(number),
            place: u64::from(number),
        }
    }

    fn four(stream: &mut NoticeStream) -> Vec<Delivery> {
        std::iter::from_fn(|| stream.try_recv_four()).collect()
    }

    #[test]
    fn kr_req_24_24_a_gap_names_the_first_and_last_event_of_every_loss_it_folds() {
        let (sink, mut stream) = channel();
        let origin = Origin::new(1);
        let lost = |first: u32, last: u32| Beyond {
            first: Some(placed(first)),
            last: Some(placed(last)),
            ..Beyond::default()
        };
        sink.send_from_with(origin, gap(binding(1), 2), lost(3, 4));
        sink.send_from_with(origin, gap(binding(1), 3), lost(7, 9));
        // A loss of documents only names no event, and does not take the positions away.
        sink.send_from_with(
            origin,
            Notice::Gap {
                binding_id: binding(1),
                events: 0,
                bytes: 0,
                documents: 1,
            },
            Beyond::default(),
        );
        let taken = four(&mut stream);
        assert_eq!(taken.len(), 1, "three losses are one record");
        let Some(Delivery::Notice(delivered)) = taken.first() else {
            panic!("a gap was expected");
        };
        assert!(matches!(
            delivered.notice,
            Notice::Gap {
                events: 5,
                documents: 1,
                ..
            }
        ));
        assert_eq!(delivered.beyond.first, Some(placed(3)), "the oldest first");
        assert_eq!(delivered.beyond.last, Some(placed(9)), "the newest last");
    }

    /// The order the losses arrive in is not the order their events were offered in.
    #[test]
    fn kr_req_24_24_a_gap_keeps_the_earliest_and_the_latest_event_whatever_order_the_losses_came_in()
     {
        let (sink, mut stream) = channel();
        let origin = Origin::new(1);
        let lost = |first: u32, last: u32| Beyond {
            first: Some(placed(first)),
            last: Some(placed(last)),
            ..Beyond::default()
        };
        // The later observation was evicted and reported first, and the earlier request trapped
        // after it.
        sink.send_from_with(origin, gap(binding(1), 1), lost(9, 9));
        sink.send_from_with(origin, gap(binding(1), 1), lost(3, 3));
        let taken = four(&mut stream);
        let Some(Delivery::Notice(delivered)) = taken.first() else {
            panic!("a gap was expected");
        };
        assert_eq!(
            (
                delivered.beyond.first.clone(),
                delivered.beyond.last.clone()
            ),
            (Some(placed(3)), Some(placed(9))),
            "the record bounds both losses, the earlier event first"
        );
    }

    #[test]
    fn kr_req_24_24_a_fault_keeps_its_event_and_generation_in_the_order_it_was_queued() {
        let (sink, mut stream) = channel();
        let origin = Origin::new(1);
        sink.send_from(origin, document(binding(1), 8));
        sink.send_from_with(
            origin,
            fault(binding(1)),
            Beyond {
                event: Some(handle(5)),
                generation: 2,
                ..Beyond::default()
            },
        );
        let taken = four(&mut stream);
        let [Delivery::Notice(first), Delivery::Notice(second)] = taken.as_slice() else {
            panic!("a document and a fault were expected, got {taken:?}");
        };
        assert!(matches!(first.notice, Notice::Document { .. }));
        assert!(matches!(second.notice, Notice::Fault { .. }));
        assert_eq!(second.beyond.event, Some(handle(5)));
        assert_eq!(second.beyond.generation, 2);
    }

    #[test]
    fn kr_req_24_24_a_report_follows_what_was_queued_before_it_and_leads_what_was_queued_after() {
        let (sink, mut stream) = channel();
        let origin = Origin::new(1);
        sink.send_from(origin, fault(binding(1)));
        sink.send_consumed_from(origin, report(binding(1), 1));
        sink.send_from(origin, document(binding(1), 8));
        let taken = four(&mut stream);
        let kinds: Vec<&str> = taken
            .iter()
            .map(|next| match next {
                Delivery::Notice(delivered) => match delivered.notice {
                    Notice::Fault { .. } => "fault",
                    Notice::Document { .. } => "document",
                    _ => "other",
                },
                Delivery::Consumed(_) => "report",
            })
            .collect();
        assert_eq!(kinds, ["fault", "report", "document"]);
    }

    #[test]
    fn kr_req_24_24_a_loss_is_told_before_a_report_and_a_report_is_one_for_each_registration() {
        let (sink, mut stream) = channel();
        let origin = Origin::new(1);
        sink.send_from(origin, fault(binding(1)));
        sink.send_consumed_from(origin, report(binding(1), 1));
        sink.send_from_with(origin, gap(binding(1), 1), Beyond::default());
        // A newer report replaces the one waiting and stands behind everything queued since.
        sink.send_from(origin, document(binding(1), 8));
        sink.send_consumed_from(origin, report(binding(1), 2));
        let taken = four(&mut stream);
        assert_eq!(taken.len(), 4, "a gap, a fault, a document and one report");
        assert!(matches!(
            taken[0],
            Delivery::Notice(Delivered {
                notice: Notice::Gap { .. },
                ..
            })
        ));
        let Some(Delivery::Consumed(last)) = taken.last() else {
            panic!("the report is last");
        };
        assert_eq!(last.report.native, Some(handle(2)), "the newer report");
        assert_eq!(stream.held_bytes(), 0, "nothing is left charged");
    }

    #[test]
    fn kr_req_24_24_a_reader_of_the_third_protocol_is_given_no_report_and_a_retraction_takes_it_out()
     {
        let (sink, mut stream) = channel();
        let origin = Origin::new(1);
        let other = Origin::new(2);
        sink.send_consumed_from(origin, report(binding(1), 1));
        sink.send_consumed_from(other, report(binding(1), 2));
        sink.send_from(origin, fault(binding(1)));
        assert!(
            matches!(stream.try_recv(), Some(Notice::Fault { .. })),
            "the third protocol reads the notice"
        );
        assert!(stream.try_recv().is_none(), "and no report");
        sink.retract(origin);
        let taken = four(&mut stream);
        let [Delivery::Consumed(left)] = taken.as_slice() else {
            panic!("only the other registration's report was expected, got {taken:?}");
        };
        assert_eq!(left.origin, Some(other));
        assert_eq!(stream.held_bytes(), 0);
    }

    #[test]
    fn kr_req_24_24_a_producer_that_names_no_registration_gives_a_fault_its_event_and_a_report() {
        let (sink, mut stream) = channel();
        let trapped = Beyond {
            event: Some(handle(7)),
            generation: 2,
            ..Beyond::default()
        };
        assert_eq!(
            sink.send_with(fault(binding(1)), trapped.clone()),
            Offered::Kept
        );
        assert_eq!(sink.send_consumed(report(binding(1), 6)), Offered::Kept);
        let taken = four(&mut stream);
        let [Delivery::Notice(notice), Delivery::Consumed(consumed)] = taken.as_slice() else {
            panic!("a notice and a report were expected, got {taken:?}");
        };
        assert_eq!(notice.origin, None);
        assert_eq!(notice.beyond, trapped);
        assert_eq!(consumed.origin, None);
        assert_eq!(consumed.report, report(binding(1), 6));
    }
}
