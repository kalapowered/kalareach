//! The programs that read and write a terminal application's settings, run with a limit.
//!
//! `gsettings`, `defaults`, `plutil` and `pgrep` answer from a service or from the system's own
//! tables, and a host whose service is stuck lets any of them wait for ever. Every call here ends at
//! its own limit, or at the end of the budget of the work it is part of, whichever comes first. A
//! call that ran past either is killed and is a failure, never an answer.
//!
//! A piece of work that only reads, such as the first half of an install, runs inside [`reading`] and
//! shares one budget between its calls. A write does not run inside one: a write cut short for want of
//! time would leave keys behind that the take-back, which runs on the same terms, could not then
//! reach.

use std::cell::Cell;
use std::ffi::OsStr;
use std::io::{Read as _, Write as _};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// The program that reads and writes preferences.
pub(super) const DEFAULTS: &str = "/usr/bin/defaults";

/// The program that edits and converts property lists.
pub(super) const PLUTIL: &str = "/usr/bin/plutil";

/// The program that finds processes by name.
#[cfg(unix)]
pub(super) const PGREP: &str = "/usr/bin/pgrep";

/// Whether a process of this user is running under `name`. A `pgrep` that does not answer in time,
/// or that cannot be started, says nothing of the sort, and the process is then taken to be running:
/// a write over a running program is lost when it ends, and a refusal is the safe mistake.
#[cfg(unix)]
pub(super) fn is_running(name: &str) -> bool {
    is_running_by(OsStr::new(PGREP), name)
}

/// [`is_running`] with the program that looks, so that a case can give it one that is not there.
#[cfg(unix)]
fn is_running_by(pgrep: &OsStr, name: &str) -> bool {
    let uid = rustix::process::getuid().as_raw().to_string();
    match run(&Call {
        program: pgrep,
        environment: &[],
        arguments: &["-x", "-u", &uid, name],
        input: b"",
    }) {
        Ended::Finished { code, .. } => code == Some(0),
        Ended::NotStarted(_) | Ended::Unanswered => true,
    }
}

/// Whether a process of this user is running under `name`: no program here runs.
#[cfg(not(unix))]
pub(super) const fn is_running(_name: &str) -> bool {
    false
}

/// How long one call may take. A host with no settings service can wait for one.
pub(super) const CALL_LIMIT: Duration = Duration::from_secs(15);

/// How long the reading half of an install may take for all its calls together.
const READING_BUDGET: Duration = Duration::from_secs(20);

/// How long what a tool left in its pipe is waited for once the tool has ended: a program it started
/// and left running holds the pipe open, and is not waited for.
const PIPE_GRACE: Duration = Duration::from_secs(1);

/// One call.
pub(super) struct Call<'a> {
    /// The program: a path, or a name found on the search path.
    pub program: &'a OsStr,
    /// The variables it is run with, set over the process's own.
    pub environment: &'a [(String, String)],
    /// Its arguments.
    pub arguments: &'a [&'a str],
    /// What it is given on its standard input; nothing where this is empty.
    pub input: &'a [u8],
}

/// How a call ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Ended {
    /// The program could not be started; the kind of the error is why.
    NotStarted(std::io::ErrorKind),
    /// The program did not end in time and was killed, or no time was left to start it.
    Unanswered,
    /// The program ended by itself: its exit status (`None` where a signal ended it) and what it
    /// printed.
    Finished { code: Option<i32>, printed: Vec<u8> },
}

thread_local! {
    /// The moment by which the work this thread is doing must have made its calls, where the work has
    /// a budget.
    static UNTIL: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// Puts the budget of the enclosing work back when a piece of work ends, by whatever way.
struct Enclosing(Option<Instant>);

impl Drop for Enclosing {
    fn drop(&mut self) {
        UNTIL.set(self.0);
    }
}

/// Runs `work` with `budget` for every call it makes on this thread: a call that has no time left is
/// not started. Work inside another budget has the sooner of the two.
pub(super) fn within<T>(budget: Duration, work: impl FnOnce() -> T) -> T {
    let enclosing = UNTIL.get();
    let mine = Instant::now() + budget;
    let _restore = Enclosing(enclosing);
    UNTIL.set(Some(
        enclosing.map_or(mine, |enclosing| enclosing.min(mine)),
    ));
    work()
}

/// Runs `work`, the reading half of an install, with the one budget that half has.
pub(super) fn reading<T>(work: impl FnOnce() -> T) -> T {
    within(READING_BUDGET, work)
}

/// The time the work this thread is in has left, where it has a budget.
fn left() -> Option<Duration> {
    UNTIL
        .get()
        .map(|until| until.saturating_duration_since(Instant::now()))
}

/// Runs a program and waits for it at most [`CALL_LIMIT`].
pub(super) fn run(call: &Call<'_>) -> Ended {
    run_for(call, CALL_LIMIT)
}

/// Runs a program and waits for it at most `limit`, or for what is left of the budget of the work it
/// is part of.
fn run_for(call: &Call<'_>, limit: Duration) -> Ended {
    let limit = left().map_or(limit, |left| limit.min(left));
    if limit.is_zero() {
        return Ended::Unanswered;
    }
    let mut command = Command::new(call.program);
    command
        .args(call.arguments)
        .envs(call.environment.iter().map(|(name, value)| (name, value)))
        .stdin(if call.input.is_empty() {
            Stdio::null()
        } else {
            Stdio::piped()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => return Ended::NotStarted(error.kind()),
    };
    // The input goes in as the program runs: one that never reads it would otherwise hold the caller
    // at the write, past any limit. A write that fails because the program stopped reading is not
    // an answer; what the program says decides.
    if let Some(mut stdin) = child.stdin.take() {
        let input = call.input.to_vec();
        std::thread::spawn(move || {
            let _ = stdin.write_all(&input);
        });
    }
    // What the program prints is read as it runs: one that prints more than a pipe holds would
    // otherwise wait for a reader until its limit.
    let reader = child.stdout.take().map(|mut stdout| {
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let mut printed = Vec::new();
            let _ = stdout.read_to_end(&mut printed);
            let _ = sender.send(printed);
        });
        receiver
    });
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < limit => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok(None) | Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Ended::Unanswered;
            }
        }
    };
    let printed = match reader {
        Some(reader) => match reader.recv_timeout(PIPE_GRACE) {
            Ok(printed) => printed,
            Err(_) => return Ended::Unanswered,
        },
        None => Vec::new(),
    };
    Ended::Finished {
        code: status.code(),
        printed,
    }
}

#[cfg(all(test, unix))]
pub(super) mod standing_in {
    //! What a case needs to run a stand-in for a tool that does not answer: a program of its own in a
    //! folder of its own, and a bound on the case itself, so that a call that never ends fails the case
    //! and does not hold it.

    use std::path::{Path, PathBuf};
    use std::sync::mpsc;
    use std::time::Duration;

    /// How long a case waits for a call that it expects to end at a limit it set small.
    pub(in super::super) const CEILING: Duration = Duration::from_secs(20);

    /// Places a script called `name` in `directory`, runnable, and returns its path.
    pub(in super::super) fn program(directory: &Path, name: &str, script: &str) -> PathBuf {
        let program = directory.join(name);
        kr_ipc::testing::place_script(&program, script);
        program
    }

    /// Runs `work` on a thread of its own and waits `ceiling` for it.
    ///
    /// # Panics
    ///
    /// Panics when `work` did not end in time, which is the failure a call without a limit gives.
    pub(in super::super) fn finishes_within<T: Send + 'static>(
        ceiling: Duration,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> T {
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(work());
        });
        receiver
            .recv_timeout(ceiling)
            .expect("the work ended within its ceiling")
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::path::Path;

    use super::standing_in::{CEILING, finishes_within, program};
    use super::*;

    /// Runs the stand-in at `path` with `input`, as a call that ends at `limit`.
    fn run_stand_in(path: &Path, input: &[u8], limit: Duration) -> Ended {
        let path = path.to_path_buf();
        let input = input.to_vec();
        finishes_within(CEILING, move || {
            run_for(
                &Call {
                    program: path.as_os_str(),
                    environment: &[],
                    arguments: &[],
                    input: &input,
                },
                limit,
            )
        })
    }

    /// A tool that never ends is killed at the call's limit: the caller has its answer at the limit,
    /// and the tool does not go on to what it would do after it.
    #[test]
    fn a_tool_that_never_ends_is_killed_at_its_limit() {
        let directory = kr_ipc::testing::PrivateTempDir::create();
        // Two seconds of waiting, then a mark. A tool left running past the limit leaves the mark.
        let stand_in = program(
            directory.path(),
            "tool",
            "#!/bin/sh\nsleep 2\n: > \"${0%/*}/late\"\n",
        );
        let started = Instant::now();
        let ended = run_stand_in(&stand_in, b"", Duration::from_millis(300));
        assert_eq!(ended, Ended::Unanswered);
        assert!(
            started.elapsed() < Duration::from_millis(1500),
            "the call ended at its limit, not when the tool would have: {:?}",
            started.elapsed()
        );
        std::thread::sleep(Duration::from_millis(3000));
        assert!(
            !directory.path().join("late").exists(),
            "the tool was killed at the limit and did not go on"
        );
    }

    /// A call made when the budget is already spent starts nothing.
    #[test]
    fn a_call_made_with_no_budget_left_starts_nothing() {
        let directory = kr_ipc::testing::PrivateTempDir::create();
        let stand_in = program(
            directory.path(),
            "tool",
            "#!/bin/sh\n: > \"${0%/*}/started\"\nexec sleep 600\n",
        );
        let path = stand_in.clone();
        let ended = finishes_within(CEILING, move || {
            within(Duration::ZERO, || {
                run(&Call {
                    program: path.as_os_str(),
                    environment: &[],
                    arguments: &[],
                    input: b"",
                })
            })
        });
        assert_eq!(ended, Ended::Unanswered);
        assert!(
            !directory.path().join("started").exists(),
            "no program was started for a budget with nothing left"
        );
    }

    /// The calls of one piece of work share its budget: the first call that never ends takes what
    /// there is, and the calls after it are not started.
    #[test]
    fn the_calls_of_one_piece_of_work_share_its_budget() {
        let directory = kr_ipc::testing::PrivateTempDir::create();
        let stand_in = program(
            directory.path(),
            "tool",
            "#!/bin/sh\necho started >> \"${0%/*}/starts\"\nexec sleep 600\n",
        );
        let path = stand_in.clone();
        let started = Instant::now();
        let ended = finishes_within(CEILING, move || {
            within(Duration::from_millis(500), || {
                (0..3)
                    .map(|_| {
                        run(&Call {
                            program: path.as_os_str(),
                            environment: &[],
                            arguments: &[],
                            input: b"",
                        })
                    })
                    .collect::<Vec<_>>()
            })
        });
        assert_eq!(ended, vec![Ended::Unanswered; 3]);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "three calls that never end ended at one budget, not at one limit each: {:?}",
            started.elapsed()
        );
        let starts = std::fs::read_to_string(directory.path().join("starts"))
            .expect("the first call was started");
        assert_eq!(starts.lines().count(), 1, "only the first call was started");
    }

    /// A budget lasts as long as the work it was given to, and the sooner of two budgets rules.
    #[test]
    fn a_budget_ends_with_the_work_it_was_given_to() {
        assert_eq!(left(), None, "no budget outside any work");
        reading(|| {
            let left = left().expect("the reading half has a budget");
            assert!(
                left <= READING_BUDGET && left > READING_BUDGET - Duration::from_secs(5),
                "the reading half has twenty seconds: {left:?}"
            );
        });
        assert_eq!(left(), None, "the budget ended with the work");
        within(Duration::from_secs(600), || {
            within(Duration::from_millis(50), || {
                assert!(left().is_some_and(|left| left <= Duration::from_millis(50)));
            });
            assert!(
                left().is_some_and(|left| left > Duration::from_secs(300)),
                "the outer budget came back after the inner work"
            );
        });
        assert_eq!(left(), None);
    }

    /// A tool that ends by itself gives its status and what it printed.
    #[test]
    fn a_tool_that_ends_gives_its_status_and_its_output() {
        let directory = kr_ipc::testing::PrivateTempDir::create();
        let stand_in = program(directory.path(), "tool", "#!/bin/sh\necho hello\nexit 3\n");
        assert_eq!(
            run_stand_in(&stand_in, b"", CALL_LIMIT),
            Ended::Finished {
                code: Some(3),
                printed: b"hello\n".to_vec(),
            }
        );
    }

    /// What a tool prints that is more than a pipe holds is all read, and what a tool is given that
    /// is more than a pipe holds is all given, while the tool writes: neither waits for the other.
    #[test]
    fn output_and_input_larger_than_a_pipe_pass_whole() {
        let directory = kr_ipc::testing::PrivateTempDir::create();
        let printing = program(
            directory.path(),
            "printing",
            "#!/bin/sh\nyes xxxxxxxxxx | head -n 30000\n",
        );
        assert_eq!(
            run_stand_in(&printing, b"", CALL_LIMIT),
            Ended::Finished {
                code: Some(0),
                printed: "xxxxxxxxxx\n".repeat(30_000).into_bytes(),
            }
        );
        let echoing = program(directory.path(), "echoing", "#!/bin/sh\nexec cat\n");
        let input = "0123456789".repeat(40_000).into_bytes();
        assert_eq!(
            run_stand_in(&echoing, &input, CALL_LIMIT),
            Ended::Finished {
                code: Some(0),
                printed: input,
            }
        );
    }

    /// A tool that never reads what it is given does not hold the caller at the write: the call ends at
    /// its limit.
    #[test]
    fn a_tool_that_never_reads_its_input_does_not_hold_the_call() {
        let directory = kr_ipc::testing::PrivateTempDir::create();
        let stand_in = program(directory.path(), "tool", "#!/bin/sh\nexec sleep 600\n");
        let input = vec![b'x'; 4 * 1024 * 1024];
        assert_eq!(
            run_stand_in(&stand_in, &input, Duration::from_millis(300)),
            Ended::Unanswered
        );
    }

    /// A program that is not there is a start that failed, not an answer.
    #[test]
    fn a_program_that_is_not_there_is_not_started() {
        let directory = kr_ipc::testing::PrivateTempDir::create();
        assert_eq!(
            run_stand_in(&directory.path().join("absent"), b"", CALL_LIMIT),
            Ended::NotStarted(std::io::ErrorKind::NotFound)
        );
    }

    /// A `pgrep` that cannot be started says nothing of the program, so it is taken to run; one that
    /// answers is believed, in both of its answers.
    #[test]
    fn a_pgrep_that_cannot_start_means_the_program_runs() {
        let directory = kr_ipc::testing::PrivateTempDir::create();
        let absent = directory.path().join("pgrep-not-there");
        assert!(is_running_by(absent.as_os_str(), "konsole"));
        let found = program(directory.path(), "pgrep-found", "#!/bin/sh\nexit 0\n");
        assert!(is_running_by(found.as_os_str(), "konsole"));
        let none = program(directory.path(), "pgrep-none", "#!/bin/sh\nexit 1\n");
        assert!(!is_running_by(none.as_os_str(), "konsole"));
    }
}
