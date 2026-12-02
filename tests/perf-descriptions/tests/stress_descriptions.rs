//! The description host under managed shell sessions, with its model's files linked and the model
//! never loaded.
//!
//! The daemon runs in this process, with the real description program placed behind a wrapper that
//! pins it to four processors and the model's files linked into its state folder. A reserve no host
//! has free is then raised through the test route, before any session exists, so the host pauses
//! for the memory reserve and nothing is ever loaded. Each managed zsh session has the writer's
//! command line typed into its shell, which is how the shell's own hook reports a command and its
//! directory to the host, so every session holds one queued job; one more session only echoes, has
//! no integration and queues none.
//!
//! While the host is paused a keystroke probe writes to the echoing session, a key at a time with a
//! gap between them, inside a measured window, and the host's own counts are read before and
//! after. The case then ends the host through the person's own `description.configure` call,
//! closes the sessions, and keeps the host tree only when the model's end cannot be confirmed.
//!
//! A separate case starts a daemon with no model files on the machine and shows that the host
//! enters the pause for them once.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use kr_controller::describe::Figures;
use kr_controller::service::Controller;
use kr_describe::profile::catalogue::Catalogue;
use kr_describe::resource::Signal;
use kr_describe::resource::platform::read_conditions;
use kr_ipc::client::LocalClient;
use kr_ipc::paths::Endpoint;
use kr_ipc::testing::started_environment::StartedEnvironment;
use kr_perf::record;
use kr_protocol::describe::{
    DescriptionConfigureParams, DescriptionSetup, DescriptionSetupParams, SessionDescribeParams,
    SessionDescribeResult,
};
use kr_protocol::envelope::ActionTarget;
use kr_protocol::ids::{ActionId, SessionId};
use kr_protocol::local::LocalClientKind;
use kr_protocol::method::Method;
use kr_protocol::scalars::Nullable;
use kr_protocol::session::{SessionCreateResult, ShellMode};
use kr_shell_integration::contract::qualification::ShellKind;
use kr_shell_integration::host::package::PackageSet;
use kr_shell_integration::host::startup::{ENTRY_WRITTEN, EntryRecord, HomeLayout, entry, install};

#[path = "../../perf/tests/stress_harness/mod.rs"]
#[expect(
    dead_code,
    reason = "the harness serves other measurements too, and this one uses part of it"
)]
mod stress_harness;

use stress_harness::{
    Host, KEYSTROKES, Options, Reader, Run, Staged, View, attach_probe, build, built, placing,
    stage, teardown, within, write_keystrokes,
};

/// The file the step keeps its record in.
const RECORD: &str = "kr-perf-stress-descriptions.md";

/// The rate, in bytes a second, the typed command line gives the writer.
const WRITER_RATE: u64 = 1024;

/// Two of the host's debounce periods, which the sessions are left for before they are read again.
const DEBOUNCE_TWICE: Duration = Duration::from_secs(5);

/// How long setup is given: the larger of 60 s and three times the 0.3 s that the placing, the
/// links and the daemon's start took when it was measured.
const SETUP_GUARD: Duration = Duration::from_secs(60);

/// How long the host is given to settle before the reserve is raised.
const SETTLE_GUARD: Duration = Duration::from_secs(30);

/// How long the host is given to take the raised reserve.
const RAISE_GUARD: Duration = Duration::from_secs(30);

/// How long every managed session is given to show a queued job, counted from the end of the last
/// create, so the attaches and the typing are inside it.
const QUEUED_GUARD: Duration = Duration::from_secs(60);

/// A reserve no host has free.
const RAISED_RESERVE: u64 = u64::MAX / 2;

/// The gap between two keystrokes of the probe, which spreads its samples over the window.
const PROBE_GAP: Duration = Duration::from_millis(25);

/// The shortest the pause window runs, and the longest.
const WINDOW_FLOOR: Duration = Duration::from_secs(30);
const WINDOW_CEILING: Duration = Duration::from_secs(120);

/// How long the host and the model are given to end.
const END_GUARD: Duration = Duration::from_secs(60);

/// How long the host tree is given to end, which W6b judges after the drop.
const TREE_END_BOUND: Duration = Duration::from_secs(60);

/// The program that pins the model to its processors.
const TASKSET: &str = "taskset";

/// How long the creates are given for `sessions` sessions and the echoing one.
fn creates_guard(sessions: usize) -> Duration {
    Duration::from_secs(30 + 5 * count(sessions + 1))
}

/// How long the closes are given for `sessions` sessions and the echoing one.
fn closes_guard(sessions: usize) -> Duration {
    Duration::from_secs(30 + 3 * count(sessions + 1))
}

fn count(sessions: usize) -> u64 {
    u64::try_from(sessions).unwrap_or(u64::MAX)
}

fn seconds(duration: Duration) -> String {
    format!("{:.1} s", duration.as_secs_f64())
}

// What the host must have, found before anything is made.

/// What this host gives the case.
struct Needs {
    /// The prefix the managed shell packages are installed under.
    shell_packages: PathBuf,
    /// The first four processors this process may run on, which the model is pinned to.
    cpus: Vec<usize>,
    /// The model's files by name, each as the canonical path of the cached file.
    files: Vec<(String, PathBuf)>,
}

/// Whether the run promises that what `variable` names is here, so that a host without it fails.
fn required(variable: &str) -> bool {
    std::env::var(variable).is_ok_and(|value| value == "1")
}

/// The processors this process may run on, in the order `Cpus_allowed_list` gives them.
fn processors_allowed() -> Result<Vec<usize>, String> {
    let status = std::fs::read_to_string("/proc/self/status")
        .map_err(|error| format!("/proc/self/status: {error}"))?;
    let list = status
        .lines()
        .find_map(|line| line.strip_prefix("Cpus_allowed_list:"))
        .ok_or_else(|| "/proc/self/status has no Cpus_allowed_list".to_owned())?;
    let number = |text: &str| {
        text.trim()
            .parse::<usize>()
            .map_err(|error| format!("Cpus_allowed_list {list:?}: {error}"))
    };
    let mut cpus = Vec::new();
    for part in list.trim().split(',').filter(|part| !part.is_empty()) {
        match part.split_once('-') {
            Some((first, last)) => cpus.extend(number(first)?..=number(last)?),
            None => cpus.push(number(part)?),
        }
    }
    Ok(cpus)
}

/// Where the benchmark keeps the model's files: `KR_DESCRIBE_CACHE`, or this platform's default.
fn cache_directory() -> Option<PathBuf> {
    if let Some(given) = std::env::var_os("KR_DESCRIBE_CACHE").filter(|value| !value.is_empty()) {
        return Some(PathBuf::from(given));
    }
    let home = PathBuf::from(std::env::var_os("HOME")?);
    Some(if cfg!(target_os = "macos") {
        home.join("Library/Caches/kalareach-describe")
    } else {
        home.join(".cache/kalareach-describe")
    })
}

/// The selected profile's files in the cache, each of exactly the size the profile names.
fn model_files(catalogue: &Catalogue) -> Result<Vec<(String, PathBuf)>, String> {
    let cache = cache_directory().ok_or_else(|| "this host has no home directory".to_owned())?;
    let mut files = Vec::new();
    for asset in catalogue.default_profile().assets() {
        let path = cache.join(&asset.file_name);
        let size = std::fs::metadata(&path).map(|about| about.len()).ok();
        if size != Some(asset.bytes) {
            return Err(format!(
                "{} is {} and the profile names {} bytes",
                path.display(),
                size.map_or_else(|| "absent".to_owned(), |size| format!("{size} bytes")),
                asset.bytes
            ));
        }
        let canonical =
            std::fs::canonicalize(&path).map_err(|error| format!("{}: {error}", path.display()))?;
        println!(
            "model file: {} ({} bytes)",
            canonical.display(),
            asset.bytes
        );
        files.push((asset.file_name.clone(), canonical));
    }
    Ok(files)
}

/// The prefix packages are installed under: `KR_SHELL_PACKAGES`, then `KR_SHELL_PREFIX`, then the
/// default for this platform.
fn package_prefix() -> PathBuf {
    for variable in ["KR_SHELL_PACKAGES", "KR_SHELL_PREFIX"] {
        if let Some(value) = std::env::var_os(variable).filter(|value| !value.is_empty()) {
            return PathBuf::from(value);
        }
    }
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    if let Some(cache) = std::env::var_os("XDG_CACHE_HOME").filter(|value| !value.is_empty()) {
        PathBuf::from(cache).join("kalareach/shells")
    } else {
        home.join(".cache/kalareach/shells")
    }
}

/// Finds the managed zsh package: its pointer, its identity record and the binary the record
/// names, and returns the prefix it is installed under.
fn managed_zsh() -> Result<PathBuf, String> {
    let prefix = package_prefix();
    let pointer = prefix.join("zsh").join("current");
    let identity = std::fs::read_to_string(&pointer)
        .map_err(|error| format!("{}: {error}", pointer.display()))?
        .trim()
        .to_owned();
    let record_path = prefix
        .join("zsh")
        .join(&identity)
        .join("kr-shell-identity.json");
    let record: serde_json::Value = std::fs::read(&record_path)
        .map_err(|error| format!("{}: {error}", record_path.display()))
        .and_then(|bytes| {
            serde_json::from_slice(&bytes)
                .map_err(|error| format!("{}: {error}", record_path.display()))
        })?;
    let executable = record["shell"]["executable"]
        .as_str()
        .map(PathBuf::from)
        .ok_or_else(|| format!("{} names no executable", record_path.display()))?;
    if !executable.is_file() {
        return Err(format!("{} is not installed", executable.display()));
    }
    println!(
        "managed zsh package: prefix {} (build {identity})",
        prefix.display()
    );
    Ok(prefix)
}

/// What this host gives the case, or none after a line that says why the case did not run. The
/// model's files and the shell package fail the case instead where the run promises them.
fn needs() -> Option<Needs> {
    let cpus = match processors_allowed() {
        Ok(cpus) if cpus.len() >= 4 => cpus,
        Ok(cpus) => {
            println!(
                "skipped: not run here, {} processors in this test's allowed list, and the inference program is given four",
                cpus.len()
            );
            return None;
        }
        Err(reason) => {
            println!(
                "skipped: not run here, the processors this test may use are unread ({reason})"
            );
            return None;
        }
    };
    let catalogue = Catalogue::builtin().expect("the profiles this build ships");
    let files = match model_files(&catalogue) {
        Ok(files) => files,
        Err(reason) => {
            assert!(
                !required("KR_REQUIRE_DESCRIBE_WEIGHTS"),
                "KR_REQUIRE_DESCRIBE_WEIGHTS=1 and the model's files are not here: {reason}"
            );
            println!("skipped: no model files ({reason})");
            return None;
        }
    };
    let shell_packages = match managed_zsh() {
        Ok(prefix) => prefix,
        Err(reason) => {
            assert!(
                !required("KR_REQUIRE_SHELL_PACKAGES"),
                "KR_REQUIRE_SHELL_PACKAGES=1 and the managed zsh package is not here: {reason}"
            );
            println!("skipped: no managed zsh package ({reason})");
            return None;
        }
    };
    Some(Needs {
        shell_packages,
        cpus: cpus.into_iter().take(4).collect(),
        files,
    })
}

// Guards, and what a count leaves for the case.

/// Where a guard's verdict line stands in the record.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    SetupAndEnd,
    Pause,
}

/// One guard's outcome.
struct Guard {
    id: &'static str,
    section: Section,
    passed: bool,
    /// The assertion's message: it begins with the identifier and names the figure and its bound.
    said: String,
    /// The record's verdict line.
    verdict: String,
}

/// Every guard, in the order the case asserts them.
const GUARD_IDS: [(&str, Section); 9] = [
    ("W1", Section::SetupAndEnd),
    ("W2", Section::SetupAndEnd),
    ("W3a", Section::SetupAndEnd),
    ("W3", Section::SetupAndEnd),
    ("W4", Section::Pause),
    ("G4", Section::Pause),
    ("W6", Section::SetupAndEnd),
    ("W6a", Section::SetupAndEnd),
    ("W6b", Section::SetupAndEnd),
];

/// What a count keeps until the case body drops it, which ends the host tree.
enum Kept {
    Nothing,
    /// The tree with its programs placed, when the daemon never started.
    Staged(Staged),
    /// The host, whose tree goes before its daemon does.
    Host(Host),
}

impl Kept {
    /// Where the host tree stands, when there is one.
    fn root(&self) -> Option<&Path> {
        match self {
            Self::Nothing => None,
            Self::Staged(staged) => Some(staged.temp.root()),
            Self::Host(host) => Some(host.temp.root()),
        }
    }
}

/// The record's lines of a count, before the guards' verdict lines.
#[derive(Default)]
struct Measured {
    setup_and_end: Vec<String>,
    pause: Vec<String>,
}

/// What a count leaves for the case body, which writes the record, asserts, and then drops it.
struct CountRun {
    figures: Measured,
    guards: Vec<Guard>,
    tree: Kept,
    /// Whether the host tree was held because the model's end could not be confirmed.
    held: bool,
}

impl CountRun {
    fn new() -> Self {
        Self {
            figures: Measured::default(),
            guards: GUARD_IDS
                .iter()
                .map(|&(id, section)| Guard {
                    id,
                    section,
                    passed: false,
                    said: format!("{id}: this guard was never reached"),
                    verdict: format!("  verdict {id} not reached ... not valid: {id}"),
                })
                .collect(),
            tree: Kept::Nothing,
            held: false,
        }
    }

    /// Records a guard's outcome. `figure` says what was measured against what bound; an `Err`
    /// carries what follows `not valid: ` in the verdict line.
    fn judge(&mut self, id: &str, words: &str, figure: &str, outcome: Result<(), String>) {
        let guard = self
            .guards
            .iter_mut()
            .find(|guard| guard.id == id)
            .unwrap_or_else(|| unreachable!("every guard is listed"));
        match outcome {
            Ok(()) => {
                guard.passed = true;
                guard.said = format!("{id}: {figure}");
                guard.verdict = format!("  verdict {id} {words}: {figure} ... met");
            }
            Err(tail) => {
                guard.passed = false;
                guard.said = format!("{id}: {figure}; not valid: {tail}");
                guard.verdict = format!("  verdict {id} {words}: {figure} ... not valid: {tail}");
            }
        }
    }

    /// Records a guard whose phase did not run because an earlier one failed.
    fn skip(&mut self, id: &str, because: &str) {
        self.judge(
            id,
            "not run",
            &format!("not run because {because}"),
            Err(format!("{id}: not run because {because}")),
        );
    }

    fn passed(&self, id: &str) -> bool {
        self.guards
            .iter()
            .find(|guard| guard.id == id)
            .is_some_and(|guard| guard.passed)
    }

    fn said(&self, id: &str) -> &str {
        self.guards
            .iter()
            .find(|guard| guard.id == id)
            .map_or("unknown guard", |guard| guard.said.as_str())
    }
}

// Reading the host.

/// One reading of the host that the poller kept.
struct Reading {
    at: Instant,
    reason: Option<&'static str>,
    in_flight: u64,
}

/// What the poller has seen of the host.
#[derive(Default)]
struct Seen {
    readings: Vec<Reading>,
    /// Each description process the host showed, by its identifier and the start identity read
    /// when it first showed.
    models: Vec<(u32, Option<u64>)>,
}

/// Reads the host's figures every 100 ms from before the settle to the end, keeps the last reading
/// in a watch value, and keeps every reading's reason in force and jobs in flight. It never reads a
/// session's description, which takes the store lock the host's publications take.
struct Poller {
    latest: tokio::sync::watch::Receiver<Option<Figures>>,
    seen: Arc<Mutex<Seen>>,
    task: tokio::task::JoinHandle<()>,
}

impl Poller {
    fn start(controller: Arc<Controller>) -> Self {
        let (sender, latest) = tokio::sync::watch::channel(None);
        let seen = Arc::new(Mutex::new(Seen::default()));
        let kept = Arc::clone(&seen);
        let task = tokio::spawn(async move {
            let mut every = tokio::time::interval(Duration::from_millis(100));
            every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                every.tick().await;
                let Some(figures) = controller.descriptions().figures() else {
                    continue;
                };
                {
                    let mut seen = kept.lock().unwrap_or_else(PoisonError::into_inner);
                    seen.readings.push(Reading {
                        at: Instant::now(),
                        reason: figures.reason_in_force.map(|reason| reason.as_str()),
                        in_flight: figures.in_flight,
                    });
                    if let Some(pid) = figures.pid
                        && seen.models.last().map(|model| model.0) != Some(pid)
                    {
                        seen.models.push((pid, recorded_identity(pid)));
                    }
                }
                if sender.send(Some(figures)).is_err() {
                    break;
                }
            }
        });
        Self { latest, seen, task }
    }

    /// The last reading.
    fn latest(&self) -> Option<Figures> {
        *self.latest.borrow()
    }

    /// The reason in force and the jobs in flight at each reading taken from `from` to `to`.
    fn between(&self, from: Instant, to: Instant) -> Vec<(Option<&'static str>, u64)> {
        let seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        seen.readings
            .iter()
            .filter(|reading| reading.at >= from && reading.at <= to)
            .map(|reading| (reading.reason, reading.in_flight))
            .collect()
    }

    /// Every description process the host has shown.
    fn models(&self) -> Vec<(u32, Option<u64>)> {
        self.seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .models
            .clone()
    }
}

impl Drop for Poller {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The start time in a process's stat line, field 22, which with its identifier names the process.
fn start_time(stat: &str) -> Option<u64> {
    // The program's name is in brackets and may hold spaces and brackets, so the fields count
    // from the last closing bracket: the third field is the first after it.
    let after = &stat[stat.rfind(')')? + 1..];
    after.split_whitespace().nth(19)?.parse().ok()
}

/// What reading a process's stat line found: no process, its start time, or a read that says
/// nothing about the process, with the cause.
fn identity_from(read: std::io::Result<String>) -> Identity {
    // The error a read gives when the process ends during it.
    const NO_SUCH_PROCESS: i32 = 3;
    match read {
        Ok(stat) => start_time(&stat).map_or_else(
            || Identity::Unreadable("its stat line holds no start time".to_owned()),
            Identity::Started,
        ),
        Err(error)
            if error.kind() == std::io::ErrorKind::NotFound
                || error.raw_os_error() == Some(NO_SUCH_PROCESS) =>
        {
            Identity::Absent
        }
        Err(error) => Identity::Unreadable(format!("reading its stat line: {error}")),
    }
}

/// Reads a process's start identity. A process that is not there reads as absent; any other
/// failure to read says nothing about the process.
fn identity_of(pid: u32) -> Identity {
    identity_from(std::fs::read_to_string(format!("/proc/{pid}/stat")))
}

/// The start time to record for a process that has just shown, when it can be read.
fn recorded_identity(pid: u32) -> Option<u64> {
    match identity_of(pid) {
        Identity::Started(time) => Some(time),
        Identity::Absent | Identity::Unreadable(_) => None,
    }
}

/// Whether the process a reading named is gone, which only an identifier that is no longer there,
/// or a start time other than the recorded one, shows.
fn process_gone(pid: u32, start: Option<u64>) -> bool {
    exit_of(start, &identity_of(pid)) == Exit::Gone
}

/// What reading a process's start identity found.
#[derive(Debug, PartialEq, Eq)]
enum Identity {
    /// No process has the identifier.
    Absent,
    /// The process started at this time.
    Started(u64),
    /// The process may be there, but its start time could not be read, for this reason.
    Unreadable(String),
}

/// What the exit of a process, whose start identity was recorded when it first showed, comes to.
#[derive(Debug, PartialEq, Eq)]
enum Exit {
    /// The identifier is gone, or names a process that started at another time.
    Gone,
    /// The identifier names the process that was recorded.
    Present,
    /// What was read does not show whether the recorded process is there, for this reason.
    Unconfirmed(String),
}

/// Judges the exit of a recorded process from what reading its identifier found now.
fn exit_of(recorded: Option<u64>, now: &Identity) -> Exit {
    match (recorded, now) {
        (_, Identity::Absent) => Exit::Gone,
        (Some(was), Identity::Started(now)) if was != *now => Exit::Gone,
        (Some(_), Identity::Started(_)) => Exit::Present,
        (None, Identity::Started(_)) => {
            Exit::Unconfirmed("no start identity was recorded for it".to_owned())
        }
        (_, Identity::Unreadable(why)) => {
            Exit::Unconfirmed(format!("its start identity could not be read: {why}"))
        }
    }
}

/// Whether a phase passes: it found what it needed, and it took no longer than its bound. The
/// calls inside a phase have bounds of their own, so the phase's own time is judged here.
fn judged(found: Result<(), String>, took: Duration, bound: Duration) -> Result<(), String> {
    found?;
    if took > bound {
        Err(format!(
            "{} against its bound of {}",
            seconds(took),
            seconds(bound)
        ))
    } else {
        Ok(())
    }
}

/// W1's outcome: setup finished, and in time.
fn setup_outcome(outcome: Result<(), String>, took: Duration) -> Result<(), String> {
    outcome
        .and_then(|()| judged(Ok(()), took, SETUP_GUARD).map_err(|why| format!("setup took {why}")))
        .map_err(|why| format!("W1: {why}"))
}

/// W3a's outcome: the sessions were created, and in time.
fn creates_outcome(
    created: Result<(), String>,
    took: Duration,
    sessions: usize,
) -> Result<(), String> {
    created.map_err(|why| format!("W3a: {why}")).and_then(|()| {
        judged(Ok(()), took, creates_guard(sessions))
            .map_err(|why| format!("W3a: the creates took {why}"))
    })
}

/// W2's outcome: the host settled and took the raised reserve, each within its own guard.
fn settle_outcome(
    settled: Result<(), String>,
    settled_in: Duration,
    taken: bool,
    raised_in: Duration,
) -> Result<(), String> {
    settled
        .and_then(|()| {
            judged(Ok(()), settled_in, SETTLE_GUARD)
                .map_err(|why| format!("W2: the settle took {why}"))
        })
        .and_then(|()| {
            if taken {
                judged(Ok(()), raised_in, RAISE_GUARD)
                    .map_err(|why| format!("W2: the raise took {why}"))
            } else {
                Err(format!(
                    "W2: the host did not take the raised reserve within {}",
                    seconds(RAISE_GUARD)
                ))
            }
        })
}

/// W3's outcome: the probe attached, every managed session held its queued job and nothing moved,
/// all within the guard counted from the end of the last create.
fn queued_outcome(
    probe: Result<(), String>,
    held: bool,
    queued_in: Duration,
) -> Result<(), String> {
    match (probe, held) {
        (Ok(()), true) => Ok(()),
        (Ok(()), false) => Err("W3".to_owned()),
        (Err(why), _) => Err(format!("W3: the keystroke probe: {why}")),
    }
    .and_then(|()| {
        judged(Ok(()), queued_in, QUEUED_GUARD)
            .map_err(|why| format!("W3: the queued jobs took {why}"))
    })
}

/// W4's outcome: the probe wrote every keystroke, the reserve's pause held at every poll, and the
/// window closed within its ceiling.
fn window_outcome(
    written: &Result<usize, String>,
    polls: usize,
    reserve_polls: usize,
    measured: Duration,
) -> Result<(), String> {
    match written {
        Err(why) => Err(format!("W4: {why}")),
        Ok(samples) if *samples != KEYSTROKES => Err(format!("W4: {samples} samples")),
        Ok(_) if polls == 0 || reserve_polls != polls => {
            Err("W4: the reserve's pause did not hold at every poll".to_owned())
        }
        Ok(_) => Ok(()),
    }
    .and_then(|()| {
        judged(Ok(()), measured, WINDOW_CEILING)
            .map_err(|why| format!("W4: the window measured {why}"))
    })
}

/// W6's outcome when the model is gone: the end took no longer than its guard.
fn end_outcome(took: Duration) -> Result<(), String> {
    judged(Ok(()), took, END_GUARD).map_err(|why| format!("W6: the end took {why}"))
}

/// W6a's outcome: every close was made, and within the closes' guard.
fn closes_outcome(
    closed: Result<(), String>,
    took: Duration,
    guard: Duration,
) -> Result<(), String> {
    closed
        .map_err(|why| format!("W6a: closes: {why}"))
        .and_then(|()| judged(Ok(()), took, guard).map_err(|why| format!("W6a: closes took {why}")))
}

/// What came of ending the host tree.
enum TreeEnd {
    /// The count kept no tree: setup stopped before one stood.
    NotKept,
    /// The tree is held for a person to look at, so it was not ended here.
    Held,
    /// The drop panicked, and said this.
    Panicked(String),
    /// The drop took this long.
    Dropped(Duration),
}

/// W6b's verdict words, figure and outcome. A tree that was not ended here is "not run": nothing
/// was measured.
fn tree_verdict(end: &TreeEnd) -> (&'static str, String, Result<(), String>) {
    let not_run = |why: &str| {
        (
            "not run",
            format!("not run because {why}"),
            Err(format!("W6b: not run because {why}")),
        )
    };
    match end {
        TreeEnd::NotKept => not_run("no host tree was kept"),
        TreeEnd::Held => not_run("the host tree is held"),
        TreeEnd::Panicked(text) => (
            "tree end",
            format!("the host tree's end panicked: {text}"),
            Err(format!("W6b: the end panicked: {text}")),
        ),
        TreeEnd::Dropped(took) => (
            "tree end",
            format!(
                "the host tree ended in {} of {}",
                seconds(*took),
                seconds(TREE_END_BOUND)
            ),
            judged(Ok(()), *took, TREE_END_BOUND).map_err(|why| format!("W6b: the end took {why}")),
        ),
    }
}

/// What dropping a kept value came to.
struct Dropped {
    took: Duration,
    /// What a panic in the drop said.
    panic: Option<String>,
}

/// The words of a panic's payload.
fn panic_text(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| {
            payload
                .downcast_ref::<&str>()
                .map(|text| (*text).to_owned())
        })
        .unwrap_or_else(|| "a panic with no words".to_owned())
}

/// Drops `kept`, which may panic (a tree that is held does, by design, when it goes), and keeps
/// the panic's words so that the record and the verdicts are still written.
fn dropped<T>(kept: T) -> Dropped {
    let began = Instant::now();
    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || drop(kept)))
        .err()
        .map(|payload| panic_text(payload.as_ref()));
    Dropped {
        took: began.elapsed(),
        panic,
    }
}

/// Runs one call of a phase with the time left in the phase's guard, which the call's own bound
/// may exceed.
async fn left_in<T>(
    began: Instant,
    guard: Duration,
    what: &str,
    call: impl std::future::Future<Output = Result<T, String>>,
) -> Result<T, String> {
    tokio::time::timeout(guard.saturating_sub(began.elapsed()), call)
        .await
        .unwrap_or_else(|_| Err(format!("{what} met the guard of {}", seconds(guard))))
}

fn figures_of(controller: &Controller) -> Result<Figures, String> {
    controller
        .descriptions()
        .figures()
        .ok_or_else(|| "the daemon runs no description host".to_owned())
}

async fn connect(host: &Host) -> Result<LocalClient, String> {
    let endpoint = host.daemon()?;
    within("the connection to the daemon", async {
        LocalClient::connect(&endpoint, LocalClientKind::Cli, build())
            .await
            .map_err(|error| format!("connect to the daemon: {error}"))
    })
    .await
}

/// Reads one session's title and description at the daemon's local socket.
async fn describe(
    client: &mut LocalClient,
    session_id: SessionId,
) -> Result<SessionDescribeResult, String> {
    within("a session describe", async {
        client
            .request(
                Method::SessionDescribe,
                &SessionDescribeParams { session_id },
            )
            .await
            .map_err(|error| format!("the describe call: {error}"))?
            .map_err(|error| format!("the describe was refused: {error}"))?
            .to_typed()
            .map_err(|error| format!("the describe result: {error}"))
    })
    .await
}

/// Calls `description.configure` as a person does, and returns what setup then shows.
async fn configure(
    host: &Host,
    enabled: Option<bool>,
    on_battery: Option<bool>,
) -> Result<DescriptionSetup, String> {
    let mut client = connect(host).await?;
    within("description.configure", async {
        client
            .mutate(
                Method::DescriptionConfigure,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.temp.environment_id()),
                &DescriptionConfigureParams {
                    enabled: Nullable(enabled),
                    on_battery: Nullable(on_battery),
                },
            )
            .await
            .map_err(|error| format!("the configure call: {error}"))?
            .map_err(|error| format!("the daemon refused: {error}"))?
            .to_typed()
            .map_err(|error| format!("the configure result: {error}"))
    })
    .await
}

/// Reads what `description.setup` shows.
async fn setup_shown(client: &mut LocalClient) -> Result<DescriptionSetup, String> {
    within("description.setup", async {
        client
            .request(Method::DescriptionSetup, &DescriptionSetupParams {})
            .await
            .map_err(|error| format!("the setup call: {error}"))?
            .map_err(|error| format!("the setup was refused: {error}"))?
            .to_typed()
            .map_err(|error| format!("the setup result: {error}"))
    })
    .await
}

// Setup.

/// A path as a shell reads it: in single quotes, each single quote in the path closed, escaped and
/// opened again.
fn quoted(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', "'\\''"))
}

/// The command line that starts the writer, as a person types it into a shell.
fn writer_command(writer: &Path) -> String {
    format!("{} {WRITER_RATE}\n", quoted(writer))
}

/// Records the install of zsh's startup entry for the sessions' home, as `kr shell install` leaves
/// it: the entry in the home's `.zshrc`, which sources the package's own startup file, and that
/// file in the installation's record. A managed create is refused without it, because a shell that
/// never read the entry would never open its bridge to the session.
fn install_the_startup_entry(tree: &teardown::Tree, shell_packages: &Path) -> Result<(), String> {
    let refused = |what: &'static str| {
        move |error: &dyn std::fmt::Debug| format!("the shell's startup entry: {what}: {error:?}")
    };
    let packages = PackageSet::discover_release(shell_packages)
        .map_err(|error| refused("the installed packages")(&error))?;
    let package = packages
        .select(Some("zsh"))
        .map_err(|error| refused("the zsh package")(&error))?;
    let layout = HomeLayout {
        home: StartedEnvironment::within(tree.root()).home().to_path_buf(),
        zdotdir: None,
        xdg_config_home: None,
        powershell: None,
    };
    let targets = layout.targets(ShellKind::Zsh);
    let files: Vec<PathBuf> = targets.iter().map(|target| target.path.clone()).collect();
    let record = EntryRecord::in_state_directory(tree.environment().state_root());
    let root = tree.root();
    let writers =
        kr_ipc::install::hold_writers(&kr_ipc::install::Writing::in_roots(root, root), &mut || {})
            .map_err(|error| refused("the writers")(&error))?;
    let permit = writers
        .permit(&ENTRY_WRITTEN)
        .map_err(|error| refused("the permit")(&error))?;
    let held = record
        .hold(&permit)
        .map_err(|error| refused("the record")(&error))?;
    held.add(ShellKind::Zsh, &files)
        .map_err(|error| refused("the files")(&error))?;
    for target in &targets {
        let body = entry(target, &package.startup_entry(), false)
            .map_err(|error| refused("the entry's text")(&error))?;
        install(&target.path, &body, &target.placement, &record)
            .map_err(|error| refused("the entry")(&error))?;
    }
    Ok(())
}

/// Fails when this host has less free memory than the model and the reserve need: 4,096 MiB and
/// the larger of 1,024 MiB and a fifth of the memory.
fn free_memory_check() -> Result<(), String> {
    const MIB: u64 = 1024 * 1024;
    let conditions = read_conditions();
    let (Signal::Qualified(physical), Signal::Qualified(available)) = (
        conditions.physical_memory_bytes,
        conditions.available_memory_bytes,
    ) else {
        return Err("free memory could not be read".to_owned());
    };
    let need = 4096 * MIB + (physical / 5).max(1024 * MIB);
    if available < need {
        return Err(format!(
            "free memory {} MiB below the need {} MiB",
            available / MIB,
            need / MIB
        ));
    }
    Ok(())
}

/// Finds `taskset` in the two places a system keeps it, by absolute path.
fn taskset_path() -> Result<PathBuf, String> {
    ["/usr/bin", "/bin"]
        .iter()
        .map(|directory| Path::new(directory).join(TASKSET))
        .find(|path| path.is_file())
        .ok_or_else(|| "taskset not found in /usr/bin or /bin".to_owned())
}

/// Adds the time one setup step took, and starts the next one's clock.
fn took(lines: &mut Vec<String>, step: &str, since: &mut Instant) {
    lines.push(format!("  setup step {step}: {}", seconds(since.elapsed())));
    *since = Instant::now();
}

/// Places and starts, before the daemon starts, everything the model's process needs: the real
/// program, the wrapper that pins it, and the links to the model's files.
async fn prepare(staged: &Staged, needs: &Needs, lines: &mut Vec<String>) -> Result<(), String> {
    let mut since = Instant::now();
    let root = staged.temp.root().to_path_buf();
    let source = built("kr-describe-inference").map_err(|failure| failure.to_string())?;
    let real = root.join("kr-describe-inference-real");
    placing({
        let real = real.clone();
        move || kr_ipc::testing::place_and_start_once(&source, &real, &["--version"])
    })
    .await
    .map_err(|failure| failure.to_string())?;
    took(
        lines,
        "the real inference program placed and started with --version",
        &mut since,
    );

    // The daemon starts the program with an empty environment, so the wrapper names its
    // interpreter and `taskset` by absolute path: a start that inherits this test's search path
    // would not show that the daemon's start finds them.
    let taskset = taskset_path()?;
    let cpus = needs
        .cpus
        .iter()
        .map(usize::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let text = format!(
        "#!/bin/sh\nexec {} -c {cpus} {} \"$@\"\n",
        quoted(&taskset),
        quoted(&real)
    );
    lines.push(format!("  wrapper text: {text:?}"));
    // The daemon looks for the program beside its worker.
    let wrapper = staged.worker.with_file_name("kr-describe-inference");
    let text_file = root.join("kr-describe-inference.text");
    std::fs::write(&text_file, text).map_err(|error| format!("writing the wrapper: {error}"))?;
    placing({
        let (text_file, wrapper) = (text_file.clone(), wrapper.clone());
        move || kr_ipc::testing::place_and_start_once(&text_file, &wrapper, &["--version"])
    })
    .await
    .map_err(|failure| failure.to_string())?;
    std::fs::remove_file(&text_file)
        .map_err(|error| format!("removing the wrapper's text: {error}"))?;
    took(
        lines,
        "the wrapper placed and started with --version",
        &mut since,
    );

    let catalogue = Catalogue::builtin().map_err(|error| format!("the profiles: {error}"))?;
    let files: Vec<(&str, &Path)> = needs
        .files
        .iter()
        .map(|(name, path)| (name.as_str(), path.as_path()))
        .collect();
    let state_dir = staged.temp.environment().state_dir().to_path_buf();
    kr_controller::describe::hooks::link_assets(&state_dir, &catalogue, &files)
        .map_err(|error| format!("link_assets: {error}"))?;
    took(lines, "the model's files linked", &mut since);
    Ok(())
}

/// Starts the daemon and gives it the environment its sessions' shells run in.
async fn start_daemon(staged: Staged, lines: &mut Vec<String>) -> Result<Host, String> {
    let since = Instant::now();
    let host = staged
        .start()
        .await
        .map_err(|failure| failure.to_string())?;
    host.controller
        .set_host_environment(StartedEnvironment::within(host.temp.root()).host_variables());
    lines.push(format!(
        "  setup step the daemon started: {}",
        seconds(since.elapsed())
    ));
    Ok(host)
}

/// Setup: the free-memory check, the staged tree, the programs, the wrapper, the links and the
/// daemon. The tree is left in `tree` as far as it got, so that it outlives a failure.
async fn set_up(needs: &Needs, tree: &mut Kept, lines: &mut Vec<String>) -> Result<(), String> {
    free_memory_check()?;
    let writer = built("kr-perf-writer").map_err(|failure| failure.to_string())?;
    let staged = stage(Options {
        writer: &writer,
        shell_packages: Some(&needs.shell_packages),
    })
    .await
    .map_err(|failure| failure.to_string())?;
    let prepared = prepare(&staged, needs, lines).await;
    *tree = Kept::Staged(staged);
    prepared?;
    let Kept::Staged(staged) = std::mem::replace(tree, Kept::Nothing) else {
        unreachable!("the tree was just staged");
    };
    let host = start_daemon(staged, lines).await?;
    *tree = Kept::Host(host);
    if let Kept::Host(host) = tree {
        install_the_startup_entry(&host.temp, &needs.shell_packages)?;
    }
    Ok(())
}

// The count.

/// The sessions a count made.
struct Sessions {
    managed: Vec<SessionCreateResult>,
    echoing: SessionCreateResult,
}

/// Waits until the host has taken a conditions reading and shows no pause: no reason in force for
/// two seconds running (the host pauses as unread until its first reading, and shows none for a
/// moment before its first turn), the model's files held and setup offered. Then takes the first
/// reading, raises the reserve and waits for the host to take it. Returns the first reading and
/// what the record says of both.
async fn settle_and_raise(
    host: &Host,
    poller: &Poller,
    lines: &mut Vec<String>,
) -> (Option<Figures>, String, Result<(), String>) {
    lines.push(format!(
        "  conditions as the daemon reads them: {:?}",
        read_conditions()
    ));
    let began = Instant::now();
    let settled = async {
        // A path a person takes: a host that reads its power as unqualified would pause as
        // `battery`, which hides the pause under test.
        left_in(
            began,
            SETTLE_GUARD,
            "the battery setting",
            configure(host, None, Some(true)),
        )
        .await?;
        let mut client = left_in(began, SETTLE_GUARD, "the connection", connect(host)).await?;
        let mut quiet_since: Option<Instant> = None;
        loop {
            let figures = poller.latest();
            let offered = left_in(
                began,
                SETTLE_GUARD,
                "the setup reading",
                setup_shown(&mut client),
            )
            .await?
            .offered;
            let calm = figures.is_some_and(|figures| {
                figures.reason_in_force.is_none() && figures.assets_held && offered
            });
            match (calm, quiet_since) {
                (true, Some(since)) if since.elapsed() >= Duration::from_secs(2) => return Ok(()),
                (true, None) => quiet_since = Some(Instant::now()),
                (false, _) => quiet_since = None,
                (true, Some(_)) => {}
            }
            if began.elapsed() >= SETTLE_GUARD {
                return Err(format!(
                    "W2: no settled host within {}: reason in force {}, assets held {}, setup offered {offered}",
                    seconds(SETTLE_GUARD),
                    figures.map_or("no reading", |figures| figures
                        .reason_in_force
                        .map_or("none", |reason| reason.as_str())),
                    figures.map_or("no reading".to_owned(), |figures| figures
                        .assets_held
                        .to_string()),
                ));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }
    .await;
    let settled_in = began.elapsed();
    let first = figures_of(&host.controller).ok();
    let raising = Instant::now();
    host.controller
        .set_description_reserve(Some(RAISED_RESERVE));
    let taken = host
        .controller
        .descriptions()
        .until_host_has_taken_what_was_posted_within(RAISE_GUARD)
        .await;
    let raised_in = raising.elapsed();
    let figure = format!(
        "settled after {} of {}, reserve raised and taken after {} of {}",
        seconds(settled_in),
        seconds(SETTLE_GUARD),
        seconds(raised_in),
        seconds(RAISE_GUARD)
    );
    let outcome = settle_outcome(settled, settled_in, taken, raised_in);
    (first, figure, outcome)
}

/// Creates the managed sessions and the echoing one, each with the time left in the guard.
async fn create_sessions(host: &Host, run: &mut Run, sessions: usize) -> Result<Sessions, String> {
    let guard = creates_guard(sessions);
    let began = Instant::now();
    let left = || guard.saturating_sub(began.elapsed());
    let mut managed = Vec::with_capacity(sessions);
    for _ in 0..sessions {
        let created = tokio::time::timeout(left(), run.create(host, ShellMode::Managed, "zsh"))
            .await
            .map_err(|_| format!("a managed create met the guard of {}", seconds(guard)))??;
        managed.push(created);
    }
    let echo_root = host.echo_root.display().to_string();
    let echoing = tokio::time::timeout(
        left(),
        run.create(host, ShellMode::NativeCompat, &echo_root),
    )
    .await
    .map_err(|_| format!("the echoing create met the guard of {}", seconds(guard)))??;
    Ok(Sessions { managed, echoing })
}

/// One session as `session.describe` shows it.
fn standing(kind: &str, session_id: SessionId, shown: &SessionDescribeResult) -> String {
    format!(
        "  {kind} session {session_id}: queued_age_ms {:?}, title {:?} ({:?}), provenance {:?}",
        shown.queued_age_ms.0.map(|age| age.get()),
        shown.title,
        shown.source,
        shown.provenance.0,
    )
}

/// Attaches a view to every session and types the writer into each managed shell, then reads every
/// session until each managed one shows a queued job and the host tracks every session, counted
/// from `created_at`. Waits two debounce periods and reads again.
///
/// Returns the views' readers, which hold the sessions' connections open and read what they are
/// sent, the figure W3 is judged by, and whether every managed session held a queued job, the
/// echoing one none, and nothing moved.
async fn queue_the_jobs(
    host: &Host,
    poller: &Poller,
    sessions: &Sessions,
    created_at: Instant,
    lines: &mut Vec<String>,
) -> Result<(Vec<Reader>, String, bool, Duration), String> {
    let mut readers = Vec::new();
    let command = writer_command(&host.writer);
    for created in &sessions.managed {
        let mut view = left_in(
            created_at,
            QUEUED_GUARD,
            "a view's attach",
            View::attach(host, created, true),
        )
        .await?;
        left_in(
            created_at,
            QUEUED_GUARD,
            "the typing",
            view.type_in(command.as_bytes()),
        )
        .await?;
        readers.push(Reader::spawn(view));
    }
    readers.push(Reader::spawn(
        left_in(
            created_at,
            QUEUED_GUARD,
            "the echoing view's attach",
            View::attach(host, &sessions.echoing, false),
        )
        .await?,
    ));
    lines.push(format!("  writer command line as typed: {command:?}"));

    let managed: Vec<SessionId> = sessions
        .managed
        .iter()
        .map(|created| created.session.session_id)
        .collect();
    let echoing = sessions.echoing.session.session_id;
    let expected = managed.len() + 1;
    let mut client = left_in(created_at, QUEUED_GUARD, "the connection", connect(host)).await?;
    // Counted from the end of the last create, not from the end of the typing: the attaches and
    // the typing are inside the guard, and a call that ends after the guard is not a success.
    let (queued, tracked) = loop {
        let mut queued = 0;
        for &session_id in &managed {
            let shown = left_in(
                created_at,
                QUEUED_GUARD,
                "a session describe",
                describe(&mut client, session_id),
            )
            .await?;
            if shown.queued_age_ms.0.is_some() {
                queued += 1;
            }
        }
        let tracked = poller.latest().map_or(0, |figures| figures.sessions);
        if (queued == managed.len() && tracked == expected) || created_at.elapsed() >= QUEUED_GUARD
        {
            break (queued, tracked);
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    };
    let queued_in = created_at.elapsed();
    let replaced_first = figures_of(&host.controller)?.jobs.replaced;
    tokio::time::sleep(DEBOUNCE_TWICE).await;
    let mut still_queued = 0;
    for (index, &session_id) in managed.iter().enumerate() {
        let shown = describe(&mut client, session_id).await?;
        if shown.queued_age_ms.0.is_some() {
            still_queued += 1;
        }
        // No assertion says that a title names the writer: every managed session's title is its
        // working directory's name, so what shows the writer is the queue.
        lines.push(standing(&format!("managed {index}"), session_id, &shown));
    }
    let echo_shown = describe(&mut client, echoing).await?;
    lines.push(standing("echoing", echoing, &echo_shown));
    let echo_queued = echo_shown.queued_age_ms.0.is_some();
    let replaced_last = figures_of(&host.controller)?.jobs.replaced;
    let figure = format!(
        "{queued} of {} sessions hold a queued job after {} of {}, {still_queued} after {} more, the echoing session holds {}, the host tracks {tracked} of {expected} sessions, jobs.replaced {replaced_first} then {replaced_last}",
        managed.len(),
        seconds(queued_in),
        seconds(QUEUED_GUARD),
        seconds(DEBOUNCE_TWICE),
        if echo_queued { "one" } else { "none" },
    );
    let held = queued == managed.len()
        && still_queued == managed.len()
        && tracked == expected
        && !echo_queued
        && replaced_first == replaced_last;
    Ok((readers, figure, held, queued_in))
}

/// Attaches the keystroke probe to the echoing session and waits for its ready mark and its quiet,
/// outside every window.
async fn attach_the_probe(host: &Host, echoing: &SessionCreateResult) -> Result<View, String> {
    let endpoint = Endpoint::from_path(
        echoing
            .endpoint
            .as_ref()
            .ok_or_else(|| "the echoing session has an endpoint".to_owned())?,
    )
    .map_err(|error| format!("the echoing session's endpoint: {error}"))?;
    let session_id = echoing.session.session_id;
    attach_probe(endpoint, host.target(session_id), session_id).await
}

/// What the pause window measured.
struct Window {
    measured: Duration,
    /// How long the probe's writes took.
    writes_took: Duration,
    /// The reason in force and the jobs in flight at each poll inside the window.
    polls: Vec<(Option<&'static str>, u64)>,
    conditions: Vec<String>,
    /// The last reading of the window.
    last: Option<Figures>,
    /// How many keystroke samples the probe took, or why it stopped.
    written: Result<usize, String>,
}

/// The keystroke probe's writes with the host paused: the window opens, the probe writes
/// [`KEYSTROKES`] keystrokes a [`PROBE_GAP`] apart, and the window closes when the probe has
/// finished and the floor has passed, and in any case at the ceiling.
async fn pause_window(host: &Host, probe: &mut View, poller: &Poller) -> Window {
    let window = record::Window::open();
    let opened = Instant::now();
    let written = match tokio::time::timeout(
        WINDOW_CEILING,
        write_keystrokes(probe, Some(PROBE_GAP)),
    )
    .await
    {
        Ok(Ok(samples)) => Ok(samples.len()),
        Ok(Err(why)) => Err(why),
        Err(_) => Err(format!(
            "the probe did not finish within {}",
            seconds(WINDOW_CEILING)
        )),
    };
    let writes_took = opened.elapsed();
    tokio::time::sleep(WINDOW_FLOOR.saturating_sub(opened.elapsed())).await;
    let last = figures_of(&host.controller).ok();
    let closed = Instant::now();
    let conditions = window.close().lines();
    Window {
        measured: closed.duration_since(opened),
        writes_took,
        polls: poller.between(opened, closed),
        conditions,
        last,
        written,
    }
}

/// The eight counts, by name, at one reading.
fn counts(figures: &Figures) -> [(&'static str, u64); 8] {
    [
        ("memory_reserve", figures.memory_reserve),
        ("memory_pressure", figures.memory_pressure),
        ("thermal", figures.thermal),
        ("battery", figures.battery),
        ("signal_unqualified", figures.signal_unqualified),
        ("disabled", figures.disabled),
        ("not_downloaded", figures.not_downloaded),
        ("inference_failed", figures.inference_failed),
    ]
}

/// The outcome fields of the jobs the host counted, which a paused host leaves where they were.
/// The replacements are left out: a session's queued job is replaced while its facts settle.
fn outcomes(figures: &Figures) -> [(&'static str, u64); 7] {
    let jobs = &figures.jobs;
    [
        ("published", jobs.published),
        ("refused", jobs.refused),
        ("failed", jobs.failed),
        ("cancelled", jobs.cancelled),
        ("requeued", jobs.requeued),
        ("deadline_exceeded", jobs.deadline_exceeded),
        ("dropped_answers", jobs.dropped_answers),
    ]
}

fn rose(before: u64, after: u64) -> i128 {
    i128::from(after) - i128::from(before)
}

/// What the pause probe finds between the first reading and the last: the reserve's pause counted
/// once, no other count moved, and while paused nothing started, loaded, mapped or ran. Pushes
/// every figure it reads to `lines`, and returns what is wrong.
fn pause_findings(
    first: &Figures,
    last: &Figures,
    window: &Window,
    holding_description: usize,
    lines: &mut Vec<String>,
) -> Result<(), String> {
    let mut wrong = Vec::new();
    for ((name, before), (_, after)) in counts(first).into_iter().zip(counts(last)) {
        let expected = i128::from(name == "memory_reserve");
        let rise = rose(before, after);
        lines.push(format!(
            "  count {name}: {before} at T0, {after} at T1, {rise:+}"
        ));
        if rise != expected {
            wrong.push(format!("{name} {rise:+} not {expected:+}"));
        }
    }
    for ((name, before), (_, after)) in outcomes(first).into_iter().zip(outcomes(last)) {
        let rise = rose(before, after);
        lines.push(format!(
            "  jobs.{name}: {before} at T0, {after} at T1, {rise:+}"
        ));
        if rise != 0 {
            wrong.push(format!("jobs.{name} {rise:+} not +0"));
        }
    }
    lines.push(format!(
        "  jobs.replaced: {} at T0, {} at T1 (left out of the comparison)",
        first.jobs.replaced, last.jobs.replaced
    ));
    let ceiling = rose(first.ceiling_ends, last.ceiling_ends);
    lines.push(format!(
        "  ceiling_ends: {} at T0, {} at T1, {ceiling:+}",
        first.ceiling_ends, last.ceiling_ends
    ));
    if ceiling != 0 {
        wrong.push(format!("ceiling_ends {ceiling:+} not +0"));
    }
    lines.push(format!(
        "  while paused at T1: started {}, loading {}, mapped {}, in_flight {}, jobs {:?}",
        last.started, last.loading, last.mapped, last.in_flight, last.jobs
    ));
    if last.started != 0 || last.loading || last.mapped != 0 || last.in_flight != 0 {
        wrong.push(format!(
            "started {}, loading {}, mapped {}, in_flight {} while paused",
            last.started, last.loading, last.mapped, last.in_flight
        ));
    }
    let running = window
        .polls
        .iter()
        .filter(|(_, in_flight)| *in_flight != 0)
        .count();
    if running != 0 {
        wrong.push(format!(
            "{running} polls in the window read a job in flight"
        ));
    }
    if holding_description != 0 {
        wrong.push(format!(
            "{holding_description} sessions show a description while the host is paused"
        ));
    }
    if wrong.is_empty() {
        Ok(())
    } else {
        Err(format!("G4: {}", wrong.join(", ")))
    }
}

/// Reads each managed session's title and description at the window's end, pushes a line for each
/// and returns how many show a description.
async fn read_titles(
    host: &Host,
    sessions: &Sessions,
    lines: &mut Vec<String>,
) -> Result<usize, String> {
    let mut client = connect(host).await?;
    let mut holding = 0;
    for (index, created) in sessions.managed.iter().enumerate() {
        let session_id = created.session.session_id;
        let shown = describe(&mut client, session_id).await?;
        if shown.provenance.0.is_some() {
            holding += 1;
        }
        lines.push(standing(&format!("managed {index}"), session_id, &shown));
    }
    Ok(holding)
}

/// Ends the description host through the person's own call, waits for the model's process to be
/// gone by its identifier and start identity, and keeps the host tree when that cannot be
/// confirmed. Returns the figure W6 is judged by and its outcome.
async fn end_the_model(
    host: &Host,
    poller: &Poller,
    lines: &mut Vec<String>,
) -> (String, Result<(), String>, bool) {
    let began = Instant::now();
    let configured = left_in(
        began,
        END_GUARD,
        "description.configure",
        configure(host, Some(false), None),
    )
    .await;
    let gone = loop {
        let models = poller.models();
        if configured.is_ok()
            && poller.latest().is_some_and(|figures| figures.pid.is_none())
            && models.iter().all(|&(pid, start)| process_gone(pid, start))
        {
            break true;
        }
        if began.elapsed() >= END_GUARD {
            break false;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let took = began.elapsed();
    let models = poller.models();
    let shown = if models.is_empty() {
        "no model process was started".to_owned()
    } else {
        models
            .iter()
            .map(|(pid, start)| format!("pid {pid} start identity {start:?}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    if gone {
        // A late end with the model gone keeps no tree.
        let figure = format!(
            "the host and the model ended in {} of {} ({shown})",
            seconds(took),
            seconds(END_GUARD)
        );
        return (figure, end_outcome(took), false);
    }
    let figure = format!(
        "the host and the model were not confirmed ended after {} of {} ({shown})",
        seconds(took),
        seconds(END_GUARD)
    );
    let unconfirmed: Vec<String> = models
        .iter()
        .filter_map(|&(pid, start)| match exit_of(start, &identity_of(pid)) {
            Exit::Gone => None,
            Exit::Present => Some(format!("pid {pid} start identity {start:?} is still there")),
            Exit::Unconfirmed(why) => Some(format!(
                "pid {pid} start identity {start:?} could not be confirmed: {why}"
            )),
        })
        .collect();
    let why = if unconfirmed.is_empty() {
        configured
            .err()
            .unwrap_or_else(|| "the host still shows a process".to_owned())
    } else {
        unconfirmed.join(", ")
    };
    // Nothing here ends or removes anything: the record names what stands and where, and the
    // tree is kept for a person to look at, on every path that does not confirm the end.
    lines.push(format!(
        "  the model was not confirmed gone: {why}; the host tree is kept at {}",
        host.temp.root().display()
    ));
    host.temp
        .hold(format!("the model was not confirmed gone: {why}"));
    (
        figure,
        Err("the model was not confirmed gone".to_owned()),
        true,
    )
}

/// The count between its daemon's start and its end. Returns the views' readers, which the caller
/// keeps open until the sessions are closed.
async fn phases(
    run: &mut CountRun,
    host: &Host,
    poller: &Poller,
    sessions_run: &mut Run,
    sessions: usize,
) -> Vec<Reader> {
    let (first, figure, outcome) =
        settle_and_raise(host, poller, &mut run.figures.setup_and_end).await;
    run.judge("W2", "settle and raise", &figure, outcome);

    let created_began = Instant::now();
    let created = create_sessions(host, sessions_run, sessions).await;
    let created_at = Instant::now();
    let creating = created_at.duration_since(created_began);
    let figure = format!(
        "{} sessions in {} of {}",
        sessions + 1,
        seconds(creating),
        seconds(creates_guard(sessions))
    );
    let (created, found) = match created {
        Ok(created) => (Some(created), Ok(())),
        Err(why) => (None, Err(why)),
    };
    let outcome = creates_outcome(found, creating, sessions);
    let in_time = outcome.is_ok();
    run.judge("W3a", "creates", &figure, outcome);
    let created = match created {
        Some(created) if in_time => created,
        _ => return skipped_after("W3a", run),
    };

    let queued = queue_the_jobs(
        host,
        poller,
        &created,
        created_at,
        &mut run.figures.setup_and_end,
    )
    .await;
    let (readers, figure, held, queued_in) = match queued {
        Ok(queued) => queued,
        Err(why) => {
            run.judge(
                "W3",
                "queued jobs",
                "the sessions could not be read",
                Err(format!("W3: {why}")),
            );
            return skipped_after("W3", run);
        }
    };
    let attached = Instant::now();
    let probe = attach_the_probe(host, &created.echoing).await;
    let figure = format!(
        "{figure}, the keystroke probe attached in {}",
        seconds(attached.elapsed())
    );
    let outcome = queued_outcome(
        probe.as_ref().map(|_| ()).map_err(String::clone),
        held,
        queued_in,
    );
    run.judge("W3", "queued jobs", &figure, outcome);
    let Ok(mut probe) = probe else {
        skipped_after("W3", run);
        return readers;
    };

    let window = pause_window(host, &mut probe, poller).await;
    let titles = read_titles(host, &created, &mut run.figures.pause).await;
    let reserve_polls = window
        .polls
        .iter()
        .filter(|(reason, _)| *reason == Some("memory_reserve"))
        .count();
    let samples = window.written.as_ref().map_or(0, |samples| *samples);
    run.figures.pause.push(format!(
        "  window: {samples} keystroke samples, the writes took {}, the window measured {}, the reason in force read memory_reserve at {reserve_polls} of {} polls",
        seconds(window.writes_took),
        seconds(window.measured),
        window.polls.len()
    ));
    run.figures.pause.extend(window.conditions.iter().cloned());
    let figure = format!(
        "{samples} of {KEYSTROKES} keystroke samples in a window of {} (floor {}, ceiling {}), the reason in force read memory_reserve at {reserve_polls} of {} polls",
        seconds(window.measured),
        seconds(WINDOW_FLOOR),
        seconds(WINDOW_CEILING),
        window.polls.len()
    );
    let outcome = window_outcome(
        &window.written,
        window.polls.len(),
        reserve_polls,
        window.measured,
    );
    run.judge("W4", "baseline window", &figure, outcome);

    let figure = format!(
        "T1 minus T0 over {sessions} sessions: memory_reserve +1, the other seven counts +0, ceiling_ends +0, the outcome fields of jobs +0, nothing started, loading, mapped or in flight, no description held"
    );
    let outcome = match (first, window.last, titles) {
        (Some(first), Some(last), Ok(holding)) => {
            pause_findings(&first, &last, &window, holding, &mut run.figures.pause)
        }
        (_, _, Err(why)) => Err(format!("G4: the sessions could not be read: {why}")),
        _ => Err("G4: a reading of the host is missing".to_owned()),
    };
    run.judge("G4", "pause probe", &figure, outcome);
    readers
}

/// Records what a failed phase leaves unrun, and returns no readers.
fn skipped_after(failed: &str, run: &mut CountRun) -> Vec<Reader> {
    let later: &[&str] = if failed == "W3a" {
        &["W3", "W4", "G4"]
    } else {
        &["W4", "G4"]
    };
    for id in later {
        run.skip(id, &format!("{failed} failed"));
    }
    Vec::new()
}

/// The end, on every path: the host and the model through the person's own call, then the sessions
/// with the time left in their guard.
async fn end_everything(
    run: &mut CountRun,
    host: &Host,
    poller: &Poller,
    sessions_run: &mut Run,
    sessions: usize,
) {
    let (figure, outcome, held) = end_the_model(host, poller, &mut run.figures.setup_and_end).await;
    run.held = held;
    run.judge("W6", "end", &figure, outcome);

    let guard = closes_guard(sessions);
    let began = Instant::now();
    let closed = sessions_run.end(host, Some(guard)).await;
    let took = began.elapsed();
    let figure = if closed.is_ok() {
        format!(
            "{} sessions closed in {} of {}",
            sessions_run.sessions.len(),
            seconds(took),
            seconds(guard)
        )
    } else {
        format!(
            "the closes of {} sessions stopped after {} of {}",
            sessions_run.sessions.len(),
            seconds(took),
            seconds(guard)
        )
    };
    run.judge(
        "W6a",
        "closes",
        &figure,
        closes_outcome(closed, took, guard),
    );
}

/// Everything a count does once its daemon runs.
async fn measure(run: &mut CountRun, host: &Host, sessions: usize) {
    let poller = Poller::start(Arc::clone(&host.controller));
    let mut sessions_run = Run::default();
    let _readers = phases(run, host, &poller, &mut sessions_run, sessions).await;
    end_everything(run, host, &poller, &mut sessions_run, sessions).await;
}

/// The end of a count whose daemon runs but whose setup did not finish: no session exists.
async fn end_alone(run: &mut CountRun, host: &Host, sessions: usize) {
    let poller = Poller::start(Arc::clone(&host.controller));
    let mut sessions_run = Run::default();
    end_everything(run, host, &poller, &mut sessions_run, sessions).await;
}

/// One count: everything from setup to the end, with each guard recorded and no panic.
async fn count_run(sessions: usize, needs: &Needs) -> CountRun {
    let mut run = CountRun::new();
    let mut lines = Vec::new();
    let began = Instant::now();
    let outcome = set_up(needs, &mut run.tree, &mut lines).await;
    let took = began.elapsed();
    let figure = if outcome.is_ok() {
        format!(
            "programs placed and started once, wrapper written, the model's files linked and the daemon started in {} of {}",
            seconds(took),
            seconds(SETUP_GUARD)
        )
    } else {
        format!(
            "setup stopped after {} of {}",
            seconds(took),
            seconds(SETUP_GUARD)
        )
    };
    run.figures.setup_and_end = lines;
    // A setup that took longer than its guard still has a daemon, and the phases that follow
    // need only that.
    let started = outcome.is_ok();
    run.judge("W1", "setup", &figure, setup_outcome(outcome, took));
    match std::mem::replace(&mut run.tree, Kept::Nothing) {
        Kept::Host(host) => {
            if started {
                measure(&mut run, &host, sessions).await;
            } else {
                // The daemon runs although setup did not finish. No session exists, but the end
                // runs on every path that has a daemon.
                for id in ["W2", "W3a", "W3", "W4", "G4"] {
                    run.skip(id, "W1 failed");
                }
                end_alone(&mut run, &host, sessions).await;
            }
            run.tree = Kept::Host(host);
        }
        tree => {
            run.tree = tree;
            for id in ["W2", "W3a", "W3", "W4", "G4", "W6", "W6a"] {
                run.skip(id, "W1 failed");
            }
        }
    }
    run
}

/// Writes the record: a block for the count's setup and end and a block for its pause, each with
/// the verdict lines of its guards.
fn write_record(sessions: usize, run: &CountRun) {
    let intro = [
        format!("  {sessions} managed zsh sessions with a typed writer, and the keystroke session."),
        "  This step's daemon is a test build: `kr-controller`'s `testing` feature turns on the testing features of kr-client, kr-describe, kr-ipc, kr-transport and kr-voice, kr-worker's `manager-stand-in` and kr-project's `git-fixtures`, and two seams run in the measured path, a creation note at each process start and a pause check at each turn that publishes a description.".to_owned(),
    ];
    for (section, heading, figures) in [
        (
            Section::SetupAndEnd,
            "setup and end",
            &run.figures.setup_and_end,
        ),
        (Section::Pause, "pause", &run.figures.pause),
    ] {
        let mut lines = intro.to_vec();
        lines.extend(figures.iter().cloned());
        lines.extend(
            run.guards
                .iter()
                .filter(|guard| guard.section == section)
                .map(|guard| guard.verdict.clone()),
        );
        record::report(
            RECORD,
            &format!("KR-PERF-009 {heading} at {sessions} sessions"),
            &lines,
        );
    }
}

/// Ends the host tree by dropping what the count kept, and judges how long that took. The drop is
/// synchronous and is not interrupted. A tree that is held panics when it goes, by design: the
/// panic is caught and its words go into W6b's verdict, so that the record and every verdict are
/// still written before the case's first assertion.
fn end_the_tree(run: &mut CountRun) {
    let root = run.tree.root().map(Path::to_path_buf);
    let tree = std::mem::replace(&mut run.tree, Kept::Nothing);
    let kept = !matches!(tree, Kept::Nothing);
    let ended = dropped(tree);
    if let Some(root) = root {
        run.figures
            .setup_and_end
            .push(format!("  host tree: {}", root.display()));
    }
    let end = if !kept {
        TreeEnd::NotKept
    } else if run.held {
        TreeEnd::Held
    } else {
        match ended.panic {
            Some(text) => TreeEnd::Panicked(text),
            None => TreeEnd::Dropped(ended.took),
        }
    };
    let (words, figure, outcome) = tree_verdict(&end);
    println!("{figure}");
    run.judge("W6b", words, &figure, outcome);
}

/// KR-PERF-009
/// KR-PERF-003
/// KR-REQ-22.10
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "starts a daemon and real shells; runs on the build host in a namespace of its own"]
async fn descriptions_under_stress_at_01_sessions() {
    if cfg!(target_os = "macos") {
        println!("skipped: not run here, this host does not run the inference program");
        return;
    }
    let Some(needs) = needs() else {
        return;
    };
    let mut run = count_run(1, &needs).await;
    end_the_tree(&mut run);
    write_record(1, &run);
    assert!(run.passed("W1"), "{}", run.said("W1"));
    assert!(run.passed("W2"), "{}", run.said("W2"));
    assert!(run.passed("W3a"), "{}", run.said("W3a"));
    assert!(run.passed("W3"), "{}", run.said("W3"));
    assert!(run.passed("W4"), "{}", run.said("W4"));
    assert!(run.passed("G4"), "{}", run.said("G4"));
    assert!(run.passed("W6"), "{}", run.said("W6"));
    assert!(run.passed("W6a"), "{}", run.said("W6a"));
    assert!(run.passed("W6b"), "{}", run.said("W6b"));
}

/// KR-PERF-009
/// KR-PERF-003
/// KR-REQ-22.10
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "starts a daemon and real shells; runs on the build host in a namespace of its own"]
async fn descriptions_under_stress_at_05_sessions() {
    if cfg!(target_os = "macos") {
        println!("skipped: not run here, this host does not run the inference program");
        return;
    }
    let Some(needs) = needs() else {
        return;
    };
    let mut run = count_run(5, &needs).await;
    end_the_tree(&mut run);
    write_record(5, &run);
    assert!(run.passed("W1"), "{}", run.said("W1"));
    assert!(run.passed("W2"), "{}", run.said("W2"));
    assert!(run.passed("W3a"), "{}", run.said("W3a"));
    assert!(run.passed("W3"), "{}", run.said("W3"));
    assert!(run.passed("W4"), "{}", run.said("W4"));
    assert!(run.passed("G4"), "{}", run.said("G4"));
    assert!(run.passed("W6"), "{}", run.said("W6"));
    assert!(run.passed("W6a"), "{}", run.said("W6a"));
    assert!(run.passed("W6b"), "{}", run.said("W6b"));
}

/// A daemon with no model files, no inference program and no session pauses for the missing files,
/// and the pause is counted once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "starts a daemon; runs on the build host in a namespace of its own"]
async fn a_host_with_no_model_files_enters_the_pause_for_them_once() {
    if cfg!(target_os = "macos") {
        println!("skipped: not run here, this host does not run the inference program");
        return;
    }
    let writer = built("kr-perf-writer").unwrap_or_else(|failure| panic!("{failure}"));
    let host = stage(Options {
        writer: &writer,
        shell_packages: None,
    })
    .await
    .unwrap_or_else(|failure| panic!("the host is staged: {failure}"))
    .start()
    .await
    .unwrap_or_else(|failure| panic!("the daemon starts: {failure}"));
    let began = Instant::now();
    loop {
        let figures = figures_of(&host.controller).unwrap_or_else(|why| panic!("{why}"));
        if figures.reason_in_force.map(|reason| reason.as_str()) == Some("not_downloaded") {
            break;
        }
        assert!(
            began.elapsed() < SETTLE_GUARD,
            "the host showed no pause for missing files within {}: reason in force {:?}",
            seconds(SETTLE_GUARD),
            figures.reason_in_force.map(|reason| reason.as_str())
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // A further turn of the host, which the missing files must leave counted once: the missing-files
    // branch comes before the resource policy, so a new setting changes nothing else.
    host.controller.set_description_reserve(None);
    assert!(
        host.controller
            .descriptions()
            .until_host_has_taken_what_was_posted_within(SETTLE_GUARD)
            .await,
        "the host did not take a further setting within {}",
        seconds(SETTLE_GUARD)
    );
    let figures = figures_of(&host.controller).unwrap_or_else(|why| panic!("{why}"));
    assert_eq!(
        figures.reason_in_force.map(|reason| reason.as_str()),
        Some("not_downloaded"),
        "the pause for missing files ended"
    );
    assert_eq!(
        figures.not_downloaded, 1,
        "the pause for missing files was counted {} times",
        figures.not_downloaded
    );
    assert_eq!(figures.memory_reserve, 0, "memory_reserve counted");
    assert_eq!(figures.memory_pressure, 0, "memory_pressure counted");
    assert_eq!(figures.thermal, 0, "thermal counted");
    assert_eq!(figures.battery, 0, "battery counted");
    assert_eq!(figures.signal_unqualified, 0, "signal_unqualified counted");
    assert_eq!(figures.disabled, 0, "disabled counted");
    assert_eq!(figures.inference_failed, 0, "inference_failed counted");
    assert_eq!(figures.started, 0, "a description process was started");
}

// The judgements of the phases, of a process's exit and of the tree's end, with the figures put in
// by hand. Each phase's verdict is a function of the figures, so a case that gives it a late
// figure shows that the phase judges its time.

/// A time past a bound.
fn past(bound: Duration) -> Duration {
    bound + Duration::from_secs(10)
}

/// What a failed outcome says, which must open with the phase's identifier.
fn said_by(outcome: Result<(), String>, id: &str) -> String {
    let words = outcome.expect_err("the outcome failed");
    assert!(words.starts_with(id), "{id}: the words are {words:?}");
    words
}

#[test]
fn a_success_after_its_bound_fails_and_one_at_its_bound_passes() {
    let bound = Duration::from_secs(60);
    assert!(judged(Ok(()), past(bound), bound).is_err());
    assert_eq!(judged(Ok(()), bound, bound), Ok(()));
    assert_eq!(judged(Ok(()), Duration::ZERO, bound), Ok(()));
}

#[test]
fn a_failure_keeps_its_own_words_whatever_its_time() {
    let failed: Result<(), String> = Err("W3: 0 of 1 sessions hold a queued job".to_owned());
    for took in [Duration::ZERO, past(QUEUED_GUARD)] {
        assert_eq!(judged(failed.clone(), took, QUEUED_GUARD), failed);
    }
}

#[test]
fn setup_that_ends_after_its_guard_fails() {
    said_by(setup_outcome(Ok(()), past(SETUP_GUARD)), "W1");
    assert_eq!(setup_outcome(Ok(()), SETUP_GUARD), Ok(()));
    assert_eq!(
        setup_outcome(Err("taskset".to_owned()), Duration::ZERO),
        Err("W1: taskset".to_owned())
    );
}

#[test]
fn creates_that_end_after_their_guard_fail() {
    for sessions in [1, 5] {
        let guard = creates_guard(sessions);
        said_by(creates_outcome(Ok(()), past(guard), sessions), "W3a");
        assert_eq!(creates_outcome(Ok(()), guard, sessions), Ok(()));
    }
    assert_eq!(
        creates_outcome(Err("refused".to_owned()), Duration::ZERO, 1),
        Err("W3a: refused".to_owned())
    );
}

#[test]
fn a_settle_or_a_raise_after_its_guard_fails() {
    let quick = Duration::from_secs(1);
    said_by(
        settle_outcome(Ok(()), past(SETTLE_GUARD), true, quick),
        "W2",
    );
    said_by(settle_outcome(Ok(()), quick, true, past(RAISE_GUARD)), "W2");
    said_by(settle_outcome(Ok(()), quick, false, quick), "W2");
    assert_eq!(
        settle_outcome(Ok(()), SETTLE_GUARD, true, RAISE_GUARD),
        Ok(())
    );
    assert_eq!(
        settle_outcome(Err("W2: no settled host".to_owned()), quick, true, quick),
        Err("W2: no settled host".to_owned())
    );
}

#[test]
fn queued_jobs_found_after_their_guard_fail() {
    said_by(queued_outcome(Ok(()), true, past(QUEUED_GUARD)), "W3");
    said_by(queued_outcome(Ok(()), false, Duration::ZERO), "W3");
    said_by(
        queued_outcome(Err("no view".to_owned()), true, Duration::ZERO),
        "W3",
    );
    assert_eq!(queued_outcome(Ok(()), true, QUEUED_GUARD), Ok(()));
}

#[test]
fn a_window_past_its_ceiling_fails() {
    let held = Duration::from_secs(30);
    assert_eq!(window_outcome(&Ok(KEYSTROKES), 300, 300, held), Ok(()));
    assert_eq!(
        window_outcome(&Ok(KEYSTROKES), 300, 300, WINDOW_CEILING),
        Ok(())
    );
    said_by(
        window_outcome(&Ok(KEYSTROKES), 300, 300, past(WINDOW_CEILING)),
        "W4",
    );
    said_by(window_outcome(&Ok(KEYSTROKES - 1), 300, 300, held), "W4");
    said_by(window_outcome(&Ok(KEYSTROKES), 300, 299, held), "W4");
    said_by(window_outcome(&Ok(KEYSTROKES), 0, 0, held), "W4");
    said_by(
        window_outcome(&Err("stopped".to_owned()), 300, 300, held),
        "W4",
    );
}

#[test]
fn an_end_after_its_guard_fails() {
    said_by(end_outcome(past(END_GUARD)), "W6");
    assert_eq!(end_outcome(END_GUARD), Ok(()));
}

#[test]
fn closes_after_their_guard_fail() {
    for sessions in [1, 5] {
        let guard = closes_guard(sessions);
        said_by(closes_outcome(Ok(()), past(guard), guard), "W6a");
        assert_eq!(closes_outcome(Ok(()), guard, guard), Ok(()));
    }
    said_by(
        closes_outcome(Err("refused".to_owned()), Duration::ZERO, closes_guard(1)),
        "W6a",
    );
}

/// A value whose drop panics the way a held tree's does, when the thread is not already panicking.
struct PanicsWhenDropped;

impl Drop for PanicsWhenDropped {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            panic!("this test left a tree");
        }
    }
}

/// The drop of a held tree must not take the record with it.
#[test]
fn a_drop_that_panics_is_caught_with_its_words() {
    let ended = dropped(PanicsWhenDropped);
    assert_eq!(ended.panic.as_deref(), Some("this test left a tree"));
}

#[test]
fn a_quiet_drop_reports_its_time_and_no_panic() {
    let ended = dropped(vec![1, 2, 3]);
    assert_eq!(ended.panic, None);
    assert!(ended.took < Duration::from_secs(1));
}

#[test]
fn the_words_of_both_forms_of_panic_are_read() {
    let text = std::panic::catch_unwind(|| panic!("{}", "a formatted panic")).unwrap_err();
    assert_eq!(panic_text(text.as_ref()), "a formatted panic");
    let text = std::panic::catch_unwind(|| panic!("a literal panic")).unwrap_err();
    assert_eq!(panic_text(text.as_ref()), "a literal panic");
    let text = std::panic::catch_unwind(|| std::panic::panic_any(7_u8)).unwrap_err();
    assert_eq!(panic_text(text.as_ref()), "a panic with no words");
}

#[test]
fn a_tree_that_was_not_ended_here_is_not_run() {
    for (end, why) in [
        (TreeEnd::NotKept, "no host tree was kept"),
        (TreeEnd::Held, "the host tree is held"),
    ] {
        let (words, figure, outcome) = tree_verdict(&end);
        assert_eq!(words, "not run");
        assert_eq!(figure, format!("not run because {why}"));
        assert_eq!(outcome, Err(format!("W6b: not run because {why}")));
    }
}

#[test]
fn a_tree_whose_end_panicked_or_ran_late_fails() {
    let (_, _, outcome) = tree_verdict(&TreeEnd::Panicked("a worker was left".to_owned()));
    assert!(said_by(outcome, "W6b").contains("a worker was left"));
    let (_, _, outcome) = tree_verdict(&TreeEnd::Dropped(past(TREE_END_BOUND)));
    said_by(outcome, "W6b");
    let (words, _, outcome) = tree_verdict(&TreeEnd::Dropped(TREE_END_BOUND));
    assert_eq!((words, outcome), ("tree end", Ok(())));
}

#[tokio::test]
async fn a_call_that_outlasts_the_time_left_is_cut() {
    let outcome = left_in(
        Instant::now(),
        Duration::from_millis(50),
        "a call",
        std::future::pending::<Result<(), String>>(),
    )
    .await;
    assert_eq!(outcome, Err("a call met the guard of 0.1 s".to_owned()));
}

/// The time a phase has already used is not given again to its next call.
#[tokio::test]
async fn a_call_is_given_only_the_time_the_phase_has_left() {
    let began = Instant::now() - Duration::from_millis(900);
    let outcome = left_in(began, Duration::from_secs(1), "a call", async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        Ok::<_, String>(7)
    })
    .await;
    assert!(outcome.is_err(), "{outcome:?}");
}

#[tokio::test]
async fn a_call_inside_the_time_left_keeps_its_answer_and_its_failure() {
    let ok = left_in(Instant::now(), Duration::from_secs(5), "a call", async {
        Ok::<_, String>(7)
    })
    .await;
    assert_eq!(ok, Ok(7));
    let failed = left_in(Instant::now(), Duration::from_secs(5), "a call", async {
        Err::<u8, _>("refused".to_owned())
    })
    .await;
    assert_eq!(failed, Err("refused".to_owned()));
}

/// A process's stat line, whose name holds spaces and brackets, with each field's value ten times
/// its number so that the start time (field 22) differs from the fields beside it.
fn stat_line() -> String {
    let fields: Vec<String> = (4..=30).map(|number| (number * 10).to_string()).collect();
    format!("42 (a b) c) S {}", fields.join(" "))
}

#[test]
fn the_start_time_is_field_22_after_the_last_bracket() {
    assert_eq!(start_time(&stat_line()), Some(220));
    assert_eq!(start_time("no bracket here"), None);
    assert_eq!(start_time("1 (x) S 1 2"), None);
}

#[test]
fn a_stat_line_with_a_start_time_gives_it() {
    assert_eq!(identity_from(Ok(stat_line())), Identity::Started(220));
}

#[test]
fn a_stat_line_with_no_start_time_is_unreadable() {
    assert!(matches!(
        identity_from(Ok("garbage".to_owned())),
        Identity::Unreadable(_)
    ));
}

#[test]
fn only_a_missing_process_reads_as_absent() {
    use std::io::{Error, ErrorKind};
    assert_eq!(
        identity_from(Err(Error::from(ErrorKind::NotFound))),
        Identity::Absent
    );
    assert_eq!(
        identity_from(Err(Error::from_raw_os_error(3))),
        Identity::Absent
    );
    for kind in [
        ErrorKind::PermissionDenied,
        ErrorKind::Other,
        ErrorKind::InvalidData,
    ] {
        let read = identity_from(Err(Error::from(kind)));
        assert!(
            matches!(read, Identity::Unreadable(_)),
            "{kind:?}: {read:?}"
        );
    }
}

#[test]
fn an_unreadable_identity_names_its_cause() {
    let read = identity_from(Err(std::io::Error::from(
        std::io::ErrorKind::PermissionDenied,
    )));
    let Exit::Unconfirmed(why) = exit_of(Some(5), &read) else {
        panic!("an unreadable identity was taken as an exit");
    };
    assert!(why.contains("permission denied"), "{why}");
}

#[test]
fn a_process_with_no_entry_has_exited() {
    for recorded in [Some(5), None] {
        assert_eq!(exit_of(recorded, &Identity::Absent), Exit::Gone);
    }
}

#[test]
fn a_process_that_started_at_another_time_has_exited() {
    assert_eq!(exit_of(Some(5), &Identity::Started(9)), Exit::Gone);
}

#[test]
fn a_process_that_started_at_the_recorded_time_is_still_there() {
    assert_eq!(exit_of(Some(5), &Identity::Started(5)), Exit::Present);
}

/// A process whose start identity was not recorded, and has one now, is not shown to have exited.
#[test]
fn a_start_time_with_none_recorded_does_not_show_an_exit() {
    assert!(matches!(
        exit_of(None, &Identity::Started(9)),
        Exit::Unconfirmed(_)
    ));
}

/// A read that fails shows nothing about the process: it never proves an exit.
#[test]
fn an_identity_that_cannot_be_read_does_not_show_an_exit() {
    for recorded in [Some(5), None] {
        let exit = exit_of(recorded, &Identity::Unreadable("denied".to_owned()));
        assert!(
            matches!(exit, Exit::Unconfirmed(_)),
            "{recorded:?}: {exit:?}"
        );
    }
}

#[test]
fn a_path_is_quoted_for_a_shell() {
    assert_eq!(quoted(Path::new("/a b/c")), "'/a b/c'");
    assert_eq!(quoted(Path::new("/it's here")), r"'/it'\''s here'");
}
