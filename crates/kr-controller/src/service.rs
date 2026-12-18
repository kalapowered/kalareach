//! The control daemon itself: admission, the rendezvous and the local service.
//!
//! Creating a session is the part with an order that matters. The reservation is durable before
//! anything is spawned, the launcher's identity is recorded before the worker connects, and the
//! worker's key is stored inside the same transition that marks the session live. A daemon that
//! dies at any point in that sequence finds a record that tells it what happened, which is what
//! makes a lost reply something to resolve rather than a reason to start a second shell.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

use kr_ipc::client::BoundLink;
use kr_ipc::paths::EnvironmentPaths;
use kr_ipc::verify::ControllerIdentity;
use kr_protocol::envelope::{ControlFrame, Outcome, ParamsValue, Response};
use kr_protocol::error::{ErrorCode, ProtocolError};
use kr_protocol::identity::BootIdentity;
use kr_protocol::ids::{
    BootEpoch, BuildId, ConnectionId, ControllerGeneration, RequestId, SessionId,
};
use kr_protocol::scalars::{CanonicalSet, TimestampMs};
use kr_protocol::worker::ReservationId;
use kr_transport::clock::{ContinuousClock, SystemContinuousClock};
use kr_transport::window::ActionWindowIssuer;
use tokio::sync::Mutex;

use crate::desktop::power::Inhibitor;
use crate::directory::Directory;
use crate::error::{ControllerError, Result};
use crate::registry::{LaunchPhase, Registry};
use crate::singleton::SingletonLock;
use crate::supervision::WorkerSupervisor;

#[cfg(any(feature = "testing", test))]
use tokio::sync::oneshot;
#[cfg(feature = "testing")]
use tokio::sync::watch;

/// The daemon on the network.
///
/// It is a child of this module because it is part of the same daemon: it shares the registry, the
/// authority store, the worker directory and the dispatch leases below, and a network module that
/// reached them through a public surface would be a second way into the daemon's own state.
#[path = "net/mod.rs"]
pub mod net;

/// The rounds of plugin admissions this daemon sends its workers.
#[path = "catalogue/rounds.rs"]
mod admission_rounds;

mod account_actions;
mod admission;
mod agent_programs;
mod attention_reach;
pub(crate) mod authority_changes;
mod backup_actions;
mod backup_production;
mod barrier;
mod capabilities;
mod capability_checks;
mod clients;
mod close;
mod configuration;
mod create;
mod footing;
mod host;
mod identifiers;
mod inhibition;
mod insertion;
mod launch_commands;
mod local;
mod local_access;
mod machine_group;
mod organisation;
pub mod plugin_runtime;
mod prompt;
mod reads;
mod recovery;
pub(crate) mod remote_revocation;
mod rendezvous;
mod resources;
mod restored_policy;
pub use self::restored_policy::OwedWrite;
mod grants_check;
mod revocation;
mod routes;
mod standing;
mod start;
mod voice_actions;
mod voice_close;
mod voice_prompt;
mod workers;
mod workflow_sessions;
mod writes;

#[cfg(feature = "testing")]
pub use backup_production::PassPause;
pub use backup_production::{Held as ProductionHeld, ProducerBounds, StopBackupProduction};

pub(crate) use admission::{EnvelopeRefused, Unauthorised};
pub use barrier::DEBT_PASS_INTERVAL;
pub(crate) use barrier::HostWithdrawal;
pub(crate) use barrier::{Asked, Told};
pub use capabilities::{CAPABILITY_REVISION_FILE, DESKTOP_REREAD_INTERVAL};
pub use close::{CLOSE_EXCHANGE, CLOSURE_WATCH_TIMEOUT};
pub(crate) use create::named_shell_refusal;
pub use create::{CREATE_WAIT, RENDEZVOUS_TIMEOUT};
pub use footing::LeaseAsked;
pub(crate) use footing::{Ask, Footing, Lapse, LeasedFooting, LeasedLapse};
pub(crate) use identifiers::SpendFailed;
pub use inhibition::{DEMAND_BUDGET, DEMAND_PATIENCE, POWER_REVIEW_INTERVAL};
pub(crate) use local::serve_each;
pub use local::{
    LOCAL_KEEPALIVE, RETAINED_AUTHORITY_ANSWERS, RETAINED_MACHINE_ANSWERS, WINDOW_RENEWAL,
};
pub(crate) use local_access::LeaseNotLive;
pub(crate) use reads::withheld_page;
pub use rendezvous::LAUNCH_IDENTITY_TIMEOUT;
pub use revocation::Audience;
pub use routes::local_actor;
pub use start::{BOOT_FILE, ControllerSetup, JOB_SWEEP_BOUND};

use admission::{
    AdmittedConnection, FeedStanding, LeaseDenied, remaining_deadline, remaining_deadlines,
};
use barrier::Debts;
#[cfg(any(test, feature = "testing"))]
use barrier::Reach;
use capabilities::DesktopReading;
use create::PendingCreate;
use inhibition::DemandScan;
pub(crate) use workers::ForwardedCall;
use workers::{UNACCOUNTED_WORKER, WORKER_EXCHANGE};
pub(crate) use workflow_sessions::{
    AtTheHostsOwnWorkflow, NodeSession, WorkflowAdmission, WorkflowClose, WorkflowCreate,
};

/// A wall clock, read in UTC milliseconds.
#[derive(Clone)]
pub struct WallClock(Arc<dyn Fn() -> u64 + Send + Sync>);

impl WallClock {
    /// The machine's own wall clock.
    #[must_use]
    pub fn system() -> Self {
        Self::from_fn(|| kr_ipc::now_ms().get())
    }

    /// A wall clock that reads `read`.
    #[must_use]
    pub fn from_fn(read: impl Fn() -> u64 + Send + Sync + 'static) -> Self {
        Self(Arc::new(read))
    }

    /// Its reading now, in UTC milliseconds.
    #[must_use]
    pub fn now_ms(&self) -> u64 {
        (self.0)()
    }
}

impl std::ops::Deref for WallClock {
    type Target = dyn Fn() -> u64 + Send + Sync;

    fn deref(&self) -> &Self::Target {
        &*self.0
    }
}

impl std::fmt::Debug for WallClock {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("WallClock")
    }
}

/// The two clocks a daemon measures time on.
///
/// The continuous clock carries every deadline the daemon decides, and the wall clock every
/// reading of UTC it decides from, raised into its floor first. [`Controller::start`] runs on the
/// machine's own; a test can start a daemon on clocks it moves by hand, by the same path.
#[derive(Clone)]
pub struct Clocks {
    /// The suspend-aware continuous clock.
    pub continuous: Arc<dyn ContinuousClock>,
    /// The wall clock.
    pub wall: WallClock,
}

impl Clocks {
    /// The machine's own clocks.
    #[must_use]
    pub fn system() -> Self {
        Self {
            continuous: Arc::new(SystemContinuousClock::new()),
            wall: WallClock::system(),
        }
    }
}

impl std::fmt::Debug for Clocks {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Clocks")
            .field("continuous", &self.continuous)
            .field("wall", &self.wall)
            .finish()
    }
}

/// A point in a read, or in a worker's rendezvous, that this host's own tests can stop it at: it
/// says it has arrived and waits there until the test lets it go. Armed once, it fires once.
#[cfg(any(test, feature = "testing"))]
#[derive(Debug, Default)]
pub(crate) struct ReadPause(std::sync::Mutex<Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>>);

#[cfg(any(test, feature = "testing"))]
impl ReadPause {
    /// Arms the pause. Returns the end that says the read has arrived, and the end that lets it
    /// go.
    pub(crate) fn arm(&self) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (arrived, arrival) = oneshot::channel();
        let (go, going) = oneshot::channel();
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((arrived, going));
        (arrival, go)
    }

    /// Waits here when the pause is armed.
    pub(crate) async fn wait(&self) {
        let armed = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some((arrived, go)) = armed {
            let _ = arrived.send(());
            let _ = go.await;
        }
    }
}

/// Runs `wait`, which blocks this thread on a standard-library channel, without stopping the
/// runtime the thread belongs to.
///
/// A worker thread of a multi-thread runtime that only blocked would take with it what only a
/// worker does: the runtime stops firing its own timers and the case that waits on one waits for
/// good. The thread hands its core to another thread before it blocks, which is what
/// `tokio::task::block_in_place` does. A thread outside a runtime, and a thread of a
/// current-thread runtime, which has no other thread to hand it to, only block.
///
/// Only this host's own tests reach it: it is compiled with the `testing` feature or under
/// `cfg(test)`, and no shipped build contains it.
#[cfg(any(test, feature = "testing"))]
pub(crate) fn hold_this_thread<R>(wait: impl FnOnce() -> R) -> R {
    match tokio::runtime::Handle::try_current() {
        Ok(runtime) if runtime.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(wait)
        }
        _ => wait(),
    }
}

/// A point in a step that blocks its thread, which this host's own tests can stop it at: the step
/// says it has arrived and waits there, on its thread, until the test lets it go. Armed once, it
/// fires once. The wait uses the standard library's channels, so it can stop a step that runs
/// inside a task, and it holds the thread through [`hold_this_thread`], so that the runtime goes
/// on meanwhile.
#[cfg(feature = "testing")]
#[derive(Debug, Default)]
pub(crate) struct ThreadPause(
    std::sync::Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
);

#[cfg(feature = "testing")]
impl ThreadPause {
    /// Arms the pause. Returns the end that says the step has arrived, and the end that lets it
    /// go.
    pub(crate) fn arm(&self) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (arrived, arrival) = std::sync::mpsc::channel();
        let (go, going) = std::sync::mpsc::channel();
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((arrived, going));
        (arrival, go)
    }

    /// Waits here, blocking this thread, when the pause is armed.
    pub(crate) fn wait(&self) {
        let armed = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some((arrived, go)) = armed {
            let _ = arrived.send(());
            hold_this_thread(|| {
                let _ = go.recv();
            });
        }
    }
}

/// Where this host's own tests hold the withdrawal of network connections: every deregistration
/// that reaches it once it is armed waits there, and the first that announces itself says it has
/// arrived. They go when the test sets the end it was given to `true` or drops it.
#[cfg(feature = "testing")]
#[derive(Debug, Default)]
struct DeregistrationHold(std::sync::Mutex<Option<ArmedDeregistrationHold>>);

/// What an armed [`DeregistrationHold`] holds: the end that says a withdrawal has arrived, until one
/// has, and the end that tells them to go.
#[cfg(feature = "testing")]
#[derive(Debug)]
struct ArmedDeregistrationHold {
    arrived: Option<oneshot::Sender<()>>,
    opened: watch::Receiver<bool>,
}

#[cfg(feature = "testing")]
impl DeregistrationHold {
    /// Arms the hold. Returns the end that says a deregistration has arrived, and the end that lets
    /// them all go.
    fn arm(&self) -> (oneshot::Receiver<()>, watch::Sender<bool>) {
        let (arrived, arrival) = oneshot::channel();
        let (open, opened) = watch::channel(false);
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(ArmedDeregistrationHold {
            arrived: Some(arrived),
            opened,
        });
        (arrival, open)
    }

    /// Waits here when the hold is armed, until it is opened or its end is dropped. A withdrawal
    /// that `announce`s itself is the one whose arrival the test is told of.
    async fn wait(&self, announce: bool) {
        let mut opened = {
            let mut armed = self
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(hold) = armed.as_mut() else {
                return;
            };
            if announce && let Some(arrived) = hold.arrived.take() {
                let _ = arrived.send(());
            }
            hold.opened.clone()
        };
        let _ = opened.wait_for(|open| *open).await;
    }
}

/// A point on a thread that may block, where this host's own tests stop a step: it says it has
/// arrived and waits there, on the thread, until the test lets it go. Armed once, it fires once.
#[cfg(test)]
#[derive(Debug, Default)]
struct BlockingPause(
    std::sync::Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
);

#[cfg(test)]
impl BlockingPause {
    /// Arms the pause. Returns the end that says the step has arrived, and the end that lets it go.
    fn arm(&self) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (arrived, arrival) = std::sync::mpsc::channel();
        let (go, going) = std::sync::mpsc::channel();
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((arrived, going));
        (arrival, go)
    }

    /// Waits here, on this thread, when the pause is armed.
    fn wait(&self) {
        let armed = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some((arrived, go)) = armed {
            let _ = arrived.send(());
            hold_this_thread(|| {
                let _ = go.recv();
            });
        }
    }
}

/// A step of this daemon that its own tests can end where a crash would: the step returns an error
/// there and does nothing after it, and what was already written is left as it was.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StopPoint {
    /// A worker's descriptor has been written, and the section that finds out whether its session
    /// has closed has not begun.
    AfterADescriptorIsWritten,
    /// A closure is recorded and what follows it has not begun: the worker is still in the
    /// directory, and its descriptor is on disk.
    InAClosuresTail,
    /// A closure's removal of the session's descriptor, which is refused.
    AtADescriptorsRetirement,
}

#[cfg(test)]
impl Controller {
    /// Makes the next time a step reaches `point` end there, as a crash at that point would. Once.
    fn stop_at(&self, point: StopPoint) {
        *self
            .stopped_at
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(point);
    }

    /// Whether a test has made the step that is at `point` end there, which it takes back.
    fn stops_at(&self, point: StopPoint) -> bool {
        let mut armed = self
            .stopped_at
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *armed == Some(point) {
            *armed = None;
            return true;
        }
        false
    }

    /// The error a step that ended at a [`StopPoint`] returns.
    fn stopped(point: StopPoint) -> ControllerError {
        ControllerError::supervision(format!("a test ended this step at {point:?}"))
    }
}

/// One announcement of an authority revision that this daemon sent to a worker, as it recorded it
/// for this host's own tests.
#[cfg(feature = "testing")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SentAnnouncement {
    /// The session whose worker the announcement was sent to.
    pub session_id: SessionId,
    /// The revision the announcement carried.
    pub revision: u64,
    /// Whose authority the announcement said the revision withdrew.
    pub reach: kr_protocol::worker::RevisionReach,
    /// How many of that revision's names the daemon already held: nought for the announcement a
    /// worker acknowledges, more for a request for a page of the evidence that follows one.
    pub evidence_from: u64,
}

/// A worker's connection, kept by a test so that whatever else asks the worker has to wait for it.
#[cfg(feature = "testing")]
pub struct HeldWorkerLink {
    _link: workers::WorkerLink,
}

#[cfg(feature = "testing")]
impl Drop for HeldWorkerLink {
    /// The connection goes back to its slot as it was, a link whose exchanges all ended.
    fn drop(&mut self) {
        self._link.give_back();
    }
}

/// The control daemon.
pub struct Controller {
    /// This daemon, as something a task started from a method that has no counted reference can
    /// take one from.
    ///
    /// Recording a closure is the one place that needs it: a closure is written from paths that
    /// hold only a borrow, and every one of them ends work this host may be holding an assertion
    /// for. Weak, because a review must never be what keeps a daemon, and its environment lock,
    /// alive.
    me: std::sync::Weak<Self>,
    registry: Mutex<Registry>,
    directory: Mutex<Directory>,
    /// One authenticated connection per worker.
    ///
    /// Presenting a generation token fences whatever connection held that authority before it, so
    /// a daemon that opened a fresh connection for every call would spend its time fencing itself:
    /// a status read would invalidate a close that had already been authorised. One connection per
    /// worker, used in order, is what stops that.
    connections: Mutex<BTreeMap<SessionId, Arc<tokio::sync::Mutex<Option<BoundLink>>>>>,
    /// The link this daemon reads each worker over: a proxy of its own, in a slot of its own, so
    /// that a read waits for no exchange over the authority link (a close that stands in its
    /// worker holds that link's slot) and fences nothing ([`workers::READ_LINK_BOUND`]).
    read_links: std::sync::Mutex<BTreeMap<SessionId, Arc<tokio::sync::Mutex<Option<BoundLink>>>>>,
    /// The sessions whose closure is watched past [`close::CLOSURE_WATCH_TIMEOUT`]: one slow
    /// watcher for each ([`Self::watch_closure`]). Shared with the watcher's place, which gives it
    /// back when the watcher ends, so a watcher that is the only holder of it needs no daemon.
    slow_closure_watches: Arc<std::sync::Mutex<BTreeSet<SessionId>>>,
    /// How long a closure is watched closely and how often it is looked at after that, where a
    /// case has set them shorter than the daemon's own, for this crate's own tests.
    #[cfg(test)]
    closure_watch_bounds: std::sync::Mutex<Option<(std::time::Duration, std::time::Duration)>>,
    /// The opening of a link to each worker that is under way or has ended with a link that nobody
    /// has taken yet ([`workers::Opening`]): the one presentation of this daemon that a worker may
    /// be holding at its dispatch boundary.
    openings: std::sync::Mutex<BTreeMap<SessionId, Arc<workers::Opening>>>,
    /// The tasks that hold this daemon through `barrier::while_held`, which are not counted as its
    /// owners.
    task_holds: Arc<barrier::TaskHolds>,
    /// Where this host's own tests stop one named task that looks at whether it is the daemon's
    /// last holder between the two counts it compares, so that other tasks can begin or end in
    /// between. The pause holds the thread. Compiled away in every shipped build.
    #[cfg(test)]
    between_the_task_counts: barrier::TaskPause,
    /// Where this host's own tests stop one named task whose work is over, before it leaves the
    /// task count. Compiled away in every shipped build.
    #[cfg(test)]
    before_a_task_leaves_the_count: barrier::TaskPause,
    /// The links remote connections hold to each session's worker, which the session's closure
    /// ends. Weakly, because a link belongs to the connection that opened it.
    ///
    /// A link is entered while the directory is held and lists the session's worker, and a closure
    /// takes the worker out of the directory before it ends these, so a link is either ended by the
    /// closure or refused for the session having closed ([`Controller::hold_proxy`]).
    proxies: std::sync::Mutex<BTreeMap<SessionId, Vec<std::sync::Weak<net::proxy::WorkerProxy>>>>,
    pending: Mutex<BTreeMap<ReservationId, PendingCreate>>,
    /// The reservations whose create ended before it asked for a worker, and whose move to `failed`
    /// the registry refused to take.
    ///
    /// Nothing was launched for any of them, so a repeat of the create is told that the launch
    /// failed, and not that the first attempt is still under way, until the row can be written. It is
    /// written again at the next repeat, and a daemon that starts again settles every such row.
    unwritten_failures: std::sync::Mutex<BTreeSet<ReservationId>>,
    /// The reservations a look or a publication currently holds.
    ///
    /// A challenge presents a generation token, and one presented while that worker's own report is
    /// being published fences the connection this daemon has just opened. So a look and a
    /// publication take the reservation between them, one at a time. Two different reservations
    /// have nothing to say to each other and never wait for one another: a worker that reported
    /// itself must not sit behind a look at somebody else's silent process.
    reservations: Arc<recovery::Reservations>,
    /// Every connection this daemon has admitted, and the authority revision it was admitted at.
    ///
    /// This is the daemon's authority store for live connections. A registration is written in the
    /// same critical section as the caller's final record validation, and withdrawn when the
    /// authority it was made under is revoked or the connection ends.
    admitted: std::sync::RwLock<BTreeMap<ConnectionId, AdmittedConnection>>,
    /// Held for reading by every commit that stands on a connection's registration, from the
    /// check of it to the end of the commit, and for writing by every withdrawal or replacement of
    /// a registration, which therefore lands wholly before the check or wholly after the commit.
    /// The connection table is not held for the length of a commit, so what only reads it, and a
    /// registration that is added, never waits for one.
    ///
    /// # Lock order
    ///
    /// One order holds for the whole crate, and this is the place that states it. A thread that
    /// holds a lock takes only locks that follow it in this order: a lock of a higher number, or,
    /// where a level names its locks in an order of their own, one named after it. It never takes
    /// one that comes before it, nor the same lock again.
    ///
    /// 0. The outer locks of a guarded operation: the configuration edit lock, which stays held
    ///    through the acceptance of a configuration and its barrier; the restored-policy lock,
    ///    which stays held through the raise of its refusal; and a service's own store when it is
    ///    held across `enter_admitted` or `enter_with_a_record`, such as the change-set store's
    ///    transaction.
    /// 1. The registry (the tokio lock).
    /// 2. What a service holds across a registration commit or a pairing step, and no holder of
    ///    the policy waits for: the owner challenges, the attention store, the catalogue's lock
    ///    and then its record transaction, the transfer store, the machine record's publication,
    ///    the privacy and backup stores, the descriptions' stores, the bridge store's file lock,
    ///    the agent tools' lock and then the project writer that a project-scope change holds.
    /// 3. This hold. Its write side is taken holding at most the locks of levels 0 and 1, and its
    ///    read side holding at most those of level 2. Both sides are one lock: a reader that
    ///    comes while a writer waits waits too, so nothing that holds the read side takes it
    ///    again or waits for a lock whose holder waits for it.
    /// 4. The policy.
    /// 5. What a holder of the policy waits for, in this order: the rights ceiling, the anchoring
    ///    lock that serialises the deriving of an anchor (its holder then reads the grant store
    ///    and the clock trust state), the grant store's connection (the rights ceiling is held
    ///    while a debt is written there), the clock trust state, then the device directory's
    ///    connection.
    /// 6. What a commit first takes inside this hold: a service's own answers, marker, document
    ///    or bridge store, the capability checks' lock (held across the capability answers'
    ///    store, which comes after it), the descriptions' fetch state, the backup kit state, and
    ///    the catalogue's bridge members and its record of what it wrote. No commit takes a lock
    ///    of a lower number than this hold, or this hold again.
    /// 7. The connection table, on both its sides: a withdrawal takes the write side while it
    ///    holds the policy, and the check of a registration takes the read side under any lock
    ///    above, a commit's own lock of level 6 among them (the capability checks' lock is held
    ///    when a check begins its transaction).
    /// 8. Leaf locks, whose holder takes no other lock and waits for nothing: the debts, the
    ///    grants' anchors (`GrantLifetimes::anchored`) and their pending records
    ///    (`GrantLifetimes::pending_stored`), the offline anchor's cell, the local access state's
    ///    draws (`LocalAccessState::drawn`), a connection's shares, and the list of connections
    ///    that ended.
    ///
    /// The write side of this hold is also tried, and never waited for, by `settle_ended` when a
    /// holder lets go of a hold, and that holder may still hold a lock of a higher number
    /// (challenges, a store or the policy). When the attempt succeeds, `settle_ended` takes the
    /// connection table and then the list of connections that ended.
    ///
    /// A check that runs inside a transaction on the device directory's connection or the grant
    /// store's reads published words and takes no lock of levels 1 to 4 (`feed_refusal`, the
    /// local owner's standing, the bound cells and the atomics). Those are read at any level and
    /// never locked.
    commit_hold: std::sync::RwLock<()>,
    /// The connections that ended while the registrations were held, whose registrations go when
    /// whoever holds them lets go ([`Self::deregister`]).
    ended: std::sync::Mutex<Vec<ConnectionId>>,
    /// Where this host's own tests stop a withdrawal once it has taken the registrations of the
    /// connections that ended and still holds them, so that a connection can end behind it.
    /// Compiled away in every shipped build.
    #[cfg(test)]
    after_the_ended_are_taken: BlockingPause,
    /// How many withdrawals have begun to wait for the commits that stand on a registration, for
    /// a suite that holds a commit and waits for one to arrive.
    #[cfg(test)]
    withdrawals_waiting: std::sync::atomic::AtomicUsize,
    identity: ControllerIdentity,
    /// The store this daemon keeps its keys in: the one its device keys, its network's keys and
    /// every other key of its host are kept in.
    secret_store: Arc<dyn kr_crypto::store::SecretStore>,
    generation: ControllerGeneration,
    paths: EnvironmentPaths,
    boot_identity: BootIdentity,
    /// The compact form of the boot above, which is what an action window is bound to.
    boot_epoch: BootEpoch,
    /// The suspend-aware continuous clock every deadline this daemon decides is measured on.
    clock: Arc<dyn ContinuousClock>,
    /// The wall clock every reading of UTC this daemon decides from is taken on.
    wall: WallClock,
    /// The machine's own continuous clock, which is the one a deadline crosses a socket on.
    shared_clock: Arc<dyn kr_ipc::clock::SharedClock>,
    /// The action windows of every connection this daemon serves.
    ///
    /// One issuer for the whole daemon, so ending a connection retires its windows and a window
    /// can never first-admit anything through a connection it does not belong to.
    windows: ActionWindowIssuer,
    /// The remote dispatch leases this daemon issues to its workers.
    ///
    /// A lease carries the generation and the authority revision it was issued at, so advancing
    /// the revision invalidates every outstanding lease at once and a replacement daemon cannot
    /// renew a lease it did not issue. The same type holds the revocation barrier, because a lease
    /// running out is not a barrier holding and the two have to be read together.
    leases: crate::authority::AuthorityBarrier,
    /// The identifiers of the mutations the local door is performing, so that two arrivals under
    /// one identifier for different mutations are not both performed.
    identifiers_performing: identifiers::Performing,
    /// The network host this daemon serves, once it is on a network.
    ///
    /// The host is what a revocation needs: withdrawing a registration stops the next request, and
    /// the connections holding those registrations have to lose their write boundary with it. It is
    /// recorded before the listener serves anything, so no connection can be admitted before the
    /// revocation path can reach it.
    network: std::sync::OnceLock<Arc<net::NetworkGuard>>,
    supervisor: Arc<dyn WorkerSupervisor>,
    /// The environment's plugin runtime: started through `supervisor` when a worker first asks
    /// for it, and never at this daemon's start.
    plugin_runtime: Arc<plugin_runtime::PluginRuntime>,
    /// The environment's backup service: the generations this host has produced, their staged
    /// ciphertext and the outbox that carries them.
    ///
    /// It serves no method of its own. `backup.manifest` is a *service* method, which this host
    /// calls rather than answers, so what belongs to the daemon is the accounting: what was
    /// admitted, what is staged, what has been dispatched and what became of it.
    backup: Arc<crate::backup::BackupService>,
    /// The managed service clients this daemon holds for its whole life, built once from its
    /// configuration document: the carrier, the relay lease keeper and the voice service each take
    /// theirs from it, and `kr doctor` says which it holds.
    clients: kr_client::services::ServiceClients,
    /// What carries the backup outbox to the managed storage service, when this host's
    /// configuration document selects one.
    backup_runtime: Option<crate::backup::runtime::BackupRuntime>,
    /// What reads the storage service for a restore, when this host's configuration document
    /// selects one.
    backup_relay: Option<Arc<crate::backup::relay::BackupRelay>>,
    /// What the owner's setup of this host's backups does, when its configuration document selects
    /// a storage service.
    backup_setup: Option<Arc<crate::backup::setup::BackupSetup>>,
    /// What makes this host's backups, when its configuration document selects a storage service.
    backup_production: Option<Arc<backup_production::Production>>,
    /// The carrier of this host's authority feed, when its configuration document names one.
    feed_runtime: Option<crate::authority_feed::FeedRuntime>,
    /// What keeps a relay lease for each paired device, when this host's configuration document
    /// selects a relay lease service.
    relay_keeper: Option<crate::relay_leases::RelayKeeper>,
    /// What lists this computer in the account the host signs in at, when the host can sign in.
    machine_keeper: Option<crate::machine_listing::Keeper>,
    /// What this host has told the account service about its own listing, kept whether or not the
    /// host can sign in, and read by the privacy report.
    pub(crate) machine_listing_record: Arc<crate::machine_listing::record::Record>,
    /// What reads this host's own mailbox, when its configuration document selects an authority
    /// feed, whose service holds that mailbox.
    mailbox_reader: Option<crate::mailbox_reader::MailboxReader>,
    /// What reads the signed release matrix, when this host's `relay.origin` is the managed
    /// service, and what the relay lease service asks before it sends a request for a new lease.
    release_matrix: Option<crate::release_matrix::ReleaseMatrixRuntime>,
    /// The closure that keeps the release matrix unread, when the route is closed and the
    /// document's relay is the managed service. Decided in the start, where a suite's managed
    /// origin stands.
    release_matrix_closed: Option<crate::service::net::platform_proxy::Closed>,
    /// Wakes the task that gives the owner's inbox its notices about the authority feed.
    feed_notice_wake: Arc<tokio::sync::Notify>,
    /// That task, which ends when the daemon is dropped.
    feed_notice_task: std::sync::OnceLock<remote_revocation::EndsWithTheDaemon>,
    /// How many times that task has tried to give one.
    feed_notice_attempts: tokio::sync::watch::Sender<u64>,
    /// The configuration this daemon has put into force.
    ///
    /// A document is a file a person may also edit by hand, and its effects live outside it: the
    /// session number admission enforces is in the registry, the authority fence is in the lease
    /// issuer, and the capability evidence is in the desktop reading. This is what keeps them one
    /// fact. It holds the document those effects came from, so the next acceptance can tell what
    /// moved and run exactly the effects the move owes, whoever wrote it. Every revision is
    /// accepted through one path, and holding this across the read and the effects is what puts
    /// them in order: two acceptances cannot interleave, so the one that finishes last is the one
    /// that read the document on disk.
    accepted_configuration: Mutex<crate::config::AcceptedState>,
    /// The ordinary preferences in force, for the effects that act on them.
    ///
    /// The sleep inhibitor and the desktop reading run outside the acceptance that decided what
    /// they act on, and a document they read for themselves is a second reading: an external
    /// writer can publish between the two, and then an effect acts on one document while the
    /// report describes another. They read this instead, which acceptance writes.
    in_force: std::sync::Mutex<crate::config::InForce>,
    /// The part of this daemon's own environment a session without an environment of its own is
    /// started with, read once when the daemon started.
    ///
    /// Only what [`create::host_context_variables`] allows: a daemon started from a terminal holds
    /// that terminal's exports, a credential among them, and none of those are anybody's session's.
    host_environment: std::sync::Mutex<Vec<kr_protocol::session::EnvironmentVariable>>,
    /// The network and voice selections this daemon read when it started.
    ///
    /// Both are built once, at startup, from the document on disk then, so these are what the
    /// daemon acts on until it next starts, and a later edit is reported as applying then.
    started: crate::config::Started,
    /// The platform's proxy settings, as this daemon reads them. The doctor reads them again
    /// through this handle, so what it says of the machine now comes from the reader the start
    /// used.
    platform_settings: Arc<dyn net::platform_proxy::PlatformSettings>,
    /// What the check at the start found at the proxy. Set once, after the check; it stays unset
    /// when the start made none, and then reads as no proxy.
    proxy_start: std::sync::OnceLock<crate::config::ProxyStart>,
    /// Whether the start skipped the network start for the proxy's sake.
    proxy_skipped: std::sync::atomic::AtomicBool,
    /// What changed in the stored login since the start, as a [`crate::config::ProxyChange`]
    /// number. The last change stays until the next start.
    proxy_changed: std::sync::atomic::AtomicU8,
    /// The task that checks the proxy again when a request failed in a way that may be its
    /// refusal. It ends with this daemon.
    proxy_watch: std::sync::OnceLock<net::proxy_login::Watch>,
    /// The rights ceiling a paired device's every request is decided against, when one is in force.
    ///
    /// Seeded from the document this environment durably accepted, and replaced by every
    /// acceptance whose reading produced a document, before the fence that reading owes is raised:
    /// a narrower ceiling decides every request from that moment, and the fence stops what was
    /// admitted under the wider one. A reading that produced no document leaves it as it is.
    pub(crate) rights_ceiling:
        Arc<std::sync::Mutex<Option<CanonicalSet<kr_protocol::rights::ActionRight>>>>,
    /// The restrictive changes whose debt no barrier has retired yet ([`Debts`]).
    ///
    /// Section 26 fences dispatch before a change affecting authority is acknowledged, so a
    /// restriction whose barrier has not run stops every admission and forward rather than being
    /// reported and passed over ([`Self::check_fence`]).
    debts: Arc<std::sync::Mutex<Debts>>,
    /// The copies of this daemon's authority that a reader reads with no lock: whether a fence is
    /// owed, the authority revision in force and the clocks ([`Footing`]). Each is written under
    /// the lock that orders it: the flag under `debts`, the revision under the registry's.
    copies: Arc<footing::Copies>,
    /// Wakes the debt pass for a debt left to it ([`OwnBarrier`]).
    debt_pass: Arc<tokio::sync::Notify>,
    /// Wakes the watch over paired devices ([`Controller::start_device_watch`]), which an expiry
    /// written down does.
    device_watch: Arc<tokio::sync::Notify>,
    /// How long the watch over paired devices waits between two looks, where this host's own tests
    /// want it shorter than the one the constant names. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    device_watch_every: std::sync::Mutex<std::time::Duration>,
    /// How many looks the watch over paired devices has finished. Compiled away in every shipped
    /// build.
    #[cfg(feature = "testing")]
    device_watch_looks: std::sync::atomic::AtomicU64,
    /// How many looks at the grants a connection stands on have found them standing, counted over
    /// every connection. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    grant_watch_looks: std::sync::atomic::AtomicU64,
    /// How many passes privacy mode's tick has finished. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    privacy_passes: Arc<std::sync::atomic::AtomicU64>,
    /// Whether privacy mode's tick is waiting for its record rather than for its period. Compiled
    /// away in every shipped build.
    #[cfg(feature = "testing")]
    privacy_tick_waiting: Arc<std::sync::atomic::AtomicBool>,
    /// Makes the attention store's cursor unreadable to the numbering of feed notices. Compiled
    /// away in every shipped build.
    #[cfg(feature = "testing")]
    notice_cursor_unreadable: std::sync::atomic::AtomicBool,
    /// Where this host's own tests stop a lease presentation that has read the clock, before it
    /// waits for the policy's lock. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    before_presentation_lock: crate::attention::Pause,
    /// Where this host's own tests stop a withdrawal from an organisation, or making the host
    /// exclusively organisation-managed, once its policy is written and before its fence is
    /// published, so that another change can try to land in between. Compiled away in every
    /// shipped build.
    #[cfg(feature = "testing")]
    after_an_organisation_restriction_commits: crate::attention::Pause,
    /// Where this host's own tests stop a worker's rendezvous once its claim is committed, before
    /// its specification is made. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    after_the_claim: ReadPause,
    #[cfg(feature = "testing")]
    after_a_feed_request_was_carried_out: ReadPause,
    /// How the loop that serves one local connection paces what it writes unasked. A shipped build
    /// has the one pace the constants name; this host's own tests choose another.
    #[cfg(feature = "testing")]
    local_pace: std::sync::Mutex<local::LocalPace>,
    /// How many writes of a local connection's loop have had to wait for their peer. Compiled
    /// away in every shipped build.
    #[cfg(feature = "testing")]
    local_writes_blocked: std::sync::atomic::AtomicUsize,
    /// How many bytes of padding a test has the answer to a stop request carry, so that it is
    /// larger than a socket's buffer. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    stop_answer_padding: std::sync::atomic::AtomicUsize,
    /// Where this host's own tests stop a forwarded mutation once its admission has been asked and
    /// before it takes its lease, so that a debt can be published there. Compiled away in every
    /// shipped build.
    #[cfg(feature = "testing")]
    before_the_lease: ReadPause,
    /// Where this host's own tests stop an announcement of an authority revision once a worker's
    /// acknowledgement is recorded and before the pages of evidence that follow it are asked for,
    /// so that the worker can be made busy in between. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    after_an_acknowledgement: ReadPause,
    /// Where this host's own tests stop a request for a page of a worker's fence evidence once it
    /// holds the worker's link and has taken the instant its time limit ends at, which is also the
    /// check that time is left for it, before the exchange begins under that limit, so that time
    /// can pass in between. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    before_a_pages_limit: ReadPause,
    /// Where this host's own tests stop the pass that collects the names workers owe and asks the
    /// workers that are pending, at its beginning and before it does either, so that what each
    /// step finds can be arranged first. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    before_an_evidence_pass: ReadPause,
    /// How many pages of one worker's fence evidence this host's own tests let one announcement
    /// collect, where they need fewer than the bound that is in force. Compiled away in every
    /// shipped build.
    #[cfg(feature = "testing")]
    evidence_pages_limit: std::sync::atomic::AtomicUsize,
    /// The task that reads back what the workers an earlier run recorded still hold, for this
    /// host's own tests to wait for. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    read_back: std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// Every announcement of an authority revision this daemon has sent to a worker, in the order
    /// it sent them, for this host's own tests. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    announcements_sent: std::sync::Mutex<Vec<SentAnnouncement>>,
    /// Every ask the daemon's own pass has made of a pending worker, with the time it began, for
    /// this host's own tests. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    pending_asks: std::sync::Mutex<Vec<(SessionId, tokio::time::Instant)>>,
    /// Whether the daemon's own pass is held from asking the workers that are pending, for this
    /// host's own tests. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    pass_asks_held: std::sync::atomic::AtomicBool,
    /// Every time this daemon has asked whether a worker has ended, by the worker's session, for
    /// this host's own tests. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    reconciliations: std::sync::Mutex<Vec<SessionId>>,
    /// Every time the retry of a record of this daemon's own ended its look at a worker's end with
    /// nothing recorded, by the worker's session, for this host's own tests. Compiled away in every
    /// shipped build.
    #[cfg(feature = "testing")]
    retries_that_recorded_nothing: std::sync::Mutex<Vec<SessionId>>,
    /// How many challenges this daemon's recoveries have presented to workers, for this host's own
    /// tests. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    challenges_presented: std::sync::atomic::AtomicUsize,
    /// Where this host's own tests stop a barrier's first step once it has advanced the revision
    /// and withdrawn the registrations, before the lease issuer adopts the revision. The pause
    /// holds the thread, not the task: nothing the test asks from here awaits. Compiled away in
    /// every shipped build.
    #[cfg(feature = "testing")]
    before_the_leases_adopt: crate::attention::Pause,
    /// Where this host's own tests stop a change to the record of enrolled environments once it
    /// holds the record's lock and before it asks the admission again, so that a fence can land in
    /// between. The pause holds the thread, not the task, and the lock with it. Compiled away in
    /// every shipped build.
    #[cfg(feature = "testing")]
    after_the_environment_record_is_taken: crate::attention::Pause,
    /// Where this host's own tests stop a change to the saved launch commands once it holds the
    /// store's lock and before it asks the admission again. The pause holds the thread, not the
    /// task, and the lock with it. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    after_the_launch_commands_are_locked: crate::attention::Pause,
    /// Where this host's own tests stop a change to the saved launch commands inside the commit,
    /// where the registration is held and nothing of the file has been written yet. The pause holds
    /// the thread. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    inside_the_launch_commands_commit: crate::attention::Pause,
    /// How many reads of the saved launch commands this daemon has answered, which a test waits on
    /// to know that a client has read the list. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    launch_commands_listed: std::sync::atomic::AtomicU64,
    /// Where this host's own tests stop an environment refresh once the platform has answered and
    /// the record has taken the answer in, before the admission is asked again to open a bridge,
    /// so that a fence can land in between. The pause holds the thread. Compiled away in every
    /// shipped build.
    #[cfg(feature = "testing")]
    after_the_environment_is_recorded: crate::attention::Pause,
    /// The platform this host's own tests have a refresh ask in place of the real one. Compiled
    /// away in every shipped build.
    #[cfg(feature = "testing")]
    environment_observer:
        std::sync::Mutex<Option<Arc<dyn crate::bridge::store::Observer + Send + Sync>>>,
    /// Where this host's own tests stop a retry that has found its retained answer, before the
    /// admission it arrived under is asked again, so that a withdrawal can land in between.
    /// Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    after_the_retained_lookup: ReadPause,
    /// Where this host's own tests stop a paired device's prompt that names a draft once the
    /// worker's link is held, before its route is claimed, so that privacy mode can change in
    /// between. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    after_the_link: ReadPause,
    /// Where this host's own tests stop an attach drawn the rows above the live screen once the
    /// privacy state is read for it, before it is forwarded, so that privacy mode can change in
    /// between. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    after_the_privacy_check: ReadPause,
    /// Where this host's own tests stop a paired device's prompt that names a draft once the
    /// privacy generation is read for it, before the device's registration is asked, so that
    /// privacy mode can change in between. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    after_the_stamp: ReadPause,
    /// Where this host's own tests stop a paired device's `session.images` read after the
    /// session has been found open and the first registry look is done, before the transfer
    /// journal is read, so that the session can close in between. Compiled away in every shipped
    /// build.
    #[cfg(feature = "testing")]
    after_the_first_registry_ask: ReadPause,
    /// Where this host's own tests stop a paired device's `session.images` read once the transfer
    /// journal has been read, before the registry is looked at again, so that privacy mode, the
    /// session or the device's registration can change in between. Compiled away in every shipped
    /// build.
    #[cfg(feature = "testing")]
    after_the_store_read: ReadPause,
    /// Where this host's own tests stop a paired device's voice read, after the privacy state a
    /// context read is held to has been taken and before the read, so that privacy mode can change
    /// in between. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    after_the_voice_state_was_taken: ReadPause,
    /// Where this host's own tests stop a first admission at the local door that holds its action
    /// identifier, once its effect is spawned and before the service that performs it is asked, so
    /// that a copy of the request can arrive on another connection before the action has written
    /// its claim. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    before_a_door_effect: ReadPause,
    /// Where this host's own tests stop a pairing or owner-confirmation write once the door has
    /// decided its caller and before the service that records or answers it is asked, so that the
    /// local owner's lease can end in the wait. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    after_the_pairing_caller: ReadPause,
    /// Where this host's own tests stop a local write once the route that performs it has
    /// answered, before the answer is told, so that a connection can be withdrawn or a fence set
    /// where the answer is asked what it stands on. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    after_a_route_answers: ReadPause,
    /// Where this host's own tests stop the local door as it begins to tell an answer, so that
    /// authority can change after the route's own work and before the check that decides what is
    /// shown. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    before_a_reply_is_told: ReadPause,
    /// Where this host's own tests stop the answer to a stop request as it is about to be written,
    /// before the daemon is told to stop for it. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    before_a_stop_answer_is_written: ReadPause,
    /// Where this host's own tests stop a reading of the local owner's lease just before it takes
    /// the policy lock, which a policy commit holds across its storage writes, so that a fence can
    /// be owed in that wait. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    before_the_policy_lock: ThreadPause,
    /// Where this host's own tests stop a raise of a feed refusal once it holds the registry's
    /// guard and the hold on commits, before it asks for the policy's lock, so that a commit that
    /// stands on a registration can ask for the hold in that wait. Compiled away in every shipped
    /// build.
    #[cfg(feature = "testing")]
    after_the_hold_of_a_feed_refusal: ThreadPause,
    /// Where this host's own tests stop a frame's ask once the local owner's lease has been read,
    /// and before the footing's question, so that a fence, a withdrawal or a policy commit can come
    /// after the last wait. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    after_the_lease_is_read: ThreadPause,
    /// Where this host's own tests stop the authority feed's check of a network connection just
    /// before it takes the connection's shares lock, so that a fence can be owed in that wait.
    /// Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    before_the_shares_lock: ThreadPause,
    /// Where this host's own tests stop a frame written to a network connection once the authority
    /// feed's refusal has been read, which is the last read that takes a lock, and before the
    /// standing the frame is asked at the stream, so that a fence, a withdrawal, a revision or the
    /// grant's own end can come after the last wait. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    after_the_feed_is_read: ThreadPause,
    /// Where this host's own tests stop the record of an owner's request or of its answer once the
    /// authority feed's refusal has been asked where it takes its locks, and before the bound of
    /// the local owner's lease is copied, so that the lease, the feed's refusal, a fence or the
    /// grant's own end can come after the last wait. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    after_the_record_asks_the_feed: ThreadPause,
    /// Where this host's own tests stop the record of an owner's request or of its answer once its
    /// first write has been made, before its last ask, so that a lapse that comes while that write
    /// stands is seen refused at the commit. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    after_the_first_write: ThreadPause,
    /// How many records of an owner's request or of its answer have made their first write. A
    /// record that a lapse refuses before that write is not counted. Compiled away in every
    /// shipped build.
    #[cfg(feature = "testing")]
    first_writes_reached: std::sync::atomic::AtomicUsize,
    /// Where this host's own tests stop a local connection's writer once the socket has room again
    /// after a wait for it, before the footing's question that precedes the next transport write.
    /// Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    after_a_wait_for_room: ThreadPause,
    /// Where this host's own tests stop the record of an owner's request or of its answer just
    /// before its transaction begins, which stands for the wait for the pairing records' write
    /// lock, so that a policy commit, which needs that lock, can land in it. Compiled away in
    /// every shipped build.
    #[cfg(feature = "testing")]
    before_the_record_begins: ThreadPause,
    /// Where this host's own tests stop an admission check just before the footing's question,
    /// which is its last reading, so that the deadline can pass at that pause. Compiled away in
    /// every shipped build.
    #[cfg(feature = "testing")]
    before_the_last_fence_read: ThreadPause,
    /// Each reply the local door's sink consumed, with the request it answers, in the order they
    /// were written: what a test reads to hold that a caller is given the reply that was made and
    /// no other. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    replies_written: std::sync::Mutex<Vec<(kr_protocol::ids::RequestId, ControlFrame)>>,
    /// Each reply `told` or `declined` made, with the request it answers and whether it was told,
    /// noted where it is made and not where it is written: what a test compares with the replies
    /// the sink consumed, so that a reply the sink writes is the one that was made. Compiled away
    /// in every shipped build.
    #[cfg(feature = "testing")]
    replies_made: std::sync::Mutex<Vec<(kr_protocol::ids::RequestId, bool, ControlFrame)>>,
    /// Where this host's own tests stop a copy of an action at the local door that its window
    /// refuses, once it has looked for the claim of the action and found none while another arrival
    /// may carry the action out, so that the other arrival can end in between. Compiled away in
    /// every shipped build.
    #[cfg(feature = "testing")]
    after_a_copy_looked_for_a_claim: ReadPause,
    /// Where this host's own tests stop a paired mutation or history page after the worker replies,
    /// before the answer is checked against the device's authority, so that the authority can
    /// change in between. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    after_the_worker_answered: ReadPause,
    /// Where this host's own tests stop a paired device's connection once it has answered a frame,
    /// before it goes on to the next one, so that a device reads that answer before a connection
    /// that has ended is closed under it. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    after_a_frame_is_answered: ReadPause,
    /// Where this host's own tests stop a paired device's key registration that found no retained
    /// answer, before it looks again, so that an earlier attempt can finish in between. Compiled
    /// away in every shipped build.
    #[cfg(feature = "testing")]
    before_the_second_retained_lookup: ReadPause,
    /// Where this host's own tests stop an automation mutation that has passed the admission it
    /// arrived under, before the workflow journal's transaction asks the admission again, so that
    /// a fence can land in between. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    after_the_automation_admission: ReadPause,
    /// Where this host's own tests stop a catalogue or plugin mutation that the catalogue has
    /// answered, before the wait for the admission revision that follows the answer, so that a
    /// fence can land in between. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    after_the_catalogue_answer: ReadPause,
    /// Where this host's own tests stop a network connection the transport has authorised, before
    /// the host registers it, so that a revocation can land in between. Compiled away in every
    /// shipped build.
    #[cfg(feature = "testing")]
    before_a_connection_is_registered: ReadPause,
    /// Where this host's own tests hold the withdrawal of a connection whose control stream was
    /// lost, so that the loss is declared while its registration still stands. Compiled away in
    /// every shipped build.
    #[cfg(feature = "testing")]
    before_a_connection_is_deregistered: DeregistrationHold,
    /// Where this host's own tests stop a read whose worker has stopped answering, once it has
    /// asked the kernel and before it looks at what this daemon holds of the session. Compiled
    /// away in every shipped build.
    #[cfg(test)]
    before_the_record: ReadPause,
    /// Where this host's own tests stop a barrier, once it has captured its debts and advanced the
    /// revision and before it tells the workers, so that another change can advance the revision
    /// in between. Compiled away in every shipped build.
    #[cfg(any(test, feature = "testing"))]
    before_a_barrier_tells: ReadPause,
    /// Where this host's own tests stop an adoption that has recorded a worker, before it
    /// publishes the worker, so that a closure can land in between. Compiled away in every shipped
    /// build.
    #[cfg(test)]
    before_a_worker_is_published: ReadPause,
    /// Where this host's own tests stop what a start sets going for the workers it holds, once it
    /// has read them from the directory and before it begins on them, so that a closure can try to
    /// land in between. Compiled away in every shipped build.
    #[cfg(test)]
    after_a_start_reads_the_directory: ReadPause,
    /// Where this host's own tests stop a remote connection's link to a worker after the worker was
    /// read from the directory and before the link is opened, so that a closure can land in
    /// between. Compiled away in every shipped build.
    #[cfg(test)]
    before_a_proxy_is_opened: ReadPause,
    /// Where this host's own tests stop a remote connection's refusal of a mutation after it is
    /// made and before it is worded for the device, so that a copy of the request can claim the
    /// action's route in between. Compiled away in every shipped build.
    #[cfg(test)]
    before_a_refusal_is_worded: ReadPause,
    /// Where this host's own tests stop a remote connection's mutation that found no record of its
    /// action, once its admission is checked and before the service that performs it is asked, so
    /// that a copy of the request can perform and record the action in between. Compiled away in
    /// every shipped build.
    #[cfg(test)]
    before_the_effect: ReadPause,
    /// Where this host's own tests stop a retained create answer once its check has passed, before
    /// the lookup of the reservation the answer is about waits for the registry, so that a fence
    /// can land in between. Compiled away in every shipped build.
    #[cfg(test)]
    before_a_reservation_is_looked_up: ReadPause,
    /// Where this host's own tests stop a voice change that found no record of its action, once the
    /// early look is over and before it claims the action, so that a copy of it can claim and
    /// record the action in between. Compiled away in every shipped build.
    #[cfg(test)]
    before_a_voice_change_claims: ReadPause,
    /// Set by this host's own tests to make the next look at where a session starts end as a task
    /// that panicked does, which the create waiting for it meets as a failure to join. The flag is
    /// taken by the first look. Compiled away in every shipped build.
    #[cfg(test)]
    place_lookup_panics: std::sync::atomic::AtomicBool,
    /// Where this host's own tests stop a close asked for by voice once it is held against its
    /// grant and before the revision and the authority are read, so that a withdrawal of the grant
    /// can land in between. Compiled away in every shipped build.
    #[cfg(test)]
    after_a_voice_forward_is_held: ReadPause,
    /// Where this host's own tests stop a close that has read its worker from the directory, before
    /// it asks for the worker's connection, so that a closure can land in between. Compiled away in
    /// every shipped build.
    #[cfg(test)]
    before_a_close_asks_for_its_link: ReadPause,
    /// Where this host's own tests stop a create that has read its worker from the directory,
    /// before it asks the worker to describe the session, so that a closure can land in between.
    /// Compiled away in every shipped build.
    #[cfg(test)]
    before_a_created_session_is_read: ReadPause,
    /// Where this host's own tests stop a create that is waiting for the end of the worker it could
    /// not reach, after a look that found no closure and before the next, so that the worker's
    /// process can end in between. Compiled away in every shipped build.
    #[cfg(test)]
    after_a_worker_is_looked_for_in_vain: ReadPause,
    /// Where this host's own tests stop the task that makes a worker known, before it writes the
    /// worker's descriptor, so that a second look at the same reservation can try to begin while
    /// the publication is in flight. Compiled away in every shipped build.
    #[cfg(test)]
    before_a_worker_is_made_known: ReadPause,
    /// Where this host's own tests stop a tell of a worker after the statement has been drawn and
    /// before it is sent, so that a change of the bound can commit between the two. Compiled away
    /// in every shipped build.
    #[cfg(test)]
    after_the_local_access_is_drawn: ReadPause,
    /// Where this host's own tests stop the thread that writes a worker's descriptor, before it
    /// writes, so that the daemon can be let go while the write is still to be made. Compiled away
    /// in every shipped build.
    #[cfg(test)]
    before_a_descriptor_is_written: BlockingPause,
    /// Where this host's own tests stop the thread that forgets old answers to a request for the
    /// checks, once the host has said it may forget and before the record is taken, so that a
    /// correction of the clock can land in between. Compiled away in every shipped build.
    #[cfg(test)]
    after_the_answers_clock_is_proven: BlockingPause,
    /// Where this host's own tests stop a start of the disclosed checks that holds its registration
    /// and the checks' lock, before it looks in the record of answers, so that a fence can land in
    /// between. Compiled away in every shipped build.
    #[cfg(test)]
    before_a_capability_check_looks: BlockingPause,
    /// The step this host's own tests have made stop where a crash would, if one is armed
    /// ([`StopPoint`]). Compiled away in every shipped build.
    #[cfg(test)]
    stopped_at: std::sync::Mutex<Option<StopPoint>>,
    /// The environment's transfer service, whose methods this daemon admits and dispatches.
    transfer: Arc<crate::transfer::TransferModule>,
    /// The environment's project service, whose methods this daemon admits and dispatches.
    project: Arc<crate::project::ProjectModule>,
    /// What this host last proved about running Git for a paired device: at this daemon's start,
    /// and again at each `host.doctor`. The door to the five repository operations reads it.
    qualification: std::sync::RwLock<Arc<kr_project::service::Qualification>>,
    /// The environment's plugin catalogues, whose two method groups this daemon dispatches.
    catalogue: Arc<crate::catalogue::CatalogueModule>,
    /// What the workers hold live and which of them have reported it, which the catalogue asks
    /// before a reclaim that needs room.
    plugin_bridge: Arc<crate::catalogue::bridge::WorkerBridge>,
    /// What asks the admissions cadence for a pass before its next tick.
    admissions_due: Arc<tokio::sync::Notify>,
    /// Why admissions could not be handed over lately, for the doctor's catalogue check.
    admission_notes: std::sync::Mutex<Vec<String>>,
    /// The reader of admitted packages a session's command integrations are filled from, which
    /// checks each package once.
    integrations: Arc<crate::catalogue::integrations::Integrations>,
    /// The one permit of the look for agent programs. The blocking thread of a look holds it until
    /// the look has ended, whether or not its caller still waits, so that calls on a stalled disk
    /// cannot use up the daemon's blocking threads; a second look meanwhile is refused.
    agent_program_look: Arc<tokio::sync::Semaphore>,
    /// The environment's grants and invitations, which the sharing and device method groups act on.
    sharing: Arc<crate::sharing::SharingService>,
    /// The environment's voice service: the coordinator and the seams it reads and proposes
    /// through. Built after the daemon exists, because two of its seams hold a weak reference back.
    voice: std::sync::OnceLock<Arc<crate::voice::VoiceModule>>,
    /// How long the voice service waits on a session's worker.
    voice_budgets: std::sync::Mutex<voice_actions::VoiceBudgets>,
    /// This host's own sign-in to the managed account service, which managed voice, the relay lease
    /// service and managed storage present.
    account: Arc<crate::account::HostAccount>,
    /// This host's own sign-in to the storage service the person runs, when `storage.origin` names
    /// a service that is not the managed one. It is given to the storage clients and to nothing
    /// else.
    storage_account: Option<Arc<crate::account::HostAccount>>,
    /// The environment's privacy record: privacy mode's generation, what each session still owes,
    /// and the root that drives the backup service, delivery and the descriptions through it.
    pub(crate) privacy: Arc<crate::privacy::EnvironmentPrivacy>,
    /// The environment's session names and descriptions: the pins people set and the provenance of
    /// generated descriptions, which outlive a session.
    pub(crate) descriptions: Arc<crate::describe::DescribeModule>,
    /// The environment's notification delivery service.
    pub delivery: Arc<crate::push::DeliveryModule>,
    /// The key this host holds for voice calls on the owner's own account, in the secret store.
    pub(crate) voice_credentials: crate::voice::VoiceCredentials,
    /// The provider of calls on the owner's own key, and through it the record of those calls and
    /// the registry over it. It exists whether or not the document selects it, because the
    /// owner's `forget-calls` and `remove` act on records a selection left behind.
    pub(crate) own_voice: Arc<kr_client::services::own_voice::OwnVoiceProvider>,
    /// The loop that drives it: recovery at start, then a pass on every tick.
    delivery_runtime: Arc<crate::push::runtime::DeliveryRuntime>,
    /// The gateways a paired device may name in the credential it hands this host: the official
    /// one, whose origin is also where an owed revocation is asked when no credential is held for
    /// it, and the ones the configuration document lists. The official origin is read once at
    /// start, and the list whenever the document is put into force.
    gateways: Arc<crate::push::gateways::AllowedGateways>,
    /// How a paired device's request waits for its effect before it is told the outcome is
    /// unknown, where a suite gave this host's daemon a wait of its own. Read once at start.
    /// Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    effect_wait: Option<crate::testing::EffectWait>,
    /// The paired devices, for the device method group.
    ///
    /// A view on this daemon's own registry database, which is the file the network half keeps its
    /// device records in, so the two see one set of devices whether or not this host is on a
    /// network.
    devices: Arc<net::devices::DeviceDirectory>,
    /// The mutations paired devices have sent that are being served and have not yet claimed the
    /// route of their action, which is what tells a refused repeat that its first copy has not
    /// left a route yet. In memory only.
    arrivals: Arc<net::arrivals::Arrivals>,
    /// Every grant's lifetime on this host, measured on this daemon's clocks.
    lifetimes: Arc<net::lifetimes::GrantLifetimes>,
    /// The owner confirmations this host asks for, has answered and has spent, whether or not it
    /// is on a network.
    owner: Arc<net::owner::OwnerAuthority>,
    /// This host's own stored-envelope key pair, whose public half its paired devices hold as its
    /// declared key. `backup.checkpoint` seals its proof with it. It is held here, apart from the
    /// storage arm that also holds it, because a host with no storage service answers that method
    /// too.
    stored_envelope: kr_crypto::keys::StoredEnvelopeKeyPair,
    /// What is true of this host rather than of one grant: the revision in force, the organisation
    /// leases it holds and the optional bounded offline-validity policy its owner chose.
    ///
    /// Every request intersects its grant with this, so it is read far more often than it is
    /// written and a plain lock is what it wants. It is shared rather than owned outright: the
    /// delivery runtime intersects an external destination's grant with the same policy at every
    /// question, and the automation service decides each node it dispatches under it.
    ///
    /// Its place among the crate's locks is in the lock order on `commit_hold`.
    policy: Arc<std::sync::Mutex<crate::grants::HostPolicy>>,
    /// What the host's local owner may do, as the policy in force states it: whether the host is
    /// exclusively organisation-managed and the two ends of each lease of its own key.
    ///
    /// One value, published whole by the function that puts a policy in force
    /// ([`Self::put_in_force`]), under the policy's lock and after the policy's leases are
    /// published. It is read with no lock, by the checks that run inside a transaction on the
    /// device directory's connection and may not take the policy's: whether the local owner is
    /// shut out to the recovery set ([`Self::local_owner_is_closed`]).
    local_owner_standing: arc_swap::ArcSwap<crate::grants::policy::LocalOwnerStanding>,
    /// Moves whenever something a paired device's authority is decided from changes: this host's
    /// policy, or the rights ceiling in force.
    ///
    /// A batch a subscription carries is written under the decision that allowed it, and that
    /// decision names the epoch it was taken at. The write boundary reads this at every attempt to
    /// hand bytes over, so a change that lands while a batch waits for the writer or for the peer
    /// stops it there: the batch is decided again, or, once bytes are moving, the connection ends.
    authority_epoch: std::sync::atomic::AtomicU64,
    /// Which of the refusals on remote grants stand now: this host is behind its feed, this host
    /// waits for the person at this machine to confirm a policy it found restored, the feed shows
    /// a withdrawal this host cannot verify, the feed removed this host.
    ///
    /// One word, so a reader sees them in one reading. It mirrors the flags of the policy and is
    /// changed with them under the policy's lock, because a check that runs inside a transaction
    /// cannot take that lock again. Work admitted before a refusal rose is held to it here
    /// ([`Controller::feed_refusal`]), and the pairing records read it where an owner confirmation
    /// is spent.
    feed_refusal: Arc<crate::grants::RemoteRefusal>,
    /// The record that the policy this host holds was found restored from an earlier state, and
    /// the lock that orders a change of it and of the wait it keeps
    /// ([`crate::grants::restored`]). Taken before the registry's guard.
    restored_policy: tokio::sync::Mutex<crate::grants::restored::Kept>,
    /// How many times this run found the registry behind its authority feed from a state of not
    /// being behind it, or found the registry's revision lower than at the run's last comparison
    /// (a registry put back again). The carrier restarts its scan on each, even when the write of
    /// the record of the finding failed ([`Controller::authority_feed_behind`]).
    restores_found: std::sync::atomic::AtomicU64,
    /// The highest revision the registry has stood at in this run's comparisons with the feed or
    /// in a request the carrier carried out.
    compared_revision: std::sync::atomic::AtomicU64,
    /// The wait for the pairing records' write lock that a refusal which rose is in, while it has
    /// gone on past the database's busy timeout ([`Controller::stuck_drain`]).
    feed_drain: std::sync::Mutex<Option<remote_revocation::StuckDrain>>,
    /// The ask this crate's own unit tests substitute for the wait's ask of the pairing records'
    /// write lock, so that a case can drive the wait of a refusal that rises with a connection it
    /// has set up. Compiled only into the crate's unit-test build.
    #[cfg(test)]
    lock_ask: std::sync::Mutex<Option<std::sync::Arc<remote_revocation::LockAsk>>>,
    /// What a withdrawal the feed shows complete and this host cannot verify names, while one
    /// stands: the devices, and the keys they hold, that keep no standing over the feed.
    feed_withheld: std::sync::Mutex<remote_revocation::Withheld>,
    /// What this daemon has told its session workers the host's local owner may do, and what each
    /// has acknowledged.
    local_access: local_access::LocalAccessState,
    /// The authorisation key a lease for the host's own local owner names.
    host_authorisation_key: kr_protocol::scalars::AuthorisationKey,
    /// The policy's clock floor itself, which the policy shares with every holder of it.
    ///
    /// The write boundary decides at every attempt to hand bytes over whether a relayed batch's
    /// decision has run out by this host's reading of UTC, and a poll cannot wait for the policy's
    /// lock. This is the same floor the lock guards, not a copy of it: whoever raises it under the
    /// lock, the automation path included, raises what the poll reads, and the reading the poll
    /// takes raises what every later decision stands on.
    ///
    /// It also keeps what is owed a record. A refusal the clock decided has to outlive this
    /// process: a clock wound back before the next start would otherwise find the floor as it was
    /// last written and allow what was refused. The write can fail, so the debt is kept rather than
    /// dropped, and while it is owed no decision that reads the clock is taken
    /// ([`crate::grants::policy::UtcFloor::bound`]). Every later decision on the floor, the relay
    /// once a batch is refused, and the network's record task write the floor again until a write
    /// lands.
    utc_floor: Arc<crate::grants::policy::UtcFloor>,
    /// This host's half of the remote authority feed: the revisions only it issues, the revocation
    /// records it retains, and the synchronisation it owes before it serves remote work again.
    feed: std::sync::Mutex<crate::grants::AuthorityFeed>,
    /// The environment's change-set service, which reads repositories through the project
    /// service's own profile and boundary.
    changesets: Arc<crate::changeset::ChangeSetModule>,
    /// The environment's automation service: workflow definitions, runs and the causal budgets
    /// they share. It reads the grant each definition names from this daemon's own grant store.
    automation: Arc<crate::automation::AutomationModule>,
    /// The session number admission enforces now, as the registry last took it, readable without
    /// the registry's lock. A new workflow chain's created-session ceiling does not exceed it.
    sessions_in_force: std::sync::atomic::AtomicU64,
    /// The description budgets the owner chose in the document this host last accepted, which a
    /// reading that decides nothing leaves in force.
    description_budgets: std::sync::Mutex<kr_protocol::hostinfo::configuration::DescriptionBudgets>,
    /// The limits this host last accepted, with the order they were accepted in. Written by the
    /// acceptance that decides them, under the lock that orders acceptances.
    limits: std::sync::Mutex<crate::config::HeldLimits>,
    /// The sessions whose worker this daemon found recorded when it started. A worker keeps its
    /// endpoint across a restart of the daemon, and a restart need not end the connections it
    /// holds, so each may still hold one that was accepted under a number this run never held; the
    /// rows' words about open connections stay while one of them is open.
    earlier_sessions: std::collections::BTreeSet<SessionId>,
    /// The environment's attention store: one inbox, review state and visits across every session.
    attention: Arc<crate::attention::AttentionModule>,
    /// The serial boundary every contact-skill installation passes through.
    ///
    /// Reading an action's record, writing its dispatch marker, changing the files and recording
    /// the outcome are one sequence, and two callers running it at once could both find no record
    /// and both do the work. One daemon owns an environment, so one lock covers it.
    agent_tools: tokio::sync::Mutex<()>,
    worker_program: PathBuf,
    build_id: BuildId,
    release: String,
    /// Where this host's qualified shell packages are, when it keeps them somewhere of its own.
    shell_packages: Option<PathBuf>,
    /// How a create reads the storage, terminals and processes it needs before anything is spawned.
    ///
    /// Behind a lock only so that a test can stand a scarce reading in for a resource it cannot
    /// make scarce; a create copies it out and holds nothing.
    host_resources: std::sync::Mutex<resources::HostResources>,
    terminal: Arc<dyn crate::supervision::TerminalPresenter>,
    /// What came of each session's local presentation, for a create token asked twice.
    ///
    /// A replayed create must not open a second window, and it must not claim the first one
    /// opened. Bounded by the sessions this host has: an entry goes when its worker is retired.
    presentations: Mutex<std::collections::HashMap<SessionId, Option<ProtocolError>>>,
    started_at_ms: TimestampMs,
    /// The desktop this host has, as last read, and the capability revision that reading is
    /// evidence for.
    desktop: Mutex<DesktopReading>,
    /// Where the desktop is read from: the platform, or a scripted source in a case.
    desktop_source: std::sync::Mutex<Arc<dyn crate::desktop::DesktopSource>>,
    /// The disclosed checks a person asked for: whether a run is in progress, how the latest ended,
    /// and the findings while nothing has ended them.
    checks: std::sync::Mutex<capability_checks::Checks>,
    /// What this host answered to requests for the checks, kept for 30 days.
    capability_answers: crate::capability_answers::Record,
    /// The hold one device's voice start leaves while its outcome may be unknown, which survives a
    /// restart.
    voice_start_holds: Arc<crate::voice_start_holds::Record>,
    /// The sleep assertion this daemon holds, where it holds one, and whether a review of it is
    /// running.
    inhibitor: Mutex<Inhibitor>,
    /// How far the last look at what this host has outstanding got, and what it saw.
    demand_scan: Mutex<DemandScan>,
    /// What this host has measured about itself, which `host.doctor` reports.
    metrics: Arc<kr_protocol::metrics::Recorder>,
    /// Held while a session's closure is being finalised.
    ///
    /// Finding that no closure has been recorded and recording one are two steps. Two callers that
    /// ran them at once would each find none and each write one, and the record a person reads
    /// would be whichever finished last: a worker's own account of how its session ended could be
    /// replaced by this daemon's account of a worker it found gone. The closure watcher and the
    /// reconciliation this daemon does on its own both reach that point for the same session, so
    /// the two steps are one transaction.
    finalising: Mutex<()>,
    /// The closures this daemon has been told of that its registry may not hold yet, by session:
    /// what a close of that session is answered with while the registry is written, or does not
    /// answer, and what a worker's volatile record is held as until its durable one is collected.
    /// Never held across an await.
    known_closures: std::sync::Mutex<BTreeMap<SessionId, close::KnownClosure>>,
    /// Where this host's own tests stop, or fail, the write that records a closure in the
    /// registry. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    registry_write_stall: close::RegistryWriteStall,
    /// Held while the archive removes what the sessions that have ended retained for privacy mode.
    ///
    /// A change to privacy mode removes it before it answers, and the privacy tick removes it on
    /// its own schedule, so two removals can reach the same session together. Each takes the
    /// session's recovery lock without waiting, so the second would find the session held and
    /// leave it owed, and the change would answer that it was. The second waits for the first
    /// and then asks what is still owed. A removal waits for its turn holding the lock and not the
    /// daemon, so the lock is shared and taken by an owner of its own.
    removing_closed: Arc<Mutex<()>>,
    /// The sessions whose crashed worker is being cleaned up, each under a lock of its own.
    ///
    /// A worker's death is noticed by a read, a list, the closure watcher, the barrier and the
    /// daemon's start, and any two can notice it at once. Stopping what the session still owned
    /// and writing its closure happen once: the second to arrive waits and finds the closure.
    crash_flights:
        std::sync::Mutex<std::collections::HashMap<SessionId, Arc<tokio::sync::Mutex<()>>>>,
    /// The sessions of an earlier boot that this daemon's start could not close yet, because
    /// another recovery held them or their stores could not be taken safely.
    ///
    /// Their workers are gone with that boot, so the reason their closure gives is the host's
    /// restart whenever it is written. A session the boot this daemon runs in has made is never
    /// in it.
    left_by_an_earlier_boot: std::sync::Mutex<std::collections::BTreeSet<SessionId>>,
    /// Where each session started and which sessions a restart closed: what a restore needs.
    ///
    /// It is declared before `lock` and owned by the controller alone, and fields drop in the order
    /// they are declared: the list's writer ends, after it has written the newest snapshot, before
    /// the singleton lock is let go. Nothing may share the list or move this field below `lock`.
    pub(crate) restore: crate::restore::Restore,
    /// What the daemon collects of the sessions that have closed, and the task that does it.
    collection: crate::collection::Collection,
    /// This daemon's side of an update of the host: its gate to new sessions, the creates under
    /// way, and whether it has been told to stop.
    handover: host::Handover,
    /// The machine group this environment records for itself, and the lock its steps are taken
    /// under.
    machine: machine_group::Machine,
    /// The environment's singleton lock, held for as long as this daemon runs. Every change to a
    /// record only the daemon that holds it may write takes it as proof.
    lock: SingletonLock,
}

/// The wait for the effect of a paired device's mutation ended before the effect did.
#[derive(Clone, Copy, Debug)]
pub(crate) struct EffectWaitEnded;

impl std::fmt::Debug for Controller {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Controller")
            .field("environment", &self.paths.environment_id())
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

impl Controller {
    /// Returns the generation this daemon speaks for.
    #[must_use]
    pub const fn generation(&self) -> ControllerGeneration {
        self.generation
    }

    /// The environment's grants and invitations.
    #[must_use]
    pub fn devices(&self) -> &Arc<net::devices::DeviceDirectory> {
        &self.devices
    }

    /// The mutations paired devices have sent that have not yet claimed their action's route.
    pub(crate) const fn arrivals(&self) -> &Arc<net::arrivals::Arrivals> {
        &self.arrivals
    }

    /// The environment's grants and invitations.
    pub fn sharing(&self) -> &Arc<crate::sharing::SharingService> {
        &self.sharing
    }

    /// This host's policy as it stands, for a caller that only reads it.
    ///
    /// A copy rather than a guard: every accepted *change* goes through
    /// [`Self::update_policy`], which writes it down, and handing out a mutable guard would be a
    /// way to change the policy without that happening.
    #[must_use]
    pub fn policy(&self) -> crate::grants::HostPolicy {
        self.policy
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// This host's half of the remote authority feed.
    pub fn authority_feed(&self) -> std::sync::MutexGuard<'_, crate::grants::AuthorityFeed> {
        self.feed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Every grant's lifetime on this host.
    pub(crate) const fn lifetimes(&self) -> &Arc<net::lifetimes::GrantLifetimes> {
        &self.lifetimes
    }

    /// The owner confirmations this host asks for, has answered and has spent.
    #[must_use]
    pub const fn owner_authority(&self) -> &Arc<net::owner::OwnerAuthority> {
        &self.owner
    }

    /// The host's clock floor: the one reading of UTC every process of this environment decides
    /// from in this boot.
    #[must_use]
    #[cfg(any(test, feature = "testing"))]
    pub fn utc_floor(&self) -> &Arc<crate::grants::policy::UtcFloor> {
        &self.utc_floor
    }

    /// Returns this daemon's continuous clock, for a caller that has to build an admission.
    #[must_use]
    pub fn continuous_now(&self) -> kr_transport::clock::ContinuousInstant {
        self.clock.now()
    }

    /// The record of the holds that voice starts leave, for a suite that reads or breaks it.
    #[cfg(any(test, feature = "testing"))]
    #[must_use]
    pub fn voice_start_holds(&self) -> &Arc<crate::voice_start_holds::Record> {
        &self.voice_start_holds
    }

    /// The daemon's own continuous clock, for a suite that attaches a broker of its own and has to
    /// give it the clock a start's send limit is read on.
    #[cfg(any(test, feature = "testing"))]
    #[must_use]
    pub fn continuous_clock(&self) -> Arc<dyn ContinuousClock> {
        Arc::clone(&self.clock)
    }

    /// Returns the environment's directories.
    #[must_use]
    pub const fn paths(&self) -> &EnvironmentPaths {
        &self.paths
    }

    /// Replaces the environment this daemon holds for the sessions it starts without one of the
    /// creator's, with what `environment` allows of it.
    ///
    /// For a host's own tests: the tests of one binary share a process, and none of them may
    /// change its environment, so each says what the daemon it started runs in.
    #[cfg(feature = "testing")]
    pub fn set_host_environment(&self, environment: impl IntoIterator<Item = (String, String)>) {
        *self
            .host_environment
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            create::host_context_variables(environment);
    }

    /// Returns the catalogue module, for tests that read what it holds in force.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn catalogue(&self) -> &crate::catalogue::CatalogueModule {
        &self.catalogue
    }

    /// Returns the store this daemon keeps its keys in.
    #[must_use]
    pub const fn secret_store(&self) -> &Arc<dyn kr_crypto::store::SecretStore> {
        &self.secret_store
    }

    /// Returns the environment's transfer service.
    #[must_use]
    pub const fn transfer(&self) -> &Arc<crate::transfer::TransferModule> {
        &self.transfer
    }

    /// Returns the reader of admitted packages, which checks each package once.
    pub(crate) const fn integrations(&self) -> &Arc<crate::catalogue::integrations::Integrations> {
        &self.integrations
    }

    /// Returns the environment's project service.
    #[must_use]
    pub const fn project(&self) -> &Arc<crate::project::ProjectModule> {
        &self.project
    }

    /// Returns what this host last proved about running Git for a paired device.
    #[must_use]
    pub fn qualification(&self) -> Arc<kr_project::service::Qualification> {
        Arc::clone(
            &self
                .qualification
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    /// Holds a later proof in place of the last one.
    pub(crate) fn hold_qualification(&self, proved: Arc<kr_project::service::Qualification>) {
        *self
            .qualification
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = proved;
    }

    /// Stops the next announcement of an authority revision once a worker's acknowledgement is
    /// recorded, before the pages of evidence that follow it are asked for, for this host's own
    /// tests. Returns the end that says the announcement has arrived there, and the end that lets
    /// it go. The stop fires once.
    #[cfg(feature = "testing")]
    pub fn stop_after_an_acknowledgement_for_tests(
        &self,
    ) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        self.after_an_acknowledgement.arm()
    }

    /// Stops the next request for a page of a worker's fence evidence once it holds the worker's
    /// link and has taken the instant its time limit ends at, which is also the check that time is
    /// left for it, before the exchange begins under that limit, for this host's own tests.
    /// Returns the end that says the request has arrived there, and the end that lets it go. The
    /// stop fires once.
    #[cfg(feature = "testing")]
    pub fn stop_before_a_pages_limit_for_tests(
        &self,
    ) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        self.before_a_pages_limit.arm()
    }

    /// Stops the next pass that collects the names workers owe and asks the workers that are
    /// pending at its beginning, before it does either, for this host's own tests. Returns the end
    /// that says the pass has arrived there, and the end that lets it go. The stop fires once.
    #[cfg(feature = "testing")]
    pub fn stop_before_an_evidence_pass_for_tests(
        &self,
    ) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        self.before_an_evidence_pass.arm()
    }

    /// Stops the next barrier once it has advanced the revision and before it tells the workers,
    /// for this host's own tests. Returns the end that says the barrier has arrived there, and the
    /// end that lets it go. The stop fires once.
    #[cfg(feature = "testing")]
    pub fn stop_before_a_barrier_tells_for_tests(
        &self,
    ) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        self.before_a_barrier_tells.arm()
    }

    /// Returns every announcement of an authority revision this daemon has sent to a worker so far,
    /// in the order it sent them, for this host's own tests. One is recorded as the daemon sends
    /// it, before the worker has read it, so a worker that is slow or does not answer cannot change
    /// the order.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn announcements_sent_for_tests(&self) -> Vec<SentAnnouncement> {
        self.announcements_sent
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Returns every ask the daemon's own pass has made of a pending worker so far, in order, with
    /// the time each began, for this host's own tests.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn pending_asks_for_tests(&self) -> Vec<(SessionId, tokio::time::Instant)> {
        self.pending_asks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Holds the asks the daemon's own pass makes of the workers that are pending while `held` is
    /// true, for this host's own tests. The pass asks such a worker with the announcement's own
    /// first exchange, so an ask it makes while a test reads the record of the announcements, or
    /// counts what a worker refused, is taken for the announcement's. What the pass does besides
    /// asking (the names it collects, the workers it reconciles, the fence it settles) goes on.
    #[cfg(feature = "testing")]
    pub fn hold_the_pass_asks_for_tests(&self, held: bool) {
        self.pass_asks_held
            .store(held, std::sync::atomic::Ordering::SeqCst);
    }

    /// How many times the retry of a record of this daemon's own has ended its look at the end of
    /// the worker of `session_id` with nothing recorded, for this host's own tests.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn retries_that_recorded_nothing_for_tests(&self, session_id: SessionId) -> usize {
        self.retries_that_recorded_nothing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|ended| **ended == session_id)
            .count()
    }

    /// How many times this daemon has asked whether the worker of `session_id` has ended, for this
    /// host's own tests.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn reconciliations_for_tests(&self, session_id: SessionId) -> usize {
        self.reconciliations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|asked| **asked == session_id)
            .count()
    }

    /// How many challenges this daemon's recoveries have presented to workers so far, for this
    /// host's own tests.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn challenges_presented_for_tests(&self) -> usize {
        self.challenges_presented
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Whether a presentation this daemon made to the worker of `session_id` has not been decided
    /// yet, for this host's own tests.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn presentation_in_flight_for_tests(&self, session_id: SessionId) -> bool {
        self.presentation_in_flight(session_id)
    }

    /// Whether the daemon has stopped renewing the lease of the worker of `session_id`, which is
    /// what losing the control path to it does, for this host's own tests. It is so from the loss
    /// until the worker acknowledges the revision in force over a path of the daemon's.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn renewal_stopped_for_tests(&self, session_id: SessionId) -> bool {
        self.leases.is_fenced(session_id)
    }

    /// The barrier of the revision in force as the daemon holds it now, for this host's own tests.
    ///
    /// # Errors
    ///
    /// Returns an error when the registry cannot be read.
    #[cfg(feature = "testing")]
    pub async fn barrier_as_it_stands_for_tests(
        &self,
    ) -> Result<kr_protocol::action::RevocationBarrier> {
        let revision = self.registry.lock().await.authority_revision()?;
        self.barrier_as_it_stands(revision).await
    }

    /// Makes the registry refuse to write that a worker acknowledged a revision, or stops doing so,
    /// for this host's own tests: the barrier takes an acknowledgement before its row is written.
    ///
    /// # Errors
    ///
    /// Returns an error when the registry cannot be written.
    #[cfg(feature = "testing")]
    pub async fn refuse_acknowledged_rows_for_tests(&self, refusing: bool) -> Result<()> {
        self.registry
            .lock()
            .await
            .refuse_acknowledged_rows_for_tests(refusing)
    }

    /// The revision whose fence this host still owes, if it owes one, for this host's own tests.
    ///
    /// # Errors
    ///
    /// Returns an error when the registry cannot be read.
    #[cfg(feature = "testing")]
    pub async fn fence_owed_for_tests(
        &self,
    ) -> Result<Option<kr_protocol::ids::AuthorityRevision>> {
        self.registry.lock().await.fence_owed()
    }

    /// Takes a worker out of the directory without ending its session, as a start that could not
    /// verify it leaves one, for this host's own tests.
    #[cfg(feature = "testing")]
    pub async fn forget_worker_for_tests(&self, session_id: SessionId) {
        self.directory.lock().await.remove(session_id);
    }

    /// Lists a worker for `session_id` in the directory, standing for a worker that the shipped
    /// path reached, for this host's own tests that share a session no worker runs behind. A
    /// session whose worker the directory already holds keeps it, and the answer says whether this
    /// call listed one. Nothing runs behind the listed worker: a share that names no approval and
    /// no question asks it nothing, and a revision that it must acknowledge waits for it.
    #[cfg(feature = "testing")]
    pub async fn list_worker_for_tests(&self, session_id: SessionId) -> bool {
        use kr_protocol::ids::SessionEpoch;
        use kr_protocol::session::DisplayNumber;

        let mut directory = self.directory.lock().await;
        if directory.get(session_id).is_some() {
            return false;
        }
        let display_number = DisplayNumber::new(1);
        let identity = kr_ipc::verify::WorkerIdentity::generate(
            session_id,
            SessionEpoch::V1,
            kr_ipc::identity::boot_identity().expect("a boot identity"),
            kr_ipc::identity::process_start_identity(std::process::id())
                .expect("this process's start identity"),
            kr_protocol::hello::PROTOCOL_VERSION,
        )
        .expect("a worker identity");
        let endpoint = self
            .paths
            .worker_endpoint(display_number)
            .expect("a worker endpoint");
        directory.insert(
            crate::directory::KnownWorker {
                level: kr_protocol::retained::Level::this(),
                release: None,
                gateway_peer_check: None,
                descriptor: kr_protocol::worker::WorkerDescriptor {
                    session_id,
                    session_epoch: SessionEpoch::V1,
                    environment_id: self.paths.environment_id(),
                    display_number,
                    boot_identity: identity.boot_identity().clone(),
                    process_start_identity: identity.process_start_identity().clone(),
                    protocol_version: kr_protocol::hello::PROTOCOL_VERSION,
                    endpoint: endpoint.as_text(),
                    worker_public_key: *identity.public_key(),
                    worker_profile: kr_protocol::identity::WorkerProfile::HeadlessUser,
                    published_at_ms: kr_ipc::now_ms(),
                },
                endpoint,
            },
            None,
        );
        true
    }

    /// Closes the worker's one connection and leaves its slot empty, as an exchange that failed
    /// leaves it, so that the next ask opens a link, for this host's own tests.
    #[cfg(feature = "testing")]
    pub async fn forget_the_worker_link_for_tests(&self, session_id: SessionId) {
        let slot = self.connections.lock().await.get(&session_id).cloned();
        if let Some(slot) = slot {
            slot.lock().await.take();
        }
    }

    /// Closes the daemon's read link to the worker and leaves its slot empty, so that the next read
    /// opens one, for this host's own tests.
    #[cfg(feature = "testing")]
    pub async fn forget_the_read_link_for_tests(&self, session_id: SessionId) {
        let slot = self
            .read_links
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&session_id)
            .cloned();
        if let Some(slot) = slot {
            slot.lock().await.take();
        }
    }

    /// Takes the worker's one connection and keeps it until the returned value is dropped, so that
    /// whatever else asks the worker waits for it, for this host's own tests.
    ///
    /// # Errors
    ///
    /// Returns an error when the worker cannot be reached.
    #[cfg(feature = "testing")]
    pub async fn hold_a_worker_link_for_tests(
        &self,
        session_id: SessionId,
    ) -> Result<HeldWorkerLink> {
        self.worker_client_of(session_id)
            .await
            .map(|link| HeldWorkerLink { _link: link })
    }

    /// Waits until the task that read back what the workers an earlier run recorded still hold
    /// has ended, for this host's own tests.
    #[cfg(feature = "testing")]
    pub async fn what_workers_hold_is_read_back_for_tests(&self) {
        let task = self
            .read_back
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(task) = task {
            let _ = task.await;
        }
    }

    /// Records an announcement of an authority revision as this daemon sends it, for this host's
    /// own tests.
    #[cfg(feature = "testing")]
    pub(crate) fn record_announcement(
        &self,
        session_id: SessionId,
        notice: &kr_protocol::worker::AuthorityRevisionNotice,
    ) {
        self.announcements_sent
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(SentAnnouncement {
                session_id,
                revision: notice.revision.get(),
                reach: notice.reach.clone(),
                evidence_from: notice.evidence_from,
            });
    }

    /// Lets one announcement collect at most `pages` pages of one worker's fence evidence, for this
    /// host's own tests, so that a fence of a few pages is enough to reach the bound.
    #[cfg(feature = "testing")]
    pub fn limit_evidence_pages_for_tests(&self, pages: usize) {
        self.evidence_pages_limit
            .store(pages, std::sync::atomic::Ordering::SeqCst);
    }

    /// Returns the workers that still owe names of a revocation, for this host's own tests: the
    /// ones the daemon goes on asking for them, apart from any announcement.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn names_owed_for_tests(&self) -> Vec<SessionId> {
        self.leases.owing_names()
    }

    /// Replaces what this host holds of its qualification, for a test of the door on a host that
    /// does not qualify.
    #[cfg(feature = "testing")]
    pub fn hold_qualification_for_tests(&self, proved: kr_project::service::Qualification) {
        self.hold_qualification(Arc::new(proved));
    }

    /// Returns the environment's change-set service.
    #[must_use]
    pub const fn changesets(&self) -> &Arc<crate::changeset::ChangeSetModule> {
        &self.changesets
    }

    /// Returns the environment's notification delivery service.
    #[must_use]
    pub fn delivery(&self) -> &Arc<crate::push::DeliveryModule> {
        &self.delivery
    }

    /// Waits for the effect of a paired device's mutation, which runs on a task that outlives the
    /// connection, and returns what it settled as, or says the wait ended first: the caller is then
    /// told the outcome is unknown and the effect goes on.
    ///
    /// The wait is [`net::dispatch::EFFECT_WAIT`], or the one a suite gave this daemon, which only a
    /// build with the `testing` feature has.
    pub(crate) async fn within_effect_wait<F: Future>(
        &self,
        effect: F,
    ) -> std::result::Result<F::Output, EffectWaitEnded> {
        #[cfg(feature = "testing")]
        if let Some(wait) = &self.effect_wait {
            let settled = wait.within(effect).await;
            if settled.is_none() {
                wait.note_told();
            }
            return settled.ok_or(EffectWaitEnded);
        }
        tokio::time::timeout(net::dispatch::EFFECT_WAIT, effect)
            .await
            .map_err(|_| EffectWaitEnded)
    }

    /// Returns the loop that drives delivery, and the credentials it delivers under.
    #[must_use]
    pub fn delivery_runtime(&self) -> &Arc<crate::push::runtime::DeliveryRuntime> {
        &self.delivery_runtime
    }

    /// Attaches the transport every delivery exchange goes through.
    ///
    /// The composition root's decision, made once at startup: the daemon attaches the managed
    /// transport, and a test attaches a recorder. Until one is attached the daemon delivers
    /// nothing and claims nothing. Returns false when one was already attached.
    pub fn attach_delivery_transport(
        &self,
        transports: Arc<dyn crate::push::transport::DeliveryTransports>,
    ) -> bool {
        self.delivery_runtime.attach_transport(transports)
    }

    /// Attaches the managed transport every delivery exchange goes through, by the route this
    /// daemon started with: the proxy its configuration document selected, directly when it
    /// selected none, and not at all when the document could not be used. What the shipped daemon
    /// does at startup, so a test runs the same line.
    ///
    /// # Errors
    ///
    /// Returns [`crate::ControllerError::InvalidArgument`] when the proxy address cannot be used.
    pub fn attach_managed_delivery(&self) -> crate::Result<bool> {
        Ok(self.attach_delivery_transport(Arc::new(
            crate::push::transport::ManagedTransports::new(self.started_outbound()?),
        )))
    }

    /// The environment's automation service.
    #[must_use]
    pub const fn automation(&self) -> &Arc<crate::automation::AutomationModule> {
        &self.automation
    }

    /// Returns the environment's attention store.
    #[must_use]
    pub const fn attention(&self) -> &Arc<crate::attention::AttentionModule> {
        &self.attention
    }

    /// Returns what the daemon collects of the sessions that have closed.
    pub(crate) const fn collection(&self) -> &crate::collection::Collection {
        &self.collection
    }

    /// Returns the registry, for a module that needs to read the environment's own records.
    pub(crate) const fn registry_handle(&self) -> &Mutex<Registry> {
        &self.registry
    }

    /// Returns the environment's backup service.
    ///
    /// The daemon owns it so that one process accounts for what this environment has produced:
    /// two writers of one `backup.sqlite` would be two accounts of the same archive.
    #[must_use]
    pub fn backup(&self) -> &Arc<crate::backup::BackupService> {
        &self.backup
    }

    /// What carries the backup outbox to the managed storage service, when this host selects one.
    #[must_use]
    pub const fn backup_runtime(&self) -> Option<&crate::backup::runtime::BackupRuntime> {
        self.backup_runtime.as_ref()
    }

    /// The carrier of this host's authority feed, when its configuration document names one.
    #[must_use]
    pub const fn feed_runtime(&self) -> Option<&crate::authority_feed::FeedRuntime> {
        self.feed_runtime.as_ref()
    }

    /// What keeps a relay lease for each paired device, when this host's configuration document
    /// selects a relay lease service.
    #[must_use]
    pub const fn relay_keeper(&self) -> Option<&crate::relay_leases::RelayKeeper> {
        self.relay_keeper.as_ref()
    }

    /// What lists this computer in the account the host signs in at, when the host can sign in.
    #[must_use]
    pub const fn machine_keeper(&self) -> Option<&crate::machine_listing::Keeper> {
        self.machine_keeper.as_ref()
    }

    /// What reads this host's own mailbox, when its configuration document selects an authority
    /// feed, whose service holds that mailbox.
    #[must_use]
    #[cfg(any(test, feature = "testing"))]
    pub const fn mailbox_reader(&self) -> Option<&crate::mailbox_reader::MailboxReader> {
        self.mailbox_reader.as_ref()
    }

    /// What reads the signed release matrix, when this host's `relay.origin` is the managed service.
    #[must_use]
    #[cfg(any(test, feature = "testing"))]
    pub const fn release_matrix(&self) -> Option<&crate::release_matrix::ReleaseMatrixRuntime> {
        self.release_matrix.as_ref()
    }
}

/// This machine's wall clock, in UTC milliseconds.
///
/// The voice service's deadlines are wall-clock figures, because a paired device and a managed
/// service both read them and neither can read this host's anchored clock.
fn wall_clock_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        })
}

fn parse<T: kr_protocol::wire::WireMessage>(params: &ParamsValue) -> Result<T> {
    params
        .to_typed()
        .map_err(|error| ControllerError::InvalidArgument(error.to_string()))
}

fn encode<T: serde::Serialize>(value: &T) -> Result<ParamsValue> {
    ParamsValue::from_typed(value)
        .map_err(|error| ControllerError::InvalidArgument(error.to_string()))
}

pub(crate) fn respond(request_id: RequestId, outcome: Result<ParamsValue>) -> ControlFrame {
    match outcome {
        Ok(value) => ControlFrame::Response(Response {
            request_id,
            outcome: Outcome::Ok(value),
        }),
        Err(error) => ControlFrame::Response(Response {
            request_id,
            outcome: Outcome::Error(error.to_protocol_error()),
        }),
    }
}

pub(crate) fn error_reply(
    request_id: RequestId,
    code: ErrorCode,
    message: impl Into<String>,
) -> ControlFrame {
    ControlFrame::Response(Response {
        request_id,
        outcome: Outcome::Error(ProtocolError::new(code, message)),
    })
}

#[cfg(test)]
mod tests;

/// A step that a test holds on its thread, in a runtime that has no other thread to run on: the
/// runtime's timers go on firing.
#[cfg(test)]
mod a_step_held_on_a_thread;

/// A create the host refuses before it launches anything.
///
/// The windows these cover cannot be reached from outside the daemon: a create passes the
/// admission check, writes its reservation, prepares what the launch needs and only then waits.
/// What holds it there is the map it records its pending launch report in, which is taken between
/// the reservation and the transition to `spawned` and nowhere else during a create, and the
/// connection table, which the transition itself reads. What each of them has to leave behind is
/// the same: no process, and a reservation that has stopped occupying the environment.
#[cfg(test)]
mod a_create_that_launches_nothing;

/// A close to a worker that stops answering.
///
/// The daemon holds one connection per worker, and a close is the operation most likely to meet a
/// worker that has stopped answering: it is asking that worker to stop. What this covers is the
/// connection afterwards: that the caller is told, that the link is not put back in the shared
/// slot part way through an exchange, and that the next caller is not waiting behind the first.
#[cfg(test)]
mod a_close_a_worker_never_answers;

/// A close to a worker that answers it with an outcome it cannot establish.
///
/// The worker's own answer is passed on as it is: it is not a refusal of the request, and the
/// caller has to be told it in order to name the action and read it back.
#[cfg(test)]
mod a_close_a_worker_cannot_establish;

#[cfg(test)]
mod a_closed_session_read_held_while_privacy_mode_is_enabled;

#[cfg(test)]
mod a_description_read_held_while_privacy_mode_is_enabled;

#[cfg(test)]
mod a_read_that_meets_a_worker_on_its_way_out;

#[cfg(test)]
mod a_floor_owed_its_record;

/// What `host.info` names of the program the host starts as a worker.
#[cfg(test)]
mod a_host_that_names_its_worker;

#[cfg(test)]
mod a_feed_request_written_down_before_it_takes_effect;

#[cfg(test)]
mod a_completed_request_carried_out_again;

#[cfg(test)]
mod a_connection_that_ends_behind_a_withdrawal;

#[cfg(test)]
mod a_refusal_the_feed_raises_after_admission;

#[cfg(test)]
mod a_policy_commit_and_an_owner_answer;

#[cfg(test)]
mod a_feed_request_beside_a_row_that_cannot_be_read;

#[cfg(test)]
mod a_revocation_beside_a_row_that_cannot_be_read;

#[cfg(test)]
mod a_repair_of_grants_rows_before_a_start;

#[cfg(test)]
mod a_revocation_without_an_admission_that_meets_a_registration;

#[cfg(test)]
mod one_fence_for_one_debt;

#[cfg(test)]
mod one_barrier_for_every_restriction;

#[cfg(test)]
mod the_debt_pass;

/// A privacy change and a rename whose admission lapses while they wait for what they write to, and
/// the tick that takes a session for ended only when the registry shows its launch is over.
#[cfg(test)]
mod a_change_that_waits_for_its_store;

/// What the local door asks again where a retained answer goes back and where a mutation lands.
#[cfg(test)]
mod the_fence_at_every_effect;

/// What a request's footing reads of a barrier, a fence and a registration without taking a lock.
#[cfg(test)]
mod a_footing_over_a_barrier;

/// What the local writer asks after its last wait, and what it writes in place of a frame that the
/// question stops.
#[cfg(test)]
mod a_frame_is_asked_where_it_lands;

/// The search path a `kr` command reports to the daemon on its local socket, and the list of agent
/// programs that the daemon finds on it.
#[cfg(test)]
mod search_path_reported_on_the_local_socket;

/// The walks over the method table that hold the local door's routes.
#[cfg(test)]
mod every_local_write_has_one_route;

/// The reply a local caller reads for a mutation is the reply the door made.
#[cfg(test)]
mod every_mutation_reply_is_the_reply_that_was_checked;

/// What the local door tells of a write whose own effect has run, once the route has answered.
#[cfg(test)]
mod the_end_of_a_write_is_told_under_its_authority;

/// What the local door tells of a close once the route has answered and a fence is owed or a
/// barrier has restamped the registration.
#[cfg(test)]
mod a_close_that_meets_a_fence_after_the_route_answers;

/// The closure record the daemon writes when it has no worker's own, held to the budget of a
/// worker's, and what the session's registration as a writer does with a record that counts what
/// it does not list.
#[cfg(test)]
mod a_closure_the_daemon_writes_beyond_its_budget;

/// What the local door tells of a copy when a barrier restamps the registration after the
/// route's own check.
#[cfg(test)]
mod a_copy_meets_a_restamp;

/// A local connection whose peer stops reading.
#[cfg(test)]
mod a_peer_that_stops_reading;

/// A local connection whose serving loop is ended while the daemon is still held.
#[cfg(test)]
mod a_connection_cut_off_with_its_loop;

/// What a local caller is told when the local owner's lease ends before its mutation's answer is
/// written.
#[cfg(test)]
mod a_result_the_lease_ended_over;

/// This daemon's link to a worker, given up whenever what it carried did not end whole.
#[cfg(test)]
mod a_link_that_is_not_given_back;

/// A read the host admitted for a caller, passed to a worker over this daemon's read link.
#[cfg(test)]
mod a_forwarded_read_over_the_read_link;

/// A telling's wait for the registry between two notices, which ends before the limits around it.
#[cfg(test)]
mod a_telling_whose_wait_ends_before_its_limits;

/// A dispatch lease that runs out while its action waits at a real worker.
#[cfg(test)]
mod a_lease_that_runs_out_at_a_worker;

/// The voice coordinator's reads of a grant, decided on this host's clock floor.
#[cfg(test)]
mod a_voice_grant_on_the_floor;

/// A session closed by voice, and what keeps that close from outliving the authority it was
/// admitted under.
#[cfg(test)]
mod a_voice_close;

/// A prompt composed and sent by voice, and what keeps it from outliving the authority it was
/// admitted under.
#[cfg(test)]
mod a_voice_prompt;

/// A delegation this host has already answered, asked for again.
#[cfg(test)]
mod a_delegation_that_is_asked_again;

/// A voice start whose hold stands until its claim is settled and its deferred call is resolved.
#[cfg(test)]
mod a_voice_start_that_ends_late;

/// A transfer of control whose attempt ended before its answer was recorded.
#[cfg(test)]
mod a_transfer_left_unanswered;

/// A transfer of control asked of a host whose route to its services is closed.
#[cfg(test)]
mod a_transfer_on_a_closed_route;

/// The voice service of a host whose route to its services is closed.
#[cfg(test)]
mod a_voice_on_a_closed_route;

/// What an answer that another copy of an action recorded goes back under, where each service
/// looks for it after the door's own look.
#[cfg(test)]
mod a_recorded_answer_another_copy_wrote;

/// What a claim another copy made for another request goes back under, where each service claims
/// its action after the door's own look.
#[cfg(test)]
mod a_claim_another_copy_made;

/// What a receipt is given back under once the window that admitted its action has passed.
#[cfg(test)]
mod a_receipt_after_its_window;

/// What a refusal that names another attempt's record goes back under, where a service reads that
/// record after a wait: a claim, a lookup, a store.
#[cfg(test)]
mod a_refusal_that_names_a_record;

/// A transfer of control from a device that holds a grant the given-up grant was delegated from.
#[cfg(test)]
mod a_transfer_whose_giver_keeps_control;

/// The answer to a revocation made by a paired device.
#[cfg(test)]
mod a_revocation_answered_to_a_device;

/// What a repeat of an authority change is told when the record of its first attempt cannot be read.
#[cfg(test)]
mod a_repeat_whose_record_cannot_be_read;

/// A transfer of control to a device that was revoked after the transfer was planned.
#[cfg(test)]
mod a_transfer_to_a_device_revoked_since;

/// A share whose recipient's pairing ran out between the check made before the write and the write.
#[cfg(test)]
mod a_share_whose_recipient_ran_out_since;

/// A share of a session whose worker this daemon has not reached.
#[cfg(test)]
mod a_share_for_a_worker_the_host_has_not_reached;

/// A withdrawal of the invitations over a closed session that meets an end a request found and has
/// not written down yet.
#[cfg(test)]
mod a_withdrawal_that_meets_an_end_not_yet_written;

/// An action an earlier build claimed in the grant store alone, as the route check finds it.
#[cfg(test)]
mod a_voice_receipt_from_an_earlier_build;

/// What the daemon collects of the sessions that have closed, begun by the daemon itself.
#[cfg(test)]
mod a_collection_started_with_the_daemon;

/// The copies that authorised viewers may hold, listed among what has left the host.
#[cfg(test)]
mod a_copy_a_viewer_may_hold;

/// A worker the kernel confirms has ended, whose published endpoint cannot be removed.
#[cfg(all(test, unix))]
mod a_crash_whose_endpoint_cannot_be_removed;

/// A migration and a recovery of one session's journal, which its recovery lock keeps apart.
#[cfg(test)]
mod a_closure_watched_past_its_first_minute;
#[cfg(test)]
mod a_migration_and_a_recovery_of_one_session;

/// A closed session whose journal is of an earlier schema and whose migration fails.
#[cfg(all(test, unix))]
mod a_migration_that_fails;

/// A closed session whose worker has not yet exited.
#[cfg(test)]
mod a_worker_that_is_on_its_way_out;

/// The sessions a daemon finds recorded in an earlier boot, when another recovery holds one.
#[cfg(test)]
mod a_previous_boot_left_to_a_held_recovery;

/// The host's table of the products it pastes a file's path for.
#[cfg(test)]
mod a_paste_for_a_product_the_host_has_not_measured;

/// A worker's paste of a file's path asked of a real daemon over its rendezvous endpoint: a claim
/// from a worker of another release, and a report settled under privacy mode.
#[cfg(test)]
mod a_paste_through_the_rendezvous;

/// The transfer service's de-duplication records, forgotten on a clock this host can prove.
#[cfg(test)]
mod a_sweep_on_a_clock_in_doubt;

/// Every collection that lets go of a record by the wall clock, on the one host time contract.
#[cfg(test)]
mod one_clock_for_every_collection;

/// The owner's route to establish the host's clock, through the local door of a daemon with no
/// network.
#[cfg(test)]
mod an_owner_establishes_the_clock;

#[cfg(all(test, feature = "testing"))]
mod plugin_setup;

/// The establishment of the host's clock, asked again where it commits.
#[cfg(test)]
mod the_clock_effect_at_its_commit;

/// A request for the owner's confirmation of a change of exclusive management, asked again.
#[cfg(test)]
mod a_repeat_of_an_exclusive_management_request;

/// Where an owner's request for a confirmation lands: the last wait, the bound, the question.
#[cfg(test)]
mod an_owners_request_is_recorded_where_it_lands;

/// Where an owner's answer to a confirmation lands: the signer's standing, the bound, the question.
#[cfg(test)]
mod an_owners_answer_is_recorded_where_it_lands;

/// Where the owner's list of outstanding confirmations lands: the two prepared lists, the bound,
/// the question.
#[cfg(test)]
mod a_pending_list_is_written_where_it_lands;

/// A closure whose recording is dropped while it waits for the locks after the record.
#[cfg(test)]
mod a_closure_that_is_cancelled;

/// A session whose closure is recorded: not bound, not adopted, not pending in a revocation.
#[cfg(test)]
mod a_session_that_closed_is_not_bound_again;

/// A session whose closure is recorded before a daemon starts, or while it does: not restored, not
/// read by what a start sets going.
#[cfg(test)]
mod a_session_that_closed_before_a_start;

/// A request for a worker that a closure overtakes: a remote connection's link, and a close.
#[cfg(test)]
mod a_request_that_a_closure_overtakes;

/// A closed session's descriptor that its closure's tidying did not remove, found by the next start.
#[cfg(test)]
mod a_descriptor_beside_a_closure;

/// A recovery's publication that outlives the request that began it, and the look that follows.
#[cfg(test)]
mod a_publication_that_outlives_its_request;

/// What a link to a worker of the retained level carries for the attention sources.
#[cfg(test)]
mod a_link_to_a_worker_of_the_retained_level;

/// What this daemon tells a session worker about its host's local owner, and when.
#[cfg(test)]
mod a_worker_the_host_tells;
#[cfg(test)]
mod limits_counted;

/// A link this daemon opened that a worker says a later connection has displaced.
#[cfg(test)]
mod a_link_a_later_connection_displaced;

/// A create whose session closed after its worker reported itself.
#[cfg(test)]
mod a_create_whose_session_closed;

/// A worker that reports itself with no create waiting for it.
#[cfg(test)]
mod a_worker_that_reports_after_its_create_gave_up;

/// The sweep of the shells' folders, where the daemon hands the list what it reads by.
#[cfg(all(test, unix))]
mod a_sweep_that_reads_the_shells_folders;

/// Privacy mode where the restore list and the account listing meet.
#[cfg(all(test, unix))]
mod a_privacy_mode_that_meets_the_account_listing;

/// A session that closed, described from the journal its worker left.
#[cfg(test)]
mod a_closed_session_read_back;

/// A descriptor write that the task waiting for it stops waiting for.
#[cfg(test)]
mod a_write_that_outlives_its_daemon;

/// The passes the daemon runs on its own, which keep nothing of it while they wait.
#[cfg(test)]
mod a_pass_that_waits_for_its_turn;

/// A daemon making way for an update: its gate to new sessions, the creates it waits for, and
/// the stop, through its own door.
#[cfg(test)]
mod making_way_for_an_update;

/// A daemon stopped by a request on its local socket: its gate, the creates it waits for, the
/// answer it writes and the stop that follows it, through its own door.
#[cfg(test)]
mod stopped_on_the_local_socket;

/// The local read door decides each read's ingress and version through the registry, as the write
/// door does.
#[cfg(test)]
mod the_read_door_follows_the_registry;
