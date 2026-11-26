//! The checks of the door, in the order that decides: the first refusal that applies is the answer.
//!
//! A check compares the number the caller gave with the caller's own numbers, read by
//! [`Own::read`] or given by a case, and refuses a number that names more than the one process the
//! caller holds. Nothing here reads the kernel or sends a signal: the send is the closure the
//! caller hands in, and it is called once, with the number that passed every check, and not at all
//! when one refused.
//!
//! A number is compared only through [`ProcessSetReading::number`], never one reading with
//! another. A group or session outside this process's namespace equals no number, and the checks
//! go on; a reading that could not be taken refuses, with a reason of its own.

use rustix::io::Errno;
use rustix::process::Signal;

use crate::identity::ProcessSetReading;
use crate::own_numbers::{Own, Parent};
use crate::refusal::{Reason, Refused, Target};

use super::{Sent, SignalError};

/// Whether `reading` is the number `candidate`. A reading that holds no number is no number.
fn is(reading: ProcessSetReading, candidate: u32) -> bool {
    reading.number() == Some(candidate)
}

/// Whether `reading` could not be taken.
const fn unreadable(reading: ProcessSetReading) -> bool {
    matches!(reading, ProcessSetReading::Unreadable)
}

/// The reason the group door refuses `group`, or none. The order is the order of the answers.
fn group_reason(group: i32, own: &Own) -> Option<Reason> {
    if group <= 1 {
        return Some(Reason::TooLow);
    }
    // The number is above 1 here, so the cast keeps it.
    let number = group.cast_unsigned();
    if unreadable(own.group()) {
        return Some(Reason::OwnGroupUnreadable);
    }
    if is(own.group(), number) {
        return Some(Reason::OwnGroup);
    }
    if unreadable(own.session()) {
        return Some(Reason::OwnSessionUnreadable);
    }
    if is(own.session(), number) {
        return Some(Reason::OwnSession);
    }
    match *own.parent() {
        // A parent outside this process's namespace has no number to compare and adds no check.
        Parent::None => None,
        Parent::Is { number: parent, .. } if parent == number => Some(Reason::Parent),
        Parent::Is { group: reading, .. } if unreadable(reading) => {
            Some(Reason::ParentGroupUnreadable)
        }
        Parent::Is { group: reading, .. } if is(reading, number) => Some(Reason::ParentGroup),
        Parent::Is { .. } => None,
    }
}

/// The reason the process door refuses `process`, or none. The order is the order of the answers.
fn process_reason(process: i32, own: &Own) -> Option<Reason> {
    if process <= 1 {
        return Some(Reason::TooLow);
    }
    // The number is above 1 here, so the cast keeps it.
    let number = process.cast_unsigned();
    if own.process() == number {
        return Some(Reason::ItSelf);
    }
    if unreadable(own.session()) {
        return Some(Reason::OwnSessionUnreadable);
    }
    if is(own.session(), number) {
        return Some(Reason::SessionLeader);
    }
    if matches!(*own.parent(), Parent::Is { number: parent, .. } if parent == number) {
        return Some(Reason::Parent);
    }
    if unreadable(own.group()) {
        return Some(Reason::OwnGroupUnreadable);
    }
    if is(own.group(), number) {
        return Some(Reason::OwnGroupLeader);
    }
    match *own.parent() {
        Parent::Is { group: reading, .. } if unreadable(reading) => {
            Some(Reason::ParentGroupUnreadable)
        }
        Parent::Is { group: reading, .. } if is(reading, number) => Some(Reason::ParentGroupLeader),
        Parent::None | Parent::Is { .. } => None,
    }
}

/// Sends through `send`, with the number that passed every check, and says what came of it.
fn delivered(
    number: i32,
    signal: Signal,
    send: impl FnOnce(i32, Signal) -> rustix::io::Result<()>,
) -> Result<Sent, SignalError> {
    match send(number, signal) {
        Ok(()) => Ok(Sent::Delivered),
        Err(Errno::SRCH) => Ok(Sent::Gone),
        Err(error) => Err(SignalError::Failed(error)),
    }
}

/// Sends `signal` to the process group `group` through `send`, unless a check refuses `group`
/// against the numbers in `own`.
///
/// # Errors
///
/// [`SignalError::Refused`] when a check refuses the number, and then `send` is not called;
/// [`SignalError::Failed`] when `send` fails for a reason other than that the group is gone.
pub fn to_group_with(
    group: i32,
    signal: Signal,
    own: &Own,
    send: impl FnOnce(i32, Signal) -> rustix::io::Result<()>,
) -> Result<Sent, SignalError> {
    match group_reason(group, own) {
        Some(reason) => Err(SignalError::Refused(Refused::new(
            Target::Group,
            i64::from(group),
            reason,
        ))),
        None => delivered(group, signal, send),
    }
}

/// Sends `signal` to the process `process` through `send`, unless a check refuses `process`
/// against the numbers in `own`.
///
/// # Errors
///
/// [`SignalError::Refused`] when a check refuses the number, and then `send` is not called;
/// [`SignalError::Failed`] when `send` fails for a reason other than that the process is gone.
pub fn to_process_with(
    process: i32,
    signal: Signal,
    own: &Own,
    send: impl FnOnce(i32, Signal) -> rustix::io::Result<()>,
) -> Result<Sent, SignalError> {
    match process_reason(process, own) {
        Some(reason) => Err(SignalError::Refused(Refused::new(
            Target::Process,
            i64::from(process),
            reason,
        ))),
        None => delivered(process, signal, send),
    }
}

/// As [`to_group_with`], with this process's own numbers read now.
///
/// # Errors
///
/// As [`to_group_with`].
pub fn to_group_live(
    group: i32,
    signal: Signal,
    send: impl FnOnce(i32, Signal) -> rustix::io::Result<()>,
) -> Result<Sent, SignalError> {
    to_group_with(group, signal, &Own::read(), send)
}

/// As [`to_process_with`], with this process's own numbers read now.
///
/// # Errors
///
/// As [`to_process_with`].
pub fn to_process_live(
    process: i32,
    signal: Signal,
    send: impl FnOnce(i32, Signal) -> rustix::io::Result<()>,
) -> Result<Sent, SignalError> {
    to_process_with(process, signal, &Own::read(), send)
}
