//! The replay window: what the worker keeps of what a binding's component was, or would have been,
//! offered, so that a component that started again can be given back the events it had not consumed.
//!
//! The pump records each entry it takes off the lane in the window of every binding that would be
//! offered it, before it asks whether the binding is ready: the component of a binding whose
//! runtime is away is owed the entry all the same. The window keeps the entry, shared with the lane
//! and never copied, and the handle each piece of it goes out under, so that an entry has one name
//! for good however often it is sent. A frame is one piece; a span of terminal output is one piece
//! for each [`PIECE_BYTES`] of it.
//!
//! What the window does not hold is a hole: an entry the lane lost, one the window evicted for room,
//! one too large for its source's budget, and one made in privacy mode, which is never recorded. A
//! hole names the interval of sequence numbers it bounds, which is all the lane's loss knows of
//! where the entries were; entries inside it may have survived. A merge only widens it and adds the
//! counts.
//!
//! # Budgets
//!
//! Each binding keeps up to [`NATIVE_FRAMES`] upstream frames and [`NATIVE_BYTES`] of them, and
//! [`TERMINAL_BYTES`] of terminal output, and each source evicts its own oldest, so that terminal
//! output cannot push an upstream frame out. The windows of all bindings together, and the batches
//! the pump holds in flight, are charged against [`WINDOWS_BYTES`]: when the total is over, terminal
//! output goes first, the oldest across bindings, then upstream frames, the oldest, with a request
//! the upstream waits on last, since the broker's records can rebuild it. An in-flight batch is
//! never evicted: its bytes are held by the pump whatever the window keeps.
//!
//! An entry is charged its payload, [`EVENT_ENVELOPE_BYTES`] and [`HANDLE_BYTES`] for each handle;
//! the holes and the cursors of a binding are charged a fixed [`FIXED_BYTES`].

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use kr_protocol::ids::{BrokerBindingId, SourceEventHandle};

use super::observation::{Entry, PIECE_BYTES, Source, Tally};
use crate::plugin_observation::EVENT_ENVELOPE_BYTES;

/// The most upstream frames one binding's window keeps: the broker's own bound on the frames it
/// retains.
pub const NATIVE_FRAMES: usize = super::MAX_RETAINED_FRAMES;

/// The most bytes of upstream frames one binding's window is charged for.
pub const NATIVE_BYTES: u64 = super::MAX_RETAINED_FRAME_BYTES as u64;

/// The most bytes of terminal output one binding's window is charged for: the runtime queue's own
/// bound.
pub const TERMINAL_BYTES: u64 = kr_plugin_sdk::limits::OBSERVATION_QUEUE_BYTES;

/// The most the windows of every binding, and the batches in flight, are charged for together.
pub const WINDOWS_BYTES: u64 = 8 * 1024 * 1024;

/// What one handle is charged.
pub const HANDLE_BYTES: u64 = 64;

/// What a binding's holes and cursors are charged, however many there are.
pub const FIXED_BYTES: u64 = 4 * 1024;

/// The most holes a binding keeps. Past it the two oldest of one source are merged.
pub const MAX_HOLES: usize = 64;

/// Which of the two sources an entry came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Stream {
    /// An upstream frame.
    Native,
    /// A span of terminal output.
    Terminal,
}

impl Stream {
    const fn budget(self) -> u64 {
        match self {
            Self::Native => NATIVE_BYTES,
            Self::Terminal => TERMINAL_BYTES,
        }
    }
}

/// What a binding's window does not hold of one source: entries that were lost, evicted, too large
/// or made in privacy mode, bounded by the sequence numbers of the first and the last.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hole {
    /// The source.
    pub stream: Stream,
    /// The lowest sequence number the hole bounds.
    pub first_seq: u64,
    /// The highest sequence number the hole bounds.
    pub last_seq: u64,
    /// How many entries it counts.
    pub events: u64,
    /// The payload bytes of those entries.
    pub bytes: u64,
    /// Whether it was made by merging holes: the count is then the sum of what was counted, and the
    /// interval bounds entries that may have survived.
    pub merged: bool,
}

impl Hole {
    /// Returns the hole one lane loss of `stream` makes. The lane counts payload and its own
    /// overhead in a loss; the hole counts the payload.
    #[must_use]
    pub fn of_loss(stream: Stream, loss: Tally) -> Self {
        Self {
            stream,
            first_seq: loss.first_seq.unwrap_or(0),
            last_seq: loss.last_seq.unwrap_or(u64::MAX),
            events: loss.events,
            bytes: loss.bytes.saturating_sub(
                loss.events
                    .saturating_mul(super::observation::ENTRY_OVERHEAD_BYTES),
            ),
            merged: false,
        }
    }

    fn of_entry(kept: &Kept) -> Self {
        Self {
            stream: kept.stream(),
            first_seq: kept.entry.seq(),
            last_seq: kept.entry.seq(),
            events: 1,
            bytes: kept.payload(),
            merged: false,
        }
    }

    fn widen(&mut self, other: Self) {
        self.first_seq = self.first_seq.min(other.first_seq);
        self.last_seq = self.last_seq.max(other.last_seq);
        self.events = self.events.saturating_add(other.events);
        self.bytes = self.bytes.saturating_add(other.bytes);
        self.merged = true;
    }
}

/// One entry the window holds, and the handle each piece of it goes out under.
#[derive(Clone, Debug)]
pub struct Kept {
    /// The entry, sharing its payload with the lane's.
    pub entry: Entry,
    /// The handle of each piece, in order.
    pub handles: Vec<SourceEventHandle>,
    charge: u64,
}

impl Kept {
    fn new(entry: &Entry, handles: Vec<SourceEventHandle>) -> Self {
        let payload = payload_of(entry);
        let charge = payload
            .saturating_add(EVENT_ENVELOPE_BYTES)
            .saturating_add(HANDLE_BYTES.saturating_mul(handles.len() as u64));
        Self {
            entry: entry.clone(),
            handles,
            charge,
        }
    }

    /// The source it came from.
    #[must_use]
    pub fn stream(&self) -> Stream {
        stream_of(&self.entry)
    }

    /// Its payload bytes.
    #[must_use]
    pub fn payload(&self) -> u64 {
        payload_of(&self.entry)
    }

    /// What it is charged against its source's budget and the windows'.
    #[must_use]
    pub const fn charge(&self) -> u64 {
        self.charge
    }
}

fn stream_of(entry: &Entry) -> Stream {
    match &entry.source {
        Source::Native(_) => Stream::Native,
        Source::Terminal(_) => Stream::Terminal,
    }
}

fn payload_of(entry: &Entry) -> u64 {
    match &entry.source {
        Source::Native(frame) => frame.bytes.len() as u64,
        Source::Terminal(bytes) => bytes.len() as u64,
    }
}

/// Gives each piece of `entry` the handle it is offered under: the handle the broker retained a
/// request under where there is one, and a fresh handle for everything else. Returns nothing where
/// a handle cannot be made.
#[must_use]
pub fn mint(
    entry: &Entry,
    fresh: impl Fn() -> Option<SourceEventHandle>,
) -> Option<Vec<SourceEventHandle>> {
    match &entry.source {
        Source::Native(frame) => frame
            .handle
            .clone()
            .or_else(&fresh)
            .map(|handle| vec![handle]),
        Source::Terminal(bytes) => (0..bytes.len().div_ceil(PIECE_BYTES))
            .map(|_| fresh())
            .collect(),
    }
}

/// What one binding's window holds.
#[derive(Debug, Default)]
pub struct Window {
    kept: VecDeque<Kept>,
    holes: Vec<Hole>,
    native_bytes: u64,
    terminal_bytes: u64,
    native_frames: usize,
}

impl Window {
    /// What this window is charged: its entries, and the fixed charge for its holes and cursors.
    #[must_use]
    pub const fn charged(&self) -> u64 {
        self.native_bytes
            .saturating_add(self.terminal_bytes)
            .saturating_add(FIXED_BYTES)
    }

    /// Returns the entries held, oldest first.
    pub fn kept(&self) -> impl Iterator<Item = &Kept> {
        self.kept.iter()
    }

    /// Returns the holes, oldest first.
    #[must_use]
    pub fn holes(&self) -> &[Hole] {
        &self.holes
    }

    fn record(&mut self, hole: Hole) {
        let at = self
            .holes
            .partition_point(|held| held.first_seq <= hole.first_seq);
        self.holes.insert(at, hole);
        if self.holes.len() > MAX_HOLES {
            self.merge_oldest_two();
        }
    }

    /// Merges the two oldest holes of one source: holes of two sources are never merged, so a hole
    /// is always judged against the position of the source it is about. The oldest hole's source
    /// goes first, and the other one's where the oldest hole's has only one.
    fn merge_oldest_two(&mut self) {
        let first = self.holes[0].stream;
        let count = |stream| {
            self.holes
                .iter()
                .filter(|hole| hole.stream == stream)
                .count()
        };
        let stream = if count(first) >= 2 {
            first
        } else if first == Stream::Native {
            Stream::Terminal
        } else {
            Stream::Native
        };
        let mut of_stream = self
            .holes
            .iter()
            .enumerate()
            .filter(|(_, hole)| hole.stream == stream)
            .map(|(at, _)| at);
        if let (Some(older), Some(newer)) = (of_stream.next(), of_stream.next()) {
            let newer = self.holes.remove(newer);
            self.holes[older].widen(newer);
        }
    }

    fn insert(&mut self, kept: Kept) {
        match kept.stream() {
            Stream::Native => {
                self.native_bytes = self.native_bytes.saturating_add(kept.charge);
                self.native_frames += 1;
            }
            Stream::Terminal => {
                self.terminal_bytes = self.terminal_bytes.saturating_add(kept.charge);
            }
        }
        self.kept.push_back(kept);
    }

    /// Evicts the oldest entry of `stream`, a request the upstream waits on only where nothing else
    /// of that source is left and `requests` allows it, and records it as a hole.
    fn evict(&mut self, stream: Stream, requests: bool) -> Option<u64> {
        let at = self
            .kept
            .iter()
            .position(|kept| kept.stream() == stream && !kept.entry.is_authoritative())
            .or_else(|| {
                requests
                    .then(|| self.kept.iter().position(|kept| kept.stream() == stream))
                    .flatten()
            })?;
        let kept = self.kept.remove(at)?;
        match stream {
            Stream::Native => {
                self.native_bytes = self.native_bytes.saturating_sub(kept.charge);
                self.native_frames = self.native_frames.saturating_sub(1);
            }
            Stream::Terminal => {
                self.terminal_bytes = self.terminal_bytes.saturating_sub(kept.charge);
            }
        }
        self.record(Hole::of_entry(&kept));
        Some(kept.charge)
    }

    /// Evicts the oldest entries of each source until each is inside its own budget.
    fn fit_sources(&mut self) {
        while (self.native_frames > NATIVE_FRAMES || self.native_bytes > NATIVE_BYTES)
            && self.evict(Stream::Native, true).is_some()
        {}
        while self.terminal_bytes > TERMINAL_BYTES && self.evict(Stream::Terminal, true).is_some() {
        }
    }

    /// The sequence number of the oldest entry of `stream` that `requests` allows to be evicted.
    fn oldest(&self, stream: Stream, requests: bool) -> Option<u64> {
        self.kept
            .iter()
            .find(|kept| kept.stream() == stream && !kept.entry.is_authoritative())
            .or_else(|| {
                requests
                    .then(|| self.kept.iter().find(|kept| kept.stream() == stream))
                    .flatten()
            })
            .map(|kept| kept.entry.seq())
    }
}

/// The windows of every binding, and the batches in flight that are charged beside them.
#[derive(Debug, Default)]
pub struct Windows {
    per: BTreeMap<BrokerBindingId, Window>,
    batch: Arc<AtomicU64>,
}

impl Windows {
    /// The bytes every window is charged, and the batches in flight.
    #[must_use]
    pub fn total(&self) -> u64 {
        self.windows()
            .saturating_add(self.batch.load(Ordering::Acquire))
    }

    /// The bytes every window is charged.
    #[must_use]
    pub fn windows(&self) -> u64 {
        self.per
            .values()
            .map(Window::charged)
            .fold(0, u64::saturating_add)
    }

    /// The bytes of the batches in flight.
    #[must_use]
    pub fn batch_bytes(&self) -> u64 {
        self.batch.load(Ordering::Acquire)
    }

    /// The counter the in-flight batches add to: shared with the guard each batch holds.
    #[must_use]
    pub fn batch_counter(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.batch)
    }

    /// Returns the window of a binding.
    #[must_use]
    pub fn of(&self, binding: BrokerBindingId) -> Option<&Window> {
        self.per.get(&binding)
    }

    /// Records `entry` in the window of `binding`, under `handles`.
    ///
    /// An entry made in privacy mode is not recorded, and an entry larger than its source's budget
    /// is not retained: each is a hole.
    pub fn capture(
        &mut self,
        binding: BrokerBindingId,
        entry: &Entry,
        handles: Vec<SourceEventHandle>,
        recordable: bool,
    ) {
        let kept = Kept::new(entry, handles);
        let window = self.per.entry(binding).or_default();
        if !recordable || kept.charge > kept.stream().budget() {
            window.record(Hole::of_entry(&kept));
            return;
        }
        window.insert(kept);
        window.fit_sources();
        self.fit_total();
    }

    /// Records what the lane lost of `stream` for `binding` as a hole.
    pub fn lose(&mut self, binding: BrokerBindingId, stream: Stream, loss: Tally) {
        self.per
            .entry(binding)
            .or_default()
            .record(Hole::of_loss(stream, loss));
    }

    /// Evicts until the windows and the batches in flight are inside [`WINDOWS_BYTES`]: terminal
    /// output first, the oldest across bindings, then upstream frames, the oldest, with a request
    /// last. A batch is never evicted.
    pub fn fit_total(&mut self) {
        for (stream, requests) in [
            (Stream::Terminal, true),
            (Stream::Native, false),
            (Stream::Native, true),
        ] {
            while self.total() > WINDOWS_BYTES {
                let oldest = self
                    .per
                    .iter()
                    .filter_map(|(binding, window)| {
                        window.oldest(stream, requests).map(|seq| (seq, *binding))
                    })
                    .min();
                let Some((_, binding)) = oldest else {
                    break;
                };
                if let Some(window) = self.per.get_mut(&binding) {
                    window.evict(stream, requests);
                }
            }
        }
    }

    /// Drops the window of a binding.
    pub fn forget(&mut self, binding: BrokerBindingId) {
        self.per.remove(&binding);
    }

    /// Keeps the windows of the bindings in `wanted` and drops the rest.
    pub fn retain(&mut self, wanted: &std::collections::BTreeSet<BrokerBindingId>) {
        self.per.retain(|binding, _| wanted.contains(binding));
    }

    /// Empties every window and returns how many entries and bytes it held.
    pub fn clear(&mut self) -> (u64, u64) {
        let mut records = 0u64;
        let mut bytes = 0u64;
        for window in self.per.values() {
            records = records.saturating_add(window.kept.len() as u64);
            bytes = bytes.saturating_add(
                window
                    .kept
                    .iter()
                    .map(Kept::charge)
                    .fold(0, u64::saturating_add),
            );
        }
        self.per.clear();
        (records, bytes)
    }
}

/// A batch the pump holds in flight, charged beside the windows until it is dropped.
///
/// The payloads of a batch are shared with the window's entries, and evicting the window's own
/// references does not free them while the pump holds the batch, so the batch is charged in full.
#[derive(Debug)]
pub struct Batch {
    counter: Arc<AtomicU64>,
    bytes: u64,
}

impl Batch {
    pub(super) fn new(counter: Arc<AtomicU64>, bytes: u64) -> Self {
        counter.fetch_add(bytes, Ordering::AcqRel);
        Self { counter, bytes }
    }

    /// What the batch is charged.
    #[must_use]
    pub const fn bytes(&self) -> u64 {
        self.bytes
    }
}

impl Drop for Batch {
    fn drop(&mut self) {
        self.counter.fetch_sub(self.bytes, Ordering::AcqRel);
    }
}
