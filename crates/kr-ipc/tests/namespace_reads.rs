//! A process's group and session are read so that a number the kernel cannot give reads as unknown.
//!
//! The kernel answers `0` for a group or a session that lies outside the caller's process
//! namespace, and a read that makes a process number from that answer without checking it panics
//! in a debug build and is undefined behaviour in a release build, where it makes a process number
//! of `0`, which a process number cannot be. The reads here give three
//! answers that a caller can tell apart: a number above `0`, the kernel's `0` as "outside this
//! namespace", and "could not be read" for a process that is gone and an entry that cannot be
//! read. The session reader exists on Linux and Android only, where its one caller is.

#![cfg(unix)]

use std::os::unix::process::CommandExt as _;
use std::process::{Command, Stdio};

use kr_ipc::identity::{ProcessSetReading, process_group_of, process_lineage};
#[cfg(any(target_os = "linux", target_os = "android"))]
use kr_ipc::identity::{processes_read_during, session_by_call, session_of};

#[test]
fn the_group_is_the_one_the_lineage_reading_names() {
    let own = std::process::id();
    let lineage = process_lineage(own).expect("reads this process");
    assert_eq!(
        process_group_of(own).number(),
        Some(lineage.group),
        "this process's group is the one its lineage names"
    );
}

#[cfg(any(target_os = "linux", target_os = "android"))]
#[test]
fn the_session_is_the_one_the_lineage_reading_names() {
    let own = std::process::id();
    let lineage = process_lineage(own).expect("reads this process");
    assert_eq!(
        session_of(own).number(),
        Some(lineage.session.expect("the lineage names a session")),
        "this process's session is the one its lineage names"
    );
}

#[test]
fn a_child_that_leads_a_group_of_its_own_is_in_the_group_named_after_it() {
    let mut child = Command::new("/bin/sh")
        .args(["-c", "exec sleep 600"])
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("starts a child");
    let pid = child.id();
    let group = process_group_of(pid);
    let _ = child.kill();
    let _ = child.wait();
    assert_eq!(
        group.number(),
        Some(pid),
        "the child leads the group of its number"
    );
}

#[test]
fn a_process_that_has_gone_is_in_no_group_and_no_session_that_can_be_read() {
    let mut child = Command::new("/bin/sh")
        .args(["-c", "exit 0"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("starts a child");
    let pid = child.id();
    child.wait().expect("collects the child");
    assert!(
        matches!(process_group_of(pid), ProcessSetReading::Unreadable),
        "nothing holds {pid}"
    );
    #[cfg(any(target_os = "linux", target_os = "android"))]
    assert!(
        matches!(session_of(pid), ProcessSetReading::Unreadable),
        "nothing holds {pid}"
    );
    #[cfg(any(target_os = "linux", target_os = "android"))]
    assert!(
        matches!(session_by_call(pid), ProcessSetReading::Unreadable),
        "nothing holds {pid}"
    );
}

/// The session that the kernel is asked for is the one the entry names, and asking opens no entry:
/// the entry read of the same process is counted and the call is not. A number of `0` is no
/// process, so it is not asked: `getsid(0)` would give the session of the caller.
#[cfg(any(target_os = "linux", target_os = "android"))]
#[test]
fn the_session_asked_of_the_kernel_is_the_entrys_and_reads_no_entry() {
    let own = std::process::id();
    let named = session_of(own).number();
    let (asked, read) = processes_read_during(|| session_by_call(own));
    assert_eq!(asked.number(), named, "the kernel and the entry agree");
    assert!(read.is_empty(), "no entry was opened: {read:?}");
    let (_, read) = processes_read_during(|| session_of(own));
    assert_eq!(read, [own], "the control: the entry read is counted");
    assert!(
        matches!(session_by_call(0), ProcessSetReading::Unreadable),
        "a number of 0 names the caller to `getsid`, so it is not asked"
    );
}

/// The kernel keeps fifteen bytes of a program's name, which can end inside a character: here
/// fourteen letters and the first byte of a two-byte one. The entry then holds a name that is not
/// text, and a read of it as text fails; the group and the session are still there to read.
#[cfg(any(target_os = "linux", target_os = "android"))]
#[test]
fn a_program_name_cut_inside_a_character_does_not_hide_the_group_and_the_session() {
    let directory = kr_ipc::testing::PrivateTempDir::create();
    let program = directory.path().join("aaaaaaaaaaaaaa\u{e9}");
    std::os::unix::fs::symlink("/bin/sleep", &program).expect("links a program of that name");
    let mut child = Command::new(&program)
        .arg("600")
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("starts a child");
    let pid = child.id();
    let text = std::fs::read_to_string(format!("/proc/{pid}/stat"));
    let group = process_group_of(pid);
    let session = session_of(pid);
    let _ = child.kill();
    let _ = child.wait();
    assert!(
        text.is_err(),
        "the precondition: the entry's name is cut inside a character and is not text"
    );
    assert_eq!(
        group.number(),
        Some(pid),
        "the child leads the group of its number"
    );
    let own = process_lineage(std::process::id()).expect("reads this process");
    assert_eq!(
        session.number(),
        Some(own.session.expect("the lineage names a session")),
        "the child is in this process's session"
    );
}

/// One field of a `/proc/<pid>/stat` line, counted from after the command name's closing bracket,
/// where index 0 is the state: the group is index 2 and the session index 3.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn raw_field(text: &str, index: usize) -> u32 {
    let tail = &text[text.rfind(')').expect("a command name") + 1..];
    tail.split_whitespace()
        .nth(index)
        .expect("the field is there")
        .parse()
        .expect("a number")
}

/// Needs a process namespace of its own, in which process 1 is the sandbox's stub and its group
/// and session read `0`. Run the test program inside one, as
/// `bwrap --unshare-pid --die-with-parent --bind / / --proc /proc --dev /dev setsid -w <command> -- --ignored`,
/// where `<command>` runs this program (for example `cargo test -p kr-ipc --test namespace_reads`).
///
/// The form has no `--new-session`: with that option of `bwrap`, process 1 leads session 1, its
/// raw fields are not `0`, and the premise of this case fails by design. The final assertion rests
/// on `setsid -w`: the run is then in a group and a session that `setsid` made inside the
/// namespace, numbered above 1.
#[cfg(any(target_os = "linux", target_os = "android"))]
#[test]
#[ignore = "needs a process namespace of its own: run inside bwrap --unshare-pid"]
fn a_group_and_a_session_outside_the_namespace_are_outside_the_namespace() {
    let stub = std::fs::read_to_string("/proc/1/stat").expect("process 1 is readable");
    assert_eq!(
        raw_field(&stub, 2),
        0,
        "the precondition: process 1's group lies outside this namespace"
    );
    assert_eq!(
        raw_field(&stub, 3),
        0,
        "the precondition: process 1's session lies outside this namespace"
    );
    assert!(
        matches!(process_group_of(1), ProcessSetReading::OutsideNamespace),
        "the kernel's 0 is outside this namespace, not a group and not unreadable"
    );
    assert!(
        matches!(session_of(1), ProcessSetReading::OutsideNamespace),
        "the kernel's 0 is outside this namespace, not a session and not unreadable"
    );
    assert!(
        matches!(session_by_call(1), ProcessSetReading::OutsideNamespace),
        "the kernel's 0 is outside this namespace, however it is asked"
    );
    let own = process_group_of(std::process::id())
        .number()
        .expect("the test is in a group of this namespace");
    assert!(
        own > 1,
        "a group inside the namespace is a real one: this holds under `setsid -w`"
    );
}
