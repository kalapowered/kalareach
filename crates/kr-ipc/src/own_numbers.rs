//! The caller's own process, group, session and parent, read for the signal door.
//!
//! A door that refuses to signal the caller's own group, session or parent needs those numbers
//! first, and each must be read so that an answer is never mistaken for a number: the kernel
//! answers `0` for a group outside the caller's process namespace and `-1` for a read that failed,
//! and the safe wrappers of these calls make a process number from the answer without checking it,
//! so that a `0` is undefined behaviour in a release build. The three calls are made here,
//! directly, and every answer is classified by the one range check of [`crate::identity`]
//! ([`ProcessSetReading`]). On Linux and Android the session of another process is asked here too,
//! by the same call as the caller's own, for a caller that must not open the process's entry.
//!
//! This module reads numbers and sends nothing. [`Own::read`] reads every field once and stores
//! nothing: a later call reads again. A number is a snapshot of what the kernel answered, not
//! proof that the caller owns the processes in it.
//!
//! The parent's group is read for the number that `getppid` gave, and the parent's number is read
//! again after that read. When the two numbers are the same, the parent was alive across the read,
//! so the group is the parent's and not a stranger's that took a reused number. When they differ,
//! the group reads as [`ProcessSetReading::Unreadable`]. The group is still a snapshot: the
//! parent can change its own group afterwards.
//!
//! The signal door reads its caller's numbers here. The `testing` feature adds `Own::injected` and
//! reaches this module through `kr_ipc::signal::testing`.

#![expect(
    unsafe_code,
    reason = "the caller's own group and session, a parent's group and, on Linux and Android, the \
              session of another process have no safe interface that checks the kernel's answer: \
              the safe wrappers make a process number from it unchecked"
)]

use std::os::unix::process::parent_id;

use crate::identity::ProcessSetReading;

/// The caller's own numbers, each read once by [`Own::read`] or made from raw numbers by
/// [`Own::injected`].
#[derive(Clone, Copy, Debug)]
pub struct Own {
    process: u32,
    group: ProcessSetReading,
    session: ProcessSetReading,
    parent: Parent,
}

/// The caller's parent, as read at the time of [`Own::read`].
#[derive(Clone, Copy, Debug)]
pub enum Parent {
    /// The parent's number is `0`: the parent lies outside the caller's process namespace, so no
    /// process number here names it and no group of it can be read.
    None,
    /// The parent's number, and its group as read for that number. The group reads as unreadable
    /// where the read failed, the number is above the range of a process number, or the number
    /// changed during the read.
    Is {
        /// The number that `getppid` gave first.
        number: u32,
        /// The parent's group.
        group: ProcessSetReading,
    },
}

impl Own {
    /// Reads this process's own group, session and parent now.
    ///
    /// Every field is read here, before the caller compares any of them, and nothing is kept: a
    /// later call reads again.
    #[must_use]
    pub fn read() -> Self {
        Self {
            process: std::process::id(),
            group: own_read(raw_group()),
            session: own_read(raw_session()),
            parent: parent_from_with(parent_id(), raw_group_of, parent_id),
        }
    }

    /// Makes the numbers of a caller from raw numbers, classified as the kernel's own answers are.
    ///
    /// `group` and `session` are the raw answers of the calls (`0` and `-1` included). `parent` is
    /// `None` for no parent number, or the parent's number as read first, the raw answer of the
    /// call for its group, and the parent's number as read again.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn injected(
        process: u32,
        group: i32,
        session: i32,
        parent: Option<(u32, i32, u32)>,
    ) -> Self {
        Self {
            process,
            group: own_read(group),
            session: own_read(session),
            parent: parent.map_or(Parent::None, |(first, raw, again)| {
                parent_from_with(first, |_| raw, || again)
            }),
        }
    }

    /// This process's number.
    #[must_use]
    pub fn process(&self) -> u32 {
        self.process
    }

    /// This process's group.
    #[must_use]
    pub fn group(&self) -> ProcessSetReading {
        self.group
    }

    /// This process's session.
    #[must_use]
    pub fn session(&self) -> ProcessSetReading {
        self.session
    }

    /// This process's parent.
    #[must_use]
    pub fn parent(&self) -> &Parent {
        &self.parent
    }
}

/// Classifies a raw group or session answer: `0` is outside the namespace, a negative number is
/// unreadable, and a number above `0` is a number.
fn own_read(raw: i32) -> ProcessSetReading {
    ProcessSetReading::from_signed(raw)
}

/// Makes the parent from the number `getppid` gave, the call that reads a group for a number, and a
/// second read of the parent's number.
///
/// A number of `0` gives [`Parent::None`], and neither call is made. A number above the signed
/// maximum gives an unreadable group, and neither call is made. Otherwise the group is read once,
/// and the second read of the number follows it: a different number gives an unreadable group.
fn parent_from_with(
    first: u32,
    group_of: impl FnOnce(i32) -> i32,
    again: impl FnOnce() -> u32,
) -> Parent {
    if first == 0 {
        return Parent::None;
    }
    let Ok(pid) = i32::try_from(first) else {
        return Parent::Is {
            number: first,
            group: ProcessSetReading::Unreadable,
        };
    };
    let group = own_read(group_of(pid));
    Parent::Is {
        number: first,
        group: if again() == first {
            group
        } else {
            ProcessSetReading::Unreadable
        },
    }
}

/// The caller's own group: the raw answer of `getpgrp`.
fn raw_group() -> i32 {
    // SAFETY: `getpgrp` takes no argument and no pointer, and reads the caller's own group.
    unsafe { libc::getpgrp() }
}

/// The caller's own session: the raw answer of `getsid(0)`, where `0` names the caller.
fn raw_session() -> i32 {
    // SAFETY: `getsid` takes a number and no pointer; `0` names the caller.
    unsafe { libc::getsid(0) }
}

/// The group of the process `pid`, above `0`: the raw answer of `getpgid`.
fn raw_group_of(pid: i32) -> i32 {
    // SAFETY: `getpgid` takes a number and no pointer, and only reads.
    unsafe { libc::getpgid(pid) }
}

/// The session of the process `pid`, above `0`: the raw answer of `getsid`.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn raw_session_of(pid: i32) -> i32 {
    // SAFETY: `getsid` takes a number and no pointer, and only reads.
    unsafe { libc::getsid(pid) }
}

/// The session of the process `pid`, asked of the kernel with `getsid`, which opens no entry of
/// the process.
///
/// The kernel's `0` is a session outside this process namespace, and a failed call (`-1`, for a
/// process that is gone or one the kernel refuses) is no session. A `pid` of `0` is never asked:
/// `getsid(0)` names the caller, so it would answer with the caller's own session for a number
/// that names no process. A `pid` above the range of a signed number names no process either. Both
/// read as unreadable without a call.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub(crate) fn session_by_call(pid: u32) -> ProcessSetReading {
    session_by_call_with(pid, raw_session_of)
}

/// [`session_by_call`] with the call put in by the caller.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn session_by_call_with(pid: u32, ask: impl FnOnce(i32) -> i32) -> ProcessSetReading {
    match i32::try_from(pid) {
        Ok(pid) if pid > 0 => own_read(ask(pid)),
        _ => ProcessSetReading::Unreadable,
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use super::*;

    /// What a reading answered, in a form that cases compare: the answer type itself has no
    /// equality.
    #[derive(Debug, PartialEq, Eq)]
    enum Said {
        Number(u32),
        OutsideNamespace,
        Unreadable,
    }

    fn said(reading: ProcessSetReading) -> Said {
        match reading {
            ProcessSetReading::Number(number) => Said::Number(number.get()),
            ProcessSetReading::OutsideNamespace => Said::OutsideNamespace,
            ProcessSetReading::Unreadable => Said::Unreadable,
        }
    }

    /// The parent, in a form that cases compare.
    #[derive(Debug, PartialEq, Eq)]
    enum SaidParent {
        None,
        Is { number: u32, group: Said },
    }

    fn said_parent(parent: &Parent) -> SaidParent {
        match *parent {
            Parent::None => SaidParent::None,
            Parent::Is { number, group } => SaidParent::Is {
                number,
                group: said(group),
            },
        }
    }

    /// A raw answer is a number from `1` up, the kernel's `0`, or no answer, never a large number.
    #[test]
    fn a_raw_answer_is_read_as_one_of_three_answers() {
        assert_eq!(said(own_read(0)), Said::OutsideNamespace);
        assert_eq!(said(own_read(-1)), Said::Unreadable);
        assert_eq!(said(own_read(i32::MIN)), Said::Unreadable);
        assert_eq!(said(own_read(7)), Said::Number(7));
        assert_eq!(
            said(own_read(i32::MAX)),
            Said::Number(i32::MAX.cast_unsigned())
        );
    }

    /// A parent number of `0` is no parent here, and neither call is made.
    #[test]
    fn a_parent_number_of_zero_is_no_parent_and_nothing_is_read() {
        let calls = Cell::new(0_u32);
        let parent = parent_from_with(
            0,
            |_| {
                calls.set(calls.get() + 1);
                18
            },
            || {
                calls.set(calls.get() + 1);
                0
            },
        );
        assert_eq!(said_parent(&parent), SaidParent::None);
        assert_eq!(calls.get(), 0, "no call is made for a parent of 0");
    }

    /// A parent whose number is the same before and after the read of its group has that group:
    /// the group is read once, for the number, and the number is read again after it.
    #[test]
    fn a_parent_number_that_stays_gives_the_group() {
        let events = RefCell::new(Vec::new());
        let parent = parent_from_with(
            5,
            |pid| {
                events.borrow_mut().push(format!("group of {pid}"));
                18
            },
            || {
                events.borrow_mut().push("number again".to_owned());
                5
            },
        );
        assert_eq!(
            said_parent(&parent),
            SaidParent::Is {
                number: 5,
                group: Said::Number(18)
            }
        );
        assert_eq!(
            *events.borrow(),
            ["group of 5", "number again"],
            "the group is read once, and the number again after it"
        );
    }

    /// A parent whose number differs after the read of its group is unreadable, whatever number it
    /// changed to, and the group is still read once.
    #[test]
    fn a_parent_number_that_changes_gives_an_unreadable_group() {
        for second in [6_u32, 1, 0, u32::MAX] {
            let reads = Cell::new(0_u32);
            let parent = parent_from_with(
                5,
                |_| {
                    reads.set(reads.get() + 1);
                    18
                },
                || second,
            );
            assert_eq!(
                said_parent(&parent),
                SaidParent::Is {
                    number: 5,
                    group: Said::Unreadable
                },
                "a second read of {second}"
            );
            assert_eq!(reads.get(), 1, "the group is read once");
        }
    }

    /// The raw group of a parent is classified as any other: the kernel's `0` is outside the
    /// namespace and `-1` is no answer.
    #[test]
    fn the_raw_group_of_a_parent_is_classified_as_any_other() {
        let group = |raw: i32| said_parent(&parent_from_with(5, |_| raw, || 5));
        assert_eq!(
            group(0),
            SaidParent::Is {
                number: 5,
                group: Said::OutsideNamespace
            }
        );
        assert_eq!(
            group(-1),
            SaidParent::Is {
                number: 5,
                group: Said::Unreadable
            }
        );
        assert_eq!(
            group(i32::MIN),
            SaidParent::Is {
                number: 5,
                group: Said::Unreadable
            }
        );
    }

    /// A parent number above the signed maximum is unreadable, and neither call is made; the
    /// maximum itself is asked for.
    #[test]
    fn a_parent_number_above_the_signed_maximum_is_unreadable_and_nothing_is_read() {
        for number in [i32::MAX.cast_unsigned() + 1, u32::MAX] {
            let calls = Cell::new(0_u32);
            let parent = parent_from_with(
                number,
                |_| {
                    calls.set(calls.get() + 1);
                    18
                },
                || {
                    calls.set(calls.get() + 1);
                    number
                },
            );
            assert_eq!(
                said_parent(&parent),
                SaidParent::Is {
                    number,
                    group: Said::Unreadable
                }
            );
            assert_eq!(calls.get(), 0, "no call is made for {number}");
        }
        let maximum = i32::MAX.cast_unsigned();
        let asked = Cell::new(0_i32);
        let parent = parent_from_with(
            maximum,
            |pid| {
                asked.set(pid);
                18
            },
            || maximum,
        );
        assert_eq!(
            said_parent(&parent),
            SaidParent::Is {
                number: maximum,
                group: Said::Number(18)
            }
        );
        assert_eq!(asked.get(), i32::MAX, "the call is made with the maximum");
    }

    /// Prints what the direct group call answers for the first process, which another account can
    /// own. It reads one number and sends nothing, and it asserts nothing, so that no arrangement
    /// of the first process (a container's, for one) can fail it. Run it with
    /// `--ignored --nocapture` to see the answer.
    #[test]
    #[ignore = "prints an observation and asserts nothing"]
    fn observation_the_group_of_the_first_process_by_the_direct_call() {
        let raw = raw_group_of(1);
        println!(
            "getpgid(1) answered {raw}, read as {:?}",
            said(own_read(raw))
        );
    }

    /// Numbers made from raw ones are classified as the kernel's own answers are, each field by
    /// its own raw number.
    #[test]
    fn injected_numbers_are_classified_as_the_real_ones_are() {
        let own = Own::injected(10, 20, 30, Some((5, 18, 5)));
        assert_eq!(own.process(), 10);
        assert_eq!(said(own.group()), Said::Number(20));
        assert_eq!(said(own.session()), Said::Number(30));
        assert_eq!(
            said_parent(own.parent()),
            SaidParent::Is {
                number: 5,
                group: Said::Number(18)
            }
        );

        let own = Own::injected(10, 0, -1, None);
        assert_eq!(said(own.group()), Said::OutsideNamespace);
        assert_eq!(said(own.session()), Said::Unreadable);
        assert_eq!(said_parent(own.parent()), SaidParent::None);

        let own = Own::injected(10, 20, 30, Some((5, 18, 6)));
        assert_eq!(
            said_parent(own.parent()),
            SaidParent::Is {
                number: 5,
                group: Said::Unreadable
            },
            "a parent number that changed"
        );
    }

    /// The session of another process is asked only for a number that names a process: a number of
    /// `0` would make `getsid` answer with the caller's own session, and one above the signed
    /// maximum is no process number. Neither is asked, and both are unreadable; the maximum itself
    /// is asked for.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn a_session_is_asked_only_for_a_number_that_names_a_process() {
        for number in [0, i32::MAX.cast_unsigned() + 1, u32::MAX] {
            let calls = Cell::new(0_u32);
            let reading = session_by_call_with(number, |_| {
                calls.set(calls.get() + 1);
                18
            });
            assert_eq!(said(reading), Said::Unreadable, "the number {number}");
            assert_eq!(calls.get(), 0, "no call is made for {number}");
        }
        let asked = Cell::new(0_i32);
        let reading = session_by_call_with(i32::MAX.cast_unsigned(), |pid| {
            asked.set(pid);
            18
        });
        assert_eq!(said(reading), Said::Number(18));
        assert_eq!(asked.get(), i32::MAX, "the call is made with the maximum");
    }

    /// The kernel's answer about the session of another process is classified as any other: its
    /// `0` is outside the namespace and a failed call is no session.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn the_raw_session_of_another_process_is_classified_as_any_other() {
        let session = |raw: i32| said(session_by_call_with(5, |_| raw));
        assert_eq!(session(0), Said::OutsideNamespace);
        assert_eq!(session(-1), Said::Unreadable);
        assert_eq!(session(i32::MIN), Said::Unreadable);
        assert_eq!(session(7), Said::Number(7));
    }
}
