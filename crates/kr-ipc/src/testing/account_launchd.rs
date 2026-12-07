//! The rule that a Mac test run loads nothing into the account's own launchd unless it asks.
//!
//! A run asks by setting [`VARIABLE`] to exactly `1`. A test program built with a crate's
//! `testing` feature that would run a `launchctl` command which loads, starts or removes a job
//! refuses unless the run asked, and a read (`print`, `list`) is always allowed. The decision is
//! [`refusal_given`], which takes the program, its arguments and whether the run asked, so that it
//! is shown without a process. The seams of the controller and of the command line call it before
//! they start a program, and every test source that runs `launchctl` itself runs it through
//! [`launchctl`].
//!
//! Only `launchctl` is held. A test run's Linux service manager is the test's own, and the other
//! programs the same runners start are none of this rule's concern.
//!
//! A test program that runs the shipped bytes of a daemon or of `kr` holds nothing itself, so the
//! functions that start one guard it. A case that would load a job begins with [`stands_down`],
//! which prints one line saying why it did not run and returns; the function that starts the launch
//! calls [`require`] (or one of the wrappers that read a command), which refuses a run that did not
//! ask, so that a case without its head fails before any job loads.

use std::ffi::OsStr;
use std::io::Read;
use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::time::{Duration, Instant};

/// The variable through which a run asks for the account's own launchd.
pub const VARIABLE: &str = "KR_ALLOW_ACCOUNT_LAUNCHD";

/// The program every launchd command is run through.
pub const LAUNCHCTL: &str = "/bin/launchctl";

/// What a refused `launchctl` command says. It is one constant, so that the check of the shipped
/// programs can search for its bytes.
pub const REFUSAL: &str = "this run did not ask for the account's own launchd, so this launchctl \
                           command is refused: set KR_ALLOW_ACCOUNT_LAUNCHD=1 where that account \
                           is a test account or a hosted runner's";

/// Whether a value of [`VARIABLE`] asks: only exactly `1` does.
#[must_use]
pub fn asked_given(value: Option<&OsStr>) -> bool {
    value == Some(OsStr::new("1"))
}

/// Whether this process's own run asked.
#[must_use]
pub fn asked() -> bool {
    asked_given(std::env::var_os(VARIABLE).as_deref())
}

/// Whether `program`'s file name is `launchctl`, in any letter case, since the file system a Mac test
/// run is on does not tell them apart.
#[must_use]
pub fn is_launchctl(program: &Path) -> bool {
    program
        .file_name()
        .and_then(OsStr::to_str)
        .is_some_and(|name| name.eq_ignore_ascii_case("launchctl"))
}

/// Why `program` run with `arguments` is refused, when it is.
///
/// Only a program whose file name is `launchctl` (in any letter case, since the file system a Mac
/// test run is on does not tell them apart) is decided. Its first argument is its verb: `print` and
/// `list` read, and every other first argument, or none, changes the manager and is refused unless
/// the run asked. No option is skipped, so a later argument that is a read word never lets a change
/// through. Every other program is allowed, whatever its arguments.
#[must_use]
pub fn refusal_given(asked: bool, program: &Path, arguments: &[&str]) -> Option<&'static str> {
    if asked || !is_launchctl(program) {
        return None;
    }
    if matches!(arguments.first().copied(), Some("print" | "list")) {
        None
    } else {
        Some(REFUSAL)
    }
}

/// Runs `program` as `launchctl` with `arguments`, unless `asked` is false and the command changes
/// the manager.
///
/// # Errors
///
/// A refused command is an error of kind `PermissionDenied` whose message is [`REFUSAL`], and no
/// program starts. A program that cannot be started is the error of the start.
pub fn launchctl_given(asked: bool, program: &Path, arguments: &[&str]) -> std::io::Result<Output> {
    if let Some(refusal) = refusal_given(asked, program, arguments) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            refusal,
        ));
    }
    Command::new(program)
        .args(arguments)
        .stdin(Stdio::null())
        .output()
}

/// Runs `program` as `launchctl` with `arguments` as [`launchctl_given`] does, for the run this
/// process belongs to.
///
/// # Errors
///
/// As [`launchctl_given`].
pub fn launchctl_at(program: &Path, arguments: &[&str]) -> std::io::Result<Output> {
    launchctl_given(asked(), program, arguments)
}

/// Gives `command` the run's asking, as `value` holds it, for a program started with a cleared
/// environment: the value exactly, when there is one, and no variable when there is none.
///
/// A program the test starts that runs `kr` against the service manager (and, through the job
/// definition, a daemon the manager starts) asks only if it holds the variable, and a cleared
/// environment does not.
pub fn pass_the_ask_from<'a>(command: &'a mut Command, value: Option<&OsStr>) -> &'a mut Command {
    match value {
        Some(value) => command.env(VARIABLE, value),
        None => command.env_remove(VARIABLE),
    }
}

/// Gives `command` this process's own value of [`VARIABLE`], as [`pass_the_ask_from`] does.
pub fn pass_the_ask(command: &mut Command) -> &mut Command {
    pass_the_ask_from(command, std::env::var_os(VARIABLE).as_deref())
}

/// The command that runs `/bin/launchctl` with `arguments`, for a test source that starts it itself
/// and keeps what it started (a bounded run, a status, an output).
///
/// A command that changes the manager, in a run that did not ask, is not `/bin/launchctl`: it is
/// a shell that says [`REFUSAL`] on its error output and ends with status 1, so that the case
/// reads a refused command as a failed one and no job is touched. A read is `/bin/launchctl`.
#[must_use]
pub fn command(arguments: &[&str]) -> Command {
    if refusal_given(asked(), Path::new(LAUNCHCTL), arguments).is_some() {
        let mut refused = Command::new("/bin/sh");
        refused.args(["-c", "echo \"$0\" >&2; exit 1", REFUSAL]);
        return refused;
    }
    let mut run = Command::new(LAUNCHCTL);
    run.args(arguments);
    run
}

/// Runs `/bin/launchctl` with `arguments` as [`launchctl_at`] does.
///
/// # Errors
///
/// As [`launchctl_at`].
pub fn launchctl(arguments: &[&str]) -> std::io::Result<Output> {
    launchctl_at(Path::new(LAUNCHCTL), arguments)
}

/// What `launchctl print` says about the worker job in `domain` whose process is `pid`: the job is
/// the one of the jobs the manager lists, labelled `kr-worker-..`, that `print` shows running that
/// process.
///
/// Both commands read, so a run that did not ask may run them; no job is loaded or changed.
///
/// # Panics
///
/// Panics when `launchctl list` cannot be started.
#[cfg(target_os = "macos")]
#[must_use]
pub fn worker_job_of(domain: &str, pid: u64) -> Option<String> {
    let listed = command(&["list"])
        .output()
        .expect("launchctl lists the jobs");
    String::from_utf8_lossy(&listed.stdout)
        .lines()
        .filter_map(|line| line.split_whitespace().nth(2))
        .filter(|label| label.starts_with("kr-worker-"))
        .find_map(|label| {
            let printed = command(&["print", &format!("{domain}/{label}")])
                .output()
                .ok()?;
            let text = String::from_utf8_lossy(&printed.stdout).into_owned();
            text.lines()
                .any(|line| line.trim() == format!("pid = {pid}"))
                .then_some(text)
        })
}

/// Places a program named `launchctl` in `folder` that writes the file `ran` beside itself when it
/// is run, and returns the program and that file's path.
///
/// A case that must see whether a command reached `launchctl` runs this one, so that no real
/// `launchctl` runs on any host.
///
/// # Panics
///
/// Panics when the program cannot be placed.
#[cfg(unix)]
#[must_use]
pub fn place_fake_in(folder: &Path) -> (PathBuf, PathBuf) {
    let program = folder.join("launchctl");
    crate::testing::place_script(&program, "#!/bin/sh\n: > \"${0%/*}/ran\"\n");
    (program, folder.join("ran"))
}

/// How long the runners let a fixture run before they end it. A fixture takes seconds: this is long
/// enough that a loaded runner never fails one for being slow, and short enough that one that does
/// not end fails its case well inside the limit of the step that runs it. A caller whose fixture
/// may validly take longer names a bound of its own with [`run_fixture_within`]; every other caller
/// has this one.
const FIXTURE_BOUND: Duration = Duration::from_secs(300);

/// How long a fixture that the helper has ended is waited for. The system ends a killed process at
/// once, so the wait is only for a loaded host to run the end and for the process to be collected:
/// ten seconds covers that, and a process that is still not collected by then is not the helper's
/// to wait for.
const END_BOUND: Duration = Duration::from_secs(10);

/// How long, after a fixture has ended, the helper waits for both of its streams to close. What the
/// program wrote already sits in the pipes, so the wait is spent only where a process that the
/// fixture started still holds a stream open.
const OUTPUT_BOUND: Duration = Duration::from_secs(5);

/// How often the helper looks at a running fixture.
const POLL: Duration = Duration::from_millis(10);

/// The bytes that one read of a stream takes, and how many reads can wait for the helper at once.
const CHUNK: usize = 16 * 1024;
const WAITING_CHUNKS: usize = 16;

/// How many chunks one look at the streams handles at most. It is half of what can wait, so that a
/// reader that was held at a full channel finds room again after one look, and few enough that the
/// helper's check of its deadline comes soon after, however fast a program writes.
const BATCH: usize = WAITING_CHUNKS / 2;

/// How many bytes of each stream the helper keeps for the log. A fixture's output is a few lines;
/// a program that writes more than this is not one that a case can read, and one that writes
/// without end must not make the helper's memory grow with it. What comes after the limit is read
/// and dropped, so that the program is never held at a full pipe, and the log says so.
const KEPT_LIMIT: usize = 16 * 1024 * 1024;

/// What a fixture run by [`run_fixture`] did.
#[derive(Debug)]
pub struct FixtureRun {
    /// Whether the program ended in time with success and ran exactly one test that passed.
    pub passed: bool,
    /// What the program printed, both streams, for the case's message. When the program did not end
    /// with success, its last line says how it ended, so that a program the system killed before it
    /// printed anything is told apart from one that printed nothing and ended. When a process that
    /// the program started still held a stream open after the program had ended, the line before
    /// that one says that the output may be cut. A stream that gave more than the helper keeps is
    /// cut at the limit, and a line of its own says how much was dropped.
    pub log: String,
    /// How the program ended: the exit code, or the signal that ended it. A program that did not end
    /// in time is ended by the helper, and this is what that gave; it is `None` when the program was
    /// still not collected a short time after that.
    pub status: Option<ExitStatus>,
    /// How long the program was let run before the helper ended it.
    pub bound: Duration,
}

/// Runs one `#[ignore]`d fixture of this test program in a child of its own, and says what it did.
///
/// The child has [`VARIABLE`] removed, or set to `asked` when that is given. A test program cannot
/// change its own environment (the workspace forbids the unsafe calls), so a case whose claim is
/// about a run that did or did not ask puts its assertions in a fixture, and asserts the result
/// here. `name` is the fixture's path as `concat!(module_path!(), "::<name>")` gives it; the crate's
/// own name at its start is dropped, as the test program does not show it. The run is one test at a
/// time, and it counts as passed only when the program reports that it ran one test and that test
/// passed, so that a name that matches nothing is no pass.
///
/// Both streams are read while the program runs, and the helper keeps the first [`KEPT_LIMIT`] bytes
/// of each: it goes on reading and drops what comes after, so that a program that writes a great
/// deal is never held at a full pipe, and the log says how much was dropped. A program that has
/// not ended within the helper's bound is ended through its own handle and does not pass: the last
/// line of the log says that it did not end in time, however it writes. A process that the program
/// started and left running may hold a stream open after the program has ended; the helper then
/// returns what it has read, and the log says that the output may be cut.
///
/// # Panics
///
/// Panics when the program cannot be started or cannot be waited for.
#[must_use]
pub fn run_fixture(name: &str, asked: Option<&str>) -> FixtureRun {
    run_fixture_with(name, asked, &[])
}

/// [`run_fixture`] with `options` given to the test program besides the ones that pick the fixture
/// (`--show-output`, for a run that shows what passing cases printed).
///
/// # Panics
///
/// Panics when the program cannot be started or cannot be waited for.
#[must_use]
pub fn run_fixture_with(name: &str, asked: Option<&str>, options: &[&str]) -> FixtureRun {
    run_fixture_command(
        &std::env::current_exe().expect("this test program's path"),
        name,
        options,
        &[(VARIABLE, asked.map(OsStr::new))],
        FIXTURE_BOUND,
        KEPT_LIMIT,
    )
}

/// [`run_fixture`] for the test program at `program`, with each variable of `environment` set to its
/// value, or removed when it has none.
///
/// # Panics
///
/// Panics when the program cannot be started or cannot be waited for.
#[must_use]
pub fn run_fixture_as(
    program: &Path,
    name: &str,
    environment: &[(&str, Option<&OsStr>)],
) -> FixtureRun {
    run_fixture_command(program, name, &[], environment, FIXTURE_BOUND, KEPT_LIMIT)
}

/// [`run_fixture`] with `bound` as the time that the fixture is let run, and with [`VARIABLE`]
/// removed. It is for a fixture whose own steps may validly take longer than the bound that the
/// runners above give, and for the cases of this helper itself, which need a bound that they do not
/// wait out. A caller names the bound in its own source, so that every other caller keeps the
/// helper's. Keep `bound` under the time after which a test run ends the case that calls this, so
/// that the helper ends the fixture and says so first.
///
/// # Panics
///
/// Panics when the program cannot be started or cannot be waited for.
#[must_use]
pub fn run_fixture_within(name: &str, bound: Duration) -> FixtureRun {
    run_fixture_keeping(name, bound, KEPT_LIMIT)
}

/// [`run_fixture_within`] that keeps `kept` bytes of each stream where the runners keep the helper's
/// own limit. It exists for the cases of this helper itself, which show the cut with a program that
/// writes a little more than a small limit rather than a great deal more than the helper's.
///
/// # Panics
///
/// Panics when the program cannot be started or cannot be waited for.
#[must_use]
pub fn run_fixture_keeping(name: &str, bound: Duration, kept: usize) -> FixtureRun {
    run_fixture_command(
        &std::env::current_exe().expect("this test program's path"),
        name,
        &[],
        &[(VARIABLE, None)],
        bound,
        kept,
    )
}

/// Which of a fixture's streams some bytes came from.
#[derive(Clone, Copy)]
enum Stream {
    Out,
    Err,
}

/// What a fixture's two streams have given so far. Each stream is read by a thread of its own, so
/// that neither can fill and hold the program while the helper looks at the other stream or at the
/// program. The threads pass what they read through a channel that the helper empties, and a thread
/// waits at a full channel: a program that nobody looks at cannot make the helper's memory grow past
/// what the program wrote, and the helper keeps no more than `limit` bytes of each stream whatever
/// the program writes.
struct Collected {
    chunks: Receiver<(Stream, Vec<u8>)>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    /// How many bytes of each stream are kept.
    limit: usize,
    /// How many bytes of the output stream and of the error stream came after the limit and were
    /// dropped.
    dropped: (usize, usize),
    /// Whether any stream may still give bytes.
    open: bool,
}

impl Collected {
    /// Starts the reading of both streams of `child`, which must have them piped, and keeps `limit`
    /// bytes of each.
    fn start(child: &mut Child, limit: usize) -> Self {
        let (readers, chunks) = sync_channel(WAITING_CHUNKS);
        forward(
            child.stdout.take().expect("the output is piped"),
            Stream::Out,
            readers.clone(),
        );
        forward(
            child.stderr.take().expect("the error output is piped"),
            Stream::Err,
            readers,
        );
        Self {
            chunks,
            stdout: Vec::new(),
            stderr: Vec::new(),
            limit,
            dropped: (0, 0),
            open: true,
        }
    }

    /// Takes what the streams have given, waiting at most `wait` for the first of it, and at most
    /// [`BATCH`] chunks in all, so that the caller looks at its deadline between calls however fast
    /// a program writes: a call that took every chunk it found could stay here as long as the
    /// program wrote. Where every stream has closed, it only waits.
    fn take(&mut self, wait: Duration) {
        if !self.open {
            std::thread::sleep(wait);
            return;
        }
        match self.chunks.recv_timeout(wait) {
            Ok(first) => {
                self.keep(first);
                for _ in 1..BATCH {
                    match self.chunks.try_recv() {
                        Ok(next) => self.keep(next),
                        Err(_) => break,
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => self.open = false,
        }
    }

    /// Takes what the streams give until all of them have closed or `bound` has passed, and says
    /// whether all of them closed.
    fn finish(&mut self, bound: Duration) -> bool {
        let by = Instant::now() + bound;
        while self.open {
            let left = by.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            self.take(left);
        }
        true
    }

    /// Keeps the bytes of one chunk as far as the limit of their stream allows, and counts the rest
    /// as dropped.
    fn keep(&mut self, (stream, bytes): (Stream, Vec<u8>)) {
        let (kept, dropped) = match stream {
            Stream::Out => (&mut self.stdout, &mut self.dropped.0),
            Stream::Err => (&mut self.stderr, &mut self.dropped.1),
        };
        let room = self.limit.saturating_sub(kept.len());
        let (taken, rest) = bytes.split_at(bytes.len().min(room));
        kept.extend_from_slice(taken);
        *dropped += rest.len();
    }

    /// What was taken: the output stream, then the error stream.
    fn log(&self) -> String {
        format!(
            "{}{}",
            String::from_utf8_lossy(&self.stdout),
            String::from_utf8_lossy(&self.stderr)
        )
    }
}

/// Reads `stream` to its end on a thread of its own and sends what it reads to `to`. The thread ends
/// at the end of the stream, or when the helper no longer takes what it sends. A process that the
/// fixture started and left running may hold the stream open: the thread then waits at a read until
/// that process lets go of the stream, and so may outlive the helper's call. Its memory is bounded:
/// it holds one buffer of [`CHUNK`] bytes, and once the helper has returned, the next chunk that it
/// reads finds the channel closed and ends the thread, so nothing it reads after that is kept.
fn forward(
    mut stream: impl Read + Send + 'static,
    from: Stream,
    to: SyncSender<(Stream, Vec<u8>)>,
) {
    std::thread::spawn(move || {
        let mut buffer = vec![0; CHUNK];
        loop {
            match stream.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => {
                    if to.send((from, buffer[..count].to_vec())).is_err() {
                        break;
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
    });
}

/// Ends `child`, which has not ended within its bound, through its own handle, and waits for it for
/// at most [`END_BOUND`] while its streams go on being read. Returns how it ended, or `None` when it
/// was not collected in time.
fn end(child: &mut Child, collected: &mut Collected) -> Option<ExitStatus> {
    let _ = child.kill();
    let by = Instant::now() + END_BOUND;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) | Err(_) if Instant::now() < by => collected.take(POLL),
            Ok(None) | Err(_) => return None,
        }
    }
}

/// Adds `line` to `log` as a line of its own.
fn add_line(log: &mut String, line: &str) {
    if !log.is_empty() && !log.ends_with('\n') {
        log.push('\n');
    }
    log.push_str(line);
    log.push('\n');
}

/// Runs the one `#[ignore]`d fixture `name` of the test program at `program` with `options`, and says
/// what it did. The program is let run for `bound`, counted from its start to the end that
/// `try_wait` shows, and is then ended. Its streams are read while it runs, and after its end until
/// both have closed or [`OUTPUT_BOUND`] has passed; `kept` bytes of each are kept.
fn run_fixture_command(
    program: &Path,
    name: &str,
    options: &[&str],
    environment: &[(&str, Option<&OsStr>)],
    bound: Duration,
    kept: usize,
) -> FixtureRun {
    // The program names a test without its crate: `module_path!()` begins with the crate's name.
    let name = name.split_once("::").map_or(name, |(_, rest)| rest);
    let mut command = Command::new(program);
    command
        .args(["--ignored", "--exact", name, "--test-threads=1"])
        .args(options)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (variable, value) in environment {
        match value {
            Some(value) => command.env(variable, value),
            None => command.env_remove(variable),
        };
    }
    let begun = Instant::now();
    let mut child = command
        .spawn()
        .unwrap_or_else(|error| panic!("the fixture {name} could not be started: {error}"));
    let mut collected = Collected::start(&mut child, kept);
    let ended = loop {
        collected.take(POLL);
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if begun.elapsed() < bound => {}
            Ok(None) => break None,
            // Where the child cannot be waited for, nothing is sent to it: its number may name
            // another process by now.
            Err(error) => panic!("the fixture {name} could not be waited for: {error}"),
        }
    };
    let late = ended.is_none();
    let status = ended.or_else(|| end(&mut child, &mut collected));
    let cut = !collected.finish(OUTPUT_BOUND);
    let mut log = collected.log();
    let passed = !late
        && status.is_some_and(|status| status.success())
        && log.contains("test result: ok. 1 passed;");
    for (stream, dropped) in [
        ("output", collected.dropped.0),
        ("error output", collected.dropped.1),
    ] {
        if dropped > 0 {
            add_line(
                &mut log,
                &format!(
                    "the {stream} of fixture {name} was cut at {kept} bytes: {dropped} more bytes came and were dropped"
                ),
            );
        }
    }
    if cut {
        add_line(
            &mut log,
            &format!(
                "the output of fixture {name} may be cut: a process that the fixture started still held it open {OUTPUT_BOUND:?} after the program ended"
            ),
        );
    }
    if late {
        let line = match status {
            Some(_) => {
                format!("the fixture {name} did not end within {bound:?} and the helper ended it")
            }
            None => format!(
                "the fixture {name} did not end within {bound:?}; the helper tried to end it, and the program was not collected"
            ),
        };
        add_line(&mut log, &line);
    } else if let Some(status) = status.filter(|status| !status.success()) {
        add_line(
            &mut log,
            &format!("the program of fixture {name} did not end with success: {status}"),
        );
    }
    FixtureRun {
        passed,
        log,
        status,
        bound,
    }
}

/// Whether a case that needs the account's own launchd stands down: on a Mac, when `value` of
/// [`VARIABLE`] does not ask. `macos` is a parameter so that the decision is shown on any host.
#[must_use]
pub fn stands_down_given(value: Option<&OsStr>, macos: bool) -> bool {
    macos && !asked_given(value)
}

/// What a case that stands down for want of the account's own launchd says: `what` is what would
/// have loaded a job.
fn reason_of_standing_down(what: &str) -> String {
    format!(
        "{what} needs the account's own launchd, and this run did not ask for it ({VARIABLE}=1 asks)"
    )
}

/// The one line a stood-down case prints: `case` is its whole name and `what` says what would have
/// loaded a job. It ends in one newline and holds no other.
#[must_use]
pub fn notice(case: &str, what: &str) -> String {
    super::stood_down_line(case, &reason_of_standing_down(what))
}

/// Prints [`notice`] for the case that runs on this thread, on standard error, in one write (see
/// [`super::stand_down`]).
pub fn announce(what: &str) {
    super::stand_down(&reason_of_standing_down(what));
}

/// Says whether the case that calls this stands down, and when it does prints its notice. `what`
/// says what would load a job. A case begins `if stands_down("..") { return; }`.
#[must_use]
pub fn stands_down(what: &str) -> bool {
    let down = stands_down_given(
        std::env::var_os(VARIABLE).as_deref(),
        cfg!(target_os = "macos"),
    );
    if down {
        announce(what);
    }
    down
}

/// Why a launch of `what` is refused, as a sentence.
fn refusal_of(what: &str) -> String {
    format!(
        "{what} would load a job into the account's own launchd, and this run did not ask for it: \
         set {VARIABLE}=1 where that account is a test account or a hosted runner's, and begin the \
         case with account_launchd::stands_down so that it stands down where the run did not ask"
    )
}

/// Refuses a launch of `what` where [`stands_down_given`] holds.
///
/// # Errors
///
/// The refusal, which names the variable and the head a case begins with.
pub fn require_given(value: Option<&OsStr>, macos: bool, what: &str) -> Result<(), String> {
    if stands_down_given(value, macos) {
        Err(refusal_of(what))
    } else {
        Ok(())
    }
}

/// Refuses a launch of `what` in a run that did not ask on a Mac. The function that starts a launch
/// calls this first.
///
/// # Panics
///
/// Panics with the refusal, naming the variable, when the run did not ask on a Mac.
pub fn require(what: &str) {
    if let Err(refusal) = require_given(
        std::env::var_os(VARIABLE).as_deref(),
        cfg!(target_os = "macos"),
        what,
    ) {
        panic!("{refusal}");
    }
}

/// Whether a `kr` command word makes a session or runs a workflow: `new`, its alias `n`, `workflow`.
fn makes_a_session(command_word: Option<&str>) -> bool {
    matches!(command_word, Some("new" | "n" | "workflow"))
}

/// The command word of `kr`'s arguments: the first that does not begin with `-`.
fn command_word<'a>(mut arguments: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    arguments.find(|argument| !argument.starts_with('-'))
}

/// Whether `program` run with `arguments` makes a session or runs a workflow: the program's stem is
/// `kr` and its command word is `new`, `n` or `workflow`.
#[must_use]
pub fn creates_a_session(program: &Path, arguments: &[&str]) -> bool {
    program.file_stem().and_then(OsStr::to_str) == Some("kr")
        && makes_a_session(command_word(arguments.iter().copied()))
}

/// Whether shell text runs `kr` to make a session: a word that is `kr` or ends in `/kr`, then, after
/// the words that begin with `-`, `new`, `n` or `workflow`.
#[must_use]
pub fn creates_in_text(command: &str) -> bool {
    let words: Vec<&str> = command.split_whitespace().collect();
    words.iter().enumerate().any(|(at, word)| {
        (*word == "kr" || word.ends_with("/kr"))
            && makes_a_session(command_word(words[at + 1..].iter().copied()))
    })
}

/// [`require`] for a launch of `program` with `arguments`, only where that makes a session.
pub fn require_for_command(what: &str, program: &Path, arguments: &[&str]) {
    if creates_a_session(program, arguments) {
        require(what);
    }
}

/// [`require`] for a launch of `kr` with `arguments`, only where that makes a session.
pub fn require_for_arguments(what: &str, arguments: &[&str]) {
    if makes_a_session(command_word(arguments.iter().copied())) {
        require(what);
    }
}

/// [`require`] for shell text, only where it runs `kr` to make a session.
pub fn require_for_text(what: &str, command: &str) {
    if creates_in_text(command) {
        require(what);
    }
}

#[cfg(test)]
mod tests {
    use super::{BATCH, Collected, POLL, Stream, WAITING_CHUNKS, sync_channel};

    /// The bytes of each chunk that the cases below put in a channel.
    const SIZE: usize = 10;

    /// A collection over a channel that already holds `waiting` chunks of [`SIZE`] bytes for the
    /// output stream, and keeps `limit` bytes of each stream. The case fills the channel first, so
    /// that what one call takes does not depend on how fast anything writes.
    fn collected_with(waiting: usize, limit: usize) -> Collected {
        let (readers, chunks) = sync_channel(WAITING_CHUNKS);
        for _ in 0..waiting {
            readers
                .send((Stream::Out, vec![b'x'; SIZE]))
                .expect("a channel with room for the chunk");
        }
        Collected {
            chunks,
            stdout: Vec::new(),
            stderr: Vec::new(),
            limit,
            dropped: (0, 0),
            open: true,
        }
    }

    /// One call of `take` handles one batch of the chunks that wait and leaves the rest for the
    /// next call, so that the caller looks at its deadline between the two.
    #[test]
    fn one_call_to_take_handles_a_batch_of_the_chunks_that_wait_and_leaves_the_rest() {
        let mut collected = collected_with(WAITING_CHUNKS, usize::MAX);
        collected.take(POLL);
        assert_eq!(collected.stdout.len(), BATCH * SIZE);
        collected.take(POLL);
        assert_eq!(collected.stdout.len(), WAITING_CHUNKS.min(2 * BATCH) * SIZE);
    }

    /// A stream keeps its first bytes up to the limit, in the middle of a chunk where the limit
    /// falls, and counts every byte after that as dropped.
    #[test]
    fn a_stream_keeps_its_first_bytes_up_to_the_limit_and_counts_the_rest_as_dropped() {
        let limit = SIZE + SIZE / 2;
        let mut collected = collected_with(3, limit);
        collected.take(POLL);
        assert_eq!(collected.stdout.len(), limit);
        assert_eq!(collected.dropped, (3 * SIZE - limit, 0));
        assert!(collected.stderr.is_empty());
    }
}
