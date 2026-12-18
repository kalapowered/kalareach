//! `kr setup`: the guided first run of a host.
//!
//! A run in a terminal first lists what it can do and asks once; then every step runs with no
//! question, each one skippable and each one reading what is already done, and what was turned off,
//! at its own time, so that a second run changes nothing. It runs as the
//! person's own user and never as root. Where a step needs one of this program's own commands, it
//! runs that command as a child, with one fixed argument list, through the [`steps::Surface`]
//! seam. The child is the `kr` of this very release, so that the command a step runs is the one
//! that the person started setup with, whatever an update has made current since. What the run
//! did is kept in `setup.json` in the state directory, and only where there is something new to
//! keep.

pub mod course;
mod login;
mod opening;
pub mod path;
pub mod plan;
pub mod start;
pub mod steps;
mod terminals;

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use kr_client::shown;
use kr_client::shown::Shown;
use kr_ipc::install::{Program, Running};
use kr_ipc::paths::HostPaths;
use kr_shell_integration::host::startup::HomeLayout;

use crate::cli::SetupArguments;
use crate::error::{CliError, Result};
use crate::output::{self, Asked, Document, Request};
use crate::report::Completion;
use crate::stdout_line;
use crate::terminal::ControllingTerminal;

use self::course::{Course, Go};
use self::opening::Opened;
use self::plan::{Loaded, Outcome, Plan, Record, Step, Wrote};
use self::steps::{Call, Environment, Host, Ran, Surface};

/// The prompt when setup gives the short command.
pub const OPENING_PROMPT: &str = opening::PROMPT;

/// The stop message that goes with the short command.
pub const OPENING_STOPPED: &str = opening::STOPPED;

/// How long one command of this program may run before setup ends it.
const COMMAND_BOUND: Duration = Duration::from_secs(120);

/// How long the install of a terminal profile may run before setup ends it. The install makes a
/// trial session before it makes the default, and that has bounds of its own (the create and the
/// close of the session, together `crate::trial::CREATE_BOUND` and `crate::trial::CLOSE_BOUND`); the
/// install also waits for the writers' lock and reads and writes the program's settings.
const TERMINAL_INSTALL_BOUND: Duration = Duration::from_secs(240);

const _: () = assert!(
    TERMINAL_INSTALL_BOUND.as_secs()
        >= crate::trial::CREATE_BOUND.as_secs() + crate::trial::CLOSE_BOUND.as_secs() + 60,
    "the install's bound must cover the trial session and its close with a margin"
);

/// How long the person may take over a command that setup runs attached to the terminal, such as
/// the pairing: the person answers it, so the bound is long, and it ends a child that outlasts it.
const ATTACHED_BOUND: Duration = Duration::from_secs(30 * 60);

/// How much of a command's answer setup keeps. A command that says more is read to its end and
/// the rest is dropped.
const OUTPUT_LIMIT: usize = 1 << 20;

/// How much of a read's errors setup keeps to find the one line that says why the read failed, and
/// how much of that line it gives back.
const READ_ERRORS_LIMIT: usize = 4096;
const ERROR_LINE_LIMIT: usize = 200;

/// How long a child that was asked to end has before it is ended without being asked.
const POLITE_WAIT: Duration = Duration::from_secs(1);

/// What setup spends after the bound of a command, at most, to end the command and to read what it
/// printed. The bound is the one deadline of the command: the wait for the child, the polite wait,
/// the end by force and the wait for its output all end by the deadline and this much more, so that
/// a command that is given ten minutes returns before those ten minutes and this much have passed.
const OVERRUN: Duration = Duration::from_secs(2);

/// How often a running child is looked at.
const LOOK: Duration = Duration::from_millis(50);

/// What came of keeping the record.
enum Recorded {
    /// There was nothing new to keep, or the record is a newer `kr`'s and stays as it is.
    Unchanged,
    /// The record was written; the words say what was done to the state directory, where
    /// anything was.
    Written(Option<Shown>),
    /// The record could not be written, and why.
    Failed(Shown),
}

/// Refuses to run as root, before the program is admitted to a store or anything else is read.
/// The words are the ones of the refusal that the run itself makes.
///
/// # Errors
///
/// Fails when this process runs as root.
pub fn refuse_root() -> Result<()> {
    if running_as_root() {
        Err(CliError::Usage(Shown::said(steps::ROOT_REFUSAL)))
    } else {
        Ok(())
    }
}

/// Whether a run that asks the person can do so: it needs the person's keys and the person's
/// screen, so it has a controlling terminal to read from and its output is a terminal.
const fn can_ask(has_controlling_terminal: bool, output_is_terminal: bool) -> bool {
    has_controlling_terminal && output_is_terminal
}

/// Refuses `--json` without `--yes`, from the arguments alone: a script cannot press Enter.
/// The entry calls it before a package manager's release is admitted to a store, and the run calls
/// it again, so that the words stay in one place.
///
/// # Errors
///
/// Fails when `json` is set and `arguments` do not say `--yes`.
pub fn refuse_json_without_yes(arguments: &SetupArguments, json: bool) -> Result<()> {
    if json && !arguments.yes {
        Err(CliError::Usage(Shown::said(
            "--json needs --yes: a script cannot press Enter",
        )))
    } else {
        Ok(())
    }
}

/// Runs `kr setup`.
///
/// # Errors
///
/// Fails where the arguments cannot be used, or where the run could not start. A run whose steps
/// failed says so and ends with a failure status.
pub async fn first_run(
    paths: &HostPaths,
    arguments: &SetupArguments,
    json: bool,
) -> Result<Completion> {
    let plan = Plan::new(&arguments.skip, arguments.yes).map_err(CliError::Usage)?;
    refuse_json_without_yes(arguments, json)?;
    if !arguments.yes
        && !can_ask(
            ControllingTerminal::open_device().is_ok(),
            output::is_terminal(),
        )
    {
        return Err(CliError::Usage(Shown::said(
            "setup waits for your Enter before it starts, so it needs a terminal: run it in one, or add --yes",
        )));
    }
    let running = kr_ipc::install::this_process()
        .map_err(|error| CliError::Other(crate::update::said(error)))?;
    own_programs_stand_beside(running)?;
    let host = discover(paths, running)?;
    let console = Console {
        program: running.own(Program::Kr),
        paths: paths.clone(),
        quiet: json,
        yes: arguments.yes,
    };
    let run = run_course(&host, &plan, &console, json);
    // The notice that follows a command reads and writes, so it follows a setup run only where the
    // run took a step.
    if run.took_a_step {
        crate::update_notice::setup_took_a_step();
    }
    Ok(run.completion)
}

/// How a run ended, and whether it took a step.
pub struct Run {
    /// How the run ended.
    pub completion: Completion,
    /// Whether a step of the run changed something or failed: the results say so, and the right to
    /// change does not. A run that took none changes nothing, and nothing follows it.
    pub took_a_step: bool,
}

/// Runs the steps of `plan` on `host` through `surface`, keeps the record of what was done, says
/// how the run ended (as a document under `json`) and gives the completion. A case calls it with a
/// stand-in, where it needs only the completion.
pub fn run_steps(host: &Host, plan: &Plan, surface: &dyn Surface, json: bool) -> Completion {
    run_course(host, plan, surface, json).completion
}

/// Runs the steps like [`run_steps`], and says whether the run took a step. The run of `kr setup`
/// calls it with the terminal and this program's own commands.
pub fn run_course(host: &Host, plan: &Plan, surface: &dyn Surface, json: bool) -> Run {
    // The course is chosen from the person's options and four facts of this computer: it runs no
    // command and reads no state, and the opening lists exactly the steps that it takes. A run in a
    // terminal lists them and asks once; a run that is refused says why in `execute`, and `--yes`
    // and `--json` take no prompt at all.
    let course = Course::of(host, plan);
    let mut told = false;
    if !json && !plan.yes() && host.refusal().is_none() {
        match opening::opening(host, surface, &course) {
            Opened::Stopped(message) => {
                surface.say(&Shown::said(message));
                return Run {
                    completion: Completion::Done,
                    took_a_step: false,
                };
            }
            Opened::Go { told: shown } => told = shown,
        }
    }
    // The record of earlier runs is read once, after the person's Enter.
    let mut notes = Vec::new();
    let read = Record::read(&host.state_root);
    match &read {
        Loaded::Newer(_) => notes.push(Shown::said(
            "the setup record was written by a newer kr, so this kr does not use or change it",
        )),
        Loaded::Large(reason) | Loaded::Damaged(reason) => notes.push(reason.clone()),
        Loaded::Absent | Loaded::Found(_) => {}
    }
    for note in &notes {
        surface.say(note);
    }
    let mut record = Record::start_from(&read);
    // The steps keep the record once before the sign-in, which can wait for ten minutes, and the
    // run keeps it again at its end. What the first keeping wrote is the baseline of the second.
    let mut early = None;
    let results = steps::execute(
        host,
        plan,
        &course,
        surface,
        &mut record,
        told,
        &mut |so_far, acted| {
            early = Some((so_far.clone(), so_far.keep(&read, &host.state_root, acted)));
        },
    );
    let refused = results
        .iter()
        .any(|(_, outcome)| matches!(outcome, Outcome::Refused(_)));
    // The run took a step where a step changed something or failed after it began: a run in which
    // every step found its work done, or had none, writes nothing and starts no notice.
    let took_a_step = plan::took_a_step(&results);
    let recorded = if refused {
        Recorded::Unchanged
    } else {
        let (baseline, earlier) = match early {
            Some((snapshot, Ok(Wrote::Written(note)))) => (Loaded::Found(snapshot), Some(note)),
            _ => (read, None),
        };
        match record.keep(&baseline, &host.state_root, plan::acted(&results)) {
            Ok(Wrote::Unchanged) => earlier.map_or(Recorded::Unchanged, Recorded::Written),
            Ok(Wrote::Written(note)) => Recorded::Written(note.or_else(|| earlier.flatten())),
            Err(reason) => Recorded::Failed(reason),
        }
    };
    if json {
        output::document(&report(&results, &recorded, &notes));
    } else {
        let interactive = (!plan.yes()).then_some(host);
        for line in closing_words(&results, &recorded, interactive) {
            output::say(&line);
        }
    }
    let failed = results
        .iter()
        .filter(|(_, outcome)| outcome.fails())
        .count();
    let completion = if failed == 0 && !matches!(recorded, Recorded::Failed(_)) {
        Completion::Done
    } else {
        Completion::Reported(CliError::Other(Shown::said(
            "setup did not finish every step",
        )))
    };
    Run {
        completion,
        took_a_step,
    }
}

/// Refuses a program that cannot run the host's own commands as its own release: outside a store
/// the child is the `kr` that stands beside this program, so this program has to be that `kr`,
/// and the programs of the host have to stand beside it.
fn own_programs_stand_beside(running: &Running) -> Result<()> {
    if running.store().is_some() {
        return Ok(());
    }
    let named_kr = kr_ipc::install::image_path()
        .ok()
        .and_then(|image| {
            image
                .file_name()
                .map(|name| name == Program::Kr.file_name().as_str())
        })
        .unwrap_or(false);
    if !named_kr {
        return Err(CliError::Usage(Shown::said(
            "setup runs the kr that stands beside this program, so it runs only as the program \
             named kr: run it by that name",
        )));
    }
    for program in [Program::Controller, Program::Worker] {
        if !running.own(program).is_file() {
            return Err(CliError::Usage(shown!(
                "{} is not beside this kr, and setup cannot start a host without it: run setup from \
                 a complete installation",
                program.name()
            )));
        }
    }
    Ok(())
}

/// Reads this machine and this account.
fn discover(paths: &HostPaths, running: &Running) -> Result<Host> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
        .ok_or_else(|| {
            CliError::Other(Shown::said(
                "HOME is not set to an absolute path, so setup cannot tell whose files to use",
            ))
        })?;
    let shell = std::env::var_os("SHELL")
        .map(PathBuf::from)
        .and_then(|shell| {
            shell
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
        });
    let search_path = std::env::var_os("PATH")
        .map(|variable| std::env::split_paths(&variable).collect())
        .unwrap_or_default();
    let system = std::env::consts::OS;
    Ok(Host {
        layout: HomeLayout {
            home: home.clone(),
            ..HomeLayout::from_environment()
        },
        home,
        shell,
        search_path,
        kr_directory: stable_directory(running),
        in_store: running.store().is_some(),
        state_root: paths.state_root().to_path_buf(),
        root: running_as_root(),
        macos: system == "macos",
        supported: system == "macos" || system == "linux",
        in_session: std::env::var_os("KR_SESSION").is_some()
            || std::env::var_os("KR_ATTACHMENT").is_some(),
        machine: start::Machine::read(),
        telling: crate::update_notice::telling(),
    })
}

/// The directory of the `kr` that stays after an update: the store's `current/bin`, or, for a
/// program that is not part of a store, the directory it runs from.
fn stable_directory(running: &Running) -> PathBuf {
    running
        .stable(Program::Kr)
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default()
}

/// Whether this process runs as root.
#[cfg(unix)]
fn running_as_root() -> bool {
    rustix::process::geteuid().is_root()
}

/// Whether this process runs as root: no system but a Unix one has a root to run as.
#[cfg(not(unix))]
fn running_as_root() -> bool {
    false
}

/// End with the next step or the commands for unfinished work.
fn closing_words(
    results: &[(Step, Outcome)],
    recorded: &Recorded,
    interactive: Option<&Host>,
) -> Vec<Shown> {
    let refused = results
        .iter()
        .any(|(_, outcome)| matches!(outcome, Outcome::Refused(_)));
    if refused {
        return Vec::new();
    }
    let mut words = vec![Shown::said("")];
    // What could not be kept is said before anything that says the run is done.
    let unrecorded = if let Recorded::Failed(reason) = recorded {
        words.push(reason.clone());
        true
    } else {
        false
    };
    if let Recorded::Written(Some(note)) = recorded {
        words.push(note.clone());
    }
    let unfinished = results.iter().any(|(_, outcome)| outcome.unfinished());
    let next = plan::next_commands(results);
    if !next.is_empty() {
        words.push(Shown::said("Not done yet. Run:"));
        words.extend(next);
    } else if !unfinished && !unrecorded {
        let path = results
            .iter()
            .find_map(|(step, outcome)| (*step == Step::Path).then_some(outcome));
        // A window that opens as a session needs no typed command, and a session refuses a bare kr.
        let windows = results
            .iter()
            .any(|(step, outcome)| *step == Step::Terminals && outcome.holds());
        words.push(Shown::said(match path {
            _ if windows => "KalaReach is ready. Open a new terminal window to start a session.",
            // The path step gives this advice only when it writes the profile.
            Some(Outcome::AlreadyDone)
                if interactive.is_some_and(|host| host.on_path("kr").is_none()) =>
            {
                "KalaReach is ready. In a new terminal, type kr to start a session."
            }
            Some(outcome) if outcome.holds() => "KalaReach is ready. Type kr to start a session.",
            _ => "KalaReach is ready.",
        }));
    }
    words
}

/// The run as a document for a script.
fn report(results: &[(Step, Outcome)], recorded: &Recorded, notes: &[Shown]) -> Document {
    let kept = !matches!(recorded, Recorded::Failed(_));
    let ok = kept && results.iter().all(|(_, outcome)| !outcome.fails());
    let mut document = Document::new().with("ok", ok).with(
        "steps",
        results
            .iter()
            .map(|(step, outcome)| {
                let mut document = Document::new()
                    .with("step", step.id())
                    .with("outcome", outcome.word());
                if let Some(detail) = outcome.entry() {
                    document.set("detail", detail.clone());
                }
                document
            })
            .collect::<Vec<_>>(),
    );
    let mut record = Document::new().with("written", matches!(recorded, Recorded::Written(_)));
    match recorded {
        Recorded::Failed(reason) => record.set("failure", reason.clone()),
        Recorded::Written(Some(note)) => record.set("note", note.clone()),
        _ => {}
    }
    document.set("record", record);
    if !notes.is_empty() {
        document.set(
            "notes",
            notes
                .iter()
                .map(|note| Document::new().with("note", note.clone()))
                .collect::<Vec<_>>(),
        );
    }
    document
}

/// The terminal and this program's own commands.
struct Console {
    program: PathBuf,
    /// Where the installation's identity file stands.
    paths: HostPaths,
    quiet: bool,
    /// The run is `--yes` or `--json`: the commands it runs write their own summary lines.
    yes: bool,
}

impl Surface for Console {
    fn say(&self, line: &Shown) {
        if !self.quiet {
            output::say(line);
        }
    }

    fn told(&self, lines: &[Shown]) -> bool {
        if self.quiet {
            return false;
        }
        for line in lines {
            output::say(line);
        }
        output::unwritten_output().is_none()
    }

    fn invoke(&self, call: &Call) -> Ran {
        self.invoke_within(call, COMMAND_BOUND)
    }

    fn invoke_within(&self, call: &Call, within: Duration) -> Ran {
        run_own_program(
            &self.program,
            call,
            Streams::Captured,
            self.quiet,
            within.min(COMMAND_BOUND),
        )
        .0
    }

    fn act(&self, call: &Call) -> Ran {
        // At a terminal what the command prints is held back, and setup's own short line says what
        // was done; `--yes` and `--json` keep what the command writes. A command that prints a
        // document is held in every run: its step reads it.
        let streams = if self.yes && !call.prints_a_document() {
            Streams::Summary
        } else {
            Streams::Held
        };
        run_own_program(&self.program, call, streams, self.quiet, call.bound()).0
    }

    fn show(&self, printed: &[u8]) {
        if self.quiet {
            return;
        }
        for line in String::from_utf8_lossy(printed).lines() {
            if !line.trim().is_empty() {
                output::line(&stdout_line!("{}", Asked::text(Request::Setup, line)));
            }
        }
    }

    fn ask(&self, prompt: &Shown) -> Option<String> {
        // The line comes from the controlling terminal itself, never from a terminal that was given
        // as standard input, and what was typed before the prompt, such as keys pressed while the
        // installer ran, is thrown away first. The terminal's modes stay as they are, so an
        // interrupt ends the run as it ends any command.
        let terminal = ControllingTerminal::open_device().ok()?;
        terminal.discard_input().ok()?;
        output::say(prompt);
        whole_line(&mut std::io::BufReader::new(terminal.handle()))
    }

    fn identity(&self) -> Environment {
        // Reading the recorded identity creates nothing: the commands that read the host's state
        // make the identity where there is none.
        match self.paths.recorded_environment_id() {
            Ok(Some(_)) => Environment::Recorded,
            Ok(None) => Environment::Absent,
            Err(error) => Environment::Unreadable(Shown::ipc(&error)),
        }
    }

    fn now(&self) -> Instant {
        Instant::now()
    }

    fn wait(&self, time: Duration) {
        std::thread::sleep(time);
    }

    fn attach(&self, call: &Call, _go: Go) -> Option<i32> {
        let (ran, code) = run_own_program(
            &self.program,
            call,
            Streams::Attached,
            false,
            ATTACHED_BOUND,
        );
        // An attached command writes on the terminal itself, so what is left to say is why it did
        // not start.
        self.show(&ran.errors);
        code
    }
}

/// The next line of `input` without its line ending, only where it is a whole line: one that ends
/// with a line feed. Text that is followed by the end of the input, with no line feed, and a read
/// error are no line, so they are no answer.
fn whole_line(input: &mut impl std::io::BufRead) -> Option<String> {
    let mut line = String::new();
    match input.read_line(&mut line) {
        Ok(count) if count > 0 && line.ends_with('\n') => {
            line.pop();
            if line.ends_with('\r') {
                line.pop();
            }
            Some(line)
        }
        _ => None,
    }
}

/// How the streams of a child are set.
#[derive(Clone, Copy)]
enum Streams {
    /// Input closed, output piped and kept up to a bound, errors piped and read for their first
    /// line, which is given back only where the command did not succeed.
    Captured,
    /// Input closed, output and errors on the terminal, where the person reads the command's own
    /// summary lines (and nowhere, for a script that reads a document).
    Summary,
    /// Input closed, output and errors piped apart, each kept up to a bound and given back: nothing
    /// is shown unless the caller shows it.
    Held,
    /// Input, output and errors are the terminal's own.
    Attached,
}

/// What an attached command reads: the controlling terminal that setup's own Enter is read from,
/// whatever this process's standard input is, so that the pairing that setup starts reads the same
/// terminal as the opening does. Where no such terminal can be opened the command gets standard
/// input as it is.
fn attached_input() -> Stdio {
    ControllingTerminal::open_device()
        .ok()
        .and_then(|terminal| terminal.handle().try_clone().ok())
        .map_or_else(Stdio::inherit, Stdio::from)
}

/// Runs this release's own `kr` with the fixed arguments of `call`, and ends it when it does not
/// finish within `bound`: first with a request to end, then without one. It gives what the command
/// came to, and the code it exited with where it ended on its own. `bound` is one deadline for the
/// whole run: the wait for the child, its end and the wait for its output are all over by `bound`
/// and [`OVERRUN`] after the start.
///
/// A command that comes to no success says why in `errors`: the system's own reason where it could
/// not start, and where a reader of its streams could not be made, and what the command wrote on
/// its errors (all of it for a held command, its first line for a read). A reader thread that
/// started stays until its pipe closes, and a program that the command started can hold the pipe
/// open: the run does not wait for such a thread past its deadline and [`OVERRUN`], and the thread
/// goes with the process at the latest.
fn run_own_program(
    program: &Path,
    call: &Call,
    streams: Streams,
    quiet: bool,
    bound: Duration,
) -> (Ran, Option<i32>) {
    let deadline = Instant::now() + bound;
    let on_terminal = || {
        if quiet {
            Stdio::null()
        } else {
            Stdio::inherit()
        }
    };
    let mut command = std::process::Command::new(program);
    command.args(call.arguments());
    match streams {
        Streams::Captured => {
            command
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
        }
        Streams::Summary => {
            command
                .stdin(Stdio::null())
                .stdout(on_terminal())
                .stderr(on_terminal());
        }
        // A held command's output and errors are two pipes: the output alone is its document.
        Streams::Held => {
            command
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
        }
        Streams::Attached => {
            command
                .stdin(attached_input())
                .stdout(Stdio::inherit())
                .stderr(Stdio::inherit());
        }
    }
    let spawned = command.spawn();
    // The command holds the pipe's write ends: they close here, so that the pipe ends with the child.
    drop(command);
    let mut child = match spawned {
        Ok(child) => child,
        Err(reason) => return (failed_to_start(call, &reason), None),
    };
    // A stream that was not piped has no reader: a held command's errors are the one that is piped
    // beside the output. A reader that cannot be made is no stream that was not piped: it is a
    // failure of the run.
    let errors_limit = if matches!(streams, Streams::Captured) {
        READ_ERRORS_LIMIT
    } else {
        OUTPUT_LIMIT
    };
    let output = Reader::of(child.stdout.take(), OUTPUT_LIMIT, "setup answer");
    let errors = Reader::of(child.stderr.take(), errors_limit, "setup errors");
    let status = settle(child, deadline, POLITE_WAIT, quiet, call);
    // A program that the child started can hold its pipe open: the readers are not waited for after
    // the child was ended at its limit, and only for a short time, both together, after it ended on
    // its own, and never past the deadline and [`OVERRUN`]. An answer whose pipe did not end in that
    // time may be the front of the answer only, and that is a failure, never a done.
    let wait = if status.is_some() {
        crate::child_output::GRACE.min(stop_of(deadline).saturating_duration_since(Instant::now()))
    } else {
        Duration::ZERO
    };
    let ran = gathered(
        status,
        output,
        errors,
        wait,
        matches!(streams, Streams::Captured),
        call,
    );
    (ran, status.and_then(|status| status.code()))
}

/// What a command that could not be started came to: a failure that says the system's reason.
fn failed_to_start(call: &Call, reason: &std::io::Error) -> Ran {
    Ran {
        ok: false,
        output: Vec::new(),
        errors: format!("could not start `{}`: {reason}", call.retry()).into_bytes(),
    }
}

/// The reader of one stream of a child.
enum Reader {
    /// The stream was not piped: there is nothing to read.
    Absent,
    /// The thread that reads the stream could not be started, and the system says why. The pipe
    /// closed with the thread that was to read it.
    Failed(std::io::Error),
    /// The stream is read on a thread of its own.
    Running(crate::child_output::Collected),
}

/// What a reader gave.
struct Taken {
    bytes: Vec<u8>,
    /// Whether the pipe ended within the wait: where it did not, `bytes` may be the front only.
    complete: bool,
    /// The sentence that says why the stream could not be read, where it could not.
    reason: Option<String>,
}

impl Reader {
    /// Starts reading `pipe`, where there is one, keeping at most `limit` bytes.
    fn of<P: std::io::Read + Send + 'static>(pipe: Option<P>, limit: usize, name: &str) -> Self {
        match pipe {
            None => Self::Absent,
            Some(pipe) => match crate::child_output::collect(pipe, limit, name) {
                Ok(reader) => Self::Running(reader),
                Err(reason) => Self::Failed(reason),
            },
        }
    }

    /// What the reader gave: at the latest at `until`.
    fn take(self, until: Instant, call: &Call) -> Taken {
        match self {
            Self::Absent => Taken {
                bytes: Vec::new(),
                complete: true,
                reason: None,
            },
            Self::Failed(reason) => Taken {
                bytes: Vec::new(),
                complete: false,
                reason: Some(format!(
                    "could not read what `{}` printed: {reason}",
                    call.retry()
                )),
            },
            Self::Running(reader) => {
                let answer = reader.finish(until.saturating_duration_since(Instant::now()));
                Taken {
                    bytes: answer.bytes,
                    complete: answer.complete,
                    reason: None,
                }
            }
        }
    }
}

/// The first line of `bytes` that has text in it, at most [`ERROR_LINE_LIMIT`] characters of it.
fn first_line(bytes: &[u8]) -> Option<String> {
    String::from_utf8_lossy(bytes)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| line.chars().take(ERROR_LINE_LIMIT).collect())
}

/// What a command came to, from how it ended and what its two readers give within `wait` (both
/// together). A command is a success only where it ended with success, its output ended within the
/// wait, and both readers could be made. What a command wrote on its errors says why it failed; it
/// is shown, never read as an answer, so a pipe that did not end only leaves the front of it. A
/// read (`read`) gives the first line of its errors, and only where it did not succeed; any other
/// command gives all that it kept. The sentences of a reader that could not be made come first.
fn gathered(
    status: Option<std::process::ExitStatus>,
    output: Reader,
    errors: Reader,
    wait: Duration,
    read: bool,
    call: &Call,
) -> Ran {
    let until = Instant::now() + wait;
    let output = output.take(until, call);
    let errors = errors.take(until, call);
    let readable = output.reason.is_none() && errors.reason.is_none();
    let ok = status.is_some_and(|status| status.success()) && output.complete && readable;
    let mut said = Vec::new();
    for reason in [&output.reason, &errors.reason].into_iter().flatten() {
        said.extend_from_slice(reason.as_bytes());
        said.push(b'\n');
    }
    if !read {
        said.extend_from_slice(&errors.bytes);
    } else if !ok && let Some(line) = first_line(&errors.bytes) {
        said.extend_from_slice(line.as_bytes());
    }
    Ran {
        ok,
        output: output.bytes,
        errors: said,
    }
}

/// The last moment of a command whose deadline is `deadline`: the deadline and [`OVERRUN`] after it.
fn stop_of(deadline: Instant) -> Instant {
    deadline + OVERRUN
}

/// Ends a child that outlasted its deadline: asks it to end, waits `polite` at most (the run passes
/// [`POLITE_WAIT`]) and never past `stop`, and then ends it, waiting for that end no longer than
/// `stop` either. It acts on that one child, by its own handle and number, and only one that
/// nothing has waited for yet. Where a wait fails, the child may be collected already and its number
/// may be another process's, so nothing more is sent to it. It says whether the child is still
/// there, and not collected, after all of that.
fn end_child(child: &mut impl Outlasting, polite: Duration, stop: Instant) -> bool {
    if !still_ours(&child.look()) {
        return false;
    }
    child.ask_to_end();
    let until = (Instant::now() + polite).min(stop);
    while Instant::now() < until {
        match child.look() {
            Ok(None) => {
                std::thread::sleep(LOOK.min(until.saturating_duration_since(Instant::now())))
            }
            _ => return false,
        }
    }
    // The last look shows whether the child ended in the meantime: only a child that this look
    // finds not collected and still running is sent the hard end.
    still_ours(&child.look()) && child.end_by_force(stop)
}

/// How the wait for a child came to its end.
enum Waited {
    /// The child ended on its own, with this status.
    Ended(std::process::ExitStatus),
    /// The child was ended by the run and is collected, or the wait failed, so that the child counts
    /// as ended and nothing more is done to it.
    Over,
    /// The child is still there after the end by force, and not collected.
    Left,
}

/// Waits for `child` until `deadline`, and ends it then (see [`end_child`]), all of it over by
/// [`OVERRUN`] after the deadline.
fn wait_within(
    child: &mut impl Outlasting,
    deadline: Instant,
    polite: Duration,
    quiet: bool,
    call: &Call,
) -> Waited {
    loop {
        match child.look() {
            Ok(Some(status)) => return Waited::Ended(status),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(LOOK.min(deadline.saturating_duration_since(Instant::now())));
            }
            Ok(None) => {
                return if end_child(child, polite, stop_of(deadline)) {
                    Waited::Left
                } else {
                    Waited::Over
                };
            }
            // The wait failed, so the child may be collected already, and its number may belong to
            // another process now: it counts as ended, and nothing is sent to it.
            Err(_) => {
                if !quiet {
                    output::say(&shown!(
                        "   could not wait for `{}`, so setup treats it as ended and sends it no signal",
                        call.retry()
                    ));
                }
                return Waited::Over;
            }
        }
    }
}

/// Waits for `child` as [`wait_within`] does, and gives the status where it ended on its own, and
/// nothing where it was ended or the wait failed. A child that is still there after the end by force
/// goes to a thread of its own (see [`collect_later`]): setup does not wait for it.
fn settle<C: Outlasting + Send + 'static>(
    mut child: C,
    deadline: Instant,
    polite: Duration,
    quiet: bool,
    call: &Call,
) -> Option<std::process::ExitStatus> {
    match wait_within(&mut child, deadline, polite, quiet, call) {
        Waited::Ended(status) => Some(status),
        Waited::Over => None,
        Waited::Left => {
            collect_later(child);
            None
        }
    }
}

/// Gives a child that outlived the end by force to a thread of its own, which waits for it and so
/// collects it whenever it ends. Nothing waits for that thread: setup goes on, and the thread goes
/// with the process at the latest. Where the thread cannot be started the child is left as it is,
/// and the system collects it when this process ends.
fn collect_later(mut child: impl Outlasting + Send + 'static) {
    let _ = std::thread::Builder::new()
        .name("setup child collector".to_owned())
        .spawn(move || child.collect_when_ended());
}

/// What setup does to a child that outlasts its bound: look at it without waiting, ask it to end,
/// end it, and, where it is still there after that, wait for it on a thread that nobody waits for.
/// Everything setup sends to a child goes through the first three, so that a case can record what is
/// sent. The real child is a [`std::process::Child`]; a case passes a recorder that sends nothing.
trait Outlasting {
    /// What a wait that does not block says: the child still runs, it ended, or the wait failed.
    fn look(&mut self) -> std::io::Result<Option<std::process::ExitStatus>>;
    /// The polite request to end, sent to the child's own process number only.
    fn ask_to_end(&mut self);
    /// The end by force, and the wait until the child is gone: no longer than until `stop`. It says
    /// whether the child is still there, and not collected, at `stop`.
    fn end_by_force(&mut self, stop: Instant) -> bool;
    /// Waits for the child with no bound, and so collects it. Only a thread that nobody waits for
    /// calls it.
    fn collect_when_ended(&mut self);
}

impl Outlasting for std::process::Child {
    fn look(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        self.try_wait()
    }

    #[cfg(unix)]
    fn ask_to_end(&mut self) {
        // By the child's own process number and only while it has not been waited for, so that the
        // number cannot belong to another process.
        if let Some(number) = signalled_number(self.id())
            && let Some(pid) = rustix::process::Pid::from_raw(number)
        {
            let _ = rustix::process::kill_process(pid, rustix::process::Signal::TERM);
        }
    }

    /// A system without signals has no request to end: the child is ended without one.
    #[cfg(not(unix))]
    fn ask_to_end(&mut self) {}

    fn end_by_force(&mut self, stop: Instant) -> bool {
        let _ = self.kill();
        // The end of a killed child is looked for until `stop` and no longer. A child that is still
        // there then is collected later, by a thread of its own (see [`collect_later`]).
        while matches!(self.try_wait(), Ok(None)) && Instant::now() < stop {
            std::thread::sleep(LOOK);
        }
        matches!(self.try_wait(), Ok(None))
    }

    fn collect_when_ended(&mut self) {
        let _ = self.wait();
    }
}

/// Whether what a wait said lets a signal go to the child's number: only a child that is not
/// collected and still runs. A wait that failed, or a child that ended, says nothing about whose
/// the number is.
fn still_ours(wait: &std::io::Result<Option<std::process::ExitStatus>>) -> bool {
    matches!(wait, Ok(None))
}

/// The process number that a signal may go to: above 1, and inside the signed range. 0 and negative
/// numbers address groups, and 1 is the first process of the system.
#[cfg(unix)]
fn signalled_number(id: u32) -> Option<i32> {
    i32::try_from(id).ok().filter(|number| *number > 1)
}

/// The answers that the real reader takes, read from byte slices.
#[cfg(test)]
mod reading {
    use super::{can_ask, whole_line};

    #[test]
    fn a_run_that_asks_needs_a_controlling_terminal_and_a_terminal_for_its_output() {
        assert!(can_ask(true, true));
        assert!(
            !can_ask(true, false),
            "output that goes to a file or a pipe"
        );
        assert!(
            !can_ask(false, true),
            "no controlling terminal to read the person's keys from"
        );
        assert!(!can_ask(false, false));
    }

    #[test]
    fn only_a_whole_line_is_a_line() {
        assert_eq!(whole_line(&mut "y\n".as_bytes()).as_deref(), Some("y"));
        assert_eq!(whole_line(&mut "\n".as_bytes()).as_deref(), Some(""));
        assert_eq!(whole_line(&mut "y\r\n".as_bytes()).as_deref(), Some("y"));
        assert_eq!(whole_line(&mut "\r\n".as_bytes()).as_deref(), Some(""));
        assert_eq!(whole_line(&mut "y".as_bytes()), None);
        assert_eq!(whole_line(&mut " ".as_bytes()), None);
        assert_eq!(whole_line(&mut "".as_bytes()), None);
        assert_eq!(whole_line(&mut [0xff_u8, b'\n'].as_slice()), None);
    }

    #[test]
    fn json_without_yes_is_refused_from_the_arguments_alone() {
        let ask = crate::cli::SetupArguments {
            skip: Vec::new(),
            yes: false,
        };
        let refused = super::refuse_json_without_yes(&ask, true).expect_err("refused");
        assert!(
            refused.to_string().contains("--json needs --yes"),
            "{refused}"
        );
        assert!(super::refuse_json_without_yes(&ask, false).is_ok());
        let yes = crate::cli::SetupArguments {
            skip: Vec::new(),
            yes: true,
        };
        assert!(super::refuse_json_without_yes(&yes, true).is_ok());
    }
}

/// What a run says at its end, in words and as the document for a script.
#[cfg(test)]
mod closing {
    use kr_client::shown::Shown;

    use super::plan::Words;
    use super::{Outcome, Recorded, Step, closing_words, report};

    /// The words of a run that kept its record, one string for each line.
    fn said(results: &[(Step, Outcome)]) -> Vec<String> {
        closing_words(results, &Recorded::Unchanged, None)
            .iter()
            .map(|line| line.as_str().to_owned())
            .collect()
    }

    /// A run that is ready ends with the one thing to do next, and says nothing of a phone, a new
    /// terminal, a finished setup or where the choices can be changed.
    #[test]
    fn a_run_that_is_ready_ends_by_telling_the_person_to_type_kr() {
        for pair in [Outcome::Skipped, Outcome::Done] {
            let results = vec![(Step::Path, Outcome::Done), (Step::Pair, pair)];
            assert_eq!(
                said(&results),
                ["", "KalaReach is ready. Type kr to start a session."]
            );
        }
    }

    /// A run whose sign-in or pairing is not done is not ready: the closing is the list of what to
    /// run, made from the commands that the outcomes carry, once each.
    #[test]
    fn a_sign_in_and_a_pairing_that_are_not_done_take_ready_away_and_are_listed() {
        let results = vec![
            (Step::Check, Outcome::Done),
            (
                Step::Account,
                Outcome::Pending(Words::naming(
                    kr_client::shown!("run `{}` later", "kr account sign-in"),
                    ["kr account sign-in"],
                )),
            ),
            (
                Step::Pair,
                Outcome::Pending(Words::naming(
                    kr_client::shown!("run `{}` later", "kr pair"),
                    ["kr pair"],
                )),
            ),
        ];
        assert_eq!(
            said(&results),
            ["", "Not done yet. Run:", "kr account sign-in", "kr pair"]
        );
    }

    /// Steps that wait for the host share ONE entry, the host's restart and then the setup again,
    /// and a command that several steps share stands once. A skipped step has no entry.
    #[test]
    fn the_steps_that_wait_for_the_host_share_one_entry_and_a_skipped_step_has_none() {
        let waits = || Outcome::Blocked(Words::host_waiting());
        let results = vec![
            (Step::Power, waits()),
            (Step::Agents, waits()),
            (Step::Account, waits()),
            (Step::Pair, Outcome::Skipped),
        ];
        let said = said(&results);
        assert_eq!(
            said[said.len() - 3..],
            ["Not done yet. Run:", "kr host restart", "kr setup"]
        );
        assert!(
            said.iter().all(|line| !line.contains("is ready")),
            "{said:?}"
        );
    }

    /// A step that could not read its state, or is not done, takes 'ready' away; a step that was
    /// skipped, kept, left off, not applicable or done by hand (setup can never see that fix) never
    /// does.
    #[test]
    fn only_a_step_that_is_not_done_or_could_not_read_takes_ready_away() {
        for step in [
            Outcome::Pending(Words::plain(Shown::said("later"))),
            Outcome::CouldNotRead(Words::plain(Shown::said("why"))),
        ] {
            let said = said(&[(Step::Check, Outcome::Done), (Step::Power, step)]);
            assert!(
                said.iter().all(|line| !line.contains("is ready")),
                "{said:?}"
            );
        }
        for step in [
            Outcome::Skipped,
            Outcome::Kept,
            Outcome::LeftOff(Words::plain(Shown::said("off"))),
            Outcome::ByHand(Words::plain(Shown::said("put it on your path yourself"))),
            Outcome::NotNeeded,
            Outcome::AlreadyDone,
        ] {
            let said = said(&[(Step::Check, Outcome::Done), (Step::Power, step)]);
            assert!(
                said.iter().any(|line| line.contains("is ready")),
                "{said:?}"
            );
            assert!(
                said.iter().all(|line| !line.contains("Not done yet")),
                "{said:?}"
            );
        }
    }

    /// A run that made each new window a session says so in place of the advice to type kr.
    #[test]
    fn a_run_whose_windows_are_sessions_tells_the_person_to_open_a_window() {
        for terminals in [Outcome::Done, Outcome::AlreadyDone] {
            let said = said(&[
                (Step::Check, Outcome::Done),
                (Step::Path, Outcome::Done),
                (Step::Terminals, terminals),
            ]);
            assert_eq!(
                said,
                [
                    "",
                    "KalaReach is ready. Open a new terminal window to start a session."
                ]
            );
        }
        for terminals in [Outcome::Kept, Outcome::NotNeeded, Outcome::Declined] {
            let said = said(&[
                (Step::Check, Outcome::Done),
                (Step::Path, Outcome::Done),
                (Step::Terminals, terminals),
            ]);
            assert_eq!(
                said,
                ["", "KalaReach is ready. Type kr to start a session."]
            );
        }
    }

    #[test]
    fn the_closing_suggests_typing_kr_only_when_the_path_is_ready() {
        for path in [
            Outcome::ByHand(Words::plain(Shown::said("put it on your path yourself"))),
            Outcome::Skipped,
            Outcome::Declined,
            Outcome::LeftOff(Words::plain(Shown::said("off"))),
            Outcome::LeftOff(Words::plain(Shown::said("one file off")).after_a_change()),
        ] {
            let words = said(&[(Step::Check, Outcome::Done), (Step::Path, path)]);
            assert_eq!(words, ["", "KalaReach is ready."]);
        }
        for path in [Outcome::Done, Outcome::AlreadyDone] {
            let said = said(&[(Step::Check, Outcome::Done), (Step::Path, path)]);
            assert_eq!(
                said,
                ["", "KalaReach is ready. Type kr to start a session."]
            );
        }
    }

    /// A left-off line that says what is wrong with the service definition's file takes ready away
    /// and lists `kr host startup` once, with the mark of the start choice and without it.
    #[test]
    fn a_left_off_line_that_says_the_definition_takes_ready_away_and_lists_the_startup_command_once()
     {
        let says_it =
            || Outcome::LeftOff(Words::plain(Shown::said("changed")).about_the_definition());
        for start in [Outcome::AlreadyDone, Outcome::LeftToBoot] {
            let said = said(&[
                (Step::Check, Outcome::Done),
                (Step::Startup, start),
                (Step::Boot, says_it()),
                (Step::Linger, says_it()),
            ]);
            assert_eq!(said, ["", "Not done yet. Run:", "kr host startup"]);
        }
        let silent = Outcome::LeftOff(Words::plain(Shown::said("off")));
        let said = said(&[(Step::Check, Outcome::Done), (Step::Boot, silent)]);
        assert_eq!(said, ["", "KalaReach is ready."]);
    }

    /// A run that has a step that failed, or that could not finish, says what is left and does not
    /// say that it is ready.
    #[test]
    fn a_run_that_is_not_ready_does_not_say_so() {
        for step in [
            Outcome::Failed(Words::plain(Shown::said("it failed"))),
            Outcome::Pending(Words::plain(Shown::said("later"))),
        ] {
            let said = said(&[(Step::Check, Outcome::Done), (Step::Start, step)]);
            assert!(
                said.iter().all(|line| !line.contains("is ready")),
                "{said:?}"
            );
            assert!(
                said.iter().all(|line| !line.contains("kr setup --help")),
                "{said:?}"
            );
        }
    }

    /// A mark that no boot result ends takes ready away and lists `kr host startup` once.
    #[test]
    fn a_mark_that_no_boot_result_ends_takes_ready_away_and_lists_the_startup_command_once() {
        let marked = |boot: Outcome| {
            vec![
                (Step::Check, Outcome::Done),
                (Step::Startup, Outcome::LeftToBoot),
                (Step::Boot, boot),
            ]
        };
        for boot in [Outcome::Done, Outcome::AlreadyDone] {
            let results = marked(boot);
            assert!(!super::plan::definition_unreported(&results));
            assert_eq!(said(&results), ["", "KalaReach is ready."]);
        }
        let reports = Outcome::Pending(Words::plain(Shown::said("by hand")).about_the_definition());
        assert!(!super::plan::definition_unreported(&marked(reports)));
        for boot in [
            Outcome::Skipped,
            Outcome::Declined,
            Outcome::NotNeeded,
            Outcome::LeftOff(Words::plain(Shown::said("off"))),
            Outcome::CouldNotRead(Words::plain(Shown::said("why"))),
            Outcome::Blocked(Words::host_waiting()),
            Outcome::Failed(Words::plain(Shown::said("it failed"))),
            Outcome::Pending(Words::plain(Shown::said("later"))),
        ] {
            let results = marked(boot);
            assert!(super::plan::definition_unreported(&results));
            let said = said(&results);
            assert!(
                said.iter().all(|line| !line.contains("is ready")),
                "{said:?}"
            );
            assert_eq!(said[1], "Not done yet. Run:", "{said:?}");
            assert_eq!(
                said.iter()
                    .filter(|line| *line == "kr host startup")
                    .count(),
                1,
                "{said:?}"
            );
        }
    }

    /// The path by hand says `by hand`, and only an unfinished step says `not done yet`.
    #[test]
    fn the_path_by_hand_has_a_word_of_its_own_and_not_done_yet_is_for_an_unfinished_step() {
        let words = || Words::plain(Shown::said("put it on your path yourself"));
        let results = vec![
            (Step::Check, Outcome::Done),
            (Step::Path, Outcome::ByHand(words())),
        ];
        let document = report(&results, &Recorded::Unchanged, &[]).json();
        assert_eq!(document["steps"][1]["outcome"], "by hand");
        for outcome in [
            Outcome::ByHand(words()),
            Outcome::Pending(words()),
            Outcome::Blocked(words()),
        ] {
            assert_eq!(
                outcome.word() == "not done yet",
                outcome.unfinished(),
                "{outcome:?}"
            );
        }
    }

    /// A step that went on in part beside an act that failed fails the run, whatever its word, and
    /// its entry in the document says which act failed.
    #[test]
    fn a_step_that_went_on_in_part_beside_a_failed_act_makes_the_run_not_ok_and_says_which() {
        let words = Words::of_lines(None, Vec::new())
            .after_a_failure(Shown::said("the install failed for Codex"));
        let results = vec![
            (Step::Check, Outcome::Done),
            (Step::Agents, Outcome::PartlyDone(words)),
        ];
        let document = report(&results, &Recorded::Unchanged, &[]).json();
        assert_eq!(document["ok"], false);
        assert_eq!(document["steps"][1]["outcome"], "partly done");
        assert_eq!(
            document["steps"][1]["detail"],
            "the install failed for Codex"
        );
    }

    #[test]
    fn a_record_that_could_not_be_written_is_in_the_document_and_the_run_is_not_ok() {
        let results = vec![(Step::Check, Outcome::Done)];
        let failure = Shown::said("the record could not be written");
        let document = report(&results, &Recorded::Failed(failure), &[]).json();
        assert_eq!(document["ok"], false);
        assert_eq!(document["record"]["written"], false);
        assert_eq!(
            document["record"]["failure"],
            "the record could not be written"
        );
    }
}

/// The polite end of a child that outlasts its bound. Each case starts a child of its own from an
/// absolute path, signals only that child, and waits within a bound.
#[cfg(all(test, unix))]
mod tests {
    use std::io::BufRead as _;
    use std::os::unix::process::ExitStatusExt as _;
    use std::process::{Child, Command, ExitStatus, Stdio};

    use super::{
        Call, Duration, ERROR_LINE_LIMIT, Instant, LOOK, OVERRUN, Outlasting, POLITE_WAIT, Reader,
        Streams, Waited, end_child, gathered, run_own_program, settle, signalled_number,
        still_ours, wait_within,
    };

    /// How long a case waits for its child to say `ready`.
    const READY_BOUND: Duration = Duration::from_secs(20);

    /// A stop far enough away that a case which is not about it never meets it.
    fn far() -> Instant {
        Instant::now() + Duration::from_secs(120)
    }

    /// A shell of the case that says `ready` once its script has set what it needs. The wait for
    /// the word has a bound: a child that does not say it is ended, as the case's own child, and
    /// the case fails.
    fn start_ready(script: &str) -> Child {
        let mut child = Command::new("/bin/sh")
            .arg("-c")
            .arg(script)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("a child of the case");
        let out = child.stdout.take().expect("its output");
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut line = String::new();
            let _ = std::io::BufReader::new(out).read_line(&mut line);
            let _ = sender.send(line);
        });
        let said = receiver.recv_timeout(READY_BOUND);
        if !matches!(&said, Ok(line) if line.trim() == "ready") {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the child of the case did not say ready: {said:?}");
        }
        child
    }

    /// A program of the case that prints a line on its output and a line on its errors, and ends
    /// with `code`. A copier process places it: no thread of this test writes the file that is
    /// started, so no process that another case starts beside this one can hold it open for writing,
    /// and the system never refuses its start with "Text file busy".
    fn printing_program(directory: &std::path::Path, code: i32) -> std::path::PathBuf {
        let text = directory.join(format!("prints-and-exits-{code}.sh"));
        std::fs::write(
            &text,
            format!("#!/bin/sh\necho 'on the output'\necho 'on the errors' >&2\nexit {code}\n"),
        )
        .expect("a script");
        let program = directory.join(format!("prints-and-exits-{code}"));
        kr_ipc::testing::place_program(&text, &program);
        program
    }

    #[test]
    fn a_held_command_gives_back_its_output_and_its_errors_apart_and_shows_none_of_them() {
        let directory = tempfile::tempdir().expect("a folder");
        for code in [0, 3] {
            let program = printing_program(directory.path(), code);
            let (ran, exit) = run_own_program(
                &program,
                &Call::PowerMains,
                Streams::Held,
                false,
                Duration::from_secs(20),
            );
            let output = String::from_utf8_lossy(&ran.output).into_owned();
            let errors = String::from_utf8_lossy(&ran.errors).into_owned();
            assert_eq!(ran.ok, code == 0, "{output} {errors}");
            assert_eq!(exit, Some(code));
            assert_eq!(output, "on the output\n", "the output stands alone");
            assert_eq!(errors, "on the errors\n", "the errors stand alone");
        }
    }

    #[test]
    fn a_read_gives_back_its_output_alone() {
        let directory = tempfile::tempdir().expect("a folder");
        let program = printing_program(directory.path(), 0);
        let (ran, _) = run_own_program(
            &program,
            &Call::PowerShow,
            Streams::Captured,
            false,
            Duration::from_secs(20),
        );
        assert!(ran.ok, "{:?}", ran.output);
        assert_eq!(ran.output, b"on the output\n");
        assert!(ran.errors.is_empty(), "{:?}", ran.errors);
    }

    #[test]
    fn a_command_that_writes_its_own_lines_gives_none_back() {
        let directory = tempfile::tempdir().expect("a folder");
        let program = printing_program(directory.path(), 0);
        let (ran, _) = run_own_program(
            &program,
            &Call::PowerMains,
            Streams::Summary,
            true,
            Duration::from_secs(20),
        );
        assert!(ran.ok && ran.output.is_empty(), "{:?}", ran.output);
    }

    #[test]
    fn a_process_number_that_may_be_signalled_is_above_one_and_in_range() {
        assert_eq!(signalled_number(0), None);
        assert_eq!(signalled_number(1), None);
        assert_eq!(signalled_number(2), Some(2));
        assert_eq!(signalled_number(i32::MAX.cast_unsigned()), Some(i32::MAX));
        assert_eq!(signalled_number(i32::MAX.cast_unsigned() + 1), None);
        assert_eq!(signalled_number(u32::MAX), None);
    }

    #[test]
    fn only_a_child_that_is_not_collected_and_runs_may_be_signalled() {
        assert!(still_ours(&Ok(None)));
        assert!(!still_ours(&Ok(Some(ExitStatus::from_raw(0)))));
        assert!(!still_ours(&Err(std::io::Error::other("a failed wait"))));
    }

    #[test]
    fn a_child_that_somebody_else_collected_is_sent_nothing() {
        // The case's own child ends at once, and the case collects it by its number, as another
        // owner of the number would: the standard library's wait then fails. No signal is sent.
        let mut child = Command::new("/bin/sh")
            .args(["-c", "exit 0"])
            .spawn()
            .expect("a child of the case");
        let pid = rustix::process::Pid::from_raw(i32::try_from(child.id()).expect("a number"))
            .expect("a number above zero");
        let collected = rustix::process::waitpid(Some(pid), rustix::process::WaitOptions::empty());
        assert!(matches!(collected, Ok(Some(_))), "{collected:?}");
        let wait = child.try_wait();
        assert!(wait.is_err(), "{wait:?}");
        assert!(!still_ours(&wait));
        let started = Instant::now();
        end_child(&mut child, Duration::from_secs(10), far());
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "no wait for the polite end: {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_child_that_is_asked_to_end_ends_before_the_hard_end() {
        let mut child = start_ready("echo ready; exec /bin/sleep 60");
        let started = Instant::now();
        end_child(&mut child, Duration::from_secs(10), far());
        let status = child.wait().expect("the child is gone");
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(
            status.signal(),
            Some(15),
            "it ended at the request, not by force"
        );
    }

    #[test]
    fn a_child_that_ignores_the_request_is_ended_after_the_bounded_wait() {
        let mut child = start_ready("trap '' TERM; echo ready; exec /bin/sleep 60");
        let polite = Duration::from_secs(2);
        let started = Instant::now();
        end_child(&mut child, polite, far());
        let status = child.wait().expect("the child is gone");
        // The hard end comes after the whole polite wait: an immediate hard end would fail here.
        assert!(started.elapsed() >= polite, "{:?}", started.elapsed());
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(
            status.signal(),
            Some(9),
            "it was ended by force after the wait"
        );
    }

    /// What a recorder was sent.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Sent {
        Request,
        End,
    }

    /// What each look of a recorder answers: from what was sent so far and the number of looks.
    type Script = Box<dyn FnMut(&[(Sent, Instant)], usize) -> std::io::Result<Option<ExitStatus>>>;

    /// A child that exists only in memory. It answers each look from the script of the case,
    /// records what is sent to it and sends nothing. The most looks it answers has a bound.
    struct Recorder {
        script: Script,
        looks: usize,
        sent: Vec<(Sent, Instant)>,
        /// The stop that the end by force was given.
        forced_until: Option<Instant>,
        /// What the end by force says: the child is still there at the stop.
        left: bool,
    }

    impl Recorder {
        const MOST_LOOKS: usize = 10_000;

        fn new(script: Script) -> Self {
            Self {
                script,
                looks: 0,
                sent: Vec::new(),
                forced_until: None,
                left: false,
            }
        }

        fn calls(&self) -> Vec<Sent> {
            self.sent.iter().map(|(what, _)| *what).collect()
        }
    }

    impl Outlasting for Recorder {
        fn look(&mut self) -> std::io::Result<Option<ExitStatus>> {
            self.looks += 1;
            assert!(
                self.looks <= Self::MOST_LOOKS,
                "the case's own bound on looks"
            );
            (self.script)(&self.sent, self.looks)
        }

        fn ask_to_end(&mut self) {
            self.sent.push((Sent::Request, Instant::now()));
        }

        fn end_by_force(&mut self, stop: Instant) -> bool {
            self.sent.push((Sent::End, Instant::now()));
            self.forced_until = Some(stop);
            self.left
        }

        fn collect_when_ended(&mut self) {}
    }

    fn failed_wait() -> std::io::Result<Option<ExitStatus>> {
        Err(std::io::Error::other("a failed wait"))
    }

    #[test]
    fn a_child_that_somebody_else_collected_is_sent_no_request_and_no_end() {
        let mut child = Recorder::new(Box::new(|_, _| failed_wait()));
        end_child(&mut child, POLITE_WAIT, far());
        assert_eq!(child.calls(), Vec::<Sent>::new());
        assert_eq!(child.looks, 1, "the first look ends it");
    }

    #[test]
    fn a_child_that_ends_when_asked_gets_one_request_and_no_end() {
        let mut child = Recorder::new(Box::new(|sent, _| {
            if sent.is_empty() {
                Ok(None)
            } else {
                Ok(Some(ExitStatus::from_raw(0)))
            }
        }));
        end_child(&mut child, POLITE_WAIT, far());
        assert_eq!(child.calls(), vec![Sent::Request]);
    }

    #[test]
    fn a_child_that_ignores_the_request_gets_the_end_once_after_the_whole_wait() {
        let polite = Duration::from_millis(300);
        let mut child = Recorder::new(Box::new(|_, _| Ok(None)));
        end_child(&mut child, polite, far());
        assert_eq!(child.calls(), vec![Sent::Request, Sent::End]);
        let (asked, ended) = (child.sent[0].1, child.sent[1].1);
        assert!(
            ended.duration_since(asked) >= polite,
            "the end came after the whole wait: {:?}",
            ended.duration_since(asked)
        );
    }

    #[test]
    fn a_child_that_is_collected_during_the_wait_gets_no_end() {
        // The first look finds it running, the last look finds the wait failed: it may be collected,
        // and its number may be another process's now.
        let mut child = Recorder::new(Box::new(
            |_, looks| {
                if looks == 1 { Ok(None) } else { failed_wait() }
            },
        ));
        end_child(&mut child, Duration::ZERO, far());
        assert_eq!(child.calls(), vec![Sent::Request]);
    }

    #[test]
    fn the_polite_wait_never_runs_past_the_stop_of_the_run() {
        // A polite wait of ten seconds against a stop 300 milliseconds away: the child that ignores
        // the request is ended at the stop. Each look of the wait is followed by a sleep of the look
        // interval at least, or of the time left to the stop, so a wait that keeps to the stop makes
        // a number of looks that its length allows however slow the machine is, and a wait that runs
        // on makes more. The case has a bound of its own on the real time of the wait as well.
        let stop_after = Duration::from_millis(300);
        let mut child = Recorder::new(Box::new(|_, _| Ok(None)));
        let started = Instant::now();
        end_child(&mut child, Duration::from_secs(10), started + stop_after);
        assert_eq!(child.calls(), vec![Sent::Request, Sent::End]);
        // The first look, one look for each interval of the wait and one for a part of an interval,
        // the look before the end by force, and one to spare.
        let most_looks =
            usize::try_from(stop_after.as_millis() / LOOK.as_millis()).expect("a small count") + 4;
        assert!(
            child.looks <= most_looks,
            "the polite wait ran past the stop: {} looks, at most {most_looks}",
            child.looks
        );
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the polite wait ran past the stop: {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn the_polite_wait_leaves_part_of_the_overrun_to_the_end_by_force() {
        // The run is given the polite wait as a constant of its own and ends a child that ignores
        // the request at the stop, which is the overrun after the bound. A polite wait as long as
        // the overrun, or longer, ends at the stop, and the end by force then has no time left to
        // be waited for.
        assert!(
            POLITE_WAIT < OVERRUN,
            "the polite wait of {POLITE_WAIT:?} leaves no time of the overrun of {OVERRUN:?}"
        );
    }

    #[test]
    fn the_end_by_force_is_given_the_stop_of_the_run() {
        let mut child = Recorder::new(Box::new(|_, _| Ok(None)));
        let stop = Instant::now() + Duration::from_millis(300);
        end_child(&mut child, Duration::ZERO, stop);
        assert_eq!(child.calls(), vec![Sent::Request, Sent::End]);
        assert_eq!(
            child.forced_until,
            Some(stop),
            "the wait for the end ends at the stop of the run, and no later"
        );
    }

    #[test]
    fn a_wait_that_fails_in_the_run_leads_to_no_call() {
        let mut child = Recorder::new(Box::new(|_, _| failed_wait()));
        let status = wait_within(
            &mut child,
            Instant::now() + Duration::from_secs(60),
            POLITE_WAIT,
            true,
            &Call::ShellStatus,
        );
        assert!(matches!(status, Waited::Over));
        assert_eq!(child.calls(), Vec::<Sent>::new());
    }

    #[test]
    fn a_child_that_outlasts_the_bound_of_the_run_is_ended_by_the_run() {
        let mut child = Recorder::new(Box::new(|_, _| Ok(None)));
        let status = wait_within(
            &mut child,
            Instant::now() + Duration::from_millis(100),
            Duration::from_millis(100),
            true,
            &Call::ShellStatus,
        );
        assert!(
            matches!(status, Waited::Over),
            "the end by force collected it"
        );
        assert_eq!(child.calls(), vec![Sent::Request, Sent::End]);
    }

    /// The most that a case lets a command run past its bound. The run keeps to [`super::OVERRUN`];
    /// this is larger, so that a slow machine does not fail the case.
    const MARGIN: Duration = Duration::from_secs(3);

    /// A program of the case that runs `body` as a shell script. A copier process places it (see
    /// [`printing_program`]).
    fn script_program(directory: &std::path::Path, name: &str, body: &str) -> std::path::PathBuf {
        let text = directory.join(format!("{name}.sh"));
        std::fs::write(&text, format!("#!/bin/sh\n{body}\n")).expect("a script");
        let program = directory.join(name);
        kr_ipc::testing::place_program(&text, &program);
        program
    }

    #[test]
    fn a_command_that_outlasts_its_bound_and_holds_its_pipe_open_returns_within_the_margin() {
        // The command ignores the request to end and prints a line, and a program that it started
        // holds the output open for eight seconds. Its bound is one second: the run ends it by force
        // after the polite wait and does not wait for the output that the other program holds.
        let directory = tempfile::tempdir().expect("a folder");
        let program = script_program(
            directory.path(),
            "late-and-holding",
            "trap '' TERM\necho partial\nsleep 8 &\nexec sleep 60",
        );
        let bound = Duration::from_secs(1);
        let started = Instant::now();
        let (ran, exit) =
            run_own_program(&program, &Call::PowerMains, Streams::Captured, true, bound);
        let took = started.elapsed();
        assert!(
            took < bound + MARGIN,
            "the run went past its bound and the margin: {took:?}"
        );
        assert!(!ran.ok, "a command that was ended is no success");
        assert_eq!(exit, None, "it did not end on its own");
    }

    #[test]
    fn a_command_that_ends_and_leaves_its_pipe_held_gives_the_front_of_its_answer_within_the_margin()
     {
        // The command ends at once and a program that it started holds the output open for eight
        // seconds: the run waits for the output a short time only, and what it read is the front of
        // an answer, which is a failure and never a success.
        let directory = tempfile::tempdir().expect("a folder");
        let program = script_program(
            directory.path(),
            "ended-and-holding",
            "echo partial\nsleep 8 &\nexit 0",
        );
        let started = Instant::now();
        let (ran, exit) = run_own_program(
            &program,
            &Call::PowerMains,
            Streams::Captured,
            true,
            Duration::from_secs(20),
        );
        let took = started.elapsed();
        assert!(
            took < MARGIN + Duration::from_secs(1),
            "the run waited for the output that another program held: {took:?}"
        );
        assert_eq!(exit, Some(0));
        assert!(
            !ran.ok,
            "an answer whose pipe stayed open is not a whole answer"
        );
        assert!(
            String::from_utf8_lossy(&ran.output).contains("partial"),
            "{:?}",
            ran.output
        );
    }

    #[test]
    fn a_program_that_cannot_start_is_a_failure_that_says_the_systems_reason() {
        let directory = tempfile::tempdir().expect("a folder");
        let missing = directory.path().join("not-here");
        let plain = directory.path().join("plain");
        std::fs::write(&plain, "text").expect("a file that is no program");
        for (program, reason) in [
            (&missing, "No such file or directory"),
            (&plain, "Permission denied"),
        ] {
            for streams in [Streams::Captured, Streams::Held, Streams::Summary] {
                let (ran, exit) = run_own_program(
                    program,
                    &Call::PowerMains,
                    streams,
                    true,
                    Duration::from_secs(20),
                );
                let said = String::from_utf8_lossy(&ran.errors).into_owned();
                assert!(!ran.ok, "a program that did not start is no success");
                assert_eq!(exit, None);
                assert!(said.contains(reason), "{said}");
                assert!(said.contains("kr host power --set mains_only"), "{said}");
            }
        }
    }

    #[test]
    fn a_reader_that_could_not_be_made_is_a_failure_with_its_reason_and_a_stream_with_none_is_not()
    {
        let call = Call::PowerMains;
        let success = || Some(ExitStatus::from_raw(0));
        // No stream was piped: there is nothing to read, and the command's own success stands.
        let ran = gathered(
            success(),
            Reader::Absent,
            Reader::Absent,
            Duration::ZERO,
            false,
            &call,
        );
        assert!(ran.ok && ran.errors.is_empty(), "{:?}", ran.errors);
        // A reader that could not be made, of either stream and for a held command and a read
        // alike, is a failure that says what the system said.
        for read in [false, true] {
            for output_fails in [false, true] {
                let failed = || Reader::Failed(std::io::Error::other("no thread to read with"));
                let (output, errors) = if output_fails {
                    (failed(), Reader::Absent)
                } else {
                    (Reader::Absent, failed())
                };
                let ran = gathered(success(), output, errors, Duration::ZERO, read, &call);
                let said = String::from_utf8_lossy(&ran.errors).into_owned();
                assert!(!ran.ok, "a stream that was not read is no complete answer");
                assert!(said.contains("no thread to read with"), "{said}");
                assert!(said.contains("kr host power --set mains_only"), "{said}");
            }
        }
    }

    /// A program of the case that writes `words` on its errors and ends with code 3.
    fn failing_with_words(
        directory: &std::path::Path,
        name: &str,
        words: &str,
    ) -> std::path::PathBuf {
        script_program(directory, name, &format!("{words}\nexit 3"))
    }

    #[test]
    fn a_read_that_fails_says_the_first_line_of_its_errors_and_no_more_than_the_bound() {
        let directory = tempfile::tempdir().expect("a folder");
        let read = |program: &std::path::Path| {
            run_own_program(
                program,
                &Call::PowerShow,
                Streams::Captured,
                true,
                Duration::from_secs(20),
            )
        };
        let two = failing_with_words(
            directory.path(),
            "fails-with-two-lines",
            "echo 'the first line' >&2\necho 'the second line' >&2",
        );
        let (ran, exit) = read(&two);
        assert_eq!(exit, Some(3));
        assert!(!ran.ok);
        assert_eq!(
            ran.errors, b"the first line",
            "one line, and not the second"
        );
        let after_blanks = failing_with_words(
            directory.path(),
            "fails-after-blank-lines",
            "echo >&2\necho '   ' >&2\necho 'the line with words' >&2",
        );
        assert_eq!(read(&after_blanks).0.errors, b"the line with words");
        let long = failing_with_words(
            directory.path(),
            "fails-with-a-long-line",
            "i=0\nwhile [ $i -lt 500 ]; do printf 'xxxxxxxxxx' >&2; i=$((i+1)); done\necho >&2",
        );
        let said = read(&long).0.errors;
        assert_eq!(said.len(), ERROR_LINE_LIMIT, "the line is cut at its bound");
    }

    #[test]
    fn a_read_that_succeeds_gives_none_of_its_errors() {
        let directory = tempfile::tempdir().expect("a folder");
        let program = script_program(
            directory.path(),
            "succeeds-with-words",
            "echo 'on the output'\necho 'a note on the errors' >&2",
        );
        let (ran, _) = run_own_program(
            &program,
            &Call::PowerShow,
            Streams::Captured,
            true,
            Duration::from_secs(20),
        );
        assert!(ran.ok);
        assert!(ran.errors.is_empty(), "{:?}", ran.errors);
    }

    #[test]
    fn a_command_that_ends_and_leaves_its_errors_held_returns_within_the_margin() {
        // The command ends and a program that it started holds the errors open (and not the
        // output) for eight seconds: the run waits for the errors a short time only. What the
        // command wrote on them is the front of its errors and is given; the end of the command
        // alone decides the success.
        let directory = tempfile::tempdir().expect("a folder");
        for (code, ok) in [(3, false), (0, true)] {
            let program = script_program(
                directory.path(),
                &format!("ended-and-holding-its-errors-{code}"),
                &format!("echo 'why it ended' >&2\nsleep 8 >/dev/null &\nexit {code}"),
            );
            let started = Instant::now();
            let (ran, exit) = run_own_program(
                &program,
                &Call::PowerShow,
                Streams::Captured,
                true,
                Duration::from_secs(20),
            );
            let took = started.elapsed();
            assert!(
                took < MARGIN + Duration::from_secs(1),
                "the run waited for the errors that another program held: {took:?}"
            );
            assert_eq!(exit, Some(code));
            assert_eq!(ran.ok, ok);
            let expected: &[u8] = if ok { b"" } else { b"why it ended" };
            assert_eq!(ran.errors, expected);
        }
    }

    /// A child that never ends and ignores everything. It says when a thread waits for it with no
    /// bound, and whether it is still there after the end by force is a choice of the case.
    struct Stuck {
        left: bool,
        collected: std::sync::mpsc::Sender<()>,
    }

    impl Outlasting for Stuck {
        fn look(&mut self) -> std::io::Result<Option<ExitStatus>> {
            Ok(None)
        }

        fn ask_to_end(&mut self) {}

        fn end_by_force(&mut self, _stop: Instant) -> bool {
            self.left
        }

        fn collect_when_ended(&mut self) {
            let _ = self.collected.send(());
        }
    }

    #[test]
    fn a_child_that_outlives_the_end_by_force_is_collected_later_by_a_thread_nobody_waits_for() {
        let (collected, heard) = std::sync::mpsc::channel();
        let started = Instant::now();
        let status = settle(
            Stuck {
                left: true,
                collected,
            },
            Instant::now() + Duration::from_millis(100),
            Duration::from_millis(50),
            true,
            &Call::PowerMains,
        );
        assert!(status.is_none());
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "setup waited for the child that was left: {:?}",
            started.elapsed()
        );
        assert!(
            heard.recv_timeout(Duration::from_secs(10)).is_ok(),
            "a thread of its own waits for the child"
        );
    }

    #[test]
    fn a_child_that_is_gone_after_the_end_by_force_is_not_waited_for_again() {
        let (collected, heard) = std::sync::mpsc::channel();
        let status = settle(
            Stuck {
                left: false,
                collected,
            },
            Instant::now() + Duration::from_millis(100),
            Duration::from_millis(50),
            true,
            &Call::PowerMains,
        );
        assert!(status.is_none());
        // The child went out of `settle` with its sender, and nothing was sent through it.
        assert!(
            matches!(
                heard.recv_timeout(Duration::from_millis(500)),
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
            ),
            "a child that is gone is not waited for"
        );
    }

    #[test]
    fn a_real_child_that_is_waited_for_with_no_bound_is_collected() {
        let mut child = Command::new("/bin/sh")
            .args(["-c", "exit 7"])
            .spawn()
            .expect("a child of the case");
        child.collect_when_ended();
        // The standard library keeps the status of a child that it collected.
        let status = child
            .try_wait()
            .expect("the wait")
            .expect("it is collected");
        assert_eq!(status.code(), Some(7));
    }
}
