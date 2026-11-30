//! Whether a container runtime can run a case here, for the suites that start real containers.
//!
//! A suite finds a runtime by its `--version`: a program that is not there is a reason to stand
//! down, and one that is there and fails its version, or does not answer it, is a broken install
//! that fails the case. That finds the program, not what the program needs to start a container.
//! A rootless runtime makes its user namespace first, and inside another user namespace that maps
//! one id (a sandbox that runs a test program) the host refuses it. [`namespace_refusal_in`] makes that
//! step on its own (`<runtime> unshare true`) in such a namespace and says what the host answered.
//!
//! A case stands down only for what the host lacks: the program is not there, or the runtime is
//! refused its namespace by the sandbox this process runs in. Where [`REQUIRE_VARIABLE`] is set,
//! which a run that has to show the cases ran sets, it fails instead: a host that should have a
//! runtime must not pass without one. Every other answer, a runtime that does not end its call, a
//! call that a signal ends, a failure that is not that refusal, output that a process the call
//! started still holds, output past [`OUTPUT_LIMIT`] and output that cannot be read, fails the case.
//! The refusal is a whole line of one of the two streams: the streams are never read as one text.

use std::ffi::OsStr;
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::os::fd::OwnedFd;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};

/// Set where a container runtime must be there and usable: a host that lacks one then fails the
/// cases that need it, rather than saying why they did not run.
pub const REQUIRE_VARIABLE: &str = "KR_REQUIRE_CONTAINER_RUNTIME";

/// What a rootless runtime says, on a line of its own, when the user namespace this process runs
/// in does not let it make a user namespace of its own: the refusal that alone lets a case stand
/// down.
pub const NAMESPACE_REFUSAL: &str = "cannot clone: Operation not permitted";

/// How long the call that makes the runtime's user namespace is given, from its start to the end of
/// what it printed.
pub const UNSHARE_BOUND: Duration = Duration::from_secs(60);

/// How long a call that was ended is given to be collected.
const END_BOUND: Duration = Duration::from_secs(5);

/// How long the output of a call that has ended is given to close, at the least: it closes at once
/// unless a process the call started holds it.
const OUTPUT_BOUND: Duration = Duration::from_secs(2);

/// How long the call's two streams are waited on at a time, before the call itself is looked at
/// again.
const STEP: Duration = Duration::from_millis(20);

/// The most that one stream of the call may print, in bytes: a refusal is a few lines, and a
/// runtime that prints more is not refusing.
pub const OUTPUT_LIMIT: usize = 1 << 20;

/// What a call printed, on each of its two streams, which are kept apart.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Said {
    /// What it printed on its standard output.
    pub stdout: String,
    /// What it printed on its standard error.
    pub stderr: String,
}

impl std::fmt::Display for Said {
    fn fmt(&self, to: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            to,
            "on its standard output {:?}, on its standard error {:?}",
            self.stdout, self.stderr
        )
    }
}

/// What one run of the runtime's namespace step came to.
#[derive(Debug)]
pub enum Ran {
    /// It ended with success, and both its streams then closed within [`OUTPUT_LIMIT`].
    Worked,
    /// It ended with a failure, and printed this on its two streams.
    Failed {
        /// Its exit code, or `None` where a signal ended it.
        code: Option<i32>,
        /// What it printed.
        said: Said,
    },
    /// It did not end within its bound, and was ended.
    NotEnded,
    /// It ended, with success or with a failure, but a process it started still holds its output,
    /// which then did not close within the bound.
    OutputHeld,
    /// One of its streams held more than [`OUTPUT_LIMIT`] bytes, and the call was ended.
    OutputTooLong,
    /// One of its streams could not be read.
    OutputUnreadable(String),
    /// It could not be started or waited for.
    NotStarted(String),
}

/// What the namespace step shows about the runtime here.
#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    /// The runtime can make its namespace.
    Usable,
    /// The sandbox this process runs in refuses it the namespace: a case stands down for this
    /// reason.
    StandDown(String),
    /// The step failed in a way that is not that refusal, which fails the case with this message.
    Broken(String),
}

/// Whether the map `uid_map` (the text of `/proc/self/uid_map`) is the identity, as the initial user
/// namespace's is: one line, `0 0 4294967295`, with the fields padded by spaces. A process that is
/// in another user namespace has a map of other ranges.
#[must_use]
pub fn map_is_identity(uid_map: &str) -> bool {
    uid_map.lines().any(|line| {
        let fields: Vec<_> = line.split_whitespace().map(str::parse::<u64>).collect();
        matches!(fields.as_slice(), [Ok(0), Ok(0), Ok(4_294_967_295)])
    })
}

/// Whether the namespace step is made in a process whose map is `uid_map` (`None` where it has no
/// map to read, which is a host with no user namespaces). Only a process in a user namespace of its
/// own can have its runtime refused the namespace by a sandbox; in the initial one, and where there
/// is no map, the cases run and fail for themselves if the runtime cannot work.
#[must_use]
pub fn step_applies(uid_map: Option<&str>) -> bool {
    uid_map.is_some_and(|map| !map_is_identity(map))
}

/// Whether one of the two streams holds the refusal as a line of its own. The streams are not joined:
/// words that begin on one and end on the other are no refusal, and an unfinished last line on one
/// does not run into the first line of the other.
fn says_refusal(said: &Said) -> bool {
    [&said.stdout, &said.stderr]
        .into_iter()
        .any(|stream| stream.lines().any(|line| line.trim() == NAMESPACE_REFUSAL))
}

/// The decision on what the namespace step did, in a process that is in a user namespace of its own.
///
/// The runtime's refusal stands a case down only where the step ended with an exit code and printed
/// the refusal as a line of its own on one stream: a call that a signal ended, or that printed other
/// words around the refusal's, is a broken install. So is output past [`OUTPUT_LIMIT`] and output
/// that could not be read, whatever it held.
#[must_use]
pub fn judge(ran: &Ran) -> Verdict {
    match ran {
        Ran::Worked => Verdict::Usable,
        Ran::Failed {
            code: Some(_),
            said,
        } if says_refusal(said) => Verdict::StandDown(format!(
            "the container runtime cannot make its user namespace inside the one this process runs \
             in: {NAMESPACE_REFUSAL}"
        )),
        Ran::Failed {
            code: Some(code),
            said,
        } => Verdict::Broken(format!(
            "the container runtime's user namespace step failed with exit code {code}, and not in \
             the way a sandbox refuses it: {said}"
        )),
        Ran::Failed { code: None, said } => Verdict::Broken(format!(
            "the container runtime's user namespace step was ended by a signal: {said}"
        )),
        Ran::OutputTooLong => Verdict::Broken(format!(
            "the container runtime's user namespace step printed more than {OUTPUT_LIMIT} bytes on \
             one stream"
        )),
        Ran::OutputUnreadable(error) => Verdict::Broken(format!(
            "the output of the container runtime's user namespace step could not be read: {error}"
        )),
        Ran::NotEnded => Verdict::Broken(format!(
            "the container runtime's user namespace step did not end within {UNSHARE_BOUND:?}"
        )),
        Ran::OutputHeld => Verdict::Broken(
            "the container runtime's user namespace step ended, but a process it started still \
             holds its output"
                .to_owned(),
        ),
        Ran::NotStarted(error) => Verdict::Broken(format!(
            "the container runtime's user namespace step could not be started or waited for: {error}"
        )),
    }
}

/// One stream of the call, read in pieces as it becomes readable, and what it has given so far.
struct Stream<R> {
    /// The stream while it is open, and nothing once it has closed.
    open: Option<R>,
    text: Vec<u8>,
}

/// What one read of a stream came to.
#[derive(Debug, PartialEq, Eq)]
enum Taken {
    /// The stream is open and may hold more.
    Open,
    /// The stream has closed.
    Closed,
    /// The stream holds more than [`OUTPUT_LIMIT`] bytes.
    TooMuch,
    /// The stream could not be read.
    Unreadable(String),
}

impl<R: Read> Stream<R> {
    fn new(open: Option<R>) -> Self {
        Self {
            open,
            text: Vec::new(),
        }
    }

    /// Reads once from the stream, which the caller has found readable (or closed), and keeps what
    /// it gave.
    fn take(&mut self) -> Taken {
        let Some(stream) = self.open.as_mut() else {
            return Taken::Closed;
        };
        let mut piece = [0_u8; 16 * 1024];
        match stream.read(&mut piece) {
            Ok(0) => {
                self.open = None;
                Taken::Closed
            }
            Ok(read) => {
                // The limit is checked before the buffer grows: what lies past it is not kept.
                let room = OUTPUT_LIMIT.saturating_sub(self.text.len());
                self.text.extend_from_slice(&piece[..read.min(room)]);
                if read > room {
                    Taken::TooMuch
                } else {
                    Taken::Open
                }
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => Taken::Open,
            Err(error) => Taken::Unreadable(error.to_string()),
        }
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.text).trim().to_owned()
    }
}

/// A stream of the call as the probe reads it: the read end of a pipe.
type CallStream = Stream<File>;

fn pipe_end(stream: Option<impl Into<OwnedFd>>) -> CallStream {
    Stream::new(stream.map(|stream| File::from(stream.into())))
}

/// Waits for at most `wait` for either stream to become readable or to close, and reads each one
/// that did. A stream past its limit or one that cannot be read gives the failure it is.
fn read_ready(streams: &mut [CallStream; 2], wait: Duration) -> Result<(), Ran> {
    let mut fds = Vec::new();
    let mut at = Vec::new();
    for (index, stream) in streams.iter().enumerate() {
        if let Some(file) = &stream.open {
            fds.push(PollFd::new(file, PollFlags::IN));
            at.push(index);
        }
    }
    if fds.is_empty() {
        std::thread::sleep(wait);
        return Ok(());
    }
    let wait = Timespec {
        tv_sec: i64::try_from(wait.as_secs()).unwrap_or(i64::MAX),
        tv_nsec: i64::from(wait.subsec_nanos()),
    };
    match poll(&mut fds, Some(&wait)) {
        Ok(_) | Err(rustix::io::Errno::INTR) => {}
        Err(errno) => {
            return Err(Ran::OutputUnreadable(
                std::io::Error::from(errno).to_string(),
            ));
        }
    }
    // Anything but "not ready" is read: data, the end of the stream, or an error that the read names.
    let ready: Vec<usize> = fds
        .iter()
        .zip(&at)
        .filter(|(fd, _)| !fd.revents().is_empty())
        .map(|(_, index)| *index)
        .collect();
    for index in ready {
        match streams[index].take() {
            Taken::Open | Taken::Closed => {}
            Taken::TooMuch => return Err(Ran::OutputTooLong),
            Taken::Unreadable(error) => return Err(Ran::OutputUnreadable(error)),
        }
    }
    Ok(())
}

/// Ends `child`, which the caller has just found still running, and waits for it for at most
/// [`END_BOUND`]. Nothing is sent where the child has been waited for already, or where it cannot
/// be waited for: see [`run_unshare`].
fn end(child: &mut Child) {
    if !matches!(child.try_wait(), Ok(None)) {
        return;
    }
    let _ = child.kill();
    let by = Instant::now() + END_BOUND;
    while matches!(child.try_wait(), Ok(None)) && Instant::now() < by {
        std::thread::sleep(STEP);
    }
}

/// Runs `program unshare true` and says what came of it. The whole call, from its start to the end
/// of what it printed, is given `bound` (and, at the least, two seconds for its output after it has
/// ended); a call that does not end is ended, and what it printed is dropped.
///
/// The call's two streams are read here, one poll at a time, while the call runs, so that it is
/// never held at a full pipe and no thread outlives this function: what a process the call started
/// goes on to print after this returns finds the pipes closed. Each stream is given
/// [`OUTPUT_LIMIT`] bytes, and no byte past it is kept.
///
/// Whatever status the call ends with is kept until both streams have closed: success is answered
/// only then, so that a call that ends with success while a process it started holds its output, or
/// goes on to print past the limit, has not worked.
///
/// A signal is sent only to a call that its own `try_wait` has just found running. Where that
/// fails, another waiter in this process may have collected the child, and its number may name
/// another process by now: the failure is returned and nothing is sent.
#[must_use]
pub fn run_unshare(program: &OsStr, bound: Duration) -> Ran {
    let begun = Instant::now();
    let mut child = match Command::new(program)
        .args(["unshare", "true"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(error) => return Ran::NotStarted(error.to_string()),
    };
    let mut streams = [pipe_end(child.stdout.take()), pipe_end(child.stderr.take())];
    let mut ended: Option<(ExitStatus, Instant)> = None;
    loop {
        if ended.is_none() {
            match child.try_wait() {
                Ok(Some(status)) => ended = Some((status, Instant::now())),
                Ok(None) => {}
                Err(error) => return Ran::NotStarted(error.to_string()),
            }
        }
        match &ended {
            None if begun.elapsed() >= bound => {
                end(&mut child);
                return Ran::NotEnded;
            }
            Some((status, at)) => {
                if streams.iter().all(|stream| stream.open.is_none()) {
                    // Success counts only here, once both streams have closed within the limit.
                    if status.success() {
                        return Ran::Worked;
                    }
                    return Ran::Failed {
                        code: status.code(),
                        said: Said {
                            stdout: streams[0].text(),
                            stderr: streams[1].text(),
                        },
                    };
                }
                if Instant::now() >= (begun + bound).max(*at + OUTPUT_BOUND) {
                    return Ran::OutputHeld;
                }
            }
            None => {}
        }
        if let Err(ran) = read_ready(&mut streams, STEP) {
            if ended.is_none() {
                end(&mut child);
            }
            return ran;
        }
    }
}

/// The text of this process's user-id map (`/proc/self/uid_map`), where it has one.
#[must_use]
pub fn own_uid_map() -> Option<String> {
    std::fs::read_to_string("/proc/self/uid_map").ok()
}

/// Why the container runtime `program`, which has answered its `--version`, cannot make its user
/// namespace in a process whose map is `uid_map` (see [`own_uid_map`]), or nothing where it can, or
/// where the process is not in a user namespace of its own (see [`step_applies`]).
///
/// # Panics
///
/// Panics where the step fails in a way that is not that refusal, or does not end.
#[must_use]
pub fn namespace_refusal_in(program: &OsStr, uid_map: Option<&str>) -> Option<String> {
    if !step_applies(uid_map) {
        return None;
    }
    match judge(&run_unshare(program, UNSHARE_BOUND)) {
        Verdict::Usable => None,
        Verdict::StandDown(why) => Some(why),
        Verdict::Broken(message) => panic!("{message}"),
    }
}

/// What a case does where the runtime is unavailable for `why`, in a run whose [`REQUIRE_VARIABLE`]
/// is `required`.
#[derive(Debug, PartialEq, Eq)]
pub enum Standing {
    /// Stand down for this reason.
    StandDown(String),
    /// Fail with this message.
    Fail(String),
}

/// The decision for a runtime that is unavailable for `why`: a run that requires a runtime fails.
#[must_use]
pub fn standing_given(why: &str, required: Option<&OsStr>) -> Standing {
    if required.is_some() {
        Standing::Fail(format!(
            "{REQUIRE_VARIABLE} is set and no container runtime can run here: {why}"
        ))
    } else {
        Standing::StandDown(why.to_owned())
    }
}

/// Stands the case down for `why`, or fails it where `required` (the value of [`REQUIRE_VARIABLE`])
/// is set. The caller returns afterwards.
///
/// # Panics
///
/// Panics where `required` is set.
pub fn stand_down_given(why: &str, required: Option<&OsStr>) {
    match standing_given(why, required) {
        Standing::StandDown(reason) => super::stand_down(&reason),
        Standing::Fail(message) => panic!("{message}"),
    }
}

/// [`stand_down_given`] for this run's own [`REQUIRE_VARIABLE`].
///
/// # Panics
///
/// Panics where the run requires a container runtime.
pub fn unavailable(why: &str) {
    stand_down_given(why, std::env::var_os(REQUIRE_VARIABLE).as_deref());
}

#[cfg(test)]
mod tests {
    use super::{OUTPUT_LIMIT, Stream, Taken};

    /// A stream whose every read gives the same answer.
    struct Reading(std::io::Result<usize>);

    impl std::io::Read for Reading {
        fn read(&mut self, into: &mut [u8]) -> std::io::Result<usize> {
            match &self.0 {
                Ok(read) => {
                    let read = (*read).min(into.len());
                    into[..read].fill(b'x');
                    Ok(read)
                }
                Err(error) => Err(std::io::Error::new(
                    error.kind(),
                    "the stand-in stream fails",
                )),
            }
        }
    }

    /// A stream that cannot be read is a failure of its own, and is never taken for a stream that
    /// has closed with nothing to say.
    #[test]
    fn a_stream_that_cannot_be_read_is_unreadable_and_not_closed() {
        let mut broken = Stream::new(Some(Reading(Err(
            std::io::ErrorKind::PermissionDenied.into()
        ))));
        assert_eq!(
            broken.take(),
            Taken::Unreadable("the stand-in stream fails".to_owned())
        );
        let mut interrupted =
            Stream::new(Some(Reading(Err(std::io::ErrorKind::Interrupted.into()))));
        assert_eq!(interrupted.take(), Taken::Open);
    }

    /// A stream is read up to its limit, and one byte more is too much.
    #[test]
    fn a_stream_is_read_up_to_its_limit_and_no_further() {
        let mut full = Stream::new(Some(Reading(Ok(16 * 1024))));
        let mut taken = Taken::Open;
        while taken == Taken::Open && full.text.len() < OUTPUT_LIMIT {
            taken = full.take();
        }
        assert_eq!(full.text.len(), OUTPUT_LIMIT);
        assert_eq!(
            taken,
            Taken::Open,
            "a stream of exactly the limit is not too long"
        );
        assert_eq!(full.take(), Taken::TooMuch);

        let mut empty = Stream::new(Some(Reading(Ok(0))));
        assert_eq!(empty.take(), Taken::Closed);
        assert_eq!(empty.take(), Taken::Closed, "a closed stream stays closed");
    }

    /// The limit is checked before the buffer grows: the one byte past it is refused and not kept,
    /// and a read that reaches past it keeps nothing beyond it. The buffer does not grow either.
    #[test]
    fn a_byte_past_the_limit_is_refused_before_it_is_kept() {
        let mut full = Stream {
            open: Some(Reading(Ok(1))),
            text: vec![b'x'; OUTPUT_LIMIT],
        };
        let capacity = full.text.capacity();
        assert_eq!(full.take(), Taken::TooMuch);
        assert_eq!(
            full.text.len(),
            OUTPUT_LIMIT,
            "the byte past the limit was kept"
        );
        assert_eq!(
            full.text.capacity(),
            capacity,
            "the buffer grew for the byte past the limit"
        );

        let mut wide = Stream {
            open: Some(Reading(Ok(16 * 1024))),
            text: vec![b'x'; OUTPUT_LIMIT - 1],
        };
        assert_eq!(wide.take(), Taken::TooMuch);
        assert_eq!(
            wide.text.len(),
            OUTPUT_LIMIT,
            "a read past the limit kept more than the limit allows"
        );
    }
}
