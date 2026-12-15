//! The one owner of every host's contact with this application.
//!
//! Which host the commands go to, the connection to it, how contact with each host stands, and
//! whether what the page read of a host is still valid are held here, under one mutex, and nowhere
//! else. Every accepted change that the page can see is one immutable revision, told to the page
//! once and in order by one publisher; the page checks the revision it applies.
//!
//! The mutex is a leaf lock: nothing is taken while it is held, and there is no `.await`, no file
//! or device call, no `emit`, and no drop of a connection, a session, a receiver or a task handle
//! under it. Every method that removes, replaces or rejects a resource returns it in a
//! [`Disposal`], which releases it when it is dropped, after the guard is gone.

#![deny(clippy::await_holding_lock, clippy::await_holding_invalid_type)]

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use kr_client::Session;
use kr_client::pairing::checkpoint::PairingId;
use kr_protocol::attention::AttentionReadResult;
use kr_protocol::attention_rule::HOST_CONTACT_ESCALATION_MS;
use kr_protocol::envelope::Notification;
use kr_protocol::ids::DeviceId;
use serde::Serialize;
use tauri::{AppHandle, Emitter as _, Manager as _, Runtime};
use tokio::sync::{Notify, broadcast, watch};

use crate::connection::{Asked, CONNECTION_EVENT, Connection, ConnectionState, Reaching, Unopened};
use crate::device::Holding;
use crate::error::CommandError;
use crate::fit::Fit;
use crate::inbox::NumberedSession;
use crate::state::AppState;

/// How many published changes are kept for a page that missed some, besides the ones not yet told.
const KEPT_REVISIONS: usize = 256;

/// How long a connection's first events wait for the state that announces them to be told: a bound
/// on a wait that exists for order, not an authority. The page holds an event until it has applied
/// the revision the event carries.
pub const STATE_FIRST_WITHIN: Duration = Duration::from_secs(5);

// ---------------------------------------------------------------------------------------------
// What the owner holds, and what it hands back.
// ---------------------------------------------------------------------------------------------

#[cfg(feature = "testing")]
thread_local! {
    /// How many owner guards this thread holds.
    static UNDER_GUARD: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    /// How many resources this thread dropped while it held an owner guard.
    static DROPPED_UNDER_GUARD: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// A resource the owner stores. It is a newtype so that a drop under the owner's mutex can be seen
/// by a suite: under the `testing` feature a drop that happens while this thread holds the guard is
/// counted.
pub struct Held<T>(Option<T>);

impl<T> Held<T> {
    /// Holds `value`.
    pub const fn new(value: T) -> Self {
        Self(Some(value))
    }

    /// The resource.
    ///
    /// # Panics
    ///
    /// Never: the resource is present until [`Self::into_inner`] takes it.
    pub fn get(&self) -> &T {
        self.0.as_ref().expect("a held resource is present")
    }

    /// Takes the resource out, so that it is dropped (or kept) where the caller says.
    ///
    /// # Panics
    ///
    /// Never: see [`Self::get`].
    pub fn into_inner(mut self) -> T {
        self.0.take().expect("a held resource is present")
    }
}

#[cfg(feature = "testing")]
impl<T> Drop for Held<T> {
    fn drop(&mut self) {
        if self.0.is_some() && UNDER_GUARD.with(std::cell::Cell::get) > 0 {
            DROPPED_UNDER_GUARD.with(|count| count.set(count.get() + 1));
        }
    }
}

/// The owner's mutex, held. Under `testing` it marks the thread that holds it.
struct Guard<'a>(MutexGuard<'a, State>);

impl<'a> Guard<'a> {
    fn new(inner: MutexGuard<'a, State>) -> Self {
        #[cfg(feature = "testing")]
        UNDER_GUARD.with(|held| held.set(held.get() + 1));
        Self(inner)
    }
}

impl std::ops::Deref for Guard<'_> {
    type Target = State;

    fn deref(&self) -> &State {
        &self.0
    }
}

impl std::ops::DerefMut for Guard<'_> {
    fn deref_mut(&mut self) -> &mut State {
        &mut self.0
    }
}

#[cfg(feature = "testing")]
impl Drop for Guard<'_> {
    fn drop(&mut self) {
        UNDER_GUARD.with(|held| held.set(held.get() - 1));
    }
}

/// What a change removed, replaced, cleared or rejected, to be released outside the owner's mutex.
/// It releases itself when it is dropped: a dropped task handle only detaches its task, so the
/// task is aborted here, and a session is closed before it is dropped.
#[must_use = "what a change removed is released when this is dropped"]
#[derive(Default)]
pub struct Disposal {
    connections: Vec<Held<Connection>>,
    visits: Vec<Held<Arc<Connection>>>,
    sessions: Vec<Arc<Session>>,
    reads: Vec<Arc<StoredRead>>,
    receivers: Vec<Held<broadcast::Receiver<Notification>>>,
    adoptions: Vec<Adoption>,
    task: Option<Held<tauri::async_runtime::JoinHandle<()>>>,
}

impl Disposal {
    fn connection(&mut self, connection: Option<Held<Connection>>) {
        self.connections.extend(connection);
    }

    fn adoption(&mut self, adoption: Option<Adoption>) {
        self.adoptions.extend(adoption);
    }

    fn task(&mut self, task: Option<Held<tauri::async_runtime::JoinHandle<()>>>) {
        if let Some(task) = task {
            self.task = Some(task);
        }
    }

    /// What one record held that is not its facts.
    fn record(&mut self, record: Record) {
        self.reads.extend(record.read);
        self.visits.extend(record.visit.connection);
    }
}

impl Drop for Disposal {
    fn drop(&mut self) {
        for session in self.sessions.drain(..) {
            session.close();
        }
        if let Some(task) = self.task.take() {
            task.into_inner().abort();
        }
    }
}

/// What a change answered, with what it removed and the revision the owner stands at once it is
/// applied.
#[must_use = "what a change removed is released when this is dropped"]
pub struct Applied<T> {
    /// The answer.
    pub value: T,
    /// The revision the owner stands at after the change: the one the change was published as when
    /// it changed what the page sees.
    pub revision: u64,
    /// What the change removed, released when this is dropped.
    pub disposal: Disposal,
}

/// A host's inbox as this device last read it, and the connection it was read over.
pub struct StoredRead {
    /// The order reads were made in, owner-wide.
    serial: u64,
    /// When the inbox was read, as this device's clock said at the commit that stored it.
    read_at_ms: u64,
    result: AttentionReadResult,
    sessions: Vec<NumberedSession>,
    /// The connection the read came from, kept for the check of the account it was opened under.
    origin: Held<Arc<Connection>>,
}

impl StoredRead {
    /// The order this read was made in among every read of every host.
    #[must_use]
    pub const fn serial(&self) -> u64 {
        self.serial
    }

    /// When the inbox was read, by this device's clock.
    #[must_use]
    pub const fn read_at_ms(&self) -> u64 {
        self.read_at_ms
    }

    /// The host's inbox.
    #[must_use]
    pub const fn result(&self) -> &AttentionReadResult {
        &self.result
    }

    /// The host's sessions by number.
    #[must_use]
    pub fn sessions(&self) -> &[NumberedSession] {
        &self.sessions
    }

    /// The connection the inbox was read over.
    #[must_use]
    pub fn origin(&self) -> &Arc<Connection> {
        self.origin.get()
    }
}

impl std::fmt::Debug for StoredRead {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("StoredRead")
            .field("serial", &self.serial)
            .field("read_at_ms", &self.read_at_ms)
            .finish_non_exhaustive()
    }
}

/// A replacement connection the keeper has not taken up yet, and the receiver of its events that
/// was taken before it was installed.
struct Adoption {
    events: Held<broadcast::Receiver<Notification>>,
    /// The revision the replacement was published as.
    revision: u64,
}

// ---------------------------------------------------------------------------------------------
// What the page sees.
// ---------------------------------------------------------------------------------------------

/// A host the owner keeps a record of.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum HostKey {
    /// The host on this machine.
    Local,
    /// A host this device is paired with, by the identity the host has.
    Paired(DeviceId),
}

/// The host a choice is for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// The host on this machine.
    Local,
    /// A host this device is paired with.
    Paired {
        /// The pairing this record belongs to: the identity the host has, its endpoint and the
        /// identity the host gave this device. A host paired again is another pairing.
        id: PairingId,
        /// What the page names the host by.
        reference: String,
        /// What people call the host.
        name: String,
    },
}

impl Target {
    const fn key(&self) -> HostKey {
        match self {
            Self::Local => HostKey::Local,
            Self::Paired { id, .. } => HostKey::Paired(id.host_device_id),
        }
    }

    const fn pairing(&self) -> Option<PairingId> {
        match self {
            Self::Local => None,
            Self::Paired { id, .. } => Some(*id),
        }
    }
}

/// How contact with one host stands.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum HostContact {
    /// Nothing is known: no attempt has ended, or the host on this machine was never reached.
    Unknown,
    /// The host answered.
    InContact,
    /// The host answered and refused, or refused the connection itself.
    Refused {
        /// What the host said.
        refusal: CommandError,
        /// What it refused.
        request: Asked,
    },
    /// The host answered, and this application could not read the answer: neither lost nor in
    /// contact. The host in use says it after an open or a read that could not be read, and another
    /// host after a visit that could not; it says in contact again when the latest answer of every
    /// read was read.
    Unread {
        /// How the host's release compares with this application's, where the difference explains
        /// why the answer could not be read. Left out when it says nothing.
        #[serde(skip_serializing_if = "Fit::says_nothing")]
        version_fit: Fit,
    },
    /// The host was not reached.
    OutOfContact {
        /// Since when, as this device's clock says.
        since_ms: u64,
        /// When the loss reaches the rule's next level.
        escalates_at_ms: u64,
    },
}

/// What one attempt to reach a host, or one end of a connection, came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The host answered.
    InContact,
    /// The host answered, and this application could not read the answer: as an open or a read of
    /// the host in use, or a visit of another host, found it.
    Unread {
        /// How the releases fit, where the difference explains why the answer was not read.
        version_fit: Fit,
    },
    /// The host refused.
    Refused {
        /// What the host said.
        refusal: CommandError,
        /// What it refused.
        request: Asked,
    },
    /// The host was not reached.
    Lost,
}

impl Outcome {
    /// The ONE classification of a failure to reach a host: a refusal is a refusal, and the host
    /// not being reached or not admitting the connection is a loss. A refusal this application
    /// makes itself (its own budget of connections) is a refusal of the connection.
    #[must_use]
    pub fn of(unopened: &Unopened) -> Self {
        match unopened {
            // The host answered, and this application could not read the answer: answered, not read,
            // with how the releases fit where the failure carries it. In contact only an answer
            // that was read says.
            Unopened::Unread(error) => Self::Unread {
                version_fit: error.version_fit,
            },
            // The record of a host keeps what it refused and says nothing of how the releases fit:
            // the fit belongs to the try that learned it, which writes it with its words
            // ([`State::set_reason`]) and returns it with the failure, never to every record.
            Unopened::Refused(asked, refusal) => Self::Refused {
                refusal: refusal.clone().with_version_fit(Fit::Unknown),
                request: *asked,
            },
            Unopened::HostFull => Self::Refused {
                refusal: crate::places::host_full_error(),
                request: Asked::Connection,
            },
            Unopened::BudgetFull => Self::Refused {
                refusal: crate::places::full_error(),
                request: Asked::Connection,
            },
            Unopened::NotAdmitted(_) | Unopened::Unreached(_) => Self::Lost,
        }
    }
}

/// What the standing words of a host's contact are the words of, which decides whether they still
/// describe the host's state when the next try is under way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cause {
    /// A try did not reach the host: the words describe a try that is over.
    Unreached,
    /// Words that are not a lost try's own: the host's answer, or the words of an end this device
    /// made.
    Answered,
    /// Words this application wrote itself, with no try behind them.
    Own,
}

impl Cause {
    /// The ONE reading of a failure to reach a host as a cause: only a host that was not reached
    /// has words that a later try outlasts. A new kind of failure has to be placed here, because
    /// the match names every one.
    #[must_use]
    pub fn of(unopened: &Unopened) -> Self {
        match unopened {
            Unopened::Unreached(_) => Self::Unreached,
            Unopened::NotAdmitted(_)
            | Unopened::Refused(..)
            | Unopened::Unread(_)
            | Unopened::HostFull => Self::Answered,
            Unopened::BudgetFull => Self::Own,
        }
    }
}

/// The host in use, as the page names it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HostLabel {
    /// The host on this machine.
    Local,
    /// A host this device is paired with.
    Paired {
        /// What the page names the host by.
        reference: String,
        /// What people call the host.
        name: String,
    },
}

/// A host that is not the one in use, and holds an outcome.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Other {
    /// What the page names the host by.
    pub reference: String,
    /// What people call the host.
    pub name: String,
    /// How contact with it stands.
    pub contact: HostContact,
    /// The page may show an inbox of this host only under this epoch.
    pub inbox_epoch: u64,
}

/// What the page is shown of the owner at one moment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Visible {
    /// The facts of the connection.
    #[serde(flatten)]
    pub connection: ConnectionState,
    /// The number of the installed connection, which a new connection or a replacement moves.
    pub link: u64,
    /// The host in use, when there is one.
    pub host: Option<HostLabel>,
    /// How contact with the host in use stands.
    pub contact: HostContact,
    /// What the page may show of the host in use is valid only under this epoch. It is 0 when no
    /// host is in use.
    pub inbox_epoch: u64,
    /// The other hosts that hold an outcome.
    pub others: Vec<Other>,
}

/// One accepted change of what the page sees, with its revision. It is never changed once made.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Publication {
    /// The revision: each accepted visible change takes the next.
    pub revision: u64,
    /// What the page sees from this revision.
    #[serde(flatten)]
    pub visible: Visible,
}

impl std::ops::Deref for Publication {
    type Target = Visible;

    fn deref(&self) -> &Visible {
        &self.visible
    }
}

impl std::ops::Deref for Visible {
    type Target = ConnectionState;

    fn deref(&self) -> &ConnectionState {
        &self.connection
    }
}

/// What the page missed since a revision.
#[derive(Clone, Debug, Serialize)]
pub struct Since {
    /// The revision the owner stands at.
    pub revision: u64,
    /// The changes above the revision asked from, in order; or, when `resync` is set, the current
    /// state alone.
    pub states: Vec<Publication>,
    /// Set when the page is further behind than the owner keeps, or ahead of it: the one state is
    /// the whole current state, to take as a new base.
    pub resync: bool,
}

// ---------------------------------------------------------------------------------------------
// The state.
// ---------------------------------------------------------------------------------------------

/// The wall clock, in milliseconds since the epoch.
pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

fn system_clock() -> Clock {
    Arc::new(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| {
                u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
            })
    })
}

/// What the visits to one host share: the turn they take, and the connection the last one kept.
#[derive(Default)]
struct VisitSlot {
    /// One visit to the host at a time: a visit that begins while another is under way waits for
    /// it. The turn is awaited outside the owner.
    gate: Gate,
    /// The connection the last visit kept, while it answers.
    connection: Option<Held<Arc<Connection>>>,
    /// Only the latest completed visit can confirm that the list was empty.
    session_list_empty: bool,
}

/// The turn the visits to one host take.
pub type Gate = Arc<tokio::sync::Mutex<()>>;

struct Record {
    /// Taken from the owner's counter: a new pairing with the same host is a new record.
    generation: u64,
    pairing: Option<PairingId>,
    reference: Option<String>,
    name: String,
    contact: HostContact,
    inbox_epoch: u64,
    /// The last complete inbox of another host.
    read: Option<Arc<StoredRead>>,
    /// What the visits to the host share.
    visit: VisitSlot,
    /// The order each kind of read began in, and the newest of each whose outcome was applied.
    orders: Orders,
    /// Which of the reads of the host in use had a latest answer that could not be read.
    unreads: Unreads,
}

/// The serial of the last read of one kind that began, and of the newest whose outcome was applied.
#[derive(Clone, Copy, Debug, Default)]
struct Order {
    began: u64,
    applied: u64,
}

/// One order for each kind of read: a read is newer or older only than the reads of its own kind.
#[derive(Clone, Copy, Debug, Default)]
struct Orders {
    inbox: Order,
    list: Order,
    numbers: Order,
}

impl Orders {
    /// The order of the reads of `kind`.
    fn of(&mut self, kind: ReadKind) -> &mut Order {
        match kind {
            ReadKind::Contact => &mut self.inbox,
            ReadKind::List => &mut self.list,
            ReadKind::Numbers => &mut self.numbers,
        }
    }

    /// The next serial of the reads of `kind`.
    fn begin(&mut self, kind: ReadKind) -> u64 {
        let order = self.of(kind);
        order.began += 1;
        order.began
    }

    /// Whether `serial` is above every serial of `kind` applied, and so is applied now.
    fn apply(&mut self, kind: ReadKind, serial: u64) -> bool {
        let order = self.of(kind);
        let newer = serial > order.applied;
        if newer {
            order.applied = serial;
        }
        newer
    }
}

/// For each read that writes the contact of the host in use, whether its latest answer arrived and
/// could not be read, and with what fit. The contact says unread while any of them holds, so one
/// read's good answer ends only its own failure.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Unreads {
    inbox: Option<Fit>,
    list: Option<Fit>,
    numbers: Option<Fit>,
}

impl Unreads {
    /// The place of the latest answer of `kind`.
    fn of(&mut self, kind: ReadKind) -> &mut Option<Fit> {
        match kind {
            ReadKind::Contact => &mut self.inbox,
            ReadKind::List => &mut self.list,
            ReadKind::Numbers => &mut self.numbers,
        }
    }

    /// What the contact says while a latest answer could not be read: none when every one was
    /// read, otherwise the fit of the first that carries one, and unknown where none does.
    fn contact(&self) -> Option<HostContact> {
        let held = [self.inbox, self.list, self.numbers];
        if held.iter().all(Option::is_none) {
            return None;
        }
        let version_fit = held
            .into_iter()
            .flatten()
            .find(|fit| fit.differs())
            .unwrap_or(Fit::Unknown);
        Some(HostContact::Unread { version_fit })
    }
}

struct State {
    choice: u64,
    task: Option<Held<tauri::async_runtime::JoinHandle<()>>>,
    /// The newest choice whose keeper has recorded that it ended. A task reads as finished only
    /// after its future is dropped, which is after anything the drop wakes, so what looks for a
    /// keeper reads this and not the task's state.
    ended: u64,
    in_use: Option<HostKey>,
    slot: Option<Held<Connection>>,
    link: u64,
    adoption: Option<Adoption>,
    reason: Option<String>,
    /// What the words of `reason` are the words of.
    cause: Cause,
    /// Why the decision that takes a pairing up cannot be made, in plain words, while it cannot.
    /// They are shown in place of `reason` only where no choice stands over them: see
    /// [`State::shown_reason`]. A choice, and a decision that can be made, take them away.
    takeup: Option<String>,
    /// How the release of the host the words describe compared with this application's in the try
    /// that wrote them, when that try came after the host said which release it is. Written with
    /// the words and nowhere else, so it is never the fit of another host or of an earlier try.
    fit: Fit,
    /// Whether the try that runs for the choice has run past the slow mark, and nothing has ended it
    /// or moved the words since.
    slow: bool,
    replaced: u64,
    hosts: BTreeMap<HostKey, Record>,
    /// The one source of generations and epochs.
    counter: u64,
    /// Every forget adds one, whether or not a record exists.
    fence: u64,
    ever_reached: bool,
    clock: Clock,
    log: VecDeque<Arc<Publication>>,
    revision: u64,
    /// The highest revision the publisher has taken.
    taken: u64,
    /// The highest revision the publisher has finished with: its emit was attempted.
    told: u64,
    last: Visible,
}

impl State {
    fn new(clock: Clock) -> Self {
        let mut state = Self {
            choice: 0,
            task: None,
            ended: 0,
            in_use: None,
            slot: None,
            link: 0,
            adoption: None,
            reason: None,
            cause: Cause::Own,
            takeup: None,
            fit: Fit::Unknown,
            slow: false,
            replaced: 0,
            hosts: BTreeMap::new(),
            counter: 0,
            fence: 0,
            ever_reached: false,
            clock,
            log: VecDeque::new(),
            revision: 0,
            taken: 0,
            told: 0,
            last: Visible {
                connection: ConnectionState::unreachable(""),
                link: 0,
                host: None,
                contact: HostContact::Unknown,
                inbox_epoch: 0,
                others: Vec::new(),
            },
        };
        state.set_reason(
            Some("this application has not reached a host yet".to_owned()),
            Cause::Own,
            Fit::Unknown,
        );
        state.last = state.visible();
        state
    }

    fn next(&mut self) -> u64 {
        self.counter += 1;
        self.counter
    }

    /// The ONE write of the words a person reads while no connection is held, of what they are
    /// the words of, and of how the host's release fitted this application's in the try that made
    /// them: no other place assigns any of the three. The words say what the last try came to, so
    /// a mark of the try before them is taken off in the same step, and so is the fit of the try
    /// before them.
    fn set_reason(&mut self, reason: Option<String>, cause: Cause, fit: Fit) {
        self.reason = reason;
        self.cause = cause;
        self.fit = fit;
        self.unmark();
    }

    /// The words a person reads while no connection is held. Those of a decision that takes a
    /// pairing up and cannot be made are read where the standing words are the application's own,
    /// with no try behind them, and no keeper runs: while no host is in use, and while a host that is
    /// in use has no keeper that tries. Over a choice's try, and over a keeper that ended with its
    /// own words, the standing words are read, so a decision's failure never says what a choice or a
    /// keeper did not.
    fn shown_reason(&self) -> Option<String> {
        let keeper_runs = self.keeper_runs();
        let free = match self.in_use {
            None => true,
            Some(_) => self.cause == Cause::Own && !keeper_runs,
        };
        match &self.takeup {
            Some(words) if free => Some(words.clone()),
            _ => self.reason.clone(),
        }
    }

    /// Whether the keeper of the choice in force has not ended: its task is held and neither its
    /// record of the end nor the task's state says it is over.
    fn keeper_runs(&self) -> bool {
        self.ended < self.choice
            && self
                .task
                .as_ref()
                .is_some_and(|task| !task.get().inner().is_finished())
    }

    /// The try that runs has run past the slow mark.
    fn mark(&mut self) {
        self.slow = true;
    }

    /// Takes the slow mark off.
    fn unmark(&mut self) {
        self.slow = false;
    }

    /// Which host a slow try is reaching, while one is marked and no connection is held.
    fn reaching(&self) -> Option<Reaching> {
        if !self.slow || self.slot.is_some() {
            return None;
        }
        self.in_use.map(|key| match key {
            HostKey::Local => Reaching::Local,
            HostKey::Paired(_) => Reaching::Paired,
        })
    }

    fn record_of(target: &Target, generation: u64, epoch: u64) -> Record {
        let (reference, name) = match target {
            Target::Local => (None, String::new()),
            Target::Paired {
                reference, name, ..
            } => (Some(reference.clone()), name.clone()),
        };
        Record {
            generation,
            pairing: target.pairing(),
            reference,
            name,
            contact: HostContact::Unknown,
            inbox_epoch: epoch,
            read: None,
            visit: VisitSlot::default(),
            orders: Orders::default(),
            unreads: Unreads::default(),
        }
    }

    /// The page's projection of the state.
    fn visible(&self) -> Visible {
        let connection = match &self.slot {
            Some(held) => ConnectionState {
                replaced: self.replaced,
                ..ConnectionState::of(held.get())
            },
            None => ConnectionState {
                connected: false,
                environment_id: None,
                reason: self.shown_reason(),
                rights: None,
                paired: false,
                organisation: false,
                replaced: self.replaced,
                still_reaching: self.reaching(),
                version_fit: if self.in_use.is_some() && self.cause == Cause::Answered {
                    self.fit
                } else {
                    Fit::Unknown
                },
            },
        };
        let in_use = self.in_use.and_then(|key| self.hosts.get(&key));
        let host = self.in_use.map(|key| match (key, in_use) {
            (HostKey::Paired(_), Some(record)) => HostLabel::Paired {
                reference: record.reference.clone().unwrap_or_default(),
                name: record.name.clone(),
            },
            _ => HostLabel::Local,
        });
        let others = self
            .hosts
            .iter()
            .filter(|(key, record)| {
                Some(**key) != self.in_use
                    && record.reference.is_some()
                    && (record.contact != HostContact::Unknown || record.read.is_some())
            })
            .map(|(_, record)| Other {
                reference: record.reference.clone().unwrap_or_default(),
                name: record.name.clone(),
                contact: record.contact.clone(),
                inbox_epoch: record.inbox_epoch,
            })
            .collect();
        Visible {
            connection,
            link: self.link,
            host,
            contact: in_use.map_or(HostContact::Unknown, |record| record.contact.clone()),
            inbox_epoch: in_use.map_or(0, |record| record.inbox_epoch),
            others,
        }
    }

    /// Makes a publication of the state when what the page sees has changed. Returns whether it
    /// did.
    fn publish(&mut self) -> bool {
        let visible = self.visible();
        if visible == self.last {
            return false;
        }
        self.revision += 1;
        self.log.push_back(Arc::new(Publication {
            revision: self.revision,
            visible: visible.clone(),
        }));
        self.last = visible;
        self.trim();
        true
    }

    /// Keeps the last [`KEPT_REVISIONS`] publications and every one the publisher has not finished
    /// with: a publication that was taken and not yet emitted is still one a page may miss.
    fn trim(&mut self) {
        while self.log.len() > KEPT_REVISIONS
            && self
                .log
                .front()
                .is_some_and(|oldest| oldest.revision <= self.told)
        {
            self.log.pop_front();
        }
    }

    /// Puts `connection` in the slot and moves the number of the installed connection on, and
    /// answers the number. Every installation goes through here, so the number is the order of the
    /// installations of this owner, which no emptied slot and no replacement lowers or repeats.
    fn install(&mut self, connection: Connection, disposal: &mut Disposal) -> u64 {
        disposal.connection(self.slot.replace(Held::new(connection)));
        self.link += 1;
        self.link
    }

    fn free_for(&self, last: Option<&Arc<Session>>) -> bool {
        match (&self.slot, last) {
            (None, _) => true,
            (Some(held), Some(last)) => Arc::ptr_eq(&held.get().session(), last),
            (Some(_), None) => false,
        }
    }

    fn holds(&self, session: &Arc<Session>) -> bool {
        self.slot
            .as_ref()
            .is_some_and(|held| Arc::ptr_eq(&held.get().session(), session))
    }

    /// Applies what an attempt to reach the host in use came to. An attempt, or an end of the
    /// connection, starts the reads over: what their latest answers were belongs to a connection
    /// that is no more.
    fn apply(&mut self, outcome: Outcome) {
        if let Some(key) = self.in_use {
            if let Some(record) = self.hosts.get_mut(&key) {
                record.unreads = Unreads::default();
            }
            self.apply_to(key, outcome);
        }
    }

    /// Whether a read of `kind` with `serial` is newer than the reads of its kind applied for
    /// `key`, and so is applied now.
    fn applies(&mut self, key: HostKey, kind: ReadKind, serial: u64) -> bool {
        self.hosts
            .get_mut(&key)
            .is_some_and(|record| record.orders.apply(kind, serial))
    }

    /// Ends the refusal of the inbox that the host `key` stands in, when it stands in one: the
    /// inbox's own latest answer is another.
    fn end_an_inbox_refusal(&mut self, key: HostKey) {
        if let Some(record) = self.hosts.get_mut(&key)
            && matches!(
                record.contact,
                HostContact::Refused {
                    request: Asked::AttentionRead,
                    ..
                }
            )
        {
            record.contact = HostContact::InContact;
        }
    }

    /// Notes what the latest answer of a read of the host `key` was: `unread` is the fit where it
    /// arrived and could not be read, and none where it was read. The contact says unread while
    /// the latest answer of any read could not be read, and in contact when none did. A refusal
    /// or a loss stands until its own end; it is not the reads' to write over.
    fn note_read(&mut self, key: HostKey, kind: ReadKind, unread: Option<Fit>) {
        let local = key == HostKey::Local;
        let new_epoch = self.counter + 1;
        let Some(record) = self.hosts.get_mut(&key) else {
            return;
        };
        *record.unreads.of(kind) = unread;
        if matches!(
            record.contact,
            HostContact::InContact | HostContact::Unread { .. }
        ) {
            let settled = record.unreads.contact().unwrap_or(HostContact::InContact);
            if record.contact != settled {
                if matches!(settled, HostContact::Unread { .. }) {
                    record.inbox_epoch = new_epoch;
                    self.counter = new_epoch;
                }
                record.contact = settled;
            }
        }
        if unread.is_some() {
            // The host answered: it was reached.
            self.ever_reached |= local;
        }
    }

    /// Applies what an attempt to reach the host `key` came to.
    fn apply_to(&mut self, key: HostKey, outcome: Outcome) {
        let now = (self.clock)();
        let local = key == HostKey::Local;
        let ever_reached = self.ever_reached;
        let new_epoch = self.counter + 1;
        let Some(record) = self.hosts.get_mut(&key) else {
            return;
        };
        match outcome {
            Outcome::InContact => {
                record.contact = HostContact::InContact;
                self.ever_reached |= local;
            }
            Outcome::Refused { refusal, request } => {
                let refused = HostContact::Refused { refusal, request };
                if record.contact != refused {
                    record.inbox_epoch = new_epoch;
                    self.counter = new_epoch;
                    record.contact = refused;
                }
            }
            Outcome::Unread { version_fit } => {
                let unread = HostContact::Unread { version_fit };
                if record.contact != unread {
                    record.inbox_epoch = new_epoch;
                    self.counter = new_epoch;
                    record.contact = unread;
                }
                // The host answered: it was reached.
                self.ever_reached |= local;
            }
            Outcome::Lost => match record.contact {
                HostContact::OutOfContact { .. } => {}
                _ if local && !ever_reached => record.contact = HostContact::Unknown,
                _ => {
                    record.contact = HostContact::OutOfContact {
                        since_ms: now,
                        escalates_at_ms: now + HOST_CONTACT_ESCALATION_MS,
                    };
                }
            },
        }
    }

    /// Takes the slot, the adoption and the task of the choice that ends, and the sentence that the
    /// take-up told while that choice stood: the one function that ends a choice ends every word
    /// that belongs to it.
    fn end_choice(&mut self, disposal: &mut Disposal) {
        self.choice += 1;
        self.takeup = None;
        disposal.connection(self.slot.take());
        disposal.adoption(self.adoption.take());
        disposal.task(self.task.take());
    }
}

// ---------------------------------------------------------------------------------------------
// The owner.
// ---------------------------------------------------------------------------------------------

/// What an active read is, to the owner: the read of the inbox, which writes all it learns of
/// contact, or a read of the host's sessions (the list or the numbers), which writes only that its
/// answer was not read and that one was. Each of the three keeps its own latest answer: the
/// contact says unread while any of them could not be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadKind {
    /// The host's attention inbox: what it answers says how contact with the host stands.
    Contact,
    /// The host's list of sessions. The read has an order of its own, so it supersedes no read of
    /// the inbox, and an older answer does not write over a newer one. An answer that arrived and
    /// could not be read says unread, and an answer that was read ends the list's own unread and no
    /// other read's, and so does the host's refusal of the request, which is no refusal of its
    /// inbox. The connection's own refusal, and any other end, say nothing of contact. A list that
    /// includes closed sessions writes nothing of contact.
    List,
    /// The numbers of the host's sessions, read as the list is: as the list is, it has an order of
    /// its own and keeps its own latest answer.
    Numbers,
}

/// The host in use when a read began, as the key names it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum KeyHost {
    /// The host on this machine.
    Local,
    /// A host this device is paired with.
    Paired {
        /// What the page names the host by.
        reference: String,
    },
}

/// What the owner says an answer is valid under: the host in use when the read began (none when no
/// host was in use), that host's epoch and the number of the connection the read went over. The page
/// compares it with what it applied before it keeps the answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ReadKey {
    /// The host in use when the read began.
    pub host: Option<KeyHost>,
    /// That host's `inbox_epoch`, 0 when no host was in use.
    pub epoch: u64,
    /// The number of the connection the read went over.
    pub link: u64,
}

/// What a read holds from the moment it began, to be checked when its outcome is applied. It holds
/// the session the read went over, so the caller drops it after the call and not under the owner.
pub struct Ticket {
    choice: u64,
    session: Held<Arc<Session>>,
    fit: Fit,
    generation: u64,
    serial: u64,
    kind: ReadKind,
    key: ReadKey,
}

impl Ticket {
    /// The session the read goes over.
    #[must_use]
    pub fn session(&self) -> &Arc<Session> {
        self.session.get()
    }

    /// How the release of the host the read goes to compared with this application's when the
    /// connection it goes over was opened.
    #[must_use]
    pub const fn fit(&self) -> Fit {
        self.fit
    }

    /// What the read's answer is valid under.
    #[must_use]
    pub const fn key(&self) -> &ReadKey {
        &self.key
    }
}

/// What an active read came to, as the owner is told it.
pub enum ReadOutcome {
    /// The host answered the read, or answered it with a conflict that is itself an answer, or, for
    /// a read of the sessions, with a refusal of the request. A read of the inbox that is answered
    /// ends a refusal of the inbox and the inbox's own unread; a read of the sessions ends its own
    /// unread only.
    Answered,
    /// The host refused the read, or the connection it went over.
    Refused {
        /// What the host said.
        refusal: CommandError,
        /// What it refused.
        request: Asked,
    },
    /// The host answered the read, and this application could not read the answer.
    Unread {
        /// How the host's release compares with this application's, where the difference explains
        /// why the answer could not be read.
        version_fit: Fit,
    },
    /// The read says nothing of contact: a read of the sessions that the connection's own refusal
    /// ended, a list that includes closed sessions, or a read that did not reach the host, which a
    /// real end of the connection tells in its own way.
    Nothing,
}

/// What the owner says of a read that has its answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Finish {
    /// The read's authority held: the answer is valid under its key.
    Finished,
    /// The choice, the connection or the host's record the read began under has changed.
    Superseded,
}

/// What an attempt that reached a host came to.
pub enum Reach {
    /// The connection is the one held, installed as this number.
    Reached(u64),
    /// Another host was chosen, or this one forgotten, since: the connection is given back.
    StaleChoice(Connection),
    /// A different connection is held: the connection is given back.
    SlotBusy(Connection),
}

/// What a write of a failed attempt, or of an end, came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wrote {
    /// The state was changed.
    Applied,
    /// Another host was chosen, or this one forgotten, since: nothing was written.
    StaleChoice,
    /// A different connection is held: nothing was written.
    SlotBusy,
    /// The standing words are not those of a host that was not reached, so a slow try leaves them
    /// as they are: nothing was written.
    Kept,
}

/// What the keeper is given when the connection it supervised has ended.
pub enum Adopt {
    /// Another host was chosen, or this one forgotten: the keeper ends.
    Stale,
    /// No other connection is held: the keeper dials.
    None,
    /// A replacement is held. Whether it is alive is for the keeper to find out outside the owner:
    /// a replacement that has ended resolves at once.
    Candidate {
        /// The connection held.
        connection: Connection,
        /// The receiver of its events, taken before it was installed.
        events: broadcast::Receiver<Notification>,
        /// The revision its installation was published as.
        revision: u64,
        /// The number it was installed as.
        link: u64,
    },
}

/// What a visit holds from the moment the owner admitted it: the record's generation and epoch,
/// checked again at each later step.
#[derive(Clone, Debug)]
pub struct VisitTicket {
    key: HostKey,
    generation: u64,
    epoch: u64,
    pairing: Option<PairingId>,
}

impl VisitTicket {
    /// The identity the host gave this device in the pairing the ticket is for.
    #[must_use]
    pub const fn pairing(&self) -> Option<DeviceId> {
        match self.pairing {
            Some(id) => Some(id.device_id),
            None => None,
        }
    }
}

/// What the owner answers a visit that asks to be admitted.
pub enum Admit {
    /// The visit may take its turn on the record, which holds no other pairing.
    Admitted {
        /// What the visit holds.
        ticket: VisitTicket,
        /// The turn the visits to the host take, awaited outside the owner.
        gate: Gate,
    },
    /// The record is of another pairing, and is replaced only by [`ContactOwner::replace`].
    Mismatch {
        /// What the record holds now.
        ticket: VisitTicket,
    },
    /// A forget happened since the fence was read, or the host is the one in use: nothing changed.
    Stale,
}

/// What the owner answers a visit that begins.
pub enum Begin {
    /// The visit may go on, over the connection the last visit kept when there is one.
    Go(Option<Arc<Connection>>),
    /// The record is gone, changed, or is the one in use: nothing is taken.
    Refused,
}

/// What a visit found, as the owner is told it.
pub enum Found {
    /// The host answered with its whole inbox.
    Inbox {
        /// The connection the inbox was read over, kept for the next visit.
        connection: Arc<Connection>,
        /// The inbox.
        result: AttentionReadResult,
        /// The sessions by number, or none when the host refused the list.
        sessions: Option<Vec<NumberedSession>>,
    },
    /// The host answered, and no complete inbox came of it.
    Answered {
        /// The connection that answered, kept for the next visit.
        connection: Arc<Connection>,
    },
    /// The host refused.
    Refused {
        /// What the host said.
        refusal: CommandError,
        /// What it refused.
        request: Asked,
    },
    /// The host answered, and this application could not read the answer.
    Unread {
        /// How the host's release compares with this application's, where the difference explains
        /// why the answer could not be read.
        version_fit: Fit,
    },
    /// The host was not reached, or did not answer in time.
    Lost,
}

impl Found {
    fn into_connection(self) -> Option<Arc<Connection>> {
        match self {
            Self::Inbox { connection, .. } | Self::Answered { connection } => Some(connection),
            Self::Refused { .. } | Self::Unread { .. } | Self::Lost => None,
        }
    }
}

/// What the owner answers a visit that commits.
pub enum Committed {
    /// The outcome is applied, and a connection it carried is the record's now.
    Accepted,
    /// The record is not the one the visit began on: nothing is written, and the connection the
    /// outcome carried is given back to be closed.
    Rejected(Option<Arc<Connection>>),
}

/// One host's record, as a pass reads it.
pub struct Row {
    key: HostKey,
    /// What the page names the host by.
    pub reference: String,
    /// What people call the host.
    pub name: String,
    generation: u64,
    /// The page may show an inbox of this host only under this epoch.
    pub inbox_epoch: u64,
    /// What was last read of the host, when something was.
    pub read: Option<Arc<StoredRead>>,
    /// Whether the latest visit returned a successful empty list.
    pub session_list_empty: bool,
}

impl Row {
    /// Takes the read out of the row.
    pub fn clear_read(&mut self) {
        self.read = None;
    }
}

/// The records of some hosts, read together, and the revision they were read at.
pub struct Records {
    /// The revision the owner stood at.
    pub revision: u64,
    /// The record of each host asked about that is held and is not the one in use, in the order
    /// asked.
    pub rows: Vec<Row>,
}

/// A record of another host, as a reconcile reads it.
pub struct Listed {
    /// The identity the host has.
    pub host: DeviceId,
    /// The identity the host gave this device in the pairing the record belongs to.
    pub pairing: DeviceId,
    key: HostKey,
    generation: u64,
    epoch: u64,
}

/// The choice in force and the connection held when they were read together.
pub struct Stand {
    /// The number of the choice.
    pub choice: u64,
    /// The connection held, when one is.
    pub held: Option<Connection>,
}

/// Records that the keeper of a choice ended, when it is dropped. A keeper's task holds it after the
/// guard that wakes the decision, so it is dropped first: the decision that the drop wakes reads an
/// end that is recorded, and not a task that does not read as finished yet.
#[derive(Debug)]
pub struct KeeperEnded {
    owner: Arc<ContactOwner>,
    choice: u64,
}

impl KeeperEnded {
    /// A guard for the keeper of `choice` of `owner`.
    #[must_use]
    pub fn of(owner: &Arc<ContactOwner>, choice: u64) -> Self {
        Self {
            owner: Arc::clone(owner),
            choice,
        }
    }
}

impl Drop for KeeperEnded {
    fn drop(&mut self) {
        self.owner.keeper_ended(self.choice);
    }
}

/// The owner. See the module's description.
pub struct ContactOwner {
    shortcuts: watch::Sender<crate::launch::contact::Host>,
    state: Mutex<State>,
    wake: Notify,
    emitted: watch::Sender<u64>,
    /// Where a suite has paused the owner's tasks.
    #[cfg(feature = "testing")]
    pauses: testing::Pauses,
}

impl std::fmt::Debug for ContactOwner {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ContactOwner")
            .finish_non_exhaustive()
    }
}

impl Default for ContactOwner {
    fn default() -> Self {
        Self::with_clock(system_clock())
    }
}

impl ContactOwner {
    /// An owner that has not reached anything.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// An owner whose loss stamps come from `clock`.
    #[must_use]
    pub fn with_clock(clock: Clock) -> Self {
        Self {
            state: Mutex::new(State::new(clock)),
            shortcuts: watch::channel(Default::default()).0,
            wake: Notify::new(),
            emitted: watch::channel(0).0,
            #[cfg(feature = "testing")]
            pauses: testing::Pauses::default(),
        }
    }

    pub(crate) fn shortcuts(&self) -> watch::Receiver<crate::launch::contact::Host> {
        self.shortcuts.subscribe()
    }

    fn lock(&self) -> Guard<'_> {
        Guard::new(self.state.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Applies one change under the mutex, publishes what the page sees of it, and returns what it
    /// answered with what it removed.
    fn commit<T>(&self, change: impl FnOnce(&mut State, &mut Disposal) -> T) -> Applied<T> {
        let mut disposal = Disposal::default();
        let (value, revision, told) = {
            let mut state = self.lock();
            let value = change(&mut state, &mut disposal);
            let told = state.publish();
            // The publisher cannot see this revision until we release the owner.
            let pairing = state
                .in_use
                .and_then(|key| state.hosts.get(&key)?.pairing)
                .filter(|_| state.last.connected && state.last.paired);
            let input = state.last.rights.as_ref().is_some_and(|rights| {
                rights.contains(&kr_protocol::rights::ActionRight::TerminalInput)
            });
            self.shortcuts.send_if_modified(|current| {
                current.update(pairing, state.link, input, state.revision)
            });
            (value, state.revision, told)
        };
        if told {
            self.wake.notify_one();
        }
        Applied {
            value,
            revision,
            disposal,
        }
    }

    /// A choice of host: ends the choice before it and starts the one for `target`, whose number is
    /// the answer. The host left behind keeps only a loss; the host chosen keeps a loss it had.
    pub fn choose(&self, target: &Target, reason: &str) -> Applied<u64> {
        self.commit(|state, disposal| {
            state.end_choice(disposal);
            state.set_reason(Some(reason.to_owned()), Cause::Own, Fit::Unknown);
            let left = state.in_use.replace(target.key());
            let key = target.key();
            // A record of another pairing is a new record: what the old one held goes with it.
            if state
                .hosts
                .get(&key)
                .is_some_and(|record| record.pairing != target.pairing())
                && let Some(old) = state.hosts.remove(&key)
            {
                disposal.record(old);
            }
            let (generation, epoch) = (state.next(), state.next());
            state
                .hosts
                .entry(key)
                .or_insert_with(|| State::record_of(target, generation, epoch));
            // Each host that changes role gets an epoch of its own and loses what was read of it.
            for each in [left, Some(key)].into_iter().flatten() {
                let epoch = state.next();
                if let Some(record) = state.hosts.get_mut(&each) {
                    record.inbox_epoch = epoch;
                    disposal.reads.extend(record.read.take());
                    disposal.visits.extend(record.visit.connection.take());
                    record.unreads = Unreads::default();
                    // Only a loss is kept of a host.
                    if !matches!(record.contact, HostContact::OutOfContact { .. }) {
                        record.contact = HostContact::Unknown;
                    }
                }
            }
            if let (Target::Paired { name, .. }, Some(record)) = (target, state.hosts.get_mut(&key))
            {
                record.name.clone_from(name);
            }
            state.choice
        })
    }

    /// Says why the decision that takes a pairing up cannot be made, or, with `None`, that it can.
    /// Where the words are read, and what takes them away besides this, is
    /// `State::shown_reason`. Words that are already the ones said change nothing, so nothing is
    /// published and nobody is woken.
    ///
    /// The caller holds the choice gate, as the writers that take the words away do: a choice that
    /// ends, a choice made and a forget. The decision writes its words in the hold that holds its
    /// settle step, so no act that takes them away can come between the step and the words, and no
    /// number of a choice is compared.
    pub fn say_takeup(&self, words: Option<&str>) {
        drop(self.commit(|state, _| {
            if state.takeup.as_deref() != words {
                state.takeup = words.map(str::to_owned);
            }
        }));
    }

    /// Keeps the task of `choice`, unless another choice has been made: then the handle is given
    /// back to be ended.
    pub fn set_task(&self, choice: u64, task: tauri::async_runtime::JoinHandle<()>) -> Disposal {
        self.commit(|state, disposal| {
            if state.choice == choice {
                disposal.task(state.task.replace(Held::new(task)));
            } else {
                disposal.task = Some(Held::new(task));
            }
        })
        .disposal
    }

    /// The try for `choice` has run past the slow mark. The page is told that it is still running
    /// when no connection is held and the standing words are those of a host that was not reached.
    /// Nothing is written for another choice (`StaleChoice`), while a connection is held
    /// (`SlotBusy`) or when the standing words are another's (`Kept`).
    pub fn try_is_slow(&self, choice: u64) -> Applied<Wrote> {
        self.commit(|state, _| {
            if state.choice != choice {
                return Wrote::StaleChoice;
            }
            if state.slot.is_some() {
                return Wrote::SlotBusy;
            }
            if state.cause != Cause::Unreached {
                return Wrote::Kept;
            }
            state.mark();
            Wrote::Applied
        })
    }

    /// The try for `choice` ended with no result to write, or its task is unwinding: the mark of a
    /// slow try comes off while the choice is still the one in force.
    pub fn try_gave_up(&self, choice: u64) -> Applied<Wrote> {
        self.commit(|state, _| {
            if state.choice != choice {
                return Wrote::StaleChoice;
            }
            state.unmark();
            Wrote::Applied
        })
    }

    /// A host this device no longer holds a record of. The fence moves whether or not a record
    /// exists. When the host was in use its connection and choice end, and none is in use. The
    /// answer is whether it was. The take-up's sentence goes whether or not the host was in use: the
    /// next decision says again what is still true. A host that was in use takes `reason` as the
    /// standing words, or none where `reason` is none.
    pub fn forget(&self, host: DeviceId, reason: Option<&str>) -> Applied<bool> {
        self.commit(|state, disposal| {
            state.fence += 1;
            state.takeup = None;
            let key = HostKey::Paired(host);
            if let Some(record) = state.hosts.remove(&key) {
                disposal.record(record);
            }
            let was_in_use = state.in_use == Some(key);
            if was_in_use {
                state.end_choice(disposal);
                state.in_use = None;
                state.set_reason(reason.map(str::to_owned), Cause::Own, Fit::Unknown);
            }
            was_in_use
        })
    }

    /// Ends the choice in force when it is a keeper's choice of a pairing other than `keep`: the
    /// choice number advances, so a keeper that connects late is refused as stale, and its task,
    /// its connection and their sessions go. The host on this machine and a state with no choice
    /// are left as they are. The host left behind keeps only a loss, as in a choice of another
    /// host. The answer is whether the choice ended. The words of the choice that ended are
    /// cleared, and no sentence takes their place.
    pub fn end_choice_unless(&self, keep: Option<&PairingId>) -> Applied<bool> {
        self.commit(|state, disposal| {
            let Some(key @ HostKey::Paired(_)) = state.in_use else {
                return false;
            };
            let for_keep = keep.is_some_and(|id| {
                state
                    .hosts
                    .get(&key)
                    .is_some_and(|record| record.pairing.as_ref() == Some(id))
            });
            if for_keep {
                return false;
            }
            state.end_choice(disposal);
            state.in_use = None;
            // The words of the choice that ended are no longer true, and the step writes no
            // sentence of its own: the standing words are none.
            state.set_reason(None, Cause::Own, Fit::Unknown);
            let epoch = state.next();
            if let Some(record) = state.hosts.get_mut(&key) {
                record.inbox_epoch = epoch;
                disposal.reads.extend(record.read.take());
                disposal.visits.extend(record.visit.connection.take());
                record.unreads = Unreads::default();
                if !matches!(record.contact, HostContact::OutOfContact { .. }) {
                    record.contact = HostContact::Unknown;
                }
            }
            true
        })
    }

    /// The number of the choice in force, which advances with every choice that ends.
    #[must_use]
    pub fn choice(&self) -> u64 {
        self.lock().choice
    }

    /// The choice in force as the settle step compares it: the host on this machine, a keeper's
    /// choice of one pairing, or none.
    #[must_use]
    pub fn holding(&self) -> Holding {
        let state = self.lock();
        match state.in_use {
            Some(HostKey::Local) => Holding::Own,
            Some(key @ HostKey::Paired(_)) => state
                .hosts
                .get(&key)
                .and_then(|record| record.pairing)
                .map_or(Holding::Nothing, Holding::Pairing),
            None => Holding::Nothing,
        }
    }

    /// A connection that reached the host, for `choice`. `last` is the session the keeper last
    /// supervised: the slot may hold it, or nothing.
    pub fn reached(
        &self,
        choice: u64,
        last: Option<&Arc<Session>>,
        connection: Connection,
    ) -> Applied<Reach> {
        self.commit(|state, disposal| {
            if state.choice != choice {
                return Reach::StaleChoice(connection);
            }
            if !state.free_for(last) {
                return Reach::SlotBusy(connection);
            }
            let link = state.install(connection, disposal);
            state.set_reason(None, Cause::Own, Fit::Unknown);
            state.apply(Outcome::InContact);
            Reach::Reached(link)
        })
    }

    /// An attempt for `choice` that did not reach the host. `fit` is how the host's release
    /// compared with this application's in that attempt, unknown when the attempt ended before the
    /// host said which release it is.
    pub fn failed(
        &self,
        choice: u64,
        last: Option<&Arc<Session>>,
        outcome: Outcome,
        cause: Cause,
        fit: Fit,
        reason: &str,
    ) -> Applied<Wrote> {
        self.commit(|state, disposal| {
            if state.choice != choice {
                return Wrote::StaleChoice;
            }
            if !state.free_for(last) {
                return Wrote::SlotBusy;
            }
            disposal.connection(state.slot.take());
            state.set_reason(Some(reason.to_owned()), cause, fit);
            state.apply(outcome);
            Wrote::Applied
        })
    }

    /// The lease kept for `session` stopped, for `choice`: the connection is removed and the
    /// outcome the stop is applied in one step. Nothing is written for another choice or another
    /// session.
    pub fn lease_stopped(
        &self,
        choice: u64,
        session: &Arc<Session>,
        outcome: Outcome,
        cause: Cause,
        reason: &str,
    ) -> Applied<bool> {
        self.commit(|state, disposal| {
            if state.choice != choice || !state.holds(session) {
                return false;
            }
            disposal.connection(state.slot.take());
            state.set_reason(Some(reason.to_owned()), cause, Fit::Unknown);
            state.apply(outcome);
            true
        })
    }

    /// The connection `session` ended. Nothing is written when another connection has taken its
    /// place.
    pub fn ended(
        &self,
        session: &Arc<Session>,
        outcome: Outcome,
        cause: Cause,
        reason: &str,
    ) -> Applied<bool> {
        self.commit(|state, disposal| {
            if !state.holds(session) {
                return false;
            }
            disposal.connection(state.slot.take());
            state.set_reason(Some(reason.to_owned()), cause, Fit::Unknown);
            state.apply(outcome);
            true
        })
    }

    /// `fresh` takes the place of the connection `withdrawn`, when that is the one held. `events`
    /// is the receiver of `fresh`'s events, taken before this call. The withdrawn session is closed
    /// when the answer is dropped. A replacement that is not wanted is given back in the disposal.
    pub fn replaced(
        &self,
        withdrawn: &Arc<Session>,
        fresh: Connection,
        events: broadcast::Receiver<Notification>,
    ) -> Applied<bool> {
        self.commit(|state, disposal| {
            if !state.holds(withdrawn) {
                disposal.connection(Some(Held::new(fresh)));
                disposal.receivers.push(Held::new(events));
                return false;
            }
            state.install(fresh, disposal);
            disposal.sessions.push(Arc::clone(withdrawn));
            state.replaced += 1;
            // The withdrawn connection's results are not valid on the new one.
            if let Some(key) = state.in_use {
                let epoch = state.next();
                if let Some(record) = state.hosts.get_mut(&key) {
                    record.inbox_epoch = epoch;
                    disposal.reads.extend(record.read.take());
                    // A refusal of a read on the withdrawn connection is not one of the new, and
                    // neither is an answer of it that was not read, of any of the reads: the
                    // replacement follows an answer that was read.
                    record.unreads = Unreads::default();
                    if matches!(
                        record.contact,
                        HostContact::Refused {
                            request: Asked::AttentionRead,
                            ..
                        } | HostContact::Unread { .. }
                    ) {
                        record.contact = HostContact::InContact;
                    }
                }
            }
            // This change is published as the next revision: link and the count both moved.
            let revision = state.revision + 1;
            disposal.adoption(state.adoption.replace(Adoption {
                events: Held::new(events),
                revision,
            }));
            true
        })
    }

    /// The session the keeper supervised has ended (or it has supervised none): what to do next.
    /// No liveness is tested here.
    pub fn adopt(&self, choice: u64, ended: Option<&Arc<Session>>) -> Adopt {
        let mut guard = self.lock();
        let state = &mut *guard;
        if state.choice != choice {
            return Adopt::Stale;
        }
        let Some(held) = state.slot.as_ref() else {
            return Adopt::None;
        };
        if ended.is_some_and(|ended| Arc::ptr_eq(&held.get().session(), ended)) {
            return Adopt::None;
        }
        let Some(adoption) = state.adoption.take() else {
            return Adopt::None;
        };
        Adopt::Candidate {
            connection: held.get().clone(),
            events: adoption.events.into_inner(),
            revision: adoption.revision,
            link: state.link,
        }
    }

    /// An active read begins. It takes the next serial of its kind for the host in use.
    ///
    /// # Errors
    ///
    /// Returns `HOST_NOT_CONFIGURED` when no connection is held.
    pub fn read_started(&self, kind: ReadKind) -> Result<Ticket, CommandError> {
        let mut guard = self.lock();
        let state = &mut *guard;
        let (session, fit) = state
            .slot
            .as_ref()
            .map(|held| (held.get().session(), held.get().fit()))
            .ok_or_else(CommandError::not_connected)?;
        let in_use = state.in_use;
        let (host, epoch, generation, serial) =
            match in_use.and_then(|key| state.hosts.get_mut(&key).map(|record| (key, record))) {
                Some((key, record)) => {
                    let serial = record.orders.begin(kind);
                    let host = match key {
                        HostKey::Local => KeyHost::Local,
                        HostKey::Paired(_) => KeyHost::Paired {
                            reference: record.reference.clone().unwrap_or_default(),
                        },
                    };
                    (Some(host), record.inbox_epoch, record.generation, serial)
                }
                None => (None, 0, 0, 0),
            };
        Ok(Ticket {
            choice: state.choice,
            session: Held::new(session),
            fit,
            generation,
            serial,
            kind,
            key: ReadKey {
                host,
                epoch,
                link: state.link,
            },
        })
    }

    /// An active read has its answer. When the choice, the connection or the record it began under
    /// has changed the read is superseded and writes nothing. Otherwise a read of the inbox whose
    /// serial is above every serial of the inbox applied writes what it learned of contact, and an
    /// older one writes none and is still answered; a read of the sessions writes only that its
    /// answer was not read, and that one was, when its serial is above every serial of its own kind
    /// applied.
    pub fn read_finished(&self, ticket: &Ticket, outcome: ReadOutcome) -> Applied<Finish> {
        self.commit(|state, disposal| {
            let key = state.in_use;
            let generation = key
                .and_then(|key| state.hosts.get(&key))
                .map_or(0, |record| record.generation);
            if state.choice != ticket.choice
                || !state.holds(ticket.session.get())
                || generation != ticket.generation
            {
                return Finish::Superseded;
            }
            let Some(key) = key else {
                return Finish::Finished;
            };
            if ticket.kind != ReadKind::Contact {
                // The sessions are no part of the inbox: a read of them has an order of its own
                // kind, ends no refusal of the inbox and drops no inbox that was read. It notes
                // only whether its own latest answer could not be read, and only where it is newer
                // than the reads of its kind that were applied; any other end says nothing.
                match outcome {
                    ReadOutcome::Unread { version_fit } => {
                        if state.applies(key, ticket.kind, ticket.serial) {
                            state.note_read(key, ticket.kind, Some(version_fit));
                        }
                    }
                    ReadOutcome::Answered | ReadOutcome::Refused { .. } => {
                        if state.applies(key, ticket.kind, ticket.serial) {
                            state.note_read(key, ticket.kind, None);
                        }
                    }
                    ReadOutcome::Nothing => {}
                }
                return Finish::Finished;
            }
            if state.applies(key, ticket.kind, ticket.serial) {
                match outcome {
                    ReadOutcome::Refused { refusal, request } => {
                        state.apply_to(key, Outcome::Refused { refusal, request });
                        state.note_read(key, ticket.kind, None);
                        if let Some(record) = state.hosts.get_mut(&key) {
                            disposal.reads.extend(record.read.take());
                        }
                    }
                    ReadOutcome::Unread { version_fit } => {
                        state.end_an_inbox_refusal(key);
                        state.note_read(key, ticket.kind, Some(version_fit));
                        if let Some(record) = state.hosts.get_mut(&key) {
                            disposal.reads.extend(record.read.take());
                        }
                    }
                    ReadOutcome::Answered => {
                        state.end_an_inbox_refusal(key);
                        state.note_read(key, ticket.kind, None);
                    }
                    ReadOutcome::Nothing => {}
                }
            }
            Finish::Finished
        })
    }

    // The visits.

    /// Admits a visit to `target`, which was listed while the fence stood at `fence`. A record of
    /// the host is made when there is none (it holds no outcome, so the page does not see it); a
    /// record of another pairing is answered and left as it is.
    pub fn admit(&self, target: &Target, fence: u64) -> Applied<Admit> {
        self.commit(|state, _| {
            let key = target.key();
            if key == HostKey::Local || state.fence != fence || state.in_use == Some(key) {
                return Admit::Stale;
            }
            match state.hosts.get(&key) {
                Some(record) if record.pairing != target.pairing() => Admit::Mismatch {
                    ticket: ticket_of(key, record),
                },
                Some(record) => Admit::Admitted {
                    ticket: ticket_of(key, record),
                    gate: Arc::clone(&record.visit.gate),
                },
                None => {
                    let (generation, epoch) = (state.next(), state.next());
                    let record = State::record_of(target, generation, epoch);
                    let admitted = Admit::Admitted {
                        ticket: ticket_of(key, &record),
                        gate: Arc::clone(&record.visit.gate),
                    };
                    state.hosts.insert(key, record);
                    admitted
                }
            }
        })
    }

    /// Replaces the record `ticket` names, which holds another pairing, with one for `target`. It is
    /// accepted only while the record has the generation and epoch of the ticket and is still one of
    /// the other hosts, and the fence is still `fence`; what the old record held goes with it.
    pub fn replace(&self, ticket: &VisitTicket, target: &Target, fence: u64) -> Applied<Admit> {
        self.commit(|state, disposal| {
            let key = target.key();
            let unchanged = state.hosts.get(&key).is_some_and(|record| {
                record.generation == ticket.generation && record.inbox_epoch == ticket.epoch
            });
            if key != ticket.key || state.fence != fence || state.in_use == Some(key) || !unchanged
            {
                return Admit::Stale;
            }
            if let Some(old) = state.hosts.remove(&key) {
                disposal.record(old);
            }
            let (generation, epoch) = (state.next(), state.next());
            let record = State::record_of(target, generation, epoch);
            let admitted = Admit::Admitted {
                ticket: ticket_of(key, &record),
                gate: Arc::clone(&record.visit.gate),
            };
            state.hosts.insert(key, record);
            admitted
        })
    }

    /// A visit that holds its turn begins: the record must still be the one it was admitted on and
    /// not the one in use. The connection the last visit kept is taken.
    pub fn begin_visit(&self, ticket: &VisitTicket) -> Applied<Begin> {
        self.commit(|state, _| {
            let in_use = state.in_use == Some(ticket.key);
            match state.hosts.get_mut(&ticket.key) {
                Some(record)
                    if !in_use
                        && record.generation == ticket.generation
                        && record.inbox_epoch == ticket.epoch =>
                {
                    Begin::Go(record.visit.connection.take().map(Held::into_inner))
                }
                _ => Begin::Refused,
            }
        })
    }

    /// A visit that ends without writing anything lets go of its record, when the record is the one
    /// it was admitted on (the generation and the epoch of the ticket, and not the host in use,
    /// whose choice moved the epoch and which holds nothing until its first dial ends) and holds no
    /// outcome, no read and no connection. It makes no event.
    pub fn discard(&self, ticket: &VisitTicket) -> Applied<()> {
        self.commit(|state, disposal| {
            let bare = state.in_use != Some(ticket.key)
                && state.hosts.get(&ticket.key).is_some_and(|record| {
                    record.generation == ticket.generation
                        && record.inbox_epoch == ticket.epoch
                        && record.contact == HostContact::Unknown
                        && record.read.is_none()
                        && record.visit.connection.is_none()
                });
            if bare && let Some(record) = state.hosts.remove(&ticket.key) {
                disposal.record(record);
            }
        })
    }

    /// A visit has found what it found. It is accepted only while the record has the generation and
    /// epoch the visit was admitted on and is not the one in use, and then it is applied in one
    /// step: the contact, the read it stored (dated and numbered here), and the connection it kept.
    pub fn commit_visit(&self, ticket: &VisitTicket, found: Found) -> Applied<Committed> {
        self.commit(|state, disposal| {
            let key = ticket.key;
            let current = state.in_use != Some(key)
                && state.hosts.get(&key).is_some_and(|record| {
                    record.generation == ticket.generation && record.inbox_epoch == ticket.epoch
                });
            if !current {
                return Committed::Rejected(found.into_connection());
            }
            // Lost and incomplete visits retain the last inbox, but cannot confirm zero.
            if let Some(record) = state.hosts.get_mut(&key) {
                record.visit.session_list_empty =
                    matches!(&found, Found::Inbox { sessions: Some(rows), .. } if rows.is_empty());
            }
            let now = (state.clock)();
            match found {
                Found::Inbox {
                    connection,
                    result,
                    sessions,
                } => {
                    state.apply_to(key, Outcome::InContact);
                    let serial = state.next();
                    if let Some(record) = state.hosts.get_mut(&key) {
                        disposal
                            .reads
                            .extend(record.read.replace(Arc::new(StoredRead {
                                serial,
                                read_at_ms: now,
                                result,
                                sessions: sessions.unwrap_or_default(),
                                origin: Held::new(Arc::clone(&connection)),
                            })));
                        disposal
                            .visits
                            .extend(record.visit.connection.replace(Held::new(connection)));
                    }
                }
                Found::Answered { connection } => {
                    state.apply_to(key, Outcome::InContact);
                    if let Some(record) = state.hosts.get_mut(&key) {
                        disposal
                            .visits
                            .extend(record.visit.connection.replace(Held::new(connection)));
                    }
                }
                Found::Refused { refusal, request } => {
                    state.apply_to(key, Outcome::Refused { refusal, request });
                    if let Some(record) = state.hosts.get_mut(&key) {
                        disposal.reads.extend(record.read.take());
                        disposal.visits.extend(record.visit.connection.take());
                    }
                }
                Found::Unread { version_fit } => {
                    state.apply_to(key, Outcome::Unread { version_fit });
                    if let Some(record) = state.hosts.get_mut(&key) {
                        disposal.reads.extend(record.read.take());
                        disposal.visits.extend(record.visit.connection.take());
                    }
                }
                Found::Lost => state.apply_to(key, Outcome::Lost),
            }
            Committed::Accepted
        })
    }

    /// The records of `hosts`, read together: each one that is held and is not the one in use, in
    /// the order asked, with the revision they were read at. A read is a pointer, not its items.
    #[must_use]
    pub fn records(&self, hosts: &[DeviceId]) -> Records {
        let state = self.lock();
        let rows = hosts
            .iter()
            .filter_map(|host| {
                let key = HostKey::Paired(*host);
                if state.in_use == Some(key) {
                    return None;
                }
                state.hosts.get(&key).map(|record| Row {
                    key,
                    reference: record.reference.clone().unwrap_or_default(),
                    name: record.name.clone(),
                    generation: record.generation,
                    inbox_epoch: record.inbox_epoch,
                    read: record.read.clone(),
                    session_list_empty: record.visit.session_list_empty,
                })
            })
            .collect();
        Records {
            revision: state.revision,
            rows,
        }
    }

    /// Retires what was read of a host over a connection that this device ended: the contact becomes
    /// the refusal, the read and the connection kept go, and the epoch moves under its rule. It is
    /// accepted only while the record has the row's generation and still holds a read over the same
    /// connection. The answer is whether it was.
    pub fn retire_read(&self, row: &Row, refusal: CommandError) -> Applied<bool> {
        self.commit(|state, disposal| {
            let current = state.in_use != Some(row.key)
                && state.hosts.get(&row.key).is_some_and(|record| {
                    record.generation == row.generation
                        && match (&record.read, &row.read) {
                            (Some(held), Some(seen)) => Arc::ptr_eq(held.origin(), seen.origin()),
                            _ => false,
                        }
                });
            if !current {
                return false;
            }
            state.apply_to(
                row.key,
                Outcome::Refused {
                    refusal,
                    request: Asked::Connection,
                },
            );
            if let Some(record) = state.hosts.get_mut(&row.key) {
                disposal.reads.extend(record.read.take());
                disposal.visits.extend(record.visit.connection.take());
            }
            true
        })
    }

    /// The records of the other hosts, for a pass that reconciles them with the pairing list.
    #[must_use]
    pub fn paired_records(&self) -> Vec<Listed> {
        let state = self.lock();
        state
            .hosts
            .iter()
            .filter(|(key, _)| state.in_use != Some(**key))
            .filter_map(|(key, record)| match (key, record.pairing) {
                (HostKey::Paired(host), Some(pairing)) => Some(Listed {
                    host: *host,
                    pairing: pairing.device_id,
                    key: *key,
                    generation: record.generation,
                    epoch: record.inbox_epoch,
                }),
                _ => None,
            })
            .collect()
    }

    /// Removes a record the pass found to be of a pairing that no longer exists. It is accepted only
    /// while the record is unchanged and is not the one in use; its read and its connection go, and
    /// the removal is published. The answer is whether it was.
    pub fn remove_record(&self, listed: &Listed) -> Applied<bool> {
        self.commit(|state, disposal| {
            let current = state.in_use != Some(listed.key)
                && state.hosts.get(&listed.key).is_some_and(|record| {
                    record.generation == listed.generation && record.inbox_epoch == listed.epoch
                });
            if current && let Some(record) = state.hosts.remove(&listed.key) {
                disposal.record(record);
            }
            current
        })
    }

    /// Whether the choice in force is for exactly the pairing `id` and the task that keeps its
    /// connection has not ended.
    #[must_use]
    pub fn keeps_pairing(&self, id: &PairingId) -> bool {
        let state = self.lock();
        let key = HostKey::Paired(id.host_device_id);
        state.in_use == Some(key)
            && state
                .hosts
                .get(&key)
                .is_some_and(|record| record.pairing.as_ref() == Some(id))
            && state.keeper_runs()
    }

    /// Records that the keeper of `choice` has ended. It is told before anything is woken to look for
    /// the keeper, so that what looks reads an end that is recorded: see [`KeeperEnded`].
    pub fn keeper_ended(&self, choice: u64) {
        drop(self.commit(|state, _| {
            state.ended = state.ended.max(choice);
        }));
    }

    /// Whether the choice in force is the host on this machine.
    #[must_use]
    pub fn keeps_own_host(&self) -> bool {
        self.lock().in_use == Some(HostKey::Local)
    }

    /// The words that the take-up stored, whether or not the connection's state shows them now, for
    /// a suite that reads what a decision stored.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn stored_takeup_words(&self) -> Option<String> {
        self.lock().takeup.clone()
    }

    // The readers of the slot.

    /// The connection held.
    #[must_use]
    pub fn held(&self) -> Option<Connection> {
        self.lock().slot.as_ref().map(|held| held.get().clone())
    }

    /// The connection held and the number it was installed as, read together under one lock, so a
    /// later read is never paired with an older connection.
    #[must_use]
    pub fn installed(&self) -> Option<(u64, Connection)> {
        let state = self.lock();
        state
            .slot
            .as_ref()
            .map(|held| (state.link, held.get().clone()))
    }

    /// The choice in force and the connection held, read together. A reader that must ask
    /// something else outside the owner takes this first and asks [`Self::stands_as`] afterwards.
    #[must_use]
    pub fn stand(&self) -> Stand {
        let state = self.lock();
        Stand {
            choice: state.choice,
            held: state.slot.as_ref().map(|held| held.get().clone()),
        }
    }

    /// Whether the choice in force and the connection held are still what `stand` read: the same
    /// choice number, and the same session or none.
    #[must_use]
    pub fn stands_as(&self, stand: &Stand) -> bool {
        let state = self.lock();
        state.choice == stand.choice
            && match (&state.slot, &stand.held) {
                (None, None) => true,
                (Some(now), Some(then)) => Arc::ptr_eq(&now.get().session(), &then.session()),
                _ => false,
            }
    }

    /// What the page sees now, as a publication.
    #[must_use]
    pub fn snapshot(&self) -> Publication {
        let state = self.lock();
        Publication {
            revision: state.revision,
            visible: state.last.clone(),
        }
    }

    /// The revision the owner stands at.
    #[must_use]
    pub fn revision(&self) -> u64 {
        self.lock().revision
    }

    /// What the page missed since the revision `after`.
    #[must_use]
    pub fn since(&self, after: u64) -> Since {
        let state = self.lock();
        let oldest = state
            .log
            .front()
            .map_or(state.revision + 1, |first| first.revision);
        if after > state.revision || after + 1 < oldest {
            return Since {
                revision: state.revision,
                states: vec![Publication {
                    revision: state.revision,
                    visible: state.last.clone(),
                }],
                resync: true,
            };
        }
        Since {
            revision: state.revision,
            states: state
                .log
                .iter()
                .filter(|published| published.revision > after)
                .map(|published| (**published).clone())
                .collect(),
            resync: false,
        }
    }

    /// Takes the next publication the publisher has not taken, in order. It stays in the log until
    /// [`Self::told`] is called for it.
    fn next_unemitted(&self) -> Option<Arc<Publication>> {
        let mut state = self.lock();
        let next = state.taken + 1;
        let found = state
            .log
            .iter()
            .find(|published| published.revision == next)
            .cloned()?;
        state.taken = next;
        Some(found)
    }

    /// The publisher has attempted the emit of `revision`, and a failed attempt counts: the
    /// publication may leave the log once it is beyond the kept ones, and whoever waits for it is let
    /// go.
    fn told(&self, revision: u64) {
        {
            let mut state = self.lock();
            state.told = revision;
            state.trim();
        }
        self.emitted.send_replace(revision);
    }

    /// Waits until the publisher has told `revision`, for at most `within`. Returns whether it was
    /// told. A revision that is never told does not hold the caller beyond the bound.
    pub async fn emitted_through(&self, revision: u64, within: Duration) -> bool {
        let mut told = self.emitted.subscribe();
        tokio::time::timeout(within, told.wait_for(|told| *told >= revision))
            .await
            .is_ok()
    }

    /// How long a connection's first events wait for the state that announces them.
    #[cfg(not(feature = "testing"))]
    #[allow(
        clippy::unused_self,
        reason = "the one form of the call; a suite sets its own under `testing`"
    )]
    pub(crate) const fn state_first_within(&self) -> Duration {
        STATE_FIRST_WITHIN
    }

    /// The lifecycle fence: every forget adds one, whether or not a record exists. A visit takes it
    /// before it verifies the pairing it was listed under, and is admitted only while it is still
    /// the same.
    #[must_use]
    pub fn fence(&self) -> u64 {
        self.lock().fence
    }
}

impl Drop for ContactOwner {
    fn drop(&mut self) {
        self.wake.notify_one();
    }
}

fn ticket_of(key: HostKey, record: &Record) -> VisitTicket {
    VisitTicket {
        key,
        generation: record.generation,
        epoch: record.inbox_epoch,
        pairing: record.pairing,
    }
}

/// Tells the page one publication, and hands it to the suite's tap.
fn tell<R: Runtime>(app: &AppHandle<R>, published: &Publication) {
    #[cfg(feature = "testing")]
    crate::told::tap(app, CONNECTION_EVENT, published);
    let _ = app.emit(CONNECTION_EVENT, published);
}

/// Starts the one task that tells the page each publication, in order, once. It is started where
/// the state is managed, after the application is built.
pub fn serve<R: Runtime>(app: &AppHandle<R>) {
    let Some(state) = app.try_state::<AppState>() else {
        return;
    };
    let owner = Arc::clone(state.contact_owner());
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            owner.wake.notified().await;
            while let Some(published) = owner.next_unemitted() {
                #[cfg(feature = "testing")]
                owner.before_telling().await;
                #[cfg(feature = "testing")]
                let lost = owner.loses_the_emit();
                #[cfg(not(feature = "testing"))]
                let lost = false;
                if !lost {
                    tell(&app, &published);
                }
                owner.told(published.revision);
            }
        }
    });
}

/// Seams the application's own suites act through.
#[cfg(feature = "testing")]
pub mod testing {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Mutex, PoisonError};
    use std::time::Duration;

    use kr_client::Session;
    use tokio::sync::{mpsc, oneshot};

    use super::{
        Adoption, Arc, AttentionReadResult, Connection, ContactOwner, DROPPED_UNDER_GUARD, Held,
        HostKey, StoredRead,
    };

    /// How many resources the calling thread has dropped while it held the owner's mutex.
    #[must_use]
    pub fn dropped_under_the_guard() -> u64 {
        DROPPED_UNDER_GUARD.with(std::cell::Cell::get)
    }

    /// A pause a suite set at one place of the owner's tasks. The task that reaches the place waits
    /// until the hold is released or dropped.
    #[derive(Debug)]
    pub struct Hold {
        reached: oneshot::Receiver<()>,
        release: oneshot::Sender<()>,
    }

    impl Hold {
        /// Resolves once a task has reached the place and waits there.
        pub async fn reached(&mut self) {
            let _ = (&mut self.reached).await;
        }

        /// Lets the waiting task go on.
        pub fn release(self) {
            let _ = self.release.send(());
        }
    }

    /// One place a task can be paused at.
    #[derive(Debug, Default)]
    pub(super) struct Place(Mutex<Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>>);

    impl Place {
        fn set(&self) -> Hold {
            let (reached, reached_by) = oneshot::channel();
            let (release, released) = oneshot::channel();
            *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some((reached, released));
            Hold {
                reached: reached_by,
                release,
            }
        }

        /// Waits here when a suite paused this place, once.
        pub(super) async fn wait(&self) {
            let held = self.0.lock().unwrap_or_else(PoisonError::into_inner).take();
            if let Some((reached, released)) = held {
                let _ = reached.send(());
                let _ = released.await;
            }
        }
    }

    /// A lease stop the keeper has reported and acted on, held at the keeper's checkpoint until it is
    /// released.
    #[derive(Debug)]
    pub struct Stop {
        /// The session the stop was for.
        pub session: Arc<Session>,
        release: oneshot::Sender<()>,
    }

    impl Stop {
        /// Lets the keeper go on.
        pub fn release(self) {
            let _ = self.release.send(());
        }
    }

    /// An active read that has its answer in hand, held before the owner is told of it, until it
    /// is released.
    #[derive(Debug)]
    pub struct ReadHold {
        /// The command that made the read.
        pub command: &'static str,
        release: oneshot::Sender<()>,
    }

    impl ReadHold {
        /// Lets the read go on.
        pub fn release(self) {
            let _ = self.release.send(());
        }
    }

    /// Every place a task of the owner can be paused at.
    #[derive(Debug, Default)]
    pub(super) struct Pauses {
        publisher: Place,
        adoption: Place,
        stops: Mutex<Option<mpsc::UnboundedSender<Stop>>>,
        reads: Mutex<Option<mpsc::UnboundedSender<ReadHold>>>,
        state_wait: Mutex<Option<Duration>>,
        lose_emits: AtomicUsize,
    }

    impl ContactOwner {
        /// Pauses the publisher after it has taken its next publication and before it tells it.
        #[must_use]
        pub fn hold_the_publisher(&self) -> Hold {
            self.pauses.publisher.set()
        }

        pub(super) async fn before_telling(&self) {
            self.pauses.publisher.wait().await;
        }

        /// Pauses the keeper after the connection it supervised has ended and before it asks for a
        /// replacement to take up.
        #[must_use]
        pub fn hold_adoption(&self) -> Hold {
            self.pauses.adoption.set()
        }

        pub(crate) async fn before_adopting(&self) {
            self.pauses.adoption.wait().await;
        }

        /// Whether a replacement waits for the keeper to take it up.
        #[must_use]
        pub fn adoption_pending(&self) -> bool {
            self.lock().adoption.is_some()
        }

        /// Hands every lease stop the keeper acts on to the returned receiver, held at the
        /// keeper's checkpoint after the place where it closes the stopped session and before it
        /// waits for the connection to end, until the stop is released.
        #[must_use]
        pub fn watch_stops(&self) -> mpsc::UnboundedReceiver<Stop> {
            let (watching, stops) = mpsc::unbounded_channel();
            *self
                .pauses
                .stops
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(watching);
            stops
        }

        pub(crate) async fn at_the_stop(&self, session: &Arc<Session>) {
            let watching = self
                .pauses
                .stops
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            if let Some(watching) = watching {
                let (release, released) = oneshot::channel();
                let sent = watching.send(Stop {
                    session: Arc::clone(session),
                    release,
                });
                if sent.is_ok() {
                    let _ = released.await;
                }
            }
        }

        /// Hands every active read that has its answer in hand to the returned receiver, held
        /// after the read was answered and before the owner is told of it, until it is released.
        /// Reads are held in the order they reach the place and may be released in any order.
        #[must_use]
        pub fn watch_reads(&self) -> mpsc::UnboundedReceiver<ReadHold> {
            let (watching, reads) = mpsc::unbounded_channel();
            *self
                .pauses
                .reads
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(watching);
            reads
        }

        pub(crate) async fn at_the_read(&self, command: &'static str) {
            let watching = self
                .pauses
                .reads
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            if let Some(watching) = watching {
                let (release, released) = oneshot::channel();
                if watching.send(ReadHold { command, release }).is_ok() {
                    let _ = released.await;
                }
            }
        }

        /// Sets how long a connection's first events wait for the state that announces them, from
        /// now on: a bound on a wait that exists for order.
        pub fn wait_for_the_state_at_most(&self, within: Duration) {
            *self
                .pauses
                .state_wait
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(within);
        }

        pub(crate) fn state_first_within(&self) -> Duration {
            self.pauses
                .state_wait
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .unwrap_or(super::STATE_FIRST_WITHIN)
        }

        /// Makes the publisher's next emit fail: the page is told nothing of the publication it was
        /// to tell, and the publisher goes on with the next as it does after an emit that failed.
        pub fn lose_the_next_emit(&self) {
            self.pauses.lose_emits.fetch_add(1, Ordering::SeqCst);
        }

        pub(super) fn loses_the_emit(&self) -> bool {
            self.pauses
                .lose_emits
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                    left.checked_sub(1)
                })
                .is_ok()
        }

        /// Plants a stored read and a retained visit connection in the record of the paired host
        /// `host`, which a choice or a forget then releases.
        pub fn plant(&self, host: kr_protocol::ids::DeviceId, read: Connection, visit: Connection) {
            let mut state = self.lock();
            if let Some(record) = state.hosts.get_mut(&HostKey::Paired(host)) {
                record.read = Some(Arc::new(StoredRead {
                    serial: 0,
                    read_at_ms: 0,
                    result: AttentionReadResult {
                        items: Vec::new(),
                        more: false,
                        dropped: kr_protocol::scalars::U64::new(0),
                        gaps: Vec::new(),
                        quiet_hours: kr_protocol::scalars::Nullable::null(),
                        quiet_now: false,
                        quiet_hours_provable: false,
                    },
                    sessions: Vec::new(),
                    origin: Held::new(Arc::new(read)),
                }));
                record.visit.connection = Some(Held::new(Arc::new(visit)));
            }
        }

        /// Plants an adoption holding `events`, as a replacement leaves one.
        pub fn plant_adoption(
            &self,
            events: tokio::sync::broadcast::Receiver<kr_protocol::envelope::Notification>,
        ) {
            self.lock().adoption = Some(Adoption {
                events: Held::new(events),
                revision: 0,
            });
        }

        /// Installs `connection` as the one held, with no host in use.
        pub fn install(&self, connection: Connection) -> super::Disposal {
            self.commit(|state, disposal| {
                state.install(connection, disposal);
                state.set_reason(None, super::Cause::Own, super::Fit::Unknown);
            })
            .disposal
        }

        /// Gives the record of `host` another generation and changes nothing else: the state of a
        /// record that another pairing replaced while the choice, the connection and the session
        /// stayed the same, which no event of the application makes alone.
        pub fn move_generation_of(&self, host: kr_protocol::ids::DeviceId) {
            let mut state = self.lock();
            let generation = state.next();
            if let Some(record) = state.hosts.get_mut(&HostKey::Paired(host)) {
                record.generation = generation;
            }
        }

        /// The generation of the record of `host`, when it has one.
        #[must_use]
        pub fn generation_of(&self, host: kr_protocol::ids::DeviceId) -> Option<u64> {
            self.lock()
                .hosts
                .get(&HostKey::Paired(host))
                .map(|record| record.generation)
        }

        /// The serial of the read the owner holds of `host`, when it holds one. It is read from the
        /// record itself, not from the rows `records` gives.
        #[must_use]
        pub fn read_serial_of(&self, host: kr_protocol::ids::DeviceId) -> Option<u64> {
            self.lock()
                .hosts
                .get(&HostKey::Paired(host))
                .and_then(|record| record.read.as_ref().map(|read| read.serial()))
        }

        /// Aborts the task that keeps the connection of the choice in force and leaves its handle in
        /// the choice's record, so that the record reads the task as one that has not finished until
        /// it is gone, as it does for a task that ends by itself. Says whether a task stood.
        pub fn abort_task(&self) -> bool {
            self.lock()
                .task
                .as_ref()
                .map(|task| task.get().abort())
                .is_some()
        }

        /// Ends the task that keeps the connection of the choice in force, as the end of the
        /// application does, and gives its handle back, so that a suite can wait until the task is
        /// gone. The choice's record stays as it is.
        pub fn end_task(&self) -> Option<tauri::async_runtime::JoinHandle<()>> {
            let task = self.lock().task.take()?.into_inner();
            task.abort();
            Some(task)
        }

        /// Whether the keeper of the choice in force still runs: its own state, as the owner keeps
        /// it, and not whether a connection is held, which a keeper that has ended may still show
        /// for a moment and a keeper that is still trying does not yet show.
        #[must_use]
        pub fn keeper_runs_now(&self) -> bool {
            self.lock().keeper_runs()
        }

        /// Whether the record of `host` holds a read or a retained connection.
        #[must_use]
        pub fn holds_resources_of(&self, host: kr_protocol::ids::DeviceId) -> bool {
            self.lock()
                .hosts
                .get(&HostKey::Paired(host))
                .is_some_and(|record| record.read.is_some() || record.visit.connection.is_some())
        }
    }
}

/// What the library's test modules share: the connection of an account that can leave.
#[cfg(all(test, feature = "testing"))]
pub mod tests {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    use kr_client::error::Result as ClientResult;
    use kr_client::transport::{ControlTransport, TransportFuture};
    use kr_protocol::envelope::ControlFrame;
    use kr_protocol::hello::{ActionWindow, ReceiveLimits};
    use kr_protocol::ids::{ActionWindowId, BootEpoch, ConnectionId, EnvironmentId};
    use kr_protocol::scalars::{DurationMs, TimestampMs, Uuid};

    use super::*;
    use crate::connection::{Attempt, HostWords, NotReached, Standing};

    /// A connection that takes every frame and never answers one, and says when it is closed. It
    /// sends one frame first when it is given one.
    #[derive(Debug)]
    struct Silent {
        id: ConnectionId,
        closed: Arc<AtomicBool>,
        /// Set when the account the connection was opened under has left.
        left: Arc<AtomicBool>,
        first: std::sync::Mutex<Option<ControlFrame>>,
    }

    impl ControlTransport for Silent {
        fn host_states_placement_reading(&self) -> bool {
            false
        }

        fn connection_id(&self) -> ConnectionId {
            self.id
        }

        fn limits(&self) -> ReceiveLimits {
            ReceiveLimits::default()
        }

        fn initial_action_window(&self) -> ActionWindow {
            ActionWindow {
                action_window_id: ActionWindowId::new("window-1").expect("a window"),
                connection_id: self.id,
                boot_epoch: BootEpoch::new(1),
                issued_at_ms: TimestampMs::new(1),
                valid_for_ms: DurationMs::new(60_000),
            }
        }

        fn ended_by_this_device(&self) -> Option<kr_client::transport::DeviceEnd> {
            self.left
                .load(Ordering::SeqCst)
                .then(|| kr_client::transport::DeviceEnd {
                    error: kr_protocol::error::ProtocolError::new(
                        kr_protocol::error::ErrorCode::PermissionDenied,
                        "the account signed out",
                    ),
                    action: kr_client::retry::UserAction::SignIn,
                })
        }

        fn send<'a>(&'a self, _: &'a ControlFrame) -> TransportFuture<'a, ()> {
            Box::pin(async { Ok(()) })
        }

        fn claim_receiver(&self) -> ClientResult<()> {
            Ok(())
        }

        fn stream_opener(&self) -> Option<Arc<dyn kr_client::transport::StreamOpener>> {
            None
        }

        fn recv(&self) -> TransportFuture<'_, Option<ControlFrame>> {
            let first = self
                .first
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            Box::pin(async move {
                match first {
                    Some(frame) => Ok(Some(frame)),
                    None => std::future::pending().await,
                }
            })
        }

        fn revoke_streams(&self) {}

        fn close(&self) {
            self.closed.store(true, Ordering::SeqCst);
        }

        fn is_closed(&self) -> bool {
            self.closed.load(Ordering::SeqCst)
        }
    }

    /// A connection of its own, and the flag that says its transport was closed.
    fn connection(byte: u8) -> (Connection, Arc<AtomicBool>) {
        let (connection, closed, _) = connection_of_an_account(byte);
        (connection, closed)
    }

    /// A connection of its own, the flag that says its transport was closed, and the flag that
    /// makes the transport say this device ended it, as when the account it was opened under left.
    pub fn connection_of_an_account(byte: u8) -> (Connection, Arc<AtomicBool>, Arc<AtomicBool>) {
        let closed = Arc::new(AtomicBool::new(false));
        let left = Arc::new(AtomicBool::new(false));
        let session = Session::start(Arc::new(Silent {
            id: ConnectionId::new(Uuid::from_bytes([byte; 16])),
            closed: Arc::clone(&closed),
            left: Arc::clone(&left),
            first: std::sync::Mutex::new(None),
        }))
        .expect("a session");
        let connection = Connection::assembled(
            session,
            EnvironmentId::new(Uuid::from_bytes([9; 16])),
            Standing::Owner,
            None,
            None,
        );
        (connection, closed, left)
    }

    /// A session whose host refused the connection with `code`: the first error the host answered
    /// with request identifier zero, which the session keeps.
    pub(crate) async fn refused_session(code: kr_protocol::error::ErrorCode) -> Arc<Session> {
        let refusal = kr_protocol::error::ProtocolError::new(code, "the host will not have it");
        let session = Session::start(Arc::new(Silent {
            id: ConnectionId::new(Uuid::from_bytes([30; 16])),
            closed: Arc::new(AtomicBool::new(false)),
            left: Arc::new(AtomicBool::new(false)),
            first: std::sync::Mutex::new(Some(ControlFrame::Response(
                kr_protocol::envelope::Response {
                    request_id: kr_protocol::ids::RequestId::new(0),
                    outcome: kr_protocol::envelope::Outcome::Error(refusal),
                },
            ))),
        }))
        .expect("a session");
        // A host's refusal of the connection ends the session.
        tokio::time::timeout(Duration::from_secs(5), session.closed())
            .await
            .expect("the session ended with the host's refusal");
        Arc::new(session)
    }

    /// A connection that answers each request and each mutation with an error of `code` under the
    /// request's own identifier, as a host refuses one request and keeps the connection.
    #[derive(Debug)]
    struct Answering {
        code: kr_protocol::error::ErrorCode,
        replies: tokio::sync::mpsc::UnboundedSender<ControlFrame>,
        received: tokio::sync::Mutex<tokio::sync::mpsc::UnboundedReceiver<ControlFrame>>,
    }

    impl ControlTransport for Answering {
        fn host_states_placement_reading(&self) -> bool {
            false
        }

        fn connection_id(&self) -> ConnectionId {
            ConnectionId::new(Uuid::from_bytes([31; 16]))
        }

        fn limits(&self) -> ReceiveLimits {
            ReceiveLimits::default()
        }

        fn initial_action_window(&self) -> ActionWindow {
            ActionWindow {
                action_window_id: ActionWindowId::new("window-1").expect("a window"),
                connection_id: self.connection_id(),
                boot_epoch: BootEpoch::new(1),
                issued_at_ms: TimestampMs::new(1),
                valid_for_ms: DurationMs::new(60_000),
            }
        }

        fn ended_by_this_device(&self) -> Option<kr_client::transport::DeviceEnd> {
            None
        }

        fn send<'a>(&'a self, frame: &'a ControlFrame) -> TransportFuture<'a, ()> {
            let request_id = match frame {
                ControlFrame::Request(request) => Some(request.request_id),
                ControlFrame::Mutation(mutation) => Some(mutation.request_id),
                _ => None,
            };
            if let Some(request_id) = request_id {
                let _ =
                    self.replies
                        .send(ControlFrame::Response(kr_protocol::envelope::Response {
                            request_id,
                            outcome: kr_protocol::envelope::Outcome::Error(
                                kr_protocol::error::ProtocolError::new(
                                    self.code,
                                    "the host will not do this one",
                                ),
                            ),
                        }));
            }
            Box::pin(async { Ok(()) })
        }

        fn claim_receiver(&self) -> ClientResult<()> {
            Ok(())
        }

        fn stream_opener(&self) -> Option<Arc<dyn kr_client::transport::StreamOpener>> {
            None
        }

        fn recv(&self) -> TransportFuture<'_, Option<ControlFrame>> {
            Box::pin(async move { Ok(self.received.lock().await.recv().await) })
        }

        fn revoke_streams(&self) {}

        fn close(&self) {}

        fn is_closed(&self) -> bool {
            false
        }
    }

    /// A session whose host answers each request with `code` under the request's own identifier:
    /// a refusal of that request, which keeps the connection and is no refusal of the connection.
    pub(crate) fn answering_session(code: kr_protocol::error::ErrorCode) -> Arc<Session> {
        let (replies, received) = tokio::sync::mpsc::unbounded_channel();
        Arc::new(
            Session::start(Arc::new(Answering {
                code,
                replies,
                received: tokio::sync::Mutex::new(received),
            }))
            .expect("a session"),
        )
    }

    fn host(byte: u8) -> DeviceId {
        DeviceId::new(Uuid::from_bytes([byte; 16]))
    }

    /// The host `byte`, as this device is paired with it under the identity `pairing`.
    fn paired(byte: u8, pairing: u8) -> Target {
        Target::Paired {
            id: PairingId {
                host_device_id: host(byte),
                host_endpoint_id: kr_protocol::scalars::EndpointKey::from_bytes([byte; 32]),
                device_id: host(pairing),
            },
            reference: format!("reference-{byte}"),
            name: format!("host {byte}"),
        }
    }

    fn refusal(words: &str) -> Outcome {
        Outcome::Refused {
            refusal: CommandError::refused(words),
            request: Asked::HostInfo,
        }
    }

    fn owner_at(now: &Arc<AtomicU64>) -> ContactOwner {
        let now = Arc::clone(now);
        ContactOwner::with_clock(Arc::new(move || now.load(Ordering::SeqCst)))
    }

    /// Takes every publication and finishes with it, as the publisher does.
    fn told_all(owner: &ContactOwner) {
        while let Some(published) = owner.next_unemitted() {
            owner.told(published.revision);
        }
    }

    fn revisions(since: &Since) -> Vec<u64> {
        since.states.iter().map(|each| each.revision).collect()
    }

    /// An owner with the host on this machine chosen and reached over `connection(byte)`.
    fn reaching(owner: &ContactOwner, byte: u8) -> (u64, Arc<Session>, Arc<AtomicBool>) {
        let choice = owner.choose(&Target::Local, "reaching").value;
        let (held, closed) = connection(byte);
        let session = held.session();
        let reached = owner.reached(choice, None, held);
        assert!(matches!(reached.value, Reach::Reached(_)));
        (choice, session, closed)
    }

    /// D1: the number of the installed connection rises at every installation, through a reach, a
    /// replacement and a reach after the choice emptied the slot, and is never used twice; the
    /// connection comes with its own number.
    #[tokio::test]
    async fn link_rises_at_every_install_and_is_not_reused() {
        let owner = ContactOwner::new();
        let choice = owner.choose(&Target::Local, "links").value;
        let (first, _) = connection(1);
        let first_session = first.session();
        let Reach::Reached(one) = owner.reached(choice, None, first).value else {
            panic!("the first connection is installed");
        };
        let (second, _) = connection(2);
        let second_session = second.session();
        let Reach::Reached(two) = owner.reached(choice, Some(&first_session), second).value else {
            panic!("the second connection is installed after the first");
        };
        let (third, _) = connection(3);
        let third_session = third.session();
        let events = third.session().events();
        assert!(owner.replaced(&second_session, third, events).value);
        let replaced = owner.installed().expect("the replacement is held");
        assert!(Arc::ptr_eq(&replaced.1.session(), &third_session));
        let emptied = owner.choose(&Target::Local, "links again").value;
        assert!(
            owner.installed().is_none(),
            "a new choice empties the slot and the number goes on"
        );
        let (fourth, _) = connection(4);
        let fourth_session = fourth.session();
        let Reach::Reached(four) = owner.reached(emptied, None, fourth).value else {
            panic!("the fourth connection is installed after the slot was emptied");
        };
        let held = owner.installed().expect("the fourth connection is held");
        assert!(Arc::ptr_eq(&held.1.session(), &fourth_session));
        assert_eq!(
            (one, two, replaced.0, four, held.0),
            (one, one + 1, one + 2, one + 3, one + 3),
            "each installation takes the next number and the connection read carries its own"
        );
    }

    #[tokio::test]
    async fn an_accepted_change_takes_the_next_revision() {
        let owner = ContactOwner::new();
        assert_eq!(owner.revision(), 0);
        let chosen = owner.choose(&paired(1, 2), "reaching");
        assert_eq!(chosen.revision, 1);
        let (held, _) = connection(1);
        let reached = owner.reached(chosen.value, None, held);
        assert!(matches!(reached.value, Reach::Reached(_)));
        assert_eq!(reached.revision, 2);
        assert_eq!(revisions(&owner.since(0)), [1, 2]);
        assert_eq!(owner.snapshot().revision, 2);
        assert!(owner.snapshot().connected);
    }

    /// The words of a decision that cannot take a pairing up are read where no choice stands over
    /// them: while no host is in use, and over a host in use only when its keeper has ended and left
    /// no words of its own. The same words again change nothing the page sees, and a choice takes
    /// them away.
    #[tokio::test]
    async fn the_words_of_a_decision_that_cannot_be_made_never_stand_over_a_choice() {
        const SAID: &str = "this phone could not read its list of computers";
        let owner = ContactOwner::new();
        let standing = owner.snapshot().reason.clone();
        owner.say_takeup(Some(SAID));
        assert_eq!(owner.snapshot().reason.as_deref(), Some(SAID));
        let said = owner.revision();
        owner.say_takeup(Some(SAID));
        assert_eq!(
            owner.revision(),
            said,
            "the same words change nothing the page sees"
        );
        owner.say_takeup(None);
        assert_eq!(
            owner.snapshot().reason,
            standing,
            "the words that stood come back"
        );

        owner.say_takeup(Some(SAID));
        let choice = owner.choose(&paired(1, 2), "reaching").value;
        assert_eq!(
            owner.snapshot().reason.as_deref(),
            Some("reaching"),
            "a choice takes the words away"
        );
        let keeper = tauri::async_runtime::spawn(std::future::pending::<()>());
        drop(owner.set_task(choice, keeper));
        owner.say_takeup(Some(SAID));
        assert_eq!(
            owner.snapshot().reason.as_deref(),
            Some("reaching"),
            "a keeper that runs keeps its words"
        );

        let choice = owner.choose(&paired(1, 2), "reaching again").value;
        drop(owner.set_task(choice, tauri::async_runtime::spawn(async {})));
        // The keeper's task ends by itself: the case waits until the owner's own state says so, with
        // a bound, and never for a fixed time.
        tokio::time::timeout(Duration::from_secs(5), async {
            while owner.keeper_runs_now() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the keeper that has nothing to do ends within its bound");
        owner.say_takeup(Some(SAID));
        assert_eq!(
            owner.snapshot().reason.as_deref(),
            Some(SAID),
            "over the words of a choice whose keeper has ended, the decision's words are read"
        );
        drop(owner.failed(
            choice,
            None,
            Outcome::Lost,
            Cause::Unreached,
            Fit::Unknown,
            "no answer",
        ));
        assert_eq!(
            owner.snapshot().reason.as_deref(),
            Some("no answer"),
            "a keeper that ended keeps its own words"
        );
    }

    /// A forget takes the words of a decision away, whether or not the host was in use: the next
    /// decision says again what is still true.
    #[tokio::test]
    async fn a_forget_takes_the_words_of_a_decision_away() {
        const SAID: &str = "this phone could not choose a computer";
        let owner = ContactOwner::new();
        let standing = owner.snapshot().reason.clone();
        owner.say_takeup(Some(SAID));
        assert_eq!(owner.snapshot().reason.as_deref(), Some(SAID));

        drop(owner.forget(host(1), Some("forgotten")));
        assert_eq!(
            owner.snapshot().reason,
            standing,
            "the words of the decision are gone"
        );
        let said = owner.revision();
        owner.say_takeup(Some(SAID));
        assert!(
            owner.revision() > said,
            "the next decision can say its words again"
        );
    }

    /// Every end of a choice takes the words of the take-up with it, and none leaves them for the
    /// state that follows: the choice made anew, the choice ended unless it is for the pairing that
    /// stays, and the host forgotten.
    #[tokio::test]
    async fn every_end_of_a_choice_takes_the_words_of_the_take_up_with_it() {
        const SAID: &str = "this phone could not choose a computer";
        let owner = ContactOwner::new();
        drop(owner.choose(&paired(1, 2), "reaching"));
        owner.say_takeup(Some(SAID));
        drop(owner.end_choice_unless(None));
        assert_ne!(
            owner.snapshot().reason.as_deref(),
            Some(SAID),
            "a choice that ends through the step takes the words with it"
        );

        owner.say_takeup(Some(SAID));
        assert_eq!(owner.snapshot().reason.as_deref(), Some(SAID));
        drop(owner.choose(&paired(1, 2), "reaching again"));
        assert_ne!(
            owner.snapshot().reason.as_deref(),
            Some(SAID),
            "a choice made anew takes the words with it"
        );
    }

    /// A choice ends through the owner unless it is for the pairing that stays: the number advances,
    /// so a connection that arrives late for the choice that ended is refused as stale, and none is
    /// in force. A choice for the pairing that stays, the host on this machine and no choice at all
    /// are left as they are.
    #[tokio::test]
    async fn a_choice_ends_through_the_owner_unless_it_is_for_the_pairing_that_stays() {
        let owner = ContactOwner::new();
        let held = PairingId {
            host_device_id: host(1),
            host_endpoint_id: kr_protocol::scalars::EndpointKey::from_bytes([1; 32]),
            device_id: host(2),
        };
        let later = PairingId {
            device_id: host(3),
            ..held
        };
        let first = owner.choose(&paired(1, 2), "reaching").value;
        drop(owner.set_task(first, tauri::async_runtime::spawn(async {})));
        assert_eq!(owner.holding(), Holding::Pairing(held));

        assert!(
            !owner.end_choice_unless(Some(&held)).value,
            "a choice for the pairing that stays is not ended"
        );
        assert_eq!(owner.choice(), first, "and its number does not move");
        assert_eq!(owner.holding(), Holding::Pairing(held));

        assert!(
            owner.end_choice_unless(Some(&later)).value,
            "a choice for the earlier pairing of the same host ends: pairings are compared"
        );
        assert_eq!(owner.choice(), first + 1, "the number advances");
        assert_eq!(owner.holding(), Holding::Nothing);
        let (late, _) = connection(7);
        assert!(
            matches!(
                owner.reached(first, None, late).value,
                Reach::StaleChoice(_)
            ),
            "a connection that arrives late for the choice that ended is refused as stale"
        );

        assert!(
            !owner.end_choice_unless(None).value,
            "no choice at all ends nothing"
        );
        assert_eq!(owner.choice(), first + 1);
        let own = owner
            .choose(&Target::Local, "the host on this machine")
            .value;
        assert!(
            !owner.end_choice_unless(None).value,
            "the host on this machine is left as it is"
        );
        assert_eq!(owner.choice(), own);
        assert_eq!(owner.holding(), Holding::Own);
    }

    #[tokio::test]
    async fn a_rejected_writer_makes_no_event() {
        let owner = ContactOwner::new();
        let (choice, session, _) = reaching(&owner, 1);
        let before = owner.revision();

        let (stale, _) = connection(2);
        let reached = owner.reached(choice + 1, None, stale);
        assert!(matches!(reached.value, Reach::StaleChoice(_)));
        let (busy, _) = connection(3);
        let reached = owner.reached(choice, None, busy);
        assert!(matches!(reached.value, Reach::SlotBusy(_)));
        assert_eq!(
            owner
                .failed(
                    choice + 1,
                    None,
                    Outcome::Lost,
                    Cause::Unreached,
                    Fit::Unknown,
                    "no",
                )
                .value,
            Wrote::StaleChoice
        );
        assert_eq!(
            owner
                .failed(
                    choice,
                    None,
                    Outcome::Lost,
                    Cause::Unreached,
                    Fit::Unknown,
                    "no",
                )
                .value,
            Wrote::SlotBusy
        );
        let (other, _) = connection(4);
        assert!(
            !owner
                .lease_stopped(
                    choice,
                    &other.session(),
                    Outcome::Lost,
                    Cause::Unreached,
                    "stopped"
                )
                .value
        );
        assert!(
            !owner
                .lease_stopped(
                    choice + 1,
                    &session,
                    Outcome::Lost,
                    Cause::Unreached,
                    "stopped"
                )
                .value
        );
        assert!(
            !owner
                .ended(&other.session(), Outcome::Lost, Cause::Unreached, "ended")
                .value
        );
        assert_eq!(
            owner.revision(),
            before,
            "no writer that was rejected made a revision"
        );
        assert!(owner.since(before).states.is_empty());
    }

    #[tokio::test]
    async fn an_unchanged_outcome_makes_no_event() {
        let owner = ContactOwner::new();
        let choice = owner.choose(&paired(1, 2), "reaching").value;
        let first = owner.failed(
            choice,
            None,
            Outcome::Lost,
            Cause::Unreached,
            Fit::Unknown,
            "no answer",
        );
        assert_eq!(first.value, Wrote::Applied);
        let again = owner.failed(
            choice,
            None,
            Outcome::Lost,
            Cause::Unreached,
            Fit::Unknown,
            "no answer",
        );
        assert_eq!(again.value, Wrote::Applied, "the write is accepted");
        assert_eq!(again.revision, first.revision, "and tells nothing new");
    }

    #[tokio::test]
    async fn an_identical_refusal_keeps_the_epoch_and_makes_no_event() {
        let owner = ContactOwner::new();
        let choice = owner.choose(&paired(1, 2), "reaching").value;
        drop(owner.failed(
            choice,
            None,
            refusal("not now"),
            Cause::Answered,
            Fit::Unknown,
            "not now",
        ));
        let told = owner.snapshot();
        drop(owner.failed(
            choice,
            None,
            refusal("not now"),
            Cause::Answered,
            Fit::Unknown,
            "not now",
        ));
        assert_eq!(owner.snapshot(), told, "the epoch and the revision stand");
    }

    #[tokio::test]
    async fn a_different_refusal_moves_it() {
        let owner = ContactOwner::new();
        let choice = owner.choose(&paired(1, 2), "reaching").value;
        drop(owner.failed(
            choice,
            None,
            refusal("not now"),
            Cause::Answered,
            Fit::Unknown,
            "not now",
        ));
        let told = owner.snapshot();
        drop(owner.failed(
            choice,
            None,
            refusal("not ever"),
            Cause::Answered,
            Fit::Unknown,
            "not ever",
        ));
        let now = owner.snapshot();
        assert_eq!(now.revision, told.revision + 1);
        assert!(now.inbox_epoch > told.inbox_epoch);
        // A recovery is no refusal: the epoch does not move for it.
        drop(owner.failed(
            choice,
            None,
            Outcome::InContact,
            Cause::Answered,
            Fit::Unknown,
            "answered",
        ));
        assert_eq!(owner.snapshot().inbox_epoch, now.inbox_epoch);
    }

    #[tokio::test]
    async fn a_replacement_moves_the_epoch() {
        let owner = ContactOwner::new();
        let (_, withdrawn, withdrawn_closed) = reaching(&owner, 1);
        let before = owner.snapshot();
        let (fresh, _) = connection(2);
        let events = fresh.session().events();
        let applied = owner.replaced(&withdrawn, fresh, events);
        assert!(applied.value);
        assert!(
            !withdrawn_closed.load(Ordering::SeqCst),
            "the withdrawn session is closed once the answer is dropped, outside the owner"
        );
        assert_eq!(applied.revision, before.revision + 1);
        drop(applied);
        assert!(withdrawn_closed.load(Ordering::SeqCst));
        let after = owner.snapshot();
        assert!(after.inbox_epoch > before.inbox_epoch);
        assert_eq!(after.link, before.link + 1);
        assert_eq!(after.connection.replaced, before.connection.replaced + 1);
    }

    /// A replacement starts clean: a refusal of the inbox and an answer that was not read were met
    /// on the withdrawn connection, and the replacement follows an answer that was read.
    #[tokio::test]
    async fn a_replacement_ends_an_unread_and_an_inbox_refusal_of_the_withdrawn_connection() {
        let owner = ContactOwner::new();
        let (_choice, mut withdrawn) = reaching_paired(&owner, 1);
        for (byte, read) in [
            (
                2,
                ReadOutcome::Unread {
                    version_fit: Fit::Newer,
                },
            ),
            (3, refused_read()),
        ] {
            let ticket = owner.read_started(ReadKind::Contact).expect("held");
            drop(owner.read_finished(&ticket, read));
            assert!(
                !matches!(owner.snapshot().contact, HostContact::InContact),
                "the withdrawn connection's read wrote what the replacement must end"
            );
            let (fresh, _) = connection(byte);
            let next = fresh.session();
            let events = next.events();
            assert!(owner.replaced(&withdrawn, fresh, events).value);
            assert_eq!(
                owner.snapshot().contact,
                HostContact::InContact,
                "the replacement starts in contact"
            );
            withdrawn = next;
        }
    }

    #[tokio::test]
    async fn a_replacement_with_no_host_in_use_moves_link_and_replaced_and_no_epoch() {
        let owner = ContactOwner::new();
        let (held, _) = connection(1);
        let withdrawn = held.session();
        drop(owner.install(held));
        let before = owner.snapshot();
        assert_eq!(before.inbox_epoch, 0, "no host is in use");
        let (fresh, _) = connection(2);
        let events = fresh.session().events();
        assert!(owner.replaced(&withdrawn, fresh, events).value);
        let after = owner.snapshot();
        assert_eq!(after.inbox_epoch, 0);
        assert_eq!(after.link, before.link + 1);
        assert_eq!(after.connection.replaced, before.connection.replaced + 1);
        assert_eq!(after.host, None);
    }

    #[tokio::test]
    async fn inbox_epoch_is_zero_with_no_host_in_use() {
        let owner = ContactOwner::new();
        assert_eq!(owner.snapshot().inbox_epoch, 0);
        let choice = owner.choose(&paired(1, 2), "reaching").value;
        assert!(owner.snapshot().inbox_epoch > 0);
        assert!(owner.forget(host(1), Some("forgotten")).value);
        assert_eq!(owner.snapshot().inbox_epoch, 0);
        assert_ne!(choice, 0);
    }

    #[tokio::test]
    async fn two_writers_on_two_threads_make_a_strictly_consecutive_log_of_whole_snapshots() {
        let owner = Arc::new(ContactOwner::new());
        let choice = owner.choose(&paired(1, 2), "reaching").value;
        let writers: Vec<_> = (0..2)
            .map(|writer| {
                let owner = Arc::clone(&owner);
                std::thread::spawn(move || {
                    for turn in 0..60 {
                        drop(owner.failed(
                            choice,
                            None,
                            Outcome::Lost,
                            Cause::Unreached,
                            Fit::Unknown,
                            &format!("writer {writer} turn {turn}"),
                        ));
                    }
                })
            })
            .collect();
        for writer in writers {
            writer.join().expect("a writer ends");
        }
        let since = owner.since(0);
        assert!(!since.resync);
        assert_eq!(
            revisions(&since),
            (1..=since.revision).collect::<Vec<_>>(),
            "one revision for each accepted change, with none missing"
        );
        assert_eq!(
            since.revision, 121,
            "the choice and every one of the 120 reasons"
        );
        for published in &since.states[1..] {
            // A whole snapshot: the reason and the loss belong to one accepted change.
            assert!(
                published
                    .connection
                    .reason
                    .as_deref()
                    .is_some_and(|reason| reason.starts_with("writer ")),
                "{published:?}"
            );
            assert!(matches!(
                published.contact,
                HostContact::OutOfContact { .. }
            ));
        }
    }

    #[tokio::test]
    async fn the_log_keeps_the_last_256_and_every_unemitted() {
        let owner = ContactOwner::new();
        let choice = owner.choose(&paired(1, 2), "reaching").value;
        for turn in 0..299 {
            drop(owner.failed(
                choice,
                None,
                Outcome::Lost,
                Cause::Unreached,
                Fit::Unknown,
                &format!("turn {turn}"),
            ));
        }
        assert_eq!(owner.revision(), 300);
        assert_eq!(
            owner.since(0).states.len(),
            300,
            "none is told, so none is dropped"
        );
        told_all(&owner);
        let kept = owner.since(44);
        assert_eq!(revisions(&kept).first(), Some(&45));
        assert_eq!(kept.states.len(), 256, "the last 256 stay");
    }

    #[tokio::test]
    async fn since_answers_the_missed_in_order_and_resyncs_behind_the_log() {
        let owner = ContactOwner::new();
        let choice = owner.choose(&paired(1, 2), "reaching").value;
        for turn in 0..299 {
            drop(owner.failed(
                choice,
                None,
                Outcome::Lost,
                Cause::Unreached,
                Fit::Unknown,
                &format!("turn {turn}"),
            ));
        }
        told_all(&owner);
        let missed = owner.since(295);
        assert!(!missed.resync);
        assert_eq!(revisions(&missed), [296, 297, 298, 299, 300]);
        let behind = owner.since(3);
        assert!(behind.resync);
        assert_eq!(revisions(&behind), [300], "the whole current state alone");
        let ahead = owner.since(9_999);
        assert!(
            ahead.resync,
            "a page ahead of this owner takes its state as a new base"
        );
    }

    #[tokio::test]
    async fn since_answers_resync_only_when_after_plus_one_is_below_the_oldest() {
        let owner = ContactOwner::new();
        let choice = owner.choose(&paired(1, 2), "reaching").value;
        for turn in 0..299 {
            drop(owner.failed(
                choice,
                None,
                Outcome::Lost,
                Cause::Unreached,
                Fit::Unknown,
                &format!("turn {turn}"),
            ));
        }
        told_all(&owner);
        // The oldest kept is 45.
        assert!(owner.since(43).resync);
        let exact = owner.since(44);
        assert!(!exact.resync);
        assert_eq!(revisions(&exact).first(), Some(&45));
    }

    #[tokio::test]
    async fn the_event_the_snapshot_and_the_replay_each_carry_the_revision_in_json() {
        let owner = ContactOwner::new();
        drop(owner.choose(&paired(1, 2), "reaching"));
        let told = owner
            .next_unemitted()
            .expect("the change is waiting to be told");
        let event = serde_json::to_value(&*told).expect("the event");
        let snapshot = serde_json::to_value(owner.snapshot()).expect("the snapshot");
        let replay = serde_json::to_value(owner.since(0)).expect("the replay");
        assert_eq!(event["revision"], 1, "{event}");
        assert_eq!(snapshot["revision"], 1, "{snapshot}");
        assert_eq!(replay["states"][0]["revision"], 1, "{replay}");
        assert_eq!(event["contact"]["state"], "unknown", "{event}");
        assert_eq!(event["host"]["kind"], "paired", "{event}");
        assert_eq!(event["connected"], false, "{event}");
    }

    #[tokio::test]
    async fn choose_keeps_a_loss_and_resets_the_rest_and_clears_the_read() {
        let now = Arc::new(AtomicU64::new(1_000));
        let owner = owner_at(&now);
        let first = owner.choose(&paired(1, 2), "reaching").value;
        drop(owner.failed(
            first,
            None,
            Outcome::Lost,
            Cause::Unreached,
            Fit::Unknown,
            "no answer",
        ));
        let (read, _) = connection(10);
        let (visit, _) = connection(11);
        owner.plant(host(1), read, visit);
        assert!(owner.holds_resources_of(host(1)));
        let epoch = owner.snapshot().inbox_epoch;

        now.store(5_000, Ordering::SeqCst);
        drop(owner.choose(&paired(5, 6), "another"));
        let left_behind = owner.snapshot();
        assert!(
            !owner.holds_resources_of(host(1)),
            "the read goes at a role change"
        );
        assert_eq!(left_behind.others.len(), 1);
        assert_eq!(
            left_behind.others[0].contact,
            HostContact::OutOfContact {
                since_ms: 1_000,
                escalates_at_ms: 1_000 + HOST_CONTACT_ESCALATION_MS
            },
            "a host left behind keeps its loss and the loss's start"
        );
        assert!(left_behind.others[0].inbox_epoch > epoch);
        assert_eq!(left_behind.contact, HostContact::Unknown);

        // The host that held a loss, chosen again, reads out of contact at once.
        drop(owner.choose(&paired(1, 2), "back"));
        assert_eq!(
            owner.snapshot().contact,
            HostContact::OutOfContact {
                since_ms: 1_000,
                escalates_at_ms: 1_000 + HOST_CONTACT_ESCALATION_MS
            }
        );
    }

    #[tokio::test]
    async fn a_choice_and_a_forget_start_no_loss() {
        let owner = ContactOwner::new();
        let choice = owner.choose(&paired(1, 2), "reaching").value;
        assert_eq!(choice, 1);
        drop(owner.choose(&paired(5, 6), "another"));
        assert!(owner.forget(host(5), Some("forgotten")).value);
        assert!(!owner.forget(host(1), Some("forgotten")).value);
        for published in &owner.since(0).states {
            assert!(
                !matches!(published.contact, HostContact::OutOfContact { .. })
                    && published.others.is_empty(),
                "a choice and a forget are no loss: {published:?}"
            );
        }
    }

    #[tokio::test]
    async fn choose_with_another_pairing_makes_a_new_generation_and_disposes_the_old_resources() {
        let owner = ContactOwner::new();
        drop(owner.choose(&paired(1, 2), "reaching"));
        let generation = owner.generation_of(host(1)).expect("a record");
        let (read, read_session) = connection(10);
        let (visit, _) = connection(11);
        owner.plant(host(1), read, visit);
        drop(owner.choose(&paired(1, 2), "again"));
        assert_eq!(
            owner.generation_of(host(1)),
            Some(generation),
            "the same pairing"
        );
        owner.plant(host(1), connection(12).0, connection(13).0);
        let _ = read_session;
        drop(owner.choose(&paired(1, 3), "paired again"));
        assert!(owner.generation_of(host(1)).expect("a record") > generation);
        assert!(!owner.holds_resources_of(host(1)));
    }

    #[tokio::test]
    async fn forget_advances_the_fence_with_no_record() {
        let owner = ContactOwner::new();
        let before = owner.fence();
        let forgotten = owner.forget(host(7), Some("forgotten"));
        assert!(!forgotten.value);
        assert_eq!(owner.fence(), before + 1);
        assert_eq!(forgotten.revision, 0, "nothing the page sees changed");
    }

    #[tokio::test]
    async fn epochs_stay_above_held_ones_across_forget_and_repair() {
        let owner = ContactOwner::new();
        drop(owner.choose(&paired(1, 2), "reaching"));
        let held = owner.snapshot().inbox_epoch;
        assert!(owner.forget(host(1), Some("forgotten")).value);
        drop(owner.choose(&paired(1, 3), "paired again"));
        assert!(owner.snapshot().inbox_epoch > held);
    }

    #[tokio::test]
    async fn the_classifier_types_every_unopened() {
        let refused = Unopened::Refused(Asked::HostInfo, CommandError::refused("no"));
        assert!(matches!(
            Outcome::of(&refused),
            Outcome::Refused {
                request: Asked::HostInfo,
                ..
            }
        ));
        for unopened in [Unopened::HostFull, Unopened::BudgetFull] {
            assert!(
                matches!(Outcome::of(&unopened), Outcome::Refused { .. }),
                "{unopened:?}"
            );
        }
        for unopened in [
            Unopened::NotAdmitted(HostWords::said("not admitted")),
            Unopened::unreached(NotReached::NoAnswerInTime),
        ] {
            assert_eq!(Outcome::of(&unopened), Outcome::Lost, "{unopened:?}");
        }
        // The host answered and this application could not read the answer: it is answered, not
        // read, with how the releases fit only where the failure carries it.
        for fit in [Fit::Unknown, Fit::Older, Fit::Newer] {
            let unread =
                Unopened::Unread(CommandError::unavailable("the answer could not be read"))
                    .with_fit(fit);
            assert_eq!(
                Outcome::of(&unread),
                Outcome::Unread { version_fit: fit },
                "{unread:?}"
            );
        }
    }

    /// The host in use says what each way a try can end came to, and an answer that arrived and
    /// could not be read is its own state: neither in contact nor lost. A try that reads the answer
    /// puts in contact back.
    #[tokio::test]
    async fn the_host_in_use_says_what_every_failed_try_came_to() {
        let kind = |owner: &ContactOwner| {
            serde_json::to_value(&owner.snapshot().contact).expect("a contact")["state"]
                .as_str()
                .map(str::to_owned)
                .expect("a state")
        };
        let all = || {
            [
                (
                    Unopened::unreached(NotReached::NoAnswerInTime),
                    "out_of_contact",
                ),
                (
                    Unopened::NotAdmitted(HostWords::said("not admitted")),
                    "out_of_contact",
                ),
                (
                    Unopened::Refused(Asked::HostInfo, CommandError::refused("no")),
                    "refused",
                ),
                (Unopened::HostFull, "refused"),
                (Unopened::BudgetFull, "refused"),
                (
                    Unopened::Unread(CommandError::unavailable("the answer could not be read")),
                    "unread",
                ),
            ]
        };
        for (unopened, state) in all() {
            let owner = ContactOwner::new();
            let choice = owner.choose(&paired(1, 9), "reaching").value;
            let described = format!("{unopened:?}");
            assert_eq!(
                crate::connection::failed_try(&owner, choice, None, unopened),
                Wrote::Applied
            );
            assert_eq!(kind(&owner), state, "{described}");
        }

        // Where the failure carries how the releases fit, the state carries it, and no more.
        for (fit, shown) in [
            (Fit::Older, Some("older")),
            (Fit::Newer, Some("newer")),
            (Fit::Unknown, None),
        ] {
            let owner = ContactOwner::new();
            let choice = owner.choose(&paired(1, 9), "reaching").value;
            let unread =
                Unopened::Unread(CommandError::unavailable("the answer could not be read"))
                    .with_fit(fit);
            assert_eq!(
                crate::connection::failed_try(&owner, choice, None, unread),
                Wrote::Applied
            );
            let told = serde_json::to_value(&owner.snapshot().contact).expect("a contact");
            assert_eq!(told["state"], "unread", "{fit:?}: {told}");
            assert_eq!(told["version_fit"].as_str(), shown, "{fit:?}: {told}");

            // A try that opens the connection reads the host's answer: in contact again.
            let (held, _) = connection(1);
            assert!(matches!(
                owner.reached(choice, None, held).value,
                Reach::Reached(_)
            ));
            assert_eq!(owner.snapshot().contact, HostContact::InContact, "{fit:?}");
        }
    }

    /// Which cause each way of not reaching a host is known by, and that every writer keeps the
    /// cause it is given beside the words: the cause of a stop of the lease and of an end is read
    /// from the same failure as their outcome, so they cannot disagree.
    #[tokio::test]
    async fn every_unopened_variant_has_the_cause_it_is_known_by() {
        use kr_client::organisation::LeaseStop;
        use kr_protocol::error::ErrorCode;

        for (unopened, cause) in [
            (
                Unopened::unreached(NotReached::NoAnswerInTime),
                Cause::Unreached,
            ),
            (
                Unopened::NotAdmitted(HostWords::said("not admitted")),
                Cause::Answered,
            ),
            (
                Unopened::Refused(Asked::HostInfo, CommandError::refused("no")),
                Cause::Answered,
            ),
            (Unopened::HostFull, Cause::Answered),
            (Unopened::BudgetFull, Cause::Own),
            (
                Unopened::Unread(CommandError::unavailable("the answer could not be read")),
                Cause::Answered,
            ),
        ] {
            assert_eq!(Cause::of(&unopened), cause, "{unopened:?}");
        }

        // An end reads by what its session says: a plain end is a loss, and an end this device made
        // or a refusal the host kept is the answer of someone.
        let plain = connection(41).0.session();
        assert_eq!(
            crate::connection::end_outcome(&plain),
            (Outcome::Lost, Cause::Unreached)
        );
        let (made, _, left) = connection_of_an_account(42);
        left.store(true, Ordering::SeqCst);
        let (outcome, cause) = crate::connection::end_outcome(&made.session());
        assert!(matches!(outcome, Outcome::Refused { .. }), "{outcome:?}");
        assert_eq!(cause, Cause::Answered, "an end this device made");
        for code in [ErrorCode::PermissionDenied, ErrorCode::ResourceUnavailable] {
            let kept = refused_session(code).await;
            assert_eq!(
                crate::connection::end_outcome(&kept).1,
                Cause::Answered,
                "a refusal the host kept: {code:?}"
            );
        }

        // Every stop of the lease that is reported is the answer of someone, with no refusal kept
        // and with one: the stop of an ended connection is not reported.
        let stops = [
            LeaseStop::SignIn,
            LeaseStop::TokenRefused,
            LeaseStop::NotAMember,
            LeaseStop::Refused("a rule of the host"),
            LeaseStop::Unusable,
            LeaseStop::Later(Duration::from_secs(5)),
            LeaseStop::Unreachable,
            LeaseStop::AccountChanged,
            LeaseStop::Presenting,
        ];
        let not_admitted = refused_session(ErrorCode::PermissionDenied).await;
        let full = refused_session(ErrorCode::ResourceUnavailable).await;
        for stop in &stops {
            for (session, kind) in [
                (&plain, "no refusal kept"),
                (&not_admitted, "a refusal kept"),
                (&full, "no room kept"),
            ] {
                assert_eq!(
                    crate::connection::lease_stop_outcome(session, stop).1,
                    Cause::Answered,
                    "{stop:?}, {kind}"
                );
            }
        }

        // A failed try writes the cause of its own failure beside its words, each writer keeps the
        // one it is given, and a choice, a forget and a reach write the application's own.
        let owner = ContactOwner::new();
        let choice = owner.choose(&paired(1, 2), "reaching").value;
        assert_eq!(owner.lock().cause, Cause::Own, "a choice");
        for (unopened, cause) in [
            (
                Unopened::unreached(NotReached::NoAnswerInTime),
                Cause::Unreached,
            ),
            (
                Unopened::NotAdmitted(HostWords::said("not admitted")),
                Cause::Answered,
            ),
            (Unopened::BudgetFull, Cause::Own),
        ] {
            let debug = format!("{unopened:?}");
            assert_eq!(
                crate::connection::failed_try(&owner, choice, None, unopened),
                Wrote::Applied
            );
            assert_eq!(owner.lock().cause, cause, "{debug}");
        }
        let (held, _) = connection(43);
        let session = held.session();
        drop(owner.reached(choice, None, held));
        assert_eq!(owner.lock().cause, Cause::Own, "a reach");
        drop(owner.ended(&session, Outcome::Lost, Cause::Unreached, "the end"));
        assert_eq!(owner.lock().cause, Cause::Unreached, "an end");
        let (held, _) = connection(44);
        let session = held.session();
        drop(owner.reached(choice, None, held));
        drop(owner.lease_stopped(choice, &session, Outcome::Lost, Cause::Answered, "the stop"));
        assert_eq!(owner.lock().cause, Cause::Answered, "a stop of the lease");
        drop(owner.forget(host(1), Some("forgotten")));
        assert_eq!(owner.lock().cause, Cause::Own, "a forget");
    }

    #[tokio::test]
    async fn a_never_reached_local_loss_reads_unknown() {
        let now = Arc::new(AtomicU64::new(2_000));
        let owner = owner_at(&now);
        let choice = owner.choose(&Target::Local, "reaching").value;
        drop(owner.failed(
            choice,
            None,
            refusal("refused"),
            Cause::Answered,
            Fit::Unknown,
            "refused",
        ));
        assert!(matches!(
            owner.snapshot().contact,
            HostContact::Refused { .. }
        ));
        drop(owner.failed(
            choice,
            None,
            Outcome::Lost,
            Cause::Unreached,
            Fit::Unknown,
            "absent",
        ));
        assert_eq!(
            owner.snapshot().contact,
            HostContact::Unknown,
            "a host never reached is not lost, and a loss clears a refusal"
        );
        let (held, _) = connection(1);
        let reached = owner.reached(choice, None, held);
        assert!(matches!(reached.value, Reach::Reached(_)));
        assert_eq!(owner.snapshot().contact, HostContact::InContact);
        drop(reached);
        now.store(3_000, Ordering::SeqCst);
        let session = owner.held().expect("held").session();
        drop(owner.ended(&session, Outcome::Lost, Cause::Unreached, "ended"));
        assert_eq!(
            owner.snapshot().contact,
            HostContact::OutOfContact {
                since_ms: 3_000,
                escalates_at_ms: 3_000 + HOST_CONTACT_ESCALATION_MS
            },
            "once reached, the end of the connection is a loss from that moment"
        );
    }

    #[tokio::test]
    async fn adopt_answers_a_candidate_without_testing_liveness() {
        let owner = ContactOwner::new();
        let (choice, withdrawn, _) = reaching(&owner, 1);
        let (fresh, _) = connection(2);
        // The replacement has ended before the keeper is asked.
        fresh.session().close();
        let events = fresh.session().events();
        let applied = owner.replaced(&withdrawn, fresh, events);
        let revision = applied.revision;
        drop(applied);
        match owner.adopt(choice, Some(&withdrawn)) {
            Adopt::Candidate {
                revision: adopted, ..
            } => assert_eq!(
                adopted, revision,
                "the revision the replacement was published as"
            ),
            Adopt::None | Adopt::Stale => panic!("an ended replacement is still a candidate"),
        }
        assert!(
            matches!(owner.adopt(choice, Some(&withdrawn)), Adopt::None),
            "an adoption is taken once"
        );
    }

    #[tokio::test]
    async fn adopt_answers_none_for_the_session_held_and_stale_for_another_choice() {
        let owner = ContactOwner::new();
        let (choice, held, _) = reaching(&owner, 1);
        assert!(matches!(owner.adopt(choice, Some(&held)), Adopt::None));
        assert!(matches!(owner.adopt(choice + 1, Some(&held)), Adopt::Stale));
        drop(owner.ended(&held, Outcome::Lost, Cause::Unreached, "ended"));
        assert!(matches!(owner.adopt(choice, Some(&held)), Adopt::None));
    }

    #[tokio::test]
    async fn a_second_replacement_before_adoption_returns_the_old_adoption() {
        let owner = ContactOwner::new();
        let (choice, first, _) = reaching(&owner, 1);
        let (two, _) = connection(2);
        let (three, _) = connection(3);
        let second = two.session();
        let events = two.session().events();
        drop(owner.replaced(&first, two, events));
        let events = three.session().events();
        let applied = owner.replaced(&second, three, events);
        assert_eq!(
            applied.disposal.adoptions.len(),
            1,
            "the adoption the second replacement overwrote comes back to be released"
        );
        let revision = applied.revision;
        drop(applied);
        match owner.adopt(choice, Some(&second)) {
            Adopt::Candidate {
                revision: adopted, ..
            } => assert_eq!(adopted, revision),
            Adopt::None | Adopt::Stale => panic!("the second replacement is the candidate"),
        }
    }

    #[tokio::test]
    async fn a_task_started_by_a_choice_finds_its_choice_current() {
        let state = AppState::new();
        let owner = Arc::clone(state.contact_owner());
        let found = Arc::new(AtomicBool::new(false));
        let seen = Arc::clone(&found);
        state
            .choose_host("reaching", move || {
                Ok(crate::state::Started {
                    target: Target::Local,
                    spawn: Box::new(move |choice| {
                        // The task begins after the owner accepted the choice.
                        seen.store(
                            !matches!(owner.adopt(choice, None), Adopt::Stale),
                            Ordering::SeqCst,
                        );
                        tauri::async_runtime::spawn(async {})
                    }),
                })
            })
            .expect("the choice is made");
        assert!(found.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn a_choice_whose_start_fails_changes_nothing() {
        let state = AppState::new();
        let before = state.connection_state();
        let refused = state.choose_host("reaching", || {
            Err(CommandError::local_failure("the choice could not be kept"))
        });
        assert!(refused.is_err());
        assert_eq!(state.connection_state(), before);
        assert_eq!(state.contact_owner().revision(), before.revision);
    }

    #[tokio::test]
    async fn a_kept_not_admitted_lease_stop_reads_lost() {
        use kr_client::organisation::LeaseStop;
        use kr_protocol::error::ErrorCode;

        // The same stop of the lease, as it reads with no refusal kept and with one the host sent.
        let stopped = LeaseStop::SignIn;
        let plain = connection(40).0.session();
        assert!(
            matches!(
                crate::connection::lease_stop_outcome(&plain, &stopped).0,
                Outcome::Refused { .. }
            ),
            "a lease that could not be given is a refusal in its words"
        );
        let not_admitted = refused_session(ErrorCode::PermissionDenied).await;
        assert!(
            matches!(
                crate::connection::lease_stop_outcome(&not_admitted, &stopped).0,
                Outcome::Lost
            ),
            "a connection the host did not admit is a loss, whatever the lease says"
        );
        let full = refused_session(ErrorCode::ResourceUnavailable).await;
        let Outcome::Refused { refusal, request } =
            crate::connection::lease_stop_outcome(&full, &stopped).0
        else {
            panic!("a host with no room is a refusal of the connection");
        };
        assert_eq!(request, Asked::Connection);
        assert_eq!(refusal.message, crate::places::host_full_error().message);
    }

    /// Sets a flag when it is dropped.
    struct EndedFlag(Arc<AtomicBool>);

    impl Drop for EndedFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    /// A task that never ends by itself, and the flag that says it was ended.
    fn endless_task() -> (tauri::async_runtime::JoinHandle<()>, Arc<AtomicBool>) {
        let ended = Arc::new(AtomicBool::new(false));
        let flag = EndedFlag(Arc::clone(&ended));
        let task = tauri::async_runtime::spawn(async move {
            let _flag = flag;
            std::future::pending::<()>().await;
        });
        (task, ended)
    }

    /// Whether `ended` is set within five seconds.
    async fn ended_soon(ended: &AtomicBool) -> bool {
        for _ in 0..500 {
            if ended.load(Ordering::SeqCst) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        ended.load(Ordering::SeqCst)
    }

    #[tokio::test]
    async fn a_second_task_for_one_choice_is_returned_to_be_ended() {
        let owner = ContactOwner::new();
        let choice = owner.choose(&Target::Local, "reaching").value;
        let (first, first_ended) = endless_task();
        drop(owner.set_task(choice, first));
        let (second, second_ended) = endless_task();
        let mut returned = None;
        let counted = dropped_under_the_guard(|| {
            returned = Some(owner.set_task(choice, second));
        });
        assert_eq!(
            counted, 0,
            "the replaced handle is not dropped under the guard"
        );
        drop(returned);
        assert!(
            ended_soon(&first_ended).await,
            "the first task is ended when what the second one replaced is released"
        );
        assert!(
            !second_ended.load(Ordering::SeqCst),
            "the second task is the choice's task and keeps running"
        );
        // The next choice ends it.
        drop(owner.choose(&paired(1, 2), "another"));
        assert!(
            ended_soon(&second_ended).await,
            "the next choice ends the task it replaces"
        );
    }

    // -----------------------------------------------------------------------------------------
    // A slow try, and the mark that says it is still running.
    // -----------------------------------------------------------------------------------------

    /// A failure that leaves the words of a host that was not reached.
    fn lost() -> Unopened {
        Unopened::unreached(NotReached::NoAnswerInTime)
    }

    /// Another failure of the same kind, with other words.
    fn lost_another_way() -> Unopened {
        Unopened::unreached(NotReached::EnvironmentNotSaid)
    }

    /// The words of [`lost_another_way`].
    const ANOTHER_WORDS: &str = "the host did not say which environment it is";

    /// `target` chosen and its try failed with the host not reached: the standing words are a lost
    /// try's, as they are before a try that follows a failure.
    fn after_a_lost_try(owner: &ContactOwner, target: &Target) -> u64 {
        let choice = owner.choose(target, "reaching").value;
        assert_eq!(
            crate::connection::failed_try(owner, choice, None, lost()),
            Wrote::Applied
        );
        choice
    }

    // -----------------------------------------------------------------------------------------
    // How the host's release fits this application's, kept with the try that learned it.
    // -----------------------------------------------------------------------------------------

    /// The fit is written with the words of the try that learned it, and with nothing else: a
    /// later try, another choice and another host each start from unknown.
    #[test]
    fn the_fit_belongs_to_the_host_and_the_try_that_learned_it() {
        let owner = ContactOwner::new();
        let first = owner.choose(&paired(1, 9), "reaching").value;
        let refused = Unopened::Refused(Asked::SessionOpen, CommandError::refused("no"));
        assert_eq!(
            crate::connection::failed_try(&owner, first, None, refused.with_fit(Fit::Older)),
            Wrote::Applied
        );
        assert_eq!(
            owner.snapshot().version_fit,
            Fit::Older,
            "a refusal that the fit explains keeps the fit"
        );
        let HostContact::Refused { refusal, .. } = owner.snapshot().contact.clone() else {
            panic!("the host refused");
        };
        assert_eq!(
            refusal.version_fit,
            Fit::Unknown,
            "the host's record keeps what it refused and not how the releases fit"
        );

        // The same host tried again, and the try ended before the host said anything.
        assert_eq!(
            crate::connection::failed_try(&owner, first, None, lost()),
            Wrote::Applied
        );
        assert_eq!(
            owner.snapshot().version_fit,
            Fit::Unknown,
            "a later try does not inherit the fit of an earlier one"
        );

        // The fit of a try for one host is not told for another.
        let unread = Unopened::Unread(CommandError::unavailable("the answer could not be read"));
        assert_eq!(
            crate::connection::failed_try(&owner, first, None, unread.with_fit(Fit::Older)),
            Wrote::Applied
        );
        assert_eq!(owner.snapshot().version_fit, Fit::Older);
        let second = owner.choose(&paired(2, 9), "reaching").value;
        assert_ne!(first, second);
        assert_eq!(
            owner.snapshot().version_fit,
            Fit::Unknown,
            "another host starts from unknown"
        );
    }

    /// A host that answered, and whose answer this application could not read, is answered and not
    /// read, neither in contact nor lost, and the fit that says why stands with the words of the
    /// try.
    #[test]
    fn an_answer_that_could_not_be_read_is_unread_with_the_fit() {
        let owner = ContactOwner::new();
        let choice = owner.choose(&paired(1, 9), "reaching").value;
        let unread = Unopened::Unread(CommandError::unavailable("the answer could not be read"))
            .with_fit(Fit::Newer);
        assert_eq!(
            crate::connection::failed_try(&owner, choice, None, unread),
            Wrote::Applied
        );
        let told = owner.snapshot();
        assert_eq!(told.version_fit, Fit::Newer);
        assert_eq!(
            told.contact,
            HostContact::Unread {
                version_fit: Fit::Newer
            },
            "the host answered and its answer was not read"
        );
        assert_eq!(told.reason.as_deref(), Some("the answer could not be read"));
    }

    /// An attempt that ends with `result` after `after`.
    async fn ending(after: Duration, result: Attempt) -> Attempt {
        tokio::time::sleep(after).await;
        result
    }

    /// Lets the tasks that can run do so, moves the paused clock on by `by`, and lets the tasks it
    /// wakes run.
    async fn moved_on(by: Duration) {
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        tokio::time::advance(by).await;
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
    }

    /// The end of a task, within a minute of the paused clock: a task that does not end fails the
    /// case instead of holding it.
    async fn joined<T>(task: tokio::task::JoinHandle<T>) -> Result<T, tokio::task::JoinError> {
        tokio::time::timeout(Duration::from_secs(60), task)
            .await
            .expect("the task ended within a minute")
    }

    /// The keeper's step for `choice` on a task of its own, as `keep` takes it: the attempt, and what
    /// it came to written to the owner.
    fn keeping(
        owner: &Arc<ContactOwner>,
        choice: u64,
        attempt: impl std::future::Future<Output = Attempt> + Send + 'static,
    ) -> tokio::task::JoinHandle<()> {
        let owner = Arc::clone(owner);
        tokio::spawn(async move {
            match crate::connection::tried(&owner, choice, attempt).await {
                Attempt::Reached(connection) => drop(owner.reached(choice, None, connection)),
                Attempt::Failed(unopened) => {
                    let _ = crate::connection::failed_try(&owner, choice, None, unopened);
                }
                Attempt::Nothing => {}
            }
        })
    }

    /// What each publication after `after` showed of the line: the mark, whether a connection was
    /// held, and the words.
    fn told_after(
        owner: &ContactOwner,
        after: u64,
    ) -> Vec<(Option<Reaching>, bool, Option<String>)> {
        owner
            .since(after)
            .states
            .iter()
            .map(|each| (each.still_reaching, each.connected, each.reason.clone()))
            .collect()
    }

    /// A try that ends before the slow mark publishes nothing.
    #[tokio::test(start_paused = true)]
    async fn a_try_that_ends_before_the_slow_mark_publishes_nothing() {
        let owner = ContactOwner::new();
        let choice = after_a_lost_try(&owner, &Target::Local);
        let before = owner.revision();
        let done = crate::connection::tried(
            &owner,
            choice,
            ending(
                crate::connection::SLOW_TRY - Duration::from_millis(1),
                Attempt::Failed(lost()),
            ),
        )
        .await;
        assert!(matches!(done, Attempt::Failed(_)));
        assert_eq!(owner.revision(), before, "a fast try publishes nothing");
        assert_eq!(owner.snapshot().still_reaching, None);
    }

    /// A try whose result is ready on the mark's own tick wins the tie: the mark is not written
    /// after a result that was there first. The tie is run 64 times, each on a fresh owner whose
    /// standing words are a lost try's; without the attempt polled first, each would write the mark
    /// by chance one half.
    #[tokio::test(start_paused = true)]
    async fn a_try_that_ends_on_the_marks_own_tick_wins() {
        for tie in 0..64 {
            let owner = ContactOwner::new();
            let choice = after_a_lost_try(&owner, &Target::Local);
            let before = owner.revision();
            let done = crate::connection::tried(
                &owner,
                choice,
                ending(
                    crate::connection::SLOW_TRY,
                    Attempt::Failed(lost_another_way()),
                ),
            )
            .await;
            let Attempt::Failed(unopened) = done else {
                panic!("tie {tie}: the attempt's own result is answered");
            };
            assert_eq!(owner.revision(), before, "tie {tie}: no mark is published");
            assert_eq!(
                crate::connection::failed_try(&owner, choice, None, unopened),
                Wrote::Applied
            );
            assert!(
                told_after(&owner, 0)
                    .iter()
                    .all(|(mark, _, _)| mark.is_none()),
                "tie {tie}: no publication carries a mark"
            );
            assert_eq!(
                owner.snapshot().reason.as_deref(),
                Some(ANOTHER_WORDS),
                "tie {tie}: the outcome is written"
            );
        }
    }

    /// A try still running just after the mark publishes it, and the write that ends the try takes
    /// it off in its own publication: two publications for a try that fails with other words, two
    /// for one that fails with the same words (which publishes nothing without the mark), and two
    /// for one that works. A guard that acted when the try returns would add a third where the
    /// outcome changes the state.
    #[tokio::test(start_paused = true)]
    async fn a_try_still_running_just_after_the_mark_publishes_it_once() {
        let just_after = crate::connection::SLOW_TRY + Duration::from_millis(1);

        // It fails with other words.
        let owner = Arc::new(ContactOwner::new());
        let choice = after_a_lost_try(&owner, &Target::Local);
        let before = owner.revision();
        let keeper = keeping(
            &owner,
            choice,
            ending(just_after, Attempt::Failed(lost_another_way())),
        );
        moved_on(crate::connection::SLOW_TRY).await;
        assert_eq!(
            owner.snapshot().still_reaching,
            Some(Reaching::Local),
            "the mark is published while the try runs"
        );
        joined(keeper).await.expect("the keeper ended");
        assert_eq!(
            told_after(&owner, before),
            [
                (
                    Some(Reaching::Local),
                    false,
                    Some("the host did not answer in time".to_owned())
                ),
                (None, false, Some(ANOTHER_WORDS.to_owned())),
            ],
            "the mark, then the outcome that takes it off"
        );

        // It fails with the words the line already has.
        let owner = Arc::new(ContactOwner::new());
        let choice = after_a_lost_try(&owner, &Target::Local);
        let before = owner.revision();
        let keeper = keeping(&owner, choice, ending(just_after, Attempt::Failed(lost())));
        moved_on(crate::connection::SLOW_TRY).await;
        assert_eq!(owner.snapshot().still_reaching, Some(Reaching::Local));
        joined(keeper).await.expect("the keeper ended");
        let words = Some("the host did not answer in time".to_owned());
        assert_eq!(
            told_after(&owner, before),
            [
                (Some(Reaching::Local), false, words.clone()),
                (None, false, words)
            ],
            "the mark, then its end, though the outcome changes nothing else"
        );

        // It works.
        let owner = Arc::new(ContactOwner::new());
        let choice = after_a_lost_try(&owner, &Target::Local);
        let before = owner.revision();
        let keeper = keeping(
            &owner,
            choice,
            ending(just_after, Attempt::Reached(connection(5).0)),
        );
        moved_on(crate::connection::SLOW_TRY).await;
        assert_eq!(owner.snapshot().still_reaching, Some(Reaching::Local));
        joined(keeper).await.expect("the keeper ended");
        assert_eq!(
            told_after(&owner, before),
            [
                (
                    Some(Reaching::Local),
                    false,
                    Some("the host did not answer in time".to_owned())
                ),
                (None, true, None),
            ],
            "the mark, then the connection in one publication"
        );
    }

    /// A choice's first try takes no mark: the standing words are the application's own, with no try
    /// behind them. After a failure the next slow try does take it.
    #[tokio::test(start_paused = true)]
    async fn a_choices_first_try_takes_no_mark() {
        let slow = Duration::from_secs(10);
        let owner = Arc::new(ContactOwner::new());
        let choice = owner.choose(&Target::Local, "reaching").value;
        let before = owner.revision();
        let keeper = keeping(&owner, choice, ending(slow, Attempt::Failed(lost())));
        moved_on(crate::connection::SLOW_TRY + Duration::from_secs(1)).await;
        assert_eq!(
            owner.revision(),
            before,
            "a first try that runs for seconds publishes nothing"
        );
        joined(keeper).await.expect("the keeper ended");

        let keeper = keeping(
            &owner,
            choice,
            ending(slow, Attempt::Failed(lost_another_way())),
        );
        moved_on(crate::connection::SLOW_TRY).await;
        assert_eq!(
            owner.snapshot().still_reaching,
            Some(Reaching::Local),
            "the second try, which follows a failure, takes the mark"
        );
        joined(keeper).await.expect("the keeper ended");
    }

    /// Each slow try after a failure takes the mark, and the line is back to the words between.
    #[tokio::test(start_paused = true)]
    async fn a_second_slow_try_takes_the_mark_again() {
        let slow = Duration::from_secs(10);
        let owner = Arc::new(ContactOwner::new());
        let choice = after_a_lost_try(&owner, &Target::Local);
        let before = owner.revision();
        for words in [lost_another_way(), lost()] {
            let keeper = keeping(&owner, choice, ending(slow, Attempt::Failed(words)));
            moved_on(crate::connection::SLOW_TRY).await;
            assert_eq!(owner.snapshot().still_reaching, Some(Reaching::Local));
            joined(keeper).await.expect("the keeper ended");
            assert_eq!(owner.snapshot().still_reaching, None);
        }
        let marks = told_after(&owner, before)
            .iter()
            .filter(|(mark, _, _)| mark.is_some())
            .count();
        assert_eq!(marks, 2, "one mark for each slow try");
    }

    /// The host's words stay while its refusal is the standing cause: a try after a refusal takes
    /// no mark. A refusal that the present try returns after its mark replaces the mark in the one
    /// publication that writes the words.
    #[tokio::test(start_paused = true)]
    async fn a_refusal_keeps_its_words_and_a_refusal_the_present_try_returns_replaces_the_mark() {
        let slow = Duration::from_secs(10);
        let refused = || Unopened::Refused(Asked::HostInfo, CommandError::refused("not for you"));

        // After a refusal, the next slow try takes no mark.
        let owner = Arc::new(ContactOwner::new());
        let choice = after_a_lost_try(&owner, &Target::Local);
        assert_eq!(
            crate::connection::failed_try(&owner, choice, None, refused()),
            Wrote::Applied
        );
        let before = owner.revision();
        let keeper = keeping(&owner, choice, ending(slow, Attempt::Failed(lost())));
        moved_on(crate::connection::SLOW_TRY + Duration::from_secs(1)).await;
        assert_eq!(
            owner.revision(),
            before,
            "a try after a refusal publishes nothing while it runs"
        );
        joined(keeper).await.expect("the keeper ended");

        // The present try is refused after its mark.
        let owner = Arc::new(ContactOwner::new());
        let choice = after_a_lost_try(&owner, &Target::Local);
        let before = owner.revision();
        let keeper = keeping(&owner, choice, ending(slow, Attempt::Failed(refused())));
        moved_on(crate::connection::SLOW_TRY).await;
        assert_eq!(
            owner.snapshot().still_reaching,
            Some(Reaching::Local),
            "the mark is published first"
        );
        joined(keeper).await.expect("the keeper ended");
        let told = told_after(&owner, before);
        assert_eq!(told.len(), 2, "{told:?}");
        assert_eq!(
            told[1],
            (None, false, Some("not for you".to_owned())),
            "the host's words and the end of the mark are one publication"
        );
    }

    /// A host that was reached and then not, and a try marked as slow: the choice and the revision
    /// the mark was published as.
    fn marked(owner: &ContactOwner, target: &Target) -> (u64, u64) {
        let choice = after_a_lost_try(owner, target);
        let applied = owner.try_is_slow(choice);
        assert_eq!(applied.value, Wrote::Applied);
        (choice, applied.revision)
    }

    /// A new choice takes the mark off in the publication that writes its words.
    #[tokio::test]
    async fn a_new_choice_takes_the_mark_off_with_its_own_write() {
        let owner = ContactOwner::new();
        let (_, marked_at) = marked(&owner, &Target::Local);
        assert_eq!(owner.snapshot().still_reaching, Some(Reaching::Local));
        drop(owner.choose(&Target::Local, "again"));
        assert_eq!(
            told_after(&owner, marked_at),
            [(None, false, Some("again".to_owned()))]
        );
    }

    /// A forget of the host in use takes the mark off in the publication that writes its words.
    #[tokio::test]
    async fn a_forget_takes_the_mark_off_with_its_own_write() {
        let owner = ContactOwner::new();
        let (_, marked_at) = marked(&owner, &paired(1, 2));
        assert_eq!(owner.snapshot().still_reaching, Some(Reaching::Paired));
        assert!(owner.forget(host(1), Some("forgotten")).value);
        assert_eq!(
            told_after(&owner, marked_at),
            [(None, false, Some("forgotten".to_owned()))]
        );
        // With no host in use the line hides a mark, so the flag itself is read.
        assert!(!owner.lock().slow, "no mark is held with no host in use");
    }

    /// A connection that reaches the host takes the mark off in the publication that shows it, and no
    /// mark is held with it: the page never shows one beside a connection, and a later end of the
    /// connection starts from none.
    #[tokio::test]
    async fn a_reach_takes_the_mark_off_with_its_own_write() {
        let owner = ContactOwner::new();
        let (choice, marked_at) = marked(&owner, &Target::Local);
        assert!(matches!(
            owner.reached(choice, None, connection(1).0).value,
            Reach::Reached(_)
        ));
        assert_eq!(told_after(&owner, marked_at), [(None, true, None)]);
        assert!(!owner.lock().slow, "no mark is held with a connection");
    }

    /// A failed try takes the mark off in the publication that writes its words.
    #[tokio::test]
    async fn a_failed_try_takes_the_mark_off_with_its_own_write() {
        let owner = ContactOwner::new();
        let (choice, marked_at) = marked(&owner, &Target::Local);
        assert_eq!(
            crate::connection::failed_try(&owner, choice, None, lost_another_way()),
            Wrote::Applied
        );
        assert_eq!(
            told_after(&owner, marked_at),
            [(None, false, Some(ANOTHER_WORDS.to_owned()))]
        );
    }

    /// The installing helper of the cases takes the mark off with the words it clears, as every
    /// writer of the words does.
    #[tokio::test]
    async fn the_installing_helper_takes_the_mark_off_with_the_words() {
        let owner = ContactOwner::new();
        let (_, marked_at) = marked(&owner, &Target::Local);
        drop(owner.install(connection(1).0));
        assert_eq!(told_after(&owner, marked_at), [(None, true, None)]);
        assert!(!owner.lock().slow, "no mark is held with a connection");
    }

    /// A try with nothing to keep a connection to ends the keeper, and its mark goes with it: the
    /// choice is still the one in force, and nobody else would take the mark off.
    #[tokio::test(start_paused = true)]
    async fn a_try_that_finds_nothing_to_reach_takes_the_mark_off() {
        let owner = Arc::new(ContactOwner::new());
        let choice = after_a_lost_try(&owner, &Target::Local);
        let before = owner.revision();
        let keeper = keeping(
            &owner,
            choice,
            ending(Duration::from_secs(4), Attempt::Nothing),
        );
        moved_on(crate::connection::SLOW_TRY).await;
        assert_eq!(owner.snapshot().still_reaching, Some(Reaching::Local));
        joined(keeper).await.expect("the keeper ended");
        assert_eq!(
            told_after(&owner, before),
            [
                (
                    Some(Reaching::Local),
                    false,
                    Some("the host did not answer in time".to_owned())
                ),
                (
                    None,
                    false,
                    Some("the host did not answer in time".to_owned())
                ),
            ],
            "the mark, then its end, and the words are the last failure's"
        );
    }

    /// A slow write for a choice that has been replaced writes nothing: the keeper's timer can run
    /// once after the commit that ended its choice. The new choice's first try has failed with the
    /// host not reached, so the words stand as those of a lost try and only the choice check keeps
    /// the late write from taking the mark.
    #[tokio::test]
    async fn a_late_slow_write_after_a_new_choice_writes_nothing() {
        let owner = ContactOwner::new();
        let (choice, _) = marked(&owner, &Target::Local);
        let newer = owner.choose(&Target::Local, "again").value;
        assert_eq!(
            crate::connection::failed_try(&owner, newer, None, lost()),
            Wrote::Applied
        );
        let before = owner.revision();
        assert_eq!(owner.try_is_slow(choice).value, Wrote::StaleChoice);
        assert_eq!(owner.revision(), before);
        assert_eq!(owner.snapshot().still_reaching, None);
    }

    /// A try that follows any stop of the lease takes no mark: the words it leaves are the answer
    /// of someone, and the standing words of a host that was not reached are the only ones a slow
    /// try marks. The end of a connection that nothing refused leaves such words, so the try that
    /// follows it does take the mark.
    #[tokio::test(start_paused = true)]
    async fn a_slow_try_after_any_stop_of_the_lease_takes_no_mark() {
        use kr_client::organisation::LeaseStop;

        let stops = [
            LeaseStop::SignIn,
            LeaseStop::TokenRefused,
            LeaseStop::NotAMember,
            LeaseStop::Refused("a rule of the host"),
            LeaseStop::Unusable,
            LeaseStop::Later(Duration::from_secs(5)),
            LeaseStop::Unreachable,
            LeaseStop::AccountChanged,
            LeaseStop::Presenting,
        ];
        for stop in &stops {
            let owner = ContactOwner::new();
            let (choice, session, _) = reaching(&owner, 1);
            let (outcome, cause) = crate::connection::lease_stop_outcome(&session, stop);
            assert!(
                owner
                    .lease_stopped(choice, &session, outcome, cause, "stopped")
                    .value,
                "{stop:?}: the stop is written"
            );
            let before = owner.revision();
            assert_eq!(
                owner.try_is_slow(choice).value,
                Wrote::Kept,
                "{stop:?}: no mark after the stop"
            );
            assert_eq!(owner.revision(), before, "{stop:?}: nothing is published");
            assert_eq!(owner.snapshot().still_reaching, None, "{stop:?}");
        }
        // The end of a connection that nothing refused is a loss of contact, whose words are those
        // of a host that was not reached: its next slow try takes the mark.
        let owner = ContactOwner::new();
        let (choice, session, _) = reaching(&owner, 2);
        let (outcome, cause) = crate::connection::end_outcome(&session);
        assert_eq!(cause, Cause::Unreached);
        assert!(owner.ended(&session, outcome, cause, "ended").value);
        assert_eq!(owner.try_is_slow(choice).value, Wrote::Applied);
        assert_eq!(owner.snapshot().still_reaching, Some(Reaching::Local));
    }

    /// A pending try, as the keeper's task: it is registered with the owner the way a choice's task
    /// is, and ends the way one does. The flag says its attempt was dropped.
    fn pending_try(
        owner: &Arc<ContactOwner>,
        choice: u64,
    ) -> (tokio::task::JoinHandle<()>, Arc<AtomicBool>) {
        let dropped = Arc::new(AtomicBool::new(false));
        let flag = EndedFlag(Arc::clone(&dropped));
        let owner = Arc::clone(owner);
        let task = tokio::spawn(async move {
            let _flag = flag;
            let _ = crate::connection::tried(
                &owner,
                choice,
                ending(Duration::from_secs(600), Attempt::Failed(lost())),
            )
            .await;
        });
        (task, dropped)
    }

    /// The choice that aborts a pending slow try takes the mark off in its own publication: the
    /// keeper's task is dropped with nothing to clear, and its guard writes nothing.
    #[tokio::test(start_paused = true)]
    async fn the_abort_of_a_pending_try_by_a_new_choice_leaves_one_publication() {
        let owner = Arc::new(ContactOwner::new());
        let choice = after_a_lost_try(&owner, &Target::Local);
        let (task, dropped) = pending_try(&owner, choice);
        let abort = task.abort_handle();
        drop(owner.set_task(choice, tauri::async_runtime::JoinHandle::Tokio(task)));
        moved_on(crate::connection::SLOW_TRY).await;
        assert_eq!(owner.snapshot().still_reaching, Some(Reaching::Local));
        let marked_at = owner.revision();
        drop(owner.choose(&Target::Local, "again"));
        moved_on(Duration::ZERO).await;
        assert!(abort.is_finished(), "the new choice ended the try's task");
        assert!(dropped.load(Ordering::SeqCst), "the attempt was dropped");
        assert_eq!(
            told_after(&owner, marked_at),
            [(None, false, Some("again".to_owned()))],
            "the choice's own publication, and none after it"
        );
    }

    /// An abort that ends no choice leaves the guard silent: it acts only while a panic unwinds. No
    /// product path makes this abort (the one abort of a keeper is the end of its choice), so the
    /// mark that stays is no state the person can reach: the case shows that the guard writes
    /// nothing when a task is aborted.
    #[tokio::test(start_paused = true)]
    async fn an_abort_that_ends_no_choice_leaves_the_guard_silent() {
        let owner = Arc::new(ContactOwner::new());
        let choice = after_a_lost_try(&owner, &Target::Local);
        let (task, dropped) = pending_try(&owner, choice);
        moved_on(crate::connection::SLOW_TRY).await;
        assert_eq!(owner.snapshot().still_reaching, Some(Reaching::Local));
        let marked_at = owner.revision();
        task.abort();
        let ended = joined(task).await;
        assert!(ended.is_err_and(|error| error.is_cancelled()), "aborted");
        assert!(dropped.load(Ordering::SeqCst), "the attempt was dropped");
        assert_eq!(owner.revision(), marked_at, "the guard wrote nothing");
        assert_eq!(owner.snapshot().still_reaching, Some(Reaching::Local));
    }

    /// A keeper that panics inside its try takes the mark off the line: one publication, and the
    /// words and their cause are the last failure's.
    #[tokio::test(start_paused = true)]
    async fn a_keeper_that_panics_in_a_try_clears_the_mark() {
        let owner = Arc::new(ContactOwner::new());
        let choice = after_a_lost_try(&owner, &Target::Local);
        let task = tokio::spawn({
            let owner = Arc::clone(&owner);
            async move {
                let _ = crate::connection::tried(&owner, choice, async {
                    tokio::time::sleep(crate::connection::SLOW_TRY + Duration::from_secs(1)).await;
                    // The task unwinds with a payload and no panic message, so the one panic this
                    // case prints is its own assertion's.
                    std::panic::resume_unwind(Box::new("the attempt panicked"))
                })
                .await;
            }
        });
        moved_on(crate::connection::SLOW_TRY).await;
        assert_eq!(owner.snapshot().still_reaching, Some(Reaching::Local));
        let marked_at = owner.revision();
        let ended = joined(task).await;
        assert!(
            ended.is_err_and(|error| error.is_panic()),
            "the keeper panicked"
        );
        assert_eq!(owner.snapshot().still_reaching, None, "the mark is off");
        assert_eq!(
            told_after(&owner, marked_at),
            [(
                None,
                false,
                Some("the host did not answer in time".to_owned())
            )],
            "one publication, with the last failure's words"
        );
        assert_eq!(owner.lock().cause, Cause::Unreached);
    }

    /// A session that ended earlier cannot write during a later slow try: its end and its lease's
    /// stop answer false and publish nothing, and the later try's mark stays.
    #[tokio::test(start_paused = true)]
    async fn an_older_sessions_end_during_a_later_slow_try_writes_nothing() {
        let owner = Arc::new(ContactOwner::new());
        let (choice, session, _) = reaching(&owner, 1);
        assert!(
            owner
                .ended(&session, Outcome::Lost, Cause::Unreached, "ended")
                .value
        );
        let keeper = keeping(
            &owner,
            choice,
            ending(Duration::from_secs(10), Attempt::Failed(lost())),
        );
        moved_on(crate::connection::SLOW_TRY).await;
        assert_eq!(owner.snapshot().still_reaching, Some(Reaching::Local));
        let marked_at = owner.revision();
        assert!(
            !owner
                .ended(&session, Outcome::Lost, Cause::Unreached, "ended again")
                .value
        );
        assert!(
            !owner
                .lease_stopped(choice, &session, Outcome::Lost, Cause::Answered, "stopped")
                .value
        );
        assert_eq!(owner.revision(), marked_at, "nothing was published");
        assert_eq!(owner.snapshot().still_reaching, Some(Reaching::Local));
        joined(keeper).await.expect("the keeper ended");
    }

    /// The mark moves the revision and itself and nothing else, and the page reads it as `null`,
    /// `"paired"` or `"local"` beside the other fields of the state.
    #[tokio::test]
    async fn the_mark_moves_neither_the_epoch_nor_the_contact() {
        let now = Arc::new(AtomicU64::new(1_000));
        for (target, mark) in [(paired(1, 2), "paired"), (Target::Local, "local")] {
            let owner = owner_at(&now);
            let choice = after_a_lost_try(&owner, &target);
            let before = owner.snapshot();
            let before_json = serde_json::to_value(&before).expect("the state");
            assert!(
                before_json.as_object().is_some_and(
                    |state| state.get("still_reaching") == Some(&serde_json::Value::Null)
                ),
                "the field is always there, and null without a mark: {before_json}"
            );
            assert_eq!(owner.try_is_slow(choice).value, Wrote::Applied);
            let after = owner.snapshot();
            assert_eq!(after.revision, before.revision + 1);
            assert!(after.still_reaching.is_some(), "the mark was published");
            assert_eq!(after.link, before.link);
            assert_eq!(after.host, before.host);
            assert_eq!(after.contact, before.contact);
            assert_eq!(after.inbox_epoch, before.inbox_epoch);
            assert_eq!(after.others, before.others);
            assert_eq!(after.connected, before.connected);
            assert_eq!(after.environment_id, before.environment_id);
            assert_eq!(after.reason, before.reason);
            assert_eq!(after.rights, before.rights);
            assert_eq!(after.paired, before.paired);
            assert_eq!(after.organisation, before.organisation);
            assert_eq!(after.replaced, before.replaced);
            let mut expected = before_json;
            expected["revision"] = serde_json::json!(before.revision + 1);
            expected["still_reaching"] = serde_json::json!(mark);
            assert_eq!(
                serde_json::to_value(&after).expect("the state"),
                expected,
                "{mark}: the one line, with the mark"
            );
        }
    }

    #[tokio::test]
    async fn the_readers_answer_the_owners_slot() {
        let state = AppState::new();
        assert!(state.session().is_err());
        let (held, _) = connection(1);
        let session = held.session();
        state.connected(held);
        let Ok(found) = state.session() else {
            panic!("the connection installed is the one held");
        };
        assert!(Arc::ptr_eq(&found, &session));
        assert_eq!(
            state.connection().expect("a connection").environment_id(),
            state.environment_id().expect("an environment")
        );
        drop(
            state
                .contact_owner()
                .ended(&session, Outcome::Lost, Cause::Unreached, "ended"),
        );
        let Err(refused) = state.session() else {
            panic!("nothing is held once the connection has ended");
        };
        assert_eq!(refused.message, CommandError::not_connected().message);
    }

    /// Runs `scenario` and counts what it dropped under the guard.
    fn dropped_under_the_guard(scenario: impl FnOnce()) -> u64 {
        let before = testing::dropped_under_the_guard();
        scenario();
        testing::dropped_under_the_guard() - before
    }

    #[tokio::test]
    async fn the_detector_counts_a_drop_under_the_guard() {
        let owner = ContactOwner::new();
        let counted = dropped_under_the_guard(|| {
            let guard = owner.lock();
            drop(Held::new(1_u8));
            drop(guard);
            drop(Held::new(2_u8));
        });
        assert_eq!(
            counted, 1,
            "the drop under the guard counts, the one after it does not"
        );
    }

    #[tokio::test]
    async fn every_removed_cleared_or_rejected_resource_is_dropped_after_the_guard_is_released() {
        // E1: the old slot, adoption, task and the host's read and retained connection.
        let counted = dropped_under_the_guard(|| {
            let owner = ContactOwner::new();
            drop(owner.choose(&paired(1, 2), "reaching"));
            owner.plant(host(1), connection(10).0, connection(11).0);
            owner.plant_adoption(connection(12).0.session().events());
            drop(owner.install(connection(13).0));
            let task = tauri::async_runtime::spawn(async {});
            drop(owner.set_task(1, task));
            drop(owner.choose(&paired(5, 6), "another"));
            owner.plant(host(5), connection(14).0, connection(15).0);
            // A record of another pairing is a new record, whose old read and visit are released.
            drop(owner.choose(&paired(5, 7), "paired again"));
        });
        assert_eq!(counted, 0, "E1");

        // E2: the slot, the task, the removed record's read and the adoption.
        let counted = dropped_under_the_guard(|| {
            let owner = ContactOwner::new();
            drop(owner.choose(&paired(1, 2), "reaching"));
            owner.plant(host(1), connection(10).0, connection(11).0);
            owner.plant_adoption(connection(12).0.session().events());
            drop(owner.install(connection(13).0));
            drop(owner.set_task(1, tauri::async_runtime::spawn(async {})));
            drop(owner.forget(host(1), Some("forgotten")));
        });
        assert_eq!(counted, 0, "E2");

        // E3 and E4: the replaced slot, and a rejected connection.
        let counted = dropped_under_the_guard(|| {
            let owner = ContactOwner::new();
            let (choice, session, _) = reaching(&owner, 1);
            drop(owner.reached(choice, Some(&session), connection(2).0));
            drop(owner.reached(choice + 1, None, connection(3).0));
            drop(owner.reached(choice, None, connection(4).0));
            drop(owner.failed(
                choice,
                owner.held().map(|each| each.session()).as_ref(),
                Outcome::Lost,
                Cause::Unreached,
                Fit::Unknown,
                "no",
            ));
        });
        assert_eq!(counted, 0, "E3 and E4");

        // E5 and E6: the removed slot.
        let counted = dropped_under_the_guard(|| {
            let owner = ContactOwner::new();
            let (choice, session, _) = reaching(&owner, 1);
            drop(owner.lease_stopped(choice, &session, Outcome::Lost, Cause::Unreached, "stopped"));
            let (choice, session, _) = reaching(&owner, 2);
            let _ = choice;
            drop(owner.ended(&session, Outcome::Lost, Cause::Unreached, "ended"));
        });
        assert_eq!(counted, 0, "E5 and E6");

        // E7: the complete old connection, the replaced adoption, and a rejected replacement.
        let counted = dropped_under_the_guard(|| {
            let owner = ContactOwner::new();
            let (_, first, _) = reaching(&owner, 1);
            owner.plant_adoption(connection(20).0.session().events());
            let (two, _) = connection(2);
            let second = two.session();
            let events = two.session().events();
            drop(owner.replaced(&first, two, events));
            let (three, _) = connection(3);
            let events = three.session().events();
            drop(owner.replaced(&second, three, events));
            // A replacement of a connection that is not held is rejected, and given back.
            let (four, _) = connection(4);
            let events = four.session().events();
            drop(owner.replaced(&first, four, events));
        });
        assert_eq!(counted, 0, "E7");

        // E7b: the adoption's receiver moves to the keeper.
        let counted = dropped_under_the_guard(|| {
            let owner = ContactOwner::new();
            let (choice, first, _) = reaching(&owner, 1);
            let (two, _) = connection(2);
            let events = two.session().events();
            drop(owner.replaced(&first, two, events));
            let adopted = owner.adopt(choice, Some(&first));
            assert!(matches!(adopted, Adopt::Candidate { .. }));
            drop(adopted);
        });
        assert_eq!(counted, 0, "E7b");

        // E8: a read that clears the host's stored read, and one that is superseded after its
        // connection was replaced.
        let counted = dropped_under_the_guard(|| {
            let owner = ContactOwner::new();
            let (_choice, first) = reaching_paired(&owner, 1);
            owner.plant(host(1), connection(10).0, connection(11).0);
            let ticket = owner.read_started(ReadKind::Contact).expect("held");
            drop(owner.read_finished(&ticket, refused_read()));
            let ticket = owner.read_started(ReadKind::Contact).expect("held");
            let (two, _) = connection(2);
            let events = two.session().events();
            drop(owner.replaced(&first, two, events));
            drop(owner.read_finished(&ticket, ReadOutcome::Answered));
            drop(ticket);
        });
        assert_eq!(counted, 0, "E8");
    }

    /// A paired host chosen and reached: its choice, its session and the flag that says it closed.
    fn reaching_paired(owner: &ContactOwner, byte: u8) -> (u64, Arc<Session>) {
        let choice = owner.choose(&paired(byte, byte + 1), "reaching").value;
        let (held, _) = connection(byte);
        let session = held.session();
        assert!(matches!(
            owner.reached(choice, None, held).value,
            Reach::Reached(_)
        ));
        (choice, session)
    }

    fn refused_read() -> ReadOutcome {
        ReadOutcome::Refused {
            refusal: CommandError::refused("the host will not show its inbox"),
            request: Asked::AttentionRead,
        }
    }

    #[tokio::test]
    async fn read_started_answers_not_connected_when_the_slot_is_empty() {
        let owner = ContactOwner::new();
        match owner.read_started(ReadKind::Contact) {
            Err(error) => assert_eq!(error.code, kr_protocol::error::ErrorCode::HostNotConfigured),
            Ok(_) => panic!("a read began with no connection held"),
        }
        let (_choice, _session, _) = reaching(&owner, 1);
        assert!(owner.read_started(ReadKind::List).is_ok());
    }

    /// A read of the host in use whose answer arrived and could not be read says unread, with how
    /// the releases fit where the difference explains it, and drops what was read before. A read that
    /// is read puts in contact back.
    #[tokio::test]
    async fn a_read_of_the_host_in_use_that_could_not_be_read_says_unread_until_one_is_read() {
        let owner = ContactOwner::new();
        let (_choice, _session) = reaching_paired(&owner, 1);
        assert_eq!(owner.snapshot().contact, HostContact::InContact);

        for version_fit in [Fit::Unknown, Fit::Newer, Fit::Older] {
            let ticket = owner.read_started(ReadKind::Contact).expect("held");
            assert_eq!(
                owner
                    .read_finished(&ticket, ReadOutcome::Unread { version_fit })
                    .value,
                Finish::Finished
            );
            assert_eq!(
                owner.snapshot().contact,
                HostContact::Unread { version_fit },
                "{version_fit:?}"
            );
        }
        let ticket = owner.read_started(ReadKind::Contact).expect("held");
        drop(owner.read_finished(&ticket, ReadOutcome::Answered));
        assert_eq!(
            owner.snapshot().contact,
            HostContact::InContact,
            "an answer that was read says in contact"
        );
    }

    #[tokio::test]
    async fn a_read_finishes_only_with_its_choice_session_and_generation() {
        let owner = ContactOwner::new();
        let (_choice, first) = reaching_paired(&owner, 1);
        let ticket = owner.read_started(ReadKind::Contact).expect("held");
        assert_eq!(
            ticket.key().host,
            Some(KeyHost::Paired {
                reference: "reference-1".to_owned()
            })
        );
        assert_eq!(
            owner.read_finished(&ticket, ReadOutcome::Answered).value,
            Finish::Finished,
            "nothing moved"
        );

        // The connection moved: a replacement holds the slot under the same choice and record.
        let ticket = owner.read_started(ReadKind::Contact).expect("held");
        let (second, _) = connection(2);
        let events = second.session().events();
        drop(owner.replaced(&first, second, events));
        assert_eq!(
            owner.read_finished(&ticket, ReadOutcome::Answered).value,
            Finish::Superseded,
            "the session moved"
        );

        // The choice moved while the same connection is held again: only the choice differs.
        let ticket = owner.read_started(ReadKind::Contact).expect("held");
        let kept = owner.held().expect("a connection is held");
        drop(owner.choose(&paired(1, 2), "chosen again"));
        drop(owner.install(kept));
        assert_eq!(
            owner.read_finished(&ticket, ReadOutcome::Answered).value,
            Finish::Superseded,
            "the choice moved"
        );

        // The choice moved, and with it the record's generation: the host is chosen again under
        // another pairing.
        let ticket = owner.read_started(ReadKind::Contact).expect("held");
        let choice = owner.choose(&paired(1, 7), "again").value;
        let (third, _) = connection(3);
        assert!(matches!(
            owner.reached(choice, None, third).value,
            Reach::Reached(_)
        ));
        assert_eq!(
            owner.read_finished(&ticket, refused_read()).value,
            Finish::Superseded,
            "the choice and the generation moved"
        );
        assert_eq!(
            owner.snapshot().contact,
            HostContact::InContact,
            "a superseded read writes nothing"
        );
    }

    #[tokio::test]
    async fn a_read_that_finishes_after_only_the_generation_moved_is_superseded() {
        let owner = ContactOwner::new();
        let (_choice, _session) = reaching_paired(&owner, 1);
        let ticket = owner.read_started(ReadKind::Contact).expect("held");
        owner.move_generation_of(host(1));
        let finished = owner.read_finished(&ticket, refused_read());
        assert_eq!(
            finished.value,
            Finish::Superseded,
            "the choice and the session are the ticket's: only the generation moved"
        );
        drop(finished);
        assert_eq!(
            owner.snapshot().contact,
            HostContact::InContact,
            "a superseded read writes nothing"
        );
    }

    #[tokio::test]
    async fn an_older_contact_read_writes_no_contact_and_answers_its_key() {
        let owner = ContactOwner::new();
        let (_choice, _session) = reaching_paired(&owner, 1);
        let older = owner.read_started(ReadKind::Contact).expect("held");
        let newer = owner.read_started(ReadKind::Contact).expect("held");
        assert_eq!(
            owner.read_finished(&newer, refused_read()).value,
            Finish::Finished
        );
        let refused = owner.snapshot();
        assert!(matches!(refused.contact, HostContact::Refused { .. }));
        // The older read is answered with the key it began under, and it does not clear the
        // refusal the newer one wrote.
        assert_eq!(
            owner.read_finished(&older, ReadOutcome::Answered).value,
            Finish::Finished
        );
        assert_eq!(owner.snapshot().contact, refused.contact);
        assert_ne!(
            older.key().epoch,
            refused.inbox_epoch,
            "the refusal moved the epoch its older read began under"
        );
    }

    #[tokio::test]
    async fn a_read_of_the_sessions_supersedes_no_read_of_the_inbox() {
        let owner = ContactOwner::new();
        let (_choice, _session) = reaching_paired(&owner, 1);
        let contact = owner.read_started(ReadKind::Contact).expect("held");
        let sessions = owner.read_started(ReadKind::List).expect("held");
        // The read of the sessions answers first, as a list of them does while the inbox is read.
        let before = owner.revision();
        assert_eq!(
            owner.read_finished(&sessions, ReadOutcome::Answered).value,
            Finish::Finished
        );
        assert_eq!(
            owner.revision(),
            before,
            "an answer of the sessions that was read makes no event"
        );
        assert_eq!(
            owner.read_finished(&contact, refused_read()).value,
            Finish::Finished
        );
        assert!(
            matches!(owner.snapshot().contact, HostContact::Refused { .. }),
            "the read of the inbox that began first still writes its refusal"
        );
    }

    /// An older answer of a read of the sessions that arrives after a newer answer of its kind
    /// writes nothing over it: a list or numbers that was read does not end the unread of a newer
    /// read of its own kind.
    #[tokio::test]
    async fn an_older_answer_that_was_read_does_not_end_the_unread_of_a_newer_read_of_its_kind() {
        let owner = ContactOwner::new();
        let (_choice, _session) = reaching_paired(&owner, 1);
        let unread = HostContact::Unread {
            version_fit: Fit::Newer,
        };
        for kind in [ReadKind::List, ReadKind::Numbers] {
            let older = owner.read_started(kind).expect("held");
            let newer = owner.read_started(kind).expect("held");
            let version_fit = Fit::Newer;
            drop(owner.read_finished(&newer, ReadOutcome::Unread { version_fit }));
            assert_eq!(owner.snapshot().contact, unread, "{kind:?}");
            drop(owner.read_finished(&older, ReadOutcome::Answered));
            assert_eq!(
                owner.snapshot().contact,
                unread,
                "{kind:?}: the older answer does not end the newer read's unread"
            );
            let next = owner.read_started(kind).expect("held");
            drop(owner.read_finished(&next, ReadOutcome::Answered));
            assert_eq!(
                owner.snapshot().contact,
                HostContact::InContact,
                "{kind:?}: a newer read that was read ends it"
            );
        }
    }

    /// An older answer of a read of the sessions that could not be read, arriving after a newer
    /// answer of its kind that was read, does not set the unread.
    #[tokio::test]
    async fn an_older_answer_that_could_not_be_read_does_not_set_the_unread_over_a_newer_read_of_its_kind()
     {
        let owner = ContactOwner::new();
        let (_choice, _session) = reaching_paired(&owner, 1);
        for kind in [ReadKind::List, ReadKind::Numbers] {
            let older = owner.read_started(kind).expect("held");
            let newer = owner.read_started(kind).expect("held");
            drop(owner.read_finished(&newer, ReadOutcome::Answered));
            assert_eq!(owner.snapshot().contact, HostContact::InContact, "{kind:?}");
            let version_fit = Fit::Newer;
            drop(owner.read_finished(&older, ReadOutcome::Unread { version_fit }));
            assert_eq!(
                owner.snapshot().contact,
                HostContact::InContact,
                "{kind:?}: the older answer does not set the unread over the newer read"
            );
        }
    }

    /// The list, the numbers and the inbox each have an order of their own: a read of another kind
    /// that began later and was applied first makes a read of this kind neither older nor stale.
    #[tokio::test]
    async fn the_reads_of_each_kind_keep_an_order_of_their_own() {
        let owner = ContactOwner::new();
        let (_choice, _session) = reaching_paired(&owner, 1);
        let list = owner.read_started(ReadKind::List).expect("held");
        let numbers = owner.read_started(ReadKind::Numbers).expect("held");
        let inbox = owner.read_started(ReadKind::Contact).expect("held");
        drop(owner.read_finished(&numbers, ReadOutcome::Answered));
        drop(owner.read_finished(&inbox, ReadOutcome::Answered));
        let version_fit = Fit::Newer;
        drop(owner.read_finished(&list, ReadOutcome::Unread { version_fit }));
        assert_eq!(
            owner.snapshot().contact,
            HostContact::Unread { version_fit },
            "the list's first read is newer than every list read that was applied"
        );
    }

    /// A read of the host's sessions whose answer arrived and could not be read says unread, with
    /// how the releases fit where the difference explains it, and a read of them that is read ends
    /// its own unread. It ends no refusal of the inbox, and a refusal of it ends its own unread.
    #[tokio::test]
    async fn a_read_of_the_sessions_that_could_not_be_read_says_unread_until_one_is_read() {
        let owner = ContactOwner::new();
        let (_choice, _session) = reaching_paired(&owner, 1);
        assert_eq!(owner.snapshot().contact, HostContact::InContact);

        for version_fit in [Fit::Unknown, Fit::Newer, Fit::Older] {
            let ticket = owner.read_started(ReadKind::List).expect("held");
            assert_eq!(
                owner
                    .read_finished(&ticket, ReadOutcome::Unread { version_fit })
                    .value,
                Finish::Finished
            );
            assert_eq!(
                owner.snapshot().contact,
                HostContact::Unread { version_fit },
                "{version_fit:?}"
            );
        }
        let ticket = owner.read_started(ReadKind::List).expect("held");
        drop(owner.read_finished(&ticket, refused_read()));
        assert_eq!(
            owner.snapshot().contact,
            HostContact::InContact,
            "a refusal of the sessions ends its own unread"
        );
        let ticket = owner.read_started(ReadKind::List).expect("held");
        drop(owner.read_finished(&ticket, ReadOutcome::Answered));
        assert_eq!(
            owner.snapshot().contact,
            HostContact::InContact,
            "an answer of the sessions that was read says in contact"
        );

        // It ends an unread and nothing else: the inbox's refusal stands.
        let ticket = owner.read_started(ReadKind::Contact).expect("held");
        drop(owner.read_finished(&ticket, refused_read()));
        let refused = owner.snapshot().contact.clone();
        assert!(matches!(refused, HostContact::Refused { .. }));
        let ticket = owner.read_started(ReadKind::List).expect("held");
        drop(owner.read_finished(&ticket, ReadOutcome::Answered));
        assert_eq!(
            owner.snapshot().contact,
            refused,
            "the sessions that were read do not end a refusal of the inbox"
        );
    }

    /// One read's good answer does not end another read's failure: the contact of the host in use
    /// says unread while the latest answer of any of the inbox, the list and the numbers could not
    /// be read (with the fit where one of them carries it), and in contact only when none could
    /// not. A replaced connection starts over.
    #[tokio::test]
    async fn one_reads_good_answer_does_not_end_another_reads_unread() {
        let owner = ContactOwner::new();
        let (_choice, first) = reaching_paired(&owner, 1);
        let finish = |kind: ReadKind, outcome: ReadOutcome| {
            let ticket = owner.read_started(kind).expect("held");
            drop(owner.read_finished(&ticket, outcome));
        };
        let unread = |version_fit: Fit| ReadOutcome::Unread { version_fit };
        let says = |version_fit: Fit| HostContact::Unread { version_fit };

        // The list cannot be read and the inbox is read, in turns: unread through every turn.
        for turn in 0..3 {
            finish(ReadKind::List, unread(Fit::Newer));
            assert_eq!(owner.snapshot().contact, says(Fit::Newer), "turn {turn}");
            finish(ReadKind::Contact, ReadOutcome::Answered);
            assert_eq!(
                owner.snapshot().contact,
                says(Fit::Newer),
                "turn {turn}: the inbox that was read does not end the list's unread"
            );
            finish(ReadKind::Numbers, ReadOutcome::Answered);
            assert_eq!(
                owner.snapshot().contact,
                says(Fit::Newer),
                "turn {turn}: nor do the numbers that were read"
            );
        }

        // The fit is the one that a failure carries, whichever read carries it.
        finish(ReadKind::Contact, unread(Fit::Unknown));
        assert_eq!(owner.snapshot().contact, says(Fit::Newer));
        finish(ReadKind::List, ReadOutcome::Answered);
        assert_eq!(
            owner.snapshot().contact,
            says(Fit::Unknown),
            "the inbox's failure stands alone once the list is read"
        );
        finish(ReadKind::Numbers, unread(Fit::Older));
        assert_eq!(owner.snapshot().contact, says(Fit::Older));

        // In contact only when every latest answer was read.
        finish(ReadKind::Numbers, ReadOutcome::Answered);
        assert_eq!(owner.snapshot().contact, says(Fit::Unknown));
        finish(ReadKind::Contact, ReadOutcome::Answered);
        assert_eq!(owner.snapshot().contact, HostContact::InContact);

        // A replaced connection clears them all: no failure of the withdrawn one comes back.
        finish(ReadKind::List, unread(Fit::Newer));
        finish(ReadKind::Contact, unread(Fit::Unknown));
        let (second, _) = connection(2);
        let events = second.session().events();
        assert!(owner.replaced(&first, second, events).value);
        assert_eq!(owner.snapshot().contact, HostContact::InContact);
        finish(ReadKind::Contact, ReadOutcome::Answered);
        assert_eq!(
            owner.snapshot().contact,
            HostContact::InContact,
            "a failure of the withdrawn connection is not one of the new"
        );
    }

    #[tokio::test]
    async fn read_finished_takes_the_ticket_by_reference_and_the_caller_drops_it_outside_the_guard()
    {
        let owner = ContactOwner::new();
        let (_choice, first) = reaching_paired(&owner, 1);
        let ticket = owner.read_started(ReadKind::Contact).expect("held");
        // The connection the read went over is replaced and let go: the ticket holds its session.
        let (second, _) = connection(2);
        let events = second.session().events();
        drop(owner.replaced(&first, second, events));
        let weak = Arc::downgrade(&first);
        drop(first);
        let counted = dropped_under_the_guard(|| {
            let finished = owner.read_finished(&ticket, ReadOutcome::Answered);
            assert_eq!(finished.value, Finish::Superseded);
            drop(finished);
        });
        assert_eq!(counted, 0, "the finish drops nothing under the guard");
        assert!(
            weak.upgrade().is_some(),
            "the ticket still holds the session its read went over"
        );
        let counted = dropped_under_the_guard(|| drop(ticket));
        assert_eq!(counted, 0, "the caller drops it outside the guard");
    }

    // The visits.

    fn empty_inbox() -> AttentionReadResult {
        AttentionReadResult {
            items: Vec::new(),
            more: false,
            dropped: kr_protocol::scalars::U64::new(0),
            gaps: Vec::new(),
            quiet_hours: kr_protocol::scalars::Nullable::null(),
            quiet_now: false,
            quiet_hours_provable: false,
        }
    }

    /// A visit that found a whole inbox over the connection `byte`.
    fn inbox_over(byte: u8) -> (Found, Arc<Connection>) {
        let connection = Arc::new(connection(byte).0);
        (
            Found::Inbox {
                connection: Arc::clone(&connection),
                result: empty_inbox(),
                sessions: Some(Vec::new()),
            },
            connection,
        )
    }

    /// Admits a visit to `target` and begins it: the ticket and the turn's gate.
    fn begun(owner: &ContactOwner, target: &Target) -> VisitTicket {
        let fence = owner.fence();
        let Admit::Admitted { ticket, .. } = owner.admit(target, fence).value else {
            panic!("the visit is admitted");
        };
        assert!(matches!(owner.begin_visit(&ticket).value, Begin::Go(_)));
        ticket
    }

    /// A visit to `target` that found a whole inbox over the connection `byte`, committed.
    fn read_of(owner: &ContactOwner, target: &Target, byte: u8) -> VisitTicket {
        let ticket = begun(owner, target);
        let (found, _) = inbox_over(byte);
        let committed = owner.commit_visit(&ticket, found);
        assert!(matches!(committed.value, Committed::Accepted));
        ticket
    }

    fn rows(owner: &ContactOwner, byte: u8) -> Vec<Row> {
        owner.records(&[host(byte)]).rows
    }

    #[tokio::test]
    async fn a_read_does_not_survive_a_role_change_or_an_active_refusal() {
        let owner = ContactOwner::new();
        let (a, b) = (paired(5, 6), paired(7, 8));
        read_of(&owner, &a, 10);
        assert!(rows(&owner, 5)[0].read.is_some(), "the visit stored a read");
        // The host is chosen: what was read of it goes, and it is no longer one of the others.
        drop(owner.choose(&a, "using"));
        assert!(!owner.holds_resources_of(host(5)));
        assert!(rows(&owner, 5).is_empty());
        // An active read of it is refused, and then another host is chosen: A is left behind with
        // no read, no connection and no read time.
        let (choice, _) = reaching_paired(&owner, 5);
        let _ = choice;
        let ticket = owner.read_started(ReadKind::Contact).expect("held");
        drop(owner.read_finished(&ticket, refused_read()));
        drop(ticket);
        drop(owner.choose(&b, "another"));
        assert!(!owner.holds_resources_of(host(5)));
        let left = rows(&owner, 5);
        assert!(left[0].read.is_none(), "a host left behind holds no read");
        // A new visit that stores a read is the only way back to one.
        read_of(&owner, &a, 11);
        assert!(rows(&owner, 5)[0].read.is_some());
    }

    /// A visit that reached a host and could not read its answer records it as answered and not
    /// read: neither lost nor connected. The fit stands with it where the difference of releases
    /// explains the failure and is left out where it says nothing, and the read that the record held
    /// is gone, since the host no longer answers what that read was of.
    #[tokio::test]
    async fn a_visit_that_could_not_read_the_answer_records_it_as_answered_and_not_read() {
        let owner = ContactOwner::new();
        let a = paired(5, 6);
        read_of(&owner, &a, 10);
        assert!(rows(&owner, 5)[0].read.is_some(), "the visit stored a read");

        for version_fit in [Fit::Newer, Fit::Unknown] {
            let ticket = begun(&owner, &a);
            let committed = owner.commit_visit(&ticket, Found::Unread { version_fit });
            assert!(matches!(committed.value, Committed::Accepted));
            drop(committed);
            let others = owner.snapshot().others.clone();
            assert_eq!(others.len(), 1);
            let unread = HostContact::Unread { version_fit };
            assert_eq!(others[0].contact, unread, "{version_fit:?}");
            assert!(rows(&owner, 5)[0].read.is_none(), "{version_fit:?}");
            let told = serde_json::to_value(&others[0].contact).expect("a contact serialises");
            assert_eq!(
                told,
                if version_fit.differs() {
                    serde_json::json!({ "state": "unread", "version_fit": "newer" })
                } else {
                    serde_json::json!({ "state": "unread" })
                },
                "{version_fit:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_commit_with_another_generation_or_role_or_epoch_is_refused() {
        let owner = ContactOwner::new();
        let a = paired(5, 6);
        // Another generation: the host was forgotten and paired again.
        let old = begun(&owner, &a);
        drop(owner.forget(host(5), Some("forgotten")));
        let new = begun(&owner, &a);
        let (found, connection) = inbox_over(10);
        let committed = owner.commit_visit(&old, found);
        assert!(matches!(committed.value, Committed::Rejected(Some(_))));
        drop(committed);
        drop(connection);
        assert!(rows(&owner, 5)[0].read.is_none());
        assert_eq!(rows(&owner, 5)[0].generation, new.generation);
        // Another role: the host is the one in use.
        drop(owner.choose(&a, "using"));
        let committed = owner.commit_visit(&new, Found::Lost);
        assert!(matches!(committed.value, Committed::Rejected(None)));
        drop(committed);
        // Another epoch: the host was used and left again, which moves its epoch and keeps the record.
        drop(owner.choose(&paired(7, 8), "another"));
        let committed = owner.commit_visit(&new, Found::Lost);
        assert!(matches!(committed.value, Committed::Rejected(None)));
        drop(committed);
        assert!(rows(&owner, 5)[0].read.is_none(), "nothing was written");
        let fresh = begun(&owner, &a);
        assert!(matches!(
            owner.commit_visit(&fresh, Found::Lost).value,
            Committed::Accepted
        ));
    }

    #[tokio::test]
    async fn admit_never_replaces_and_a_mismatch_carries_generation_epoch_and_role() {
        let owner = ContactOwner::new();
        let first = begun(&owner, &paired(5, 6));
        let before = owner.generation_of(host(5));
        let Admit::Mismatch { ticket } = owner.admit(&paired(5, 7), owner.fence()).value else {
            panic!("a record of another pairing is a mismatch");
        };
        assert_eq!(ticket.generation, first.generation);
        assert_eq!(ticket.epoch, first.epoch);
        assert_eq!(ticket.pairing(), Some(host(6)));
        assert_eq!(owner.generation_of(host(5)), before, "nothing was replaced");
        // The host in use is not one to visit.
        drop(owner.choose(&paired(5, 6), "using"));
        assert!(matches!(
            owner.admit(&paired(5, 6), owner.fence()).value,
            Admit::Stale
        ));
    }

    #[tokio::test]
    async fn replace_needs_the_generation_the_epoch_the_other_role_and_the_fence() {
        let owner = ContactOwner::new();
        let (a, again) = (paired(5, 6), paired(5, 7));
        let mismatch = |owner: &ContactOwner| {
            let Admit::Mismatch { ticket } = owner.admit(&again, owner.fence()).value else {
                panic!("a mismatch");
            };
            ticket
        };
        read_of(&owner, &a, 10);
        // The fence moved.
        let ticket = mismatch(&owner);
        let fence = owner.fence();
        drop(owner.forget(host(9), Some("another host")));
        assert!(matches!(
            owner.replace(&ticket, &again, fence).value,
            Admit::Stale
        ));
        // The epoch moved: the host was used and left again.
        read_of(&owner, &a, 11);
        let ticket = mismatch(&owner);
        drop(owner.choose(&a, "using"));
        drop(owner.choose(&paired(9, 10), "another"));
        assert!(matches!(
            owner.replace(&ticket, &again, owner.fence()).value,
            Admit::Stale
        ));
        // The role: the host is in use.
        let ticket = mismatch(&owner);
        drop(owner.choose(&a, "using"));
        assert!(matches!(
            owner.replace(&ticket, &again, owner.fence()).value,
            Admit::Stale
        ));
        drop(owner.choose(&paired(9, 10), "another"));
        // The generation: the host was forgotten and paired again.
        let ticket = mismatch(&owner);
        drop(owner.forget(host(5), Some("forgotten")));
        let _ = begun(&owner, &a);
        assert!(matches!(
            owner.replace(&ticket, &again, owner.fence()).value,
            Admit::Stale
        ));
        // All four hold: the old record goes with what it held.
        read_of(&owner, &a, 12);
        let ticket = mismatch(&owner);
        let before = owner.generation_of(host(5));
        let replaced = owner.replace(&ticket, &again, owner.fence());
        assert!(matches!(replaced.value, Admit::Admitted { .. }));
        assert_ne!(owner.generation_of(host(5)), before);
        assert!(!owner.holds_resources_of(host(5)));
    }

    #[tokio::test]
    async fn a_stale_admit_with_a_moved_fence_changes_nothing() {
        let owner = ContactOwner::new();
        let fence = owner.fence();
        let revision = owner.revision();
        drop(owner.forget(host(9), Some("a host with no record")));
        assert!(
            owner.fence() > fence,
            "a forget moves the fence with no record"
        );
        assert!(matches!(
            owner.admit(&paired(5, 6), fence).value,
            Admit::Stale
        ));
        assert_eq!(owner.generation_of(host(5)), None);
        assert_eq!(owner.revision(), revision);
    }

    #[tokio::test]
    async fn a_record_made_by_admit_is_not_in_others_and_discard_makes_no_event() {
        let owner = ContactOwner::new();
        let revision = owner.revision();
        let ticket = begun(&owner, &paired(5, 6));
        assert!(owner.snapshot().others.is_empty());
        assert_eq!(owner.revision(), revision);
        drop(owner.discard(&ticket));
        assert_eq!(owner.generation_of(host(5)), None);
        assert_eq!(owner.revision(), revision);
        // A record that holds an outcome is not discarded.
        let ticket = begun(&owner, &paired(5, 6));
        assert!(matches!(
            owner.commit_visit(&ticket, Found::Lost).value,
            Committed::Accepted
        ));
        drop(owner.discard(&ticket));
        assert!(owner.generation_of(host(5)).is_some());
    }

    #[tokio::test]
    async fn retire_read_needs_the_generation_and_the_origin() {
        let owner = ContactOwner::new();
        let a = paired(5, 6);
        read_of(&owner, &a, 10);
        let first = rows(&owner, 5).remove(0);
        // Another visit replaced the read: it is over another connection.
        read_of(&owner, &a, 11);
        assert!(
            !owner
                .retire_read(&first, CommandError::refused("signed out"))
                .value
        );
        assert!(rows(&owner, 5)[0].read.is_some());
        // The record is another generation.
        let second = rows(&owner, 5).remove(0);
        drop(owner.forget(host(5), Some("forgotten")));
        read_of(&owner, &a, 12);
        assert!(
            !owner
                .retire_read(&second, CommandError::refused("signed out"))
                .value
        );
        // The generation and the origin are the row's: the contact is the refusal, the read and the
        // connection go, and the epoch moves.
        let third = rows(&owner, 5).remove(0);
        let epoch = third.inbox_epoch;
        let retired = owner.retire_read(&third, CommandError::refused("signed out"));
        assert!(retired.value);
        drop(retired);
        let after = rows(&owner, 5).remove(0);
        assert!(after.read.is_none());
        assert!(after.inbox_epoch > epoch);
        assert!(!owner.holds_resources_of(host(5)));
        let others = owner.snapshot().visible.others;
        assert!(matches!(
            others[0].contact,
            HostContact::Refused {
                request: Asked::Connection,
                ..
            }
        ));
    }

    #[tokio::test]
    async fn remove_record_needs_the_generation_the_epoch_and_the_other_role() {
        let owner = ContactOwner::new();
        let a = paired(5, 6);
        let listed = |owner: &ContactOwner| owner.paired_records().remove(0);
        // The role: the host is in use.
        read_of(&owner, &a, 10);
        let seen = listed(&owner);
        assert_eq!((seen.host, seen.pairing), (host(5), host(6)));
        drop(owner.choose(&a, "using"));
        assert!(
            owner.paired_records().is_empty(),
            "the host in use is not listed"
        );
        assert!(!owner.remove_record(&seen).value);
        // The epoch: the host was used and left again.
        drop(owner.choose(&paired(7, 8), "another"));
        assert!(!owner.remove_record(&seen).value);
        // The generation: the host was forgotten and paired again.
        let seen = listed(&owner);
        drop(owner.forget(host(5), Some("forgotten")));
        read_of(&owner, &a, 11);
        assert!(!owner.remove_record(&seen).value);
        // Unchanged and one of the others: the record goes, with its read and connection, and its
        // row leaves `others`.
        let seen = owner
            .paired_records()
            .into_iter()
            .find(|each| each.host == host(5))
            .expect("listed");
        let before = owner.snapshot().revision;
        let removed = owner.remove_record(&seen);
        assert!(removed.value);
        assert!(removed.revision > before, "the removal is published");
        drop(removed);
        assert_eq!(owner.generation_of(host(5)), None);
        assert!(
            owner
                .snapshot()
                .others
                .iter()
                .all(|other| other.reference != "reference-5")
        );
    }

    #[tokio::test]
    async fn records_copies_a_pointer_not_the_items() {
        let owner = ContactOwner::new();
        let a = paired(5, 6);
        read_of(&owner, &a, 10);
        let (first, second) = (rows(&owner, 5), rows(&owner, 5));
        let (first, second) = (
            first[0].read.as_ref().expect("a read"),
            second[0].read.as_ref().expect("a read"),
        );
        assert!(Arc::ptr_eq(first, second), "the read is shared, not copied");
    }

    #[tokio::test]
    async fn a_read_serial_comes_from_the_owner_wide_counter() {
        let owner = ContactOwner::new();
        read_of(&owner, &paired(5, 6), 10);
        read_of(&owner, &paired(7, 8), 11);
        read_of(&owner, &paired(5, 6), 12);
        let serial = |byte| {
            rows(&owner, byte)[0]
                .read
                .as_ref()
                .expect("a read")
                .serial()
        };
        let (a, b) = (serial(5), serial(7));
        assert!(a > b, "the later read of A is newer than B's: {a} and {b}");
        assert_ne!(a, 0);
        assert_ne!(b, 0);
        // A read of B after both reads of A is newer than both: a counter kept per record would
        // number B's second read below A's second.
        read_of(&owner, &paired(7, 8), 13);
        let (a, b) = (serial(5), serial(7));
        assert!(b > a, "the later read of B is newer than A's: {a} and {b}");
    }

    #[tokio::test]
    async fn every_resource_a_visit_removes_is_dropped_after_the_guard_is_released() {
        // E9: replacing a stored read and a kept connection, a refusal that clears them, a
        // retirement, a removal, a replacement of a record, and a rejected commit.
        let counted = dropped_under_the_guard(|| {
            let owner = ContactOwner::new();
            let a = paired(5, 6);
            read_of(&owner, &a, 10);
            read_of(&owner, &a, 11);
            let ticket = begun(&owner, &a);
            let (found, _) = inbox_over(12);
            drop(owner.commit_visit(&ticket, found));
            let ticket = begun(&owner, &a);
            drop(owner.commit_visit(
                &ticket,
                Found::Refused {
                    refusal: CommandError::refused("no"),
                    request: Asked::AttentionRead,
                },
            ));
            read_of(&owner, &a, 13);
            let row = rows(&owner, 5).remove(0);
            drop(owner.retire_read(&row, CommandError::refused("out")));
            read_of(&owner, &a, 14);
            let again = paired(5, 7);
            let Admit::Mismatch { ticket } = owner.admit(&again, owner.fence()).value else {
                panic!("a mismatch");
            };
            drop(owner.replace(&ticket, &again, owner.fence()));
            read_of(&owner, &again, 15);
            let listed = owner.paired_records().remove(0);
            drop(owner.remove_record(&listed));
            // A rejected commit gives the connection back.
            let ticket = begun(&owner, &a);
            drop(owner.forget(host(5), Some("forgotten")));
            let (found, _) = inbox_over(16);
            drop(owner.commit_visit(&ticket, found));
        });
        assert_eq!(counted, 0, "E9");
    }
}
