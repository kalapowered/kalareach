//! Whether a container runtime can run a case here, for the suites that start real containers.
//!
//! A suite finds a runtime by its `--version`: a program that is not there is a reason to stand
//! down, and one that is there and fails its version, or does not answer it, is a broken install
//! that fails the case. That finds the program, not what the program needs to start a container.
//! A rootless runtime makes its user namespace first, and inside another user namespace that maps
//! one id (a sandbox that runs a test program) the host refuses it. [`namespace_refusal`] makes that
//! step on its own (`<runtime> unshare true`) and says what the host answered.
//!
//! A case stands down only for what the host lacks: the program is not there, or the runtime is
//! refused its namespace by the sandbox this process runs in. Where [`REQUIRE_VARIABLE`] is set,
//! which a run that has to show the cases ran sets, it fails instead: a host that should have a
//! runtime must not pass without one. Every other answer, a runtime that does not end its call, a
//! failure that is not that refusal, and the refusal in the initial user namespace, fails the case.

use std::ffi::OsStr;
use std::io::Read as _;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Set where a container runtime must be there and usable: a host that lacks one then fails the
/// cases that need it, rather than saying why they did not run.
pub const REQUIRE_VARIABLE: &str = "KR_REQUIRE_CONTAINER_RUNTIME";

/// What a rootless runtime says when the user namespace this process runs in does not let it make
/// a user namespace of its own: the refusal that alone lets a case stand down.
pub const NAMESPACE_REFUSAL: &str = "cannot clone: Operation not permitted";

/// How long the call that makes the runtime's user namespace is given.
pub const UNSHARE_BOUND: Duration = Duration::from_secs(60);

/// What one run of the runtime's namespace step came to.
#[derive(Debug)]
pub enum Ran {
    /// It ended with success.
    Worked,
    /// It ended with a failure, and printed this on its two streams.
    Failed(String),
    /// It did not end within its bound, and was ended.
    NotEnded,
    /// It could not be started.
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

/// The decision on what the namespace step did, in a process whose map is `uid_map` (`None` where it
/// has no map to read, which is a host with no user namespaces and so never the refused case).
///
/// The runtime's refusal stands a case down only where the process is in a user namespace of its
/// own: in the initial one the same words are a broken install.
#[must_use]
pub fn judge(uid_map: Option<&str>, ran: &Ran) -> Verdict {
    match ran {
        Ran::Worked => Verdict::Usable,
        Ran::Failed(said) if said.contains(NAMESPACE_REFUSAL) => {
            if uid_map.is_some_and(|map| !map_is_identity(map)) {
                Verdict::StandDown(format!(
                    "the container runtime cannot make its user namespace inside the one this \
                     process runs in: {NAMESPACE_REFUSAL}"
                ))
            } else {
                Verdict::Broken(format!(
                    "the container runtime refuses its user namespace in the initial one: {said}"
                ))
            }
        }
        Ran::Failed(said) => Verdict::Broken(format!(
            "the container runtime's user namespace step failed, and not in the way a sandbox \
             refuses it: {said}"
        )),
        Ran::NotEnded => Verdict::Broken(format!(
            "the container runtime's user namespace step did not end within {UNSHARE_BOUND:?}"
        )),
        Ran::NotStarted(error) => Verdict::Broken(format!(
            "the container runtime's user namespace step could not be started: {error}"
        )),
    }
}

/// Runs `program unshare true` and says what came of it, ending it if it does not end within
/// `bound`. What it prints is small and is read after it has ended.
#[must_use]
pub fn run_unshare(program: &OsStr, bound: Duration) -> Ran {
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
    let begun = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if begun.elapsed() < bound => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Ran::NotEnded;
            }
            Err(error) => return Ran::NotStarted(error.to_string()),
        }
    };
    if status.success() {
        return Ran::Worked;
    }
    let mut said = String::new();
    if let Some(mut stream) = child.stdout.take() {
        let _ = stream.read_to_string(&mut said);
    }
    if let Some(mut stream) = child.stderr.take() {
        let _ = stream.read_to_string(&mut said);
    }
    Ran::Failed(format!("{status}: {}", said.trim()))
}

/// Why the container runtime `program`, which has answered its `--version`, cannot make its user
/// namespace in the sandbox this process runs in, or nothing where it can.
///
/// # Panics
///
/// Panics where the step fails in a way that is not that refusal, or does not end.
#[must_use]
pub fn namespace_refusal(program: &OsStr) -> Option<String> {
    let map = std::fs::read_to_string("/proc/self/uid_map").ok();
    match judge(map.as_deref(), &run_unshare(program, UNSHARE_BOUND)) {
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
