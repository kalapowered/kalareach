//! The thread that takes blocking work off the runtime.
//!
//! A call that can wait is made non-blocking and polled under a deadline, or it runs on a thread
//! that is not the caller's, and the caller's wait for it has a bound. This is that thread. A timer
//! is never put around a call that runs on the caller's own thread: the timer cannot fire while the
//! thread is stuck in the call.
//!
//! What a [`Helper`] promises:
//!
//! - **A thread of its own.** One `std::thread` and a queue, as the diagnostics writer has: not a
//!   task of the runtime, and not a thread of the runtime's blocking pool, whose drop waits for
//!   every blocking thread with no bound. The runtime's drop does not wait for it, and it is never
//!   joined. [`Helper::reserve`] starts it when none runs, and a start that fails refuses the
//!   reservation, so a service that can dispose of a payload exists before the payload does. It
//!   ends when no job, reservation or unaccepted result is left, and the decision to end and the
//!   decision to start are made under one lock, so a job never waits in a queue that no thread
//!   runs.
//! - **One job at a time, in order, a bounded number for the whole worker.** [`HELPER_ROOM`] jobs
//!   may be unfinished across every helper that shares one [`Rooms`]. A reservation, a waited
//!   call, a batch of notes and a disposal each hold a room. A room goes back only when the job and
//!   its disposal have ended and any result has been taken or disposed of, never when the caller
//!   leaves. No room free is an answer that nothing is known, at once, with nothing made. A waited
//!   call that finds a disposal ahead of it, or a job whose caller has left, answers the same at
//!   once and queues nothing but its own job, as a disposal with its room; behind a note it waits
//!   within its own deadline.
//! - **The deadline decides who owns a value.** A waited call carries one absolute deadline. The
//!   thread reads the clock and publishes the result under the slot's lock, with no input or output
//!   under it, and only if the caller is still there and the deadline has not passed. Otherwise the
//!   thread drops the value, and the answer is that nothing is known. A caller that leaves, by its
//!   deadline, by cancellation or by dropping its future, never drops a value: one that was
//!   published and not taken goes to the thread as a disposal, with the room the call holds.
//! - **Owned inputs.** A job is a closure that owns what it needs; no guard or borrow crosses.
//! - **The deadline inside the job.** A job that starts after its deadline, or whose caller has
//!   left, does nothing. A job takes a lock with the time that is left and reads the clock again
//!   once it holds the lock ([`Within::locked`]). An effect already in progress is not undone by a
//!   deadline. A deadline bounds ordinary work and not mandatory cleanup: a disposal has no
//!   deadline.
//! - **A late value has an owner.** What a job made after its caller left is dropped by the thread.
//! - **A job that panics is caught.** Its caller is told nothing is known, what it owned is dropped
//!   on the thread, and the next job runs with no new offer. So is a drop that panics, of a job's
//!   input or of a late value: the call's claim on the thread and its room end once, whatever a
//!   destructor does and whatever the failure it raised carries. One limit: the catch around a
//!   whole job on the thread drops the payload of the failure it receives outside any catch, so a
//!   payload whose own drop panics there ends the thread. The catch around each note sits inside a
//!   job and drops its payload there, so a payload whose own drop panics there is stopped by the
//!   thread's catch and ends the rest of a batch of notes with no line in the diagnostics. A later
//!   reservation starts a thread
//!   again and what was queued runs then; if the helper is dropped first, what was queued is
//!   forgotten with its room. Queued disposals belong to the shared state and only the thread runs
//!   them: where no thread can run the queue, the shared state forgets what is queued when it
//!   drops, so the descriptors stay open in the process until it ends and are never closed by the
//!   caller.
//! - **Capacity is reserved before the value exists.** [`Helper::reserve`] comes before the
//!   descriptor or the child it makes room for, so a full helper refuses before anything is made.

use std::any::Any;
use std::collections::VecDeque;
use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use kr_ipc::acp_bounds::Bounds;
use tokio::sync::Notify;
use tokio::time::Instant;

/// How many jobs, in all the helpers of one worker together, may be unfinished.
pub const HELPER_ROOM: usize = Bounds::DEFAULT.helper_room;

/// How long the helper's thread, or a job that ends a process it made late, waits for the kernel
/// to let go of a process it has ended.
#[cfg(unix)]
pub(crate) const COLLECT_WAIT: Duration = Bounds::DEFAULT.collect_wait;

/// What a caller learns of a call that can wait: the answer, or that it does not know.
#[derive(Debug, PartialEq, Eq)]
pub enum Reading<T> {
    /// The call answered by its deadline.
    Known(T),
    /// The call did not answer by its deadline, was refused, or failed.
    Unknown,
}

/// Takes `state`, whose holders never leave it half changed.
fn locked<T>(state: &Mutex<T>) -> MutexGuard<'_, T> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The count of unfinished jobs that every helper of one worker draws on.
#[derive(Debug, Clone)]
pub struct Rooms {
    free: Arc<AtomicUsize>,
}

impl Rooms {
    /// Makes a count of `count` rooms, all free.
    #[must_use]
    pub fn new(count: usize) -> Self {
        Self {
            free: Arc::new(AtomicUsize::new(count)),
        }
    }

    /// How many rooms are free now.
    #[must_use]
    pub fn free(&self) -> usize {
        self.free.load(Ordering::SeqCst)
    }

    /// Takes one room, or none when none is free.
    fn take(&self) -> Option<Room> {
        self.free
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |free| {
                free.checked_sub(1)
            })
            .ok()
            .map(|_| Room {
                free: Arc::clone(&self.free),
            })
    }
}

/// One room taken from the count. It goes back when this is dropped.
#[derive(Debug)]
struct Room {
    free: Arc<AtomicUsize>,
}

impl Drop for Room {
    fn drop(&mut self) {
        self.free.fetch_add(1, Ordering::SeqCst);
    }
}

/// Why a reservation was refused: no room was free, or no thread could be started.
#[derive(Debug, PartialEq, Eq)]
pub struct Refused;

/// A value that stands for something that keeps running, such as a child process, and that no
/// caller may be left to take: the helper's thread ends it before it drops it.
///
/// A value of this kind that its caller does not take, because the caller left by its deadline,
/// by cancellation or by dropping its future, is ended and then dropped on the thread, never on
/// the caller's.
pub trait Ends: Send + 'static {
    /// Ends what the value stands for, and waits no longer than a bound of its own for that to be
    /// done. Called on the helper's thread, once, just before the value is dropped.
    fn end(&mut self);
}

/// A value of a job that ends it when it is dropped untaken. The call hands its caller the value
/// itself, out of this wrapper, so that what the caller takes is never ended.
struct Ending<T: Ends>(Option<T>);

impl<T: Ends> Drop for Ending<T> {
    fn drop(&mut self) {
        if let Some(value) = &mut self.0 {
            value.end();
        }
    }
}

/// A call that failed made nothing, so there is nothing to end.
impl<T: Ends, E: Send + 'static> Ends for Result<T, E> {
    fn end(&mut self) {
        if let Ok(made) = self {
            made.end();
        }
    }
}

/// What a job reads of its caller's deadline.
#[derive(Debug, Clone, Copy)]
pub struct Within {
    deadline: std::time::Instant,
}

impl Within {
    /// The caller's deadline.
    #[cfg(unix)]
    #[must_use]
    pub(crate) const fn deadline(&self) -> std::time::Instant {
        self.deadline
    }

    /// Whether the deadline has passed.
    #[must_use]
    pub fn passed(&self) -> bool {
        std::time::Instant::now() >= self.deadline
    }

    /// How long is left to the deadline, and nothing once it has passed.
    #[must_use]
    pub fn left(&self) -> Duration {
        self.deadline
            .saturating_duration_since(std::time::Instant::now())
    }

    /// Takes a lock with the time left, and answers what `take` took only if the deadline has not
    /// passed once it is held. `take` gets the time left and answers nothing when it cannot take
    /// the lock in it. What `take` took is given up when the deadline passed while it waited.
    pub fn locked<G>(&self, take: impl FnOnce(Duration) -> Option<G>) -> Option<G> {
        let guard = take(self.left())?;
        // The lock was taken at the deadline's edge, perhaps after it: the clock is read again.
        (!self.passed()).then_some(guard)
    }
}

/// What a harness makes a helper's thread do between jobs, and what it reads of the thread.
#[cfg(feature = "testing")]
#[derive(Debug)]
pub struct ThreadFault {
    armed: AtomicBool,
    fired: AtomicBool,
    parks: AtomicUsize,
}

#[cfg(feature = "testing")]
impl ThreadFault {
    /// A fault that is armed: the thread of a helper that holds it fails the next time it looks
    /// for a job, outside any job.
    #[must_use]
    pub fn armed() -> Arc<Self> {
        Arc::new(Self {
            armed: AtomicBool::new(true),
            fired: AtomicBool::new(false),
            parks: AtomicUsize::new(0),
        })
    }

    /// A fault that is not armed: the thread of a helper that holds it does not fail, and the
    /// harness reads how often the thread has waited for work.
    #[must_use]
    pub fn watching() -> Arc<Self> {
        Arc::new(Self {
            armed: AtomicBool::new(false),
            fired: AtomicBool::new(false),
            parks: AtomicUsize::new(0),
        })
    }

    /// Whether the thread has failed.
    #[must_use]
    pub fn fired(&self) -> bool {
        self.fired.load(Ordering::SeqCst)
    }

    /// How many times the thread has begun to wait for work. The count is made under the state's
    /// lock, before the wait gives the lock up: a caller that has seen a count takes the lock only
    /// once the thread is waiting, so what it does next cannot be missed by that wait.
    #[must_use]
    pub fn parks(&self) -> usize {
        self.parks.load(Ordering::SeqCst)
    }

    /// Fails the calling thread when the fault is armed.
    fn trip(&self) {
        if self.armed.load(Ordering::SeqCst) {
            self.fired.store(true, Ordering::SeqCst);
            panic!("the helper's thread was made to fail");
        }
    }

    /// Counts a wait for work, which the thread is about to begin under the state's lock.
    fn park(&self) {
        self.parks.fetch_add(1, Ordering::SeqCst);
    }
}

/// What a harness runs on the helper's thread before a disposal's payload is dropped.
#[cfg(feature = "testing")]
type DisposalSeam = Arc<dyn Fn(&(dyn Any + Send)) + Send + Sync>;

/// What a harness changes of a helper.
#[cfg(feature = "testing")]
#[derive(Default)]
struct Seams {
    /// No thread can be started.
    fail_start: bool,
    /// Called on the thread with each disposal's payload, before it is dropped.
    disposal: Option<DisposalSeam>,
    /// The thread fails between jobs, or is only watched.
    fault: Option<Arc<ThreadFault>>,
}

/// What a job is, as far as a call that is offered behind it needs to know.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// A call that a caller waits for.
    Waited,
    /// A batch of notes, which nobody waits for.
    Note,
    /// A payload to drop, whose drop may wait.
    Dispose,
}

/// A queued job's kind, and whether its caller has left.
struct Meta {
    kind: Kind,
    left: Option<Arc<AtomicBool>>,
}

impl Meta {
    /// Whether a waited call offered behind this job is refused at once.
    fn refuses_a_waited_call(&self) -> bool {
        match self.kind {
            Kind::Dispose => true,
            Kind::Waited => self
                .left
                .as_ref()
                .is_some_and(|left| left.load(Ordering::SeqCst)),
            Kind::Note => false,
        }
    }
}

/// What the thread runs for a job, given the shared state.
type Run = Box<dyn FnOnce(&Shared) + Send>;

struct Entry {
    meta: Meta,
    run: Run,
}

/// What the helper's thread and its callers share, behind one lock.
#[derive(Default)]
struct State {
    /// The jobs that wait for the thread, oldest first.
    queue: VecDeque<Entry>,
    /// Whether a thread is running: from the moment it is started until it has decided to end.
    running: bool,
    /// Rooms taken by [`Helper::reserve`] and not yet used or given back.
    reservations: usize,
    /// Waited calls whose result has not yet been taken or disposed of.
    unaccepted: usize,
    /// The job the thread runs now.
    in_flight: Option<Meta>,
}

impl State {
    /// Whether a waited call offered now finds a job ahead of it that refuses it.
    fn refuses_a_waited_call(&self) -> bool {
        self.in_flight
            .iter()
            .chain(self.queue.iter().map(|entry| &entry.meta))
            .any(Meta::refuses_a_waited_call)
    }
}

/// The notes offered and not yet run.
#[derive(Default)]
struct Notes {
    pending: Vec<Box<dyn FnOnce() + Send>>,
    /// Whether a job that will run them is queued.
    offered: bool,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    rooms: Rooms,
    /// A leaf lock: nothing is taken while it is held but the state's lock, in that order.
    notes: Mutex<Notes>,
    #[cfg(feature = "testing")]
    seams: Seams,
}

impl Shared {
    fn new(rooms: &Rooms, #[cfg(feature = "testing")] seams: Seams) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::default(),
            wake: Condvar::new(),
            rooms: rooms.clone(),
            notes: Mutex::default(),
            #[cfg(feature = "testing")]
            seams,
        })
    }

    /// Takes a room and has a thread ready.
    fn reserve(self: &Arc<Self>) -> Result<Reservation, Refused> {
        let room = self.rooms.take().ok_or(Refused)?;
        let mut state = locked(&self.state);
        self.start_thread(&mut state)?;
        state.reservations += 1;
        drop(state);
        Ok(Reservation {
            shared: Arc::clone(self),
            room: Some(room),
        })
    }

    /// Starts the thread when none runs. The caller holds the state's lock, so the thread cannot
    /// look at the queue before `running` says it exists.
    fn start_thread(self: &Arc<Self>, state: &mut State) -> Result<(), Refused> {
        if state.running {
            return Ok(());
        }
        #[cfg(feature = "testing")]
        if self.seams.fail_start {
            return Err(Refused);
        }
        let shared = Arc::clone(self);
        std::thread::Builder::new()
            .name("kr-worker-helper".to_owned())
            .spawn(move || run_thread(&shared))
            .map_err(|_| Refused)?;
        state.running = true;
        Ok(())
    }

    /// Queues a waited call's job in the room a reservation held, and answers the caller's side of
    /// the call. A job that is refused is queued as a disposal with that room instead, and the
    /// answer is `None`: the caller never drops what the job owns. The count of reservations and
    /// the queue change in one step, so the thread cannot end between the two.
    fn offer_waited<T: Send + 'static>(
        self: &Arc<Self>,
        room: Room,
        deadline: Instant,
        job: impl FnOnce(Within) -> T + Send + 'static,
    ) -> Option<Departure<T>> {
        let mut state = locked(&self.state);
        state.reservations -= 1;
        if state.refuses_a_waited_call() {
            state.queue.push_back(Entry {
                meta: Meta {
                    kind: Kind::Dispose,
                    left: None,
                },
                run: disposal(Box::new(job), Some(room)),
            });
            drop(state);
            self.wake.notify_all();
            return None;
        }
        let slot = Arc::new(Slot {
            state: Mutex::new(SlotState::Waiting),
            room: Mutex::new(Some(room)),
            answered: Notify::new(),
        });
        let left = Arc::new(AtomicBool::new(false));
        state.unaccepted += 1;
        let queued = Arc::clone(&slot);
        let departed = Arc::clone(&left);
        let deadline_std = deadline.into_std();
        state.queue.push_back(Entry {
            meta: Meta {
                kind: Kind::Waited,
                left: Some(Arc::clone(&left)),
            },
            run: Box::new(move |shared: &Shared| {
                run_waited(shared, &queued, &departed, deadline_std, job);
            }),
        });
        drop(state);
        self.wake.notify_all();
        Some(Departure {
            shared: Arc::clone(self),
            slot,
            left,
        })
    }

    /// Ends one waited call's claim on the thread: its result was taken or disposed of.
    fn resolve_unaccepted(&self) {
        locked(&self.state).unaccepted -= 1;
        self.wake.notify_all();
    }

    /// Queues the disposal of a published value that its caller left, and ends that call's claim,
    /// in one step, so the thread cannot end between the two.
    fn dispose_published(&self, payload: Box<dyn Any + Send>, room: Option<Room>) {
        let mut state = locked(&self.state);
        state.unaccepted -= 1;
        state.queue.push_back(Entry {
            meta: Meta {
                kind: Kind::Dispose,
                left: None,
            },
            run: disposal(payload, room),
        });
        drop(state);
        self.wake.notify_all();
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        // Only the helper's thread runs what is queued. When the last holder lets go with jobs
        // still queued, no thread can run them, and dropping them here would close descriptors on
        // whatever thread is the last holder's: they are forgotten, and stay open in the process
        // until it ends.
        let state = self.state.get_mut().unwrap_or_else(PoisonError::into_inner);
        for entry in state.queue.drain(..) {
            std::mem::forget(entry);
        }
    }
}

/// What the thread does when it ends, however it ends.
struct ThreadEnd<'a> {
    shared: &'a Shared,
    /// Whether the thread decided to end under the state's lock and said so there.
    decided: bool,
}

impl Drop for ThreadEnd<'_> {
    fn drop(&mut self) {
        if !self.decided {
            let mut state = locked(&self.shared.state);
            state.running = false;
            state.in_flight = None;
        }
    }
}

/// The helper's thread: takes the oldest job, runs it, and ends when nothing is left to do.
fn run_thread(shared: &Shared) {
    let mut end = ThreadEnd {
        shared,
        decided: false,
    };
    loop {
        #[cfg(feature = "testing")]
        if let Some(fault) = &shared.seams.fault {
            fault.trip();
        }
        let run = {
            let mut state = locked(&shared.state);
            loop {
                if let Some(Entry { meta, run }) = state.queue.pop_front() {
                    state.in_flight = Some(meta);
                    break run;
                }
                if state.reservations == 0 && state.unaccepted == 0 {
                    state.running = false;
                    end.decided = true;
                    return;
                }
                #[cfg(feature = "testing")]
                if let Some(fault) = &shared.seams.fault {
                    fault.park();
                }
                state = shared
                    .wake
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        };
        // A job that panics is dropped here, with what it owned, on this thread.
        let _ = catch_unwind(AssertUnwindSafe(|| run(shared)));
        locked(&shared.state).in_flight = None;
    }
}

/// The job that drops `payload` on the thread, and gives the room back once it has.
fn disposal(payload: Box<dyn Any + Send>, room: Option<Room>) -> Run {
    Box::new(move |shared: &Shared| {
        #[cfg(feature = "testing")]
        if let Some(seam) = &shared.seams.disposal {
            seam(&*payload);
        }
        #[cfg(not(feature = "testing"))]
        let _ = shared;
        drop(payload);
        drop(room);
    })
}

/// A room that a caller holds before the value it will hand over exists.
pub struct Reservation {
    shared: Arc<Shared>,
    /// Gone once the reservation has been used.
    room: Option<Room>,
}

impl std::fmt::Debug for Reservation {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Reservation")
            .finish_non_exhaustive()
    }
}

impl Reservation {
    /// Runs `job` on the helper's thread and waits for its answer until `deadline`.
    ///
    /// The job is queued when this is called, not when the answer is first polled, so a caller
    /// that drops the answer's future leaves the job to the thread. A job that a disposal or a job
    /// whose caller has left refuses goes to the thread as a disposal, with the room the call holds.
    /// The answer is that nothing is known when the caller leaves first, when the job is refused, or
    /// when the job fails. The job's inputs and its value are never dropped by the caller.
    pub fn call<T: Send + 'static>(
        mut self,
        deadline: Instant,
        job: impl FnOnce(Within) -> T + Send + 'static,
    ) -> impl Future<Output = Reading<T>> {
        let departure = self
            .room
            .take()
            .and_then(|room| self.shared.offer_waited(room, deadline, job));
        async move {
            match departure {
                Some(mut departure) => departure.answer(deadline).await,
                None => Reading::Unknown,
            }
        }
    }

    /// Runs `job` as [`Reservation::call`] does, for a job whose value stands for something that
    /// keeps running. A value that no caller takes is ended by the thread, with [`Ends::end`], just
    /// before the thread drops it.
    pub fn call_ending<T: Ends>(
        self,
        deadline: Instant,
        job: impl FnOnce(Within) -> T + Send + 'static,
    ) -> impl Future<Output = Reading<T>> {
        let call = self.call(deadline, move |within| Ending(Some(job(within))));
        async move {
            match call.await {
                Reading::Known(mut taken) => {
                    taken.0.take().map_or(Reading::Unknown, Reading::Known)
                }
                Reading::Unknown => Reading::Unknown,
            }
        }
    }

    /// Hands `payload` to the helper's thread, which drops it. The room goes back once it is
    /// dropped. The caller never waits for the drop.
    pub fn dispose(self, payload: Box<dyn Any + Send>) {
        self.enqueue(Kind::Dispose, |room| disposal(payload, Some(room)));
    }

    /// Queues the job that `make` builds from the room, and ends the reservation.
    fn enqueue(mut self, kind: Kind, make: impl FnOnce(Room) -> Run) {
        let Some(room) = self.room.take() else {
            return;
        };
        let run = make(room);
        let mut state = locked(&self.shared.state);
        state.reservations -= 1;
        state.queue.push_back(Entry {
            meta: Meta { kind, left: None },
            run,
        });
        drop(state);
        self.shared.wake.notify_all();
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        // A reservation that was not used ends, and its room goes back with this value.
        if self.room.is_some() {
            locked(&self.shared.state).reservations -= 1;
            self.shared.wake.notify_all();
        }
    }
}

/// Where a waited call's answer is put, and who owns it.
struct Slot<T> {
    state: Mutex<SlotState<T>>,
    /// The room the call holds until its result is taken or disposed of.
    room: Mutex<Option<Room>>,
    /// Told when the thread has published or closed the slot.
    answered: Notify,
}

enum SlotState<T> {
    /// The job is queued or running and its caller is waiting.
    Waiting,
    /// The job's value is here and its caller has not taken it.
    Published(T),
    /// The caller left before the job ended.
    Abandoned,
    /// The value was taken, or there is none and nobody is left to take it.
    Closed,
}

impl<T> Slot<T> {
    /// Ends the call: gives its claim on the thread and its room back.
    fn finish(&self, shared: &Shared) {
        let room = locked(&self.room).take();
        shared.resolve_unaccepted();
        drop(room);
    }
}

/// Runs `work` and answers what it made, or nothing when it failed. What it failed with is dropped
/// here, inside a catch of its own: a payload whose drop fails cannot leave this call. The payload
/// of that second failure is leaked, because dropping it could fail again without end.
fn caught<T>(work: impl FnOnce() -> T) -> Option<T> {
    match catch_unwind(AssertUnwindSafe(work)) {
        Ok(made) => Some(made),
        Err(payload) => {
            if let Err(again) = catch_unwind(AssertUnwindSafe(move || drop(payload))) {
                std::mem::forget(again);
            }
            None
        }
    }
}

/// Runs a waited job on the thread, and decides who owns its value.
///
/// `left` is the flag a call offered behind this job reads. It is set before the thread drops what
/// the caller will not take, because that drop may wait and the caller can be told that nothing is
/// known before it ends.
fn run_waited<T: Send + 'static>(
    shared: &Shared,
    slot: &Slot<T>,
    left: &AtomicBool,
    deadline: std::time::Instant,
    job: impl FnOnce(Within) -> T,
) {
    let abandoned = matches!(*locked(&slot.state), SlotState::Abandoned);
    let value = if abandoned || std::time::Instant::now() >= deadline {
        // Nothing is done after the deadline, and what the job owns is dropped here. A drop that
        // fails is caught, so that the call below is settled whatever a destructor does.
        left.store(true, Ordering::SeqCst);
        caught(|| drop(job));
        None
    } else {
        caught(|| job(Within { deadline }))
    };
    let mut state = locked(&slot.state);
    let caller_present = matches!(*state, SlotState::Waiting);
    // The clock is read under the slot's lock, so the caller's departure and this decision cannot
    // both think they came first.
    let in_time = std::time::Instant::now() < deadline;
    let value = match (caller_present && in_time, value) {
        (true, Some(value)) => {
            *state = SlotState::Published(value);
            drop(state);
            slot.answered.notify_one();
            return;
        }
        (_, value) => value,
    };
    // Set under the slot's lock, before the slot is closed: a caller that finds it closed has
    // found `left` set.
    if value.is_some() {
        left.store(true, Ordering::SeqCst);
    }
    *state = SlotState::Closed;
    drop(state);
    // A drop that fails is caught: the call's claim on the thread and its room end exactly once.
    caught(|| drop(value));
    slot.finish(shared);
    slot.answered.notify_one();
}

/// A waited call's caller, which owns nothing of the value and never drops one.
struct Departure<T: Send + 'static> {
    shared: Arc<Shared>,
    slot: Arc<Slot<T>>,
    left: Arc<AtomicBool>,
}

impl<T: Send + 'static> Departure<T> {
    /// Waits for the answer until `deadline`, and takes the value if it is there.
    async fn answer(&mut self, deadline: Instant) -> Reading<T> {
        // The timer alone does not decide: the slot does, below, under its lock.
        let _ = tokio::time::timeout_at(deadline, self.slot.answered.notified()).await;
        let mut state = locked(&self.slot.state);
        match std::mem::replace(&mut *state, SlotState::Closed) {
            SlotState::Published(value) => {
                drop(state);
                self.slot.finish(&self.shared);
                Reading::Known(value)
            }
            SlotState::Waiting | SlotState::Abandoned => {
                *state = SlotState::Abandoned;
                self.left.store(true, Ordering::SeqCst);
                Reading::Unknown
            }
            SlotState::Closed => Reading::Unknown,
        }
    }
}

impl<T: Send + 'static> Drop for Departure<T> {
    fn drop(&mut self) {
        let mut state = locked(&self.slot.state);
        match std::mem::replace(&mut *state, SlotState::Closed) {
            SlotState::Waiting | SlotState::Abandoned => {
                *state = SlotState::Abandoned;
                self.left.store(true, Ordering::SeqCst);
            }
            SlotState::Published(value) => {
                // Published and not taken: the value goes to the thread to be dropped, with the
                // room the call holds, and never drops here.
                drop(state);
                self.left.store(true, Ordering::SeqCst);
                let room = locked(&self.slot.room).take();
                self.shared.dispose_published(Box::new(value), room);
            }
            SlotState::Closed => {}
        }
    }
}

/// The thread that runs the work a caller must not wait for.
pub struct Helper {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for Helper {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Helper").finish_non_exhaustive()
    }
}

impl Helper {
    /// Makes a helper that draws its rooms from `rooms`. No thread starts before the first
    /// reservation.
    #[must_use]
    pub fn new(rooms: &Rooms) -> Self {
        Self {
            shared: Shared::new(
                rooms,
                #[cfg(feature = "testing")]
                Seams::default(),
            ),
        }
    }

    /// Makes a helper whose thread cannot be started.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn with_failing_start(rooms: &Rooms) -> Self {
        Self {
            shared: Shared::new(
                rooms,
                Seams {
                    fail_start: true,
                    ..Seams::default()
                },
            ),
        }
    }

    /// Makes a helper that calls `seam` on its thread, with the payload of each disposal, before
    /// the payload is dropped.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn with_disposal_seam(
        rooms: &Rooms,
        seam: impl Fn(&(dyn Any + Send)) + Send + Sync + 'static,
    ) -> Self {
        Self {
            shared: Shared::new(
                rooms,
                Seams {
                    disposal: Some(Arc::new(seam)),
                    ..Seams::default()
                },
            ),
        }
    }

    /// Makes a helper whose thread fails as `fault` says.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn with_thread_fault(rooms: &Rooms, fault: Arc<ThreadFault>) -> Self {
        Self {
            shared: Shared::new(
                rooms,
                Seams {
                    fault: Some(fault),
                    ..Seams::default()
                },
            ),
        }
    }

    /// Takes one room and has a thread ready, before the caller makes what it will hand over.
    ///
    /// # Errors
    ///
    /// Returns [`Refused`] when no room is free or no thread can be started. Nothing is held then.
    pub fn reserve(&self) -> Result<Reservation, Refused> {
        self.shared.reserve()
    }

    /// Runs `job` on the helper's thread and waits for its answer until `deadline`: the answer, or
    /// that it is not known. The room is taken and the job queued when this is called. A call that
    /// finds no room, or no thread that can be started, answers at once and drops `job` on the
    /// caller's thread, because nothing is there to give it to: a caller that has an input to
    /// protect reserves first, then makes the input and calls [`Reservation::call`], whose refused
    /// job goes to the thread.
    pub fn call<T: Send + 'static>(
        &self,
        deadline: Instant,
        job: impl FnOnce(Within) -> T + Send + 'static,
    ) -> impl Future<Output = Reading<T>> {
        let call = self
            .reserve()
            .ok()
            .map(|reservation| reservation.call(deadline, job));
        async move {
            match call {
                Some(call) => call.await,
                None => Reading::Unknown,
            }
        }
    }

    /// Hands `note` to the helper's thread, which runs it with the other notes pending, and never
    /// waits for it. The first note offers one job in one room and the rest join its batch, so a
    /// burst of notes takes one room and none is dropped. A note that finds no room and no batch
    /// queued is dropped, with one line in the diagnostics.
    pub fn note(&self, note: impl FnOnce() + Send + 'static) {
        let mut notes = locked(&self.shared.notes);
        notes.pending.push(Box::new(note));
        if notes.offered {
            return;
        }
        match self.reserve() {
            Ok(reservation) => {
                notes.offered = true;
                reservation.enqueue(Kind::Note, |room| {
                    Box::new(move |shared: &Shared| {
                        let batch = {
                            let mut notes = locked(&shared.notes);
                            notes.offered = false;
                            std::mem::take(&mut notes.pending)
                        };
                        for note in batch {
                            let _ = catch_unwind(AssertUnwindSafe(note));
                        }
                        drop(room);
                    })
                });
            }
            Err(Refused) => {
                let dropped = notes.pending.pop();
                drop(notes);
                crate::diagnostics::tell(format_args!(
                    "a note for the session was dropped: the helper has no room for it"
                ));
                drop(dropped);
            }
        }
    }
}
