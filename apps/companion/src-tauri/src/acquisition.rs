//! The watcher: how this computer keeps asking a host it owns for the host's backup checkpoint
//! until the pairing holds one.
//!
//! The schedule ([`Schedule`]) says when a pairing is due. A due pairing gets a turn ([`Turn`]),
//! and a host has one turn at a time, whichever of its pairings holds it, so at most one attempt
//! is in flight to a host. The attempt ([`attempt`]) is one task over three steps ([`Steps`]): look
//! at the local file, ask the host on a connection of its own, and settle what it answered. What
//! the task ended with says when the pairing is due again.
//!
//! * A caller starts a turn with [`Schedule::start`] and gives it to [`attempt`], which it runs in
//!   a task of its own. That is the whole surface: a caller cannot record an end for a turn, start
//!   a blocking step of the attempt's, or give the attempt another bound than the schedule's
//!   [`Rates::attempt_within`]. A turn that is dropped without an attempt ends as a failure at the
//!   instant it started.
//! * A turn is held until the last holder of its handle drops. Every blocking step runs through
//!   the turn, whose closure carries a handle, so a task that is aborted, timed out or dropped
//!   while a blocking step runs leaves the host's turn held until that step ends. A turn that was
//!   never finished ends as a failure at the instant it started: a task that dies leaves a delay,
//!   and the drop reads no clock. A blocking step that panics, or that the runtime ends, while its
//!   task lives leaves the turn unfinished in the same way: its failure is counted from the start
//!   and not from the return.
//! * The schedule's lock is never held across an await. A visit that finds nothing due costs one
//!   lock and one map lookup, and the file is read only inside a task.
//! * The turn is the host's and the entry is the pairing's. The host is told by its device
//!   identity alone, as `hosts.json` and the page's contact state tell it, so two pairings of one
//!   host share a turn and keep their own due times.
//! * Call [`Schedule::prune`] only with a list of hosts that was read: a failed read says nothing
//!   about the pairings, and an empty list drops every entry. It removes entries and nothing
//!   else.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use kr_client::pairing::checkpoint::{
    Acquisition, Answer, Outcome, PairingId, ReadCause, Settled, SnapshotCause, Unsettled,
};
use kr_protocol::ids::DeviceId;
use tokio::task::JoinError;
use tokio::time::timeout;

/// The most times a failure count doubles [`Rates::owed_every`]. The exponent stops here, so no
/// count of failures overflows; the longest delay is reached long before.
const MOST_DOUBLINGS: u32 = 16;

/// How often the watcher visits, asks and looks. The application passes [`Rates::PRODUCT`]; a suite
/// passes shorter ones.
#[derive(Clone, Copy, Debug)]
pub struct Rates {
    /// The pause between two cycles of visits to the owned hosts.
    pub visit_every: Duration,
    /// The first delay after a failure. Each further failure doubles it.
    pub owed_every: Duration,
    /// The longest delay after failures.
    pub owed_backoff_max: Duration,
    /// How long a host that published nothing waits before it is asked again.
    pub empty_every: Duration,
    /// How long a pairing that holds a checkpoint waits before the file is looked at again.
    pub recheck_every: Duration,
    /// How long the dial and the read of one attempt may take together.
    pub attempt_within: Duration,
}

impl Rates {
    /// The rates the application runs with.
    pub const PRODUCT: Self = Self {
        visit_every: Duration::from_secs(2),
        owed_every: Duration::from_secs(60),
        owed_backoff_max: Duration::from_secs(10 * 60),
        empty_every: Duration::from_secs(15 * 60),
        recheck_every: Duration::from_secs(15 * 60),
        attempt_within: Duration::from_secs(10),
    };
}

/// When a pairing is asked or looked at again after an attempt that settled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Again {
    /// After [`Rates::recheck_every`]: the pairing holds a checkpoint, or has nothing to ask for.
    Recheck,
    /// After [`Rates::empty_every`]: the host said it had published nothing.
    Empty,
}

/// What an attempt ended with, which says when its pairing is due again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ended {
    /// The attempt settled, or found nothing to ask.
    Settled(Again),
    /// The attempt gave no settled answer. The delay doubles with each failure in a row.
    Failed,
    /// The pairing is no longer the host's current pairing: its entry goes, and nothing is counted
    /// for the pairing that replaced it.
    Superseded,
}

/// One pairing's schedule.
struct Next {
    /// When the pairing is due.
    due: Instant,
    /// The failures in a row since the pairing last settled.
    failures: u32,
    /// How many marks had been given out ([`Schedule::mark`]) when the entry was made. A mark that
    /// is given out later is greater than this.
    made: u64,
}

/// What the schedule holds.
#[derive(Default)]
struct State {
    /// The schedule of each pairing. `prune` drops entries.
    entries: BTreeMap<PairingId, Next>,
    /// The number of the turn that holds each host. `prune` never touches it.
    marks: BTreeMap<DeviceId, u64>,
    /// The turns started, which numbers them.
    turns: u64,
    /// The marks given out ([`Schedule::mark`]), which numbers them. It only goes up.
    taken: u64,
}

/// When each pairing is due, and which host has a turn running. A handle is cheap to clone, and
/// every clone is the same schedule.
#[derive(Clone)]
pub struct Schedule {
    rates: Rates,
    state: Arc<Mutex<State>>,
}

/// A mutex's value, also after a holder panicked: the schedule's state is whole between its
/// statements.
fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Schedule {
    /// A schedule that has seen no pairing.
    #[must_use]
    pub fn new(rates: Rates) -> Self {
        Self {
            rates,
            state: Arc::default(),
        }
    }

    /// A turn for `id` when its host has no turn and `id` is due at `now`.
    ///
    /// A pairing the schedule has not seen is due at once. While any pairing of the host holds a
    /// turn this returns `None` and makes no entry. The turn ends as the attempt that it is given
    /// to ends, or as a failure at `now` if it is dropped unfinished.
    #[must_use]
    pub fn start(&self, id: PairingId, now: Instant) -> Option<Turn> {
        let number = {
            let mut state = self.lock();
            // The host's turn is checked first, so a refused start makes no entry.
            if state.marks.contains_key(&id.host_device_id) {
                return None;
            }
            let made = state.taken;
            let next = state.entries.entry(id).or_insert(Next {
                due: now,
                failures: 0,
                made,
            });
            if next.due > now {
                return None;
            }
            state.turns += 1;
            let number = state.turns;
            state.marks.insert(id.host_device_id, number);
            number
        };
        Some(Turn(Arc::new(Held {
            schedule: self.clone(),
            id,
            number,
            started: now,
            end: Mutex::new(None),
        })))
    }

    /// A mark for a list of pairings that is about to be read. An entry that [`Self::start`] makes
    /// after this call is made after the mark, and [`Self::prune`] given this mark leaves it alone.
    #[must_use]
    pub fn mark(&self) -> u64 {
        let mut state = self.lock();
        state.taken += 1;
        state.taken
    }

    /// Drops the entries of the pairings that `current` no longer holds, except an entry that was
    /// made after `mark`: `current` was read after the mark, and a list that was read before an
    /// entry was made cannot say whether its pairing is still held. It never touches a host's turn.
    pub fn prune(&self, current: &BTreeSet<PairingId>, mark: u64) {
        self.lock()
            .entries
            .retain(|id, next| current.contains(id) || next.made >= mark);
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        locked(&self.state)
    }

    /// Ends the turn numbered `number` of `id`'s host, and applies `ended` at `at` to the pairing's
    /// entry if it still has one. Only the start of a turn makes an entry, and a host's turn is
    /// held until this runs, so the entry found under `id` is the one that this turn's start made
    /// or found: no other turn can have replaced it.
    fn end(&self, id: PairingId, number: u64, ended: Ended, at: Instant) {
        let mut state = self.lock();
        if state.marks.get(&id.host_device_id) != Some(&number) {
            return;
        }
        state.marks.remove(&id.host_device_id);
        match ended {
            Ended::Superseded => {
                state.entries.remove(&id);
            }
            Ended::Settled(again) => {
                if let Some(next) = state.entries.get_mut(&id) {
                    next.failures = 0;
                    next.due = at
                        + match again {
                            Again::Recheck => self.rates.recheck_every,
                            Again::Empty => self.rates.empty_every,
                        };
                }
            }
            Ended::Failed => {
                if let Some(next) = state.entries.get_mut(&id) {
                    next.failures = next.failures.saturating_add(1);
                    next.due = at + self.back_off(next.failures);
                }
            }
        }
    }

    /// The delay after `failures` failures in a row: [`Rates::owed_every`] doubled for each failure
    /// after the first, and never more than [`Rates::owed_backoff_max`].
    fn back_off(&self, failures: u32) -> Duration {
        let doublings = failures.saturating_sub(1).min(MOST_DOUBLINGS);
        self.rates
            .owed_every
            .checked_mul(1 << doublings)
            .map_or(self.rates.owed_backoff_max, |delay| {
                delay.min(self.rates.owed_backoff_max)
            })
    }
}

/// What a turn holds on to.
struct Held {
    schedule: Schedule,
    id: PairingId,
    /// The turn's number, which is also the host's mark.
    number: u64,
    /// The instant the turn started, at which a turn that was never finished ends as a failure.
    started: Instant,
    /// What the attempt ended with, and when.
    end: Mutex<Option<(Ended, Instant)>>,
}

impl Drop for Held {
    /// The last holder lets go: the turn ends, as recorded, or as a failure at its start.
    fn drop(&mut self) {
        let recorded = self
            .end
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let (ended, at) = recorded.unwrap_or((Ended::Failed, self.started));
        self.schedule.end(self.id, self.number, ended, at);
    }
}

/// A host's turn: the right to make one attempt, held until the last holder of the handle drops.
/// Its one use is [`attempt`]; a turn that is dropped without one ends as a failure at the instant
/// it started.
pub struct Turn(Arc<Held>);

impl Turn {
    /// Runs `work` on a blocking thread, holding the host's turn for as long as it runs, whatever
    /// becomes of the future that waits for it. The only way an attempt starts a blocking step.
    ///
    /// # Errors
    ///
    /// Returns why `work` gave no value: it panicked, or the runtime ended it.
    async fn blocking<T, F>(&self, work: F) -> Result<T, JoinError>
    where
        F: FnOnce() -> T + Send + 'static,
        T: Send + 'static,
    {
        let held = Arc::clone(&self.0);
        tokio::task::spawn_blocking(move || {
            let _held = held;
            work()
        })
        .await
    }

    /// Records what the attempt ended with. It takes effect when the last holder of the turn drops.
    fn finish(&self, ended: Ended, now: Instant) {
        *locked(&self.0.end) = Some((ended, now));
    }
}

/// Why a read gave no answer. The attempt writes its own sentence for each kind to the log: no
/// text that a read carries in its failure reaches it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadFailure {
    /// The connection to the host could not be made, in the words that say why. The words hold no
    /// secret, no key and no address of a peer, so that a caller can show them.
    Dial(String),
    /// The connection was made and the read gave no answer.
    Read(ReadCause),
}

/// The three steps of one attempt. The application's are over its device; a suite's are scripted.
pub trait Steps: Send + Sync + 'static {
    /// The local state: whether the pairing owes a checkpoint. Blocking.
    ///
    /// # Errors
    ///
    /// Returns why the file could not be looked at.
    fn look(&self) -> Result<Acquisition, SnapshotCause>;

    /// The network part: dials a connection of its own, asks the host for its checkpoint, and
    /// closes the connection.
    ///
    /// The attempt drops this future at the end of [`Rates::attempt_within`], at any await. A read
    /// that is dropped there must leave no connection open and no work running that the turn does
    /// not hold: it never detaches work. A dial that fails gives [`ReadFailure::Dial`], whose words
    /// hold no secret, no key and no address of a peer.
    fn read(&self) -> impl Future<Output = Result<Answer, ReadFailure>> + Send;

    /// Settles the answer for the pairing the attempt was started for. Blocking.
    ///
    /// # Errors
    ///
    /// Returns why the answer is not part of the file.
    fn settle(&self, answer: Answer) -> Result<Settled, Unsettled>;
}

/// One attempt, the whole task: the host's turn is held until it ends, and while any blocking
/// step runs. The dial and the read together take at most [`Rates::attempt_within`] of the
/// schedule that started the turn.
///
/// A blocking step that panics, or that the runtime ends, while this task lives ends the attempt
/// with no end recorded: the turn then ends as a failure at the instant it started, as for a task
/// that is aborted.
pub async fn attempt<S: Steps>(turn: Turn, steps: Arc<S>) {
    if let Some(ended) = run(&turn, &steps).await {
        turn.finish(ended, Instant::now());
    }
}

/// How a blocking step that gave no value is written to the log: a panic, or the runtime's end of
/// the step. The panic's own text is never written.
fn class_of(error: &JoinError) -> &'static str {
    if error.is_panic() {
        "panicked"
    } else {
        "cancelled"
    }
}

/// The three steps in order, and what they end the attempt as. `None` is a blocking step that
/// gave no value: nothing is recorded, and the turn ends as a failure at its start.
async fn run<S: Steps>(turn: &Turn, steps: &Arc<S>) -> Option<Ended> {
    let id = turn.0.id;
    // The local state first, so that a settled pairing makes no network request.
    let looked = Arc::clone(steps);
    match turn.blocking(move || looked.look()).await {
        Ok(Ok(Acquisition::Told | Acquisition::NotAnOwner)) => {
            return Some(Ended::Settled(Again::Recheck));
        }
        Ok(Ok(Acquisition::Owed | Acquisition::NothingPublished)) => {}
        Ok(Err(cause)) => {
            tracing::warn!(pairing = ?id, ?cause, "the checkpoints could not be looked at");
            return Some(Ended::Failed);
        }
        Err(error) => {
            tracing::warn!(
                pairing = ?id,
                class = class_of(&error),
                "the look at the checkpoints did not finish"
            );
            return None;
        }
    }
    let answer = match timeout(turn.0.schedule.rates.attempt_within, steps.read()).await {
        Ok(Ok(answer)) => answer,
        Ok(Err(failure)) => return Some(ended_by_read(id, &failure)),
        Err(_) => {
            tracing::warn!(pairing = ?id, "the host did not answer in time");
            return Some(Ended::Failed);
        }
    };
    let names_checkpoint = matches!(answer, Answer::Checkpoint(_));
    let settling = Arc::clone(steps);
    match turn.blocking(move || settling.settle(answer)).await {
        Ok(settled) => {
            log_settled(id, names_checkpoint, &settled);
            Some(into_ended(settled))
        }
        Err(error) => {
            tracing::warn!(
                pairing = ?id,
                class = class_of(&error),
                "the settle of the host's answer did not finish"
            );
            None
        }
    }
}

/// Writes what a settle's result says to the log, for the pairing it was made for. The sentences
/// for a lower or disagreeing answer and for a superseded one are the owner recovery's, so that
/// one outcome reads the same whichever of the two made it. A lower or disagreeing answer leaves
/// the held checkpoint standing, so whether the directory was confirmed does not alter its line.
fn log_settled(id: PairingId, names_checkpoint: bool, settled: &Result<Settled, Unsettled>) {
    match settled {
        Ok(Settled {
            outcome: Outcome::Lower,
            ..
        }) => tracing::warn!(
            pairing = ?id,
            "a host named a lower backup generation than this device holds, and the held checkpoint stands"
        ),
        Ok(Settled {
            outcome: Outcome::Disagrees,
            ..
        }) => tracing::warn!(
            pairing = ?id,
            "a host named another manifest than this device holds for the same backup generation, and the held checkpoint stands"
        ),
        Ok(Settled {
            confirmed: false, ..
        }) => tracing::warn!(
            pairing = ?id,
            "the directory could not be confirmed to hold the replaced checkpoints file"
        ),
        Ok(Settled {
            confirmed: true, ..
        }) => {}
        Err(Unsettled::Superseded) if names_checkpoint => tracing::warn!(
            pairing = ?id,
            "the host's backup checkpoint came for a pairing that is no longer the host's current one, and a newer checkpoint can have been saved"
        ),
        Err(Unsettled::Superseded) => tracing::warn!(
            pairing = ?id,
            "the host's answer that it has no backup checkpoint came for a pairing that is no longer the host's current one, and it was not saved"
        ),
        Err(unsettled) => {
            tracing::warn!(pairing = ?id, ?unsettled, "the host's answer was not kept");
        }
    }
}

/// What a read that gave no answer ends the attempt as. Each kind backs off like any failure, and
/// none is matched by a wildcard, so that a kind added later has to be decided here. Each kind has
/// a sentence of its own, and no text that the read carries is written.
fn ended_by_read(id: PairingId, failure: &ReadFailure) -> Ended {
    match failure {
        ReadFailure::Dial(_) => {
            tracing::warn!(pairing = ?id, "the host could not be reached");
            Ended::Failed
        }
        ReadFailure::Read(ReadCause::HostLacksIt) => {
            tracing::warn!(
                pairing = ?id,
                "the host did not serve the method, or the right was withdrawn since the visit"
            );
            Ended::Failed
        }
        ReadFailure::Read(ReadCause::Refused(code)) => {
            tracing::warn!(pairing = ?id, ?code, "the host refused to give its checkpoint");
            Ended::Failed
        }
        ReadFailure::Read(ReadCause::Malformed) => {
            tracing::warn!(pairing = ?id, "the host's answer is not one this release reads");
            Ended::Failed
        }
        ReadFailure::Read(ReadCause::NotProven) => {
            tracing::warn!(
                pairing = ?id,
                "the host's answer does not show that the host made it"
            );
            Ended::Failed
        }
        ReadFailure::Read(ReadCause::Lost) => {
            tracing::warn!(pairing = ?id, "the connection to the host failed or ended");
            Ended::Failed
        }
        ReadFailure::Read(ReadCause::TimedOut) => {
            tracing::warn!(pairing = ?id, "the host did not answer in time");
            Ended::Failed
        }
    }
}

/// What a settle's result ends the attempt as. The match names every value and has no wildcard
/// arm: a value that the settle gains later must be decided here, not backed off by default.
///
/// An answer that was settled counts as settled whether or not the directory was confirmed. A
/// settle gives `confirmed: false` only when the file, read again after the failed flush, is the
/// new one, so a process that runs on holds the new file. The old file can stand only after a
/// crash, and then the restarted schedule is empty and asks at once. No state is kept for the
/// flag: after the delay the next look reads the file as it is, which can say that the pairing
/// holds a checkpoint, owes one, or has a host that published nothing.
fn into_ended(settled: Result<Settled, Unsettled>) -> Ended {
    match settled {
        Ok(Settled {
            outcome: Outcome::NothingPublished,
            ..
        }) => Ended::Settled(Again::Empty),
        Ok(Settled {
            outcome:
                Outcome::New | Outcome::Raised | Outcome::Same | Outcome::Lower | Outcome::Disagrees,
            ..
        }) => Ended::Settled(Again::Recheck),
        Err(Unsettled::Superseded) => Ended::Superseded,
        // Not reached through the owner-only start of an attempt, which refuses a record that is no
        // owner, but mapped like a look's `NotAnOwner`: there is nothing to ask for, so no failure
        // is counted.
        Err(Unsettled::NotAnOwner) => Ended::Settled(Again::Recheck),
        // The file differed from the snapshot just before the replacement and nothing was written:
        // the next attempt, after the back-off, is the later read that settles it.
        Err(
            Unsettled::Changed
            | Unsettled::Busy
            | Unsettled::Full
            | Unsettled::Malformed
            | Unsettled::WriteFailed
            | Unsettled::Unreadable(_),
        ) => Ended::Failed,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::sync::mpsc;
    use std::thread::ThreadId;

    use kr_client::pairing::checkpoint::{
        Acquisition, Answer, Outcome, PairingId, ReadCause, Settled, SnapshotCause, Unsettled,
    };
    use kr_protocol::backup_checkpoint::HostCheckpoint;
    use kr_protocol::error::ErrorCode;
    use kr_protocol::ids::{ArchiveId, BackupGeneration, DeviceId};
    use kr_protocol::scalars::{Digest256, EndpointKey, Uuid};
    use kr_protocol::service::GatewayOrigin;
    use tokio::sync::Notify;

    use super::*;

    fn secs(count: u64) -> Duration {
        Duration::from_secs(count)
    }

    fn millis(count: u64) -> Duration {
        Duration::from_millis(count)
    }

    /// An instant a day ahead of the clock. A case that steps the schedule by hand takes its
    /// instants from here, so that no turn can mistake the clock for the instant it started at.
    fn base() -> Instant {
        Instant::now() + secs(86_400)
    }

    /// The rates of the cases that run a task. No two are equal, so a bound or a delay read from
    /// the wrong field gives a different time.
    fn rates() -> Rates {
        Rates {
            visit_every: millis(70),
            owed_every: secs(10),
            owed_backoff_max: secs(80),
            empty_every: secs(1_000),
            recheck_every: secs(500),
            attempt_within: millis(120),
        }
    }

    /// The pairing of host `host` that this computer was given the identity `device` in.
    fn pairing(host: u8, device: u32) -> PairingId {
        let mut identity = [0; 16];
        identity[..4].copy_from_slice(&device.to_be_bytes());
        PairingId {
            host_device_id: DeviceId::new(Uuid::from_bytes([host; 16])),
            host_endpoint_id: EndpointKey::from_bytes([host; 32]),
            device_id: DeviceId::new(Uuid::from_bytes(identity)),
        }
    }

    impl Schedule {
        /// How many pairings the schedule keeps a time for.
        fn entries(&self) -> usize {
            locked(&self.state).entries.len()
        }

        /// How many hosts have a turn running.
        fn marks(&self) -> usize {
            locked(&self.state).marks.len()
        }

        /// The failures in a row that the schedule counts for `id`, if it keeps an entry.
        fn failures(&self, id: PairingId) -> Option<u32> {
            locked(&self.state)
                .entries
                .get(&id)
                .map(|next| next.failures)
        }
    }

    fn checkpoint() -> Answer {
        Answer::Checkpoint(HostCheckpoint {
            service_origin: GatewayOrigin::new("https://other.example").expect("an origin"),
            archive_id: ArchiveId::new(Uuid::from_bytes([7; 16])),
            backup_generation: BackupGeneration::new(3),
            encrypted_manifest_hash: Digest256::from_bytes([5; 32]),
        })
    }

    fn settled_new() -> Result<Settled, Unsettled> {
        Ok(Settled {
            outcome: Outcome::New,
            confirmed: true,
        })
    }

    /// How long a case waits for anything that it does not time itself. Only a fault reaches it.
    const WAIT_LIMIT: Duration = Duration::from_secs(30);

    /// Waits until `condition` holds. The case fails, naming `what`, when `WAIT_LIMIT` of elapsed
    /// time has passed without it.
    async fn until(what: &str, mut condition: impl FnMut() -> bool) {
        let deadline = Instant::now() + WAIT_LIMIT;
        while !condition() {
            assert!(
                Instant::now() < deadline,
                "{what} did not happen within {WAIT_LIMIT:?}"
            );
            tokio::time::sleep(millis(1)).await;
        }
    }

    /// Waits for `future`, for at most `limit` of elapsed time. The case fails, naming `what`, when
    /// the limit has passed first.
    async fn within<T>(what: &str, limit: Duration, future: impl Future<Output = T>) -> T {
        match timeout(limit, future).await {
            Ok(value) => value,
            Err(_) => panic!("{what} did not end within {limit:?}"),
        }
    }

    /// The three steps of an attempt, scripted. It records each call, and the thread each blocking
    /// step ran on.
    struct Scripted {
        look: Box<dyn Fn() -> Result<Acquisition, SnapshotCause> + Send + Sync>,
        /// What the read answers. `None` is no answer, ever.
        read: Option<Result<Answer, ReadFailure>>,
        /// How long the read takes to give its answer.
        read_after: Duration,
        settle: Box<dyn Fn() -> Result<Settled, Unsettled> + Send + Sync>,
        calls: Mutex<Vec<&'static str>>,
        threads: Mutex<Vec<(&'static str, ThreadId)>>,
    }

    impl Scripted {
        fn new(
            look: Result<Acquisition, SnapshotCause>,
            read: Option<Result<Answer, ReadFailure>>,
            settle: impl Fn() -> Result<Settled, Unsettled> + Send + Sync + 'static,
        ) -> Arc<Self> {
            Self::with_look(move || look, read, settle)
        }

        /// Steps whose look is a function: it can panic.
        fn with_look(
            look: impl Fn() -> Result<Acquisition, SnapshotCause> + Send + Sync + 'static,
            read: Option<Result<Answer, ReadFailure>>,
            settle: impl Fn() -> Result<Settled, Unsettled> + Send + Sync + 'static,
        ) -> Arc<Self> {
            Self::build(look, read, Duration::ZERO, settle)
        }

        /// Steps for a pairing that owes a checkpoint, whose read answers `answer` after `delay`.
        fn answering_after(
            delay: Duration,
            answer: Answer,
            settle: impl Fn() -> Result<Settled, Unsettled> + Send + Sync + 'static,
        ) -> Arc<Self> {
            Self::build(|| Ok(Acquisition::Owed), Some(Ok(answer)), delay, settle)
        }

        fn build(
            look: impl Fn() -> Result<Acquisition, SnapshotCause> + Send + Sync + 'static,
            read: Option<Result<Answer, ReadFailure>>,
            read_after: Duration,
            settle: impl Fn() -> Result<Settled, Unsettled> + Send + Sync + 'static,
        ) -> Arc<Self> {
            Arc::new(Self {
                look: Box::new(look),
                read,
                read_after,
                settle: Box::new(settle),
                calls: Mutex::new(Vec::new()),
                threads: Mutex::new(Vec::new()),
            })
        }

        fn calls(&self) -> Vec<&'static str> {
            locked(&self.calls).clone()
        }

        fn threads(&self) -> Vec<(&'static str, ThreadId)> {
            locked(&self.threads).clone()
        }

        /// Records a blocking step and the thread it runs on.
        fn blocking_step(&self, name: &'static str) {
            locked(&self.calls).push(name);
            locked(&self.threads).push((name, std::thread::current().id()));
        }
    }

    impl Steps for Scripted {
        fn look(&self) -> Result<Acquisition, SnapshotCause> {
            self.blocking_step("look");
            (self.look)()
        }

        fn read(&self) -> impl Future<Output = Result<Answer, ReadFailure>> + Send {
            locked(&self.calls).push("read");
            let scripted = self.read.clone();
            let after = self.read_after;
            async move {
                if !after.is_zero() {
                    tokio::time::sleep(after).await;
                }
                match scripted {
                    Some(answer) => answer,
                    None => std::future::pending().await,
                }
            }
        }

        fn settle(&self, _answer: Answer) -> Result<Settled, Unsettled> {
            self.blocking_step("settle");
            (self.settle)()
        }
    }

    /// A settle that says it is running and then waits until `released` is sent to or dropped, and
    /// then returns, or panics.
    fn blocked(
        started: &Arc<Notify>,
        released: mpsc::Receiver<()>,
        panics: bool,
    ) -> impl Fn() -> Result<Settled, Unsettled> + Send + Sync + 'static {
        let started = Arc::clone(started);
        let released = Mutex::new(released);
        move || {
            started.notify_one();
            let _ = locked(&released).recv();
            if panics {
                panic!("the scripted settle fails");
            }
            settled_new()
        }
    }

    /// Starts an attempt whose settle blocks, waits until the settle runs, and aborts the task.
    /// Returns what lets the settle go.
    async fn abort_while_settling(
        schedule: &Schedule,
        id: PairingId,
        now: Instant,
        panics: bool,
    ) -> mpsc::Sender<()> {
        let started = Arc::new(Notify::new());
        let (release, released) = mpsc::channel();
        let steps = Scripted::new(
            Ok(Acquisition::Owed),
            Some(Ok(checkpoint())),
            blocked(&started, released, panics),
        );
        let turn = schedule
            .start(id, now)
            .expect("an unseen pairing is due at once");
        let task = tokio::spawn(attempt(turn, steps));
        within("the settle to start", WAIT_LIMIT, started.notified()).await;
        task.abort();
        let _ = within("the aborted task to end", WAIT_LIMIT, task).await;
        release
    }

    /// Every event written through `tracing` while it is the default subscriber, as the text of
    /// its fields.
    #[derive(Clone, Default)]
    struct Logged(Arc<Mutex<Vec<String>>>);

    struct FieldText(String);

    impl tracing::field::Visit for FieldText {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            use std::fmt::Write;
            let _ = write!(self.0, "{}={value:?} ", field.name());
        }
    }

    impl tracing::Subscriber for Logged {
        fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
            true
        }

        fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }

        fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

        fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

        fn event(&self, event: &tracing::Event<'_>) {
            let mut fields = FieldText(String::new());
            event.record(&mut fields);
            locked(&self.0).push(fields.0);
        }

        fn enter(&self, _span: &tracing::span::Id) {}

        fn exit(&self, _span: &tracing::span::Id) {}
    }

    /// The lines that one attempt of `id` writes, for `steps`, started now. The attempt runs on
    /// the case's own thread, which is where the events are caught.
    async fn lines_of(schedule: &Schedule, id: PairingId, steps: &Arc<Scripted>) -> Vec<String> {
        let logged = Logged::default();
        // With one registered dispatcher a rebuild of the log calls' interest on another thread
        // reads that thread's default alone, which drops this thread's events: a second one ends
        // that.
        let dispatch = tracing::Dispatch::new(logged.clone());
        let _second = tracing::Dispatch::new(Logged::default());
        let guard = tracing::dispatcher::set_default(&dispatch);
        let turn = schedule.start(id, Instant::now()).expect("a turn");
        within("the attempt", WAIT_LIMIT, attempt(turn, Arc::clone(steps))).await;
        drop(guard);
        locked(&logged.0).clone()
    }

    /// One whole attempt of a pairing that owes a checkpoint, started at `now`, whose host answers
    /// `answer` and whose settle is `settle`. Returns the schedule, the pairing, and the clock's
    /// reading just after `attempt` returned.
    async fn whole_attempt(
        now: Instant,
        answer: Answer,
        settle: impl Fn() -> Result<Settled, Unsettled> + Send + Sync + 'static,
    ) -> (Schedule, PairingId, Instant) {
        let schedule = Schedule::new(rates());
        let id = pairing(1, 1);
        let steps = Scripted::new(Ok(Acquisition::Owed), Some(Ok(answer)), settle);
        let turn = schedule
            .start(id, now)
            .expect("an unseen pairing is due at once");
        within("the attempt", WAIT_LIMIT, attempt(turn, steps)).await;
        let after = Instant::now();
        (schedule, id, after)
    }

    /// One whole attempt of a pairing whose turn started at `now`, for `steps`. Returns the
    /// schedule and the pairing.
    async fn attempt_started_at(now: Instant, steps: &Arc<Scripted>) -> (Schedule, PairingId) {
        let schedule = Schedule::new(rates());
        let id = pairing(1, 1);
        let turn = schedule
            .start(id, now)
            .expect("an unseen pairing is due at once");
        within("the attempt", WAIT_LIMIT, attempt(turn, Arc::clone(steps))).await;
        (schedule, id)
    }

    /// The lines that one attempt writes for a settle of `outcome` with `confirmed`, and the text
    /// of the pairing's name.
    async fn lines_of_a_settle(outcome: Outcome, confirmed: bool) -> (Vec<String>, String) {
        let schedule = Schedule::new(rates());
        let id = pairing(1, 1);
        let steps = Scripted::new(Ok(Acquisition::Owed), Some(Ok(checkpoint())), move || {
            Ok(Settled { outcome, confirmed })
        });
        let lines = lines_of(&schedule, id, &steps).await;
        (lines, format!("{id:?}"))
    }

    #[test]
    fn u1_an_unseen_pairing_is_due_at_once() {
        let schedule = Schedule::new(Rates::PRODUCT);
        let now = base();
        let first = schedule.start(pairing(1, 1), now);
        assert!(first.is_some(), "an unseen pairing is due at once");
        let other = schedule.start(pairing(2, 1), now);
        assert!(other.is_some(), "so is the pairing of another host");
    }

    #[test]
    fn u1_failure_delays_double_to_the_cap_and_stay_there() {
        let schedule = Schedule::new(Rates::PRODUCT);
        let id = pairing(1, 1);
        // Forty failures in a row: the delays reach the cap at the fifth, and nothing after it
        // overflows or leaves it.
        let delays: Vec<u64> = [60, 120, 240, 480, 600, 600]
            .into_iter()
            .chain(std::iter::repeat_n(600, 34))
            .collect();
        let mut now = base();
        for (number, delay) in delays.into_iter().enumerate() {
            let turn = schedule.start(id, now);
            assert!(turn.is_some(), "attempt {number} is due after the delay");
            turn.expect("a turn").finish(Ended::Failed, now);
            assert!(
                schedule.start(id, now + secs(delay) - millis(1)).is_none(),
                "after failure {} the delay is {delay} s",
                number + 1
            );
            now += secs(delay);
        }
    }

    #[test]
    fn u1_a_settled_outcome_starts_the_back_off_again() {
        for again in [Again::Recheck, Again::Empty] {
            let schedule = Schedule::new(Rates::PRODUCT);
            let id = pairing(1, 1);
            let mut now = base();
            for delay in [60, 120] {
                let turn = schedule.start(id, now);
                assert!(turn.is_some(), "{again:?}: due after the delay");
                turn.expect("a turn").finish(Ended::Failed, now);
                now += secs(delay);
            }
            let turn = schedule.start(id, now);
            assert!(turn.is_some(), "{again:?}: due after 120 s");
            turn.expect("a turn").finish(Ended::Settled(again), now);
            assert!(
                schedule.start(id, now + secs(900) - millis(1)).is_none(),
                "{again:?}: a settled pairing waits 15 minutes"
            );
            now += secs(900);
            let turn = schedule.start(id, now);
            assert!(turn.is_some(), "{again:?}: due after 15 minutes");
            turn.expect("a turn").finish(Ended::Failed, now);
            assert!(
                schedule.start(id, now + secs(60) - millis(1)).is_none(),
                "{again:?}: the first failure after a settled outcome waits 60 s"
            );
            let turn = schedule.start(id, now + secs(60));
            assert!(
                turn.is_some(),
                "{again:?}: it is due after 60 s, and not after 240 s"
            );
        }
    }

    #[test]
    fn u1_a_settled_empty_pairing_is_due_at_15_and_30_minutes() {
        let schedule = Schedule::new(Rates::PRODUCT);
        let id = pairing(1, 1);
        let begin = base();
        let mut starts = Vec::new();
        // Visits every 2 s for 40 minutes.
        for visit in 0..1_200u64 {
            let now = begin + secs(visit * 2);
            if let Some(turn) = schedule.start(id, now) {
                starts.push(visit * 2);
                turn.finish(Ended::Settled(Again::Empty), now);
            }
        }
        assert_eq!(
            starts,
            [0, 900, 1_800],
            "starts, in seconds: not at 14:58, at 15:00 and at 30:00"
        );
    }

    #[test]
    fn u1_an_owed_pairing_that_always_fails_starts_six_attempts_in_30_minutes() {
        let schedule = Schedule::new(Rates::PRODUCT);
        let id = pairing(1, 1);
        let begin = base();
        let mut starts = Vec::new();
        // Visits every 2 s for 30 minutes.
        for visit in 0..900u64 {
            let now = begin + secs(visit * 2);
            if let Some(turn) = schedule.start(id, now) {
                starts.push(visit * 2);
                turn.finish(Ended::Failed, now);
            }
        }
        assert_eq!(
            starts,
            [0, 60, 180, 420, 900, 1_500],
            "starts, in seconds: at 0, 1, 3, 7, 15 and 25 minutes"
        );
    }

    #[test]
    fn u1_every_settle_result_ends_the_attempt_as_the_schedule_needs() {
        let settled = |outcome, confirmed| Ok(Settled { outcome, confirmed });
        let recheck = Ended::Settled(Again::Recheck);
        let empty = Ended::Settled(Again::Empty);
        let rows: Vec<(Result<Settled, Unsettled>, Ended)> = vec![
            (settled(Outcome::NothingPublished, true), empty),
            (settled(Outcome::NothingPublished, false), empty),
            (settled(Outcome::New, true), recheck),
            (settled(Outcome::New, false), recheck),
            (settled(Outcome::Raised, true), recheck),
            (settled(Outcome::Raised, false), recheck),
            (settled(Outcome::Same, true), recheck),
            (settled(Outcome::Same, false), recheck),
            (settled(Outcome::Lower, true), recheck),
            (settled(Outcome::Lower, false), recheck),
            (settled(Outcome::Disagrees, true), recheck),
            (settled(Outcome::Disagrees, false), recheck),
            (Err(Unsettled::Superseded), Ended::Superseded),
            (Err(Unsettled::NotAnOwner), recheck),
            (Err(Unsettled::Changed), Ended::Failed),
            (Err(Unsettled::Busy), Ended::Failed),
            (Err(Unsettled::Full), Ended::Failed),
            (Err(Unsettled::Malformed), Ended::Failed),
            (Err(Unsettled::WriteFailed), Ended::Failed),
            // The snapshot that every settle takes first: a file or a lock file that cannot be
            // used gives `Unreadable`, whatever the cause.
            (
                Err(Unsettled::Unreadable(SnapshotCause::Unreadable)),
                Ended::Failed,
            ),
            (
                Err(Unsettled::Unreadable(SnapshotCause::NewerVersion)),
                Ended::Failed,
            ),
            (
                Err(Unsettled::Unreadable(SnapshotCause::Lock)),
                Ended::Failed,
            ),
            (
                Err(Unsettled::Unreadable(SnapshotCause::Busy)),
                Ended::Failed,
            ),
            (
                Err(Unsettled::Unreadable(SnapshotCause::HostsFile)),
                Ended::Failed,
            ),
        ];
        for (result, expected) in rows {
            assert_eq!(into_ended(result), expected, "{result:?}");
        }
    }

    #[test]
    fn u2_a_host_has_one_turn_at_a_time() {
        let schedule = Schedule::new(Rates::PRODUCT);
        let now = base();
        let a = pairing(1, 1);
        // The same host, paired again: another identity for this computer.
        let b = pairing(1, 2);
        // A host that declares the same identity at another endpoint.
        let moved = PairingId {
            host_endpoint_id: EndpointKey::from_bytes([9; 32]),
            ..a
        };
        let other = pairing(2, 1);

        let turn_a = schedule.start(a, now);
        assert!(turn_a.is_some(), "an unseen pairing is due at once");
        assert!(
            schedule.start(a, now).is_none(),
            "the same pairing has no second turn"
        );
        assert!(
            schedule.start(b, now).is_none(),
            "nor has another pairing of the host"
        );
        assert!(
            schedule.start(moved, now).is_none(),
            "nor has the same declared identity at another endpoint"
        );
        let turn_other = schedule.start(other, now);
        assert!(turn_other.is_some(), "another host has a turn of its own");

        // A fails at 1 s, so it is due again at 61 s.
        turn_a.expect("a turn").finish(Ended::Failed, now + secs(1));
        let turn_b = schedule.start(b, now + secs(2));
        assert!(
            turn_b.is_some(),
            "the other pairing starts at once after the turn ends"
        );
        // B settles. That moves B's time and not A's.
        turn_b
            .expect("a turn")
            .finish(Ended::Settled(Again::Recheck), now + secs(3));
        assert!(
            schedule
                .start(a, now + secs(1) + secs(60) - millis(1))
                .is_none(),
            "A waits for the delay of its own failure"
        );
        let turn_a = schedule.start(a, now + secs(1) + secs(60));
        assert!(
            turn_a.is_some(),
            "A is due when its own delay has passed, and B's end did not move it"
        );
        drop(turn_other);
    }

    #[test]
    fn u3a_a_turn_dropped_unfinished_counts_one_failure_at_its_start() {
        let schedule = Schedule::new(Rates::PRODUCT);
        let id = pairing(1, 1);
        let now = base();
        let turn = schedule.start(id, now);
        assert!(turn.is_some(), "an unseen pairing is due at once");
        drop(turn);
        assert_eq!(schedule.marks(), 0, "the dropped turn frees the host");
        assert!(
            schedule.start(id, now + secs(60) - millis(1)).is_none(),
            "one failure is counted: the next start comes after 60 s"
        );
        let again = schedule.start(id, now + secs(60));
        assert!(
            again.is_some(),
            "the delay counts from the instant the turn started, not from the drop"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn u3b_an_aborted_task_leaves_the_host_held_while_its_settle_runs() {
        let schedule = Schedule::new(rates());
        let id = pairing(1, 1);
        let other = pairing(1, 2);
        let now = base();
        let release = abort_while_settling(&schedule, id, now, false).await;
        assert!(
            schedule.start(id, now + secs(1)).is_none(),
            "the same pairing has no turn while the settle runs"
        );
        assert!(
            schedule.start(other, now + secs(1)).is_none(),
            "nor has another pairing of the host"
        );
        assert!(
            schedule.start(id, now + secs(10_000)).is_none(),
            "nor has it long after the attempt's bound has passed"
        );
        release.send(()).expect("the settle waits");
        until("the host's turn to end", || schedule.marks() == 0).await;
        assert!(
            schedule
                .start(id, now + rates().owed_every - millis(1))
                .is_none(),
            "one failure is counted at the turn's start: the next start waits for the back-off"
        );
        let again = schedule.start(id, now + rates().owed_every);
        assert!(again.is_some(), "it is due when the back-off has passed");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn u3c_an_aborted_task_leaves_the_host_held_until_a_panicking_settle_ends() {
        let schedule = Schedule::new(rates());
        let id = pairing(1, 1);
        let other = pairing(1, 2);
        let now = base();
        let release = abort_while_settling(&schedule, id, now, true).await;
        assert!(
            schedule.start(id, now + secs(1)).is_none(),
            "the same pairing has no turn while the settle runs"
        );
        assert!(
            schedule.start(other, now + secs(1)).is_none(),
            "nor has another pairing of the host"
        );
        release.send(()).expect("the settle waits");
        until("the host's turn to end", || schedule.marks() == 0).await;
        assert!(
            schedule
                .start(id, now + rates().owed_every - millis(1))
                .is_none(),
            "the panic counts one failure at the turn's start"
        );
        let again = schedule.start(id, now + rates().owed_every);
        assert!(again.is_some(), "it is due when the back-off has passed");
    }

    #[test]
    fn u3d_an_end_after_a_prune_makes_no_entry() {
        let schedule = Schedule::new(Rates::PRODUCT);
        let id = pairing(1, 1);
        let now = base();
        let turn = schedule.start(id, now);
        assert!(turn.is_some(), "an unseen pairing is due at once");
        schedule.prune(&BTreeSet::new(), schedule.mark());
        turn.expect("a turn")
            .finish(Ended::Settled(Again::Recheck), now + secs(1));
        assert_eq!(
            schedule.entries(),
            0,
            "the end of a turn whose entry was pruned makes none"
        );
    }

    #[test]
    fn u3e_a_key_that_leaves_and_returns_during_its_turn_keeps_the_turn() {
        let schedule = Schedule::new(Rates::PRODUCT);
        let id = pairing(1, 1);
        let now = base();
        let turn = schedule.start(id, now);
        assert!(turn.is_some(), "an unseen pairing is due at once");
        // The pairing leaves the list of hosts, and returns.
        schedule.prune(&BTreeSet::new(), schedule.mark());
        schedule.prune(&BTreeSet::from([id]), schedule.mark());
        assert_eq!(schedule.marks(), 1, "prune leaves the mark");
        assert!(
            schedule.start(id, now + secs(1)).is_none(),
            "the returned pairing has no turn while the old one runs"
        );
        turn.expect("a turn")
            .finish(Ended::Settled(Again::Recheck), now + secs(2));
        assert_eq!(schedule.entries(), 0, "the end makes no entry");
        let again = schedule.start(id, now + secs(3));
        assert!(again.is_some(), "the returned pairing is due at once");
    }

    #[test]
    fn u3f_the_end_of_a_pairing_never_moves_another_pairings_entry() {
        let schedule = Schedule::new(Rates::PRODUCT);
        let earlier = pairing(1, 1);
        let later = pairing(1, 2);
        let now = base();
        // The later pairing settled, so it is due again after 15 minutes.
        let turn = schedule.start(later, now);
        assert!(turn.is_some(), "an unseen pairing is due at once");
        turn.expect("a turn")
            .finish(Ended::Settled(Again::Recheck), now);
        // The earlier pairing of the host has its turn, and fails.
        let turn = schedule.start(earlier, now + secs(1));
        assert!(turn.is_some(), "an unseen pairing is due at once");
        turn.expect("a turn").finish(Ended::Failed, now + secs(3));
        assert!(
            schedule.start(later, now + secs(899)).is_none(),
            "the later pairing is not due before its own 15 minutes"
        );
        let due = schedule.start(later, now + secs(900));
        assert!(due.is_some(), "it is due when its own time has come");
    }

    #[test]
    fn u4_forgetting_and_pairing_again_leaves_only_the_current_pairings() {
        let schedule = Schedule::new(Rates::PRODUCT);
        let begin = base();
        let mut current = BTreeSet::new();
        for cycle in 0..1_000u32 {
            let now = begin + secs(u64::from(cycle));
            current = (1..=3).map(|host| pairing(host, cycle)).collect();
            for id in &current {
                let turn = schedule.start(*id, now);
                assert!(turn.is_some(), "a new pairing is due at once");
                turn.expect("a turn")
                    .finish(Ended::Settled(Again::Recheck), now);
            }
            schedule.prune(&current, schedule.mark());
        }
        assert_eq!(
            schedule.entries(),
            current.len(),
            "one entry for each current pairing after 1,000 cycles"
        );
        assert_eq!(schedule.marks(), 0, "no mark once the turns have ended");
    }

    #[test]
    fn u4_a_superseded_end_drops_the_old_entry_only() {
        let schedule = Schedule::new(Rates::PRODUCT);
        let old = pairing(1, 1);
        let new = pairing(1, 2);
        let now = base();
        let turn = schedule.start(new, now);
        assert!(turn.is_some(), "an unseen pairing is due at once");
        turn.expect("a turn")
            .finish(Ended::Settled(Again::Recheck), now);
        let turn = schedule.start(old, now + secs(1));
        assert!(turn.is_some(), "an unseen pairing is due at once");
        turn.expect("a turn")
            .finish(Ended::Superseded, now + secs(2));
        assert_eq!(
            schedule.entries(),
            1,
            "the old pairing's entry goes and the new one's stays"
        );
        assert!(
            schedule.start(new, now + secs(899)).is_none(),
            "the new pairing keeps its own time"
        );
    }

    #[test]
    fn u4_an_entry_made_after_the_mark_stays_through_a_prune_that_does_not_name_it() {
        let schedule = Schedule::new(Rates::PRODUCT);
        let before = pairing(1, 1);
        let after = pairing(2, 1);
        let now = base();
        // Each pairing settled, so that its entry holds a delay.
        let turn = schedule.start(before, now);
        assert!(turn.is_some(), "an unseen pairing is due at once");
        turn.expect("a turn")
            .finish(Ended::Settled(Again::Recheck), now);
        let mark = schedule.mark();
        let turn = schedule.start(after, now);
        assert!(turn.is_some(), "an unseen pairing is due at once");
        turn.expect("a turn")
            .finish(Ended::Settled(Again::Recheck), now);
        // A list that was read after the mark and names neither pairing.
        schedule.prune(&BTreeSet::new(), mark);
        assert_eq!(
            schedule.entries(),
            1,
            "the entry made before the mark goes and the entry made after it stays"
        );
        assert!(
            schedule.start(after, now + secs(1)).is_none(),
            "the pairing made after the mark keeps its delay"
        );
        assert!(
            schedule.start(before, now + secs(1)).is_some(),
            "the pairing made before the mark has no entry, so it is due at once"
        );
    }

    #[test]
    fn u4_prune_leaves_every_mark() {
        let schedule = Schedule::new(Rates::PRODUCT);
        let now = base();
        let one = schedule.start(pairing(1, 1), now);
        let two = schedule.start(pairing(2, 1), now);
        assert!(one.is_some() && two.is_some(), "two hosts, two turns");
        schedule.prune(&BTreeSet::new(), schedule.mark());
        assert_eq!(schedule.marks(), 2, "prune leaves each host's mark");
        drop((one, two));
        assert_eq!(schedule.marks(), 0, "the turns' ends free the hosts");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn u5_a_look_that_settles_the_pairing_makes_no_read() {
        for look in [Acquisition::Told, Acquisition::NotAnOwner] {
            let schedule = Schedule::new(rates());
            let steps = Scripted::new(Ok(look), Some(Ok(checkpoint())), settled_new);
            let turn = schedule
                .start(pairing(1, 1), Instant::now())
                .expect("a turn");
            let ended = run(&turn, &steps).await;
            assert_eq!(steps.calls(), ["look"], "{look:?} asks nobody");
            assert_eq!(ended, Some(Ended::Settled(Again::Recheck)), "{look:?}");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn u5_a_look_that_fails_makes_no_read() {
        for cause in [
            SnapshotCause::Unreadable,
            SnapshotCause::NewerVersion,
            SnapshotCause::Lock,
            SnapshotCause::Busy,
            SnapshotCause::HostsFile,
        ] {
            let schedule = Schedule::new(rates());
            let steps = Scripted::new(Err(cause), Some(Ok(checkpoint())), settled_new);
            let turn = schedule
                .start(pairing(1, 1), Instant::now())
                .expect("a turn");
            let ended = run(&turn, &steps).await;
            assert_eq!(steps.calls(), ["look"], "{cause:?} asks nobody");
            assert_eq!(ended, Some(Ended::Failed), "{cause:?}");
        }
    }

    /// The runtime's clock is paused, so the read's time passes without waiting: a read that
    /// answers 1 ms inside its interval is heard, and one that answers 1 ms after it is cut. The
    /// look and the settle run while no timer is set, so the clock does not move under them.
    #[tokio::test(start_paused = true)]
    async fn u5_a_read_cut_at_the_bound_makes_no_settle() {
        let bound = rates().attempt_within;
        let rows = [
            (
                "a read that never answers",
                Scripted::new(Ok(Acquisition::Owed), None, settled_new),
                vec!["look", "read"],
                Some(Ended::Failed),
            ),
            (
                "a read that answers 1 ms inside its interval",
                Scripted::answering_after(bound - millis(1), checkpoint(), settled_new),
                vec!["look", "read", "settle"],
                Some(Ended::Settled(Again::Recheck)),
            ),
            (
                "a read that answers 1 ms after its interval",
                Scripted::answering_after(bound + millis(1), checkpoint(), settled_new),
                vec!["look", "read"],
                Some(Ended::Failed),
            ),
        ];
        for (what, steps, calls, expected) in rows {
            let schedule = Schedule::new(rates());
            let turn = schedule
                .start(pairing(1, 1), Instant::now())
                .expect("a turn");
            let ended = run(&turn, &steps).await;
            assert_eq!(steps.calls(), calls, "{what}: the steps that ran");
            assert_eq!(ended, expected, "{what}");
        }
    }

    /// The runtime has one thread, the case's own, so a step that ran on it would hold the runtime.
    #[tokio::test(flavor = "current_thread")]
    async fn u5_the_look_and_the_settle_run_on_blocking_threads() {
        let runtime_thread = std::thread::current().id();
        let schedule = Schedule::new(rates());
        let steps = Scripted::new(Ok(Acquisition::Owed), Some(Ok(checkpoint())), settled_new);
        let turn = schedule
            .start(pairing(1, 1), Instant::now())
            .expect("a turn");
        let ended = run(&turn, &steps).await;
        assert_eq!(ended, Some(Ended::Settled(Again::Recheck)));
        let ran = steps.threads();
        assert_eq!(
            ran.iter().map(|(name, _)| *name).collect::<Vec<_>>(),
            ["look", "settle"],
            "the look and the settle ran"
        );
        for (name, thread) in ran {
            assert_ne!(
                thread, runtime_thread,
                "the {name} runs on a blocking thread"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn u5_a_read_that_fails_backs_off_and_settles_nothing() {
        let failures = [
            ReadFailure::Dial("the host was not reached".to_string()),
            ReadFailure::Read(ReadCause::HostLacksIt),
            ReadFailure::Read(ReadCause::Refused(ErrorCode::StorageUnavailable)),
            ReadFailure::Read(ReadCause::Malformed),
            ReadFailure::Read(ReadCause::NotProven),
            ReadFailure::Read(ReadCause::Lost),
            ReadFailure::Read(ReadCause::TimedOut),
        ];
        for failure in failures {
            let schedule = Schedule::new(rates());
            let id = pairing(1, 1);
            let before = Instant::now();
            let steps = Scripted::new(
                Ok(Acquisition::Owed),
                Some(Err(failure.clone())),
                settled_new,
            );
            let turn = schedule.start(id, before).expect("a turn");
            attempt(turn, Arc::clone(&steps)).await;
            // The attempt ended between these two readings of the clock, so its failure is due
            // between the same readings plus the delay.
            let after = Instant::now();
            assert_eq!(
                steps.calls(),
                ["look", "read"],
                "{failure:?} is not settled"
            );
            assert_eq!(
                schedule.failures(id),
                Some(1),
                "{failure:?} counts exactly one failure"
            );
            assert!(
                schedule
                    .start(id, before + rates().owed_every - millis(1))
                    .is_none(),
                "{failure:?} backs off"
            );
            let again = schedule.start(id, after + rates().owed_every);
            assert!(
                again.is_some(),
                "{failure:?} counts one failure: it is due after the back-off, not at a settled rate"
            );
        }
    }

    const LOWER_WORDS: &str = "a host named a lower backup generation than this device holds, and the held checkpoint stands";
    const DISAGREES_WORDS: &str = "a host named another manifest than this device holds for the same backup generation, and the held checkpoint stands";

    /// A settle that kept the held checkpoint over the host's lower or disagreeing one writes a
    /// warning that names the pairing, whether or not the directory was confirmed.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn u5_a_lower_or_disagreeing_answer_warns_when_confirmed() {
        for (outcome, words) in [
            (Outcome::Lower, LOWER_WORDS),
            (Outcome::Disagrees, DISAGREES_WORDS),
        ] {
            let (lines, pairing) = lines_of_a_settle(outcome, true).await;
            assert!(
                lines
                    .iter()
                    .any(|line| line.contains(words) && line.contains(&pairing)),
                "{outcome:?}, confirmed, writes a warning that says \"{words}\" and names {pairing}; the lines were {lines:?}"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn u5_a_lower_or_disagreeing_answer_warns_when_not_confirmed() {
        for (outcome, words) in [
            (Outcome::Lower, LOWER_WORDS),
            (Outcome::Disagrees, DISAGREES_WORDS),
        ] {
            let (lines, pairing) = lines_of_a_settle(outcome, false).await;
            assert!(
                lines
                    .iter()
                    .any(|line| line.contains(words) && line.contains(&pairing)),
                "{outcome:?}, not confirmed, writes a warning that says \"{words}\" and names {pairing}; the lines were {lines:?}"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn u5_a_superseded_answer_is_logged_by_what_it_was() {
        const CHECKPOINT_WORDS: &str = "the host's backup checkpoint came for a pairing that is no longer the host's current one, and a newer checkpoint can have been saved";
        const NOTHING_WORDS: &str = "the host's answer that it has no backup checkpoint came for a pairing that is no longer the host's current one, and it was not saved";
        for (answer, says, never) in [
            (checkpoint(), CHECKPOINT_WORDS, NOTHING_WORDS),
            (Answer::NothingPublished, NOTHING_WORDS, CHECKPOINT_WORDS),
        ] {
            let schedule = Schedule::new(rates());
            let id = pairing(1, 1);
            let steps = Scripted::new(Ok(Acquisition::Owed), Some(Ok(answer.clone())), || {
                Err(Unsettled::Superseded)
            });
            let lines = lines_of(&schedule, id, &steps).await;
            let pairing = format!("{id:?}");
            assert!(
                lines
                    .iter()
                    .any(|line| line.contains(says) && line.contains(&pairing)),
                "{answer:?} superseded writes a warning that says \"{says}\" and names {pairing}; the lines were {lines:?}"
            );
            assert!(
                lines.iter().all(|line| !line.contains(never)),
                "{answer:?} superseded does not write \"{never}\"; the lines were {lines:?}"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn u5_a_panic_and_a_dial_message_stay_out_of_the_log() {
        const PANIC_TEXT: &str = "panic-text-3f9a1c";
        const DIAL_TEXT: &str = "dial-text-77c2e0";
        let rows = [
            (
                "a look that panics",
                Scripted::with_look(
                    || panic!("{PANIC_TEXT}"),
                    Some(Ok(checkpoint())),
                    settled_new,
                ),
            ),
            (
                "a settle that panics",
                Scripted::new(Ok(Acquisition::Owed), Some(Ok(checkpoint())), || {
                    panic!("{PANIC_TEXT}")
                }),
            ),
            (
                "a dial that fails",
                Scripted::new(
                    Ok(Acquisition::Owed),
                    Some(Err(ReadFailure::Dial(DIAL_TEXT.to_string()))),
                    settled_new,
                ),
            ),
        ];
        for (what, steps) in rows {
            let schedule = Schedule::new(rates());
            let id = pairing(1, 1);
            let lines = lines_of(&schedule, id, &steps).await;
            let pairing = format!("{id:?}");
            assert!(!lines.is_empty(), "{what} is written to the log");
            for line in &lines {
                assert!(
                    !line.contains(PANIC_TEXT) && !line.contains(DIAL_TEXT),
                    "{what}: the log holds the text of the failure: {line}"
                );
                assert!(
                    line.contains(&pairing),
                    "{what}: the line names the pairing {pairing}: {line}"
                );
            }
        }
    }

    /// A blocking step that panics while its task is not aborted leaves the host free, one failure
    /// counted, and the pairing due when the delay since the turn's START has passed. The turn
    /// starts a day ahead of the clock, so a failure that is counted from the attempt's end is
    /// due a day before the case looks for it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn u5_a_look_that_panics_ends_the_turn_at_its_start() {
        let steps = Scripted::with_look(
            || panic!("the scripted look fails"),
            Some(Ok(checkpoint())),
            settled_new,
        );
        let now = base();
        let (schedule, id) = attempt_started_at(now, &steps).await;
        assert_eq!(steps.calls(), ["look"], "no read after a look that panics");
        assert_eq!(
            schedule.marks(),
            0,
            "the host's turn is free when the attempt has returned"
        );
        assert_eq!(schedule.failures(id), Some(1), "one failure is counted");
        assert!(
            schedule
                .start(id, now + rates().owed_every - millis(1))
                .is_none(),
            "the failure is counted from the turn's start: not due before the back-off has passed"
        );
        let again = schedule.start(id, now + rates().owed_every);
        assert!(again.is_some(), "it is due when the back-off has passed");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn u5_a_settle_that_panics_ends_the_turn_at_its_start() {
        let steps = Scripted::new(Ok(Acquisition::Owed), Some(Ok(checkpoint())), || {
            panic!("the scripted settle fails")
        });
        let now = base();
        let (schedule, id) = attempt_started_at(now, &steps).await;
        assert_eq!(
            steps.calls(),
            ["look", "read", "settle"],
            "the settle ran and panicked"
        );
        assert_eq!(
            schedule.marks(),
            0,
            "the host's turn is free when the attempt has returned"
        );
        assert_eq!(schedule.failures(id), Some(1), "one failure is counted");
        assert!(
            schedule
                .start(id, now + rates().owed_every - millis(1))
                .is_none(),
            "the failure is counted from the turn's start: not due before the back-off has passed"
        );
        let again = schedule.start(id, now + rates().owed_every);
        assert!(again.is_some(), "it is due when the back-off has passed");
    }

    /// The whole attempt, to three settled ends. A pairing that settles is due again by the
    /// clock's reading at the end of its attempt, and one that panics by the instant its turn
    /// started.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn u5_an_attempt_leaves_its_pairing_due_when_its_settle_says() {
        let rates = rates();
        let begin = Instant::now();
        let (schedule, id, after) = whole_attempt(begin, Answer::NothingPublished, || {
            Ok(Settled {
                outcome: Outcome::NothingPublished,
                confirmed: true,
            })
        })
        .await;
        assert_eq!(
            schedule.marks(),
            0,
            "a host that published nothing: no turn is held once the attempt has returned"
        );
        assert!(
            schedule
                .start(id, begin + rates.empty_every - millis(1))
                .is_none(),
            "a host that published nothing: no start before the empty rate"
        );
        assert!(
            schedule.start(id, after + rates.empty_every).is_some(),
            "a host that published nothing is due at the empty rate"
        );

        let begin = Instant::now();
        let (schedule, id, after) = whole_attempt(begin, checkpoint(), settled_new).await;
        assert_eq!(
            schedule.marks(),
            0,
            "a new checkpoint: no turn is held once the attempt has returned"
        );
        assert!(
            schedule
                .start(id, begin + rates.recheck_every - millis(1))
                .is_none(),
            "a new checkpoint: no start before the recheck rate"
        );
        assert!(
            schedule.start(id, after + rates.recheck_every).is_some(),
            "a new checkpoint is due at the recheck rate, not at the empty rate"
        );

        // The turn starts a day ahead of the clock, so an end that is counted from the attempt's
        // end is due a day before this case looks for it.
        let now = base();
        let (schedule, id, _) =
            whole_attempt(now, checkpoint(), || panic!("the scripted settle fails")).await;
        assert_eq!(
            schedule.marks(),
            0,
            "a panic: no turn is held once the attempt has returned"
        );
        assert!(
            schedule
                .start(id, now + rates.owed_every - millis(1))
                .is_none(),
            "a panic: no start before the owed rate"
        );
        assert!(
            schedule.start(id, now + rates.owed_every).is_some(),
            "a panic is due at the owed rate, from the turn's start"
        );
    }
}
