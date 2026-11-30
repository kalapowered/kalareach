//! The closed list of operations that go through the helper.
//!
//! Each is a function that returns a job: a closure that owns its inputs and takes the caller's
//! deadline, for [`crate::helper::Helper`] to run on its thread. A job reads the clock when it
//! starts and does nothing after the deadline; it takes each lock with the time that is left and
//! reads the clock again once it holds the lock; and it starts no further effect after the
//! deadline. What a job makes that its caller no longer waits for has an owner that ends it, named
//! with each operation. A disposal is the helper's own, [`crate::helper::Reservation::dispose`].
//!
//! A job here answers whether its deadline had not passed when it began.

use crate::helper::Within;

/// Makes the private folder of an admission, writes its files and reads the launcher's identity.
/// It can wait on the file system. What it makes late is removed by its recorded path.
#[expect(
    dead_code,
    reason = "the admission of a launcher presses its folder through the helper"
)]
pub(crate) fn press() -> impl FnOnce(Within) -> bool + Send + 'static {
    |within| !within.passed()
}

/// Checks an image against the hash it is expected to have. It reads files. It leaves nothing
/// behind.
#[expect(
    dead_code,
    reason = "the admission of a launcher checks its image through the helper"
)]
pub(crate) fn verify() -> impl FnOnce(Within) -> bool + Send + 'static {
    |within| !within.passed()
}

/// Copies an image and hashes the copy. It can wait on the file system. The temporary file it
/// makes late is removed by the name it made.
#[expect(
    dead_code,
    reason = "the admission of a launcher copies its image through the helper"
)]
pub(crate) fn copy() -> impl FnOnce(Within) -> bool + Send + 'static {
    |within| !within.passed()
}

/// Reads a process's lineage, checks its image and reads its control group. It reads from the
/// kernel and from files. It leaves nothing behind.
#[expect(
    dead_code,
    reason = "the launcher's gated child is placed through the helper"
)]
pub(crate) fn lineage() -> impl FnOnce(Within) -> bool + Send + 'static {
    |within| !within.passed()
}

/// Takes the session's lock and records a root in it. It can wait for the lock. The root it
/// inserts late is ended by the closure that owns the run and retired by the daemon.
#[expect(
    dead_code,
    reason = "the run records its agent's root through the helper"
)]
pub(crate) fn record() -> impl FnOnce(Within) -> bool + Send + 'static {
    |within| !within.passed()
}

/// Takes the session's lock and reads what runs below the agent. It can wait for the lock.
#[expect(
    dead_code,
    reason = "the run's ending reads what runs below the agent through the helper"
)]
pub(crate) fn below() -> impl FnOnce(Within) -> bool + Send + 'static {
    |within| !within.passed()
}

/// Takes the session's lock and reads whether a process has left. It can wait for the lock.
#[expect(
    dead_code,
    reason = "the run's ending asks whether a process has left through the helper"
)]
pub(crate) fn left() -> impl FnOnce(Within) -> bool + Send + 'static {
    |within| !within.passed()
}

/// Takes the session's lock and retires the run's backend. It can wait for the lock.
#[expect(
    dead_code,
    reason = "the run's ending retires its backend through the helper"
)]
pub(crate) fn retired() -> impl FnOnce(Within) -> bool + Send + 'static {
    |within| !within.passed()
}

/// Starts the agent's process under the lock that keeps a start from inheriting a descriptor, and
/// reads its identity. The exec can wait. The child it makes late is ended by its handle and
/// collected by the closure that made it.
#[expect(
    dead_code,
    reason = "a creation starts its process through its own helper"
)]
pub(crate) fn create() -> impl FnOnce(Within) -> bool + Send + 'static {
    |within| !within.passed()
}

/// Notes that the ending forced a process. Nobody waits for a note.
#[expect(
    dead_code,
    reason = "the run's ending notes a forced process through the helper"
)]
pub(crate) fn forced() -> impl FnOnce() + Send + 'static {
    || {}
}

/// Notes that the ending could not signal a process. Nobody waits for a note.
#[expect(
    dead_code,
    reason = "the run's ending notes an unsignalled process through the helper"
)]
pub(crate) fn unsignalled() -> impl FnOnce() + Send + 'static {
    || {}
}
