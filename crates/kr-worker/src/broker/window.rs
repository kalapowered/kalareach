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
//! An entry is charged its payload, the pump's `EVENT_ENVELOPE_BYTES` and [`HANDLE_BYTES`] for each handle;
//! the holes and the cursors of a binding are charged a fixed [`FIXED_BYTES`].
//!
//! # State held for a component that starts again
//!
//! A component's own state, taken with what it had consumed of each source, is held beside the
//! window ([`Windows::hold`]), its own [`HELD_BYTES`] apart from the windows' budget. The window
//! keeps an [`Anchor`] for the last event of each source the held state covers, apart from payloads,
//! and deletes the payloads at or below it: a held state that is later dropped for room, or by a
//! privacy change, takes its anchors with it, and the binding then starts from the baseline. A
//! state is restorable ([`Windows::restore_of`]) only while the window holds every entry above its
//! anchors and has no hole above them, source by source: nothing orders one source's events against
//! the other's, so each has a through of its own.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use kr_protocol::ids::{BrokerBindingId, SourceEventHandle};
use kr_protocol::scalars::Digest256;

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

/// The most state the worker holds for all its bindings together, apart from the windows.
pub const HELD_BYTES: u64 = 8 * 1024 * 1024;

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
    const fn index(self) -> usize {
        match self {
            Self::Native => 0,
            Self::Terminal => 1,
        }
    }

    const fn budget(self) -> u64 {
        match self {
            Self::Native => NATIVE_BYTES,
            Self::Terminal => TERMINAL_BYTES,
        }
    }
}

/// Where an event stands: the sequence number of its entry and the piece of it, counted from nought.
/// The two are ordered, and a span's pieces are the ones the entry's handles name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Place {
    /// The sequence number of the entry.
    pub seq: u64,
    /// The piece of it.
    pub piece: usize,
}

/// The last event of one source that a held state covers, apart from the payloads of everything up
/// to it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Anchor {
    /// Where the event stands.
    pub place: Place,
    /// How many pieces its entry has: a through on a piece but the last leaves the rest of the span
    /// to be replayed.
    pub pieces: usize,
    /// The handle the event went out under.
    pub handle: SourceEventHandle,
}

/// What a component had consumed of each source when its state was taken, by the handles the worker
/// gave the events.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cursor {
    /// The last upstream frame consumed, where one was.
    pub native: Option<SourceEventHandle>,
    /// The last piece of terminal output consumed, where one was.
    pub terminal: Option<SourceEventHandle>,
    /// Whether what was consumed is a prefix of what the component was offered.
    pub clean: bool,
}

/// A component's state, held to be restored after the plugin runtime was lost.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Held {
    /// The package digest it was taken under.
    pub package_digest: Digest256,
    /// The source generation of the instance the component was registered in: state is never
    /// restored into another generation.
    pub generation: u64,
    /// The state, as the component returned it.
    pub state: Vec<u8>,
    /// What the component had consumed when it returned it.
    pub cursor: Cursor,
}

/// A held state and the positions it is restored at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Restorable {
    /// The state.
    pub state: Vec<u8>,
    /// The last upstream frame the state covers.
    pub native: Option<SourceEventHandle>,
    /// The last piece of terminal output the state covers.
    pub terminal: Option<SourceEventHandle>,
}

/// Why no held state is restored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoRestore {
    /// None is held: it was never taken, or was dropped for room or by a privacy change.
    NoState,
    /// It was taken under another package or another source generation.
    Changed,
    /// The window lost, or evicted, something above what the state covers.
    Hole,
}

/// One piece of an entry that a replay sends next.
#[derive(Clone, Debug)]
pub struct Piece {
    /// The entry the piece belongs to, sharing its payload with the lane's.
    pub entry: Entry,
    /// The source.
    pub stream: Stream,
    /// Which piece of the entry it is, counted from nought: a frame is one piece.
    pub piece: usize,
    /// The handle the piece went out under at first offer, which a replay uses again.
    pub handle: SourceEventHandle,
}

impl Piece {
    /// The payload bytes of this piece.
    #[must_use]
    pub fn payload_len(&self) -> u64 {
        match &self.entry.source {
            Source::Native(frame) => frame.bytes.len() as u64,
            Source::Terminal(bytes) => (bytes.len() as u64)
                .saturating_sub((self.piece as u64) * PIECE_BYTES as u64)
                .min(PIECE_BYTES as u64),
        }
    }
}

/// How far a replay has got: the last piece of each source it has sent, or where the held state
/// ends where it has sent none of the source.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    /// The last upstream frame sent or covered.
    pub native: Option<Place>,
    /// The last piece of terminal output sent or covered.
    pub terminal: Option<Place>,
}

impl Progress {
    /// The last place of one source.
    #[must_use]
    pub fn of(&self, stream: Stream) -> Option<Place> {
        match stream {
            Stream::Native => self.native,
            Stream::Terminal => self.terminal,
        }
    }

    /// Moves one source's last place.
    pub fn set(&mut self, stream: Stream, place: Place) {
        match stream {
            Stream::Native => self.native = Some(place),
            Stream::Terminal => self.terminal = Some(place),
        }
    }
}

/// What the next step of a replay sends.
#[derive(Clone, Debug)]
pub struct ReplayStep {
    /// The pieces to send, in the order they were produced: by sequence number, and in a span by
    /// piece. One source's order against the other's is the lane's own sequence.
    pub pieces: Vec<Piece>,
    /// Whether nothing is left above what the pieces and the progress cover.
    pub complete: bool,
    // Drop the payload references before releasing their shared charge.
    _batch: Arc<Batch>,
}

/// The replay cannot go on: the window lost, or evicted, an entry above what the held state covers,
/// or holds no window or state for the binding at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Broken;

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
            stream: kept.stream_kept(),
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
    pub fn stream_kept(&self) -> Stream {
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
    /// The last event of each source the held state covers, by source.
    anchors: [Option<Anchor>; 2],
    /// The oldest entry the binding's component was ever owed: nothing older is recorded.
    floor: u64,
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

    /// Returns the anchor of `stream`, where the held state covers an event of it.
    #[must_use]
    pub fn anchor(&self, stream: Stream) -> Option<&Anchor> {
        self.anchors[stream.index()].as_ref()
    }

    /// Returns where the event `handle` names stands, and how many pieces its entry has: among the
    /// entries held, or as the anchor of its source, which stays after the payloads are gone.
    fn place_of(&self, stream: Stream, handle: &SourceEventHandle) -> Option<(Place, usize)> {
        self.kept
            .iter()
            .filter(|kept| kept.stream_kept() == stream)
            .find_map(|kept| {
                kept.handles
                    .iter()
                    .position(|held| held == handle)
                    .map(|piece| {
                        (
                            Place {
                                seq: kept.entry.seq(),
                                piece,
                            },
                            kept.handles.len(),
                        )
                    })
            })
            .or_else(|| {
                self.anchor(stream)
                    .filter(|anchor| &anchor.handle == handle)
                    .map(|anchor| (anchor.place, anchor.pieces))
            })
    }

    /// Deletes what `gone` names and charges what is left.
    fn drop_kept(&mut self, gone: impl Fn(&Kept) -> bool) {
        self.kept.retain(|kept| !gone(kept));
        self.native_bytes = 0;
        self.terminal_bytes = 0;
        self.native_frames = 0;
        for kept in &self.kept {
            match kept.stream_kept() {
                Stream::Native => {
                    self.native_bytes = self.native_bytes.saturating_add(kept.charge);
                    self.native_frames += 1;
                }
                Stream::Terminal => {
                    self.terminal_bytes = self.terminal_bytes.saturating_add(kept.charge);
                }
            }
        }
    }

    /// Sets the anchor of its source and deletes what it covers: the payloads of every entry of the
    /// source at or below it (a span the through is inside of keeps its payload, and the pieces
    /// after the through are replayed), and the holes wholly at or below it, which are part of the
    /// state's own history.
    fn trim(&mut self, stream: Stream, anchor: Anchor) {
        let place = anchor.place;
        self.drop_kept(|kept| {
            kept.stream_kept() == stream
                && (kept.entry.seq() < place.seq
                    || (kept.entry.seq() == place.seq && place.piece + 1 >= kept.handles.len()))
        });
        self.holes
            .retain(|hole| hole.stream != stream || hole.last_seq > place.seq);
        self.anchors[stream.index()] = Some(anchor);
    }

    /// Returns true when a hole stands above what the held state covers of `stream`, or the state
    /// covers nothing of it and a hole stands at all. A hole that bounds the entry the through is
    /// inside of, or a later one, stops it: entries inside the interval may be the ones missing.
    fn lost_above(&self, stream: Stream) -> bool {
        let anchor = self.anchor(stream);
        self.holes.iter().any(|hole| {
            hole.stream == stream
                && anchor.is_none_or(|anchor| {
                    hole.last_seq > anchor.place.seq
                        || (hole.last_seq == anchor.place.seq
                            && anchor.place.piece + 1 < anchor.pieces)
                })
        })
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
        match kept.stream_kept() {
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
            .position(|kept| kept.stream_kept() == stream && !kept.entry.is_authoritative())
            .or_else(|| {
                requests
                    .then(|| {
                        self.kept
                            .iter()
                            .position(|kept| kept.stream_kept() == stream)
                    })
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
            .find(|kept| kept.stream_kept() == stream && !kept.entry.is_authoritative())
            .or_else(|| {
                requests
                    .then(|| self.kept.iter().find(|kept| kept.stream_kept() == stream))
                    .flatten()
            })
            .map(|kept| kept.entry.seq())
    }
}

/// The windows of every binding, the state held for each, and the batches in flight that are
/// charged beside the windows.
#[derive(Debug, Default)]
pub struct Windows {
    per: BTreeMap<BrokerBindingId, Window>,
    batch: Arc<AtomicU64>,
    held: BTreeMap<BrokerBindingId, Held>,
    held_order: VecDeque<BrokerBindingId>,
    held_bytes: u64,
}

impl Windows {
    /// The bytes every window is charged, and the batches in flight.
    #[must_use]
    pub fn total(&self) -> u64 {
        self.charged_to_windows()
            .saturating_add(self.batch.load(Ordering::Acquire))
    }

    /// The bytes every window is charged.
    #[must_use]
    pub fn charged_to_windows(&self) -> u64 {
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
        // Older than anything the component was owed: nothing reads it.
        if entry.seq() < window.floor {
            return;
        }
        if !recordable || kept.charge > kept.stream_kept().budget() {
            window.record(Hole::of_entry(&kept));
            return;
        }
        window.insert(kept);
        window.fit_sources();
        self.fit_total();
    }

    /// Records what the lane lost of `stream` for `binding` as a hole.
    pub fn lose(&mut self, binding: BrokerBindingId, stream: Stream, loss: Tally) {
        let hole = Hole::of_loss(stream, loss);
        let window = self.per.entry(binding).or_default();
        if hole.last_seq < window.floor {
            return;
        }
        window.record(hole);
    }

    /// The bytes and the number of the states held.
    #[must_use]
    pub fn states(&self) -> (usize, u64) {
        (self.held.len(), self.held_bytes)
    }

    /// Drops the state held for a binding, and its anchors where `clear_anchors` says.
    fn drop_held_of(&mut self, binding: BrokerBindingId, clear_anchors: bool) {
        if let Some(held) = self.held.remove(&binding) {
            self.held_bytes = self.held_bytes.saturating_sub(held.state.len() as u64);
        }
        self.held_order.retain(|queued| *queued != binding);
        if clear_anchors && let Some(window) = self.per.get_mut(&binding) {
            window.anchors = [None, None];
        }
    }

    /// Drops the state held for a binding, and with it the anchors: the payloads below them are
    /// gone, so nothing is restored from the window until a later checkpoint starts a new line.
    pub fn dispose_held(&mut self, binding: BrokerBindingId) {
        self.drop_held_of(binding, true);
    }

    /// Holds a binding's state, taken with the cursor it carries, and trims the window to it.
    ///
    /// Returns false, and changes nothing, where the state is larger than [`HELD_BYTES`], the
    /// cursor is not a prefix, a handle of it is not one the window holds or anchors, or it stands
    /// below what the state held now covers: the state held before stays, with the payloads it
    /// needs. Where it is held, the states of other bindings that no longer fit are dropped, the
    /// oldest first, and their anchors with them.
    pub fn hold(&mut self, binding: BrokerBindingId, held: Held) -> bool {
        let size = held.state.len() as u64;
        if size > HELD_BYTES || !held.cursor.clean {
            return false;
        }
        let window = self.per.entry(binding).or_default();
        let mut anchors: [Option<Anchor>; 2] = [None, None];
        for (stream, handle) in [
            (Stream::Native, held.cursor.native.as_ref()),
            (Stream::Terminal, held.cursor.terminal.as_ref()),
        ] {
            let old = window.anchor(stream);
            anchors[stream.index()] = match handle {
                // The state covers nothing of this source: the held one cannot have covered more.
                None if old.is_some() => return false,
                None => None,
                Some(handle) => {
                    let Some((place, pieces)) = window.place_of(stream, handle) else {
                        return false;
                    };
                    if old.is_some_and(|old| place < old.place) {
                        return false;
                    }
                    Some(Anchor {
                        place,
                        pieces,
                        handle: handle.clone(),
                    })
                }
            };
        }
        for (stream, anchor) in [Stream::Native, Stream::Terminal].into_iter().zip(anchors) {
            if let Some(anchor) = anchor {
                window.trim(stream, anchor);
            }
        }
        self.drop_held_of(binding, false);
        while self.held_bytes.saturating_add(size) > HELD_BYTES {
            let Some(oldest) = self.held_order.front().copied() else {
                break;
            };
            self.drop_held_of(oldest, true);
        }
        self.held_bytes = self.held_bytes.saturating_add(size);
        self.held_order.push_back(binding);
        self.held.insert(binding, held);
        true
    }

    /// Returns the state held for a binding and where it is restored at, if it was taken under this
    /// package and this generation and the window holds everything above it. A state that fails
    /// either test is dropped, and its anchors: it can never be completed.
    ///
    /// The state stays held: a second loss of the runtime during a replay finds it.
    pub fn restore_of(
        &mut self,
        binding: BrokerBindingId,
        package_digest: Digest256,
        generation: u64,
    ) -> Result<Restorable, NoRestore> {
        let Some(held) = self.held.get(&binding) else {
            return Err(NoRestore::NoState);
        };
        if held.package_digest != package_digest || held.generation != generation {
            self.drop_held_of(binding, true);
            return Err(NoRestore::Changed);
        }
        let restorable = Restorable {
            state: held.state.clone(),
            native: held.cursor.native.clone(),
            terminal: held.cursor.terminal.clone(),
        };
        let lost = self.per.get(&binding).is_none_or(|window| {
            window.lost_above(Stream::Native) || window.lost_above(Stream::Terminal)
        });
        if lost {
            self.drop_held_of(binding, true);
            return Err(NoRestore::Hole);
        }
        Ok(restorable)
    }

    /// Returns where a replay of a binding's held state starts: after what the state covers.
    #[must_use]
    pub fn replay_start(&self, binding: BrokerBindingId) -> Progress {
        let anchor = |stream| {
            self.per
                .get(&binding)
                .and_then(|window| window.anchor(stream))
                .map(|anchor| anchor.place)
        };
        Progress {
            native: anchor(Stream::Native),
            terminal: anchor(Stream::Terminal),
        }
    }

    pub(super) fn replay_window(&self, binding: BrokerBindingId) -> Result<&Window, Broken> {
        let window = self.per.get(&binding).ok_or(Broken)?;
        if !self.held.contains_key(&binding)
            || window.lost_above(Stream::Native)
            || window.lost_above(Stream::Terminal)
        {
            return Err(Broken);
        }
        Ok(window)
    }

    /// Returns the next pieces of a replay of a binding's held state, in the order they were
    /// produced, at least one and not more than `limit` payload bytes where more than one, and moves
    /// `progress` past them. A span the state's through is inside of continues from the piece after
    /// it, and never sends one the state covers again.
    ///
    /// The replay ends where the window lost or evicted an entry above what the state covers,
    /// whenever that was, even an entry the replay had sent: the account of what the component was
    /// offered is then not a prefix the window can vouch for.
    pub fn replay_step(
        &mut self,
        binding: BrokerBindingId,
        progress: &mut Progress,
        limit: u64,
    ) -> Result<ReplayStep, Broken> {
        let window = self.replay_window(binding)?;
        let mut due: Vec<Piece> = Vec::new();
        for kept in &window.kept {
            let stream = kept.stream_kept();
            for (piece, handle) in kept.handles.iter().enumerate() {
                let place = Place {
                    seq: kept.entry.seq(),
                    piece,
                };
                if progress.of(stream).is_none_or(|sent| place > sent) {
                    due.push(Piece {
                        entry: kept.entry.clone(),
                        stream,
                        piece,
                        handle: handle.clone(),
                    });
                }
            }
        }
        due.sort_by_key(|piece| (piece.entry.seq(), piece.piece));
        let mut taken = 0u64;
        let mut count = 0;
        for piece in &due {
            let len = piece.payload_len();
            if count > 0 && taken.saturating_add(len) > limit {
                break;
            }
            taken = taken.saturating_add(len);
            count += 1;
        }
        let complete = count == due.len();
        due.truncate(count);
        for piece in &due {
            progress.set(
                piece.stream,
                Place {
                    seq: piece.entry.seq(),
                    piece: piece.piece,
                },
            );
        }
        // The window lock covers extraction and registration. Cleanup
        // cannot observe an empty window while the pump holds uncounted bytes.
        let batch = Arc::new(Batch::new(self.batch_counter(), taken));
        self.fit_total();
        Ok(ReplayStep {
            pieces: due,
            complete,
            _batch: batch,
        })
    }

    /// Returns true when a report of what the instance consumed covers the last piece a replay sent
    /// of each source: the report is a prefix, and each source's handle in it is one the window
    /// knows (kept, or the anchor) and stands at or past that piece. The two sources are judged
    /// apart, since nothing orders one's consumption against the other's. A handle the window does
    /// not know proves nothing.
    #[must_use]
    pub fn proves(&self, binding: BrokerBindingId, last: &Progress, cursor: &Cursor) -> bool {
        let Some(window) = self.per.get(&binding) else {
            return false;
        };
        cursor.clean
            && [
                (Stream::Native, cursor.native.as_ref()),
                (Stream::Terminal, cursor.terminal.as_ref()),
            ]
            .into_iter()
            .all(|(stream, handle)| {
                last.of(stream).is_none_or(|sent| {
                    handle
                        .and_then(|handle| window.place_of(stream, handle))
                        .is_some_and(|(place, _)| place >= sent)
                })
            })
    }

    /// Returns true when the window holds a piece above what a replay has sent, or can no longer
    /// vouch for the replay.
    #[must_use]
    pub fn more_above(&self, binding: BrokerBindingId, progress: &Progress) -> bool {
        let Ok(window) = self.replay_window(binding) else {
            return true;
        };
        window.kept.iter().any(|kept| {
            let Some(piece) = kept.handles.len().checked_sub(1) else {
                return false;
            };
            let last = Place {
                seq: kept.entry.seq(),
                piece,
            };
            progress
                .of(kept.stream_kept())
                .is_none_or(|sent| last > sent)
        })
    }

    /// Starts a binding's component afresh at `floor`: the state held for it, its anchors, and
    /// everything the window holds below `floor` are of no use to a component built from the
    /// broker's records at that point, and nothing older is recorded from now on.
    pub fn start_over(&mut self, binding: BrokerBindingId, floor: u64) {
        self.drop_held_of(binding, false);
        let window = self.per.entry(binding).or_default();
        window.anchors = [None, None];
        window.floor = window.floor.max(floor);
        window.drop_kept(|kept| kept.entry.seq() < floor);
        window.holes.retain(|hole| hole.last_seq >= floor);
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

    /// Drops the window of a binding, and the state held for it.
    pub fn forget(&mut self, binding: BrokerBindingId) {
        self.drop_held_of(binding, false);
        self.per.remove(&binding);
    }

    /// Keeps the windows and the held states of the bindings in `wanted` and drops the rest.
    pub fn retain(&mut self, wanted: &std::collections::BTreeSet<BrokerBindingId>) {
        let gone: Vec<BrokerBindingId> = self
            .held
            .keys()
            .filter(|binding| !wanted.contains(binding))
            .copied()
            .collect();
        for binding in gone {
            self.drop_held_of(binding, false);
        }
        self.per.retain(|binding, _| wanted.contains(binding));
    }

    /// Empties every window and every held state, and returns how many entries and states, and
    /// how many bytes, they held.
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
        records = records.saturating_add(self.held.len() as u64);
        bytes = bytes.saturating_add(self.held_bytes);
        self.per.clear();
        self.held.clear();
        self.held_order.clear();
        self.held_bytes = 0;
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
