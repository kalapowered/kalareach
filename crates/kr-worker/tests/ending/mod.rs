//! A process a Windows case starts is ended when the case ends, however it ends.
//!
//! A case that makes a process and ends it on its last line leaves the process running when an
//! assertion before that line fails: a `ping` that waits for minutes outlives the test binary, and
//! the next run finds it still there. A process that is not in a job of its own, which is the point
//! of the cases that start one outside the session's job, is ended by nothing else.
//!
//! The guard names the process by its identity, the number the system gave it and the time the
//! system says it was created, and ends it by that identity: a number that has passed to another
//! process since is never signalled. A case that also keeps a handle on the process declares the
//! guard after the handle, so that the process is ended while the handle still pins its number;
//! a guard that is returned together with the handle comes first in the pair, so that it runs
//! first when the pair is dropped as one value.

#![allow(
    dead_code,
    reason = "each test binary compiles the whole module and uses the part of it that suite needs"
)]

use kr_ipc::identity::{Stop, process_start_identity, stop_process};
use kr_protocol::identity::ProcessStartIdentity;

/// A process this test made, ended by its identity when this is dropped.
///
/// A process that has ended by then is not an error, and neither is one that the system refuses to
/// end: a drop that panicked while a failed case unwinds would end the whole test binary.
#[derive(Debug)]
pub struct EndedOnDrop(ProcessStartIdentity);

impl EndedOnDrop {
    /// Names the process `identity` stands for.
    pub const fn named(identity: ProcessStartIdentity) -> Self {
        Self(identity)
    }

    /// Reads the identity of the process `pid`, which the caller holds a handle on, so that the
    /// number cannot have passed to another process.
    ///
    /// The error is a sentence, for a callback that refuses a start by one.
    pub fn of(pid: u32) -> Result<Self, String> {
        process_start_identity(pid)
            .map(Self::named)
            .map_err(|error| format!("its start could not be read: {error}"))
    }

    /// The identity this ends.
    pub const fn identity(&self) -> &ProcessStartIdentity {
        &self.0
    }
}

impl Drop for EndedOnDrop {
    fn drop(&mut self) {
        let _ = stop_process(&self.0, Stop::Kill);
    }
}
