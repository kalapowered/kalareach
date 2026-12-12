//! The manifest of a release tree names what its shell packages are made of, and a tree that
//! disagrees with the repository's pins is refused before anything is signed.
//!
//! The trees are made of the shell packages this checkout built, which an ordinary run does not
//! have, so the cases are left out of one; a run that built the packages runs them with
//! `--include-ignored`. The programs in `bin/` are stand-ins, since the manifest lists what a file
//! is and not what it does.

#![cfg(unix)]

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use kr_protocol::scalars::{Digest256, U64};
use kr_protocol::update::{FileMode, MANIFEST_FILE, ReleaseFile, ReleaseManifest};
use kr_release::assemble::{Inputs, assemble, check_files};
use kr_release::notices::Product;
use sha2::{Digest as _, Sha256};

const COMMIT: &str = "4254aa6e62e585478ff8dcff5518f23c7263f4ce";

fn checkout() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn target() -> &'static str {
    match (std::env::consts::ARCH, std::env::consts::OS) {
        ("aarch64", "macos") => "aarch64-apple-darwin",
        ("x86_64", "macos") => "x86_64-apple-darwin",
        ("aarch64", "linux") => "aarch64-unknown-linux-gnu",
        ("x86_64", "linux") => "x86_64-unknown-linux-gnu",
        other => panic!("no release target for {other:?}"),
    }
}

fn floor() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos=14.0"
    } else {
        "glibc=2.35"
    }
}

/// Where the packages this checkout built are.
fn package_root() -> PathBuf {
    if let Some(explicit) = std::env::var_os("KR_SHELL_PREFIX") {
        return PathBuf::from(explicit);
    }
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    if cfg!(target_os = "macos") {
        home.join("Library/Caches/kalareach/shells")
    } else if let Some(xdg) = std::env::var_os("XDG_CACHE_HOME") {
        PathBuf::from(xdg).join("kalareach/shells")
    } else {
        home.join(".cache/kalareach/shells")
    }
}

/// Copies a directory, every file as a file of its own and no empty directory: a package's build
/// names one binary twice and leaves directories it never filled, and a release holds neither.
fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("a directory");
    for entry in std::fs::read_dir(from).expect("a directory to copy") {
        let entry = entry.expect("an entry");
        let target = to.join(entry.file_name());
        let kind = entry.file_type().expect("a type");
        if kind.is_dir() {
            copy_tree(&entry.path(), &target);
        } else if kind.is_file() {
            std::fs::copy(entry.path(), &target).expect("a copy");
        }
    }
    if std::fs::read_dir(to).expect("the copy").next().is_none() {
        std::fs::remove_dir(to).expect("an empty directory goes");
    }
}

/// The directory of a tree and the keys that sign for its root.
struct Release {
    directory: tempfile::TempDir,
}

impl Release {
    fn tree(&self) -> PathBuf {
        self.directory.path().join("release")
    }

    fn keys(&self) -> PathBuf {
        self.directory.path().join("keys")
    }
}

/// A tree of the shells this checkout built, programs that are stand-ins and a channel root of this
/// run's own, assembled by the script a release is built with.
///
/// It is a TESTER tree: the target is not a Windows one and the checkout's `release/` folder is the
/// tester channel's. A tester tree's controller holds every root-role key identifier of the
/// checkout's tester bundle, so the stand-in controller here holds each of them as text, read from
/// the root file when the fixture runs. Where a case needs a production tree it takes
/// [`windows_tree`], which holds none.
fn tree_of() -> Release {
    let release = Release {
        directory: tempfile::Builder::new()
            .prefix("kr-release-tree-")
            .tempdir()
            .expect("a directory"),
    };
    let identifiers = tester_identifiers();
    let programs = release.directory.path().join("programs");
    std::fs::create_dir_all(&programs).expect("programs");
    for program in kr_protocol::update::required_programs(target()) {
        let mut stand_in = format!("#!/bin/sh\n# {program}\n");
        if program == "kr-controller" {
            for identifier in &identifiers {
                stand_in.push_str(&format!("# {identifier}\n"));
            }
        }
        std::fs::write(programs.join(program), stand_in).expect("a program");
    }
    let made = kr_release_binary(&["dev-keys", "--out", release.keys().to_str().expect("utf-8")]);
    assert!(
        made.status.success(),
        "{}",
        String::from_utf8_lossy(&made.stderr)
    );
    let built = Command::new("bash")
        .arg(checkout().join("scripts/build-release.sh"))
        .args(["--target", target(), "--release", "0.1.0+4254aa6e62e5"])
        .args(["--sequence", "3", "--commit", COMMIT, "--floor", floor()])
        .arg("--programs")
        .arg(&programs)
        .arg("--shells")
        .arg(package_root())
        .arg("--root")
        .arg(release.keys().join("root.json"))
        .arg("--out")
        .arg(release.tree())
        .arg("--kr-release")
        .arg(env!("CARGO_BIN_EXE_kr-release"))
        .output()
        .expect("the script runs");
    assert!(
        built.status.success(),
        "{}",
        without(&String::from_utf8_lossy(&built.stderr), &identifiers)
    );
    release
}

fn kr_release_binary(arguments: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_kr-release"))
        .args(arguments)
        .output()
        .expect("kr-release runs")
}

fn manifest_arguments(tree: &Path) -> Vec<String> {
    manifest_arguments_for(tree, target(), floor())
}

fn manifest_arguments_for(tree: &Path, target: &str, floor: &str) -> Vec<String> {
    [
        "manifest",
        "--tree",
        tree.to_str().expect("utf-8"),
        "--checkout",
        checkout().to_str().expect("utf-8"),
        "--release",
        "0.1.0+4254aa6e62e5",
        "--sequence",
        "3",
        "--commit",
        COMMIT,
        "--target",
        target,
        "--floor",
        floor,
    ]
    .iter()
    .map(|argument| (*argument).to_owned())
    .collect()
}

fn run(arguments: &[String]) -> Output {
    let borrowed: Vec<&str> = arguments.iter().map(String::as_str).collect();
    kr_release_binary(&borrowed)
}

fn manifest_of(tree: &Path) -> ReleaseManifest {
    let document: serde_json::Value =
        serde_json::from_slice(&std::fs::read(tree.join("release.json")).expect("release.json"))
            .expect("JSON");
    serde_json::from_value(document["signed"].clone()).expect("a manifest")
}

fn why(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn packages() -> Vec<&'static str> {
    ["bash", "fish", "zsh"]
        .into_iter()
        .filter(|shell| package_root().join(shell).join("current").is_file())
        .collect()
}

fn inputs(tree: &Path) -> Inputs {
    Inputs {
        tree: tree.to_path_buf(),
        checkout: checkout(),
        release: kr_protocol::update::ReleaseName::new("0.1.0+4254aa6e62e5").expect("a name"),
        sequence: 3,
        commit: kr_protocol::update::CommitId::new(COMMIT).expect("a commit"),
        target: target().to_owned(),
        os_floor: kr_protocol::update::OsFloor {
            system: if cfg!(target_os = "macos") {
                kr_protocol::update::FloorSystem::Macos
            } else {
                kr_protocol::update::FloorSystem::Glibc
            },
            version: kr_protocol::update::FloorVersion::leading(
                floor().split_once('=').expect("a floor").1,
            )
            .expect("a version"),
        },
    }
}

/// How long the tree's script may run, and how long one call of `kr-release` may, before the step
/// that started it fails and names itself.
const SCRIPT_BOUND: Duration = Duration::from_secs(300);
const TOOL_BOUND: Duration = Duration::from_secs(120);

/// How long a step's output may stay open after the program that started it has ended, and how long
/// the runner waits, once it has ended the step's group, for the program to be collected and for
/// the output to close.
const OUTPUT_GRACE: Duration = Duration::from_secs(10);
const END_BOUND: Duration = Duration::from_secs(10);

/// What a reader thread read of one of a child's output streams.
type Read = mpsc::Receiver<std::io::Result<Vec<u8>>>;

/// How much of each stream is kept, which is 8 MiB. A program that writes more is not held on a
/// full pipe: the rest is read and dropped, and the step fails for it once the stream has closed.
const OUTPUT_CAP: usize = 8 * 1024 * 1024;

/// Reads a child's output to its end on a thread of its own, so that a full pipe never holds the
/// child. It keeps the first [`OUTPUT_CAP`] bytes and reads and drops the rest; a stream that held
/// more is sent as an error that names the cap.
fn drain(mut pipe: impl std::io::Read + Send + 'static) -> Read {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut kept = Vec::new();
        let mut over_the_cap = false;
        let mut chunk = [0_u8; 64 * 1024];
        let read = loop {
            match pipe.read(&mut chunk) {
                Ok(0) => break Ok(()),
                Ok(count) => {
                    let room = OUTPUT_CAP - kept.len();
                    kept.extend_from_slice(&chunk[..count.min(room)]);
                    over_the_cap |= count > room;
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error) => break Err(error),
            }
        };
        let _ = sender.send(match read {
            Err(error) => Err(error),
            Ok(()) if over_the_cap => Err(std::io::Error::other(format!(
                "it held more than the cap of {OUTPUT_CAP} bytes"
            ))),
            Ok(()) => Ok(kept),
        });
    });
    receiver
}

/// What the runner knows of a step's program when it ends the step.
#[derive(Clone, Copy, PartialEq)]
enum Program {
    /// It may still run: its end was not seen, or its state could not be read for a reason that does
    /// not say that it is gone.
    Running,
    /// It had ended at the runner's last read. Another wait may have collected it since: the recheck
    /// before the end finds a collection made before the recheck, and not one made after it.
    Ended,
    /// Another wait has collected it, which `waitid` reports as `ECHILD`: no child has its number.
    Gone,
}

/// How the runner reads whether a program has ended: the answer, or why none can be had.
type State<'a> = &'a dyn Fn(rustix::process::Pid) -> Result<bool, rustix::io::Errno>;

/// What the runner calls with the program's own number after its last look at the program and
/// before the calls that end it. It is a place for a case to act on the program at that moment, and
/// does nothing in production.
type Between<'a> = &'a dyn Fn(rustix::process::Pid);

/// How the runner takes its hold on a program: the real call, or the answer a case gives instead.
type Open<'a> = &'a dyn Fn(rustix::process::Pid) -> Result<std::os::fd::OwnedFd, rustix::io::Errno>;

/// The real open: a process descriptor for the program, where the kernel gives one.
#[cfg(target_os = "linux")]
fn open_descriptor(
    program: rustix::process::Pid,
) -> Result<std::os::fd::OwnedFd, rustix::io::Errno> {
    rustix::process::pidfd_open(program, rustix::process::PidfdFlags::empty())
}

/// Where the kernel gives no process descriptor the program is held by its number and nothing
/// asks for a descriptor.
#[cfg(not(target_os = "linux"))]
fn open_descriptor(
    _program: rustix::process::Pid,
) -> Result<std::os::fd::OwnedFd, rustix::io::Errno> {
    Err(rustix::io::Errno::NOSYS)
}

/// Whether the program has ended, without collecting it. An ended program that nobody has
/// collected still owns its identifier, and with it the identifier of the group it leads.
fn program_state(program: rustix::process::Pid) -> Result<bool, rustix::io::Errno> {
    use rustix::io::Errno;
    use rustix::process::{WaitId, WaitIdOptions, waitid};
    loop {
        match waitid(
            WaitId::Pid(program),
            WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
        ) {
            // Only an exit, a kill or a core dump ends a program. On some systems `waitid` also
            // answers for a program that is stopped, which has not ended and is still to be ended.
            Ok(state) => {
                return Ok(
                    state.is_some_and(|state| state.exited() || state.killed() || state.dumped())
                );
            }
            Err(Errno::INTR) => {}
            Err(error) => return Err(error),
        }
    }
}

/// The number of the group that a step's program leads, from the program's own number, or why that
/// number cannot name one. The program is started as the leader of a group of its own, so its
/// number names the group. A signal to a group is sent to the negative of its number, so 1 would
/// reach every process the account may signal; 0 is no group, and a number that does not fit the
/// call's type is not one either. A group is signalled only by a number this returns.
fn group_of(program: u32) -> Result<rustix::process::Pid, String> {
    match i32::try_from(program)
        .ok()
        .and_then(rustix::process::Pid::from_raw)
    {
        Some(group) if group.as_raw_pid() > 1 => Ok(group),
        _ => Err(format!(
            "{program} is not the number of a process that leads a group of its own"
        )),
    }
}

/// What one try to collect a program came to.
enum Collected {
    /// The program had ended and its status was taken.
    Status(std::process::ExitStatus),
    /// The program has not ended.
    Running,
    /// No child has the program's descriptor: another wait collected it. Only a descriptor says
    /// so; a collect by number reports every error as a failure.
    #[cfg_attr(not(target_os = "linux"), expect(dead_code))]
    Gone,
    /// The collect failed, for the reason the text gives.
    Failed(String),
}

/// Ends a program by the number of the child the runner holds. The error, if any, is what the step
/// says could not be done.
fn end_by_number(child: &mut std::process::Child) -> Option<String> {
    child
        .kill()
        .err()
        .map(|error| format!("the program could not be ended: {error}"))
}

/// Collects a program by the number of the child the runner holds, without waiting for it.
fn collect_by_number(child: &mut std::process::Child) -> Collected {
    match child.try_wait() {
        Ok(Some(status)) => Collected::Status(status),
        Ok(None) => Collected::Running,
        Err(error) => Collected::Failed(format!("the program could not be collected: {error}")),
    }
}

// What the runner's calls rest on.
//
// Where the kernel gives a process descriptor (Linux), the program is held by one. The recheck, the
// end and the collect go through it, and the kernel refuses all three for a program that has been
// collected, whatever number a process has by then. Four things still go by number there:
//
// - the open itself, right after the spawn: `pidfd_open` names the process that has the number at
//   that moment, which is the child only if nothing has collected the child since the spawn;
// - the signal to the group, only in the contained form: the call that takes a descriptor cannot
//   signal a group (rustix passes no group flag, and std's group signal needs its own descriptor and
//   a kernel of 6.9), and a descriptor for each member would miss a process that forks later;
// - the end of a program whose open was refused, which kills the child by its number and collects
//   it within a bound, and the kill of the child when `group_of` refuses its number, which cannot
//   happen for a child's number on Linux;
// - the loop's reads of the state, which collect and signal nothing.
//
// Each rests on one condition: from the spawn to the end of that call no other wait of this process
// collects the program (for the end of a refused open, up to the end of its bounded collect), and
// `SIGCHLD` is neither ignored nor set to `SA_NOCLDWAIT`, so the program's number is not freed and
// cannot name another process, or for a group another group. The callers of this file are read for
// that and nothing enforces it: neither a sole parent (threads of it can collect children) nor the
// PID namespace (it contains a stray signal and prevents neither the reuse nor a second collector)
// establishes it. The case that sends a group signal after a collection breaks it on purpose, so
// it is marked `#[ignore]`, which leaves it out of a plain run. A run with `--ignored` or
// `--include-ignored` takes it, whatever the filter and the number of test threads: run it by
// name, with one test thread, in a PID namespace other than the machine's first. A run of the
// file's ignored cases that names no case takes it too, and there `contained()` is what keeps it
// from signalling: where that is false the case returns after a line that says it did not run.
// The group signal's condition closes with a rustix that passes the group flag of
// `pidfd_send_signal` or a stable std group signal.
//
// Elsewhere (macOS) the calls this file uses give no descriptor, so the recheck, the end and the
// collect are by number, and a second collector could free the number before one of them. That is
// a limit the file keeps, and not the absence of a primitive: `kr_ipc::identity::stop_process`
// signals by the kernel's process version and is the remedy for the signal half, but it collects
// nothing, and no case of the runner can run it, since the cases need the contained form. No group
// is signalled there.

/// How a program is held for the end of its step. Where the kernel gives a process descriptor
/// (Linux) the hold is that descriptor and nothing else: the recheck, the end and the collect go
/// through it, so none of them can act on another process that has the program's number by now.
#[cfg(target_os = "linux")]
mod hold {
    use std::os::fd::{AsFd as _, OwnedFd};
    use std::process::{Child, ExitStatus};

    use rustix::io::Errno;
    use rustix::process::{Pid, Signal, WaitId, WaitIdOptions, pidfd_send_signal, waitid};

    use super::{Collected, Open};

    /// The descriptor of a step's program.
    pub(super) struct Hold(OwnedFd);

    impl Hold {
        /// Takes the hold by the descriptor that `open` gives, or says why it gives none.
        pub(super) fn open(program: Pid, open: Open) -> Result<Hold, Errno> {
            open(program).map(Hold)
        }

        /// Whether the descriptor still names a program that this process has not collected: no
        /// error says that it does, and `ECHILD` says that another wait has collected it.
        pub(super) fn holds(&self) -> Result<(), Errno> {
            loop {
                match waitid(
                    WaitId::PidFd(self.0.as_fd()),
                    WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
                ) {
                    Ok(_) => return Ok(()),
                    Err(Errno::INTR) => {}
                    Err(error) => return Err(error),
                }
            }
        }

        /// Signals the program through its descriptor. "No such process" is not a failure: there
        /// is nothing left to end, and the collect that follows says whether the program is gone.
        pub(super) fn end(&self, _child: &mut Child) -> Option<String> {
            match pidfd_send_signal(&self.0, Signal::KILL) {
                Ok(()) | Err(Errno::SRCH) => None,
                Err(error) => Some(format!("the program could not be ended: {error}")),
            }
        }

        /// Takes the program's status through its descriptor, if it has ended. The status is the
        /// one `waitid` reports, rebuilt as the wait status that std's `ExitStatus` is made of.
        pub(super) fn collect(&self, _child: &mut Child) -> Collected {
            use std::os::unix::process::ExitStatusExt as _;
            loop {
                match waitid(
                    WaitId::PidFd(self.0.as_fd()),
                    WaitIdOptions::EXITED | WaitIdOptions::NOHANG,
                ) {
                    Ok(None) => return Collected::Running,
                    Ok(Some(state)) => {
                        let raw = if state.exited() {
                            state.exit_status().map(|code| code << 8)
                        } else if state.killed() {
                            state.terminating_signal()
                        } else if state.dumped() {
                            state.terminating_signal().map(|signal| signal | 0x80)
                        } else {
                            None
                        };
                        return raw.map_or(Collected::Running, |raw| {
                            Collected::Status(ExitStatus::from_raw(raw))
                        });
                    }
                    Err(Errno::INTR) => {}
                    Err(Errno::CHILD) => return Collected::Gone,
                    Err(error) => {
                        return Collected::Failed(format!(
                            "the program could not be collected: {error}"
                        ));
                    }
                }
            }
        }
    }
}

/// How a program is held where the kernel gives no process descriptor: by its number.
#[cfg(not(target_os = "linux"))]
mod hold {
    use std::process::Child;

    use rustix::io::Errno;
    use rustix::process::Pid;

    use super::{Collected, Open, collect_by_number, end_by_number, program_state};

    /// The number of a step's program.
    pub(super) struct Hold(Pid);

    impl Hold {
        /// Nothing is opened: the number is the hold.
        pub(super) fn open(program: Pid, _open: Open) -> Result<Hold, Errno> {
            Ok(Hold(program))
        }

        /// Reads the program's state by its number.
        pub(super) fn holds(&self) -> Result<(), Errno> {
            program_state(self.0).map(|_| ())
        }

        /// Ends the program through the child's handle.
        pub(super) fn end(&self, child: &mut Child) -> Option<String> {
            end_by_number(child)
        }

        /// Collects the program through the child's handle.
        pub(super) fn collect(&self, child: &mut Child) -> Collected {
            collect_by_number(child)
        }
    }
}

use hold::Hold;

/// Collects with `collect` until the program's status is taken, the program is found gone, or `by`
/// has passed. It returns the status, if taken, and whether the program is gone; what could not be
/// done goes to `left`.
fn collect_until(
    by: Instant,
    mut collect: impl FnMut() -> Collected,
    left: &mut Vec<String>,
) -> (Option<std::process::ExitStatus>, bool) {
    loop {
        match collect() {
            Collected::Status(status) => return (Some(status), false),
            Collected::Running if Instant::now() < by => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Collected::Running => {
                left.push(format!(
                    "the program was not collected within {END_BOUND:?}"
                ));
                return (None, false);
            }
            Collected::Gone => return (None, true),
            Collected::Failed(text) => {
                left.push(text);
                return (None, false);
            }
        }
    }
}

/// Waits until `by` for the output that is still open to close.
fn close_outputs(by: Instant, streams: &mut [(Read, Option<Vec<u8>>)], left: &mut Vec<String>) {
    for (receiver, bytes) in streams {
        if bytes.is_none()
            && receiver
                .recv_timeout(by.saturating_duration_since(Instant::now()))
                .is_err()
        {
            left.push(format!("its output did not close within {END_BOUND:?}"));
        }
    }
}

/// What the step says of its group: whether a signal was sent to it, and what could not be done.
fn ending(signalled: bool, left: &[String]) -> String {
    match (signalled, left.is_empty()) {
        (true, true) => "its group was ended".to_owned(),
        (true, false) => format!("its group was not ended whole: {}", left.join(", ")),
        (false, true) => "its group was not signalled".to_owned(),
        (false, false) => format!("its group was not signalled; {}", left.join(", ")),
    }
}

/// How a step's program ended and what could not be done.
struct Ended {
    /// The program's status, if it was collected.
    status: Option<std::process::ExitStatus>,
    /// What could not be done, which is nothing when the end is whole.
    left: Vec<String>,
    /// Whether a signal was sent to the group, whatever it answered.
    signalled: bool,
}

/// Ends a step's program, collects it and waits for the output that is still open to close, each
/// within `END_BOUND`, and returns how it went. The runner calls it on every path that returns once
/// it holds the program, the clean end of the program too. In order:
///
/// 1. A program that the wait found gone is neither ended nor collected, and only the outputs are
///    waited for.
/// 2. The recheck through the hold. `ECHILD` says that another wait has collected the program, and
///    the end goes straight to the outputs: no call is made on the program. Any other error is
///    kept, and the group is not signalled, since nothing proves any longer that its number names
///    only the program's own group; the program is ended through the hold.
/// 3. The seam `between`, once.
/// 4. With a `group` the group the program leads is ended by one signal to its number, so that
///    what the step started goes with it, as long as it stays in that group; a descendant that
///    leaves the group is not reached. The signal is counted as sent whatever it answered. "No such
///    process" means that no process of the group is left; any other error is returned, never
///    taken for success.
/// 5. The program is ended through the hold if it may still run and no group was signalled, or if
///    the group signal failed, or if its state could not be read.
/// 6. The program is collected through the hold within `END_BOUND`; `ECHILD` there is the same
///    loss as in step 2.
/// 7. The outputs.
fn end_group(
    child: &mut std::process::Child,
    hold: &Hold,
    group: Option<rustix::process::Pid>,
    mut verdict: Program,
    streams: &mut [(Read, Option<Vec<u8>>)],
    number: rustix::process::Pid,
    between: Between,
) -> Ended {
    let by = Instant::now() + END_BOUND;
    let mut left = Vec::new();
    let mut signalled = false;
    let mut status = None;
    'end: {
        if verdict == Program::Gone {
            break 'end;
        }
        let mut group = group;
        let mut unread = false;
        match hold.holds() {
            Ok(()) => {}
            Err(rustix::io::Errno::CHILD) => {
                verdict = Program::Gone;
                break 'end;
            }
            Err(error) => {
                left.push(format!(
                    "the state of the program could not be read before its end: {error}"
                ));
                group = None;
                unread = true;
            }
        }
        between(number);
        let mut group_failed = false;
        if let Some(group) = group {
            signalled = true;
            match rustix::process::kill_process_group(group, rustix::process::Signal::KILL) {
                // No process of the group is left to end.
                Ok(()) | Err(rustix::io::Errno::SRCH) => {}
                Err(error) => {
                    left.push(format!("its group could not be ended: {error}"));
                    group_failed = true;
                }
            }
        }
        let by_handle =
            group_failed || (group.is_none() && (verdict == Program::Running || unread));
        if by_handle && let Some(text) = hold.end(child) {
            left.push(text);
        }
        let (taken, gone) = collect_until(by, || hold.collect(child), &mut left);
        status = taken;
        if gone {
            verdict = Program::Gone;
        }
    }
    if verdict == Program::Gone {
        left.push("the program had been collected by another wait".to_owned());
    }
    close_outputs(by, streams, &mut left);
    Ended {
        status,
        left,
        signalled,
    }
}

/// The failure of a step whose program the runner could not hold. `ESRCH`, `EINVAL` and `ENOENT` say
/// that the number no longer names the program as a thread-group leader that the runner can hold:
/// the program was collected before it could be held, and a group of its number may still live on or
/// a thread of another process may have the number now. That is a loss: nothing is called on the
/// number, no group is signalled, and nothing is reported as ended, because the runner cannot tell
/// what the number names. Any other error is a refusal: the program is already running, and nothing
/// has collected it, so it is ended through the child's handle and collected within `END_BOUND`. No
/// group is signalled in either case, and the step does not go on by number.
fn unheld(
    step: &str,
    child: &mut std::process::Child,
    error: rustix::io::Errno,
    streams: &mut [(Read, Option<Vec<u8>>)],
) -> String {
    use rustix::io::Errno;
    let by = Instant::now() + END_BOUND;
    let mut left = Vec::new();
    if matches!(error, Errno::SRCH | Errno::INVAL | Errno::NOENT) {
        left.push(
            "the program had been collected by another wait before it could be held".to_owned(),
        );
        close_outputs(by, streams, &mut left);
        return format!("{step}: {}", ending(false, &left));
    }
    left.extend(end_by_number(child));
    collect_until(by, || collect_by_number(child), &mut left);
    close_outputs(by, streams, &mut left);
    let refusal = format!("the program could not be held by a process descriptor: {error}");
    format!("{step}: {refusal}; {}", ending(false, &left))
}

/// Runs `command` to its end within `bound` and returns what it wrote, or why the step failed. The
/// program leads a process group of its own. Where a group may be signalled (only inside a PID
/// namespace other than the machine's first, see [`contained`]), the group is ended before this
/// returns, so that what the step started and left in that group does not outlive the step; a
/// descendant that leaves the group is not reached. That holds on every path on which the program
/// is still known to be uncollected, the clean end of the program too. On the others no group is
/// signalled, since nothing proves that the number still names the program's own group: a program
/// found gone, a state that cannot be read (at the loop's read or at the recheck), and a hold that
/// was lost or refused (see [`end_group`] and [`unheld`]). Elsewhere no group is signalled and a
/// program still running is ended through its hold alone (the process descriptor on Linux, the
/// child's number elsewhere). A program still running at the bound, or an output that a descendant
/// still holds after the program has ended, fails the step, and the failure comes back naming it
/// once the end is done. This is the one bounded runner of this file.
///
/// Three things panic before the end, and none of them signals a group: a program that does not
/// start, a number that names no group (the program is ended by its number first), and a
/// thread that cannot start to read an output.
fn bounded_result(command: &mut Command, bound: Duration, step: &str) -> Result<Output, String> {
    run_step(
        command,
        bound,
        step,
        &program_state,
        contained(),
        &|_| {},
        &open_descriptor,
    )
}

/// [`bounded_result`] with the four things a case of the runner's own failure paths replaces: how
/// the program's state is read, whether a group may be signalled at all, the seam `between` that
/// runs after the recheck and before the group signal, and how the hold is taken, `open`.
///
/// A state that cannot be read is a failure of the step like any other, and it is returned once the
/// step is ended, but without a group signal: nothing proves any longer that the program is
/// uncollected, so its number may name the group of another process by now. Most errors do not say
/// that the program is gone, so it is ended through its hold and collected. `ECHILD` says that no
/// child has its number: another wait has collected the program, or an ignored `SIGCHLD` did when it
/// ended. Then the number may name any process, so the runner makes no call on it, neither a signal
/// nor a collect, waits for the outputs within `END_BOUND` and returns the failure. The hold is
/// taken first, through `open`; an open that gives `ESRCH`, `EINVAL` or `ENOENT` is that same loss,
/// and any other error refuses the step, whose program is then ended by its number (see
/// [`unheld`]).
fn run_step(
    command: &mut Command,
    bound: Duration,
    step: &str,
    state: State,
    signalling: bool,
    between: Between,
    open: Open,
) -> Result<Output, String> {
    use std::os::unix::process::CommandExt as _;
    let mut child = command
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|error| panic!("{step}: the program does not start: {error}"));
    let group = group_of(child.id()).unwrap_or_else(|refusal| {
        // No signal goes to a group; the program is ended by its number, which no process but the
        // uncollected child has.
        let _ = child.kill();
        panic!("{step}: {refusal}")
    });
    let opened = Hold::open(group, open);
    let mut streams = [
        (drain(child.stdout.take().expect("a piped output")), None),
        (
            drain(child.stderr.take().expect("a piped error stream")),
            None,
        ),
    ];
    let hold = match opened {
        Ok(hold) => hold,
        Err(error) => return Err(unheld(step, &mut child, error, &mut streams)),
    };
    let deadline = Instant::now() + bound;
    let mut ended = None;
    let mut owned = true;
    let mut gone = false;
    let failure = 'wait: loop {
        if ended.is_none() {
            match state(group) {
                Ok(true) => ended = Some(Instant::now()),
                Ok(false) => {}
                Err(error) => {
                    owned = false;
                    gone = error == rustix::io::Errno::CHILD;
                    break 'wait Some(format!(
                        "the state of the program could not be read: {error}"
                    ));
                }
            }
        }
        for (name, (receiver, bytes)) in ["output", "error stream"].into_iter().zip(&mut streams) {
            if bytes.is_none()
                && let Ok(read) = receiver.try_recv()
            {
                match read {
                    Ok(read) => *bytes = Some(read),
                    Err(error) => {
                        // The stream's one message is taken, so the reader has ended: the end of
                        // the step must not wait for it again and say that its output stayed open.
                        *bytes = Some(Vec::new());
                        break 'wait Some(format!("its {name} could not be read: {error}"));
                    }
                }
            }
        }
        if ended.is_some() && streams.iter().all(|(_, bytes)| bytes.is_some()) {
            break None;
        }
        match ended {
            None if Instant::now() >= deadline => {
                break Some(format!("the program was still running after {bound:?}"));
            }
            Some(at) if Instant::now() >= at + OUTPUT_GRACE => {
                break Some(format!(
                    "a program the step started still held its output {OUTPUT_GRACE:?} after \
                     the step ended"
                ));
            }
            _ => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    let signal = (owned && signalling).then_some(group);
    let program = match (gone, ended.is_some()) {
        (true, _) => Program::Gone,
        (false, true) => Program::Ended,
        (false, false) => Program::Running,
    };
    let Ended {
        status,
        left,
        signalled,
    } = end_group(
        &mut child,
        &hold,
        signal,
        program,
        &mut streams,
        group,
        between,
    );
    let ending = ending(signalled, &left);
    if let Some(failure) = failure {
        return Err(format!("{step}: {failure}; {ending}"));
    }
    let Some(status) = status.filter(|_| left.is_empty()) else {
        return Err(format!("{step}: {ending}"));
    };
    let [(_, stdout), (_, stderr)] = streams;
    Ok(Output {
        status,
        stdout: stdout.unwrap_or_default(),
        stderr: stderr.unwrap_or_default(),
    })
}

/// [`bounded_result`] for a step that has nothing to do with its failure but to stop: the step
/// fails, naming itself, once its end is done.
fn bounded(command: &mut Command, bound: Duration, step: &str) -> Output {
    bounded_result(command, bound, step).unwrap_or_else(|failure| panic!("{failure}"))
}

/// One call of `kr-release` under the bound.
fn tool(arguments: &[&str], step: &str) -> Output {
    bounded(
        Command::new(env!("CARGO_BIN_EXE_kr-release")).args(arguments),
        TOOL_BOUND,
        step,
    )
}

const WINDOWS: &str = "x86_64-pc-windows-msvc";

/// A tree for Windows, made by the script a release is built with from stand-in programs, with no
/// shell package built, and the directory that holds it. Each program it starts runs under a bound.
/// It is a PRODUCTION tree, since a Windows target is a production cut, and it holds no identifier
/// of the tester catalogue root.
fn windows_tree() -> (tempfile::TempDir, PathBuf) {
    let directory = tempfile::Builder::new()
        .prefix("kr-release-windows-")
        .tempdir()
        .expect("a directory");
    let programs = directory.path().join("programs");
    std::fs::create_dir_all(&programs).expect("programs");
    for program in kr_protocol::update::required_programs(WINDOWS) {
        std::fs::write(programs.join(format!("{program}.exe")), "MZ").expect("a program");
    }
    let keys = directory.path().join("keys");
    let made = tool(
        &["dev-keys", "--out", keys.to_str().expect("utf-8")],
        "the keys of the run",
    );
    assert!(made.status.success(), "{}", why(&made));
    let tree = directory.path().join("release");
    let mut script = Command::new("bash");
    script
        .arg(checkout().join("scripts/build-release.sh"))
        .args(["--target", WINDOWS, "--release", "0.1.0+4254aa6e62e5"])
        .args([
            "--sequence",
            "3",
            "--commit",
            COMMIT,
            "--floor",
            "windows=10.0",
        ])
        .arg("--programs")
        .arg(&programs)
        .arg("--root")
        .arg(keys.join("root.json"))
        .arg("--out")
        .arg(&tree)
        .arg("--kr-release")
        .arg(env!("CARGO_BIN_EXE_kr-release"));
    let built = bounded(&mut script, SCRIPT_BOUND, "the release script");
    assert!(built.status.success(), "{}", why(&built));
    (directory, tree)
}

/// KR-REQ-07.38: the manifest of a tree names, for each shell package, the pins of
/// the shell and the identity the build recorded; the unedited tree passes, which is the control
/// of the refusals below.
///
/// KR-REQ-07.86, the part about module trees and search paths: each module a package lists has its
/// search path as a directory of the tree, and the editor ABI it records is the one the pins name.
/// Not shown here: that a shell loads from that path, or what the profile order is (the case asks
/// only that a package lists one).
#[test]
#[ignore = "builds a tree of this checkout's shell packages; it runs with --include-ignored where they are built"]
fn the_manifest_of_a_tree_names_the_pins_and_the_identity_the_build_recorded() {
    let shells = packages();
    assert_eq!(shells.len(), 3, "a release carries Zsh, Bash and Fish");
    let release = tree_of();
    let manifest = assemble(&inputs(&release.tree())).expect("the unedited tree passes");

    assert_eq!(manifest.shells.len(), shells.len());
    for (listed, shell) in manifest.shells.iter().zip(&shells) {
        let pins: serde_json::Value = serde_json::from_slice(
            &std::fs::read(checkout().join("shells").join(shell).join("manifest.json"))
                .expect("pins"),
        )
        .expect("pins");
        let recorded =
            std::fs::read_to_string(release.tree().join("shells").join(shell).join("current"))
                .expect("the pointer");
        assert_eq!(listed.shell, *shell);
        assert_eq!(
            listed.identity,
            recorded.trim(),
            "the identity the build recorded"
        );
        let upstream = listed
            .upstream
            .as_ref()
            .expect("the package states its upstream");
        assert_eq!(upstream.version, pins["upstream"]["version"]);
        assert_eq!(upstream.revision, pins["upstream"]["revision"]);
        assert_eq!(upstream.archive, pins["upstream"]["archive"]);
        let pinned = pins["patches"].as_array().expect("patches");
        assert_eq!(listed.patches.len(), pinned.len());
        // The release before package managers reads the package by these alone.
        assert_eq!(
            listed.patch_revisions,
            pinned
                .iter()
                .map(|pin| pin["revision"].as_str().expect("a revision").to_owned())
                .collect::<Vec<_>>()
        );
        for (patch, pin) in listed.patches.iter().zip(pinned) {
            assert_eq!(patch.name, pin["name"]);
            assert_eq!(patch.revision, pin["revision"]);
            assert_eq!(patch.base_revision, pins["upstream"]["revision"]);
            assert_eq!(
                patch.source_commit.as_deref(),
                pin["upstream_revision"].as_str()
            );
            // An upstream patch kept as published is pinned by the digest its publisher's file has,
            // and the release records that digest.
            if pin["upstream_revision"].is_string() {
                assert!(
                    pin["sha256"].is_string(),
                    "{} names its upstream source and carries no digest",
                    patch.name
                );
            }
            if let Some(published) = pin["sha256"].as_str() {
                let recorded: String = patch
                    .sha256
                    .as_bytes()
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect();
                assert_eq!(
                    recorded, published,
                    "{} is recorded with the digest it is pinned to",
                    patch.name
                );
            }
        }
        assert!(!listed.sources.is_empty());
        assert!(!listed.profile_order.is_empty());
        for module in &listed.modules {
            assert!(release.tree().join(module.search_path.as_str()).is_dir());
            assert_eq!(module.editor_abi, pins["editor_abi"]);
        }
    }
    // A patch whose source is a published upstream change keeps it apart from its base: the
    // official patches of the pinned Bash release name themselves as their source.
    if let Some(bash) = manifest.shells.iter().find(|listed| listed.shell == "bash") {
        let official = bash
            .patches
            .iter()
            .find(|patch| patch.name == "bash53-011")
            .expect("the official patch");
        assert_eq!(official.source_commit.as_deref(), Some("bash53-011"));
        assert_eq!(official.base_revision, "bash-5.3");
    }

    // The daemon's own protocol and public majors, which nothing in the tree states.
    assert_eq!(
        manifest.protocol_version,
        kr_protocol::hello::PACKAGE_VERSION
    );
    let majors: Vec<u16> = kr_protocol::hello::PUBLIC_MAJORS
        .iter()
        .filter(|row| !row.retired)
        .map(|row| row.major)
        .collect();
    assert_eq!(manifest.public_majors, majors);
    assert!(
        manifest
            .public_majors
            .contains(&kr_protocol::retained::stated_protocol().major),
        "the major the daemon states is one the manifest lists"
    );

    // Programs are the files the release says run; the rest of the tree does not.
    for file in &manifest.files {
        let program = file.path.as_str().starts_with("bin/")
            || file.path.as_str().split('/').nth(3) == Some("bin");
        assert_eq!(file.mode == FileMode::Executable, program, "{}", file.path);
    }
}

/// KR-REQ-07.38: a tree is refused before it is signed when a package disagrees with the pins or
/// the checkout, and for a file a release does not hold.
///
/// KR-REQ-07.86, the part about module trees and search paths: a package that states no module, one
/// whose module directory is not in the tree, and one whose recorded search path is another
/// directory than the pins name are each refused. Not shown here: that a shell loads a module from
/// the path the manifest names, or a signature.
#[test]
#[ignore = "builds a tree of this checkout's shell packages; it runs with --include-ignored where they are built"]
fn a_tree_that_disagrees_with_the_pins_is_refused_before_it_is_signed() {
    assert!(
        packages().contains(&"zsh"),
        "the Zsh package is not built here"
    );
    let shell = "zsh";
    let record_of = |release: &Release| {
        let identity =
            std::fs::read_to_string(release.tree().join("shells").join(shell).join("current"))
                .expect("the pointer");
        release
            .tree()
            .join("shells")
            .join(shell)
            .join(identity.trim())
            .join("kr-shell-identity.json")
    };
    let edit_record = |release: &Release, edit: &dyn Fn(&mut serde_json::Value)| {
        let path = record_of(release);
        let mut record: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).expect("a record")).expect("a record");
        edit(&mut record);
        std::fs::write(path, record.to_string()).expect("the record");
    };

    // A patch revision other than the pin's.
    let release = tree_of();
    edit_record(&release, &|record| {
        record["shell"]["patches"][0]["revision"] = serde_json::json!("other");
    });
    let refused = assemble(&inputs(&release.tree())).expect_err("a patch of another revision");
    assert!(refused.to_string().contains("reader patch"), "{refused}");

    // An upstream archive other than the pin's.
    let release = tree_of();
    edit_record(&release, &|record| {
        record["build"]["upstream"]["sha256"] = serde_json::json!("0".repeat(64));
    });
    let refused = assemble(&inputs(&release.tree())).expect_err("another archive");
    assert!(
        refused.to_string().contains("upstream archive"),
        "{refused}"
    );

    // A build of other inputs than the checkout holds.
    let release = tree_of();
    edit_record(&release, &|record| {
        let inputs = record["build"]["inputs"]
            .as_str()
            .expect("inputs")
            .replacen("script=", "script=0000", 1);
        record["build"]["inputs"] = serde_json::json!(inputs);
    });
    let refused = assemble(&inputs(&release.tree())).expect_err("other inputs");
    assert!(refused.to_string().contains("other inputs"), "{refused}");

    // A startup entry that is not the checkout's: the profile the shell runs is edited.
    let release = tree_of();
    let entry = record_of(&release).parent().expect("the package").join(
        serde_json::from_slice::<serde_json::Value>(
            &std::fs::read(record_of(&release)).expect("a record"),
        )
        .expect("a record")["startup_entry"]["file"]
            .as_str()
            .expect("an entry"),
    );
    let mut edited = std::fs::read_to_string(&entry).expect("the entry");
    edited.push_str("exec kr\n");
    std::fs::write(&entry, edited).expect("the entry");
    let refused = assemble(&inputs(&release.tree())).expect_err("an edited entry");
    assert!(refused.to_string().contains("startup entry"), "{refused}");

    // The stable copy of the startup entry, which an installed host's startup files source: edited
    // after the script copied it, though the package's own copy is the checkout's.
    let release = tree_of();
    let stable = release.tree().join("shells/zsh/kr-zshrc.zsh");
    let mut edited = std::fs::read_to_string(&stable).expect("the stable entry");
    edited.push_str("exec kr\n");
    std::fs::write(&stable, edited).expect("the stable entry");
    let refused = assemble(&inputs(&release.tree())).expect_err("an edited stable entry");
    assert!(
        refused.to_string().contains("stable startup entry"),
        "{refused}"
    );

    // A package that states no module, with its module directory in place: the pins name one.
    let release = tree_of();
    edit_record(&release, &|record| {
        record["shell"]["modules"] = serde_json::json!([]);
    });
    let refused = assemble(&inputs(&release.tree())).expect_err("no module stated");
    assert!(refused.to_string().contains("modules"), "{refused}");

    // A Unix release that lacks one of the three shell packages.
    let release = tree_of();
    std::fs::remove_dir_all(release.tree().join("shells/bash")).expect("a package goes");
    let refused = assemble(&inputs(&release.tree())).expect_err("a package short");
    assert!(refused.to_string().contains("packages"), "{refused}");

    // A module directory that is not there.
    let release = tree_of();
    let package = record_of(&release)
        .parent()
        .expect("the package")
        .to_path_buf();
    let recorded: serde_json::Value =
        serde_json::from_slice(&std::fs::read(record_of(&release)).expect("a record"))
            .expect("a record");
    if let Some(module) = recorded["shell"]["modules"]
        .as_array()
        .and_then(|list| list.first())
    {
        let search = PathBuf::from(module["search_path"].as_str().expect("a path"));
        let relative = search
            .components()
            .skip_while(|part| {
                part.as_os_str() != recorded["identity"].as_str().expect("an identity")
            })
            .skip(1)
            .collect::<PathBuf>();
        // The directory and the ones that held only it: a release holds no empty directory.
        let top = relative.components().next().expect("a directory");
        std::fs::remove_dir_all(package.join(top)).expect("the module directory goes");
        let refused = assemble(&inputs(&release.tree())).expect_err("no module directory");
        assert!(
            refused.to_string().contains("module directory"),
            "{refused}"
        );
    }

    // A module searched for in another directory of the package than the pins name, one that holds
    // a file: the shell's module directory is still there, and it is not the one searched.
    let release = tree_of();
    edit_record(&release, &|record| {
        let search = record["shell"]["modules"][0]["search_path"]
            .as_str()
            .expect("a path")
            .to_owned();
        let (package, _) = search
            .rsplit_once("/lib/")
            .expect("the record names a directory under the package's lib");
        let moved = format!("{package}/bin");
        assert_ne!(moved, search, "the record names the pinned directory");
        record["shell"]["modules"][0]["search_path"] = serde_json::json!(moved);
    });
    let refused = assemble(&inputs(&release.tree())).expect_err("another module directory");
    assert!(refused.to_string().contains("the pins name"), "{refused}");

    // A file with a second name, and a link.
    let release = tree_of();
    std::fs::hard_link(
        release.tree().join("bin/kr"),
        release.tree().join("share/kr-again"),
    )
    .expect("a hard link");
    let refused = assemble(&inputs(&release.tree())).expect_err("a hard link");
    assert!(refused.to_string().contains("names"), "{refused}");
    let release = tree_of();
    std::os::unix::fs::symlink("kr", release.tree().join("bin/kr-link")).expect("a link");
    let refused = assemble(&inputs(&release.tree())).expect_err("a link");
    assert!(refused.to_string().contains("link"), "{refused}");
}

/// KR-REQ-07.86: the shipped Zsh started from a copy of the release tree finds its module
/// directory through the search path the manifest names, and a `release.json` whose profile order
/// was edited after it was written is not signed.
///
/// The tree is a tester tree, as `tree_of` makes it: its `sign` passes the check of the tester
/// catalogue root's identifiers, and the refusal that the case asserts is the edited manifest's.
///
/// Not shown here: the Bash and Fish packages, a tree for Windows, or that the profile order the
/// manifest records is the order a shell runs its startup files in.
#[test]
#[ignore = "builds a tree of this checkout's shell packages; it runs with --include-ignored where they are built"]
fn a_relocated_tree_finds_its_modules_through_the_search_path_the_manifest_names() {
    assert!(
        packages().contains(&"zsh"),
        "the Zsh package is not built here"
    );
    let release = tree_of();
    let written = run(&manifest_arguments(&release.tree()));
    assert!(written.status.success(), "{}", why(&written));
    let manifest = manifest_of(&release.tree());
    let zsh = manifest
        .shells
        .iter()
        .find(|listed| listed.shell == "zsh")
        .expect("the Zsh package");
    let module = &zsh.modules[0];

    let elsewhere = tempfile::Builder::new()
        .prefix("kr-relocated-release-")
        .tempdir()
        .expect("a directory");
    let moved = elsewhere.path().join("versions").join("release-2");
    copy_tree(&release.tree(), &moved);
    let identity = &zsh.identity;
    let told = Command::new(moved.join("shells/zsh").join(identity).join("bin/zsh"))
        .args(["-f", "-c", "print -r -- \"module_path=$module_path[1]\"; zmodload zsh/zle && print -r -- zle=loaded"])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .output()
        .expect("zsh starts");
    let said = String::from_utf8_lossy(&told.stdout).into_owned();
    let moved = moved.canonicalize().expect("the copy");
    assert!(
        said.contains(&format!(
            "module_path={}",
            moved.join(module.search_path.as_str()).display()
        )),
        "the module path names the moved tree's directory: {said}\n{}",
        String::from_utf8_lossy(&told.stderr)
    );
    assert!(said.contains("zle=loaded"), "{said}");

    // A profile order edited after the manifest was written is not what the tree makes.
    let mut document: serde_json::Value =
        serde_json::from_slice(&std::fs::read(release.tree().join("release.json")).expect("json"))
            .expect("json");
    let position = manifest
        .shells
        .iter()
        .position(|listed| listed.shell == "zsh")
        .expect("the Zsh package");
    document["signed"]["shells"][position]["profile_order"][0]["arguments"] =
        serde_json::json!(["-f"]);
    std::fs::write(release.tree().join("release.json"), document.to_string()).expect("edited");
    let refused = run(&[
        "sign".to_owned(),
        "--tree".to_owned(),
        release.tree().to_string_lossy().into_owned(),
        "--checkout".to_owned(),
        checkout().to_string_lossy().into_owned(),
        "--key".to_owned(),
        release
            .keys()
            .join("targets-1.pk8")
            .to_string_lossy()
            .into_owned(),
        "--key".to_owned(),
        release
            .keys()
            .join("targets-2.pk8")
            .to_string_lossy()
            .into_owned(),
    ]);
    assert!(!refused.status.success(), "an edited manifest was signed");
    assert!(
        why(&refused).contains("not what the tree"),
        "{}",
        why(&refused)
    );
}

/// A tree is signed by the threshold of keys the root names, and a host's check of
/// what was signed refuses a tree that changed after it, or one that one key signed.
///
/// KR-REQ-07.86, the part about signed artefacts: the tree's `release.json` is signed with the
/// keys of a root made for the run, and `kr-release verify` refuses the tree that one key of the
/// two signed and the tree whose `bin/kr` gained a byte after both did; the tree both signed is the
/// control. The tree is a tester tree, as `tree_of` makes it: its stand-in controller holds the
/// tester catalogue root's identifiers, so both calls of `sign` pass that check. Not shown here: a
/// change to a module or to a file other than `bin/kr`, a code signature on an executable or a
/// module, the published release's signatures, or the production channel's root, which the root
/// made for the run is not.
#[test]
#[ignore = "builds a tree of this checkout's shell packages; it runs with --include-ignored where they are built"]
fn a_signed_tree_verifies_and_a_changed_or_short_signed_one_does_not() {
    let release = tree_of();
    let tree = release.tree().to_string_lossy().into_owned();
    let checkout = checkout().to_string_lossy().into_owned();
    let key = |n: u32| {
        release
            .keys()
            .join(format!("targets-{n}.pk8"))
            .to_string_lossy()
            .into_owned()
    };
    let root = release
        .keys()
        .join("root.json")
        .to_string_lossy()
        .into_owned();

    let written = run(&manifest_arguments(&release.tree()));
    assert!(written.status.success(), "{}", why(&written));
    let sign = |keys: &[&str]| {
        let mut arguments = vec![
            "sign".to_owned(),
            "--tree".to_owned(),
            tree.clone(),
            "--checkout".to_owned(),
            checkout.clone(),
        ];
        for key in keys {
            arguments.push("--key".to_owned());
            arguments.push((*key).to_owned());
        }
        run(&arguments)
    };
    let verify = || {
        run(&[
            "verify".to_owned(),
            "--tree".to_owned(),
            tree.clone(),
            "--root".to_owned(),
            root.clone(),
        ])
    };

    // One key of a two-key threshold does not meet it.
    let one = sign(&[&key(1)]);
    assert!(one.status.success(), "{}", why(&one));
    assert!(!verify().status.success(), "one key of two signed it");

    // Both do, and the control passes.
    let written = run(&manifest_arguments(&release.tree()));
    assert!(written.status.success(), "{}", why(&written));
    let both = sign(&[&key(1), &key(2)]);
    assert!(both.status.success(), "{}", why(&both));
    let control = verify();
    assert!(control.status.success(), "{}", why(&control));

    // One byte of one file changed after signing.
    let program = release.tree().join("bin/kr");
    let mut bytes = std::fs::read(&program).expect("a program");
    bytes.push(b'\n');
    std::fs::write(&program, bytes).expect("a program");
    let changed = verify();
    assert!(
        !changed.status.success(),
        "a tree changed after signing verified"
    );
    assert!(
        why(&changed).contains("not what its manifest says"),
        "{}",
        why(&changed)
    );
}

/// KR-REQ-07.86: a Windows release carries the PowerShell package as files, with no shell build to
/// state, and its executables are the `.exe` programs of `bin/`; a file of the package that is not
/// the checkout's, and a directory under `shells/` that is no part of it, are refused, and the
/// unedited tree is the control. A module script as Authenticode leaves it, the checkout's text and
/// then the block of signature comment lines, is the checkout's; a signed script of another text,
/// and code after the marker, are refused. Not shown here: that a script is signed, or that
/// PowerShell loads it under a policy that asks for signed scripts.
///
/// KR-REQ-08.41, the part about the private pinned terminfo: the tree carries the compiled database
/// under both names a library looks for it by, equal to the bytes the pinned entry compiles to, and
/// a tree without either name, or with a copy that differs, is refused by name (for a copy that
/// differs, one of the two names). Not shown here: that the responder agrees with the database, the
/// SSH baseline, or a tree for any target but Windows.
///
/// KR-REQ-08.11, the part about the capability manifest: the tree carries the manifest this
/// checkout commits, and a tree without it, or with a copy that differs, is refused by name. Not
/// shown here: a tree for any target but Windows. That the signature of the release manifest covers
/// it is shown by `the_signature_of_a_windows_tree_covers_the_capability_manifest`.
#[test]
fn a_windows_tree_carries_the_powershell_package_as_files() {
    let (_directory, tree) = windows_tree();

    let manifest = manifest_of(&tree);
    assert!(manifest.shells.is_empty(), "no shell build is stated");
    let listed = |path: &str| {
        manifest
            .files
            .iter()
            .find(|file| file.path.as_str() == path)
    };
    assert_eq!(
        listed("bin/kr.exe").map(|file| file.mode),
        Some(FileMode::Executable)
    );
    assert_eq!(
        listed("shells/psreadline/module/KalaReach.ShellBridge.psd1").map(|file| file.mode),
        Some(FileMode::Regular)
    );
    assert!(listed("shells/psreadline/startup/kr-profile.ps1").is_some());

    // The terminal the release was qualified against: the manifest of its capabilities, and the
    // compiled terminfo database under both names a library looks for it by. A release for any
    // target carries them, Windows included, as the statement of what the release ships.
    let compiled = kr_term::terminfo::compiled().expect("the pinned database compiles");
    let database = [
        "share/terminfo/x/xterm-256color",
        "share/terminfo/78/xterm-256color",
    ];
    for path in database {
        assert_eq!(
            listed(path).map(|file| file.mode),
            Some(FileMode::Regular),
            "{path} is listed"
        );
        assert_eq!(
            std::fs::read(tree.join(path)).expect("the database"),
            compiled
        );
    }
    let capabilities = tree.join("share/terminal-capabilities.json");
    assert!(listed("share/terminal-capabilities.json").is_some());
    assert_eq!(
        std::fs::read(&capabilities).expect("the manifest"),
        std::fs::read(checkout().join("fixtures/terminal/capabilities.json"))
            .expect("the committed manifest"),
        "the tree carries the manifest this checkout commits"
    );
    // A tree that lacks either, or whose copy is not the checkout's, is refused by name.
    for path in [database[1], database[0], "share/terminal-capabilities.json"] {
        let file = tree.join(path);
        let original = std::fs::read(&file).expect("a file of the tree");
        std::fs::remove_file(&file).expect("removed");
        // A directory the file leaves empty is refused first, as a tree never holds one, so the
        // directory goes with it and the refusal is the one for the missing file.
        let directory = file.parent().expect("a directory").to_owned();
        let emptied = std::fs::read_dir(&directory)
            .expect("the directory")
            .next()
            .is_none();
        if emptied {
            std::fs::remove_dir(&directory).expect("an empty directory goes");
        }
        let refused = run(&manifest_arguments_for(&tree, WINDOWS, "windows=10.0"));
        assert!(!refused.status.success(), "{path} is gone");
        assert!(
            why(&refused).contains(&format!("the tree carries no {path}")),
            "{}",
            why(&refused)
        );
        std::fs::create_dir_all(&directory).expect("put the directory back");
        std::fs::write(&file, &original).expect("put back");
    }
    for path in [database[0], "share/terminal-capabilities.json"] {
        let file = tree.join(path);
        let original = std::fs::read(&file).expect("a file of the tree");
        let mut edited = original.clone();
        edited.push(b'\n');
        std::fs::write(&file, edited).expect("edited");
        let refused = run(&manifest_arguments_for(&tree, WINDOWS, "windows=10.0"));
        assert!(!refused.status.success(), "{path} is changed");
        assert!(why(&refused).contains(path), "{}", why(&refused));
        std::fs::write(&file, &original).expect("put back");
    }

    // A file of the PowerShell package that is not the checkout's: the module a policy that asks for
    // signed scripts would load, edited after it was copied.
    let module = tree.join("shells/psreadline/module/KrBridge.ps1");
    let original = std::fs::read(&module).expect("a module script");
    let mut edited = original.clone();
    edited.extend_from_slice(b"\n# another\n");
    std::fs::write(&module, edited).expect("edited");
    let refused = run(&manifest_arguments_for(&tree, WINDOWS, "windows=10.0"));
    assert!(!refused.status.success());
    assert!(
        why(&refused).contains("shells/psreadline"),
        "{}",
        why(&refused)
    );
    std::fs::write(&module, &original).expect("put back");
    let again = run(&manifest_arguments_for(&tree, WINDOWS, "windows=10.0"));
    assert!(again.status.success(), "{}", why(&again));

    // The same script as Authenticode leaves it: the checkout's text, then the block of comment
    // lines the signing appends. The manifest of a signed tree is written again, so it takes it.
    let block: &[u8] =
        b"\r\n# SIG # Begin signature block\r\n# MIIabcdefgh\r\n# SIG # End signature block\r\n";
    let with = |text: &[u8], tail: &[u8]| [text, tail].concat();
    std::fs::write(&module, with(&original, block)).expect("signed");
    let signed = run(&manifest_arguments_for(&tree, WINDOWS, "windows=10.0"));
    assert!(
        signed.status.success(),
        "a signed script is the checkout's: {}",
        why(&signed)
    );
    // A signed script whose text is not the checkout's, and a marker followed by code.
    for (what, bytes) in [
        (
            "a signed script of another text",
            with(&with(&original, b"\n# another\n"), block),
        ),
        (
            "code after the marker",
            with(
                &original,
                b"\r\n# SIG # Begin signature block\r\nWrite-Host smuggled\r\n",
            ),
        ),
    ] {
        std::fs::write(&module, bytes).expect("edited");
        let refused = run(&manifest_arguments_for(&tree, WINDOWS, "windows=10.0"));
        assert!(!refused.status.success(), "{what}");
        assert!(
            why(&refused).contains("shells/psreadline"),
            "{what}: {}",
            why(&refused)
        );
    }
    std::fs::write(&module, &original).expect("put back");

    // Another directory under `shells/` is no shell package of a Windows release.
    std::fs::create_dir_all(tree.join("shells/another")).expect("a directory");
    std::fs::write(tree.join("shells/another/file"), "x").expect("a file");
    let refused = run(&manifest_arguments_for(&tree, WINDOWS, "windows=10.0"));
    assert!(!refused.status.success());
    assert!(
        why(&refused).contains("shells/psreadline"),
        "{}",
        why(&refused)
    );
}

/// What a channel root asks for: for each role the number of keys it names and how many of them
/// must sign, and how many keys the root holds in all.
fn root_shape(root: &Path) -> serde_json::Value {
    let document: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root).expect("a root")).expect("JSON");
    let signed = &document["signed"];
    let mut roles = serde_json::Map::new();
    for role in ["root", "targets", "snapshot", "timestamp"] {
        let named = &signed["roles"][role];
        roles.insert(
            role.to_owned(),
            serde_json::json!({
                "keys": named["keyids"].as_array().expect("key identifiers").len(),
                "threshold": named["threshold"],
            }),
        );
    }
    serde_json::json!({
        "roles": roles,
        "keys": signed["keys"].as_object().expect("keys").len(),
    })
}

/// KR-REQ-08.11, the part about the capability manifest's signature: `release.json`, which lists
/// `share/terminal-capabilities.json` with its digest, is signed by both targets keys of a root made
/// for the run, and the release tool's `verify` accepts it; a tree that one key signed is refused
/// with the threshold's words, a byte added to the capability manifest after signing is refused,
/// and so is a byte changed in it with its length kept, which only the digest the signature covers
/// can tell. The run's root has the shape of the committed tester channel's root (one key for the
/// root role, two targets keys that must both sign, five keys in all) and is not that root.
///
/// KR-REQ-07.86, the part about signed artefacts: the same for a module of the PowerShell package
/// and for a program: a byte added to either, a byte changed in either with its length kept, a
/// program removed and an ordinary file added are each refused, with the release tool's own counts
/// of the files that differ, are missing and are not listed, and the tree put back is the control.
///
/// Not shown here: that a Windows release's manifest is signed under any channel (none is yet, and
/// the root here is the run's own); the keys of the tester channel or the production channel; the
/// published release's signatures; an Authenticode signature on a program or a module; or the
/// host's own check of the files it installs, which has words of its own. The file check shown is
/// the release tool's.
#[test]
fn a_signed_windows_tree_refuses_a_changed_missing_or_added_file() {
    let (directory, tree) = windows_tree();
    let keys = directory.path().join("keys");
    assert_eq!(
        root_shape(&keys.join("root.json")),
        root_shape(&checkout().join("release/tester-channel/root.json")),
        "the run's root has the shape of the committed tester channel's root"
    );
    let tree_argument = tree.to_string_lossy().into_owned();
    let checkout_argument = checkout().to_string_lossy().into_owned();
    let root_argument = keys.join("root.json").to_string_lossy().into_owned();
    let key = |n: u32| {
        keys.join(format!("targets-{n}.pk8"))
            .to_string_lossy()
            .into_owned()
    };
    let sign = |signing: &[String]| {
        let mut arguments = vec![
            "sign".to_owned(),
            "--tree".to_owned(),
            tree_argument.clone(),
            "--checkout".to_owned(),
            checkout_argument.clone(),
        ];
        for path in signing {
            arguments.push("--key".to_owned());
            arguments.push(path.clone());
        }
        run(&arguments)
    };
    let verify = || {
        run(&[
            "verify".to_owned(),
            "--tree".to_owned(),
            tree_argument.clone(),
            "--root".to_owned(),
            root_argument.clone(),
        ])
    };

    // One key of a two-key threshold signs, and the tree does not verify against the threshold.
    let one = sign(&[key(1)]);
    assert!(one.status.success(), "{}", why(&one));
    let short = verify();
    assert!(!short.status.success(), "one key of two signed it");
    assert!(
        why(&short).contains("not signed by the number of keys the root names for the role"),
        "{}",
        why(&short)
    );

    // Both sign, and the control passes.
    let both = sign(&[key(1), key(2)]);
    assert!(both.status.success(), "{}", why(&both));
    let control = verify();
    assert!(control.status.success(), "{}", why(&control));

    // The three files below are listed in what the signature covers.
    let manifest = manifest_of(&tree);
    let covered = [
        "share/terminal-capabilities.json",
        "shells/psreadline/module/KalaReach.ShellBridge.psd1",
        "bin/kr.exe",
    ];
    for path in covered {
        assert!(
            manifest.files.iter().any(|file| file.path.as_str() == path),
            "{path} is listed in the signed manifest"
        );
    }

    // Each edited in two ways, one at a time and put back after each: a byte added, which changes
    // the length, and a byte changed with the length kept, which only the digest can tell.
    for path in covered {
        let file = tree.join(path);
        let original = std::fs::read(&file).expect("a file of the tree");
        assert!(!original.is_empty(), "{path} holds a byte to change");
        let mut added = original.clone();
        added.push(b'\n');
        let mut changed = original.clone();
        changed[0] ^= 1;
        assert_eq!(changed.len(), original.len(), "{path}: the length is kept");
        assert_ne!(changed, original, "{path}: a byte differs");
        for (what, edited) in [("gained a byte", added), ("had a byte changed", changed)] {
            std::fs::write(&file, edited).expect("edited");
            let refused = verify();
            assert!(
                !refused.status.success(),
                "{path} {what} after signing and the tree verified"
            );
            assert!(
                why(&refused)
                    .contains("1 of its files differ, 0 listed are missing and 0 are not listed"),
                "{path} {what}: {}",
                why(&refused)
            );
            std::fs::write(&file, &original).expect("put back");
            let restored = verify();
            assert!(
                restored.status.success(),
                "{path} {what}, put back: {}",
                why(&restored)
            );
        }
    }

    // A program removed from a directory that keeps other files, and put back.
    let program = tree.join("bin/kr.exe");
    let original = std::fs::read(&program).expect("a program");
    std::fs::remove_file(&program).expect("removed");
    let missing = verify();
    assert!(
        !missing.status.success(),
        "a program was removed after signing and the tree verified"
    );
    assert!(
        why(&missing).contains("0 of its files differ, 1 listed are missing and 0 are not listed"),
        "{}",
        why(&missing)
    );
    std::fs::write(&program, &original).expect("put back");

    // An ordinary file the manifest does not list, other than the manifest's own file, and removed.
    let extra = tree.join("share/extra.txt");
    std::fs::write(&extra, "an ordinary file\n").expect("added");
    let added = verify();
    assert!(
        !added.status.success(),
        "a file was added after signing and the tree verified"
    );
    assert!(
        why(&added).contains("0 of its files differ, 0 listed are missing and 1 are not listed"),
        "{}",
        why(&added)
    );
    std::fs::remove_file(&extra).expect("removed");
    let again = verify();
    assert!(again.status.success(), "{}", why(&again));
}

/// KR-REQ-08.11, the part about the signed capability manifest, as a fixture: a tree for Windows is
/// signed under a root and two keys that the case makes in its own temporary folder, and the release
/// manifest lists `share/terminal-capabilities.json` with the length and the SHA-256 digest of the
/// manifest this checkout commits. As many keys as the root's targets threshold signed it, and
/// `kr-release verify` passes: the control. That tool checks the signatures with `verify_manifest`,
/// the function the host's update check calls, and then checks the files against the manifest. A
/// byte added to the capability manifest after signing, or one changed so that its length stays, is
/// refused as a tree that is not what its manifest says, and with the original bytes the tree
/// passes. The same file changed again, with its entry in `release.json` edited to match (the
/// digest, and the length where it changed) and no new signature, is refused for want of a
/// signature, though the check of the files alone accepts that tree; the document written again
/// with the entry as signed passes. Not shown here: that a published release, signed under an
/// update channel's own root and not one made for the run, carries a signed capability manifest,
/// who holds the keys of such a root, that the host's update flow refuses the same trees (it checks
/// the files with its own function), or a tree for any target but Windows.
#[test]
fn the_signature_of_a_windows_tree_covers_the_capability_manifest() {
    const CAPABILITIES: &str = "share/terminal-capabilities.json";
    let (directory, tree) = windows_tree();
    let keys = directory.path().join("keys");
    let text = |path: &Path| path.to_str().expect("utf-8").to_owned();
    let committed = std::fs::read(checkout().join("fixtures/terminal/capabilities.json"))
        .expect("the committed manifest");
    let file = tree.join(CAPABILITIES);
    let digest_of = |bytes: &[u8]| Digest256::from_bytes(Sha256::digest(bytes).into());
    let length_of = |bytes: &[u8]| U64::from(u64::try_from(bytes.len()).expect("a length"));
    let verify = |step: &str| {
        tool(
            &[
                "verify",
                "--tree",
                &text(&tree),
                "--root",
                &text(&keys.join("root.json")),
            ],
            step,
        )
    };

    // (a) The release manifest lists the capability manifest, with the length and digest of the
    // file this checkout commits.
    let manifest = manifest_of(&tree);
    let Some(listed) = manifest
        .files
        .iter()
        .find(|file| file.path.as_str() == CAPABILITIES)
    else {
        panic!("step a: the release manifest lists the capability manifest");
    };
    assert_eq!(listed.mode, FileMode::Regular, "step a: a regular file");
    assert_eq!(
        listed.length,
        length_of(&committed),
        "step a: its length is the committed file's"
    );
    assert_eq!(
        listed.sha256,
        digest_of(&committed),
        "step a: its digest is the committed file's"
    );

    // (b) Both keys sign, as many as the root's targets threshold, and the tool's `verify` passes:
    // it checks the signatures with `verify_manifest`, the function the host's update check calls.
    let mut arguments = vec![
        "sign".to_owned(),
        "--tree".to_owned(),
        text(&tree),
        "--checkout".to_owned(),
        text(&checkout()),
    ];
    for number in [1, 2] {
        arguments.push("--key".to_owned());
        arguments.push(text(&keys.join(format!("targets-{number}.pk8"))));
    }
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    let signed = tool(&arguments, "step b: sign");
    assert!(signed.status.success(), "step b: {}", why(&signed));
    let read = |path: &Path| -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(path).expect("a document")).expect("JSON")
    };
    let threshold = read(&keys.join("root.json"))["signed"]["roles"]["targets"]["threshold"]
        .as_u64()
        .expect("step b: the root states a threshold for the targets role");
    assert!(threshold >= 2, "step b: a threshold of more than one key");
    let signatures = read(&tree.join(MANIFEST_FILE))["signatures"]
        .as_array()
        .expect("step b: the signatures")
        .len();
    assert_eq!(
        u64::try_from(signatures).expect("a count"),
        threshold,
        "step b: the keys that signed are as many as the threshold"
    );
    let control = verify("step b: verify");
    assert!(
        control.status.success(),
        "step b: the signed tree is refused: {}",
        why(&control)
    );

    // The two edits that steps (c) and (d) plant: one byte added, and one byte changed so that the
    // length stays, which a check of lengths alone could not tell from the committed file.
    let mut longer = committed.clone();
    longer.push(b' ');
    let mut same_length = committed.clone();
    let last = same_length
        .last_mut()
        .expect("the committed manifest has bytes");
    *last = if *last == b' ' { b'\t' } else { b' ' };
    let edits = [
        ("one byte added", &longer),
        ("one byte changed", &same_length),
    ];

    // (c) The capability manifest changed after signing: the tree is not what its manifest says,
    // and the one file that differs is that one.
    for (what, edited) in edits {
        std::fs::write(&file, edited).expect("the manifest changed");
        let refused = verify(&format!("step c: verify ({what})"));
        assert!(
            !refused.status.success(),
            "step c: {what}: a tree whose capability manifest changed after signing verified"
        );
        assert!(
            why(&refused).contains(
                "not what its manifest says: 1 of its files differ, 0 listed are missing and 0 are not listed"
            ),
            "step c: {what}: {}",
            why(&refused)
        );
    }

    // (d) The original bytes again, and the tree passes. Then, for each edit: the release
    // manifest's entry for the file is written again as it was signed, through the path that edits
    // it below, and the tree passes; the file is changed and the entry is edited to match, with no
    // new signature.
    std::fs::write(&file, &committed).expect("the original bytes");
    let restored = verify("step d: verify with the original bytes");
    assert!(
        restored.status.success(),
        "step d: the original bytes are refused: {}",
        why(&restored)
    );
    let rewrite = |entry: ReleaseFile| {
        let mut document = read(&tree.join(MANIFEST_FILE));
        let slot = document["signed"]["files"]
            .as_array_mut()
            .expect("step d: the files")
            .iter_mut()
            .find(|slot| slot["path"] == CAPABILITIES)
            .expect("step d: the entry");
        *slot = serde_json::to_value(entry).expect("an entry");
        std::fs::write(
            tree.join(MANIFEST_FILE),
            serde_json::to_string_pretty(&document).expect("a document"),
        )
        .expect("the document written again");
    };
    for (what, edited) in edits {
        std::fs::write(&file, &committed).expect("the original bytes");
        rewrite(listed.clone());
        let again = verify(&format!("step d: verify the document as signed ({what})"));
        assert!(
            again.status.success(),
            "step d: {what}: the document written again as signed is refused: {}",
            why(&again)
        );
        std::fs::write(&file, edited).expect("the manifest edited");
        rewrite(ReleaseFile {
            path: listed.path.clone(),
            length: length_of(edited),
            sha256: digest_of(edited),
            mode: listed.mode,
        });
        check_files(&tree, &manifest_of(&tree))
            .expect("step d: the edited document says what the tree now is");
        let unsigned = verify(&format!("step d: verify the edited document ({what})"));
        assert!(
            !unsigned.status.success(),
            "step d: {what}: a document edited with no new signature verified"
        );
        assert!(
            why(&unsigned).contains("not signed by the number of keys the root names for the role"),
            "step d: {what}: {}",
            why(&unsigned)
        );
    }
}

/// The root-role key identifiers of this checkout's tester bundle, read from its root file when the
/// case runs: the cases below hold them in memory and never show one.
fn tester_identifiers() -> Vec<String> {
    let document: serde_json::Value = serde_json::from_slice(
        &std::fs::read(checkout().join("bundled-plugins-tester/metadata/root.json"))
            .expect("the tester bundle's root file"),
    )
    .expect("JSON");
    let identifiers: Vec<String> = document["signed"]["roles"]["root"]["keyids"]
        .as_array()
        .expect("the root role's key identifiers")
        .iter()
        .map(|id| id.as_str().expect("an identifier is text").to_owned())
        .collect();
    assert!(!identifiers.is_empty(), "the root file names no identifier");
    assert!(
        identifiers.iter().all(|id| id.len() == 64),
        "the root file names an identifier that is not 64 characters long"
    );
    identifiers
}

/// The words of a refusal with each identifier replaced, so that a failure never shows one.
fn without(words: &str, identifiers: &[String]) -> String {
    identifiers.iter().fold(words.to_owned(), |words, id| {
        words.replace(id.as_str(), "[an identifier]")
    })
}

/// One call of `kr-release` with arguments held as text, under the bound.
fn run_bounded(arguments: &[String], step: &str) -> Output {
    let borrowed: Vec<&str> = arguments.iter().map(String::as_str).collect();
    tool(&borrowed, step)
}

/// A call of `check` or `sign` over `tree` against `checkout`; `sign` is given both of the run's
/// targets keys.
fn check_or_sign(command: &str, tree: &Path, checkout: &Path, keys: &Path) -> Output {
    let mut arguments = vec![
        command.to_owned(),
        "--tree".to_owned(),
        tree.to_string_lossy().into_owned(),
        "--checkout".to_owned(),
        checkout.to_string_lossy().into_owned(),
    ];
    if command == "sign" {
        for key in ["targets-1.pk8", "targets-2.pk8"] {
            arguments.push("--key".to_owned());
            arguments.push(keys.join(key).to_string_lossy().into_owned());
        }
    }
    run_bounded(&arguments, command)
}

/// A call of `verify` over `tree` against the root of the run.
fn verify_under(tree: &Path, keys: &Path) -> Output {
    run_bounded(
        &[
            "verify".to_owned(),
            "--tree".to_owned(),
            tree.to_string_lossy().into_owned(),
            "--root".to_owned(),
            keys.join("root.json").to_string_lossy().into_owned(),
        ],
        "verify",
    )
}

/// A checkout that is this one in every file but the tester bundle's: each of its entries is a link
/// to this checkout's, and the tester bundle's folder holds the root file alone, which names the one
/// root-role key identifier given. A production cut reads nothing else of that folder.
fn checkout_naming(identifier: &str) -> tempfile::TempDir {
    let stand_in = tempfile::tempdir().expect("a directory");
    for entry in std::fs::read_dir(checkout()).expect("the checkout") {
        let entry = entry.expect("an entry");
        let name = entry.file_name();
        if name == ".git" || name == "bundled-plugins-tester" {
            continue;
        }
        std::os::unix::fs::symlink(entry.path(), stand_in.path().join(&name)).expect("a link");
    }
    let root = stand_in
        .path()
        .join("bundled-plugins-tester/metadata/root.json");
    std::fs::create_dir_all(root.parent().expect("a parent")).expect("a folder");
    std::fs::write(
        &root,
        serde_json::json!({ "signed": { "roles": { "root": { "keyids": [identifier] } } } })
            .to_string(),
    )
    .expect("a root file");
    stand_in
}

#[test]
fn a_manifest_that_spells_an_identifier_with_an_escape_passes_check_and_is_refused_by_sign() {
    let (directory, tree) = windows_tree();
    check_manifest_escape(
        &tree,
        &directory.path().join("keys"),
        &manifest_arguments_for(&tree, WINDOWS, "windows=10.0"),
    );
}

#[test]
#[ignore = "builds a tree of this checkout's shell packages; it runs with --include-ignored where they are built"]
fn a_tester_tree_excludes_identifiers_from_both_forms_of_the_manifest() {
    let release = tree_of();
    check_manifest_escape(
        &release.tree(),
        &release.keys(),
        &manifest_arguments(&release.tree()),
    );
}

/// The manifest lists a file whose name is an identifier. Both commands refuse its plain
/// spelling. A JSON escape hides it from the byte scan in `check`, but `sign` must find it
/// in the serialised output before writing anything.
fn check_manifest_escape(tree: &Path, keys: &Path, arguments: &[String]) {
    let identifiers = tester_identifiers();
    let name = identifiers[0].as_str();
    let manifest = tree.join(MANIFEST_FILE);

    std::fs::write(
        tree.join("share").join(name),
        "a file with plain contents\n",
    )
    .expect("a file named by an identifier");
    let written = run_bounded(arguments, "manifest");
    assert!(
        written.status.success(),
        "{}",
        without(&why(&written), &identifiers)
    );
    let plain = std::fs::read_to_string(&manifest).expect("the manifest");
    for command in ["check", "sign"] {
        let as_written = check_or_sign(command, tree, &checkout(), keys);
        assert!(
            !as_written.status.success(),
            "{command} passed a manifest that holds an identifier as text"
        );
        let words = why(&as_written);
        assert!(
            words.contains("release.json holds 1"),
            "{}",
            without(&words, &identifiers)
        );
        assert!(!words.contains(name), "a value is shown");
        assert!(
            std::fs::read_to_string(&manifest).expect("the manifest") == plain,
            "{command} changed the manifest"
        );
    }

    // The first character of the entry's path, written as a JSON escape of one character.
    let escaped = plain.replace(
        &format!("share/{name}"),
        &format!("share/\\u{:04x}{}", name.as_bytes()[0], &name[1..]),
    );
    assert!(escaped != plain, "the escape changed nothing");
    assert!(
        !escaped.contains(name),
        "the escaped manifest still holds an identifier as text"
    );
    std::fs::write(&manifest, &escaped).expect("the escaped manifest");

    let passed = check_or_sign("check", tree, &checkout(), keys);
    assert!(
        passed.status.success(),
        "{}",
        without(&why(&passed), &identifiers)
    );
    let refused = check_or_sign("sign", tree, &checkout(), keys);
    assert!(
        !refused.status.success(),
        "sign saved a manifest that holds an identifier"
    );
    let words = why(&refused);
    assert!(
        words.contains("release.json holds 1"),
        "{}",
        without(&words, &identifiers)
    );
    assert!(!words.contains(name), "a value is shown");
    assert!(
        std::fs::read(&manifest).expect("the manifest") == escaped.into_bytes(),
        "sign wrote the manifest"
    );
}

/// A second set of keys that the tree's update root does not name, made in `directory`, and the
/// identifier of one of its targets keys. The tree's own `share/update-root.json` names the keys of
/// the run's root, so a signer from that root would put its identifier in a file of the tree; a
/// signer from this set puts it nowhere but in the signatures that `sign` saves.
fn keys_apart(directory: &Path) -> (PathBuf, String) {
    let apart = directory.join("keys-apart");
    let made = run_bounded(
        &[
            "dev-keys".to_owned(),
            "--out".to_owned(),
            apart.to_string_lossy().into_owned(),
        ],
        "the keys apart",
    );
    assert!(made.status.success(), "{}", why(&made));
    let root: serde_json::Value =
        serde_json::from_slice(&std::fs::read(apart.join("root.json")).expect("the root"))
            .expect("JSON");
    let signer = root["signed"]["roles"]["targets"]["keyids"][0]
        .as_str()
        .expect("a targets key identifier")
        .to_owned();
    (apart, signer)
}

/// A signer's own identifier: `sign` puts the identifier of each key in the signatures it saves, so
/// a production tree signed with a key whose identifier the tester bundle's root file names as a
/// root-role identifier would save the identifier in `release.json`, though no file of the tree
/// holds it. The keys here are a set that the tree's update root does not name, and the checkout
/// names the identifier of one of them. `sign` with both refuses in the form of the production
/// refusal, with the file and the count and no value, and writes nothing.
#[test]
fn sign_refuses_a_signature_by_a_key_that_the_tester_root_names_and_writes_nothing() {
    let (directory, tree) = windows_tree();
    let (apart, signer) = keys_apart(directory.path());
    let named = checkout_naming(&signer);
    let manifest = tree.join(MANIFEST_FILE);
    let before = std::fs::read(&manifest).expect("the manifest");

    let refused = check_or_sign("sign", &tree, named.path(), &apart);
    assert!(
        !refused.status.success(),
        "sign saved signatures that carry an identifier of the tester catalogue root"
    );
    let words = why(&refused);
    assert!(
        words.contains("release.json holds 1"),
        "{}",
        without(&words, std::slice::from_ref(&signer))
    );
    assert!(
        words.contains("tester catalogue root"),
        "{}",
        without(&words, std::slice::from_ref(&signer))
    );
    assert!(!words.contains(signer.as_str()), "a value is shown");
    assert_eq!(
        std::fs::read(&manifest).expect("the manifest"),
        before,
        "sign wrote the manifest"
    );
}

/// The control of the case above and of the escaped form: the same clean tree, signed against a
/// checkout whose tester bundle's root file names an identifier that no key of the run has. `sign`
/// with the keys apart writes, which is the case above with a root that names none of them; then
/// `sign` with the keys of the tree's own root writes and `verify` passes the saved manifest. So the
/// refusals of the two cases cannot come from a `sign` that always refuses.
#[test]
fn sign_writes_a_production_tree_when_the_tester_root_names_none_of_its_keys() {
    let (directory, tree) = windows_tree();
    let keys = directory.path().join("keys");
    let (apart, _) = keys_apart(directory.path());
    let named = checkout_naming(&"a".repeat(64));
    let manifest = tree.join(MANIFEST_FILE);
    let before = std::fs::read(&manifest).expect("the manifest");

    let signed_apart = check_or_sign("sign", &tree, named.path(), &apart);
    assert!(signed_apart.status.success(), "{}", why(&signed_apart));
    assert_ne!(
        std::fs::read(&manifest).expect("the manifest"),
        before,
        "sign wrote nothing with the keys apart"
    );

    let signed = check_or_sign("sign", &tree, named.path(), &keys);
    assert!(signed.status.success(), "{}", why(&signed));
    let verified = verify_under(&tree, &keys);
    assert!(verified.status.success(), "{}", why(&verified));
}

/// `check` of a tester tree prints the one line that shows the tree was held to the identifiers: the
/// number of the tester catalogue root's key identifiers that its controller holds, twice (held of
/// all), and no identifier's text. The tree is a tester tree, as `tree_of` makes it, and `check`
/// passes it, which is the control of the line.
/// No row holds the line: this case alone does, in the release tree workflow's own step.
#[test]
#[ignore = "builds a tree of this checkout's shell packages; it runs with --include-ignored where they are built"]
fn check_of_a_tester_tree_prints_how_many_identifiers_its_controller_holds() {
    let release = tree_of();
    let identifiers = tester_identifiers();
    let written = run_bounded(&manifest_arguments(&release.tree()), "manifest");
    assert!(
        written.status.success(),
        "{}",
        without(&why(&written), &identifiers)
    );
    let checked = check_or_sign("check", &release.tree(), &checkout(), &release.keys());
    assert!(
        checked.status.success(),
        "{}",
        without(&why(&checked), &identifiers)
    );
    let said = String::from_utf8_lossy(&checked.stdout).into_owned();
    let count = identifiers.len();
    assert_eq!(
        said.trim(),
        format!(
            "the controller holds {count} of the tester catalogue root's {count} key identifiers"
        ),
        "the line that check prints"
    );
    for identifier in &identifiers {
        assert!(!said.contains(identifier.as_str()), "a value is shown");
    }
}

/// A checkout that is this one in every file, as links, except that the index and the targets
/// metadata of the bundle folder `unreadable_bundle` (`bundled-plugins` for the production bundle,
/// `bundled-plugins-tester` for the tester bundle) cannot be read: a folder stands where each file
/// was. A cut that reads that bundle stops on them, and a cut of the other kind never reads them.
fn checkout_without_the_index_of(unreadable_bundle: &str) -> tempfile::TempDir {
    let stand_in = tempfile::tempdir().expect("a directory");
    let own = checkout().join(unreadable_bundle);
    for entry in std::fs::read_dir(checkout()).expect("the checkout") {
        let entry = entry.expect("an entry");
        let name = entry.file_name();
        if name == ".git" || name == unreadable_bundle {
            continue;
        }
        std::os::unix::fs::symlink(entry.path(), stand_in.path().join(&name)).expect("a link");
    }
    let bundle = stand_in.path().join(unreadable_bundle);
    std::fs::create_dir_all(&bundle).expect("a folder");
    for entry in std::fs::read_dir(&own).expect("the bundle") {
        let entry = entry.expect("an entry");
        let name = entry.file_name();
        let unreadable = match name.to_str() {
            Some("targets") => Some("index.json"),
            Some("metadata") => Some("targets.json"),
            _ => None,
        };
        let Some(unreadable) = unreadable else {
            std::os::unix::fs::symlink(entry.path(), bundle.join(&name)).expect("a link");
            continue;
        };
        let folder = bundle.join(&name);
        std::fs::create_dir_all(&folder).expect("a folder");
        for inner in std::fs::read_dir(entry.path()).expect("a folder of the bundle") {
            let inner = inner.expect("an entry");
            if inner.file_name() == unreadable {
                std::fs::create_dir(folder.join(unreadable)).expect("a folder in its place");
            } else {
                std::os::unix::fs::symlink(inner.path(), folder.join(inner.file_name()))
                    .expect("a link");
            }
        }
    }
    stand_in
}

/// The manifest side of the one selection of the bundle: `assemble` reads the bundle of the cut's
/// own kind. The checkout makes a tester cut (its `release/` folder is the tester channel's) and the
/// target is not a Windows one. With the production bundle's index and targets metadata unreadable,
/// the command gets as far as the shells, which the tree lacks, and refuses for them: it read the
/// tester bundle's record and no other. A manifest that read the production bundle would stop on its
/// index instead, and the shells' words would not come. The control is the same tree with the
/// tester bundle unreadable and the production bundle readable: the refusal is then the tester
/// bundle's own, and the shells' words do not come, so the first half cannot pass on an `assemble`
/// that reads no agents' record before the shells. The tree is a stand-in: the programs of the
/// target and the share folder of a Windows tree, which holds the files `assemble` checks first.
/// The case needs no built shell package, so it runs in an ordinary run. A tester tree's manifest
/// that carries the tester bundle's record needs the built packages and is held by no case of this
/// file.
#[test]
fn the_manifest_of_a_tester_cut_reads_the_tester_bundle_and_not_the_production_one() {
    const DARWIN: &str = "aarch64-apple-darwin";
    let (directory, windows) = windows_tree();
    let tree = directory.path().join("darwin");
    copy_tree(&windows.join("share"), &tree.join("share"));
    std::fs::create_dir_all(tree.join("bin")).expect("bin");
    for program in kr_protocol::update::required_programs(DARWIN) {
        std::fs::write(tree.join("bin").join(program), "a stand-in program").expect("a program");
    }
    let manifest_against = |stand_in: &Path| {
        let mut arguments = manifest_arguments_for(&tree, DARWIN, "macos=14.0");
        let at = arguments
            .iter()
            .position(|argument| argument == "--checkout")
            .expect("the checkout argument")
            + 1;
        arguments[at] = stand_in.to_string_lossy().into_owned();
        run_bounded(&arguments, "manifest")
    };

    let production_unreadable = checkout_without_the_index_of("bundled-plugins");
    let refused = manifest_against(production_unreadable.path());
    assert!(
        !refused.status.success(),
        "a tree with no shell package was given a manifest"
    );
    let words = why(&refused);
    assert!(
        words.contains("carries the packages"),
        "the manifest did not get as far as the shells: {words}"
    );
    assert!(
        !words.contains("cannot be read"),
        "the manifest read a file that the tester cut has no use for: {words}"
    );

    // The control: the tester bundle's own index cannot be read, and the refusal is its own.
    let tester_unreadable = checkout_without_the_index_of("bundled-plugins-tester");
    let refused = manifest_against(tester_unreadable.path());
    assert!(!refused.status.success(), "the tester bundle was not read");
    let words = why(&refused);
    assert!(
        words.contains("bundled-plugins-tester/targets/index.json cannot be read"),
        "the refusal is not the tester bundle's own: {words}"
    );
    assert!(
        !words.contains("carries the packages"),
        "the manifest went on to the shells without the tester bundle's record: {words}"
    );
}

/// How long a case waits for the thread that runs a step to answer. It matters only when the
/// bounded runner does not return at all.
const WATCHDOG: Duration = Duration::from_secs(60);

/// How long the steps of the cases below may run before the runner ends them.
const STEP_BOUND: Duration = Duration::from_secs(5);

/// Whether this program runs in a process namespace other than the first of the machine, which has
/// the fixed name `pid:[4026531836]`; where `/proc` has no such link, the answer is no. A group is
/// signalled only where this is so, and the cases that need the group's end run only there. It
/// names a namespace and does not prove that the namespace is the test's alone, so whoever runs
/// these cases starts them in one made for that, for instance with `bwrap --unshare-pid`.
fn contained() -> bool {
    std::fs::read_link("/proc/self/ns/pid")
        .is_ok_and(|namespace| namespace.to_str() != Some("pid:[4026531836]"))
}

/// The line that says a case did not run.
fn skipped(case: &str) {
    println!("skipped: outside the contained form, {case}");
}

/// A step started under the bounded runner, whose script leaves a descendant that holds the read
/// end of a fifo, and the case's hold on the write end of that fifo.
struct Step {
    _directory: tempfile::TempDir,
    held: std::fs::File,
    outcome: mpsc::Receiver<Result<(), String>>,
}

/// Starts `script` as the step `name`. The script gets the path of the fifo as `$1` and opens it
/// for reading in the descendant it starts, so the case holds the write end only once that
/// descendant runs, and a write to it fails with a broken pipe once no descendant holds it.
fn start_step(script: &'static str, name: &'static str) -> Step {
    let directory = tempfile::tempdir().expect("a directory");
    let fifo = directory.path().join("held");
    assert!(
        Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("mkfifo starts")
            .success(),
        "the fifo is made"
    );
    let (sender, outcome) = mpsc::channel();
    let path = fifo.clone();
    std::thread::spawn(move || {
        let mut command = Command::new("bash");
        command.args(["-c", script, "bash"]).arg(&path);
        let _ = sender.send(bounded_result(&mut command, STEP_BOUND, name).map(|_| ()));
    });
    let (opened, held) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = opened.send(std::fs::OpenOptions::new().write(true).open(fifo));
    });
    let held = held
        .recv_timeout(WATCHDOG)
        .expect("the descendant started and holds the fifo")
        .expect("the fifo opens");
    Step {
        _directory: directory,
        held,
        outcome,
    }
}

/// A step that waits on a descendant that never ends is failed at its bound, and the descendant
/// goes with it: a write to the fifo it held then breaks. This case ends processes, so it runs
/// only in a PID namespace other than the machine's first and elsewhere passes after a line that
/// says it did not run.
#[test]
fn a_step_stuck_on_a_descendant_is_ended_with_the_descendant() {
    const CASE: &str = "a_step_stuck_on_a_descendant_is_ended_with_the_descendant";
    if !contained() {
        skipped(CASE);
        return;
    }
    let step = start_step(r#"sleep 1000000 9<"$1"; exit 0"#, "the stuck step");
    let Ok(run) = step.outcome.recv_timeout(WATCHDOG) else {
        panic!("the bounded runner did not return");
    };
    let Err(message) = run else {
        panic!("a step that never ended by itself was reported as ended");
    };
    assert!(
        message.contains("the stuck step") && message.contains("still running"),
        "{message}"
    );
    let write = (&step.held).write_all(b"?");
    assert_eq!(
        write.map_err(|error| error.kind()),
        Err(std::io::ErrorKind::BrokenPipe),
        "the descendant of the failed step still runs"
    );
}

/// A step whose script ends while a descendant still holds its output is failed, and the
/// descendant goes with it. This case ends processes, so it runs only in a PID namespace other
/// than the machine's first and elsewhere passes after a line that says it did not run.
#[test]
fn a_step_whose_descendant_keeps_its_output_open_is_ended_with_the_descendant() {
    const CASE: &str = "a_step_whose_descendant_keeps_its_output_open_is_ended_with_the_descendant";
    if !contained() {
        skipped(CASE);
        return;
    }
    let step = start_step(r#"sleep 1000000 9<"$1" & exit 0"#, "the lingering step");
    let Ok(run) = step.outcome.recv_timeout(WATCHDOG) else {
        panic!("the bounded runner did not return");
    };
    let Err(message) = run else {
        panic!("a step whose descendant held its output was reported as ended");
    };
    assert!(
        message.contains("the lingering step") && message.contains("output"),
        "{message}"
    );
    let write = (&step.held).write_all(b"?");
    assert_eq!(
        write.map_err(|error| error.kind()),
        Err(std::io::ErrorKind::BrokenPipe),
        "the descendant of the failed step still runs"
    );
}

/// A step whose script ends at 0 while a descendant that holds no output waits to write a file
/// leaves nothing running once the step has returned: the descendant, which would write as soon as
/// it is told to, writes nothing. This case ends processes, so it runs only in a PID namespace
/// other than the machine's first and elsewhere passes after a line that says it did not run.
#[test]
fn a_step_that_ends_cleanly_leaves_no_descendant_to_write_late() {
    const CASE: &str = "a_step_that_ends_cleanly_leaves_no_descendant_to_write_late";
    if !contained() {
        skipped(CASE);
        return;
    }
    let directory = tempfile::tempdir().expect("a directory");
    let go = directory.path().join("go");
    let done = directory.path().join("done");
    let late = directory.path().join("late");
    for fifo in [&go, &done] {
        assert!(
            Command::new("mkfifo")
                .arg(fifo)
                .status()
                .expect("mkfifo starts")
                .success(),
            "the fifo is made"
        );
    }
    // The descendant holds the write end of `done`, waits for a byte on `go`, and then writes
    // `late`. Reading `done` ends once no process holds that end: when the descendant has been
    // ended, or has written the file.
    let (sender, outcome) = mpsc::channel();
    let (go_path, late_path, done_path) = (go.clone(), late.clone(), done.clone());
    std::thread::spawn(move || {
        let mut command = Command::new("bash");
        command
            .args([
                "-c",
                r#"( head -c 1 "$1" >/dev/null; echo late > "$2" ) 9>"$3" >/dev/null 2>&1 & exit 0"#,
                "bash",
            ])
            .args([&go_path, &late_path, &done_path]);
        let _ = sender.send(bounded_result(&mut command, STEP_BOUND, "the clean step").map(|_| ()));
    });
    let (opened_sender, opened) = mpsc::channel();
    let (closed_sender, closed) = mpsc::channel();
    std::thread::spawn(move || {
        let Ok(mut reader) = std::fs::File::open(done) else {
            return;
        };
        let _ = opened_sender.send(());
        let _ = std::io::Read::read_to_end(&mut reader, &mut Vec::new());
        let _ = closed_sender.send(());
    });
    opened
        .recv_timeout(WATCHDOG)
        .expect("the descendant started and holds the fifo");
    let Ok(run) = outcome.recv_timeout(WATCHDOG) else {
        panic!("the bounded runner did not return");
    };
    assert!(run.is_ok(), "a step that ended at 0 was failed: {run:?}");
    // Opened for reading and writing, the fifo takes the byte whether or not anything is left to
    // read it.
    let mut told = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&go)
        .expect("the fifo opens");
    told.write_all(b"x").expect("the byte is written");
    let Ok(()) = closed.recv_timeout(WATCHDOG) else {
        panic!("the descendant did not end");
    };
    assert!(
        !late.exists(),
        "a descendant of the step that ended at 0 was still running after the step returned"
    );
}

/// Runs `command` as the step `name` under [`run_step`] on a thread of its own and gives back what
/// it returned. A panic of the runner comes back as a failure of its own, so that a case that holds
/// the runner to a returned failure fails at its own assertion.
fn run_apart(
    mut command: Command,
    name: &'static str,
    bound: Duration,
    state: impl Fn(rustix::process::Pid) -> Result<bool, rustix::io::Errno> + Send + 'static,
    signalling: bool,
    between: impl Fn(rustix::process::Pid) + Send + 'static,
    open: impl Fn(rustix::process::Pid) -> Result<std::os::fd::OwnedFd, rustix::io::Errno>
    + Send
    + 'static,
) -> mpsc::Receiver<Result<(), String>> {
    let (sender, outcome) = mpsc::channel();
    std::thread::spawn(move || {
        let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_step(
                &mut command,
                bound,
                name,
                &state,
                signalling,
                &between,
                &open,
            )
        }));
        let _ = sender.send(match run {
            Ok(run) => run.map(|_| ()),
            Err(_) => Err(format!("{name}: the runner panicked")),
        });
    });
    outcome
}

/// Whether `path` exists within `within`.
fn appears(path: &Path, within: Duration) -> bool {
    let by = Instant::now() + within;
    while !path.exists() {
        if Instant::now() >= by {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    true
}

/// A step whose program's state cannot be read no longer has a number that is known to name its own
/// group, so the runner signals no group: it ends the program through its hold, collects it within
/// a bound, and returns the failure instead of panicking before the program is ended. What
/// the program started is left alone, and the case sees it write a file two seconds on. This case
/// ends a process, so it runs only in a PID namespace other than the machine's first and elsewhere
/// passes after a line that says it did not run.
#[test]
fn a_step_whose_state_cannot_be_read_ends_its_program_alone_and_returns_the_failure() {
    const CASE: &str =
        "a_step_whose_state_cannot_be_read_ends_its_program_alone_and_returns_the_failure";
    if !contained() {
        skipped(CASE);
        return;
    }
    let directory = tempfile::tempdir().expect("a directory");
    let ready = directory.path().join("ready");
    let late = directory.path().join("late");
    // The descendant holds no output and writes `late` after two seconds. The program is `sleep`
    // in place of the shell, so ending it through its hold ends nothing else.
    let mut command = Command::new("bash");
    command
        .args([
            "-c",
            r#"( sleep 2; echo late > "$1" ) >/dev/null 2>&1 & touch "$2"; exec sleep 1000000"#,
            "bash",
        ])
        .args([&late, &ready]);
    // The state of the program cannot be read once the descendant is started, with an error that
    // does not say that the program is gone (a seccomp filter can answer `NOSYS` to `waitid`).
    let outcome = run_apart(
        command,
        "the unreadable step",
        STEP_BOUND,
        move |_| {
            if ready.exists() {
                Err(rustix::io::Errno::NOSYS)
            } else {
                Ok(false)
            }
        },
        true,
        |_| {},
        open_descriptor,
    );
    let Ok(run) = outcome.recv_timeout(WATCHDOG) else {
        panic!("the bounded runner did not return");
    };
    assert!(
        appears(&late, Duration::from_secs(10)),
        "what the step started was ended although the state of its program could not be read"
    );
    assert!(
        run.is_err(),
        "a step whose state could not be read was reported as ended"
    );
    let message = run.expect_err("a failure");
    assert!(
        message.contains("the unreadable step")
            && message.contains("the state of the program could not be read"),
        "{message}"
    );
    assert!(
        message.ends_with("its group was not signalled"),
        "{message}"
    );
    assert!(
        !message.contains("collected by another wait") && !message.contains("did not close"),
        "{message}"
    );
}

/// A program that another wait has collected is gone: a real `ECHILD` says that no child has its
/// number, so the number may name another process by now. The runner makes no call on it, neither a
/// signal nor a collect, waits for the outputs and returns the failure. The stand-in for the state
/// collects the program itself with a blocking wait and then reads its state, which gives that error.
/// An old runner would send one signal to the freed number, so this case runs only in a PID
/// namespace other than the machine's first (see [`contained`]), where that number can name nothing
/// outside the namespace, and elsewhere passes after a line that says it did not run.
#[test]
fn a_step_whose_program_another_wait_collected_is_not_ended_by_its_number() {
    const CASE: &str = "a_step_whose_program_another_wait_collected_is_not_ended_by_its_number";
    if !contained() {
        skipped(CASE);
        return;
    }
    let outcome = run_apart(
        Command::new("true"),
        "the collected step",
        STEP_BOUND,
        |program| {
            rustix::process::waitpid(Some(program), rustix::process::WaitOptions::empty())?;
            program_state(program)
        },
        true,
        |_| {},
        open_descriptor,
    );
    let Ok(run) = outcome.recv_timeout(WATCHDOG) else {
        panic!("the bounded runner did not return");
    };
    assert!(
        run.is_err(),
        "a step whose program was collected by another wait was reported as ended"
    );
    let message = run.expect_err("a failure");
    assert!(
        !message.contains("could not be ended") && !message.contains("could not be collected"),
        "a call was made on the number of a program that another wait had collected: {message}"
    );
    assert!(
        message.contains("the collected step")
            && message.contains("the state of the program could not be read"),
        "{message}"
    );
    assert!(
        message.contains("collected by another wait")
            && message.contains("its group was not signalled"),
        "{message}"
    );
}

/// A step run where no group may be signalled leaves what its program started and says so. The
/// program ends by itself, a descendant holds the output past the grace, and the step fails at the
/// grace; the runner ends nothing, since the program had ended, so the descendant writes its file,
/// and the failure says that no group was signalled. This is the form in which a step runs outside
/// a PID namespace other than the machine's first, so this case shows it inside one. A runner that
/// ignored the flag would signal a group, so the case runs only in such a namespace and elsewhere
/// passes after a line that says it did not run.
#[test]
fn a_step_run_without_signalling_a_group_leaves_what_it_started_and_says_so() {
    const CASE: &str = "a_step_run_without_signalling_a_group_leaves_what_it_started_and_says_so";
    if !contained() {
        skipped(CASE);
        return;
    }
    let directory = tempfile::tempdir().expect("a directory");
    let late = directory.path().join("late");
    // The program ends at once. A descendant holds the output for twelve seconds, past the grace,
    // and then writes `late` and ends, which closes the output.
    let mut command = Command::new("bash");
    command
        .args(["-c", r#"( sleep 12; echo late > "$1" ) & exit 0"#, "bash"])
        .arg(&late);
    let outcome = run_apart(
        command,
        "the unsignalled step",
        STEP_BOUND,
        program_state,
        false,
        |_| {},
        open_descriptor,
    );
    let Ok(run) = outcome.recv_timeout(WATCHDOG) else {
        panic!("the bounded runner did not return");
    };
    assert!(
        appears(&late, Duration::from_secs(5)),
        "what the step started was ended although no group was to be signalled"
    );
    assert!(
        run.is_err(),
        "a step whose descendant held its output was reported as ended"
    );
    let message = run.expect_err("a failure");
    assert!(
        message.contains("the unsignalled step") && message.contains("still held its output"),
        "{message}"
    );
    assert!(
        message.ends_with("its group was not signalled"),
        "{message}"
    );
}

/// Waits until `program`, a child of this process, has ended, and collects nothing.
fn wait_for_end(program: rustix::process::Pid) {
    use rustix::io::Errno;
    use rustix::process::{WaitId, WaitIdOptions, waitid};
    loop {
        match waitid(
            WaitId::Pid(program),
            WaitIdOptions::EXITED | WaitIdOptions::NOWAIT,
        ) {
            Ok(_) => return,
            Err(Errno::INTR) => {}
            Err(error) => panic!("the program could not be waited for: {error}"),
        }
    }
}

/// Collects `program` with a blocking wait on its number, as another wait of this process could.
fn collect_elsewhere(program: rustix::process::Pid) {
    use rustix::process::{WaitOptions, waitpid};
    waitpid(Some(program), WaitOptions::empty()).expect("the program is collected");
}

/// A stand-in for the runner's reading of a program's state. On its first call it waits for the
/// program to end and collects it, as another wait of this process could; it answers `answer` to
/// that call and to every later one, as a read taken before the collection would have.
fn collected_then(
    answer: Result<bool, rustix::io::Errno>,
) -> impl Fn(rustix::process::Pid) -> Result<bool, rustix::io::Errno> + Send + 'static {
    let first = std::sync::atomic::AtomicBool::new(true);
    move |program| {
        if first.swap(false, std::sync::atomic::Ordering::SeqCst) {
            wait_for_end(program);
            collect_elsewhere(program);
        }
        answer
    }
}

/// A program whose output closed, and whose state was read as ended, before another wait collected
/// it is gone when the runner comes to end the step. The number of its group may name another group
/// by now, so the runner sends no signal to it and says that the program was collected. An old
/// runner sent one signal to the freed group and then could not collect the program. This case
/// ends processes, so it runs only in a PID namespace other than the machine's first and elsewhere
/// passes after a line that says it did not run.
#[test]
fn a_program_collected_after_its_output_closed_gets_no_group_signal() {
    const CASE: &str = "a_program_collected_after_its_output_closed_gets_no_group_signal";
    if !contained() {
        skipped(CASE);
        return;
    }
    let outcome = run_apart(
        Command::new("true"),
        "the closed step",
        STEP_BOUND,
        collected_then(Ok(true)),
        true,
        |_| {},
        open_descriptor,
    );
    let Ok(run) = outcome.recv_timeout(WATCHDOG) else {
        panic!("the bounded runner did not return");
    };
    assert!(
        run.is_err(),
        "a step whose program another wait collected was reported as ended"
    );
    let message = run.expect_err("a failure");
    assert!(
        message.contains("the closed step") && message.contains("collected by another wait"),
        "{message}"
    );
    assert!(
        message.contains("its group was not signalled"),
        "a group was signalled after its program was collected: {message}"
    );
    assert!(
        !message.contains("could not be ended") && !message.contains("could not be collected"),
        "a call was made on the number of a program that another wait had collected: {message}"
    );
}

/// The same with a descendant that still holds the step's output when the program is collected and
/// lets it go afterwards: the program is collected first, and the output closes after. The
/// descendant waits to open a fifo for reading, and the stand-in releases it by opening the write end
/// and closing it at once, which ends the read. This case ends processes, so it runs only in a PID
/// namespace other than the machine's first and elsewhere passes after a line that says it did not
/// run.
#[test]
fn a_program_collected_before_a_descendant_released_the_output_gets_no_group_signal() {
    const CASE: &str =
        "a_program_collected_before_a_descendant_released_the_output_gets_no_group_signal";
    if !contained() {
        skipped(CASE);
        return;
    }
    let directory = tempfile::tempdir().expect("a directory");
    let fifo = directory.path().join("held");
    assert!(
        Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("mkfifo starts")
            .success(),
        "the fifo is made"
    );
    let mut command = Command::new("bash");
    command
        .args(["-c", r#"(read -r _ < "$1") & exec true"#, "bash"])
        .arg(&fifo);
    let release = fifo.clone();
    let first = std::sync::atomic::AtomicBool::new(true);
    let outcome = run_apart(
        command,
        "the held step",
        STEP_BOUND,
        move |program| {
            if first.swap(false, std::sync::atomic::Ordering::SeqCst) {
                wait_for_end(program);
                collect_elsewhere(program);
                drop(
                    std::fs::OpenOptions::new()
                        .write(true)
                        .open(&release)
                        .expect("the fifo opens"),
                );
            }
            Ok(true)
        },
        true,
        |_| {},
        open_descriptor,
    );
    let Ok(run) = outcome.recv_timeout(WATCHDOG) else {
        panic!("the bounded runner did not return");
    };
    assert!(
        run.is_err(),
        "a step whose program another wait collected was reported as ended"
    );
    let message = run.expect_err("a failure");
    assert!(
        message.contains("the held step") && message.contains("collected by another wait"),
        "{message}"
    );
    assert!(
        message.contains("its group was not signalled"),
        "a group was signalled after its program was collected: {message}"
    );
    assert!(
        !message.contains("could not be ended") && !message.contains("could not be collected"),
        "a call was made on the number of a program that another wait had collected: {message}"
    );
}

/// A read that said "running" is stale when another wait collects the program after it: the runner
/// finds the program gone before it ends it through its handle, and calls nothing on its number.
/// The bound is zero, so the step fails on the first read, after the stand-in has collected the
/// program. An old runner sent one signal to the freed number and then could not collect. This case
/// ends processes, so it runs only in a PID namespace other than the machine's first and elsewhere
/// passes after a line that says it did not run.
#[test]
fn a_program_collected_after_a_stale_running_read_is_not_ended_by_its_handle() {
    const CASE: &str = "a_program_collected_after_a_stale_running_read_is_not_ended_by_its_handle";
    if !contained() {
        skipped(CASE);
        return;
    }
    let outcome = run_apart(
        Command::new("true"),
        "the stale step",
        Duration::ZERO,
        collected_then(Ok(false)),
        false,
        |_| {},
        open_descriptor,
    );
    let Ok(run) = outcome.recv_timeout(WATCHDOG) else {
        panic!("the bounded runner did not return");
    };
    assert!(
        run.is_err(),
        "a step that failed at its bound was reported as ended"
    );
    let message = run.expect_err("a failure");
    assert!(
        message.contains("the stale step") && message.contains("still running"),
        "{message}"
    );
    assert!(
        message.contains("collected by another wait")
            && message.contains("its group was not signalled"),
        "{message}"
    );
    assert!(
        !message.contains("could not be ended") && !message.contains("could not be collected"),
        "a call was made on the number of a program that another wait had collected: {message}"
    );
}

/// The same when the state cannot be read: the error proves nothing about the number, and the
/// stand-in has collected the program before it answers, so the runner finds it gone and calls
/// nothing on its number. This case ends processes, so it runs only in a PID namespace other than
/// the machine's first and elsewhere passes after a line that says it did not run.
#[test]
fn a_program_collected_after_an_unreadable_state_is_not_ended_by_its_handle() {
    const CASE: &str = "a_program_collected_after_an_unreadable_state_is_not_ended_by_its_handle";
    if !contained() {
        skipped(CASE);
        return;
    }
    let outcome = run_apart(
        Command::new("true"),
        "the unread step",
        STEP_BOUND,
        collected_then(Err(rustix::io::Errno::NOSYS)),
        false,
        |_| {},
        open_descriptor,
    );
    let Ok(run) = outcome.recv_timeout(WATCHDOG) else {
        panic!("the bounded runner did not return");
    };
    assert!(
        run.is_err(),
        "a step whose state could not be read was reported as ended"
    );
    let message = run.expect_err("a failure");
    assert!(
        message.contains("the unread step")
            && message.contains("the state of the program could not be read"),
        "{message}"
    );
    assert!(
        message.contains("collected by another wait")
            && message.contains("its group was not signalled"),
        "{message}"
    );
    assert!(
        !message.contains("could not be ended") && !message.contains("could not be collected"),
        "a call was made on the number of a program that another wait had collected: {message}"
    );
}

/// A program that another wait collects after the runner's last look at it, and before the calls
/// that end it, is found gone by those calls: the end answers "no such process", which is not a
/// failure, and the collect answers "no child", which is the loss. The runner reports the loss and
/// no failed call. The seam kills the program by its number and collects it, which only this case
/// does, to a program that its own runner started and holds uncollected. An old runner reported both
/// calls as failures. This shows how each call reports those two answers; the kernel gives them
/// alike to a number that no process has and to a descriptor of a collected one. This case ends
/// processes, so it runs only in a PID namespace other than the machine's first and elsewhere passes
/// after a line that says it did not run.
#[test]
fn a_program_collected_after_the_recheck_is_not_ended_by_its_handle() {
    const CASE: &str = "a_program_collected_after_the_recheck_is_not_ended_by_its_handle";
    if !contained() {
        skipped(CASE);
        return;
    }
    let mut command = Command::new("sleep");
    command.arg("1000000");
    let outcome = run_apart(
        command,
        "the late step",
        Duration::from_millis(100),
        |_| Ok(false),
        false,
        |program| {
            rustix::process::kill_process(program, rustix::process::Signal::KILL)
                .expect("the program is ended");
            collect_elsewhere(program);
        },
        open_descriptor,
    );
    let Ok(run) = outcome.recv_timeout(WATCHDOG) else {
        panic!("the bounded runner did not return");
    };
    assert!(
        run.is_err(),
        "a step that failed at its bound was reported as ended"
    );
    let message = run.expect_err("a failure");
    assert!(
        message.contains("the late step") && message.contains("still running"),
        "{message}"
    );
    assert!(
        message.contains("collected by another wait")
            && message.contains("its group was not signalled"),
        "{message}"
    );
    assert!(
        !message.contains("could not be ended") && !message.contains("could not be collected"),
        "a call was made on the number of a program that another wait had collected: {message}"
    );
}

/// A group that the runner signals after another wait has collected its program is reported as
/// signalled: the call was made, whatever it answered. The program ends by itself, and the seam
/// collects it after the runner's recheck, which finds it still there, and before the group signal.
/// The group has no member by then, so the call finds none. This case deliberately breaks the
/// condition that the group signal rests on, that no other wait collects the program before the
/// signal. It is marked `#[ignore]`, which leaves it out of a plain run. A run with `--ignored` or
/// `--include-ignored` takes it, whatever the filter and the number of test threads, so run it by
/// name, with one test thread, so that no other case runs beside it. It runs in a PID namespace
/// other than the machine's first, where the number can reach only the processes of the namespace.
/// A run of the file's ignored cases that names no case takes it too, and there `contained()` is
/// what keeps it from signalling: where that is false it passes after a line that says it did not
/// run.
#[test]
#[ignore = "it signals a group of a number that another wait has freed; it runs by name, with one test thread, in a PID namespace of its own (--include-ignored)"]
fn a_group_signal_sent_after_the_collection_is_reported_as_sent() {
    const CASE: &str = "a_group_signal_sent_after_the_collection_is_reported_as_sent";
    if !contained() {
        skipped(CASE);
        return;
    }
    let outcome = run_apart(
        Command::new("true"),
        "the signalled step",
        STEP_BOUND,
        program_state,
        true,
        |program| {
            wait_for_end(program);
            collect_elsewhere(program);
        },
        open_descriptor,
    );
    let Ok(run) = outcome.recv_timeout(WATCHDOG) else {
        panic!("the bounded runner did not return");
    };
    assert!(
        run.is_err(),
        "a step whose program another wait collected was reported as ended"
    );
    let message = run.expect_err("a failure");
    assert!(
        message.contains("the signalled step") && message.contains("collected by another wait"),
        "{message}"
    );
    assert!(
        message.contains("its group was not ended whole")
            && !message.contains("its group was not signalled"),
        "a group signal that was sent was reported as not sent: {message}"
    );
    assert!(
        !message.contains("could not be ended") && !message.contains("could not be collected"),
        "a call was made on the number of a program that another wait had collected: {message}"
    );
}

/// The status a step returns is the status of its program: an exit code comes back as the code and
/// a program ended by a signal as that signal. It signals nothing and ends no process of its own:
/// the program that ends itself by a signal signals its own number. No group is signalled.
#[test]
fn the_status_of_a_step_is_the_status_of_its_program() {
    use std::os::unix::process::ExitStatusExt as _;
    for (script, code, signal) in [("exit 3", Some(3), None), ("kill -9 $$", None, Some(9))] {
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        let run = run_step(
            &mut command,
            STEP_BOUND,
            "the status step",
            &program_state,
            false,
            &|_| {},
            &open_descriptor,
        );
        let output = run.expect("the step ends");
        assert_eq!(
            output.status.code(),
            code,
            "the exit code of `{script}` came back changed"
        );
        assert_eq!(
            output.status.signal(),
            signal,
            "the signal of `{script}` came back changed"
        );
    }
}

/// A program that was collected before the runner could hold it is lost, and so is a number that the
/// kernel no longer gives to a thread-group leader. The open answers `ESRCH` (no task has the
/// number; since Linux 6.16 also a reaped leader whose group lives on), `EINVAL` (before 6.16, a
/// number whose group lives on without its leader) or `ENOENT` (since 6.16, a number that a thread of
/// another process holds). None of them names the program, so the runner calls nothing on its number,
/// sends no signal to its group, waits for the outputs and fails the step, saying that the program
/// was collected before it could be held and that its group was not signalled. Three passes give the
/// open as a stand-in that collects the program and then answers with the error. The fourth asks the
/// kernel for the open after the collection, while a descendant keeps the group alive, and prints
/// what the kernel answered. The program leaves a descendant that waits for a release file, for at
/// most about 100 seconds, and then writes a file, which a signal to the group would end. The
/// descendant is forked before the program exits and the case releases it only once the runner has
/// returned, so the group is alive at the open whatever the runner's pace, and the late file shows
/// that nothing signalled it. The fourth pass opens after a collection on purpose: the live
/// descendant keeps the number, so the open cannot name another process. That is why this case may
/// run beside other cases and the one that signals after a collection may not. This case ends
/// processes, so it runs only in a PID namespace other than the machine's first and elsewhere
/// passes after a line that says it did not run.
#[test]
fn a_program_collected_before_it_could_be_held_is_not_ended_by_its_number() {
    const CASE: &str = "a_program_collected_before_it_could_be_held_is_not_ended_by_its_number";
    if !contained() {
        skipped(CASE);
        return;
    }
    use rustix::io::Errno;
    for (label, answer) in [
        ("ESRCH", Some(Errno::SRCH)),
        ("EINVAL", Some(Errno::INVAL)),
        ("ENOENT", Some(Errno::NOENT)),
        ("the kernel's own answer", None),
    ] {
        let directory = tempfile::tempdir().expect("a directory");
        let late = directory.path().join("late");
        let release = directory.path().join("release");
        let mut command = Command::new("bash");
        command
            .args([
                "-c",
                r#"( n=0; while [ ! -e "$2" ] && [ "$n" -lt 1000 ]; do sleep 0.1; n=$((n + 1)); done; echo late > "$1" ) >/dev/null 2>&1 & exit 0"#,
                "bash",
            ])
            .args([&late, &release]);
        let outcome = run_apart(
            command,
            "the unheld step",
            STEP_BOUND,
            program_state,
            true,
            |_| {},
            move |program| {
                wait_for_end(program);
                collect_elsewhere(program);
                answer.map_or_else(
                    || {
                        let opened = open_descriptor(program);
                        match &opened {
                            Ok(_) => eprintln!("the kernel opened a collected program"),
                            Err(error) => eprintln!(
                                "the kernel answered the open of a collected program whose group lives on with: {error} (errno {})",
                                error.raw_os_error()
                            ),
                        }
                        opened
                    },
                    Err,
                )
            },
        );
        let Ok(run) = outcome.recv_timeout(WATCHDOG) else {
            panic!("the bounded runner did not return");
        };
        // The runner has returned: the descendant, held until now, may write its file.
        std::fs::write(&release, b"").expect("the release file");
        assert!(
            run.is_err(),
            "a step whose program was collected before it was held was reported as ended: {label}"
        );
        let message = run.expect_err("a failure");
        assert!(
            message.contains("the unheld step")
                && message.contains("collected by another wait before it could be held"),
            "{label}: {message}"
        );
        assert!(
            message.contains("its group was not signalled"),
            "{label}: {message}"
        );
        assert!(
            !message.contains("could not be ended") && !message.contains("could not be collected"),
            "{label}: a call was made on the number of a program that was collected: {message}"
        );
        assert!(
            appears(&late, Duration::from_secs(10)),
            "{label}: the group of a program that was never held was signalled"
        );
    }
}

/// A program that the runner cannot hold by more than its number, because the open is refused for
/// any other reason, is not held by it: the runner ends the program through its own handle, which
/// nothing has collected, collects it within a bound, signals no group although it may, waits for the
/// outputs and fails the step naming the refusal. What the program started is left alone, and the
/// case sees it write a file two seconds on. The open is a stand-in that waits until the program has
/// started its descendant and then refuses. This case ends processes, so it runs only in a PID
/// namespace other than the machine's first and elsewhere passes after a line that says it did not
/// run.
#[test]
fn a_program_that_cannot_be_held_is_ended_alone_and_the_step_fails() {
    const CASE: &str = "a_program_that_cannot_be_held_is_ended_alone_and_the_step_fails";
    if !contained() {
        skipped(CASE);
        return;
    }
    for refusal in [rustix::io::Errno::PERM, rustix::io::Errno::NOSYS] {
        let directory = tempfile::tempdir().expect("a directory");
        let ready = directory.path().join("ready");
        let late = directory.path().join("late");
        let mut command = Command::new("bash");
        command
            .args([
                "-c",
                r#"( sleep 2; echo late > "$1" ) >/dev/null 2>&1 & touch "$2"; exec sleep 1000000"#,
                "bash",
            ])
            .args([&late, &ready]);
        let seen = std::sync::Arc::new(std::sync::atomic::AtomicI32::new(0));
        let noted = std::sync::Arc::clone(&seen);
        let flag = ready.clone();
        let outcome = run_apart(
            command,
            "the refused step",
            STEP_BOUND,
            program_state,
            true,
            |_| {},
            move |program| {
                appears(&flag, Duration::from_secs(10));
                noted.store(program.as_raw_pid(), std::sync::atomic::Ordering::SeqCst);
                Err(refusal)
            },
        );
        let Ok(run) = outcome.recv_timeout(WATCHDOG) else {
            panic!("the bounded runner did not return");
        };
        assert!(
            run.is_err(),
            "a step whose program could not be held was reported as ended: {refusal}"
        );
        let message = run.expect_err("a failure");
        assert!(
            message.contains("the refused step")
                && message.contains("could not be held by a process descriptor")
                && message.contains(&refusal.to_string()),
            "{refusal}: {message}"
        );
        assert!(
            message.contains("its group was not signalled"),
            "{refusal}: {message}"
        );
        assert!(
            !message.contains("could not be ended")
                && !message.contains("could not be collected")
                && !message.contains("was not collected within"),
            "{refusal}: the program was not ended and collected through its handle: {message}"
        );
        assert!(
            appears(&late, Duration::from_secs(10)),
            "{refusal}: what the step started was ended although its program could not be held"
        );
        let program =
            rustix::process::Pid::from_raw(seen.load(std::sync::atomic::Ordering::SeqCst))
                .expect("the open saw the program's number");
        assert_eq!(
            rustix::process::waitid(
                rustix::process::WaitId::Pid(program),
                rustix::process::WaitIdOptions::EXITED
                    | rustix::process::WaitIdOptions::NOHANG
                    | rustix::process::WaitIdOptions::NOWAIT,
            )
            .map(|_| ()),
            Err(rustix::io::Errno::CHILD),
            "{refusal}: the program that could not be held was left uncollected"
        );
    }
}

/// A group is signalled only by the number that `group_of` gives back: 0, 1 and a number that does
/// not fit the signal call's type give none, and a number above 1 is the group's. This case
/// signals nothing and starts no process, so it runs wherever the file does.
#[test]
fn a_program_number_that_would_signal_every_process_is_not_taken_for_a_group() {
    for number in [0, 1, 2_147_483_648, u32::MAX] {
        assert!(
            group_of(number).is_err(),
            "{number} was taken for the number of a group of its own"
        );
    }
    assert_eq!(
        group_of(2).map(|group| group.as_raw_pid()),
        Ok(2),
        "the smallest number above 1 is refused"
    );
}

/// KR-REQ-07.16: the flags each shell package is started with are the pins' own, and they are the
/// ones section 7 states for that shell.
///
/// Section 7 gives the packaged Zsh `-l -i` on macOS and `-i` on Linux, Bash the same, Fish
/// `--interactive` with `--login` for a login profile, and PowerShell 7 `-NoLogo`. The pins are
/// where the repository declares them, the build copies them into a package's record, and a host
/// passes on what the record says, so this is the one place the table is checked against the text.
#[test]
fn the_pins_declare_the_flags_section_seven_states() {
    use kr_shell_integration::contract::qualification::ShellKind;
    use kr_shell_integration::host::package::PackageFlags;

    for (pins, kind) in [
        ("zsh", ShellKind::Zsh),
        ("bash", ShellKind::Bash),
        ("fish", ShellKind::Fish),
        ("psreadline", ShellKind::PowerShell),
    ] {
        let file = checkout().join("shells").join(pins).join("manifest.json");
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&file).expect("the pins")).expect("the pins");
        let declared: PackageFlags =
            serde_json::from_value(manifest["flags"].clone()).expect("the pins declare flags");
        assert_eq!(
            declared,
            PackageFlags::section_seven(kind),
            "{pins}: the flags the pins declare"
        );
    }
}

/// KR-REQ-07.16: a package whose record states other flags than the pins declare, or states none,
/// is refused before the tree is signed.
///
/// The record is a file and an edit of it changes none of the inputs the identity is a digest of,
/// so the flags are compared with the pins on their own.
#[test]
#[ignore = "builds a tree of this checkout's shell packages; it runs with --include-ignored where they are built"]
fn a_record_whose_flags_differ_from_the_pins_is_refused_before_it_is_signed() {
    assert!(
        packages().contains(&"zsh"),
        "the Zsh package is not built here"
    );
    let edit_record = |release: &Release, edit: &dyn Fn(&mut serde_json::Value)| {
        let shell = release.tree().join("shells/zsh");
        let identity = std::fs::read_to_string(shell.join("current")).expect("the pointer");
        let path = shell.join(identity.trim()).join("kr-shell-identity.json");
        let mut record: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).expect("a record")).expect("a record");
        edit(&mut record);
        std::fs::write(path, record.to_string()).expect("the record");
    };

    // The unedited tree is the control.
    let release = tree_of();
    assemble(&inputs(&release.tree())).expect("the unedited tree passes");

    // A record that states the login flags of another shell.
    let release = tree_of();
    edit_record(&release, &|record| {
        record["flags"]["login"] = serde_json::json!(["--login", "--interactive"]);
    });
    let refused = assemble(&inputs(&release.tree())).expect_err("other flags");
    assert!(
        refused
            .to_string()
            .contains("it records other flags than the pins declare"),
        "{refused}"
    );

    // A record that states none.
    let release = tree_of();
    edit_record(&release, &|record| {
        record
            .as_object_mut()
            .expect("an object")
            .remove("flags")
            .expect("the record had flags");
    });
    let refused = assemble(&inputs(&release.tree())).expect_err("no flags");
    assert!(
        refused.to_string().contains("its record declares no flags"),
        "{refused}"
    );

    // A record whose flags are not an object is a record of other flags: the comparison says so,
    // and the word for no flags is for a record with no field.
    let release = tree_of();
    edit_record(&release, &|record| {
        record["flags"] = serde_json::json!("-l");
    });
    let refused = assemble(&inputs(&release.tree())).expect_err("flags of another shape");
    assert!(
        refused
            .to_string()
            .contains("it records other flags than the pins declare"),
        "{refused}"
    );
}

/// A release carries the third-party notice its checkout commits, and the manifest lists
/// it, so its signature covers it. A tree without it is refused by name; the unedited tree passes,
/// which is the control.
#[test]
fn a_tree_without_the_third_party_notice_is_refused() {
    let (_directory, tree) = windows_tree();
    let notice = tree.join("share/THIRD-PARTY-NOTICES.txt");
    assert!(
        manifest_of(&tree)
            .files
            .iter()
            .any(|file| file.path.as_str() == "share/THIRD-PARTY-NOTICES.txt"),
        "the manifest lists the notice"
    );
    let passed = run(&manifest_arguments_for(&tree, WINDOWS, "windows=10.0"));
    assert!(passed.status.success(), "{}", why(&passed));
    std::fs::remove_file(&notice).expect("removed");
    let refused = run(&manifest_arguments_for(&tree, WINDOWS, "windows=10.0"));
    assert!(!refused.status.success(), "the notice is gone");
    assert!(
        why(&refused).contains("the tree carries no share/THIRD-PARTY-NOTICES.txt"),
        "{}",
        why(&refused)
    );
}

/// The notice a tree carries is the one its checkout commits. A copy that is changed by
/// one byte is refused by name.
#[test]
fn a_tree_whose_third_party_notice_is_not_the_committed_one_is_refused() {
    let (_directory, tree) = windows_tree();
    let notice = tree.join("share/THIRD-PARTY-NOTICES.txt");
    assert_eq!(
        std::fs::read(&notice).expect("the notice"),
        std::fs::read(checkout().join("docs/releases/third-party-notices.txt"))
            .expect("the committed notice"),
        "the tree carries the notice this checkout commits"
    );
    let mut edited = std::fs::read(&notice).expect("the notice");
    edited.push(b'\n');
    std::fs::write(&notice, edited).expect("edited");
    let refused = run(&manifest_arguments_for(&tree, WINDOWS, "windows=10.0"));
    assert!(!refused.status.success(), "the notice differs");
    assert!(
        why(&refused)
            .contains("share/THIRD-PARTY-NOTICES.txt is not the notice this checkout commits"),
        "{}",
        why(&refused)
    );
}

/// Every crate the lock takes into the release programs has an entry in the notice. The
/// committed text has none missing, which is the control; the same text with every entry of one
/// crate cut out names that crate and its version.
#[test]
fn a_notice_that_lacks_a_crate_of_the_programs_is_refused() {
    let committed =
        std::fs::read_to_string(checkout().join("docs/releases/third-party-notices.txt"))
            .expect("the committed notice");
    let none = kr_release::notices::gaps(&checkout(), &committed, Product::Programs)
        .expect("the lock is read");
    assert!(none.is_empty(), "the committed notice lacks {none:?}");

    let mut cut = Vec::new();
    let text: String = committed
        .lines()
        .filter(|line| match line.strip_prefix("  - serde_json ") {
            Some(rest) => {
                cut.push(format!(
                    "serde_json {}",
                    rest.split(" | ").next().expect("a version")
                ));
                false
            }
            None => true,
        })
        .map(|line| format!("{line}\n"))
        .collect();
    assert!(!cut.is_empty(), "the notice has entries of serde_json");
    let lacking =
        kr_release::notices::gaps(&checkout(), &text, Product::Programs).expect("the lock is read");
    assert_eq!(lacking, cut);
}

/// A line of a licence text that starts as an entry does is not an entry: a crate whose entries are
/// cut out and whose name and version stand in such a line, before the first block and inside the
/// text of a block, is still named as missing.
#[test]
fn a_line_of_a_licence_text_does_not_stand_for_an_entry() {
    let committed =
        std::fs::read_to_string(checkout().join("docs/releases/third-party-notices.txt"))
            .expect("the committed notice");
    let mut cut = Vec::new();
    let text: String = committed
        .lines()
        .filter(|line| match line.strip_prefix("  - serde_json ") {
            Some(rest) => {
                cut.push(format!(
                    "serde_json {}",
                    rest.split(" | ").next().expect("a version")
                ));
                false
            }
            None => true,
        })
        .map(|line| format!("{line}\n"))
        .collect();
    let stray = format!("THIRD-PARTY NOTICES\n  - {} | programs\n", cut[0]);
    let text = text.replacen("THIRD-PARTY NOTICES\n", &stray, 1);
    assert!(text.contains(&stray), "the stray line is in the text");
    // The same line again as the first line of the first block's licence text, after its entries.
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let used = lines
        .iter()
        .position(|line| line == "Used by:")
        .expect("a block of entries");
    let ends = used
        + 2
        + lines[used + 2..]
            .iter()
            .position(|line| line.is_empty())
            .expect("the end of the entries");
    lines.insert(ends + 1, format!("  - {} | programs", cut[0]));
    let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
    let lacking =
        kr_release::notices::gaps(&checkout(), &text, Product::Programs).expect("the lock is read");
    assert_eq!(lacking, cut);
}

/// The lock takes `filedescriptor` 0.8.3 from crates.io and from a Git repository, and the notice
/// has an entry for each. With the crates.io entries cut out and the Git ones left, the crates.io
/// crate is named as missing and the Git one is not.
#[test]
fn a_notice_that_names_only_the_git_source_of_a_crate_is_refused() {
    let committed =
        std::fs::read_to_string(checkout().join("docs/releases/third-party-notices.txt"))
            .expect("the committed notice");
    let own = |line: &str| line.starts_with("  - filedescriptor 0.8.3 ");
    let from_git = |line: &str| line.contains(" | source https://");
    assert!(
        committed.lines().any(|line| own(line) && from_git(line)),
        "the notice has a Git entry of filedescriptor"
    );
    assert!(
        committed.lines().any(|line| own(line) && !from_git(line)),
        "the notice has a crates.io entry of filedescriptor"
    );
    let text: String = committed
        .lines()
        .filter(|line| !own(line) || from_git(line))
        .map(|line| format!("{line}\n"))
        .collect();
    let lacking =
        kr_release::notices::gaps(&checkout(), &text, Product::Programs).expect("the lock is read");
    assert_eq!(lacking, vec!["filedescriptor 0.8.3".to_owned()]);
}

/// The parts of this checkout that the notice check reads (the lock, the manifests, the list of
/// release programs), with `notice` as the text the stand-in commits, and a tree that carries the
/// same text. The tree and the stand-in are in the one directory the first value holds.
fn notice_stand_in(notice: &str) -> (tempfile::TempDir, PathBuf, PathBuf) {
    let directory = tempfile::tempdir().expect("a directory");
    let stand_in = directory.path().join("checkout");
    let tree = directory.path().join("tree");
    let copy = |relative: &str| {
        let to = stand_in.join(relative);
        std::fs::create_dir_all(to.parent().expect("a parent")).expect("a folder");
        std::fs::copy(checkout().join(relative), to).expect("copied");
    };
    copy("Cargo.toml");
    copy("Cargo.lock");
    copy("scripts/release-programs.json");
    copy("scripts/companion-notice.json");
    let root: toml_edit::DocumentMut = std::fs::read_to_string(checkout().join("Cargo.toml"))
        .expect("the workspace manifest")
        .parse()
        .expect("TOML");
    for member in root["workspace"]["members"].as_array().expect("members") {
        copy(&format!("{}/Cargo.toml", member.as_str().expect("a path")));
    }
    let committed = stand_in.join("docs/releases/third-party-notices.txt");
    std::fs::create_dir_all(committed.parent().expect("a parent")).expect("a folder");
    std::fs::write(committed, notice).expect("the committed notice");
    std::fs::create_dir_all(tree.join("share")).expect("a folder");
    std::fs::write(tree.join("share/THIRD-PARTY-NOTICES.txt"), notice).expect("the carried notice");
    (directory, stand_in, tree)
}

/// A checkout whose committed notice, and the copy its tree carries, has no entry for a crate the
/// lock takes into the release programs is refused by `held`, which the manifest, check and sign
/// steps call. The committed text itself passes, which is the control.
#[test]
fn a_checkout_that_commits_a_notice_without_a_crate_is_refused() {
    let committed =
        std::fs::read_to_string(checkout().join("docs/releases/third-party-notices.txt"))
            .expect("the committed notice");
    let (_whole, stand_in, tree) = notice_stand_in(&committed);
    kr_release::notices::held(&tree, &stand_in).expect("the committed notice is held to the lock");
    let without: String = committed
        .lines()
        .filter(|line| !line.starts_with("  - serde_json "))
        .map(|line| format!("{line}\n"))
        .collect();
    let (_cut, stand_in, tree) = notice_stand_in(&without);
    let refused = kr_release::notices::held(&tree, &stand_in)
        .expect_err("a notice with no entry for serde_json is refused");
    assert!(refused.to_string().contains("serde_json"), "{refused}");
}

/// A committed notice that still holds the placeholder a permissive licence template has where
/// the owner's copyright line goes is refused by name, though every crate has its entry. The
/// SPDX list's templates, GitHub's and NCSA's each have their own form.
#[test]
fn a_notice_with_a_licence_template_placeholder_is_refused() {
    let committed =
        std::fs::read_to_string(checkout().join("docs/releases/third-party-notices.txt"))
            .expect("the committed notice");
    for placeholder in ["<owner>", "[year] [fullname]", "<Owner Organization Name>"] {
        let marked = format!("{committed}\nCopyright (c) 2020 {placeholder}\n");
        let (_directory, stand_in, tree) = notice_stand_in(&marked);
        let refused = kr_release::notices::held(&tree, &stand_in)
            .expect_err("a notice with a template placeholder is refused");
        let first = placeholder.split(' ').next().expect("a word");
        assert!(
            refused
                .to_string()
                .to_lowercase()
                .contains(&first.to_lowercase()),
            "{placeholder}: {refused}"
        );
    }
}

/// The checkout's committed companion notice, as the text and as the parts of this checkout that
/// the check reads with that text committed in a stand-in.
fn companion_stand_in(notice: &str) -> (tempfile::TempDir, PathBuf) {
    let (directory, stand_in, _tree) = notice_stand_in("");
    let committed = stand_in.join("docs/releases/companion-third-party-notices.txt");
    std::fs::write(committed, notice).expect("the committed companion notice");
    (directory, stand_in)
}

/// Every crate the lock takes into the companion application has an entry in the companion's
/// notice. The committed text has none missing, which is the control; the same text with every
/// entry of one crate cut out names that crate and its version.
#[test]
fn a_companion_notice_that_lacks_a_crate_of_the_application_is_refused() {
    let committed =
        std::fs::read_to_string(checkout().join("docs/releases/companion-third-party-notices.txt"))
            .expect("the committed companion notice");
    let none = kr_release::notices::gaps(&checkout(), &committed, Product::Companion)
        .expect("the lock is read");
    assert!(
        none.is_empty(),
        "the committed companion notice lacks {none:?}"
    );

    let mut cut = Vec::new();
    let text: String = committed
        .lines()
        .filter(|line| match line.strip_prefix("  - tauri ") {
            Some(rest) => {
                cut.push(format!(
                    "tauri {}",
                    rest.split(" | ").next().expect("a version")
                ));
                false
            }
            None => true,
        })
        .map(|line| format!("{line}\n"))
        .collect();
    assert!(!cut.is_empty(), "the companion notice has entries of tauri");
    let lacking = kr_release::notices::gaps(&checkout(), &text, Product::Companion)
        .expect("the lock is read");
    assert_eq!(lacking, cut);
}

/// A checkout whose committed companion notice has no entry for tauri is refused by
/// `held_companion`, which names the crate and its version. The committed text passes, which is the
/// control.
#[test]
fn a_checkout_that_commits_a_companion_notice_without_a_crate_is_refused() {
    let committed =
        std::fs::read_to_string(checkout().join("docs/releases/companion-third-party-notices.txt"))
            .expect("the committed companion notice");
    let (_whole, stand_in) = companion_stand_in(&committed);
    kr_release::notices::held_companion(&stand_in)
        .expect("the committed companion notice is held to the lock");
    let mut cut = Vec::new();
    let without: String = committed
        .lines()
        .filter(|line| match line.strip_prefix("  - tauri ") {
            Some(rest) => {
                cut.push(format!(
                    "tauri {}",
                    rest.split(" | ").next().expect("a version")
                ));
                false
            }
            None => true,
        })
        .map(|line| format!("{line}\n"))
        .collect();
    assert!(!cut.is_empty(), "the companion notice has entries of tauri");
    let (_cut, stand_in) = companion_stand_in(&without);
    let refused = kr_release::notices::held_companion(&stand_in)
        .expect_err("a companion notice with no entry for tauri is refused")
        .to_string();
    let count = format!("has no entry for {} of the crates", cut.len());
    assert!(refused.contains(&count), "{refused}");
    let first = format!("the first {}", cut[0]);
    assert!(refused.contains(&first), "{refused}");
}

/// A committed companion notice that holds the placeholder of a licence template is refused by
/// name, though every crate has its entry.
#[test]
fn a_companion_notice_with_a_licence_template_placeholder_is_refused() {
    let committed =
        std::fs::read_to_string(checkout().join("docs/releases/companion-third-party-notices.txt"))
            .expect("the committed companion notice");
    let marked = format!("{committed}\nCopyright (c) 2020 <owner>\n");
    let (_directory, stand_in) = companion_stand_in(&marked);
    let refused = kr_release::notices::held_companion(&stand_in)
        .expect_err("a companion notice with a template placeholder is refused");
    assert!(refused.to_string().contains("<owner>"), "{refused}");
}

/// The crates in the closing list of the companion's notice are named: with one of them cut out of
/// that list the lock's crate is missing, and with the list whole none is.
#[test]
fn the_closing_list_of_a_companion_notice_names_its_crates() {
    let committed =
        std::fs::read_to_string(checkout().join("docs/releases/companion-third-party-notices.txt"))
            .expect("the committed companion notice");
    let at = committed
        .find("Crates the lock reaches that no companion build compiles")
        .expect("the closing list");
    let (before, list) = committed.split_at(at);
    let cut = list
        .lines()
        .find(|line| line.starts_with("  - ") && !line.contains(" | source "))
        .expect("a crates.io crate in the closing list");
    let name = cut
        .strip_prefix("  - ")
        .and_then(|rest| rest.split(" | ").next())
        .expect("a crate and its version");
    let text: String = before
        .lines()
        .chain(list.lines().filter(|line| *line != cut))
        .map(|line| format!("{line}\n"))
        .collect();
    let lacking = kr_release::notices::gaps(&checkout(), &text, Product::Companion)
        .expect("the lock is read");
    assert_eq!(lacking, vec![name.to_owned()]);
}

/// The refusal of a committed companion notice that lacks a crate names every step that makes the
/// notice again: the packages, the build, the fetch, the two tools and the generator.
#[test]
fn the_refusal_of_a_companion_notice_names_the_steps_that_make_it_again() {
    let committed =
        std::fs::read_to_string(checkout().join("docs/releases/companion-third-party-notices.txt"))
            .expect("the committed companion notice");
    let without: String = committed
        .lines()
        .filter(|line| !line.starts_with("  - tauri "))
        .map(|line| format!("{line}\n"))
        .collect();
    let (_directory, stand_in) = companion_stand_in(&without);
    let refused = kr_release::notices::held_companion(&stand_in)
        .expect_err("a companion notice with no entry for tauri is refused")
        .to_string();
    for step in [
        "pnpm install --frozen-lockfile --prod --filter \"@kalareach/companion...\"",
        "cargo build -p kr-release",
        "cargo fetch --locked",
        "cargo-about 0.9.3",
        "askalono 0.5.0",
        "generate-notices.py write --product companion",
    ] {
        assert!(
            refused.contains(step),
            "the refusal names {step}: {refused}"
        );
    }
}

/// A JavaScript entry does not stand for a crate: with the entries of tauri made entries of a
/// JavaScript package of the same name and version, the lock's tauri is still missing from the
/// companion's notice.
#[test]
fn a_javascript_entry_does_not_stand_for_a_crate_of_the_same_name_and_version() {
    let committed =
        std::fs::read_to_string(checkout().join("docs/releases/companion-third-party-notices.txt"))
            .expect("the committed companion notice");
    let mut cut = Vec::new();
    let text: String = committed
        .lines()
        .map(|line| match line.strip_prefix("  - tauri ") {
            Some(rest) => match rest.split_once(" | rust") {
                Some((version, others)) => {
                    cut.push(format!("tauri {version}"));
                    format!("  - tauri {version} | javascript{others}\n")
                }
                None => format!("{line}\n"),
            },
            None => format!("{line}\n"),
        })
        .collect();
    assert!(!cut.is_empty(), "the companion notice has entries of tauri");
    let lacking = kr_release::notices::gaps(&checkout(), &text, Product::Companion)
        .expect("the lock is read");
    assert_eq!(lacking, cut);
}
