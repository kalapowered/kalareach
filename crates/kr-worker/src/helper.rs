//! The thread that takes blocking work off the runtime.
//!
//! A call that can wait is made non-blocking and polled under a deadline, or it runs on a thread
//! that is not the caller's, and the caller's wait for it has a bound. This is that thread.

/// The thread that runs the work a caller must not wait for.
#[derive(Debug)]
pub struct Helper;
