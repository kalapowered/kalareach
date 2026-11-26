//! The group of the root shell is read through a reader that cannot make a process number of `0`.
//!
//! The kernel answers `0` for a group that lies outside the caller's process namespace. A read
//! that made its process number from that answer without checking it tripped a debug assertion in
//! the look's thread and, in a release build, made a process number of `0`.

use kr_protocol::identity::{ProcessStartIdentity, ProcessStartSource};

use super::adoption::group_of;

/// One field of a `/proc/<pid>/stat` line, counted from after the command name's closing bracket,
/// where index 0 is the state: the group is index 2.
fn raw_group(text: &str) -> u32 {
    let tail = &text[text.rfind(')').expect("a command name") + 1..];
    tail.split_whitespace()
        .nth(2)
        .expect("a group field")
        .parse()
        .expect("a number")
}

/// The group of a process reads as the process's own group where it can be read.
#[test]
fn the_group_of_a_process_in_this_namespace_is_read() {
    let own = ProcessStartIdentity::new(
        u64::from(std::process::id()),
        ProcessStartSource::LinuxProcStat,
        1,
    );
    let group = group_of(&own).expect("this process is in a group that can be read here");
    assert!(
        group > 1,
        "a process of this run leads or joins a real group"
    );
    assert_eq!(
        kr_ipc::identity::process_group_of(std::process::id()),
        kr_ipc::identity::ProcessSetReading::Number(group.cast_unsigned()),
        "the look's read is the reader's"
    );
}

/// Run on the build box under `bwrap --unshare-pid ... setsid -w`, where process 1 is the
/// sandbox's own stub, whose group lies outside the namespace and so reads `0`.
#[test]
#[ignore = "runs on the build box inside bwrap --unshare-pid"]
fn the_group_of_a_process_outside_the_namespace_is_unknown_and_never_a_panic() {
    let stub = std::fs::read_to_string("/proc/1/stat").expect("process 1 is readable");
    assert_eq!(
        raw_group(&stub),
        0,
        "the precondition: process 1's group lies outside this namespace"
    );
    let outside = ProcessStartIdentity::new(1, ProcessStartSource::LinuxProcStat, 1);
    let read = std::panic::catch_unwind(|| group_of(&outside));
    assert!(
        read.is_ok(),
        "reading the group of a process outside the namespace panicked"
    );
    assert_eq!(read.ok(), Some(None), "an unknown group is none, not zero");
}
