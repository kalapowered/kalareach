//! Whether a number leads its thread group, asked of the system without a signal (Linux and
//! Android).
//!
//! On these systems a send to a number reaches the whole process of the thread that holds the
//! number, so the number of a thread that leads nothing names a process under another number: it
//! can be one of this process's own threads, which often take the numbers that follow this
//! process's own. The door therefore asks, before it sends to a process, whether the number leads
//! its thread group.
//!
//! The two calls stand in [`leads_live`], one function that takes no signal. The question whether a
//! number leads its thread group has no typed form in the library, so it is a raw call that carries
//! the literal signal 0: the system then answers whether the thread exists in that group and whether
//! the caller may signal it, and delivers nothing. The question whether the number exists at all
//! is the library's own existence test, which has no signal argument, so no change of a literal
//! can make it a send. A text check of this crate pins both calls, and the zero in the first.

#![expect(
    unsafe_code,
    reason = "whether a number leads its thread group is asked of the system by a raw call with the \
              signal 0, which no safe wrapper offers: the safe wrappers take a signal that cannot be 0"
)]

use rustix::io::Errno;
use rustix::process::{Pid, test_kill_process};

use super::checks::Leads;

/// The answer of a call that returned `result`: `Ok` for 0, and the system's error for anything
/// else. It reads the error at once, so no other call can come between the system's answer and it.
fn answered(result: libc::c_long) -> rustix::io::Result<()> {
    if result == 0 {
        Ok(())
    } else {
        Err(Errno::from_raw_os_error(
            std::io::Error::last_os_error()
                .raw_os_error()
                .unwrap_or(libc::EIO),
        ))
    }
}

/// What the two answers say of the number.
///
/// `group` is the answer of asking whether the number is a thread of the thread group with that
/// same number: it holds exactly for a number that leads its group. A permission error means that
/// the leader exists and the caller may not signal it, which is still a leader. A refusal of
/// existence is ambiguous (no such number, or a thread that leads nothing), so `process` asks
/// whether the number exists as any process or thread, and is called only then.
pub(super) fn classify(
    group: rustix::io::Result<()>,
    process: impl FnOnce() -> rustix::io::Result<()>,
) -> Leads {
    match group {
        Ok(()) | Err(Errno::PERM) => Leads::Leader,
        Err(Errno::SRCH) => match process() {
            Ok(()) | Err(Errno::PERM) => Leads::Thread,
            Err(Errno::SRCH) => Leads::NotInUse,
            Err(_) => Leads::Unreadable,
        },
        Err(_) => Leads::Unreadable,
    }
}

/// Whether `number` leads its thread group, asked now.
pub(super) fn leads_live(number: i32) -> Leads {
    classify(
        // SAFETY: `tgkill` takes three integers and no pointer. With the signal 0 it delivers
        // nothing: it only checks that the thread exists in the group and that the caller may
        // signal it.
        answered(unsafe {
            libc::syscall(
                libc::SYS_tgkill,
                libc::c_long::from(number),
                libc::c_long::from(number),
                0,
            )
        }),
        || match Pid::from_raw(number.max(0)) {
            Some(pid) => test_kill_process(pid),
            None => Err(Errno::INVAL),
        },
    )
}
