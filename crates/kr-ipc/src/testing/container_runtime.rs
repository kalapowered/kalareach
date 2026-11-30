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
//! call that a signal ends, a failure that is not that refusal, and output that a process the call
//! started still holds, fails the case.

use std::ffi::OsStr;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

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

/// What one run of the runtime's namespace step came to.
#[derive(Debug)]
pub enum Ran {
    /// It ended with success.
    Worked,
    /// It ended with a failure, and printed this on its two streams.
    Failed {
        /// Its exit code, or `None` where a signal ended it.
        code: Option<i32>,
        /// What it printed.
        said: String,
    },
    /// It did not end within its bound, and was ended.
    NotEnded,
    /// It ended with a failure, but a process it started still holds its output, which then did
    /// not close within the bound.
    OutputHeld,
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

/// Whether what the step printed holds the refusal as a line of its own.
fn says_refusal(said: &str) -> bool {
    said.lines().any(|line| line.trim() == NAMESPACE_REFUSAL)
}

/// The decision on what the namespace step did, in a process that is in a user namespace of its own.
///
/// The runtime's refusal stands a case down only where the step ended with an exit code and printed
/// the refusal as a line of its own: a call that a signal ended, or that printed other words around
/// the refusal's, is a broken install.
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
        Ran::NotEnded => Verdict::Broken(format!(
            "the container runtime's user namespace step did not end within {UNSHARE_BOUND:?}"
        )),
        Ran::OutputHeld => Verdict::Broken(
            "the container runtime's user namespace step ended, but a process it started still \
             holds its output"
                .to_owned(),
        ),
        Ran::NotStarted(error) => Verdict::Broken(format!(
            "the container runtime's user namespace step could not be started: {error}"
        )),
    }
}

/// Reads `stream` on a thread of its own, so that the call is never held at a full pipe, and sends
/// what it printed when the stream closes.
fn collect<R: std::io::Read + Send + 'static>(stream: Option<R>) -> mpsc::Receiver<String> {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut said = Vec::new();
        if let Some(mut stream) = stream {
            let _ = stream.read_to_end(&mut said);
        }
        let _ = sender.send(String::from_utf8_lossy(&said).into_owned());
    });
    receiver
}

/// Ends `child` and waits for it for at most [`END_BOUND`].
fn end(child: &mut Child) {
    let _ = child.kill();
    let by = Instant::now() + END_BOUND;
    while matches!(child.try_wait(), Ok(None)) && Instant::now() < by {
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Runs `program unshare true` and says what came of it. The whole call, from its start to the end
/// of what it printed, is given `bound` (and, at the least, two seconds for its output after it has
/// ended); a call that does not end is ended, and what it printed is dropped.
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
    let streams = [collect(child.stdout.take()), collect(child.stderr.take())];
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if begun.elapsed() < bound => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Ok(None) => {
                end(&mut child);
                return Ran::NotEnded;
            }
            Err(error) => {
                end(&mut child);
                return Ran::NotStarted(error.to_string());
            }
        }
    };
    if status.success() {
        return Ran::Worked;
    }
    let by = Instant::now() + bound.saturating_sub(begun.elapsed()).max(OUTPUT_BOUND);
    let mut said = String::new();
    for stream in streams {
        match stream.recv_timeout(by.saturating_duration_since(Instant::now())) {
            Ok(text) => said.push_str(&text),
            Err(_) => return Ran::OutputHeld,
        }
    }
    Ran::Failed {
        code: status.code(),
        said: said.trim().to_owned(),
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
