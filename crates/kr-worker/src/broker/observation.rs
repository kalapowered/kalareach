//! What the worker offers the components of its bindings to observe, and the queue it waits in.
//!
//! A binding whose package ships a component can be offered two streams: the connector's own
//! upstream frames (provenance `native_protocol`, the installation's `broker.semantic_events`) and
//! the session's terminal output (provenance `terminal_scrape`, `terminal.stream`). Neither is
//! offered from the place that produces it. The pseudo-terminal's read loop and the gateway's reader
//! push what they have onto the [`ObservationLane`] and carry on: the push is a short critical
//! section on a leaf lock, it never waits for a component, and it never makes a call. A task of the
//! plugin runtime's link (the pump, `crate::plugin_observation`) takes entries off the lane and makes
//! the calls. That is the structure section 11 asks for in "PTY draining, terminal-query responses
//! and presentation queues never wait for observation callbacks": nothing the producers hold is held
//! by anything that can wait on a component.
//!
//! # The lane
//!
//! The lane holds at most 4 MiB, the entry the pump is working on included. When an entry does not
//! fit, the oldest ordinary entries go until it does, each counted in the loss the lane keeps. An
//! authoritative entry, a native request the upstream is waiting on, is never evicted for room: when
//! only authoritative entries remain a new entry is refused and counted. The broker keeps the
//! request in its ledger and its source frames whatever the lane does; what a loss costs is the
//! component's view of it, and the loss says so.
//!
//! A loss is handed to the pump with the first entry that is newer than it, so that the pump applies
//! the loss, and takes the snapshot it owes, before it offers that entry and not after. The lane
//! loses ordinary entries before it loses a request, and refuses an entry larger than itself
//! whatever waits, so the order of losses and entries is one the pump cannot assume: something lost
//! after a request was pushed is newer than the request. Each waiting entry therefore carries what
//! was lost between it and the entry before it, an entry pushed out for room passes what it
//! carried, and itself, to the entry after it, and what is lost after the newest waiting entry
//! waits for the next entry, or for the pump to find none. That is one record for each waiting
//! entry, which the lane's own bound bounds.
//!
//! # The views
//!
//! Beside the entries the lane keeps one [`View`] for each binding, shared by the pump and the link.
//! A view says whether the binding may be offered anything yet, and what its component has missed:
//! each loss is numbered, a snapshot is requested for the number current when it is asked for and
//! discharges that number only, so a loss that arrives while a snapshot runs asks for another.
//!
//! # The windows
//!
//! On a session that can replay, the lane also keeps a window for each binding ([`super::window`]):
//! what the pump took off the lane and what the lane lost, kept for the component that starts again.
//! The windows have a lock of their own, a leaf like the lane's, and the two are never held
//! together.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kr_plugin_sdk::limits::OBSERVATION_QUEUE_BYTES;
use kr_plugin_service::client::RegistrationNo;
use kr_protocol::ids::{
    ApplicationInstanceId, BrokerBindingId, PendingResourceId, SourceEventHandle, SourceGeneration,
};
use tokio::time::Instant;

use super::window::{
    Anchor, Batch, Broken, Cursor, Held, NoRestore, Progress, ReplayStep, Restorable, Stream,
    Windows,
};
use super::{Broker, PackageIdentity};

/// What one entry costs beyond its bytes, so a lane of empty entries is still bounded.
pub const ENTRY_OVERHEAD_BYTES: u64 = 128;

/// The largest piece of terminal output one event carries.
pub const PIECE_BYTES: usize = 256 * 1024;

/// How long a binding is passed over after a call to its runtime ran out its deadline, the first
/// time. Each failure after doubles it, up to [`LONGEST_SILENCE`].
pub const SILENCE: Duration = Duration::from_secs(10);

/// The longest a binding is passed over for.
pub const LONGEST_SILENCE: Duration = Duration::from_secs(120);

/// How long a snapshot that could not be asked for is left before it is asked for again, the
/// first time. Each failure after doubles it, up to [`LONGEST_SNAPSHOT_RETRY`].
pub const SNAPSHOT_RETRY: Duration = Duration::from_secs(1);

/// The longest a snapshot is left for.
pub const LONGEST_SNAPSHOT_RETRY: Duration = Duration::from_secs(30);

/// One upstream frame, offered as a native request or as news.
#[derive(Clone, Debug)]
pub struct NativeFrame {
    /// The instance whose connection read it.
    pub instance: ApplicationInstanceId,
    /// The package whose table read it. Only that package's bindings are offered it.
    pub package: PackageIdentity,
    /// The handle the broker retained the frame under, where it retained it (a request that
    /// expects a response); a frame nothing retains is given one when it is offered.
    pub handle: Option<SourceEventHandle>,
    /// The upstream's identifier for the request, where the frame is one the upstream is waiting
    /// on. Such an entry is authoritative.
    pub request_id: Option<String>,
    /// What the broker recorded the request as, where the frame is a request it recorded.
    pub recorded: Option<Recorded>,
    /// The frame's bytes, shared and never changed.
    pub bytes: Arc<[u8]>,
}

/// What the broker recorded a request as: where, under which identifier, and at which source
/// generation.
#[derive(Clone, Copy, Debug)]
pub struct Recorded {
    /// The place the broker recorded the request in ([`super::arbitration::Pending::recorded`]). A
    /// producer pushes the frame after the broker's lock is dropped, so the order of pushes is not
    /// the order of records: this is.
    pub place: u64,
    /// The request, which the broker is asked about again before the frame is offered.
    pub resource_id: PendingResourceId,
    /// The source generation the request was recorded under.
    pub generation: SourceGeneration,
}

/// Where an entry came from.
#[derive(Clone, Debug)]
pub enum Source {
    /// An upstream frame on a connection a package's table reads.
    Native(NativeFrame),
    /// A span of the session's terminal output, as the owner's own terminal receives it.
    Terminal(Arc<Vec<u8>>),
}

/// Who may be offered an entry: the question [`Broker::observing`] answers.
#[derive(Clone, Copy, Debug)]
pub enum Audience<'a> {
    /// Bindings granted the terminal's output.
    Terminal,
    /// Bindings of one instance, and of one package where it is named, granted the connector's own
    /// upstream frames.
    Native {
        /// The instance.
        instance: ApplicationInstanceId,
        /// The package whose table read the frames, where one did.
        package: Option<&'a PackageIdentity>,
    },
}

/// One thing waiting to be offered.
#[derive(Clone, Debug)]
pub struct Entry {
    seq: u64,
    /// What it is.
    pub source: Source,
    /// When the worker had it, in milliseconds since the Unix epoch.
    pub at_ms: u64,
    /// The entry was private when read or crossed a privacy change before it was queued.
    pub private: bool,
    /// The generation of the original read, before the entry waited in the queue.
    epoch: u64,
    cost: u64,
    /// What the lane lost between the entry before this one and this one: older than it, and handed
    /// over with it.
    loss_before: LaneLoss,
}

impl Entry {
    /// Returns the number this entry was pushed under: entries are offered in this order.
    #[must_use]
    pub const fn seq(&self) -> u64 {
        self.seq
    }

    /// Returns true when the upstream is waiting on this entry's request. Such an entry is never
    /// evicted to make room.
    #[must_use]
    pub fn is_authoritative(&self) -> bool {
        matches!(&self.source, Source::Native(frame) if frame.request_id.is_some())
    }

    /// Who may be offered it.
    #[must_use]
    pub fn audience(&self) -> Audience<'_> {
        match &self.source {
            Source::Native(frame) => Audience::Native {
                instance: frame.instance,
                package: Some(&frame.package),
            },
            Source::Terminal(_) => Audience::Terminal,
        }
    }
}

/// How many entries and bytes a loss took, and the interval of sequence numbers that bounds them.
///
/// The interval is the lowest and the highest sequence number among the entries a loss counts. It
/// bounds them and does not list them: entries inside it may have survived, and a merge of two
/// tallies widens it and adds the counts. A tally that counts no entry has none, and so has one
/// that counts what the lane did not number (an outage's).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    /// Entries.
    pub events: u64,
    /// Bytes.
    pub bytes: u64,
    /// The lowest sequence number among the entries counted, where they were numbered.
    pub first_seq: Option<u64>,
    /// The highest sequence number among the entries counted, where they were numbered.
    pub last_seq: Option<u64>,
}

impl Tally {
    fn add(&mut self, bytes: u64) {
        self.events = self.events.saturating_add(1);
        self.bytes = self.bytes.saturating_add(bytes);
    }

    /// Counts one entry the lane numbered `seq`.
    fn add_entry(&mut self, seq: u64, bytes: u64) {
        self.add(bytes);
        self.first_seq = Some(self.first_seq.map_or(seq, |first| first.min(seq)));
        self.last_seq = Some(self.last_seq.map_or(seq, |last| last.max(seq)));
    }

    /// Counts everything `other` counts: the counts are added and the interval is widened.
    fn absorb(&mut self, other: Self) {
        self.events = self.events.saturating_add(other.events);
        self.bytes = self.bytes.saturating_add(other.bytes);
        self.first_seq = match (self.first_seq, other.first_seq) {
            (Some(ours), Some(theirs)) => Some(ours.min(theirs)),
            (ours, theirs) => ours.or(theirs),
        };
        self.last_seq = match (self.last_seq, other.last_seq) {
            (Some(ours), Some(theirs)) => Some(ours.max(theirs)),
            (ours, theirs) => ours.or(theirs),
        };
    }
}

/// What the lane dropped for one binding over every source it dropped from: the counts added.
fn total_of(parts: &[(Stream, Tally)]) -> Tally {
    parts
        .iter()
        .fold(Tally::default(), |total, (_, part)| Tally {
            events: total.events.saturating_add(part.events),
            bytes: total.bytes.saturating_add(part.bytes),
            ..Tally::default()
        })
}

/// The note a person reads of what the lane dropped for one binding for want of room in the
/// worker's queue, over every source it dropped from. The binding is told it once.
#[must_use]
pub fn dropped_note(parts: &[(Stream, Tally)]) -> String {
    let total = total_of(parts);
    format!(
        "{} observations ({} bytes) were dropped for want of room in the worker's queue",
        total.events, total.bytes
    )
}

/// How long a binding is quiet for before its state is taken.
pub const QUIET_BEFORE_CHECKPOINT: Duration = Duration::from_secs(2);

/// The longest a binding that is still being offered events goes between attempts to take its
/// state.
pub const CHECKPOINT_EVERY: Duration = Duration::from_secs(60);

/// The most payload bytes a replay sends in one step, whatever room the host says its queue has.
pub const REPLAY_STEP_BYTES: u64 = 1024 * 1024;

/// How long a replay waits, once its last piece is admitted, for the host to report that the
/// instance consumed it: sixteen events (the host's pass) at the observation deadline, and five
/// seconds. Past it the replay is not clean.
pub const PROOF_WAIT: Duration =
    Duration::from_millis(16 * kr_plugin_sdk::limits::OBSERVATION_DEADLINE_MS + 5_000);

/// Why a component's state was not restored, or the restore did not hold, in the words a person
/// is told.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotRestored {
    /// The host refused the state or did not take its position.
    Refused,
    /// The replay ended because the window lost or evicted an entry above the state: events arrived
    /// faster than they could be sent.
    CutShort,
    /// The host did not report, in time, that the instance consumed what was replayed.
    Unconfirmed,
    /// The replay ended for another reason: the connection was replaced, privacy mode changed, or
    /// the host dropped events or refused one.
    Interrupted,
}

/// How a replay's end was asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Finish {
    /// The host reported everything the replay sent as consumed and nothing waits above it: the
    /// binding is live. It says what was replayed, and the decode counts of the restart.
    Done(Sent, Outage),
    /// The host reported it, but the window holds something new above what was sent.
    More,
    /// The host has not reported it.
    Unproved,
}

/// What a replay has sent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sent {
    /// Upstream frames.
    pub frames: u64,
    /// Pieces of terminal output.
    pub pieces: u64,
    /// Payload bytes of both.
    pub bytes: u64,
}

/// A replay a restored component is owed: what it has sent, and what it waits for.
#[derive(Clone, Debug)]
pub struct Replay {
    /// How far it has got.
    pub progress: Progress,
    /// The last piece of each source it sent, which the host must report as consumed.
    pub last: Progress,
    /// What it has sent.
    pub sent: Sent,
    /// Where privacy mode stood when it began: a change ends it.
    pub epoch: u64,
    /// The connection to the plugin runtime it is on.
    pub connection: u64,
    /// How many bytes the host's queue said it can still take.
    pub free: u64,
    /// When its last piece was admitted, once it was.
    pub done_at: Option<Instant>,
    /// The newest report of what the instance consumed.
    pub consumed: Option<Cursor>,
    /// What the worker passed over or dropped for the binding meanwhile: told only if the replay
    /// does not hold, since a replay that holds sends what was passed over.
    pub during: Outage,
}

/// What one step of a replay came to: a plain value the pump builds from the step it made, which
/// [`ObservationLane::replay_stepped`] applies in one section.
#[derive(Clone, Copy, Debug)]
pub struct Stepped {
    /// The registration number of the step's last call to the client, or the ticket's where the
    /// step made none: an empty replay, or a step that only skipped requests no longer pending.
    pub number: RegistrationNo,
    /// How far the replay has got.
    pub progress: Progress,
    /// The last piece of each source it sent.
    pub last: Progress,
    /// What it has sent.
    pub sent: Sent,
    /// How many bytes the host's queue said it can still take.
    pub free: u64,
    /// Whether the step ended the sending: the window's last piece was admitted, or the queue has
    /// no room for the next one.
    pub complete: bool,
}

/// What a binding's component did not see while the plugin runtime was away and it was started
/// again, counted from the moment the runtime was lost until its baseline has been given. Bytes are
/// the payload bytes, without the lane's own cost for an entry.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Outage {
    /// Upstream frames the worker took off the lane and passed over. A request is not one: the
    /// baseline gives it, if it is still pending.
    pub passed: Tally,
    /// Spans of terminal output the worker took off the lane and passed over.
    pub terminal: Tally,
    /// Observations the lane dropped for want of room.
    pub dropped: Tally,
    /// Pending requests queued to be decoded again when the component was registered.
    pub decode_queued: u64,
    /// Pending requests that could not be queued to be decoded again.
    pub decode_full: u64,
    /// Why the state held for the component was not restored, where a restore was tried.
    pub not_restored: Option<NotRestored>,
}

/// What the lane lost of the upstream frames one package's table read on one instance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeLoss {
    /// The instance whose connection read them.
    pub instance: ApplicationInstanceId,
    /// The package whose table read them: only its bindings are owed a snapshot for them.
    pub package: PackageIdentity,
    /// How many, and how much.
    pub tally: Tally,
}

/// What the lane lost since the pump last looked, by who would have been offered it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LaneLoss {
    /// Terminal output.
    pub terminal: Tally,
    /// Upstream frames, by the instance and the package that read them.
    pub native: Vec<NativeLoss>,
}

impl LaneLoss {
    fn is_empty(&self) -> bool {
        self.terminal == Tally::default() && self.native.is_empty()
    }

    /// Counts one lost entry.
    fn add(&mut self, entry: &Entry) {
        let bytes = entry.cost;
        let seq = entry.seq;
        match &entry.source {
            Source::Terminal(_) => self.terminal.add_entry(seq, bytes),
            Source::Native(frame) => {
                let at = self.native.iter().position(|loss| {
                    loss.instance == frame.instance && loss.package == frame.package
                });
                let loss = if let Some(at) = at {
                    &mut self.native[at]
                } else {
                    self.native.push(NativeLoss {
                        instance: frame.instance,
                        package: frame.package.clone(),
                        tally: Tally::default(),
                    });
                    let last = self.native.len() - 1;
                    &mut self.native[last]
                };
                loss.tally.add_entry(seq, bytes);
            }
        }
    }

    /// Counts everything `other` counts.
    fn absorb(&mut self, other: Self) {
        self.terminal.absorb(other.terminal);
        for theirs in other.native {
            let at = self.native.iter().position(|loss| {
                loss.instance == theirs.instance && loss.package == theirs.package
            });
            if let Some(at) = at {
                self.native[at].tally.absorb(theirs.tally);
            } else {
                self.native.push(theirs);
            }
        }
    }
}

/// What the pump took off the lane in one step.
#[derive(Debug)]
pub struct Taken {
    /// What the lane lost that is older than the entry, or all that it lost where no entry waits, to
    /// be applied before the entry is offered.
    pub loss: Option<LaneLoss>,
    /// The oldest entry, where the lane held one.
    pub entry: Option<Entry>,
}

/// What a push became.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pushed {
    /// The entry is waiting.
    Kept,
    /// The lane was full of authoritative entries (or the entry could not fit at all) and the entry
    /// was not taken. Counted in the loss.
    Refused,
}

/// The lane's account of what it has lost, since it began.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Account {
    /// Ordinary entries lost for want of room: pushed out by a newer one, or too late to fit.
    pub evicted: Tally,
    /// Entries the upstream is waiting on, and entries larger than the lane, that were not taken
    /// for want of room.
    pub refused: Tally,
}

/// The warrant the lane issues for acting on a binding's registration, and carries the number the
/// client minted for it.
///
/// The lane makes one in the section that finds the registration current, and nowhere else: no
/// function returns one without a decision beside it. It cannot be made outside the lane or
/// defaulted, so a caller that holds one holds a registration the lane found current when it was
/// issued, and the requests it makes for that registration carry its number, which the client
/// checks when it writes them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ticket {
    binding: BrokerBindingId,
    number: RegistrationNo,
}

impl Ticket {
    /// The binding the registration is of.
    #[must_use]
    pub const fn binding(&self) -> BrokerBindingId {
        self.binding
    }

    /// The registration number the client minted for it.
    #[must_use]
    pub const fn number(&self) -> RegistrationNo {
        self.number
    }
}

/// The warrant for holding the state that a component's checkpoint returns: the registration the
/// state was asked for, and the privacy epoch the lane read when it began.
///
/// The lane makes one in [`ObservationLane::begin_checkpoint`] and nowhere else. It cannot be made
/// outside the lane or defaulted, so a state is held only for a registration that was current when
/// the checkpoint began, and only if privacy mode has not changed since.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CheckpointTicket {
    ticket: Ticket,
    epoch: u64,
}

/// A binding that owes a snapshot, with the registration it is owed under and the loss number it
/// is owed it for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Owed {
    /// The registration the snapshot is owed under.
    pub ticket: Ticket,
    /// The loss number the snapshot is owed for.
    pub through: u64,
}

/// What the lane says of offering an entry to a binding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Offer {
    /// The binding may be offered the entry now, under the registration the ticket names. What the
    /// offer reads of the view is in [`Seen`], made in the same section as the ticket; the view
    /// itself does not leave the lane.
    Now(Ticket, Seen),
    /// The binding is not offered the entry, and the lane counted it in the same section: a
    /// notification for a binding whose component is away, owed its baseline or replaying.
    Counted,
    /// The binding is not offered the entry, and nothing was counted.
    Skip,
}

/// The three facts about a view that an offer reads after the lane decided on it, read in the same
/// section as the decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Seen {
    /// The sequence number the view's records start at: a request recorded before it was given with
    /// the baseline or left out of it.
    pub recorded_from: u64,
    /// Whether the binding is passed over for a while after a call that was not answered.
    pub silent: bool,
    /// Whether the component is owed a snapshot, and is offered nothing until it has had it.
    pub owes: bool,
}

/// What one binding's component has missed, and where the worker stands with it.
#[derive(Clone, Debug)]
pub struct View {
    /// The registration number the client minted for the registration the link made the binding
    /// ready under.
    pub number: RegistrationNo,
    /// Whether the binding may be offered anything: registered, and made ready by the link. A
    /// binding may be ready while it owes a snapshot, and is offered nothing until the snapshot has
    /// been taken.
    pub ready: bool,
    /// The number of the latest loss.
    pub lost_seq: u64,
    /// The loss number the latest answered snapshot was requested for.
    pub snapshot_through: u64,
    /// Not offered anything, and not asked for a snapshot, until this has passed.
    pub silent_until: Option<Instant>,
    /// How long the next silence is.
    pub silence: Option<Duration>,
    /// How long the next failed snapshot is left.
    pub snapshot_retry: Option<Duration>,
    /// What the component last missed, in the words a person is told.
    pub loss_note: Option<String>,
    /// The first entry the binding may be offered: those pushed before it was made ready are older
    /// than its view.
    pub ready_from: u64,
    /// Whether the component that started again is still owed the requests the broker holds for it
    /// (its baseline). Until it has them the binding is offered nothing and what is taken off the
    /// lane for it is counted in [`Self::outage`].
    pub rebuild_owed: bool,
    /// The place in the broker's recording at which the baseline was read
    /// ([`super::arbitration::Arbitration::next_recorded`]): a request recorded before it was
    /// given with the baseline or left out of it, and is never offered again.
    pub recorded_from: u64,
    /// The connection to the plugin runtime the binding was last made ready under.
    pub connection: u64,
    /// What the component has not seen since the plugin runtime was lost, until its baseline is
    /// given.
    pub outage: Outage,
    /// The replay the component is owed, where it was restored from a held state. It is offered
    /// nothing live until the replay is proved or ended.
    pub replay: Option<Replay>,
    /// How many events have been offered since the last attempt to take the binding's state.
    pub offered_since_checkpoint: u64,
    /// When an event was last offered.
    pub last_offer: Option<Instant>,
    /// When the binding's state was last asked for, answered or not.
    pub last_checkpoint_attempt: Option<Instant>,
}

impl View {
    /// A view of a binding that has not been ready, for the registration `number`.
    fn new(number: RegistrationNo) -> Self {
        Self {
            number,
            ready: false,
            lost_seq: 0,
            snapshot_through: 0,
            silent_until: None,
            silence: None,
            snapshot_retry: None,
            loss_note: None,
            ready_from: 0,
            rebuild_owed: false,
            recorded_from: 0,
            connection: 0,
            outage: Outage::default(),
            replay: None,
            offered_since_checkpoint: 0,
            last_offer: None,
            last_checkpoint_attempt: None,
        }
    }

    /// Returns the loss number a snapshot is owed for, where one is.
    #[must_use]
    pub const fn owes(&self) -> Option<u64> {
        if self.lost_seq > self.snapshot_through {
            Some(self.lost_seq)
        } else {
            None
        }
    }

    /// Returns true when nothing should be asked of this binding yet.
    #[must_use]
    pub fn is_silent(&self, now: Instant) -> bool {
        self.silent_until.is_some_and(|until| now < until)
    }
}

#[derive(Debug, Default)]
struct Inner {
    ordinary: VecDeque<Entry>,
    authoritative: VecDeque<Entry>,
    held: u64,
    in_flight_entries: u64,
    next_seq: u64,
    /// What the lane lost after the newest entry that waits: newer than every entry that waits, so
    /// it goes with the next entry pushed, or is handed over alone where none waits.
    tail_loss: LaneLoss,
    account: Account,
    views: BTreeMap<BrokerBindingId, View>,
    /// Whether privacy mode has been on since the link made the connection it now holds.
    words_tainted: bool,
    /// How many connections to the plugin runtime the link has made: the one it holds now is this
    /// one. A component is registered on a connection and holds only what it was handed on it.
    connection: u64,
    /// The bindings whose component was handed something made in privacy mode, or while it stood,
    /// and the connection it was handed on. No state is taken from such a component until it starts
    /// again. A mark belongs to the binding and the connection and not to a view: a binding that is
    /// unbound and registered again on the same connection can be reached by a call that was
    /// started before it was unbound, and that call finds the mark.
    marks: BTreeMap<BrokerBindingId, u64>,
    /// The bindings whose replay ended unclean: each is unbound and registered again by the link.
    resets: std::collections::BTreeSet<BrokerBindingId>,
}

impl Inner {
    /// Counts an entry that was never taken as lost: refused, or an ordinary entry that does not
    /// fit. It is the newest thing the lane has seen, so it is newer than everything that waits.
    fn lose_new(&mut self, entry: &Entry, refused: bool) {
        self.tail_loss.add(entry);
        if refused {
            self.account.refused.add(entry.cost);
        } else {
            self.account.evicted.add(entry.cost);
        }
    }

    /// Counts an entry that was waiting as lost, pushed out for room. It, and what had been lost
    /// before it, go with the first entry newer than it, or wait for one: that entry may be a
    /// request, which the lane keeps while it loses ordinary entries.
    fn lose_waiting(&mut self, mut lost: Entry) {
        let mut carried = std::mem::take(&mut lost.loss_before);
        carried.add(&lost);
        self.account.evicted.add(lost.cost);
        let request = self
            .authoritative
            .partition_point(|entry| entry.seq < lost.seq);
        let request_is_next = self.authoritative.get(request).is_some_and(|waiting| {
            self.ordinary
                .front()
                .is_none_or(|ordinary| waiting.seq < ordinary.seq)
        });
        let next = if request_is_next {
            self.authoritative.get_mut(request)
        } else {
            self.ordinary.front_mut()
        };
        match next {
            Some(next) => next.loss_before.absorb(carried),
            None => self.tail_loss.absorb(carried),
        }
    }

    /// Returns true when the registration the ticket names is the current one: the lane holds a view
    /// of the binding, the view is ready, and its number is the number the ticket carries. A view
    /// that is not ready is between registrations, and a view with another number is a registration
    /// that replaced the one the ticket was issued for.
    fn current(&self, ticket: &Ticket) -> bool {
        self.views
            .get(&ticket.binding)
            .is_some_and(|view| view.ready && view.number == ticket.number)
    }
}

/// The lane's one way to its state. The lock is held here and nowhere else, so that a function of
/// the lane outside this module reaches the state by the two entries below and by no other path:
/// `with_current`, which compares a ticket and writes in the same section, and `unchecked`, for the
/// functions that issue tickets, end a registration, queue, link, read or write with no ticket (each
/// is named in the roster of `lane_tickets.rs` with its class).
mod guard {
    use std::sync::{Mutex, MutexGuard, PoisonError};

    use super::{Inner, Section, Ticket};

    /// The state of the lane behind its lock. The field is private to this module.
    #[derive(Debug)]
    pub(super) struct Guarded {
        state: Mutex<Inner>,
    }

    impl Guarded {
        /// Makes the state of an empty lane.
        pub(super) fn new() -> Self {
            Self {
                state: Mutex::new(Inner::default()),
            }
        }

        /// Runs `write` in one section of the lane, where the registration the ticket names is
        /// current, and returns what it returns; where it is not, `write` is not run and nothing is
        /// written. The decision and the write are never two sections. The windows' lock may be
        /// taken inside `write`, and no other lock of the broker, no wait and no send.
        pub(super) fn with_current<T>(
            &self,
            ticket: &Ticket,
            write: impl FnOnce(&mut Section<'_>) -> Option<T>,
        ) -> Option<T> {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if !state.current(ticket) {
                return None;
            }
            write(&mut Section {
                inner: &mut state,
                binding: ticket.binding,
            })
        }

        /// The state, with no comparison of a registration: for the functions of the roster that
        /// name no ticket.
        pub(super) fn unchecked(&self) -> MutexGuard<'_, Inner> {
            self.state.lock().unwrap_or_else(PoisonError::into_inner)
        }
    }
}

/// What a writer sees of the lane inside `with_current`: the state, with the binding of the ticket
/// that found the registration current. It is made there and nowhere else, and it does not leave
/// the closure.
struct Section<'a> {
    inner: &'a mut Inner,
    binding: BrokerBindingId,
}

impl Section<'_> {
    /// The view of the binding, which the registration was found current on.
    fn view(&mut self) -> Option<&mut View> {
        self.inner.views.get_mut(&self.binding)
    }

    /// Forgets the binding's view.
    fn forget(&mut self) {
        self.inner.views.remove(&self.binding);
    }

    /// Whether the binding's component was handed something made in privacy mode.
    fn marked(&self) -> bool {
        self.inner.marks.contains_key(&self.binding)
    }
}

/// Where privacy mode stood at one moment: whether it was on, and how many times it had been turned
/// on or off by then ([`ObservationLane::privacy_mark`]).
///
/// The worker marks a hook before its first read, which can buffer both the hello and the
/// observation. It retains the report only if privacy mode was off then and has not changed
/// since ([`ObservationLane::unchanged_since`]). The default is off at generation zero.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PrivacyMark {
    private: bool,
    epoch: u64,
}

impl PrivacyMark {
    /// Both sources must belong to the same public interval. A mismatch
    /// remains private even if delivery waits for another privacy change.
    pub(super) fn with_source(self, source: Self) -> Self {
        Self {
            private: self.private || self != source,
            epoch: self.epoch,
        }
    }
}

/// Only a confirmed enabling permits a writer to discard earlier history.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(super) enum RetentionState {
    Retaining,
    Suspended,
    Private,
}

/// The queue of what the worker has to offer, and the views of what each binding has missed.
///
/// Its `Debug` says where privacy mode stands and what is wanted, and never an entry: an entry
/// holds a frame's bytes, and a frame of the agent's own words holds its text.
pub struct ObservationLane {
    inner: guard::Guarded,
    wake: tokio::sync::Notify,
    /// Wakes the link when a binding that was owed nothing is offered something, so that the time
    /// its state falls due is worked out again, and when a binding is to be reset.
    link_wake: tokio::sync::Notify,
    /// Whether any binding takes upstream frames. A producer that finds it false pushes nothing.
    native_wanted: AtomicBool,
    /// Whether any binding takes terminal output.
    terminal_wanted: AtomicBool,
    /// One read distinguishes capture, suspension and authorised cleanup.
    retention: std::sync::atomic::AtomicU8,
    /// Advances each time privacy mode is turned on or off, so that what was taken in before a
    /// change can be told from what was taken in after it ([`Self::privacy_mark`]).
    privacy_epoch: AtomicU64,
    /// Whether the session can replay: the link holds a connection over the fourth plugin host
    /// protocol and the host's writer is open ([`Self::session_changed`]). Only then is anything
    /// recorded in a window, so that a worker that cannot replay holds nothing that no replay reads.
    capturing: AtomicBool,
    /// The window of each binding that would be offered an entry, and the batches in flight.
    windows: Mutex<Windows>,
    #[cfg(feature = "testing")]
    after_extraction: crate::testing::Stall,
    #[cfg(test)]
    before_window_lock: Option<fn(&Self)>,
    /// What a test says the host's writer gate is, in place of the shipped constant: nought for the
    /// constant, one for closed, two for open. For this host's own tests.
    #[cfg(feature = "testing")]
    writer_gate: std::sync::atomic::AtomicU8,
    /// Whether a test has the lane drop what the host reports it consumed, as a host that never
    /// reports it would. For this host's own tests.
    #[cfg(feature = "testing")]
    reports_dropped: AtomicBool,
    /// Wakes the task that tells the plugin runtime whether privacy mode is on when that changes.
    privacy_wake: tokio::sync::Notify,
    /// What the plugin runtime was last told and acknowledged on the connection the link holds:
    /// nought for nothing, one for off, two for on. For this host's own tests: nothing in the
    /// product reads it.
    #[cfg(feature = "testing")]
    runtime_told: std::sync::atomic::AtomicU8,
    /// The highest document number the link has read from the plugin runtime for each binding on
    /// the connection it holds, for this host's own tests: the worker reads a document and drops
    /// it, so nothing else says whether one arrived.
    #[cfg(feature = "testing")]
    documents_read: Mutex<BTreeMap<BrokerBindingId, u64>>,
    /// How many states [`Self::hold`] has held, for this host's own tests: a refused hold leaves
    /// it as it was.
    #[cfg(feature = "testing")]
    holds: AtomicU64,
    #[cfg(feature = "testing")]
    hold: Mutex<Option<Arc<HoldState>>>,
    #[cfg(feature = "testing")]
    pause: Mutex<Option<Arc<PauseState>>>,
    #[cfg(feature = "testing")]
    held_pushes: Mutex<Option<Vec<HeldPush>>>,
}

impl std::fmt::Debug for ObservationLane {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ObservationLane")
            .field("private", &self.is_private())
            .field("privacy_epoch", &self.privacy_epoch())
            .field("native_wanted", &self.wants_native())
            .field("terminal_wanted", &self.wants_terminal())
            .field("capturing", &self.is_capturing())
            .finish_non_exhaustive()
    }
}

/// The two halves of a hold on the pump, for this host's own tests: a signal that the pump has
/// stopped at the hold, and the release.
#[cfg(feature = "testing")]
#[derive(Debug, Default)]
struct HoldState {
    parked: AtomicBool,
    released: AtomicBool,
}

/// Where a test stops the pump in the middle of one of its calls. For this host's own tests.
#[cfg(feature = "testing")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pause {
    /// A baseline that has given this many requests, before it hands over the next or ends.
    BaselineGiven(u64),
    /// An entry that has been handed to this binding, before it is offered to the next one.
    OfferedTo(BrokerBindingId),
    /// A replay that has given this many pieces, before it hands over the next or ends its step.
    ReplayGiven(u64),
    /// A snapshot that was asked of this binding and handled, before the next binding's is asked.
    SnapshotGiven(BrokerBindingId),
}

/// A pause a test set and the two halves of its hold: a signal that the pump has stopped there, and
/// the release.
#[cfg(feature = "testing")]
#[derive(Debug)]
struct PauseState {
    at: Pause,
    parked: AtomicBool,
    released: AtomicBool,
}

/// A hold on the pump at a [`Pause`]: the pump stops there until the hold is released. For this
/// host's own tests, the way a hold on the pump is.
#[cfg(feature = "testing")]
#[derive(Debug)]
pub struct PauseHold {
    state: Arc<PauseState>,
}

#[cfg(feature = "testing")]
impl PauseHold {
    /// Returns true once the pump has reached the pause and is waiting at it.
    #[must_use]
    pub fn parked(&self) -> bool {
        self.state.parked.load(Ordering::Acquire)
    }

    /// Lets the pump go on.
    pub fn release(&self) {
        self.state.released.store(true, Ordering::Release);
    }
}

#[cfg(feature = "testing")]
type HeldPush = (NativeFrame, u64, PrivacyMark);

/// A hold on the pushes of the frames the broker recorded a request for: while it lasts the lane is
/// pushed none of them, as when a producer is slow to push what the broker has recorded. For this
/// host's own tests.
#[cfg(feature = "testing")]
#[derive(Debug)]
pub struct PushHold {
    lane: Arc<ObservationLane>,
}

#[cfg(feature = "testing")]
impl PushHold {
    /// Returns how many pushes are held.
    #[must_use]
    pub fn held(&self) -> usize {
        self.lane
            .held_pushes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map_or(0, Vec::len)
    }

    /// Pushes what is held, in the order it was given, and lets later pushes through.
    pub fn release(&self) {
        let held = self
            .lane
            .held_pushes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        for (frame, at_ms, privacy) in held.into_iter().flatten() {
            let _pushed = self.lane.push_native_as(frame, at_ms, privacy);
        }
    }
}

/// A hold on the pump. While it is held the pump takes nothing off the lane. It is for this host's
/// own tests, the way a pause before a marker is.
#[cfg(feature = "testing")]
#[derive(Debug)]
pub struct PumpHold {
    state: Arc<HoldState>,
    lane: Arc<ObservationLane>,
}

#[cfg(feature = "testing")]
impl PumpHold {
    /// Returns true once the pump has reached the hold and is waiting at it.
    #[must_use]
    pub fn parked(&self) -> bool {
        self.state.parked.load(Ordering::Acquire)
    }

    /// Lets the pump go on.
    pub fn release(&self) {
        self.state.released.store(true, Ordering::Release);
        self.lane.nudge();
    }
}

impl Default for ObservationLane {
    fn default() -> Self {
        Self::new()
    }
}

impl ObservationLane {
    /// Builds an empty lane.
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: guard::Guarded::new(),
            wake: tokio::sync::Notify::new(),
            link_wake: tokio::sync::Notify::new(),
            native_wanted: AtomicBool::new(false),
            terminal_wanted: AtomicBool::new(false),
            retention: std::sync::atomic::AtomicU8::new(RetentionState::Retaining as u8),
            privacy_epoch: AtomicU64::new(0),
            capturing: AtomicBool::new(false),
            windows: Mutex::new(Windows::default()),
            #[cfg(feature = "testing")]
            after_extraction: crate::testing::Stall::default(),
            #[cfg(test)]
            before_window_lock: None,
            #[cfg(feature = "testing")]
            writer_gate: std::sync::atomic::AtomicU8::new(0),
            #[cfg(feature = "testing")]
            reports_dropped: AtomicBool::new(false),
            privacy_wake: tokio::sync::Notify::new(),
            #[cfg(feature = "testing")]
            runtime_told: std::sync::atomic::AtomicU8::new(0),
            #[cfg(feature = "testing")]
            documents_read: Mutex::new(BTreeMap::new()),
            #[cfg(feature = "testing")]
            holds: AtomicU64::new(0),
            #[cfg(feature = "testing")]
            hold: Mutex::new(None),
            #[cfg(feature = "testing")]
            pause: Mutex::new(None),
            #[cfg(feature = "testing")]
            held_pushes: Mutex::new(None),
        }
    }

    // -- producers ----------------------------------------------------------------------------

    /// Says which streams any binding takes now. A stream nobody takes costs a producer one load.
    pub fn set_wanted(&self, native: bool, terminal: bool) {
        self.native_wanted.store(native, Ordering::Release);
        self.terminal_wanted.store(terminal, Ordering::Release);
    }

    /// Returns true when some binding takes upstream frames.
    #[must_use]
    pub fn wants_native(&self) -> bool {
        self.native_wanted.load(Ordering::Acquire)
    }

    /// Returns true when some binding takes terminal output.
    #[must_use]
    pub fn wants_terminal(&self) -> bool {
        self.terminal_wanted.load(Ordering::Acquire)
    }

    /// Pushes one span of terminal output. Never waits, and copies nothing.
    #[cfg(any(test, feature = "testing"))]
    pub fn push_terminal(&self, bytes: &Arc<Vec<u8>>, at_ms: u64) -> Option<Pushed> {
        self.push_terminal_read(bytes, at_ms, false)
    }

    /// A private prefix stays private when the parser delivers the completed span.
    pub(crate) fn push_terminal_read(
        &self,
        bytes: &Arc<Vec<u8>>,
        at_ms: u64,
        private: bool,
    ) -> Option<Pushed> {
        if !self.wants_terminal() || bytes.is_empty() {
            return None;
        }
        let mut mark = self.privacy_mark();
        mark.private |= private;
        Some(self.push(
            Source::Terminal(Arc::clone(bytes)),
            bytes.len() as u64,
            at_ms,
            mark,
        ))
    }

    /// Pushes one upstream frame. Never waits.
    pub fn push_native(&self, frame: NativeFrame, at_ms: u64) -> Option<Pushed> {
        self.push_native_as(frame, at_ms, self.privacy_mark())
    }

    /// Preserve the original mark even when the offer waits after the broker records it.
    pub(super) fn push_native_as(
        &self,
        frame: NativeFrame,
        at_ms: u64,
        privacy: PrivacyMark,
    ) -> Option<Pushed> {
        if !self.wants_native() {
            return None;
        }
        #[cfg(feature = "testing")]
        if let Some(held) = self
            .held_pushes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_mut()
            && frame.recorded.is_some()
        {
            held.push((frame, at_ms, privacy));
            return Some(Pushed::Kept);
        }
        let bytes = frame.bytes.len() as u64;
        Some(self.push(Source::Native(frame), bytes, at_ms, privacy))
    }

    fn push(&self, source: Source, bytes: u64, at_ms: u64, privacy: PrivacyMark) -> Pushed {
        let cost = bytes.saturating_add(ENTRY_OVERHEAD_BYTES);
        let mut inner = self.inner.unchecked();
        let seq = inner.next_seq;
        inner.next_seq = inner.next_seq.saturating_add(1);
        let mut entry = Entry {
            seq,
            source,
            at_ms,
            private: !self.unchanged_since(privacy),
            epoch: privacy.epoch,
            cost,
            loss_before: LaneLoss::default(),
        };
        if cost > OBSERVATION_QUEUE_BYTES {
            inner.lose_new(&entry, true);
            drop(inner);
            self.wake.notify_one();
            return Pushed::Refused;
        }
        // The oldest ordinary entries go first, one at a time, until this one fits.
        while inner.held.saturating_add(cost) > OBSERVATION_QUEUE_BYTES {
            let Some(oldest) = inner.ordinary.pop_front() else {
                break;
            };
            inner.held = inner.held.saturating_sub(oldest.cost);
            inner.lose_waiting(oldest);
        }
        if inner.held.saturating_add(cost) > OBSERVATION_QUEUE_BYTES {
            // Only authoritative entries are left (or the pump's own), and none is evicted.
            // An ordinary entry that does not fit is lost; an authoritative one is refused. Both
            // are counted, and the broker's own record of the request is what stays.
            let refused = entry.is_authoritative();
            inner.lose_new(&entry, refused);
            drop(inner);
            self.wake.notify_one();
            return Pushed::Refused;
        }
        // What was lost since the newest entry that waits is older than this one.
        entry.loss_before = std::mem::take(&mut inner.tail_loss);
        inner.held = inner.held.saturating_add(cost);
        if entry.is_authoritative() {
            inner.authoritative.push_back(entry);
        } else {
            inner.ordinary.push_back(entry);
        }
        drop(inner);
        self.wake.notify_one();
        Pushed::Kept
    }

    // -- the pump -----------------------------------------------------------------------------

    /// Takes the oldest entry, in the order it was pushed, together with the losses older than it.
    /// The lane goes on counting the entry against its bound until [`Self::finish`].
    ///
    /// The loss and the entry are taken under one lock, so the loss is the pump's to apply before it
    /// offers the entry. Each loss goes with the first entry newer than it. The lane loses ordinary
    /// entries before it loses a request the upstream is waiting on, and refuses an entry larger
    /// than itself whatever waits, so something lost after a request was pushed is newer than the
    /// request: it is held back until the request has been taken, and comes with a later entry, or
    /// alone where none waits. What is lost after this call is newer than the entry taken.
    pub fn take(&self) -> Taken {
        let mut inner = self.inner.unchecked();
        let from_request = match (inner.ordinary.front(), inner.authoritative.front()) {
            (None, None) => {
                let loss = std::mem::take(&mut inner.tail_loss);
                return Taken {
                    loss: (!loss.is_empty()).then_some(loss),
                    entry: None,
                };
            }
            (Some(_), None) => false,
            (None, Some(_)) => true,
            (Some(ordinary), Some(request)) => request.seq < ordinary.seq,
        };
        let mut entry = if from_request {
            inner.authoritative.pop_front()
        } else {
            inner.ordinary.pop_front()
        };
        let loss = entry
            .as_mut()
            .map(|entry| std::mem::take(&mut entry.loss_before))
            .filter(|loss| !loss.is_empty());
        if entry.is_some() {
            inner.in_flight_entries = inner.in_flight_entries.saturating_add(1);
        }
        Taken { loss, entry }
    }

    /// Says the pump has finished with the entry it took.
    pub fn finish(&self, entry: &Entry) {
        let mut inner = self.inner.unchecked();
        inner.held = inner.held.saturating_sub(entry.cost);
        inner.in_flight_entries = inner.in_flight_entries.saturating_sub(1);
    }

    /// Waits until something may have been pushed, or a binding's silence or retry may be over.
    pub async fn idle(&self, at_most: Option<Duration>) {
        match at_most {
            Some(wait) => {
                let _elapsed = tokio::time::timeout(wait, self.wake.notified()).await;
            }
            None => self.wake.notified().await,
        }
    }

    /// Wakes the pump.
    pub fn nudge(&self) {
        self.wake.notify_one();
    }

    /// Returns the lane's account of what it has lost, since it began.
    #[must_use]
    pub fn account(&self) -> Account {
        self.inner.unchecked().account
    }

    /// Returns how many bytes the lane is counting against its bound.
    #[must_use]
    pub fn held_bytes(&self) -> u64 {
        self.inner.unchecked().held
    }

    /// Returns how many entries are waiting, authoritative ones included.
    #[must_use]
    pub fn waiting(&self) -> usize {
        let inner = self.inner.unchecked();
        inner.ordinary.len() + inner.authoritative.len()
    }

    // -- the views ----------------------------------------------------------------------------

    /// Returns the connection to the plugin runtime that the link holds now, which a registration
    /// made on it is made ready under ([`Self::set_ready`]).
    #[must_use]
    pub fn connection(&self) -> u64 {
        self.inner.unchecked().connection
    }

    /// Makes a binding ready to be offered anything, its component registered afresh on
    /// `connection`, which [`Self::connection`] returned before the registration began.
    ///
    /// A component registered on a connection holds only what it was handed on it, and a component
    /// handed something made in privacy mode is marked when it is handed it ([`Self::expose`]),
    /// before the registration has ended or after. So a mark made on an earlier connection goes,
    /// since the component it described went with that connection, and a mark made on this one
    /// stays, whenever in the registration it was made: the component may already hold what it was
    /// handed.
    ///
    /// The component starts from the live point: what the window holds of older entries is not owed
    /// to it.
    ///
    /// `number` is the registration number the client minted for the registration the link made the
    /// binding ready under. The returned ticket carries it.
    pub fn set_ready(
        &self,
        binding: BrokerBindingId,
        connection: u64,
        number: RegistrationNo,
    ) -> Ticket {
        let mut inner = self.inner.unchecked();
        let next = inner.next_seq;
        if inner
            .marks
            .get(&binding)
            .is_some_and(|made| *made < connection)
        {
            inner.marks.remove(&binding);
        }
        let view = inner
            .views
            .entry(binding)
            .or_insert_with(|| View::new(number));
        view.number = number;
        view.ready = true;
        view.connection = connection;
        view.silent_until = None;
        view.silence = None;
        view.snapshot_retry = None;
        view.ready_from = next;
        drop(inner);
        if self.is_capturing() {
            self.window_table().start_over(binding, next);
        }
        self.wake.notify_one();
        Ticket { binding, number }
    }

    /// Returns true when the binding has been ready before, so that a registration of it now is a
    /// component that starts again and not a first one. A view is made when a binding first becomes
    /// ready and kept, ready or not, until the lane forgets it ([`Self::forget`]).
    #[must_use]
    pub fn has_been_ready(&self, binding: BrokerBindingId) -> bool {
        self.inner.unchecked().views.contains_key(&binding)
    }

    /// Makes a binding whose component started again ready, owed what the broker holds for it.
    ///
    /// The component holds nothing, so what the view says it has missed is not owed a snapshot: the
    /// loss and its note are cleared and the numbers met, and what is taken off the lane from now
    /// until the baseline is given is counted in the outage, not as a loss. The entries pushed
    /// before this call are older than the component's view and are passed over
    /// ([`Self::offerable`]); the first entry at or after it waits for the baseline
    /// ([`Self::rebuilds_due`]). The outage the view holds is kept: it began when the runtime was
    /// lost. `decode_queued` and `decode_full` are how many pending requests were queued to be
    /// decoded again for the component, and how many could not be queued. `number` is as for
    /// [`Self::set_ready`], and the returned ticket carries it.
    pub fn set_ready_for_rebuild(
        &self,
        binding: BrokerBindingId,
        connection: u64,
        number: RegistrationNo,
        decode_queued: u64,
        decode_full: u64,
    ) -> Ticket {
        let mut inner = self.inner.unchecked();
        let next = inner.next_seq;
        if inner
            .marks
            .get(&binding)
            .is_some_and(|made| *made < connection)
        {
            inner.marks.remove(&binding);
        }
        let view = inner
            .views
            .entry(binding)
            .or_insert_with(|| View::new(number));
        // A replay that did not finish: what was passed over meanwhile was not given to the new
        // component, and is told.
        if let Some(replay) = view.replay.take() {
            view.outage.passed.absorb(replay.during.passed);
            view.outage.terminal.absorb(replay.during.terminal);
            view.outage.dropped.absorb(replay.during.dropped);
        }
        view.number = number;
        view.ready = true;
        view.rebuild_owed = true;
        view.connection = connection;
        view.silent_until = None;
        view.silence = None;
        view.snapshot_retry = None;
        view.ready_from = next;
        view.snapshot_through = view.lost_seq;
        view.loss_note = None;
        view.outage.decode_queued = decode_queued;
        view.outage.decode_full = decode_full;
        drop(inner);
        // A fresh instance is built from the broker's records at `next`: no state held for the
        // binding, and nothing the window holds below it, is of any use to it.
        if self.is_capturing() {
            self.window_table().start_over(binding, next);
        }
        self.wake.notify_one();
        Ticket { binding, number }
    }

    /// Counts an entry that was not offered to a binding whose component was not given it because
    /// the plugin runtime was away, or because its baseline is still owed, by its payload bytes.
    fn count_passed(view: &mut View, entry: &Entry) {
        let payload = entry.cost.saturating_sub(ENTRY_OVERHEAD_BYTES);
        // A replay sends what the window holds, this entry too: it is told only if the replay ends
        // without holding.
        let outage = view
            .replay
            .as_mut()
            .map_or(&mut view.outage, |replay| &mut replay.during);
        match entry.source {
            Source::Native(_) => outage.passed.add(payload),
            Source::Terminal(_) => outage.terminal.add(payload),
        }
    }

    /// Records what the lane dropped for a binding, in one section: the window's hole for each
    /// source, and then the binding's own part. A binding whose component is not given what the
    /// lane dropped, because the plugin runtime is away or because its baseline is still owed,
    /// holds nothing of it: the loss is counted in its outage, and no snapshot is owed. Any other
    /// binding that has a view is owed one, and the loss is recorded on it once, whatever its
    /// sources, under one note. Returns true where the loss was recorded on a view, and the binding
    /// is to be told; false where it was counted in the outage, and where the binding has no view.
    pub fn dropped(&self, binding: BrokerBindingId, parts: &[(Stream, Tally)]) -> bool {
        let mut inner = self.inner.unchecked();
        for &(stream, loss) in parts {
            self.lose_to_window(binding, stream, loss);
        }
        let Some(view) = inner.views.get_mut(&binding) else {
            return false;
        };
        if !view.ready || view.rebuild_owed || view.replay.is_some() {
            let lost = total_of(parts);
            let dropped = view
                .replay
                .as_mut()
                .map_or(&mut view.outage.dropped, |replay| {
                    &mut replay.during.dropped
                });
            dropped.events = dropped.events.saturating_add(lost.events);
            dropped.bytes = dropped.bytes.saturating_add(
                lost.bytes
                    .saturating_sub(lost.events.saturating_mul(ENTRY_OVERHEAD_BYTES)),
            );
            return false;
        }
        Self::record_loss(view, dropped_note(parts));
        drop(inner);
        self.wake.notify_one();
        true
    }

    /// Returns the bindings that are ready, owed their baseline and not passed over for a while, each
    /// as the ticket of the registration it is owed to, when the pump holds `entry` (the sequence
    /// number of the entry it took, where it took one): a baseline is read only after every entry
    /// older than the component's view has been taken and counted, and before the first entry at or
    /// after it is offered.
    #[must_use]
    pub fn rebuilds_due(&self, entry: Option<u64>, now: Instant) -> Vec<Ticket> {
        self.inner
            .unchecked()
            .views
            .iter()
            .filter(|(_, view)| view.ready && view.rebuild_owed && !view.is_silent(now))
            .filter(|(_, view)| entry.is_none_or(|seq| seq >= view.ready_from))
            .map(|(binding, view)| Ticket {
                binding: *binding,
                number: view.number,
            })
            .collect()
    }

    /// Returns true while a baseline is owed to the registration the ticket names: the registration
    /// is the current one and still owed it. A baseline that began on one registration is given to
    /// that registration's component and to no other.
    #[must_use]
    pub fn rebuild_owed_on(&self, ticket: &Ticket) -> bool {
        self.inner
            .with_current(ticket, |section| {
                let view = section.view()?;
                Some(view.rebuild_owed)
            })
            .unwrap_or(false)
    }

    /// Ends the baseline owed to the registration the ticket names: it is offered what is recorded
    /// from `boundary` on, and the outage is handed back to be told. `number` is the registration
    /// number of the baseline's last call to the client, or the ticket's where it made none. Returns
    /// nothing where the baseline is not owed to that registration: the component the baseline was
    /// given to is gone, and its replacement is still owed its own.
    pub fn finish_rebuild(
        &self,
        ticket: &Ticket,
        number: RegistrationNo,
        boundary: u64,
    ) -> Option<Outage> {
        if number != ticket.number {
            return None;
        }
        self.inner.with_current(ticket, |section| {
            let view = section.view().filter(|view| view.rebuild_owed)?;
            view.rebuild_owed = false;
            view.recorded_from = boundary;
            Some(std::mem::take(&mut view.outage))
        })
    }

    /// Returns true when the binding may be offered something now.
    #[must_use]
    pub fn is_ready(&self, binding: BrokerBindingId) -> bool {
        self.inner
            .unchecked()
            .views
            .get(&binding)
            .is_some_and(|view| view.ready)
    }

    /// Makes every binding not ready: the plugin runtime is gone.
    pub fn all_not_ready(&self) {
        for view in self.inner.unchecked().views.values_mut() {
            view.ready = false;
            view.silent_until = None;
        }
    }

    /// Forgets a binding's view, its window and the state held for it. Its mark stays: see
    /// [`Self::forget_unwanted`].
    pub fn forget(&self, binding: BrokerBindingId) {
        self.inner.unchecked().views.remove(&binding);
        self.window_table().forget(binding);
    }

    /// Forgets a binding's view, its window and the state held for it, where the registration the
    /// ticket names is the current one: the runtime disabled its component, and a newer registration
    /// of the binding is not forgotten for it.
    pub fn forget_for(&self, ticket: &Ticket) {
        self.inner.with_current(ticket, |section| {
            section.forget();
            self.window_table().forget(ticket.binding);
            Some(())
        });
    }

    /// Forgets the view, the window and the held state of every binding that is not in `wanted`: a
    /// binding that ended while the plugin runtime was lost is not unbound by anything else.
    ///
    /// A mark made on an earlier connection of a binding that is not wanted goes with it. One made
    /// on this connection stays, for the binding may be registered again on it.
    pub fn forget_unwanted(&self, wanted: &std::collections::BTreeSet<BrokerBindingId>) {
        let mut inner = self.inner.unchecked();
        let connection = inner.connection;
        inner
            .marks
            .retain(|binding, made| wanted.contains(binding) || *made >= connection);
        inner.views.retain(|binding, _| wanted.contains(binding));
        drop(inner);
        self.window_table().retain(wanted);
    }

    /// Returns a copy of a binding's view.
    #[must_use]
    pub fn view(&self, binding: BrokerBindingId) -> Option<View> {
        self.inner.unchecked().views.get(&binding).cloned()
    }

    /// Records a loss for the registration the ticket names, which is ready: the component has
    /// missed something and is owed a fresh snapshot. Returns the loss number, and nothing where
    /// the registration is not the current one.
    pub fn lose(&self, ticket: &Ticket, what: String) -> Option<u64> {
        let seq = self.inner.with_current(ticket, |section| {
            Some(Self::record_loss(section.view()?, what))
        })?;
        self.wake.notify_one();
        Some(seq)
    }

    /// Records one loss on a view and returns its number.
    fn record_loss(view: &mut View, what: String) -> u64 {
        view.lost_seq = view.lost_seq.saturating_add(1);
        view.loss_note = Some(what);
        view.lost_seq
    }

    /// Records that a snapshot requested for loss number `through` has been answered, and returns
    /// what the component last missed, for the note a person reads. `number` is the registration
    /// number the client answered under: nothing is recorded, and nothing is returned, where it is
    /// not the ticket's, or the ticket's registration is not the current one.
    pub fn snapshot_answered(
        &self,
        ticket: &Ticket,
        number: RegistrationNo,
        through: u64,
    ) -> Option<String> {
        if number != ticket.number {
            return None;
        }
        self.inner.with_current(ticket, |section| {
            let view = section.view()?;
            view.snapshot_through = view.snapshot_through.max(through);
            view.snapshot_retry = None;
            view.loss_note.clone()
        })
    }

    /// Records that a snapshot could not be asked for, and leaves the binding alone for a while
    /// that grows with each failure. `number` is the registration number the client failed under,
    /// or the ticket's where no call was made: nothing is recorded where it is not the ticket's, or
    /// the ticket's registration is not the current one.
    pub fn snapshot_failed(&self, ticket: &Ticket, number: RegistrationNo, now: Instant) {
        if number != ticket.number {
            return;
        }
        self.inner.with_current(ticket, |section| {
            let view = section.view()?;
            let wait = view.snapshot_retry.unwrap_or(SNAPSHOT_RETRY);
            view.silent_until = Some(now + wait);
            view.snapshot_retry = Some(wait.saturating_mul(2).min(LONGEST_SNAPSHOT_RETRY));
            Some(())
        });
    }

    /// Records that a call to the plugin runtime for the registration the ticket names ran out its
    /// deadline, and passes the binding over for a while that grows with each failure. Nothing is
    /// recorded where that registration is not the current one.
    pub fn go_silent(&self, ticket: &Ticket, now: Instant) {
        self.inner.with_current(ticket, |section| {
            let view = section.view()?;
            let wait = view.silence.unwrap_or(SILENCE);
            view.silent_until = Some(now + wait);
            view.silence = Some(wait.saturating_mul(2).min(LONGEST_SILENCE));
            Some(())
        });
    }

    /// Records that a call for the registration the ticket names was answered, which ends a
    /// silence. Nothing is recorded where that registration is not the current one.
    pub fn answered(&self, ticket: &Ticket) {
        self.inner.with_current(ticket, |section| {
            section.view()?.silence = None;
            Some(())
        });
    }

    /// Returns the bindings that are ready and owed a snapshot now, each with its ticket and the
    /// loss number it is owed the snapshot for.
    #[must_use]
    pub fn owing(&self, now: Instant) -> Vec<Owed> {
        self.inner
            .unchecked()
            .views
            .iter()
            .filter(|(_, view)| view.ready && !view.is_silent(now))
            .filter_map(|(binding, view)| {
                view.owes().map(|through| Owed {
                    ticket: Ticket {
                        binding: *binding,
                        number: view.number,
                    },
                    through,
                })
            })
            .collect()
    }

    /// Returns true while the registration the ticket names is the current one and is owed a
    /// snapshot for loss number `through`: it has no replay and owes no baseline, the loss number
    /// the snapshot is owed for is `through` still, and it is not passed over for a time. The pump
    /// asks before it waits for the client's writes and again right before it asks for the snapshot.
    #[must_use]
    pub fn snapshot_due(&self, ticket: &Ticket, through: u64) -> bool {
        let now = Instant::now();
        self.inner
            .with_current(ticket, |section| {
                let view = section.view()?;
                Some(
                    view.replay.is_none()
                        && !view.rebuild_owed
                        && view.owes() == Some(through)
                        && !view.is_silent(now),
                )
            })
            .unwrap_or(false)
    }

    /// Returns how long until the soonest ready binding that owes a snapshot, or is passed over for
    /// a time, may be asked again, where any is.
    #[must_use]
    pub fn next_due(&self, now: Instant) -> Option<Duration> {
        self.inner
            .unchecked()
            .views
            .values()
            .filter(|view| view.ready)
            .filter_map(|view| view.silent_until)
            .filter(|until| *until > now)
            .map(|until| until.saturating_duration_since(now))
            .min()
    }

    /// Marks that a component is about to be handed something made in privacy mode, or while it
    /// stood, before the hand-over, so that an answer that does not come back cannot leave the
    /// component holding it unmarked. The connection the component is on is marked too
    /// ([`Self::words_withheld`]): the pump may have read what it needed before the link made that
    /// connection, so that privacy mode having stood on it is not the only way it can be handed
    /// something made in privacy mode.
    ///
    /// The call writes only to the per-binding marks and gives the binding no view. The mark carries
    /// the connection the lane holds when it is made, so a caller that holds an older connection
    /// stamps the newer one. A hand-over that comes before the component is registered is marked
    /// too, and the mark stays when the binding's view is forgotten ([`Self::forget`]).
    pub fn expose(&self, binding: BrokerBindingId, made_in_privacy: bool) {
        if !(made_in_privacy || self.is_private()) {
            return;
        }
        let mut inner = self.inner.unchecked();
        inner.words_tainted = true;
        let connection = inner.connection;
        inner.marks.insert(binding, connection);
    }

    /// Returns true when the binding's component was handed something made in privacy mode, or while
    /// it stood, on the connection it is registered on.
    #[must_use]
    pub fn is_marked(&self, binding: BrokerBindingId) -> bool {
        self.inner.unchecked().marks.contains_key(&binding)
    }

    /// Returns the number privacy mode's changes have reached.
    #[must_use]
    pub fn privacy_epoch(&self) -> u64 {
        self.privacy_epoch.load(Ordering::Acquire)
    }

    /// Reads where privacy mode stands, to be put to [`Self::unchanged_since`] later.
    ///
    /// The number is read before the flag, so a change that lands between the two reads is seen
    /// by [`Self::unchanged_since`] as a change.
    #[must_use]
    pub fn privacy_mark(&self) -> PrivacyMark {
        let epoch = self.privacy_epoch();
        PrivacyMark {
            private: self.is_private(),
            epoch,
        }
    }

    /// Returns true when privacy mode was off at `mark` and has been neither turned on nor turned
    /// off since, so that something taken in at `mark` and recorded now was not made in privacy
    /// mode.
    #[must_use]
    pub fn unchanged_since(&self, mark: PrivacyMark) -> bool {
        !mark.private && self.privacy_epoch() == mark.epoch && !self.is_private()
    }

    // -- privacy mode -------------------------------------------------------------------------

    /// Says whether privacy mode is on. Observation for live use goes on under it, and the lane
    /// keeps nothing derived from it beyond the entries waiting, which the pump takes off in bounded
    /// time.
    pub fn set_private(&self, private: bool) {
        self.set_retention(if private {
            RetentionState::Private
        } else {
            RetentionState::Retaining
        });
    }

    pub(crate) fn suspend_retention(&self) {
        self.set_retention(RetentionState::Suspended);
    }

    fn set_retention(&self, state: RetentionState) {
        let mut inner = self.inner.unchecked();
        if self.retention.swap(state as u8, Ordering::AcqRel) != state as u8 {
            self.privacy_epoch.fetch_add(1, Ordering::AcqRel);
            self.privacy_wake.notify_one();
        }
        if state != RetentionState::Retaining {
            inner.words_tainted = true;
        }
    }

    pub(super) fn retention(&self) -> RetentionState {
        match self.retention.load(Ordering::Acquire) {
            v if v == RetentionState::Retaining as u8 => RetentionState::Retaining,
            v if v == RetentionState::Private as u8 => RetentionState::Private,
            _ => RetentionState::Suspended,
        }
    }

    pub(crate) fn retention_suspended(&self) -> bool {
        self.retention() == RetentionState::Suspended
    }

    /// Returns true while privacy mode is on or retention is suspended.
    #[must_use]
    pub fn is_private(&self) -> bool {
        self.retention() != RetentionState::Retaining
    }

    /// Waits until privacy mode may have been turned on or off since the last wait returned.
    ///
    /// A change that comes first is kept until it is waited for.
    pub async fn privacy_changed(&self) {
        self.privacy_wake.notified().await;
    }

    /// Records what the plugin runtime has acknowledged being told about privacy mode on the
    /// connection the link holds, or that it has been told nothing. For this host's own tests.
    #[cfg(feature = "testing")]
    pub fn runtime_was_told(&self, private: Option<bool>) {
        self.runtime_told.store(
            private.map_or(0, |private| if private { 2 } else { 1 }),
            Ordering::Release,
        );
    }

    /// Returns what the plugin runtime has acknowledged being told about privacy mode on the
    /// connection the link holds, where it has acknowledged anything. For this host's own tests.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn runtime_told(&self) -> Option<bool> {
        match self.runtime_told.load(Ordering::Acquire) {
            0 => None,
            told => Some(told == 2),
        }
    }

    /// Says that the link has made a connection to the plugin runtime. Nothing a connection before
    /// it said can be read from this one, so the words the runtime gives on it are withheld only if
    /// privacy mode is on now ([`Self::words_withheld`]).
    pub fn began_connection(&self) {
        let mut inner = self.inner.unchecked();
        inner.connection += 1;
        inner.words_tainted = self.is_private();
        #[cfg(feature = "testing")]
        self.documents_read
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }

    /// Records that the link read a document of a binding from the runtime. For this host's own
    /// tests.
    #[cfg(feature = "testing")]
    pub fn document_was_read(&self, binding: BrokerBindingId, document: u64) {
        let mut read = self
            .documents_read
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let highest = read.entry(binding).or_insert(0);
        *highest = (*highest).max(document);
    }

    /// Returns the highest document number the link has read for a binding on the connection it
    /// holds. For this host's own tests.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn highest_document_read(&self, binding: BrokerBindingId) -> Option<u64> {
        self.documents_read
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&binding)
            .copied()
    }

    /// Says whether the words the plugin runtime gives, in a fault and in the reason it disabled a
    /// component, must not be kept.
    ///
    /// They are withheld once privacy mode has been on at any time since the connection that carries
    /// them was made, or a component on it has been handed something made in privacy mode
    /// ([`Self::expose`]), and until the link makes another. What decides it is the connection and
    /// not the notice: any component on it may have been handed something while privacy mode stood, by
    /// an observation or an action, and the words can be made of what a component was
    /// handed. Every notice about every component on the connection is withheld, however many wait
    /// and however late each is read, and a notice of an earlier connection cannot be read from a
    /// later one.
    #[must_use]
    pub fn words_withheld(&self) -> bool {
        self.inner.unchecked().words_tainted
    }

    /// Returns how many entries the pump has taken and not finished with.
    #[must_use]
    pub fn in_flight(&self) -> u64 {
        self.inner.unchecked().in_flight_entries
    }

    // -- the windows --------------------------------------------------------------------------

    fn window_table(&self) -> std::sync::MutexGuard<'_, Windows> {
        #[cfg(test)]
        if let Some(change) = self.before_window_lock {
            change(self);
        }
        self.windows
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Returns whether the host's writer is open for this worker: the shipped constant
    /// ([`kr_protocol::retained::replay_writer_open`]), or what a test says in its place.
    #[must_use]
    pub fn writer_open(&self) -> bool {
        #[cfg(feature = "testing")]
        match self.writer_gate.load(Ordering::Acquire) {
            1 => return false,
            2 => return true,
            _ => {}
        }
        kr_protocol::retained::replay_writer_open()
    }

    /// Says what the host's writer gate is for this lane's own tests, in place of the shipped
    /// constant, or the constant again where `open` is none.
    #[cfg(feature = "testing")]
    pub fn set_writer_open_for_tests(&self, open: Option<bool>) {
        self.writer_gate.store(
            match open {
                None => 0,
                Some(false) => 1,
                Some(true) => 2,
            },
            Ordering::Release,
        );
    }

    /// Has the lane drop what the host reports it consumed, or take it again, for this lane's own
    /// tests: a replay is then never proved.
    #[cfg(feature = "testing")]
    pub fn set_reports_dropped_for_tests(&self, dropped: bool) {
        self.reports_dropped.store(dropped, Ordering::Release);
    }

    /// Says what the link's connection to the plugin runtime speaks now: `four` when it is the
    /// fourth protocol. The lane records only on a session that can replay, a connection over the
    /// fourth protocol to a host whose writer is open. A session that cannot replay holds no
    /// window: what was recorded is dropped, since nothing would read it.
    pub fn session_changed(&self, four: bool) {
        let capturing = four && self.writer_open();
        if self.capturing.swap(capturing, Ordering::AcqRel) && !capturing {
            self.window_table().clear();
        }
    }

    /// Returns true while the session can replay and the lane records.
    #[must_use]
    pub fn is_capturing(&self) -> bool {
        self.capturing.load(Ordering::Acquire)
    }

    /// Records an entry in the window of a binding that would be offered it, and returns the handle
    /// each piece of it must be offered under, so that the entry has one name for good.
    ///
    /// Nothing is recorded where the session cannot replay, and nothing under privacy mode: an entry
    /// made in privacy mode, or taken while it stands, is a hole. Returns nothing where nothing is
    /// recorded, and the entry is then offered under handles of its own.
    pub fn capture(
        &self,
        binding: BrokerBindingId,
        entry: &Entry,
        fresh: impl Fn() -> Option<SourceEventHandle>,
    ) -> Option<Vec<SourceEventHandle>> {
        if !self.is_capturing() {
            return None;
        }
        let handles = super::window::mint(entry, fresh)?;
        // Removal takes this same lock. A capture that follows it must see the new
        // generation, even if privacy mode has already ended. Only read atomics here.
        let mut windows = self.window_table();
        if !self.is_capturing() {
            return None;
        }
        let recordable =
            !entry.private && !self.is_private() && entry.epoch == self.privacy_epoch();
        windows.capture(binding, entry, handles.clone(), recordable);
        Some(handles)
    }

    /// Records what the lane lost of one source for a binding as a hole, bounded by the sequence
    /// numbers of the entries the loss counts. Records nothing where the session cannot replay.
    pub fn lose_to_window(&self, binding: BrokerBindingId, stream: Stream, loss: Tally) {
        if self.is_capturing() && loss.events > 0 {
            self.window_table().lose(binding, stream, loss);
        }
    }

    /// Holds the state of the registration the ticket was made for, taken with the cursor it
    /// carries, and trims the window to what the state covers. Nothing is held on a session that
    /// cannot replay, nothing under privacy mode, nothing asked for before a change of it, nothing
    /// for a registration that is no longer the current one, and nothing from a component that was
    /// handed something made in privacy mode. Returns false where nothing was held: the state held
    /// before then stays, and nothing is trimmed.
    pub fn hold(&self, checkpoint: &CheckpointTicket, held: Held) -> bool {
        // Read under the lock the fence takes, so that a fence is either before this or after it.
        self.inner
            .with_current(&checkpoint.ticket, |section| {
                if !self.is_capturing()
                    || self.is_private()
                    || self.privacy_epoch() != checkpoint.epoch
                    || section.marked()
                {
                    return None;
                }
                let held = self.window_table().hold(checkpoint.ticket.binding, held);
                #[cfg(feature = "testing")]
                if held {
                    self.holds.fetch_add(1, Ordering::AcqRel);
                }
                held.then_some(())
            })
            .is_some()
    }

    /// Returns how many states [`Self::hold`] has held. For this host's own tests.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn holds(&self) -> u64 {
        self.holds.load(Ordering::Acquire)
    }

    /// Returns the state held for a binding and where it is restored at, where it was taken under
    /// this package and this generation and the window holds every entry above it with no hole. A
    /// state that cannot be completed is dropped, and its anchors with it. The state stays held
    /// otherwise: a second loss of the runtime, during a replay, finds it.
    pub fn restore_of(
        &self,
        binding: BrokerBindingId,
        package_digest: kr_protocol::scalars::Digest256,
        generation: u64,
    ) -> Result<Restorable, NoRestore> {
        self.window_table()
            .restore_of(binding, package_digest, generation)
    }

    /// Returns where a replay of a binding's held state starts.
    #[must_use]
    pub fn replay_start(&self, binding: BrokerBindingId) -> Progress {
        self.window_table().replay_start(binding)
    }

    // Validate a step already held by the pump without extracting or
    // charging the same payload a second time.
    pub(crate) fn replay_intact(&self, binding: BrokerBindingId) -> bool {
        self.window_table().replay_window(binding).is_ok()
    }

    /// Returns the next pieces of a replay of a binding's held state, and moves `progress` past
    /// them: see [`Windows::replay_step`]. Fails where the window can no longer vouch for the
    /// replay, and the binding then takes the fresh-instance path.
    pub fn replay_step(
        &self,
        binding: BrokerBindingId,
        progress: &mut Progress,
        limit: u64,
    ) -> Result<ReplayStep, Broken> {
        let step = self.window_table().replay_step(binding, progress, limit)?;
        #[cfg(feature = "testing")]
        self.after_extraction.stand();
        Ok(step)
    }

    /// Pause the next replay after it releases the window lock and before the pump receives it.
    #[cfg(feature = "testing")]
    pub fn pause_extracted_replay(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        self.after_extraction.arm_blocking()
    }

    /// Drops the state held for a binding and its anchors: the next recovery starts from the
    /// baseline, and the next checkpoint starts a line of its own.
    pub fn dispose_held(&self, binding: BrokerBindingId) {
        self.window_table().dispose_held(binding);
    }

    /// Returns how many states are held, and their bytes.
    #[must_use]
    pub fn states_held(&self) -> (usize, u64) {
        self.window_table().states()
    }

    /// Returns what a binding's window holds now, for the reader and for the cases that look at it.
    #[must_use]
    pub fn window_of(&self, binding: BrokerBindingId) -> Option<WindowView> {
        let windows = self.window_table();
        let window = windows.of(binding)?;
        Some(WindowView {
            kept: window
                .kept()
                .map(|kept| (kept.entry.seq(), kept.stream_kept(), kept.handles.clone()))
                .collect(),
            holes: window.holes().to_vec(),
            charged: window.charged(),
            native_anchor: window.anchor(Stream::Native).cloned(),
            terminal_anchor: window.anchor(Stream::Terminal).cloned(),
        })
    }

    /// Returns the bytes every window is charged, and the batches in flight beside them.
    #[must_use]
    pub fn window_bytes(&self) -> (u64, u64) {
        let windows = self.window_table();
        (windows.charged_to_windows(), windows.batch_bytes())
    }

    /// Charges a batch of `bytes` that the pump holds in flight, beside the windows, until the
    /// returned guard is dropped. When the charge pushes the total over the windows' budget the
    /// windows give way, never the batch.
    #[must_use]
    pub fn begin_batch(&self, bytes: u64) -> Batch {
        let mut windows = self.window_table();
        let batch = Batch::new(windows.batch_counter(), bytes);
        windows.fit_total();
        batch
    }

    /// Empties every window, which privacy mode does when it is turned on, and returns how many
    /// entries and bytes they held.
    pub fn remove_windows(&self) -> (u64, u64) {
        self.window_table().clear()
    }

    /// Returns the bytes of the batches the pump holds in flight.
    #[must_use]
    pub fn batches_in_flight(&self) -> u64 {
        self.window_table().batch_bytes()
    }

    // -- checkpoints and replays --------------------------------------------------------------

    /// Records that something was offered to the registration the ticket names, which is one more
    /// thing its state holds that has not been taken. Whether it was made in privacy mode is marked
    /// before the hand-over ([`Self::expose`]), not here. Nothing is recorded where that
    /// registration is not the current one.
    pub fn offered(&self, ticket: &Ticket, now: Instant) {
        let first = self.inner.with_current(ticket, |section| {
            let view = section.view()?;
            let first = view.offered_since_checkpoint == 0;
            view.offered_since_checkpoint = view.offered_since_checkpoint.saturating_add(1);
            view.last_offer = Some(now);
            Some(first)
        });
        if first == Some(true) {
            self.link_wake.notify_one();
        }
    }

    /// Waits until a binding that had been offered nothing since its state was last asked for is
    /// offered something, or a binding is to be reset: the time the link's next step falls due
    /// changes.
    pub async fn until_state_is_owed(&self) {
        self.link_wake.notified().await;
    }

    /// Whether a binding's state may be taken: it is ready, owed neither a baseline nor a replay,
    /// has been offered something since the last attempt, and its component was handed nothing
    /// made in privacy mode.
    fn may_checkpoint(inner: &Inner, binding: &BrokerBindingId, view: &View) -> bool {
        view.ready
            && view.replay.is_none()
            && !view.rebuild_owed
            && view.offered_since_checkpoint > 0
            && !inner.marks.contains_key(binding)
    }

    /// Returns the bindings whose state is due: events have been offered since the last attempt,
    /// and the binding has been quiet for [`QUIET_BEFORE_CHECKPOINT`] or the last attempt is
    /// [`CHECKPOINT_EVERY`] old. Nothing is due while privacy mode stands or the session cannot
    /// replay.
    #[must_use]
    pub fn checkpoint_due(&self, now: Instant) -> Vec<BrokerBindingId> {
        if self.is_private() || !self.is_capturing() {
            return Vec::new();
        }
        let inner = self.inner.unchecked();
        inner
            .views
            .iter()
            .filter(|(binding, view)| Self::may_checkpoint(&inner, binding, view))
            .filter(|(_, view)| {
                let quiet = view
                    .last_offer
                    .is_none_or(|at| now.saturating_duration_since(at) >= QUIET_BEFORE_CHECKPOINT);
                let old = view
                    .last_checkpoint_attempt
                    .is_none_or(|at| now.saturating_duration_since(at) >= CHECKPOINT_EVERY);
                quiet || old
            })
            .map(|(binding, _)| *binding)
            .collect()
    }

    /// Returns how long until some binding is due its state, where one is.
    #[must_use]
    pub fn next_checkpoint(&self, now: Instant) -> Option<Duration> {
        if self.is_private() || !self.is_capturing() {
            return None;
        }
        let inner = self.inner.unchecked();
        inner
            .views
            .iter()
            .filter(|(binding, view)| Self::may_checkpoint(&inner, binding, view))
            .map(|(_, view)| {
                let quiet_at = view.last_offer.map(|at| at + QUIET_BEFORE_CHECKPOINT);
                let old_at = view.last_checkpoint_attempt.map(|at| at + CHECKPOINT_EVERY);
                let due = match (quiet_at, old_at) {
                    (Some(quiet), Some(old)) => quiet.min(old),
                    (Some(at), None) | (None, Some(at)) => at,
                    (None, None) => now,
                };
                due.saturating_duration_since(now)
            })
            .min()
    }

    /// Begins asking the component of `binding` for its state, registered under `no`: records that
    /// the state was asked for, whatever comes of it, and returns the ticket to hold it under.
    /// Returns nothing, and records nothing, where the state is not to be asked for: the binding is
    /// not ready under `no`, its state is not due ([`Self::checkpoint_due`]), privacy mode stands, or
    /// the session cannot replay. All of it is read in one section, so that a state is asked for
    /// only from the registration the link holds, and the ticket carries the privacy epoch the
    /// section read.
    pub fn begin_checkpoint(
        &self,
        binding: BrokerBindingId,
        no: RegistrationNo,
        now: Instant,
    ) -> Option<CheckpointTicket> {
        let mut inner = self.inner.unchecked();
        // Read under the lock the fence takes, so that a fence is either before this or after it.
        if self.is_private() || !self.is_capturing() {
            return None;
        }
        let epoch = self.privacy_epoch();
        let due = inner
            .views
            .get(&binding)
            .is_some_and(|view| view.number == no && Self::may_checkpoint(&inner, &binding, view));
        if !due {
            return None;
        }
        let view = inner.views.get_mut(&binding)?;
        view.offered_since_checkpoint = 0;
        view.last_checkpoint_attempt = Some(now);
        Some(CheckpointTicket {
            ticket: Ticket {
                binding,
                number: no,
            },
            epoch,
        })
    }

    /// Makes a binding whose component was restored from its held state ready, owed the replay of
    /// what the window holds above the state.
    ///
    /// The component holds its state, so the losses the view records are not owed a snapshot: what
    /// the worker failed to hand it is in the window, above the state, and the replay sends it. The
    /// window keeps its entries, and what the worker passes over until the replay is proved is
    /// counted apart ([`Replay::during`]). `decode_queued` and `decode_full` are as for
    /// [`Self::set_ready_for_rebuild`], and so is `number`; the returned ticket carries it.
    pub fn set_ready_for_replay(
        &self,
        binding: BrokerBindingId,
        connection: u64,
        number: RegistrationNo,
        decode_queued: u64,
        decode_full: u64,
    ) -> Ticket {
        let mut inner = self.inner.unchecked();
        let next = inner.next_seq;
        if inner
            .marks
            .get(&binding)
            .is_some_and(|made| *made < connection)
        {
            inner.marks.remove(&binding);
        }
        let start = self.window_table().replay_start(binding);
        let epoch = self.privacy_epoch();
        let view = inner
            .views
            .entry(binding)
            .or_insert_with(|| View::new(number));
        // A replay that a loss of the runtime interrupted: what was passed over meanwhile is still
        // in the window, and is replayed by this one or told by the restart that follows.
        let during = view.replay.take().map(|old| old.during).unwrap_or_default();
        view.number = number;
        view.ready = true;
        view.rebuild_owed = false;
        view.connection = connection;
        view.silent_until = None;
        view.silence = None;
        view.snapshot_retry = None;
        view.ready_from = next;
        view.snapshot_through = view.lost_seq;
        view.loss_note = None;
        view.outage.decode_queued = decode_queued;
        view.outage.decode_full = decode_full;
        view.replay = Some(Replay {
            progress: start,
            last: start,
            sent: Sent::default(),
            epoch,
            connection,
            free: OBSERVATION_QUEUE_BYTES,
            done_at: None,
            consumed: None,
            during,
        });
        drop(inner);
        self.wake.notify_one();
        Ticket { binding, number }
    }

    /// Records one step of the replay of the registration the ticket names, in one section: how far
    /// it has got, the last piece it sent of each source, what it has sent and the room the host's
    /// queue has left, and when the step ended the sending, the time. Nothing is recorded where the
    /// registration is not the current one, or has no replay, or where the step's last call to the
    /// client was made under another registration number than the ticket's.
    pub fn replay_stepped(&self, ticket: &Ticket, stepped: Stepped) {
        if stepped.number != ticket.number {
            return;
        }
        self.inner.with_current(ticket, |section| {
            let replay = section.view()?.replay.as_mut()?;
            replay.progress = stepped.progress;
            replay.last = stepped.last;
            replay.sent = stepped.sent;
            replay.free = stepped.free;
            if stepped.complete {
                replay.done_at = Some(Instant::now());
            }
            Some(())
        });
    }

    /// Records, for the registration the ticket names, that what its replay sent has been consumed,
    /// so that the host's queue holds none of it.
    pub fn replay_refilled(&self, ticket: &Ticket) {
        self.inner.with_current(ticket, |section| {
            section.view()?.replay.as_mut()?.free = OBSERVATION_QUEUE_BYTES;
            Some(())
        });
    }

    /// Returns a copy of a binding's replay, where it has one.
    #[must_use]
    pub fn replay_of(&self, binding: BrokerBindingId) -> Option<Replay> {
        self.inner
            .unchecked()
            .views
            .get(&binding)
            .and_then(|view| view.replay.clone())
    }

    /// Returns the bindings that are ready and owed a replay, each as a ticket.
    #[must_use]
    pub fn replaying(&self) -> Vec<Ticket> {
        self.inner
            .unchecked()
            .views
            .iter()
            .filter(|(_, view)| view.ready && view.replay.is_some())
            .map(|(binding, view)| Ticket {
                binding: *binding,
                number: view.number,
            })
            .collect()
    }

    /// Decides in one section whether `entry` may be offered to the binding now, and counts it where
    /// it is not offered because the component is away. The binding may be offered it where it is
    /// ready, the entry is not older than its view, it is not owed its baseline and it has no
    /// replay: the lane then gives the registration's ticket and what the offer reads of the view.
    /// A notification for a binding that is not ready, owes its baseline or replays is counted in
    /// its outage, or in its replay's own tally, and the answer is [`Offer::Counted`]; a request is
    /// not counted, since the baseline gives it if it is still pending, and a binding with no view,
    /// or an entry older than the view of a binding that is ready and owes nothing, is counted
    /// nothing. The pump's other conditions for an offer (the runtime's client, and whether the
    /// binding observes the entry) are its own, and it makes no second call after this one.
    #[must_use]
    pub fn offerable(&self, binding: BrokerBindingId, entry: &Entry) -> Offer {
        let mut inner = self.inner.unchecked();
        let Some(view) = inner.views.get_mut(&binding) else {
            return Offer::Skip;
        };
        if view.ready
            && entry.seq() >= view.ready_from
            && !view.rebuild_owed
            && view.replay.is_none()
        {
            return Offer::Now(
                Ticket {
                    binding,
                    number: view.number,
                },
                Seen {
                    recorded_from: view.recorded_from,
                    silent: view.is_silent(Instant::now()),
                    owes: view.owes().is_some(),
                },
            );
        }
        let away = !view.ready || view.rebuild_owed || view.replay.is_some();
        if entry.is_authoritative() || !away {
            return Offer::Skip;
        }
        Self::count_passed(view, entry);
        Offer::Counted
    }

    /// Records what the host says the instance of a binding has consumed, as of the restore it
    /// took in `restores` times. A report made before the restore describes a state the restore
    /// replaced, and is dropped.
    pub fn consumed(&self, binding: BrokerBindingId, cursor: Cursor, restores: u32) {
        if restores == 0 {
            return;
        }
        #[cfg(feature = "testing")]
        if self.reports_dropped.load(Ordering::Acquire) {
            return;
        }
        if let Some(replay) = self
            .inner
            .unchecked()
            .views
            .get_mut(&binding)
            .and_then(|view| view.replay.as_mut())
        {
            replay.consumed = Some(cursor);
        }
        self.wake.notify_one();
    }

    /// Whether `replay` is proved: its last piece was admitted, and either it sent nothing, or the
    /// host reported that the instance consumed the last piece of each source it sent.
    fn proved(&self, binding: BrokerBindingId, replay: &Replay) -> bool {
        replay.done_at.is_some()
            && (replay.sent.frames + replay.sent.pieces == 0
                || replay.consumed.as_ref().is_some_and(|cursor| {
                    self.window_table().proves(binding, &replay.last, cursor)
                }))
    }

    /// Returns true when the host's report covers the last piece the replay sent of each source.
    #[must_use]
    pub fn replay_proved(&self, binding: BrokerBindingId) -> bool {
        self.inner
            .unchecked()
            .views
            .get(&binding)
            .and_then(|view| view.replay.as_ref())
            .is_some_and(|replay| self.proved(binding, replay))
    }

    /// Returns true when the replay waited for the host's report for longer than [`PROOF_WAIT`].
    #[must_use]
    pub fn replay_overdue(&self, binding: BrokerBindingId, now: Instant) -> bool {
        self.inner
            .unchecked()
            .views
            .get(&binding)
            .and_then(|view| view.replay.as_ref())
            .and_then(|replay| replay.done_at)
            .is_some_and(|at| now >= at + PROOF_WAIT)
    }

    /// Returns how long until the replays next need the pump: at once while one has pieces to
    /// send, and when the soonest wait for a report runs out otherwise.
    #[must_use]
    pub fn next_replay(&self, now: Instant) -> Option<Duration> {
        self.inner
            .unchecked()
            .views
            .values()
            .filter(|view| view.ready)
            .filter_map(|view| view.replay.as_ref())
            .map(|replay| {
                replay.done_at.map_or(Duration::ZERO, |at| {
                    (at + PROOF_WAIT).saturating_duration_since(now)
                })
            })
            .min()
    }

    /// Ends a proved replay: the binding is offered what is pushed from now on, and the restart's
    /// counts are handed back to be told. Where the window holds something new above what was
    /// sent, the replay goes on and nothing is ended; where the host has not reported it, nothing
    /// is ended either.
    pub fn finish_replay(&self, binding: BrokerBindingId) -> Finish {
        let mut inner = self.inner.unchecked();
        let Some(view) = inner.views.get_mut(&binding) else {
            return Finish::Unproved;
        };
        let Some(replay) = view.replay.as_ref() else {
            return Finish::Unproved;
        };
        if !self.proved(binding, replay) {
            return Finish::Unproved;
        }
        if self.window_table().more_above(binding, &replay.progress) {
            if let Some(replay) = view.replay.as_mut() {
                replay.done_at = None;
            }
            return Finish::More;
        }
        let sent = replay.sent;
        view.replay = None;
        Finish::Done(sent, std::mem::take(&mut view.outage))
    }

    /// Ends a replay that did not hold: the binding is not ready, the state held for it is gone,
    /// what was passed over meanwhile is told with the restart, and the link is asked to unbind the
    /// binding and register it again.
    pub fn abandon_replay(&self, binding: BrokerBindingId, why: NotRestored) {
        let mut inner = self.inner.unchecked();
        let Some(view) = inner.views.get_mut(&binding) else {
            return;
        };
        if let Some(replay) = view.replay.take() {
            view.outage.passed.absorb(replay.during.passed);
            view.outage.terminal.absorb(replay.during.terminal);
            view.outage.dropped.absorb(replay.during.dropped);
        }
        view.ready = false;
        view.outage.not_restored = Some(why);
        inner.resets.insert(binding);
        drop(inner);
        self.window_table().dispose_held(binding);
        self.link_wake.notify_one();
        self.wake.notify_one();
    }

    /// Takes the bindings the link is to unbind and register again.
    pub fn take_resets(&self) -> Vec<BrokerBindingId> {
        std::mem::take(&mut self.inner.unchecked().resets)
            .into_iter()
            .collect()
    }

    // -- the hold ------------------------------------------------------------------------------

    /// Holds the pump: until the returned hold is released it takes nothing off the lane. For this
    /// host's own tests.
    #[cfg(feature = "testing")]
    pub fn hold_pump(self: &Arc<Self>) -> PumpHold {
        let state = Arc::new(HoldState::default());
        *self
            .hold
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::clone(&state));
        // The pump may be waiting for something to be pushed; it looks again and parks.
        self.nudge();
        PumpHold {
            state,
            lane: Arc::clone(self),
        }
    }

    /// Returns true while a test holds the pump, and records that the pump has reached the hold.
    #[cfg(feature = "testing")]
    pub fn held_by_a_test(&self) -> bool {
        let mut slot = self
            .hold
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(state) = slot.as_ref() else {
            return false;
        };
        if state.released.load(Ordering::Acquire) {
            *slot = None;
            return false;
        }
        state.parked.store(true, Ordering::Release);
        true
    }

    /// Holds the pushes of the frames the broker recorded a request for, until the returned hold is
    /// released. For this host's own tests.
    #[cfg(feature = "testing")]
    pub fn hold_pushes(self: &Arc<Self>) -> PushHold {
        *self
            .held_pushes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Vec::new());
        PushHold {
            lane: Arc::clone(self),
        }
    }

    /// Stops the pump the next time it reaches `at`, and until the returned hold is released. For
    /// this host's own tests.
    #[cfg(feature = "testing")]
    pub fn pause_at(&self, at: Pause) -> PauseHold {
        let state = Arc::new(PauseState {
            at,
            parked: AtomicBool::new(false),
            released: AtomicBool::new(false),
        });
        *self
            .pause
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::clone(&state));
        PauseHold { state }
    }

    /// Stops the pump at `at` where a test holds it there, until the hold is released.
    #[cfg(feature = "testing")]
    pub async fn paused_at(&self, at: Pause) {
        let state = self
            .pause
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .filter(|state| state.at == at);
        let Some(state) = state else {
            return;
        };
        while !state.released.load(Ordering::Acquire) {
            state.parked.store(true, Ordering::Release);
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

/// What a binding's window holds, copied out of the lane.
#[derive(Clone, Debug)]
pub struct WindowView {
    /// The entries held, oldest first: the sequence number, the source and the handle of each piece.
    pub kept: Vec<(u64, Stream, Vec<SourceEventHandle>)>,
    /// What the window does not hold.
    pub holes: Vec<super::window::Hole>,
    /// What the window is charged.
    pub charged: u64,
    /// The last upstream frame the state held for the binding covers.
    pub native_anchor: Option<Anchor>,
    /// The last piece of terminal output the state held for the binding covers.
    pub terminal_anchor: Option<Anchor>,
}

/// The observation lane's part in privacy mode.
///
/// Observation for live use goes on under privacy mode, and the lane keeps nothing derived from it
/// beyond the entries waiting, which the pump takes off in bounded time, and the windows. Turning
/// privacy mode on empties every window, and the batches the pump holds in flight are what the
/// subsystem still has outstanding until the pump drops them.
#[derive(Clone, Debug)]
pub struct ObservationPrivacy {
    lane: Arc<ObservationLane>,
}

impl ObservationPrivacy {
    /// Builds the subsystem over a session's lane.
    #[must_use]
    pub const fn over(lane: Arc<ObservationLane>) -> Self {
        Self { lane }
    }
}

impl crate::privacy::PrivacySubsystem for ObservationPrivacy {
    fn name(&self) -> &'static str {
        "plugin_observation"
    }

    fn fence(
        &mut self,
        _generation: crate::privacy::PrivacyGeneration,
    ) -> Result<crate::privacy::Fenced, crate::privacy::Unavailable> {
        self.lane.set_private(true);
        Ok(crate::privacy::Fenced {
            queues: 1,
            items: 0,
        })
    }

    fn cancel_undispatched(
        &mut self,
        _generation: crate::privacy::PrivacyGeneration,
    ) -> Result<crate::privacy::Cancelled, crate::privacy::Unavailable> {
        Ok(crate::privacy::Cancelled::default())
    }

    fn remove_retained(
        &mut self,
        _generation: crate::privacy::PrivacyGeneration,
    ) -> Result<crate::privacy::Removed, crate::privacy::Unavailable> {
        let (records, bytes) = self.lane.remove_windows();
        Ok(crate::privacy::Removed { bytes, records })
    }

    fn outstanding(&self) -> Result<u64, crate::privacy::Unavailable> {
        // A batch the pump holds in flight keeps payloads alive whatever the windows were emptied
        // of, so privacy mode is complete only once the pump has dropped it.
        Ok(self.lane.batches_in_flight())
    }
}

/// What is known of an upstream frame under the broker's lock, which is all the lock is needed
/// for: the frame itself is copied after it is dropped.
#[derive(Clone, Debug)]
pub(super) struct NativeTap {
    instance: ApplicationInstanceId,
    package: PackageIdentity,
    handle: Option<SourceEventHandle>,
    request_id: Option<String>,
    recorded: Option<Recorded>,
    /// The frame's read generation, also marked private for words from a private turn.
    privacy: PrivacyMark,
}

impl super::BrokerState {
    /// Decides whether an upstream frame the broker has just recorded may be offered to a component,
    /// and under which names.
    ///
    /// Only a frame the connection's table lists, and does not class as carrying a credential or
    /// configuration, is offered: an unlisted method is presumed a mutation and not a credential, so
    /// it may carry one, and nothing a component is offered may. A frame goes with the package whose
    /// table read the connection, and a frame the upstream is waiting on goes under the handle the
    /// broker retained it under.
    ///
    /// The frame of the connection's route of the agent's own words is private where the turn that
    /// runs crossed a change of privacy mode, as the writer of the words judges it: it is offered
    /// live and never retained for a replay. Every frame keeps the mark from its first read.
    pub(super) fn observation_tap(
        &self,
        connection: kr_protocol::ids::GatewayConnectionId,
        forwarded: &super::gateway::Forwarded,
        resource: Option<&kr_protocol::gateway::PendingResource>,
        lane: &ObservationLane,
        mut privacy: PrivacyMark,
    ) -> Option<NativeTap> {
        if !forwarded.classification.declared || forwarded.classification.carries_credentials() {
            return None;
        }
        let instance = self.gateway.instance_of(connection)?;
        let package = self.connection_package(connection)?;
        let (handle, request_id, recorded) = match (&forwarded.request, forwarded.expects_response)
        {
            (Some(request), true) => (
                resource
                    .and_then(|resource| self.arbitration.source_of(resource.resource_id))
                    .cloned(),
                Some(request.upstream.as_str().to_owned()),
                resource
                    .and_then(|resource| self.arbitration.get(resource.resource_id))
                    .map(|pending| Recorded {
                        place: pending.recorded,
                        resource_id: pending.resource.resource_id,
                        generation: pending.resource.source_generation,
                    }),
            ),
            _ => (None, None, None),
        };
        privacy.private |= self.is_the_words_of_a_turn_that_crossed_privacy_mode(
            connection,
            &forwarded.method,
            lane,
        );
        Some(NativeTap {
            instance,
            package,
            handle,
            request_id,
            recorded,
            privacy,
        })
    }
}

impl Broker {
    /// Offers an upstream frame to the components that may observe it. Called with the broker's lock
    /// dropped, and never waits: it copies the frame and pushes it onto the lane.
    pub(super) fn offer_upstream(
        &self,
        tap: Option<NativeTap>,
        frame: &[u8],
        now: kr_protocol::scalars::TimestampMs,
    ) {
        let Some(tap) = tap else {
            return;
        };
        let _pushed = self.observation.push_native_as(
            NativeFrame {
                instance: tap.instance,
                package: tap.package,
                handle: tap.handle,
                request_id: tap.request_id,
                recorded: tap.recorded,
                bytes: Arc::from(frame),
            },
            now.get(),
            tap.privacy,
        );
    }

    /// Returns the lane the worker's observations wait in. The pseudo-terminal's output and the
    /// gateway's frames are pushed onto it; the plugin runtime's link takes them off.
    #[must_use]
    pub fn observation(&self) -> Arc<ObservationLane> {
        Arc::clone(&self.observation)
    }

    /// Returns the bindings an entry may be offered to, read now.
    ///
    /// A binding is offered an entry only when its package ships a component the link has reported
    /// registered, it holds the `Observation` grant and the stream the entry needs, and it is neither
    /// rich-disabled nor ending. An upstream frame goes only to a binding of the instance whose
    /// package is the one whose table read the connection.
    #[must_use]
    pub fn observing(&self, audience: Audience<'_>) -> Vec<BrokerBindingId> {
        self.bindings_of(audience, true)
    }

    /// Returns the bindings an entry would be offered to if their components were registered: the
    /// bindings whose components were lost with the plugin runtime and are waiting to start again
    /// are among them, and are counted what they were not offered.
    #[must_use]
    pub fn retaining(&self, audience: Audience<'_>) -> Vec<BrokerBindingId> {
        self.bindings_of(audience, false)
    }

    fn bindings_of(&self, audience: Audience<'_>, registered: bool) -> Vec<BrokerBindingId> {
        let state = self.state();
        state
            .bindings
            .values()
            .filter(|binding| state.retains(binding, audience, registered))
            .map(|binding| binding.binding_id)
            .collect()
    }
}

impl super::BrokerState {
    /// Returns true when a binding is offered the entries of an audience: it holds the
    /// `Observation` grant and the stream the audience needs, its package ships a component the
    /// package's own manifest agrees with, and it is neither rich-disabled nor ending. With
    /// `registered`, its component must also be one the link has reported registered.
    pub(super) fn retains(
        &self,
        binding: &super::Binding,
        audience: Audience<'_>,
        registered: bool,
    ) -> bool {
        binding.rich_disabled.is_none()
            && !binding.ending
            && binding
                .grants
                .holds(kr_protocol::broker::BrokerGrant::Observation)
            && binding
                .component
                .as_ref()
                .is_some_and(|component| component.refusal.is_none())
            && (!registered
                || matches!(
                    self.component_states.get(&binding.binding_id),
                    Some((kr_protocol::admission::ComponentState::Registered, _))
                ))
            && match audience {
                Audience::Terminal => binding.streams.terminal,
                Audience::Native { instance, package } => {
                    binding.streams.semantic
                        && binding.application_instance_id == instance
                        && package.is_none_or(|package| binding.package() == *package)
                }
            }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_entry_cannot_cross_a_privacy_cycle_while_waiting_for_the_window() {
        let mut lane = ObservationLane::new();
        lane.set_wanted(false, true);
        lane.set_writer_open_for_tests(Some(true));
        lane.session_changed(true);
        let binding = BrokerBindingId::new(kr_ipc::new_uuid());
        lane.push_terminal(&Arc::new(b"earlier".to_vec()), 1);
        let entry = lane.take().entry.expect("live output");
        lane.before_window_lock = Some(|lane| {
            lane.set_private(true);
            lane.set_private(false);
        });
        let handles = lane.capture(binding, &entry, || SourceEventHandle::new("src-a").ok());
        lane.before_window_lock = None;
        lane.finish(&entry);
        assert_eq!(handles.expect("live handle").len(), 1);
        let window = lane.window_of(binding).expect("window");
        assert!(window.kept.is_empty(), "stale entry passed the window lock");
        assert_eq!(window.holes.len(), 1);
        assert_eq!(window.holes[0].first_seq, entry.seq());
    }
}
