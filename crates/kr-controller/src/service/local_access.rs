//! Telling session workers what the host's local owner may do (section 17).
//!
//! On a host that is exclusively organisation-managed the local owner answers to a membership
//! lease like a member, and a session's worker serves a local caller directly, so the worker has
//! to hold the same line the daemon's door holds. This daemon says what the local owner may do,
//! in a statement of its own ([`LocalAccess`]) that carries a sequence, to every worker that
//! states it can take one.
//!
//! Every sender computes the bound under the policy's lock and draws a new sequence only when it
//! differs from the last one drawn, and sends that pair: none sends a pair it stored earlier. A
//! worker is told after it is a participant of every barrier (it has a registry row), before it
//! is visible to clients, and again whenever the bound changes, until it acknowledges.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use kr_ipc::client::BoundLink;
use kr_protocol::ids::{DeviceId, SessionId};
use kr_protocol::scalars::U64;
use kr_protocol::worker::{LocalAccess, LocalBound};

use super::Controller;
use crate::directory::KnownWorker;
use crate::error::{ControllerError, Result};
use crate::grants::policy::LocalOwnerBound;

/// The refusal of a method the local owner's membership lease holds, when no lease is live.
///
/// [`Controller::local_hold`] makes one where no lease is live, and so does
/// [`super::Lapse::refusal`] for a lease that ended: it names no record and no effect, and a held
/// method is refused before anything is looked for. There is no conversion into it from an error.
#[derive(Debug)]
pub(crate) struct LeaseNotLive {
    error: ControllerError,
}

impl From<LeaseNotLive> for ControllerError {
    fn from(refusal: LeaseNotLive) -> Self {
        refusal.error
    }
}

/// What a local caller's use of a method found of the local owner's lease: where it ends, and the
/// held bound of the lease that was chosen, which the policy's cell can end before then.
#[derive(Clone, Debug, Default)]
pub(crate) struct LeaseHeld {
    /// The earlier of the lease's continuous end and its UTC end laid over the continuous clock;
    /// none where the method needs no lease.
    pub(crate) end: Option<kr_transport::clock::ContinuousInstant>,
    /// The chosen lease's held bound; none where the method needs no lease.
    pub(crate) bound: Option<crate::grants::policy::HeldBound>,
}

/// The refusal of a held method while no lease is live: the one text, whichever reading of the
/// lease makes it.
pub(super) fn lease_not_live() -> LeaseNotLive {
    LeaseNotLive {
        error: ControllerError::PermissionDenied {
            detail: "this host is exclusively organisation-managed and its local owner's \
                     membership lease is not live; present one with `kr organisation present`"
                .to_owned(),
        },
    }
}

/// How long the publisher waits before it looks at the workers again when nothing woke it and a
/// worker has not yet acknowledged the statement in force.
const REPEAT: std::time::Duration = std::time::Duration::from_secs(2);

/// How long the publisher waits when nothing woke it and every worker has acknowledged the
/// statement in force.
///
/// Whatever changes the bound wakes the publisher, and a worker holds the lease it was told to the
/// end the lease names, so a lease that runs out by itself needs no statement to be refused. What
/// is left for this is a backstop for a change that no wake was made for. A lease that runs out
/// does change the statement, and what a worker withdraws when it is told so (an attachment, a
/// subscription, an input lease) it withdraws on being told, so a host that holds a lease looks
/// again for the end of it ([`settled_wait`]).
const SETTLED_REPEAT: std::time::Duration = std::time::Duration::from_secs(5 * 60);

/// The longest the publisher waits while the statement carries a lease. A wait is counted by a
/// clock that stops while the machine sleeps and does not see the wall clock step, and a lease
/// ends by clocks that do both, so a long wait could outlast the end of the lease by the time the
/// machine slept.
const LEASE_LOOK: std::time::Duration = std::time::Duration::from_secs(30);

/// How long past the end of a lease the publisher looks again, so that the look finds the lease
/// ended and the bound changed. It is also the shortest wait on a lease, which keeps a clock that
/// reads a moment before the end of a lease it never reaches from being looked at in a loop.
const LEASE_END_MARGIN: std::time::Duration = std::time::Duration::from_secs(1);

/// How long the publisher waits when every worker has the statement in force: [`SETTLED_REPEAT`]
/// without a lease; with one, until the lease ends at the earlier of its two ends (another lease
/// may be live when one ends) and no longer than [`LEASE_LOOK`].
fn settled_wait(
    bound: LocalOwnerBound,
    now: kr_transport::clock::ContinuousInstant,
    now_ms: u64,
) -> std::time::Duration {
    match bound {
        LocalOwnerBound::Until { continuous, utc_ms } => {
            let to_end =
                continuous
                    .saturating_duration_since(now)
                    .min(std::time::Duration::from_millis(
                        utc_ms.saturating_sub(now_ms),
                    ));
            (to_end + LEASE_END_MARGIN).min(LEASE_LOOK)
        }
        LocalOwnerBound::Open | LocalOwnerBound::Closed => SETTLED_REPEAT,
    }
}

/// What this daemon has said, and what each worker has said back.
#[derive(Debug, Default)]
pub(crate) struct LocalAccessState {
    drawn: Mutex<Drawn>,
    /// What this daemon knows of each worker: whether the link to it took the statement of what
    /// the local owner may do, and the highest sequence it has acknowledged.
    workers: Mutex<BTreeMap<SessionId, Worker>>,
    wake: std::sync::Arc<tokio::sync::Notify>,
    /// How many times the publisher was woken. For this crate's own tests.
    #[cfg(test)]
    wakes: std::sync::atomic::AtomicU64,
    /// The launches this run of the daemon made: a worker born from one of these starts holding
    /// its local owner to the lease until it is told, so an enablement need not wait for it.
    launching: Mutex<std::collections::BTreeSet<kr_protocol::worker::ReservationId>>,
}

#[derive(Debug, Default)]
struct Drawn {
    sequence: u64,
    /// What the policy said when the last statement was drawn, and the statement drawn for it.
    /// A statement is converted for the worker once for each distinct answer of the policy, and
    /// sent again unchanged: converting an unchanged lease again would read two clocks at two
    /// moments and differ by a millisecond, which a worker takes for a lease that ends sooner.
    last: Option<(LocalOwnerBound, LocalAccess)>,
}

/// What this daemon knows of one worker's side of the statement.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Worker {
    /// Whether the link to it took the statement of `local.access/1`, which a link of a level that
    /// reads it does: `None` while no link to it has been opened, which counts as lacking it
    /// wherever the answer matters.
    pub states: Option<bool>,
    /// The highest sequence it acknowledged.
    pub acknowledged: u64,
}

impl LocalAccessState {
    /// Wakes the publisher: something the bound is computed from changed.
    pub(crate) fn wake(&self) {
        #[cfg(test)]
        self.wakes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.wake.notify_one();
    }

    /// How many times the publisher has been woken. For this crate's own tests.
    #[cfg(test)]
    pub(crate) fn wakes(&self) -> u64 {
        self.wakes.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn lock_drawn(&self) -> std::sync::MutexGuard<'_, Drawn> {
        self.drawn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn lock_workers(&self) -> std::sync::MutexGuard<'_, BTreeMap<SessionId, Worker>> {
        self.workers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Draws the statement for `owner`: the last one again when the policy's answer has not
    /// changed, the next one otherwise, converted by `convert` only in that case. Called with the
    /// policy's lock held, so the pair is drawn in the order the policy changes.
    fn draw(&self, owner: LocalOwnerBound, convert: impl FnOnce() -> LocalBound) -> LocalAccess {
        let mut drawn = self.lock_drawn();
        if let Some((held, statement)) = drawn.last
            && held == owner
        {
            return statement;
        }
        drawn.sequence += 1;
        let statement = LocalAccess {
            sequence: U64::new(drawn.sequence),
            bound: convert(),
        };
        drawn.last = Some((owner, statement));
        statement
    }

    /// Records whether a worker's link took the statement and what it acknowledged.
    pub(crate) fn note_worker(
        &self,
        session_id: SessionId,
        states: bool,
        acknowledged: Option<u64>,
    ) {
        let mut workers = self.lock_workers();
        let worker = workers.entry(session_id).or_default();
        worker.states = Some(states);
        if let Some(sequence) = acknowledged {
            worker.acknowledged = worker.acknowledged.max(sequence);
        }
    }

    /// Records a launch this run of the daemon is making.
    pub(crate) fn launching(&self, reservation_id: kr_protocol::worker::ReservationId) {
        self.launching
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(reservation_id);
    }

    pub(super) fn made_here(&self, reservation_id: kr_protocol::worker::ReservationId) -> bool {
        self.launching
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(&reservation_id)
    }

    /// Notes that a worker exists and has not (yet) been heard from.
    pub(crate) fn touch(&self, session_id: SessionId) {
        self.lock_workers().entry(session_id).or_default();
    }

    /// Forgets what is known of a worker, which then counts as one never reached. For this crate's
    /// own tests.
    #[cfg(test)]
    pub(crate) fn forget_worker(&self, session_id: SessionId) {
        self.lock_workers().remove(&session_id);
    }

    /// What is known of a worker.
    pub(crate) fn worker(&self, session_id: SessionId) -> Worker {
        self.lock_workers()
            .get(&session_id)
            .copied()
            .unwrap_or_default()
    }
}

impl Controller {
    /// The device identity the host's local owner presents a lease as.
    pub(crate) fn local_owner_device(&self) -> DeviceId {
        DeviceId::new(self.paths.environment_id().get())
    }

    /// What the host's local owner may do now, as the statement to send: the bound computed under
    /// the policy's lock, and the sequence drawn with it.
    pub(crate) fn local_access_now(&self) -> LocalAccess {
        // The continuous clock first, then the wall clock: see `protocol_bound`.
        let now = self.clock.now();
        let now_ms = self.settled_utc_now();
        let policy = self
            .policy
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let bound = policy.local_owner_bound(self.local_owner_device(), now, now_ms);
        self.local_access.draw(bound, || self.protocol_bound(bound))
    }

    /// Where the host's local owner stands now, read with no lock: whether the host is exclusively
    /// organisation-managed and the local owner has no live lease, which limits a local caller to
    /// the recovery set ([`Self::local_owner_is_closed`]), and the lease a mutation is held to,
    /// which is the one the door found, `door`, with its end and the lineage of its bound. A local
    /// owner with no live lease holds none.
    pub(crate) fn local_owner_scope(&self, door: &LeaseHeld) -> super::net::owner::LocalScope {
        let closed = self.local_owner_is_closed();
        let held = if closed {
            LeaseHeld::default()
        } else {
            door.clone()
        };
        super::net::owner::LocalScope {
            closed,
            held: held.bound,
            end: held.end,
        }
    }

    /// Whether the host is exclusively organisation-managed and its local owner has no live
    /// lease: what a local caller may then ask for is the recovery set and nothing else.
    ///
    /// Answered from the published standing, with no lock: a check that runs inside a transaction
    /// on the device directory's connection asks this, and the policy's lock is held across the
    /// policy's storage writes, which wait for that connection. The standing is loaded before
    /// either clock is read, so a standing older than the clocks gives the answer a reader who
    /// came a moment earlier would have given: both clocks only move forward, so an end found at
    /// an older reading is found at a later one too. The continuous clock is read first and the
    /// wall clock after it.
    pub(crate) fn local_owner_is_closed(&self) -> bool {
        let standing = self.local_owner_standing.load();
        let now = self.clock.now();
        let now_ms = self.settled_utc_now();
        standing.bound(now, now_ms) == LocalOwnerBound::Closed
    }

    /// Holds a local caller's use of `method` to the local owner's membership lease, at the
    /// daemon's door.
    ///
    /// A method the host does not hold to the lease ([`kr_protocol::method::local_hold`]) is served
    /// whatever the lease says, and so is every method on a host that is not exclusively
    /// organisation-managed. Otherwise the lease must be live, and the work it admits may run no
    /// longer than the lease does: the earlier of its continuous end and its UTC end laid over the
    /// continuous clock now.
    ///
    /// # Errors
    ///
    /// Returns the refusal of a held method when no lease is live.
    pub(crate) fn local_hold(
        &self,
        method: kr_protocol::method::Method,
    ) -> std::result::Result<LeaseHeld, LeaseNotLive> {
        if kr_protocol::method::local_hold(method) == kr_protocol::method::LocalHold::Free {
            return Ok(LeaseHeld::default());
        }
        #[cfg(feature = "testing")]
        self.before_the_policy_lock.wait();
        match self.read_local_lease() {
            (LocalOwnerBound::Closed, _) => Err(lease_not_live()),
            (_, held) => Ok(held),
        }
    }

    /// What the host's local owner's lease is now, read once under the policy's lock: the bound, and
    /// beside it what a held use of the lease asks again with no lock ([`LeaseHeld`]), which is
    /// empty where the bound is open or closed.
    fn read_local_lease(&self) -> (LocalOwnerBound, LeaseHeld) {
        // The clocks are read after the policy lock is taken: a policy commit holds that lock
        // across its storage writes, and a lease that ended while the lock was awaited must not be
        // read against a time taken before the wait. The continuous clock is read first and the
        // wall clock after it, so a pause between the two readings shortens the time laid over the
        // continuous clock and never lengthens it.
        let policy = self
            .policy
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = self.clock.now();
        let now_ms = self.settled_utc_now();
        let (bound, held) = policy.local_owner_hold(self.local_owner_device(), now, now_ms);
        drop(policy);
        let lease = match bound {
            LocalOwnerBound::Open | LocalOwnerBound::Closed => LeaseHeld::default(),
            LocalOwnerBound::Until { continuous, utc_ms } => {
                let remaining = std::time::Duration::from_millis(utc_ms.saturating_sub(now_ms));
                let laid = now.checked_add(remaining).unwrap_or(continuous);
                LeaseHeld {
                    end: Some(continuous.min(laid)),
                    bound: held,
                }
            }
        };
        (bound, lease)
    }

    /// A request that a held read must be refused at the door, once the local owner's lease is no
    /// longer live, as the reply to send.
    pub(crate) fn read_refused(
        &self,
        request: &kr_protocol::envelope::Request,
    ) -> Option<kr_protocol::envelope::ControlFrame> {
        let method = request.method.method()?;
        let error = ControllerError::from(self.local_hold(method).err()?);
        Some(super::error_reply(
            request.request_id,
            error.code(),
            error.to_string(),
        ))
    }

    /// Whether the lease that [`Self::local_hold`] found, which `lease` says, still stands on the
    /// clock now and as its cell publishes it: the end it was found to have has not come, and no
    /// renewal that started another run of the bound and no restrictive change has ended it. Takes
    /// no lock, so it may be asked inside a record's transaction.
    ///
    /// The cell's snapshot is copied out before either clock is read
    /// ([`crate::grants::policy::HeldBound::published`]): loading a cell can allocate and lets go
    /// of a reference, and a clock read before that would be older than the answer it decides.
    /// After the copy it reads the two clocks, raises the floor with the wall reading, and compares.
    pub(crate) fn lease_stands(&self, lease: &LeaseHeld) -> bool {
        let published = lease.bound.as_ref().map(|bound| (bound, bound.published()));
        if lease.end.is_some_and(|end| self.clock.now() >= end) {
            return false;
        }
        published.is_none_or(|(bound, published)| {
            // The continuous clock first and the wall clock after it, as every reader of a bound
            // reads them.
            let now = self.clock.now();
            let utc_ms = self.settled_utc_now();
            bound.stands_in(&published, now, utc_ms) == crate::grants::policy::Stands::Holds
        })
    }

    /// The caller a local request is decided as for pairing and owner confirmation: the host's own
    /// account, limited to the recovery set while the local owner has no live lease.
    ///
    /// The caller carries the questions again, so that the places that record or answer what it asks
    /// decide it at that moment and not only at the door: whether the local owner has no live lease
    /// now ([`Self::local_owner_scope`]), and whether the lease the door found still stands,
    /// neither of which takes a lock. The scope and the lease are first read together, under one
    /// hold of the policy's lock, and the lease stays the caller's: its end and its bound are the
    /// ones the door found.
    pub(crate) fn local_caller(
        self: &Arc<Self>,
        actor_id: &kr_protocol::ids::ActorId,
    ) -> super::net::owner::Caller {
        let (bound, lease) = self.read_local_lease();
        let found = lease.clone();
        let for_the_scope = Arc::downgrade(self);
        let for_the_lease = Arc::downgrade(self);
        super::net::owner::Caller::local(actor_id.clone())
            .confirming_recovery_only(bound == LocalOwnerBound::Closed)
            .asking_again_where_it_stands(move || {
                for_the_scope.upgrade().map_or_else(
                    || super::net::owner::LocalScope {
                        closed: true,
                        held: None,
                        end: None,
                    },
                    |controller| controller.local_owner_scope(&found),
                )
            })
            .asking_again_whether_the_lease_stands(move || {
                for_the_lease
                    .upgrade()
                    .is_some_and(|controller| controller.lease_stands(&lease))
            })
    }

    /// The bound as a worker is told it: the lease's continuous end laid over the machine's own
    /// boot clock, which the worker reads.
    fn protocol_bound(&self, bound: LocalOwnerBound) -> LocalBound {
        match bound {
            LocalOwnerBound::Open => LocalBound::Open,
            LocalOwnerBound::Closed => LocalBound::Closed,
            LocalOwnerBound::Until { continuous, utc_ms } => {
                // The clock the worker reads is read first and the daemon's after it, so a pause
                // between the two readings shortens what is laid over the first and never
                // lengthens it.
                let boot_now = self.shared_clock.boot_elapsed_ms();
                let remaining = continuous.saturating_duration_since(self.clock.now());
                let boot_ms = boot_now
                    .saturating_add(u64::try_from(remaining.as_millis()).unwrap_or(u64::MAX));
                LocalBound::Until {
                    boot_deadline_ms: U64::new(boot_ms),
                    utc_deadline_ms: U64::new(utc_ms),
                }
            }
        }
    }

    /// Tells the worker behind `client` what the local owner may do, and settles: it is told again
    /// until the sequence it acknowledged is the one in force. A worker whose level cannot read the
    /// statement is sent nothing, and its link goes on.
    ///
    /// Returns the sequence the worker acknowledged, or nothing for a worker that cannot be told.
    pub(crate) async fn tell_link(
        &self,
        session_id: SessionId,
        client: &mut BoundLink,
    ) -> Result<Option<u64>> {
        let mut frame = self.local_access_now();
        #[cfg(test)]
        self.after_the_local_access_is_drawn.wait().await;
        loop {
            let ack = match client.announce_local_access(frame).await {
                Ok(ack) => ack,
                Err(kr_ipc::IpcError::NotInLevel(_)) => {
                    self.local_access.note_worker(session_id, false, None);
                    return Ok(None);
                }
                Err(error) => return Err(ControllerError::from(error)),
            };
            let held = ack.sequence.get();
            if held < frame.sequence.get() {
                return Err(ControllerError::supervision(
                    "a worker holds an older statement of what the local owner may do than the \
                     one it was sent",
                ));
            }
            self.local_access
                .note_worker(session_id, true, Some(frame.sequence.get()));
            let now = self.local_access_now();
            if now.sequence == frame.sequence {
                return Ok(Some(held));
            }
            frame = now;
        }
    }

    /// Tells a worker the directory lists, over the daemon's pooled link to it.
    pub(crate) async fn tell_worker(&self, worker: &KnownWorker) -> Result<()> {
        let session_id = worker.descriptor.session_id;
        let mut link = self.worker_client(worker).await?;
        match self.tell_link(session_id, link.client()).await {
            Ok(_) => {
                link.give_back();
                Ok(())
            }
            // The link is dropped, not returned: a failed exchange leaves a stream position
            // nothing knows.
            Err(error) => Err(error),
        }
    }

    /// Tells every worker the directory lists that has not acknowledged the statement in force.
    /// One whose hello has not been read is reached by opening the link, which learns it; one
    /// known to lack the capability is sent nothing.
    pub(crate) async fn tell_workers(&self) {
        let current = self.local_access_now().sequence.get();
        let workers: Vec<KnownWorker> = self.directory.lock().await.iter().cloned().collect();
        for worker in workers {
            let known = self.local_access.worker(worker.descriptor.session_id);
            match known.states {
                Some(false) => continue,
                Some(true) if known.acknowledged >= current => continue,
                _ => {}
            }
            self.local_access.touch(worker.descriptor.session_id);
            let _ =
                tokio::time::timeout(super::workers::WORKER_EXCHANGE, self.tell_worker(&worker))
                    .await;
        }
    }

    /// Whether a worker the directory lists is still owed the statement in force: one that has not
    /// been reached, or has acknowledged an older one. A worker known to lack the capability is
    /// owed nothing.
    pub(crate) async fn workers_owed_the_statement(&self) -> bool {
        let current = self.local_access_now().sequence.get();
        self.directory.lock().await.iter().any(|worker| {
            let known = self.local_access.worker(worker.descriptor.session_id);
            match known.states {
                Some(false) => false,
                Some(true) => known.acknowledged < current,
                None => true,
            }
        })
    }

    /// How long the publisher waits when every worker has the statement in force and nothing
    /// wakes it ([`settled_wait`]).
    fn settled_repeat(&self) -> std::time::Duration {
        // The continuous clock first, then the wall clock: see `protocol_bound`.
        let now = self.clock.now();
        let now_ms = self.settled_utc_now();
        let bound = self
            .policy
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .local_owner_bound(self.local_owner_device(), now, now_ms);
        settled_wait(bound, now, now_ms)
    }

    /// The sessions whose workers cannot be told what the local owner may do, as the registry
    /// stands: every recorded worker that has not been told (one never reached counts as lacking
    /// it), and every claimed or fenced reservation that this run of the daemon did not make,
    /// whose worker may still be alive.
    ///
    /// # Errors
    ///
    /// Returns a registry error when the rows cannot be read.
    pub(crate) fn workers_without_local_enforcement_in(
        &self,
        registry: &crate::registry::Registry,
    ) -> Result<Vec<SessionId>> {
        use crate::registry::LaunchPhase;
        let mut lacking = std::collections::BTreeSet::new();
        for worker in registry.workers()? {
            if self.local_access.worker(worker.session_id).states != Some(true) {
                lacking.insert(worker.session_id);
            }
        }
        for phase in [LaunchPhase::Claimed, LaunchPhase::Fenced] {
            for reservation in registry.reservations_in(phase)? {
                // A reservation fenced before any worker claimed it handed nobody a specification,
                // so there is no worker behind it.
                if phase == LaunchPhase::Fenced && reservation.claimed_key.is_none() {
                    continue;
                }
                if !self.local_access.made_here(reservation.reservation_id) {
                    lacking.insert(reservation.session_id);
                }
            }
        }
        Ok(lacking.into_iter().collect())
    }

    /// Starts the publisher: it tells the workers what the local owner may do whenever the bound
    /// changes or a lease ends, and again every few seconds until each has acknowledged, so a
    /// worker that was away when a frame was sent is told when it can be.
    pub(crate) fn start_local_access_publisher(self: &std::sync::Arc<Self>) {
        let controller = std::sync::Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                let Some(strong) = controller.upgrade() else {
                    return;
                };
                strong.tell_workers().await;
                // The wait is read before the workers are asked, so a lease that ends between the
                // two leaves a worker owed the statement that follows it, and not a long wait that
                // was chosen for a lease that has gone.
                let settled = strong.settled_repeat();
                let repeat = if strong.workers_owed_the_statement().await {
                    REPEAT
                } else {
                    settled
                };
                let wake = std::sync::Arc::clone(&strong.local_access.wake);
                // Not held across the wait: the daemon holds its environment until the last
                // reference to it ends.
                drop(strong);
                let notified = wake.notified();
                tokio::pin!(notified);
                // Registered before the wait, so a wake between the pass above and here is kept.
                notified.as_mut().enable();
                let _ = tokio::time::timeout(repeat, notified).await;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kr_transport::clock::{ContinuousClock as _, ManualClock};

    /// A lease that has not changed is sent again as it was, not converted again: two readings of
    /// two clocks at two moments differ by a millisecond, and a worker takes a lease that ends a
    /// millisecond sooner for one that was cut short and withdraws what its local owner holds.
    #[test]
    fn a_statement_is_converted_once_for_each_answer_of_the_policy() {
        let state = LocalAccessState::default();
        let clock = ManualClock::new();
        let lease = LocalOwnerBound::Until {
            continuous: clock.now(),
            utc_ms: 5,
        };
        let until = |boot_deadline_ms: u64| LocalBound::Until {
            boot_deadline_ms: U64::new(boot_deadline_ms),
            utc_deadline_ms: U64::new(5),
        };
        let first = state.draw(lease, || until(1_000));
        let again = state.draw(lease, || until(1_001));
        assert_eq!(
            again, first,
            "the same lease is the same statement, byte for byte"
        );
        let renewed = state.draw(
            LocalOwnerBound::Until {
                continuous: clock.now(),
                utc_ms: 6,
            },
            || until(2_000),
        );
        assert_eq!(renewed.sequence.get(), first.sequence.get() + 1);
        let closed = state.draw(LocalOwnerBound::Closed, || LocalBound::Closed);
        assert_eq!(closed.sequence.get(), renewed.sequence.get() + 1);
    }

    /// KR-PERF-003: the wait the publisher settles into once every worker has the statement. It is
    /// minutes without a lease; with one it runs to the lease's end, at either of its two ends, and
    /// no later than half a minute on: a worker withdraws what its local owner holds when it is
    /// told the lease has ended, or that another lease is live. This shows that decision alone
    /// ([`settled_wait`]). No case shows the publisher's use of it: the end-to-end cases that
    /// present a short lease to a real worker (`tests/network.rs`) end access by the worker's own
    /// clock, and do not depend on the statement the publisher sends at the lease's end.
    #[test]
    fn kr_perf_003_the_publisher_looks_again_when_the_lease_it_settled_on_ends() {
        use std::time::Duration;
        let clock = ManualClock::new();
        let now = clock.now();
        let at = |seconds: u64| {
            now.checked_add(Duration::from_secs(seconds))
                .expect("a time")
        };
        assert_eq!(settled_wait(LocalOwnerBound::Open, now, 0), SETTLED_REPEAT);
        assert_eq!(
            settled_wait(LocalOwnerBound::Closed, now, 0),
            SETTLED_REPEAT
        );
        let lease = |continuous, utc_ms| LocalOwnerBound::Until { continuous, utc_ms };
        assert_eq!(
            settled_wait(lease(at(3_600), 3_600_000), now, 0),
            LEASE_LOOK,
            "a lease with an hour left is looked at again in half a minute"
        );
        assert_eq!(
            settled_wait(lease(at(10), 3_600_000), now, 0),
            Duration::from_secs(10) + LEASE_END_MARGIN,
            "the end on the continuous clock, when it comes first"
        );
        assert_eq!(
            settled_wait(lease(at(3_600), 7_000), now, 0),
            Duration::from_secs(7) + LEASE_END_MARGIN,
            "and the end in UTC, when it comes first"
        );
        assert_eq!(
            settled_wait(lease(at(10), 10_000), now, 10_000),
            LEASE_END_MARGIN,
            "a lease whose end a clock reads as reached is not looked at in a loop"
        );
    }
}
