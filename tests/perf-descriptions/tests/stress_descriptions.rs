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

// Verdicts, and what a count leaves for the case.

/// Where a verdict's line stands in the record.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    SetupAndEnd,
    Pause,
}

/// One phase's verdict.
struct Verdict {
    id: &'static str,
    section: Section,
    /// What the verdict line calls the phase.
    words: &'static str,
    /// What was measured against what bound.
    figure: String,
    /// An `Err` carries what follows `not valid: ` in the verdict line.
    outcome: Result<(), String>,
}

impl Verdict {
    fn passed(&self) -> bool {
        self.outcome.is_ok()
    }

    /// The assertion's message: it begins with the identifier and names the figure and its bound.
    fn said(&self) -> String {
        match &self.outcome {
            Ok(()) => format!("{}: {}", self.id, self.figure),
            Err(tail) => format!("{}: {}; not valid: {tail}", self.id, self.figure),
        }
    }

    /// The record's verdict line.
    fn line(&self) -> String {
        match &self.outcome {
            Ok(()) => format!(
                "  verdict {} {}: {} ... met",
                self.id, self.words, self.figure
            ),
            Err(tail) => format!(
                "  verdict {} {}: {} ... not valid: {tail}",
                self.id, self.words, self.figure
            ),
        }
    }
}

/// The nine verdicts of a count, in the order the case asserts them.
struct Verdicts(Vec<Verdict>);

impl Verdicts {
    fn of(&self, id: &str) -> &Verdict {
        self.0
            .iter()
            .find(|verdict| verdict.id == id)
            .unwrap_or_else(|| unreachable!("every verdict is listed"))
    }

    fn passed(&self, id: &str) -> bool {
        self.of(id).passed()
    }

    fn said(&self, id: &str) -> String {
        self.of(id).said()
    }

    /// The verdict lines that stand in one section of the record.
    fn lines(&self, section: Section) -> Vec<String> {
        self.0
            .iter()
            .filter(|verdict| verdict.section == section)
            .map(Verdict::line)
            .collect()
    }
}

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

/// The record's lines of a count, before the verdict lines.
#[derive(Default)]
struct Measured {
    setup_and_end: Vec<String>,
    pause: Vec<String>,
}

/// How setup ended, and how long it took.
struct SetupFigures {
    outcome: Result<(), String>,
    took: Duration,
}

/// How the host settled and took the raised reserve.
struct SettleFigures {
    settled: Result<(), String>,
    settled_in: Duration,
    /// The reading taken once the host had settled: T0.
    first: Option<Figures>,
    /// Whether the host took the raised reserve inside its guard.
    taken: bool,
    raised_in: Duration,
}

/// How the sessions were created, and how long it took.
struct CreatesFigures {
    created: Result<(), String>,
    took: Duration,
}

/// What reading the managed sessions' queued jobs found.
struct Queue {
    managed: usize,
    /// How many managed sessions held a queued job when the wait ended, and how long that took,
    /// counted from the end of the last create.
    queued: usize,
    queued_in: Duration,
    /// How many still held one two debounce periods later.
    still_queued: usize,
    /// How many sessions the host tracked.
    tracked: usize,
    /// Whether the echoing session held a queued job.
    echo_queued: bool,
    replaced_first: u64,
    replaced_last: u64,
}

/// The queued jobs and the keystroke probe's attach.
struct QueuedFigures {
    /// What reading the sessions found, or why they could not be read.
    read: Result<Queue, String>,
    /// How the probe's attach ended and how long it took, when it was tried.
    probe: Option<(Result<(), String>, Duration)>,
}

/// How the host and the model ended.
struct EndFigures {
    /// Whether the model's process was confirmed gone.
    gone: bool,
    took: Duration,
    /// The model processes the poller saw.
    shown: String,
}

/// How the sessions were closed.
struct ClosesFigures {
    closed: Result<(), String>,
    took: Duration,
    /// How many sessions the closes covered.
    sessions: usize,
}

/// What each phase measured and found, and nothing judged: [`judge`] reads all of it, once the
/// count is over. A phase that did not run has no figures.
#[derive(Default)]
struct Recorded {
    setup: Option<SetupFigures>,
    settle: Option<SettleFigures>,
    creates: Option<CreatesFigures>,
    queued: Option<QueuedFigures>,
    window: Option<Window>,
    /// How many managed sessions showed a description at the window's end, or why they could not
    /// be read.
    titles: Option<Result<usize, String>>,
    end: Option<EndFigures>,
    closes: Option<ClosesFigures>,
    tree: Option<TreeEnd>,
}

/// What a count leaves for the case body, which ends the host tree, judges what was recorded,
/// writes the record, asserts the verdicts and then drops this.
struct CountRun {
    figures: Measured,
    recorded: Recorded,
    tree: Kept,
    /// Whether the host tree was held because the model's end could not be confirmed.
    held: bool,
}

impl CountRun {
    fn new() -> Self {
        Self {
            figures: Measured::default(),
            recorded: Recorded::default(),
            tree: Kept::Nothing,
            held: false,
        }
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
#[derive(Debug, PartialEq, Eq)]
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

/// What came of ending the host tree, from whether the count kept one, whether it was held and
/// what dropping it did.
fn tree_end(kept: bool, held: bool, ended: Dropped) -> TreeEnd {
    if !kept {
        TreeEnd::NotKept
    } else if held {
        TreeEnd::Held
    } else {
        match ended.panic {
            Some(text) => TreeEnd::Panicked(text),
            None => TreeEnd::Dropped(ended.took),
        }
    }
}

// The verdicts. Each phase records its figures and nothing more; `judge` reads them all, once the
// count is over, and is the one place a figure is read against its bound.

/// A phase's verdict words, figure and outcome.
type Judgement = (&'static str, String, Result<(), String>);

/// W1's verdict.
fn setup_verdict(setup: &SetupFigures) -> Judgement {
    let figure = if setup.outcome.is_ok() {
        format!(
            "programs placed and started once, wrapper written, the model's files linked and the daemon started in {} of {}",
            seconds(setup.took),
            seconds(SETUP_GUARD)
        )
    } else {
        format!(
            "setup stopped after {} of {}",
            seconds(setup.took),
            seconds(SETUP_GUARD)
        )
    };
    (
        "setup",
        figure,
        setup_outcome(setup.outcome.clone(), setup.took),
    )
}

/// W2's verdict.
fn settle_verdict(settle: &SettleFigures) -> Judgement {
    (
        "settle and raise",
        format!(
            "settled after {} of {}, reserve raised and taken after {} of {}",
            seconds(settle.settled_in),
            seconds(SETTLE_GUARD),
            seconds(settle.raised_in),
            seconds(RAISE_GUARD)
        ),
        settle_outcome(
            settle.settled.clone(),
            settle.settled_in,
            settle.taken,
            settle.raised_in,
        ),
    )
}

/// W3a's verdict.
fn creates_verdict(creates: &CreatesFigures, sessions: usize) -> Judgement {
    (
        "creates",
        format!(
            "{} sessions in {} of {}",
            sessions + 1,
            seconds(creates.took),
            seconds(creates_guard(sessions))
        ),
        creates_outcome(creates.created.clone(), creates.took, sessions),
    )
}

/// Whether every managed session held a queued job, the echoing one none, the host tracked every
/// session, and nothing was replaced between the readings.
fn queue_held(queue: &Queue) -> bool {
    queue.queued == queue.managed
        && queue.still_queued == queue.managed
        && queue.tracked == queue.managed + 1
        && !queue.echo_queued
        && queue.replaced_first == queue.replaced_last
}

/// W3's verdict.
fn queued_verdict(queued: &QueuedFigures) -> Judgement {
    let words = "queued jobs";
    let queue = match &queued.read {
        Ok(queue) => queue,
        Err(why) => {
            return (
                words,
                "the sessions could not be read".to_owned(),
                Err(format!("W3: {why}")),
            );
        }
    };
    let (probe, attached_in) = queued.probe.as_ref().map_or_else(
        || (Err("it was not attached".to_owned()), Duration::ZERO),
        |(probe, took)| (probe.clone(), *took),
    );
    let figure = format!(
        "{} of {} sessions hold a queued job after {} of {}, {} after {} more, the echoing session holds {}, the host tracks {} of {} sessions, jobs.replaced {} then {}, the keystroke probe attached in {}",
        queue.queued,
        queue.managed,
        seconds(queue.queued_in),
        seconds(QUEUED_GUARD),
        queue.still_queued,
        seconds(DEBOUNCE_TWICE),
        if queue.echo_queued { "one" } else { "none" },
        queue.tracked,
        queue.managed + 1,
        queue.replaced_first,
        queue.replaced_last,
        seconds(attached_in),
    );
    (
        words,
        figure,
        queued_outcome(probe, queue_held(queue), queue.queued_in),
    )
}

/// How many polls read the reserve's pause as the reason in force.
fn reserve_polls(polls: &[(Option<&'static str>, u64)]) -> usize {
    polls
        .iter()
        .filter(|(reason, _)| *reason == Some("memory_reserve"))
        .count()
}

/// How many keystroke samples the window took, which is none when the probe stopped.
fn samples_of(window: &Window) -> usize {
    window.written.as_ref().map_or(0, |samples| *samples)
}

/// W4's verdict.
fn window_verdict(window: &Window) -> Judgement {
    let at_reserve = reserve_polls(&window.polls);
    (
        "baseline window",
        format!(
            "{} of {KEYSTROKES} keystroke samples in a window of {} (floor {}, ceiling {}), the reason in force read memory_reserve at {at_reserve} of {} polls",
            samples_of(window),
            seconds(window.measured),
            seconds(WINDOW_FLOOR),
            seconds(WINDOW_CEILING),
            window.polls.len()
        ),
        window_outcome(
            &window.written,
            window.polls.len(),
            at_reserve,
            window.measured,
        ),
    )
}

/// G4's verdict: what the pause probe finds between the first reading and the last. A count that
/// has no window has none.
fn pause_verdict(recorded: &Recorded, sessions: usize) -> Option<Judgement> {
    let window = recorded.window.as_ref()?;
    let titles = recorded.titles.as_ref()?;
    let first = recorded.settle.as_ref().and_then(|settle| settle.first);
    let outcome = match (first, window.last, titles) {
        (Some(first), Some(last), Ok(holding)) => {
            pause_findings(&first, &last, &window.polls, *holding)
        }
        (_, _, Err(why)) => Err(format!("G4: the sessions could not be read: {why}")),
        _ => Err("G4: a reading of the host is missing".to_owned()),
    };
    Some((
        "pause probe",
        format!(
            "T1 minus T0 over {sessions} sessions: memory_reserve +1, the other seven counts +0, ceiling_ends +0, the outcome fields of jobs +0, nothing started, loading, mapped or in flight, no description held"
        ),
        outcome,
    ))
}

/// W6's verdict.
fn end_verdict(end: &EndFigures) -> Judgement {
    if end.gone {
        // A late end with the model gone keeps no tree.
        (
            "end",
            format!(
                "the host and the model ended in {} of {} ({})",
                seconds(end.took),
                seconds(END_GUARD),
                end.shown
            ),
            end_outcome(end.took),
        )
    } else {
        (
            "end",
            format!(
                "the host and the model were not confirmed ended after {} of {} ({})",
                seconds(end.took),
                seconds(END_GUARD),
                end.shown
            ),
            Err("the model was not confirmed gone".to_owned()),
        )
    }
}

/// W6a's verdict.
fn closes_verdict(closes: &ClosesFigures, sessions: usize) -> Judgement {
    let guard = closes_guard(sessions);
    let figure = if closes.closed.is_ok() {
        format!(
            "{} sessions closed in {} of {}",
            closes.sessions,
            seconds(closes.took),
            seconds(guard)
        )
    } else {
        format!(
            "the closes of {} sessions stopped after {} of {}",
            closes.sessions,
            seconds(closes.took),
            seconds(guard)
        )
    };
    (
        "closes",
        figure,
        closes_outcome(closes.closed.clone(), closes.took, guard),
    )
}

/// Judges every phase from what it recorded, at `sessions` managed sessions. A phase with no
/// figures did not run, and reads as not run because of the first phase that stops the later ones
/// (W1, W3a or W3) and failed.
fn judge(recorded: &Recorded, sessions: usize) -> Verdicts {
    let judgements: [(&'static str, Section, Option<Judgement>); 9] = [
        (
            "W1",
            Section::SetupAndEnd,
            recorded.setup.as_ref().map(setup_verdict),
        ),
        (
            "W2",
            Section::SetupAndEnd,
            recorded.settle.as_ref().map(settle_verdict),
        ),
        (
            "W3a",
            Section::SetupAndEnd,
            recorded
                .creates
                .as_ref()
                .map(|creates| creates_verdict(creates, sessions)),
        ),
        (
            "W3",
            Section::SetupAndEnd,
            recorded.queued.as_ref().map(queued_verdict),
        ),
        (
            "W4",
            Section::Pause,
            recorded.window.as_ref().map(window_verdict),
        ),
        ("G4", Section::Pause, pause_verdict(recorded, sessions)),
        (
            "W6",
            Section::SetupAndEnd,
            recorded.end.as_ref().map(end_verdict),
        ),
        (
            "W6a",
            Section::SetupAndEnd,
            recorded
                .closes
                .as_ref()
                .map(|closes| closes_verdict(closes, sessions)),
        ),
        (
            "W6b",
            Section::SetupAndEnd,
            recorded.tree.as_ref().map(tree_verdict),
        ),
    ];
    let mut stopper: Option<&'static str> = None;
    let mut verdicts = Vec::with_capacity(judgements.len());
    for (id, section, judgement) in judgements {
        let (words, figure, outcome) = judgement.unwrap_or_else(|| {
            let because = stopper.map_or_else(
                || "no figures were recorded for it".to_owned(),
                |stopper| format!("{stopper} failed"),
            );
            (
                "not run",
                format!("not run because {because}"),
                Err(format!("{id}: not run because {because}")),
            )
        });
        if matches!(id, "W1" | "W3a" | "W3") && stopper.is_none() && outcome.is_err() {
            stopper = Some(id);
        }
        verdicts.push(Verdict {
            id,
            section,
            words,
            figure,
            outcome,
        });
    }
    Verdicts(verdicts)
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
/// reading, raises the reserve and waits for the host to take it. Returns what both measured.
async fn settle_and_raise(host: &Host, poller: &Poller, lines: &mut Vec<String>) -> SettleFigures {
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
    SettleFigures {
        settled,
        settled_in,
        first,
        taken,
        raised_in,
    }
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
/// sent, and what the readings found.
async fn queue_the_jobs(
    host: &Host,
    poller: &Poller,
    sessions: &Sessions,
    created_at: Instant,
    lines: &mut Vec<String>,
) -> Result<(Vec<Reader>, Queue), String> {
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
    let queue = Queue {
        managed: managed.len(),
        queued,
        queued_in,
        still_queued,
        tracked,
        echo_queued,
        replaced_first,
        replaced_last,
    };
    Ok((readers, queue))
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
/// once, no other count moved, and while paused nothing started, loaded, mapped or ran. Returns
/// what is wrong.
fn pause_findings(
    first: &Figures,
    last: &Figures,
    polls: &[(Option<&'static str>, u64)],
    holding_description: usize,
) -> Result<(), String> {
    let mut wrong = Vec::new();
    for ((name, before), (_, after)) in counts(first).into_iter().zip(counts(last)) {
        let expected = i128::from(name == "memory_reserve");
        let rise = rose(before, after);
        if rise != expected {
            wrong.push(format!("{name} {rise:+} not {expected:+}"));
        }
    }
    for ((name, before), (_, after)) in outcomes(first).into_iter().zip(outcomes(last)) {
        let rise = rose(before, after);
        if rise != 0 {
            wrong.push(format!("jobs.{name} {rise:+} not +0"));
        }
    }
    let ceiling = rose(first.ceiling_ends, last.ceiling_ends);
    if ceiling != 0 {
        wrong.push(format!("ceiling_ends {ceiling:+} not +0"));
    }
    if last.started != 0 || last.loading || last.mapped != 0 || last.in_flight != 0 {
        wrong.push(format!(
            "started {}, loading {}, mapped {}, in_flight {} while paused",
            last.started, last.loading, last.mapped, last.in_flight
        ));
    }
    let running = polls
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

/// The record's lines for the pause probe: every count and outcome field at the first reading and
/// the last, and what stood at the last.
fn pause_lines(first: &Figures, last: &Figures) -> Vec<String> {
    let mut lines = Vec::new();
    for ((name, before), (_, after)) in counts(first).into_iter().zip(counts(last)) {
        lines.push(format!(
            "  count {name}: {before} at T0, {after} at T1, {:+}",
            rose(before, after)
        ));
    }
    for ((name, before), (_, after)) in outcomes(first).into_iter().zip(outcomes(last)) {
        lines.push(format!(
            "  jobs.{name}: {before} at T0, {after} at T1, {:+}",
            rose(before, after)
        ));
    }
    lines.push(format!(
        "  jobs.replaced: {} at T0, {} at T1 (left out of the comparison)",
        first.jobs.replaced, last.jobs.replaced
    ));
    lines.push(format!(
        "  ceiling_ends: {} at T0, {} at T1, {:+}",
        first.ceiling_ends,
        last.ceiling_ends,
        rose(first.ceiling_ends, last.ceiling_ends)
    ));
    lines.push(format!(
        "  while paused at T1: started {}, loading {}, mapped {}, in_flight {}, jobs {:?}",
        last.started, last.loading, last.mapped, last.in_flight, last.jobs
    ));
    lines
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
/// confirmed. Returns how the end went.
async fn end_the_model(host: &Host, poller: &Poller, lines: &mut Vec<String>) -> EndFigures {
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
        return EndFigures { gone, took, shown };
    }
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
    EndFigures { gone, took, shown }
}

/// The count between its daemon's start and its end: each phase records its figures and goes on.
/// Returns the views' readers, which the caller keeps open until the sessions are closed.
async fn phases(
    run: &mut CountRun,
    host: &Host,
    poller: &Poller,
    sessions_run: &mut Run,
    sessions: usize,
) -> Vec<Reader> {
    run.recorded.settle =
        Some(settle_and_raise(host, poller, &mut run.figures.setup_and_end).await);

    let created_began = Instant::now();
    let created = create_sessions(host, sessions_run, sessions).await;
    let created_at = Instant::now();
    let (created, found) = match created {
        Ok(created) => (Some(created), Ok(())),
        Err(why) => (None, Err(why)),
    };
    run.recorded.creates = Some(CreatesFigures {
        created: found,
        took: created_at.duration_since(created_began),
    });
    // The one decision the run takes from a verdict: the later phases need the sessions, created
    // inside their guard.
    let created = match created {
        Some(created) if judge(&run.recorded, sessions).passed("W3a") => created,
        _ => return Vec::new(),
    };

    let queued = queue_the_jobs(
        host,
        poller,
        &created,
        created_at,
        &mut run.figures.setup_and_end,
    )
    .await;
    let (readers, queue) = match queued {
        Ok(queued) => queued,
        Err(why) => {
            run.recorded.queued = Some(QueuedFigures {
                read: Err(why),
                probe: None,
            });
            return Vec::new();
        }
    };
    let attached = Instant::now();
    let probe = attach_the_probe(host, &created.echoing).await;
    run.recorded.queued = Some(QueuedFigures {
        read: Ok(queue),
        probe: Some((
            probe.as_ref().map(|_| ()).map_err(String::clone),
            attached.elapsed(),
        )),
    });
    let Ok(mut probe) = probe else {
        return readers;
    };

    run.recorded.window = Some(pause_window(host, &mut probe, poller).await);
    run.recorded.titles = Some(read_titles(host, &created, &mut run.figures.pause).await);
    readers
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
    let end = end_the_model(host, poller, &mut run.figures.setup_and_end).await;
    run.held = !end.gone;
    run.recorded.end = Some(end);

    let began = Instant::now();
    let closed = sessions_run.end(host, Some(closes_guard(sessions))).await;
    run.recorded.closes = Some(ClosesFigures {
        closed,
        took: began.elapsed(),
        sessions: sessions_run.sessions.len(),
    });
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

/// One count: everything from setup to the end, with each phase's figures recorded and no panic.
async fn count_run(sessions: usize, needs: &Needs) -> CountRun {
    let mut run = CountRun::new();
    let mut lines = Vec::new();
    let began = Instant::now();
    let outcome = set_up(needs, &mut run.tree, &mut lines).await;
    let took = began.elapsed();
    run.figures.setup_and_end = lines;
    // A setup that took longer than its guard still has a daemon, and the phases that follow
    // need only that.
    let started = outcome.is_ok();
    run.recorded.setup = Some(SetupFigures { outcome, took });
    match std::mem::replace(&mut run.tree, Kept::Nothing) {
        Kept::Host(host) => {
            if started {
                measure(&mut run, &host, sessions).await;
            } else {
                // The daemon runs although setup did not finish. No session exists, but the end
                // runs on every path that has a daemon.
                end_alone(&mut run, &host, sessions).await;
            }
            run.tree = Kept::Host(host);
        }
        tree => run.tree = tree,
    }
    run
}

/// The record's lines of the pause that are read from the figures: the window, its conditions and
/// the counts at the first reading and the last.
fn pause_record(recorded: &Recorded) -> Vec<String> {
    let Some(window) = &recorded.window else {
        return Vec::new();
    };
    let mut lines = vec![format!(
        "  window: {} keystroke samples, the writes took {}, the window measured {}, the reason in force read memory_reserve at {} of {} polls",
        samples_of(window),
        seconds(window.writes_took),
        seconds(window.measured),
        reserve_polls(&window.polls),
        window.polls.len()
    )];
    lines.extend(window.conditions.iter().cloned());
    if let (Some(first), Some(last)) = (
        recorded.settle.as_ref().and_then(|settle| settle.first),
        window.last,
    ) {
        lines.extend(pause_lines(&first, &last));
    }
    lines
}

/// Writes the record: a block for the count's setup and end and a block for its pause, each with
/// its verdict lines.
fn write_record(sessions: usize, run: &CountRun, verdicts: &Verdicts) {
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
        if section == Section::Pause {
            lines.extend(pause_record(&run.recorded));
        }
        lines.extend(verdicts.lines(section));
        record::report(
            RECORD,
            &format!("KR-PERF-009 {heading} at {sessions} sessions"),
            &lines,
        );
    }
}

/// Ends the host tree by dropping what the count kept, and records what that came to. The drop is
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
    let end = tree_end(kept, run.held, ended);
    println!("the host tree's end: {end:?}");
    run.recorded.tree = Some(end);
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
    let verdicts = judge(&run.recorded, 1);
    write_record(1, &run, &verdicts);
    assert!(verdicts.passed("W1"), "{}", verdicts.said("W1"));
    assert!(verdicts.passed("W2"), "{}", verdicts.said("W2"));
    assert!(verdicts.passed("W3a"), "{}", verdicts.said("W3a"));
    assert!(verdicts.passed("W3"), "{}", verdicts.said("W3"));
    assert!(verdicts.passed("W4"), "{}", verdicts.said("W4"));
    assert!(verdicts.passed("G4"), "{}", verdicts.said("G4"));
    assert!(verdicts.passed("W6"), "{}", verdicts.said("W6"));
    assert!(verdicts.passed("W6a"), "{}", verdicts.said("W6a"));
    assert!(verdicts.passed("W6b"), "{}", verdicts.said("W6b"));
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
    let verdicts = judge(&run.recorded, 5);
    write_record(5, &run, &verdicts);
    assert!(verdicts.passed("W1"), "{}", verdicts.said("W1"));
    assert!(verdicts.passed("W2"), "{}", verdicts.said("W2"));
    assert!(verdicts.passed("W3a"), "{}", verdicts.said("W3a"));
    assert!(verdicts.passed("W3"), "{}", verdicts.said("W3"));
    assert!(verdicts.passed("W4"), "{}", verdicts.said("W4"));
    assert!(verdicts.passed("G4"), "{}", verdicts.said("G4"));
    assert!(verdicts.passed("W6"), "{}", verdicts.said("W6"));
    assert!(verdicts.passed("W6a"), "{}", verdicts.said("W6a"));
    assert!(verdicts.passed("W6b"), "{}", verdicts.said("W6b"));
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

// The verdicts, with the figures put in by hand. `judge` is the one place a figure is read against
// its bound, so each verdict has a case with a late figure, one at its bound and a phase that did
// not run. A phase that records a wrong figure is not caught by a case.

/// A time past a bound.
fn past(bound: Duration) -> Duration {
    bound + Duration::from_secs(10)
}

/// Figures for a count in which every phase found what it needed, inside its bound.
fn a_good_run(sessions: usize) -> Recorded {
    let at_rest = Figures::default();
    let paused = Figures {
        memory_reserve: 1,
        ..Figures::default()
    };
    Recorded {
        setup: Some(SetupFigures {
            outcome: Ok(()),
            took: Duration::from_secs(2),
        }),
        settle: Some(SettleFigures {
            settled: Ok(()),
            settled_in: Duration::from_secs(3),
            first: Some(at_rest),
            taken: true,
            raised_in: Duration::from_secs(1),
        }),
        creates: Some(CreatesFigures {
            created: Ok(()),
            took: Duration::from_secs(4),
        }),
        queued: Some(QueuedFigures {
            read: Ok(Queue {
                managed: sessions,
                queued: sessions,
                queued_in: Duration::from_secs(5),
                still_queued: sessions,
                tracked: sessions + 1,
                echo_queued: false,
                replaced_first: 3,
                replaced_last: 3,
            }),
            probe: Some((Ok(()), Duration::from_secs(1))),
        }),
        window: Some(Window {
            measured: WINDOW_FLOOR,
            writes_took: Duration::from_secs(25),
            polls: vec![(Some("memory_reserve"), 0); 300],
            conditions: Vec::new(),
            last: Some(paused),
            written: Ok(KEYSTROKES),
        }),
        titles: Some(Ok(0)),
        end: Some(EndFigures {
            gone: true,
            took: Duration::from_secs(1),
            shown: "no model process was started".to_owned(),
        }),
        closes: Some(ClosesFigures {
            closed: Ok(()),
            took: Duration::from_secs(2),
            sessions: sessions + 1,
        }),
        tree: Some(TreeEnd::Dropped(Duration::from_millis(40))),
    }
}

/// What the verdict of `id` says when it failed, which must open with the identifier.
fn failure_of(recorded: &Recorded, sessions: usize, id: &str) -> String {
    let verdicts = judge(recorded, sessions);
    let tail = verdicts
        .of(id)
        .outcome
        .clone()
        .expect_err("the verdict failed");
    assert!(tail.starts_with(id), "{id}: the words are {tail:?}");
    tail
}

/// The verdict of `id` passed.
fn holds(recorded: &Recorded, sessions: usize, id: &str) {
    let verdicts = judge(recorded, sessions);
    assert!(verdicts.passed(id), "{}", verdicts.said(id));
}

/// The verdict of `id` reads as not run, for the reason given.
fn not_run(recorded: &Recorded, sessions: usize, id: &str, because: &str) {
    let verdicts = judge(recorded, sessions);
    let verdict = verdicts.of(id);
    assert_eq!(verdict.words, "not run", "{id}");
    assert_eq!(verdict.figure, format!("not run because {because}"), "{id}");
    assert_eq!(
        verdict.outcome,
        Err(format!("{id}: not run because {because}")),
        "{id}"
    );
}

/// Figures for a good run with the queue changed.
fn with_queue(sessions: usize, change: impl FnOnce(&mut Queue)) -> Recorded {
    let mut recorded = a_good_run(sessions);
    if let Some(QueuedFigures {
        read: Ok(queue), ..
    }) = recorded.queued.as_mut()
    {
        change(queue);
    }
    recorded
}

/// Figures for a good run with the window changed.
fn with_window(change: impl FnOnce(&mut Window)) -> Recorded {
    let mut recorded = a_good_run(1);
    if let Some(window) = recorded.window.as_mut() {
        change(window);
    }
    recorded
}

#[test]
fn a_run_that_met_every_bound_passes_every_verdict() {
    for sessions in [1, 5] {
        let verdicts = judge(&a_good_run(sessions), sessions);
        let ids: Vec<&str> = verdicts.0.iter().map(|verdict| verdict.id).collect();
        assert_eq!(
            ids,
            ["W1", "W2", "W3a", "W3", "W4", "G4", "W6", "W6a", "W6b"]
        );
        for verdict in &verdicts.0 {
            assert!(verdict.passed(), "{}", verdict.said());
        }
        assert_eq!(verdicts.lines(Section::Pause).len(), 2);
        assert_eq!(verdicts.lines(Section::SetupAndEnd).len(), 7);
    }
}

#[test]
fn a_setup_after_its_guard_fails() {
    let setup = |outcome: Result<(), String>, took| {
        let mut recorded = a_good_run(1);
        recorded.setup = Some(SetupFigures { outcome, took });
        recorded
    };
    failure_of(&setup(Ok(()), past(SETUP_GUARD)), 1, "W1");
    holds(&setup(Ok(()), SETUP_GUARD), 1, "W1");
    let failed = setup(Err("taskset".to_owned()), Duration::ZERO);
    assert_eq!(failure_of(&failed, 1, "W1"), "W1: taskset");
    let mut skipped = a_good_run(1);
    skipped.setup = None;
    not_run(&skipped, 1, "W1", "no figures were recorded for it");
}

#[test]
fn a_settle_or_a_raise_after_its_guard_fails() {
    let quick = Duration::from_secs(1);
    let settle = |settled: Result<(), String>, settled_in, taken, raised_in| {
        let mut recorded = a_good_run(1);
        recorded.settle = Some(SettleFigures {
            settled,
            settled_in,
            first: Some(Figures::default()),
            taken,
            raised_in,
        });
        recorded
    };
    failure_of(&settle(Ok(()), past(SETTLE_GUARD), true, quick), 1, "W2");
    failure_of(&settle(Ok(()), quick, true, past(RAISE_GUARD)), 1, "W2");
    failure_of(&settle(Ok(()), quick, false, quick), 1, "W2");
    holds(&settle(Ok(()), SETTLE_GUARD, true, RAISE_GUARD), 1, "W2");
    let failed = settle(Err("W2: no settled host".to_owned()), quick, true, quick);
    assert_eq!(failure_of(&failed, 1, "W2"), "W2: no settled host");
    let mut skipped = a_good_run(1);
    skipped.settle = None;
    not_run(&skipped, 1, "W2", "no figures were recorded for it");
}

#[test]
fn creates_after_their_guard_fail() {
    for sessions in [1, 5] {
        let guard = creates_guard(sessions);
        let creates = |created: Result<(), String>, took| {
            let mut recorded = a_good_run(sessions);
            recorded.creates = Some(CreatesFigures { created, took });
            recorded
        };
        failure_of(&creates(Ok(()), past(guard)), sessions, "W3a");
        holds(&creates(Ok(()), guard), sessions, "W3a");
        let refused = creates(Err("refused".to_owned()), Duration::ZERO);
        assert_eq!(failure_of(&refused, sessions, "W3a"), "W3a: refused");
        let mut skipped = a_good_run(sessions);
        skipped.creates = None;
        not_run(&skipped, sessions, "W3a", "no figures were recorded for it");
    }
}

#[test]
fn queued_jobs_found_after_their_guard_or_not_held_fail() {
    let late = with_queue(2, |queue| queue.queued_in = past(QUEUED_GUARD));
    failure_of(&late, 2, "W3");
    holds(
        &with_queue(2, |queue| queue.queued_in = QUEUED_GUARD),
        2,
        "W3",
    );
    // Each thing that must hold, broken alone.
    let broken: [Recorded; 5] = [
        with_queue(2, |queue| queue.queued = 1),
        with_queue(2, |queue| queue.still_queued = 1),
        with_queue(2, |queue| queue.tracked = 2),
        with_queue(2, |queue| queue.echo_queued = true),
        with_queue(2, |queue| queue.replaced_last = 4),
    ];
    for recorded in &broken {
        failure_of(recorded, 2, "W3");
    }
    let mut no_probe = a_good_run(2);
    if let Some(queued) = no_probe.queued.as_mut() {
        queued.probe = Some((Err("no ready mark".to_owned()), Duration::ZERO));
    }
    assert!(failure_of(&no_probe, 2, "W3").contains("no ready mark"));
    let mut unread = a_good_run(2);
    unread.queued = Some(QueuedFigures {
        read: Err("a session did not answer".to_owned()),
        probe: None,
    });
    assert!(failure_of(&unread, 2, "W3").contains("a session did not answer"));
    let mut skipped = a_good_run(2);
    skipped.queued = None;
    not_run(&skipped, 2, "W3", "no figures were recorded for it");
}

#[test]
fn a_window_past_its_ceiling_or_with_a_wrong_poll_fails() {
    holds(&with_window(|_| ()), 1, "W4");
    holds(
        &with_window(|window| window.measured = WINDOW_CEILING),
        1,
        "W4",
    );
    failure_of(
        &with_window(|window| window.measured = past(WINDOW_CEILING)),
        1,
        "W4",
    );
    failure_of(
        &with_window(|window| window.written = Ok(KEYSTROKES - 1)),
        1,
        "W4",
    );
    failure_of(
        &with_window(|window| window.written = Err("stopped".to_owned())),
        1,
        "W4",
    );
    // One poll that reads another reason is a pause that did not hold at every poll.
    failure_of(
        &with_window(|window| window.polls[0] = (Some("battery"), 0)),
        1,
        "W4",
    );
    failure_of(&with_window(|window| window.polls[0] = (None, 0)), 1, "W4");
    failure_of(&with_window(|window| window.polls.clear()), 1, "W4");
    let mut skipped = a_good_run(1);
    skipped.window = None;
    not_run(&skipped, 1, "W4", "no figures were recorded for it");
}

#[test]
fn a_pause_that_moved_a_count_or_ran_a_job_fails() {
    let paused = Figures {
        memory_reserve: 1,
        ..Figures::default()
    };
    let last = |last: Figures| with_window(|window| window.last = Some(last));
    holds(&last(paused), 1, "G4");
    let broken = [
        Figures {
            memory_reserve: 0,
            ..paused
        },
        Figures {
            memory_reserve: 2,
            ..paused
        },
        Figures {
            thermal: 1,
            ..paused
        },
        Figures {
            not_downloaded: 1,
            ..paused
        },
        Figures {
            ceiling_ends: 1,
            ..paused
        },
        Figures {
            started: 1,
            ..paused
        },
        Figures {
            loading: true,
            ..paused
        },
        Figures {
            mapped: 1,
            ..paused
        },
        Figures {
            in_flight: 1,
            ..paused
        },
    ];
    for figures in broken {
        failure_of(&last(figures), 1, "G4");
    }
    let mut published = paused;
    published.jobs.published = 1;
    failure_of(&last(published), 1, "G4");
    failure_of(
        &with_window(|window| window.polls[0] = (Some("memory_reserve"), 1)),
        1,
        "G4",
    );
    let mut described = a_good_run(1);
    described.titles = Some(Ok(1));
    failure_of(&described, 1, "G4");
    let mut unread = a_good_run(1);
    unread.titles = Some(Err("no answer".to_owned()));
    assert!(failure_of(&unread, 1, "G4").contains("no answer"));
    let mut no_first = a_good_run(1);
    if let Some(settle) = no_first.settle.as_mut() {
        settle.first = None;
    }
    assert!(failure_of(&no_first, 1, "G4").contains("missing"));
    failure_of(&with_window(|window| window.last = None), 1, "G4");
    let mut skipped = a_good_run(1);
    skipped.window = None;
    not_run(&skipped, 1, "G4", "no figures were recorded for it");
    let mut no_titles = a_good_run(1);
    no_titles.titles = None;
    not_run(&no_titles, 1, "G4", "no figures were recorded for it");
}

#[test]
fn an_end_after_its_guard_or_not_confirmed_fails() {
    let end = |gone, took| {
        let mut recorded = a_good_run(1);
        recorded.end = Some(EndFigures {
            gone,
            took,
            shown: "pid 7".to_owned(),
        });
        recorded
    };
    failure_of(&end(true, past(END_GUARD)), 1, "W6");
    holds(&end(true, END_GUARD), 1, "W6");
    let verdicts = judge(&end(false, Duration::ZERO), 1);
    assert_eq!(
        verdicts.of("W6").outcome,
        Err("the model was not confirmed gone".to_owned())
    );
    let mut skipped = a_good_run(1);
    skipped.end = None;
    not_run(&skipped, 1, "W6", "no figures were recorded for it");
}

#[test]
fn closes_after_their_guard_or_refused_fail() {
    for sessions in [1, 5] {
        let guard = closes_guard(sessions);
        let closes = |closed: Result<(), String>, took| {
            let mut recorded = a_good_run(sessions);
            recorded.closes = Some(ClosesFigures {
                closed,
                took,
                sessions: sessions + 1,
            });
            recorded
        };
        failure_of(&closes(Ok(()), past(guard)), sessions, "W6a");
        holds(&closes(Ok(()), guard), sessions, "W6a");
        let refused = closes(Err("refused".to_owned()), Duration::ZERO);
        assert!(failure_of(&refused, sessions, "W6a").contains("refused"));
        let mut skipped = a_good_run(sessions);
        skipped.closes = None;
        not_run(&skipped, sessions, "W6a", "no figures were recorded for it");
    }
}

#[test]
fn a_tree_that_was_not_ended_here_or_ended_badly_has_no_passing_verdict() {
    let tree = |end| {
        let mut recorded = a_good_run(1);
        recorded.tree = Some(end);
        recorded
    };
    not_run(&tree(TreeEnd::NotKept), 1, "W6b", "no host tree was kept");
    not_run(&tree(TreeEnd::Held), 1, "W6b", "the host tree is held");
    let panicked = tree(TreeEnd::Panicked("a worker was left".to_owned()));
    assert!(failure_of(&panicked, 1, "W6b").contains("a worker was left"));
    failure_of(&tree(TreeEnd::Dropped(past(TREE_END_BOUND))), 1, "W6b");
    holds(&tree(TreeEnd::Dropped(TREE_END_BOUND)), 1, "W6b");
    let mut skipped = a_good_run(1);
    skipped.tree = None;
    not_run(&skipped, 1, "W6b", "no figures were recorded for it");
}

#[test]
fn a_phase_that_did_not_run_names_the_phase_that_stopped_the_count() {
    // Setup failed and no daemon stood: nothing after it ran.
    let mut no_daemon = Recorded {
        setup: Some(SetupFigures {
            outcome: Err("no taskset".to_owned()),
            took: Duration::ZERO,
        }),
        ..Recorded::default()
    };
    no_daemon.tree = Some(TreeEnd::NotKept);
    for id in ["W2", "W3a", "W3", "W4", "G4", "W6", "W6a"] {
        not_run(&no_daemon, 1, id, "W1 failed");
    }
    // The creates ended late: the sessions were not used.
    let mut late = a_good_run(1);
    late.creates = Some(CreatesFigures {
        created: Ok(()),
        took: past(creates_guard(1)),
    });
    late.queued = None;
    late.window = None;
    late.titles = None;
    for id in ["W3", "W4", "G4"] {
        not_run(&late, 1, id, "W3a failed");
    }
    holds(&late, 1, "W6");
    // The probe did not attach: the window was never opened.
    let mut no_probe = a_good_run(1);
    if let Some(queued) = no_probe.queued.as_mut() {
        queued.probe = Some((Err("no ready mark".to_owned()), Duration::ZERO));
    }
    no_probe.window = None;
    no_probe.titles = None;
    for id in ["W4", "G4"] {
        not_run(&no_probe, 1, id, "W3 failed");
    }
}

/// The step from a verdict to the cases' assertion: a verdict that failed or did not run must read
/// as not passed, and the assertion that the case bodies make for each verdict must fail for it.
#[test]
fn a_failed_or_unrun_verdict_does_not_pass_and_fails_the_assertion_of_the_cases() {
    let mut recorded = a_good_run(1);
    if let Some(window) = recorded.window.as_mut() {
        window.measured = past(WINDOW_CEILING);
    }
    recorded.settle = None;
    let verdicts = judge(&recorded, 1);
    assert!(!verdicts.of("W4").passed(), "a window past its ceiling");
    assert!(!verdicts.of("W2").passed(), "a phase that did not run");
    for id in ["W4", "W2"] {
        assert!(!verdicts.passed(id), "{id}");
        let asserted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            assert!(verdicts.passed(id), "{}", verdicts.said(id));
        }));
        assert!(asserted.is_err(), "{id}: the cases' assertion passed");
    }
    // The verdicts that met their bounds still pass.
    for id in ["W1", "W3a", "W3", "W6", "W6a", "W6b"] {
        assert!(verdicts.passed(id), "{}", verdicts.said(id));
    }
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

/// A value whose drop takes a while.
struct SleepsWhenDropped(Duration);

impl Drop for SleepsWhenDropped {
    fn drop(&mut self) {
        std::thread::sleep(self.0);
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
    let wait = Duration::from_millis(30);
    let ended = dropped(SleepsWhenDropped(wait));
    assert_eq!(ended.panic, None);
    assert!(ended.took >= wait, "{:?}", ended.took);
}

#[test]
fn the_words_of_both_forms_of_panic_are_read() {
    // A panic built at run time carries a `String`; one with a literal carries a `&str`.
    let at_run_time = std::hint::black_box(7);
    let text = std::panic::catch_unwind(|| panic!("a formatted panic {at_run_time}")).unwrap_err();
    assert!(
        text.downcast_ref::<String>().is_some(),
        "the payload is a String"
    );
    assert_eq!(panic_text(text.as_ref()), "a formatted panic 7");
    let text = std::panic::catch_unwind(|| panic!("a literal panic")).unwrap_err();
    assert!(
        text.downcast_ref::<&str>().is_some(),
        "the payload is a &str"
    );
    assert_eq!(panic_text(text.as_ref()), "a literal panic");
    let text = std::panic::catch_unwind(|| std::panic::panic_any(7_u8)).unwrap_err();
    assert_eq!(panic_text(text.as_ref()), "a panic with no words");
}

/// What dropping a kept value came to, with the time and the panic put in by hand.
fn ended(took: Duration, panic: Option<&str>) -> Dropped {
    Dropped {
        took,
        panic: panic.map(str::to_owned),
    }
}

#[test]
fn a_count_that_kept_no_tree_has_none_to_end() {
    for held in [false, true] {
        for panic in [None, Some("a drop")] {
            let end = tree_end(false, held, ended(Duration::from_secs(7), panic));
            assert_eq!(end, TreeEnd::NotKept);
        }
    }
}

#[test]
fn a_held_tree_is_not_ended_here_whether_or_not_its_drop_panicked() {
    for panic in [None, Some("the held tree went")] {
        let end = tree_end(true, true, ended(Duration::from_secs(7), panic));
        assert_eq!(end, TreeEnd::Held);
    }
}

#[test]
fn a_tree_whose_drop_panicked_reports_the_panic() {
    let end = tree_end(
        true,
        false,
        ended(Duration::from_secs(7), Some("a worker was left")),
    );
    assert_eq!(end, TreeEnd::Panicked("a worker was left".to_owned()));
}

#[test]
fn a_tree_that_ended_quietly_reports_how_long_it_took() {
    let end = tree_end(true, false, ended(Duration::from_secs(7), None));
    assert_eq!(end, TreeEnd::Dropped(Duration::from_secs(7)));
}

/// A call that never ends is cut when the time left is spent, and says so. The clock is paused, so
/// that no stall of the thread changes what the case reads.
#[tokio::test(start_paused = true)]
async fn a_call_that_outlasts_the_time_left_is_cut() {
    let outcome = left_in(
        Instant::now(),
        Duration::from_secs(1),
        "a call",
        std::future::pending::<Result<(), String>>(),
    )
    .await;
    assert_eq!(outcome, Err("a call met the guard of 1.0 s".to_owned()));
}

/// The time a phase has already used is not given again to its next call: with 100 ms of ten
/// seconds left, a call that waits two seconds is cut.
#[tokio::test(start_paused = true)]
async fn a_call_is_given_only_the_time_the_phase_has_left() {
    let began = Instant::now() - Duration::from_millis(9_900);
    let outcome = left_in(began, Duration::from_secs(10), "a call", async {
        tokio::time::sleep(Duration::from_secs(2)).await;
        Ok::<_, String>(7)
    })
    .await;
    assert_eq!(outcome, Err("a call met the guard of 10.0 s".to_owned()));
}

/// A call that waits, inside the time left, keeps its answer: the time left is the guard less what
/// the phase has used, and not the other way about.
#[tokio::test(start_paused = true)]
async fn a_call_that_waits_inside_the_time_left_keeps_its_answer() {
    let outcome = left_in(Instant::now(), Duration::from_secs(60), "a call", async {
        tokio::time::sleep(Duration::from_millis(10)).await;
        Ok::<_, String>(7)
    })
    .await;
    assert_eq!(outcome, Ok(7));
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

/// An identifier above the largest the kernel gives (`pid_max` is at most 2^22): no process has it.
#[cfg(target_os = "linux")]
const NO_SUCH_PID: u32 = 4_194_305;

#[cfg(target_os = "linux")]
#[test]
fn this_process_reads_as_started_and_an_identifier_above_the_maximum_as_absent() {
    let own = std::process::id();
    let Identity::Started(start) = identity_of(own) else {
        panic!("the test's own process shows no start time");
    };
    assert_eq!(recorded_identity(own), Some(start));
    assert_eq!(identity_of(NO_SUCH_PID), Identity::Absent);
    assert_eq!(recorded_identity(NO_SUCH_PID), None);
}

#[cfg(target_os = "linux")]
#[test]
fn a_process_is_gone_only_when_absent_or_started_at_another_time() {
    let own = std::process::id();
    let start = recorded_identity(own).expect("the test's own process shows a start time");
    assert!(!process_gone(own, Some(start)));
    // Nothing recorded for a process that is there shows no exit.
    assert!(!process_gone(own, None));
    assert!(process_gone(own, Some(start + 1)));
    assert!(process_gone(NO_SUCH_PID, None));
    assert!(process_gone(NO_SUCH_PID, Some(start)));
}

/// The start identity is the start time in the process's own stat file, which the case reads by
/// its own path and not through the function under test.
#[cfg(target_os = "linux")]
#[test]
fn the_start_identity_is_the_start_time_in_the_stat_file() {
    let stat = std::fs::read_to_string("/proc/self/stat").expect("the test's own stat line");
    let start = start_time(&stat).expect("the test's own stat line holds a start time");
    assert_eq!(identity_of(std::process::id()), Identity::Started(start));
}
