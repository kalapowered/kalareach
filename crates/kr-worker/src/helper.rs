//! The thread that takes blocking work off the runtime.
//!
//! A call that can wait is made non-blocking and polled under a deadline, or it runs on a thread
//! that is not the caller's, and the caller's wait for it has a bound. This is that thread.

use std::any::Any;
use std::future::Future;
use std::sync::Arc;
#[cfg(feature = "testing")]
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::time::Instant;

/// How many jobs, in all the helpers of one worker together, may be unfinished.
pub const HELPER_ROOM: usize = 3;

/// What a caller learns of a call that can wait: the answer, or that it does not know.
#[derive(Debug, PartialEq, Eq)]
pub enum Reading<T> {
    /// The call answered by its deadline.
    Known(T),
    /// The call did not answer by its deadline, was refused, or failed.
    Unknown,
}

/// The count of unfinished jobs that every helper of one worker draws on.
#[derive(Debug, Clone)]
pub struct Rooms;

impl Rooms {
    /// Makes a count of `count` rooms, all free.
    #[must_use]
    pub fn new(_count: usize) -> Self {
        Self
    }

    /// How many rooms are free now.
    #[must_use]
    pub fn free(&self) -> usize {
        0
    }
}

/// Why a reservation was refused: no room was free, or no thread could be started.
#[derive(Debug, PartialEq, Eq)]
pub struct Refused;

/// What a job reads of its caller's deadline.
#[derive(Debug, Clone, Copy)]
pub struct Within;

impl Within {
    /// Whether the deadline has passed.
    #[must_use]
    pub fn passed(&self) -> bool {
        true
    }

    /// How long is left to the deadline, and nothing once it has passed.
    #[must_use]
    pub fn left(&self) -> Duration {
        Duration::ZERO
    }

    /// Takes a lock with the time left, and answers what `take` took only if the deadline has not
    /// passed once it is held. `take` gets the time left and answers nothing when it cannot take
    /// the lock in it.
    pub fn locked<G>(&self, take: impl FnOnce(Duration) -> Option<G>) -> Option<G> {
        let _ = take;
        None
    }
}

/// A room that a caller holds before the value it will hand over exists.
#[derive(Debug)]
pub struct Reservation;

impl Reservation {
    /// Runs `job` on the helper's thread and waits for its answer until `deadline`.
    pub async fn call<T: Send + 'static>(
        self,
        deadline: Instant,
        job: impl FnOnce(Within) -> T + Send + 'static,
    ) -> Reading<T> {
        let _ = (deadline, job);
        Reading::Unknown
    }

    /// Hands `payload` to the helper's thread, which drops it. The room goes back once it is
    /// dropped.
    pub fn dispose(self, payload: Box<dyn Any + Send>) {
        drop(payload);
    }
}

/// What a harness makes a helper's thread do between jobs.
#[cfg(feature = "testing")]
#[derive(Debug, Default)]
pub struct ThreadFault {
    fired: AtomicBool,
}

#[cfg(feature = "testing")]
impl ThreadFault {
    /// A fault that is armed: the thread of a helper that holds it fails the next time it looks
    /// for a job, outside any job.
    #[must_use]
    pub fn armed() -> Arc<Self> {
        Arc::new(Self {
            fired: AtomicBool::new(false),
        })
    }

    /// Whether the thread has failed.
    #[must_use]
    pub fn fired(&self) -> bool {
        self.fired.load(Ordering::SeqCst)
    }
}

/// The thread that runs the work a caller must not wait for.
#[derive(Debug)]
pub struct Helper {
    shared: Arc<()>,
}

impl Helper {
    /// Makes a helper that draws its rooms from `rooms`. No thread starts before the first
    /// reservation.
    #[must_use]
    pub fn new(_rooms: &Rooms) -> Self {
        Self {
            shared: Arc::new(()),
        }
    }

    /// Makes a helper whose thread cannot be started.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn with_failing_start(rooms: &Rooms) -> Self {
        Self::new(rooms)
    }

    /// Makes a helper that calls `seam` on its thread, with the payload of each disposal, before
    /// the payload is dropped.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn with_disposal_seam(
        rooms: &Rooms,
        seam: impl Fn(&(dyn Any + Send)) + Send + Sync + 'static,
    ) -> Self {
        let _ = seam;
        Self::new(rooms)
    }

    /// Makes a helper whose thread fails as `fault` says.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn with_thread_fault(rooms: &Rooms, fault: Arc<ThreadFault>) -> Self {
        let _ = fault;
        Self::new(rooms)
    }

    /// Takes one room and has a thread ready, before the caller makes what it will hand over.
    ///
    /// # Errors
    ///
    /// Returns [`Refused`] when no room is free or no thread can be started. Nothing is held then.
    pub fn reserve(&self) -> Result<Reservation, Refused> {
        let _ = &self.shared;
        Err(Refused)
    }

    /// Runs `job` on the helper's thread and waits for its answer until `deadline`: the answer, or
    /// that it is not known.
    pub fn call<T: Send + 'static>(
        &self,
        deadline: Instant,
        job: impl FnOnce(Within) -> T + Send + 'static,
    ) -> impl Future<Output = Reading<T>> {
        let _ = (deadline, job);
        std::future::ready(Reading::Unknown)
    }

    /// Hands `note` to the helper's thread, which runs it with the other notes pending, and never
    /// waits for it.
    pub fn note(&self, note: impl FnOnce() + Send + 'static) {
        drop(note);
    }
}
