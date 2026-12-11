//! Runs a program that a case starts under a time bound, so that a program that does not end fails
//! the case instead of holding it.
//!
//! The test files that start a program of their own include this file with `#[path]`, and each uses
//! [`bounded`].

use std::io::Read;
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

/// How long the output of a program that has ended may take to close.
const OUTPUT_BOUND: Duration = Duration::from_secs(10);

/// How often the program is asked whether it has ended.
const POLL: Duration = Duration::from_millis(20);

/// Reads `stream` to its end on a thread of its own and sends what it read.
fn drain(mut stream: impl Read + Send + 'static) -> mpsc::Receiver<Vec<u8>> {
    let (send, receive) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stream.read_to_end(&mut bytes);
        let _ = send.send(bytes);
    });
    receive
}

/// Ends a program that has not been collected: its group, where it leads one of its own, and the
/// program itself.
///
/// The group is signalled only here, where the program is known to be running and uncollected, so
/// its number still names the group it leads.
fn end(child: &mut Child, group: bool) {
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
    let _ = child.wait();
}

/// Runs `command` to its end within `bound` and returns what it wrote. A program that is still
/// running at the bound is ended, with the processes of its group where the program leads one, and
/// the case fails naming `step`. Where the program ends but its output stays open, the case fails
/// too.
///
/// # Panics
///
/// Panics when the program does not start, runs past `bound`, or leaves its output open.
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
                end(&mut child, true);
                panic!("{step}: the program ran past {bound:?} and was ended");
            }
            Err(error) => {
                // What state the program is in is not known, so no group is signalled.
                end(&mut child, false);
                panic!("{step}: the state of the program cannot be read: {error}");
            }
        }
    };
    let closed = |output: mpsc::Receiver<Vec<u8>>, name: &str| {
        output
            .recv_timeout(OUTPUT_BOUND)
            .unwrap_or_else(|_| panic!("{step}: its {name} did not close within {OUTPUT_BOUND:?}"))
    };
    Output {
        status,
        stdout: closed(stdout, "output"),
        stderr: closed(stderr, "error stream"),
    }
}
