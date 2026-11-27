//! Signals to processes and process groups, by a number.
//!
//! [`to_group`] and [`to_process`] are the one place in this crate that sends a signal by a
//! number. Other parts of the product send a signal by a number without them still. Each of the two
//! refuses, before any signal leaves this process, the numbers that its checks name: a number of 1
//! or less, this process's own group, session or parent, and the others that the sentences of
//! [`Reason`] name. A number that passes every check can still name a process or group that the
//! caller does not hold, and the paragraph on what remains says which kinds the checks do not see.
//! A refusal is a value ([`Refused`]), and nothing is sent for it.
//!
//! A target is a signed 32-bit number. The door refuses 0 and every negative number first, before
//! it reads this process's own numbers and before it asks the system anything. A caller that holds
//! a number in another width converts it with `i32::try_from` and does not call the door for a
//! number that has no form there. An `as` cast keeps only the low bits of a wider number, which can
//! name another process; an unsigned 32-bit number above `i32::MAX` becomes a negative one, which
//! the door refuses as too low, and a wider number can become any number, a valid target too.
//!
//! # What holds a check and its send together
//!
//! The door reads this process's group, session and parent, compares the number it was given with
//! them, and then sends. The check is a snapshot, and it holds only while this process leaves its
//! own group and session alone: no thread of it may call `setsid`, `setpgid` or a call like them
//! after the process's first statements. The product has two such calls, each the first work of its
//! process (the worker's start and the daemon's start). They, and every call that looks like one,
//! are listed in `tests/own_group_calls.txt`, and `tests/own_group_calls.rs` fails when a call in
//! the `src` directory of a workspace member outside `tests` (the crates, the companion application
//! and its native crates) has no row, or a row has no call. That list holds names in source. It
//! does not see a call that a dependency makes, a raw system call, a name made from parts or
//! brought in under another name, a call through a pointer, a bare `fork` or `daemon`, the callers
//! of a wrapper, or the order in which calls run: the header of that program names every limit, and
//! a person decides WHEN each call runs.
//!
//! What remains after every check passed, and what the checks do not see:
//!
//! - The target can end, and its number can pass to another process, between the check and the
//!   send.
//! - A number that named nothing when the system was asked can name a thread of this process, or
//!   of another, when the send runs: the system gives out a free number to the next new thread or
//!   process. The question about the thread group does not hold a number, so no check closes this
//!   window. The door narrows it: a number that the question found unused is not sent to at all.
//! - A number that the question found to lead its group can end and be collected, and its number
//!   can be taken by a thread after the system's numbers wrap, which the send then reaches as a
//!   whole process.
//! - The parent's numbers are a snapshot, and the parent can change its own group after they
//!   were read.
//! - The checks name this process's own numbers and its parent's: the group, the session or the
//!   parent of any other ancestor is not compared.
//! - The sentences of a refusal speak of the moment of the reading.
//!
//! The checks are in `checks` and the two raw calls are in `send`. The split is a help to a reader
//! of the code.
//!
//! The `testing` feature reaches the checks with the caller's own numbers given and the send
//! replaced, so that a case can decide each check by values. The feature is a gate and not a
//! guarantee: a caller that builds with it can give invented numbers and any closure, and the door
//! then checks those.

mod checks;
#[cfg(any(target_os = "linux", target_os = "android"))]
mod leader;
mod send;

use std::fmt;

pub use rustix::process::Signal;
pub use send::{to_group, to_process};

pub use crate::refusal::{Reason, Refused, Target};

/// What became of a signal that every check of the door passed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sent {
    /// The system accepted the signal.
    Delivered,
    /// The process or group did not exist any more, so there was nothing to signal.
    Gone,
}

/// Why no signal was sent, or why the system refused the one that was.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SignalError {
    /// A check of the door refused the number, and nothing was sent.
    Refused(Refused),
    /// The check passed, and the system refused the send. A refusal of permission is
    /// [`rustix::io::Errno::PERM`] here, not a refusal of the door.
    Failed(rustix::io::Errno),
}

impl fmt::Display for SignalError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused(refused) => fmt::Display::fmt(refused, formatter),
            Self::Failed(errno) => fmt::Display::fmt(errno, formatter),
        }
    }
}

impl std::error::Error for SignalError {}

/// The checks of the door with the caller's own numbers given and the send replaced, for the cases
/// that decide each check by values.
///
/// This is a gate and not a guarantee: a caller that builds with the feature can give invented
/// numbers and any closure.
#[cfg(feature = "testing")]
pub mod testing {
    pub use super::checks::{
        Leads, to_group_live, to_group_with, to_process_live, to_process_with,
    };
    pub use crate::own_numbers::{Own, Parent};
}
