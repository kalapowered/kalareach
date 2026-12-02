//! The lock a start of a process takes over its creation call.
//!
//! A descriptor of the worker that is not marked close-on-exec is inherited by any process another
//! thread starts meanwhile, so every start of a process takes this lock for the one call that
//! creates it, and the receipt of a hand-over takes it for its one read. The lock is real on
//! Windows and on Apple systems, where a descriptor is marked in a second call after the call that
//! makes it; elsewhere the kernel marks it in the call itself and the guard is a unit value.
//!
//! The lock is a leaf: its holder takes no other lock of this crate, awaits nothing and closes no
//! descriptor. A caller that cannot take it by its deadline refuses and never waits without a
//! bound; the lock is not fair, and each holder keeps it for one creation call.

use std::marker::PhantomData;
use std::time::{Duration, Instant};

#[cfg(any(windows, target_vendor = "apple"))]
use std::sync::{Mutex, MutexGuard, TryLockError};

/// How long a start waits for the lock before it answers that it timed out, when its own deadline
/// is later.
pub(crate) const START_LOCK_WAIT: Duration = kr_ipc::acp_bounds::Bounds::DEFAULT.start_lock_wait;

/// The pause between two tries, or the time left when that is shorter.
const TRY_PAUSE: Duration = Duration::from_millis(1);

#[cfg(any(windows, target_vendor = "apple"))]
static START: Mutex<()> = Mutex::new(());

/// What a start of a process holds over the call that creates it. It is never `Send`, on any
/// target: a start takes it and drops it in one function and awaits nothing while it holds it.
#[derive(Debug)]
pub(crate) struct StartGuard {
    #[cfg(any(windows, target_vendor = "apple"))]
    _held: MutexGuard<'static, ()>,
    _not_send: PhantomData<*const ()>,
}

/// A guard ends where it is dropped on every target, including those where it holds nothing, so
/// that a start's `drop(guard)` reads the same everywhere.
impl Drop for StartGuard {
    fn drop(&mut self) {}
}

/// The lock was not taken by the deadline.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct TimedOut;

impl StartGuard {
    #[cfg(any(windows, target_vendor = "apple"))]
    fn of(held: MutexGuard<'static, ()>) -> Self {
        Self {
            _held: held,
            _not_send: PhantomData,
        }
    }

    #[cfg(not(any(windows, target_vendor = "apple")))]
    fn unit() -> Self {
        Self {
            _not_send: PhantomData,
        }
    }
}

/// Takes the lock and waits for it without a bound, for a start that only Windows has.
#[cfg(windows)]
pub(crate) fn inheriting() -> StartGuard {
    // A panic under the guard poisons nothing that matters: the lock protects no data.
    StartGuard::of(
        START
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    )
}

/// Takes the lock if no one holds it, and answers `None` when someone does.
#[cfg(any(windows, target_vendor = "apple"))]
fn try_once() -> Option<StartGuard> {
    match START.try_lock() {
        Ok(held) => Some(StartGuard::of(held)),
        Err(TryLockError::Poisoned(poisoned)) => Some(StartGuard::of(poisoned.into_inner())),
        Err(TryLockError::WouldBlock) => None,
    }
}

#[cfg(not(any(windows, target_vendor = "apple")))]
fn try_once() -> Option<StartGuard> {
    Some(StartGuard::unit())
}

/// Counts a caller once, at its first find of the lock held, for a harness.
fn found_held(counted: &mut bool) {
    if !std::mem::replace(counted, true) {
        #[cfg(feature = "testing")]
        BUSY.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Takes the lock, waiting for it no later than `deadline`.
///
/// The deadline is absolute and never restarted. The clock is read before each try and again once
/// the lock is taken: a guard taken after the deadline is let go of and the call answers that it
/// timed out. The wait between tries stands off the executor, which keeps a thread free; the bound
/// is this loop's own deadline.
pub(crate) fn inheriting_by(deadline: Instant) -> Result<StartGuard, TimedOut> {
    let mut counted = false;
    loop {
        if Instant::now() >= deadline {
            return Err(TimedOut);
        }
        if let Some(guard) = try_once() {
            return if Instant::now() < deadline {
                Ok(guard)
            } else {
                Err(TimedOut)
            };
        }
        found_held(&mut counted);
        let pause = deadline
            .saturating_duration_since(Instant::now())
            .min(TRY_PAUSE);
        crate::runtime::off_the_executor(|| std::thread::sleep(pause));
    }
}

/// Takes the lock, waiting for it no later than `deadline` and holding nothing while it waits.
///
/// The rules are those of [`inheriting_by`]; the wait between tries is a timer, not a sleep.
#[cfg(unix)]
pub(crate) async fn inheriting_by_async(
    deadline: tokio::time::Instant,
) -> Result<StartGuard, TimedOut> {
    let mut counted = false;
    loop {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return Err(TimedOut);
        }
        if let Some(guard) = try_once() {
            return if tokio::time::Instant::now() < deadline {
                Ok(guard)
            } else {
                Err(TimedOut)
            };
        }
        found_held(&mut counted);
        tokio::time::sleep_until(deadline.min(now + TRY_PAUSE)).await;
    }
}

/// How many callers have found the lock held, each counted once, for a harness.
#[cfg(feature = "testing")]
static BUSY: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// How many callers have found the lock held so far, each counted once.
#[cfg(feature = "testing")]
pub(crate) fn busy() -> usize {
    BUSY.load(std::sync::atomic::Ordering::SeqCst)
}
