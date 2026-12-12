//! Runs a program that a case starts under a time bound, so that a program that does not end fails
//! the case instead of holding it.
//!
//! `tests/cut.rs` and `tests/cut_workflows.rs` include this file with `#[path]`, and each uses
//! [`bounded`]. `tests/release_tree.rs` keeps a runner of its own, which holds the cap on each
//! stream and the bound on the wait for an ended program that this file holds.
//!
//! Two limits stand. A descendant that holds an output open after the program has ended is not
//! ended here: the case fails for the open output, and the bound of the job that runs the case ends
//! the descendant. On Windows no group is signalled, and the program alone is ended.

use std::io::Read;
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

/// How long the output of a program that has ended may take to close.
const OUTPUT_BOUND: Duration = Duration::from_secs(10);

/// How long the wait for an ended program to be collected may take before it is given up.
const COLLECT_BOUND: Duration = Duration::from_secs(10);

/// How often the program is asked whether it has ended.
const POLL: Duration = Duration::from_millis(20);

/// How much of each stream is kept, which is 8 MiB. A program that writes more is not held on a full
/// pipe: the rest is read and dropped, and the case fails for it once the program has ended.
const OUTPUT_CAP: usize = 8 * 1024 * 1024;

/// What one stream gave: the bytes kept up to the cap, and whether more followed them.
struct Stream {
    kept: Vec<u8>,
    over_the_cap: bool,
}

/// Reads `stream` to its end on a thread of its own and sends what it kept, with the bytes past
/// [`OUTPUT_CAP`] read and dropped.
fn drain(mut stream: impl Read + Send + 'static) -> mpsc::Receiver<Stream> {
    let (send, receive) = mpsc::channel();
    thread::spawn(move || {
        let mut kept = Vec::new();
        let mut over_the_cap = false;
        let mut chunk = [0_u8; 64 * 1024];
        loop {
            match stream.read(&mut chunk) {
                Ok(0) => break,
                Ok(count) => {
                    let room = OUTPUT_CAP - kept.len();
                    kept.extend_from_slice(&chunk[..count.min(room)]);
                    over_the_cap |= count > room;
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        let _ = send.send(Stream { kept, over_the_cap });
    });
    receive
}

/// Ends a program that has not been collected: its group, where it leads one of its own, and the
/// program itself. Returns whether the program was collected within [`COLLECT_BOUND`].
///
/// The group is signalled only here, where the program is known to be running and uncollected, so
/// its number still names the group it leads.
fn end(child: &mut Child, group: bool) -> bool {
    #[cfg(unix)]
    if group
        && let Some(leader) = i32::try_from(child.id())
            .ok()
            .and_then(rustix::process::Pid::from_raw)
        && leader.as_raw_pid() > 1
    {
        let _ = rustix::process::kill_process_group(leader, rustix::process::Signal::KILL);
    }
    #[cfg(not(unix))]
    let _ = group;
    let _ = child.kill();
    collected(child)
}

/// Waits for a program that has been ended to be collected, and gives the wait up at
/// [`COLLECT_BOUND`]. Returns whether the program was collected.
fn collected(child: &mut Child) -> bool {
    let deadline = Instant::now() + COLLECT_BOUND;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) if Instant::now() < deadline => thread::sleep(POLL),
            Ok(None) | Err(_) => return false,
        }
    }
}

/// What the failure of an ended program adds when the program could not be collected.
fn uncollected(collected: bool) -> String {
    if collected {
        String::new()
    } else {
        format!(", and it could not be collected within {COLLECT_BOUND:?}: the wait was given up")
    }
}

/// Runs `command` to its end within `bound` and returns what it wrote. A program that is still
/// running at the bound is ended, with the processes of its group where the program leads one, and
/// the case fails naming `step`; the wait for the ended program to be collected is itself bounded.
/// Where the program ends but its output stays open, or a stream holds more than the cap, the case
/// fails too.
///
/// # Panics
///
/// Panics when the program does not start, runs past `bound`, leaves its output open, or writes more
/// than [`OUTPUT_CAP`] bytes to one stream.
pub fn bounded(command: &mut Command, bound: Duration, step: &str) -> Output {
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(command, 0);
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|error| panic!("{step}: the program does not start: {error}"));
    let stdout = drain(child.stdout.take().expect("a piped output"));
    let stderr = drain(child.stderr.take().expect("a piped error stream"));
    let deadline = Instant::now() + bound;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => thread::sleep(POLL),
            Ok(None) => {
                let collected = end(&mut child, true);
                panic!(
                    "{step}: the program ran past {bound:?} and was ended{}",
                    uncollected(collected)
                );
            }
            Err(error) => {
                // What state the program is in is not known, so no group is signalled.
                let collected = end(&mut child, false);
                panic!(
                    "{step}: the state of the program cannot be read: {error}{}",
                    uncollected(collected)
                );
            }
        }
    };
    let closed = |output: mpsc::Receiver<Stream>, name: &str| {
        let stream = output
            .recv_timeout(OUTPUT_BOUND)
            .unwrap_or_else(|_| panic!("{step}: its {name} did not close within {OUTPUT_BOUND:?}"));
        assert!(
            !stream.over_the_cap,
            "{step}: its {name} held more than the cap of {OUTPUT_CAP} bytes"
        );
        stream.kept
    };
    Output {
        status,
        stdout: closed(stdout, "output"),
        stderr: closed(stderr, "error stream"),
    }
}
