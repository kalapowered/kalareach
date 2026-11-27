//! The checks of the door, in the order that decides: the first refusal that applies is the answer.
//!
//! A check compares the number the caller gave with the caller's own numbers and refuses a number
//! that is one of them (this process, its group, its session, its parent or the group of its
//! parent), one that names a thread that leads nothing, and one that could not be read. The
//! caller's own numbers come from a function that the caller hands in ([`Own::read`] for the live
//! forms, a case's own numbers for the others), and that function is called only after the first
//! check, which needs none: a number of 1 or less is refused before this process's own numbers are
//! read and before the system is asked anything. The process door asks one question of the system
//! last, whether the number leads its thread group ([`Leads`]), through a function that the caller
//! hands in too. The send is the closure the caller hands in: it is called once, with the number
//! that passed every check, and not at all when one refused or when the system found the number
//! of a process unused.
//!
//! The group door asks the system no question after its checks. On Linux and Android the system
//! does not give the number of a group that still has a member to a new process or thread, so a
//! thread that does not lead its process cannot share its number with a group that exists while
//! the thread lives. That is all this says. A group can outlive its leader, so a number that
//! names no process and no thread can still name a group, and the absence of a process or thread
//! proves nothing about a group. The send finds the group, or none, as the system has it when the
//! send runs; a number can be given to another process or thread between the checks and the send
//! (the paragraph on what remains, in the module's documentation).
//!
//! A number is compared only through [`ProcessSetReading::number`], never one reading with
//! another. A group or session outside this process's namespace equals no number, and the checks
//! go on; a reading that could not be taken refuses, with a reason of its own.
//!
//! The readings, the question about the thread group and the send are direct calls of one process
//! in one namespace, made one after another. A refusal speaks of the moment of its reading.

use rustix::io::Errno;
use rustix::process::Signal;

use crate::identity::ProcessSetReading;
use crate::own_numbers::{Own, Parent};
use crate::refusal::{Reason, Refused, Target};

use super::{Sent, SignalError};

#[cfg(any(target_os = "linux", target_os = "android"))]
use super::leader::leads_live as leads_here;

/// What the system says of a process number that the process door is about to send to: whether it
/// leads its thread group.
///
/// On Linux and Android the number of a thread that leads nothing is accepted by a send, and the
/// signal reaches the whole process of that thread. Elsewhere a process number names a process and
/// nothing else, so the answer there is always [`Leads::Leader`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
    not(any(target_os = "linux", target_os = "android", feature = "testing")),
    expect(
        dead_code,
        reason = "only the system's answer on Linux and Android, and a case's stand-in, make the \
                  other answers"
    )
)]
pub enum Leads {
    /// The number leads its thread group: it is the number of a process.
    Leader,
    /// The number names a thread that does not lead its thread group.
    Thread,
    /// The number names no process and no thread at the time of the question. The process door
    /// does not send to it: it answers [`Sent::Gone`], because a send could reach whatever takes
    /// the number between the question and the send.
    NotInUse,
    /// The system's answer could not be read.
    Unreadable,
}

/// The answer on a system that has no thread numbers to send to.
#[cfg(not(any(target_os = "linux", target_os = "android")))]
const fn leads_here(_number: i32) -> Leads {
    Leads::Leader
}

/// Whether `reading` is the number `candidate`. A reading that holds no number is no number.
fn is(reading: ProcessSetReading, candidate: u32) -> bool {
    reading.number() == Some(candidate)
}

/// Whether `reading` could not be taken.
const fn unreadable(reading: ProcessSetReading) -> bool {
    matches!(reading, ProcessSetReading::Unreadable)
}

/// The reason the group door refuses `group`, or none. The order is the order of the answers.
fn group_reason(group: i32, own: impl FnOnce() -> Own) -> Option<Reason> {
    if group <= 1 {
        return Some(Reason::TooLow);
    }
    let own = own();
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

/// The reason the process door refuses `process` before it asks the system anything, or none. The
/// order is the order of the answers; the question about the thread group follows the last of them.
fn process_reason(process: i32, own: impl FnOnce() -> Own) -> Option<Reason> {
    if process <= 1 {
        return Some(Reason::TooLow);
    }
    let own = own();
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
            return Some(Reason::ParentGroupUnreadable);
        }
        Parent::Is { group: reading, .. } if is(reading, number) => {
            return Some(Reason::ParentGroupLeader);
        }
        Parent::None | Parent::Is { .. } => {}
    }
    None
}

/// The refusal of `number` for `reason`, as the caller gets it.
fn refused(target: Target, number: i32, reason: Reason) -> SignalError {
    SignalError::Refused(Refused::new(target, i64::from(number), reason))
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
/// against the numbers that `own` gives. `own` is called after the first check, and not at all for
/// a number of 1 or less.
///
/// # Errors
///
/// [`SignalError::Refused`] when a check refuses the number, and then `send` is not called;
/// [`SignalError::Failed`] when `send` fails for a reason other than that the group is gone.
pub fn to_group_with(
    group: i32,
    signal: Signal,
    own: impl FnOnce() -> Own,
    send: impl FnOnce(i32, Signal) -> rustix::io::Result<()>,
) -> Result<Sent, SignalError> {
    match group_reason(group, own) {
        Some(reason) => Err(refused(Target::Group, group, reason)),
        None => delivered(group, signal, send),
    }
}

/// Sends `signal` to the process `process` through `send`, unless a check refuses `process`
/// against the numbers that `own` gives and the answer of `leads`. `own` is called after the first
/// check, and not at all for a number of 1 or less; `leads` is called last, only for a number that
/// every other check passed. When `leads` answers [`Leads::NotInUse`] the answer is
/// [`Sent::Gone`] and `send` is not called.
///
/// # Errors
///
/// [`SignalError::Refused`] when a check refuses the number, and then `send` is not called;
/// [`SignalError::Failed`] when `send` fails for a reason other than that the process is gone.
pub fn to_process_with(
    process: i32,
    signal: Signal,
    own: impl FnOnce() -> Own,
    leads: impl FnOnce(i32) -> Leads,
    send: impl FnOnce(i32, Signal) -> rustix::io::Result<()>,
) -> Result<Sent, SignalError> {
    if let Some(reason) = process_reason(process, own) {
        return Err(refused(Target::Process, process, reason));
    }
    match leads(process) {
        Leads::Leader => delivered(process, signal, send),
        // The number names nothing now, so there is nothing to signal, and a send could reach
        // whatever takes the number before it.
        Leads::NotInUse => Ok(Sent::Gone),
        Leads::Thread => Err(refused(Target::Process, process, Reason::NotGroupLeader)),
        Leads::Unreadable => Err(refused(
            Target::Process,
            process,
            Reason::GroupLeaderUnreadable,
        )),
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
    to_group_with(group, signal, Own::read, send)
}

/// As [`to_process_with`], with this process's own numbers read now and the thread group asked of
/// the system now.
///
/// # Errors
///
/// As [`to_process_with`].
pub fn to_process_live(
    process: i32,
    signal: Signal,
    send: impl FnOnce(i32, Signal) -> rustix::io::Result<()>,
) -> Result<Sent, SignalError> {
    to_process_with(process, signal, Own::read, leads_here, send)
}
