//! The lock a start of a process takes over its creation call.

use std::marker::PhantomData;
use std::time::Instant;

/// What a start of a process holds over the call that creates it. It is never `Send`, on any
/// target: a start takes it and drops it in one function and awaits nothing while it holds it.
#[cfg_attr(
    not(feature = "testing"),
    expect(dead_code, reason = "no start of a process takes the lock yet")
)]
pub(crate) struct StartGuard {
    _not_send: PhantomData<*const ()>,
}

/// The lock was not taken by the deadline.
#[cfg_attr(
    not(feature = "testing"),
    expect(dead_code, reason = "no start of a process takes the lock yet")
)]
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct TimedOut;

#[cfg_attr(
    not(feature = "testing"),
    expect(dead_code, reason = "no start of a process takes the lock yet")
)]
impl StartGuard {
    fn held() -> Self {
        Self {
            _not_send: PhantomData,
        }
    }
}

/// Takes the lock and waits for it without a bound, for a start that only Windows has.
#[cfg(windows)]
#[expect(dead_code, reason = "no start of a process takes the lock yet")]
pub(crate) fn inheriting() -> StartGuard {
    StartGuard::held()
}

/// Takes the lock, waiting for it no later than `deadline`.
#[cfg_attr(
    not(feature = "testing"),
    expect(dead_code, reason = "no start of a process takes the lock yet")
)]
pub(crate) fn inheriting_by(deadline: Instant) -> Result<StartGuard, TimedOut> {
    let _ = deadline;
    Ok(StartGuard::held())
}

/// Takes the lock, waiting for it no later than `deadline` and holding nothing while it waits.
#[expect(dead_code, reason = "no start of a process takes the lock yet")]
pub(crate) async fn inheriting_by_async(
    deadline: tokio::time::Instant,
) -> Result<StartGuard, TimedOut> {
    let _ = deadline;
    Ok(StartGuard::held())
}

/// How many callers have found the lock held, each counted once, for a harness.
#[cfg(feature = "testing")]
static BUSY: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// How many callers have found the lock held so far, each counted once.
#[cfg(feature = "testing")]
pub(crate) fn busy() -> usize {
    BUSY.load(std::sync::atomic::Ordering::SeqCst)
}
