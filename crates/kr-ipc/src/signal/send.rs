//! The two raw sends of this crate's door: a signal to one process group, and a signal to one
//! process, each by a number that the checks of the door have already passed.
//!
//! The wrappers hand the door a closure that makes the call. Nothing else in the product code of
//! this crate sends a signal by a number: a caller reaches these only through [`to_group`] and
//! [`to_process`], and the number that arrives here is above 1.

use rustix::io::Errno;
use rustix::process::{Pid, Signal, kill_process, kill_process_group};

use super::{Sent, SignalError, checks};

/// Sends `signal` to the process group `group`, unless a check of the door refuses the number.
///
/// A caller that holds the number in another width converts it with `i32::try_from` and not with
/// `as`: a cast keeps only the low bits of a wider number, which can name another group.
///
/// # Errors
///
/// [`SignalError::Refused`] when a check refuses `group`, and nothing is sent;
/// [`SignalError::Failed`] when the system refuses the send for a reason other than that the
/// group is gone.
pub fn to_group(group: i32, signal: Signal) -> Result<Sent, SignalError> {
    checks::to_group_live(group, signal, real_group_send)
}

/// Sends `signal` to the process `process`, unless a check of the door refuses the number.
///
/// A caller that holds the number in another width converts it with `i32::try_from` and not with
/// `as`: a cast keeps only the low bits of a wider number, which can name another process.
///
/// # Errors
///
/// [`SignalError::Refused`] when a check refuses `process`, and nothing is sent;
/// [`SignalError::Failed`] when the system refuses the send for a reason other than that the
/// process is gone.
pub fn to_process(process: i32, signal: Signal) -> Result<Sent, SignalError> {
    checks::to_process_live(process, signal, real_process_send)
}

fn real_group_send(number: i32, signal: Signal) -> rustix::io::Result<()> {
    match Pid::from_raw(number) {
        Some(pid) => kill_process_group(pid, signal),
        None => Err(Errno::INVAL),
    }
}

fn real_process_send(number: i32, signal: Signal) -> rustix::io::Result<()> {
    match Pid::from_raw(number) {
        Some(pid) => kill_process(pid, signal),
        None => Err(Errno::INVAL),
    }
}
