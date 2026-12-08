//! `kr setup`: the guided first run of a host.
//!
//! Setup runs numbered steps, each said in one line before it acts, each one skippable, and each
//! one reading what is already done first, so that a second run changes nothing. It runs as the
//! person's own user and never as root. Where a step needs one of this program's own commands, it
//! runs that command as a child, with one fixed argument list, through the [`steps::Surface`]
//! seam. The child is the `kr` of this very release, so that the command a step runs is the one
//! that the person started setup with, whatever an update has made current since. What the run
//! did is kept in `setup.json` in the state directory, and only where there is something new to
//! keep.

mod login;
pub mod path;
pub mod plan;
pub mod start;
pub mod steps;

use std::io::IsTerminal as _;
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
use crate::output::{self, Document};
use crate::report::Completion;

use self::plan::{Loaded, Outcome, Plan, Record, Step, Wrote};
use self::steps::{Call, Environment, Host, Ran, Surface};

/// How long one command of this program may run before setup ends it.
const COMMAND_BOUND: Duration = Duration::from_secs(120);

/// How long the person may take over a command that setup runs attached to the terminal, such as
/// the pairing: the person answers it, so the bound is long, and it ends a child that outlasts it.
const ATTACHED_BOUND: Duration = Duration::from_secs(30 * 60);

/// How much of a command's answer setup keeps. A command that says more is read to its end and
/// the rest is dropped.
const OUTPUT_LIMIT: usize = 1 << 20;

/// How long a child that was asked to end has before it is ended without being asked.
const POLITE_WAIT: Duration = Duration::from_secs(5);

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

/// Refuses `--json` without `--yes`, from the arguments alone: a script cannot answer questions.
/// The entry calls it before a package manager's release is admitted to a store, and the run calls
/// it again, so that the words stay in one place.
///
/// # Errors
///
/// Fails when `json` is set and `arguments` do not say `--yes`.
pub fn refuse_json_without_yes(arguments: &SetupArguments, json: bool) -> Result<()> {
    if json && !arguments.yes {
        Err(CliError::Usage(Shown::said(
            "--json needs --yes: a script cannot answer questions",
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
    if !arguments.yes && !std::io::stdin().is_terminal() {
        return Err(CliError::Usage(Shown::said(
            "setup asks questions, so it needs a terminal: run it in one, or add --yes",
        )));
    }
    let running = kr_ipc::install::this_process()
        .map_err(|error| CliError::Other(crate::update::said(error)))?;
    own_programs_stand_beside(running)?;
    let host = discover(paths, running)?;
    let console = Console {
        program: running.own(Program::Kr),
        quiet: json,
    };
    Ok(run_steps(&host, &plan, &console, json))
}

/// Runs the steps of `plan` on `host` through `surface`, keeps the record of what was done, says
/// how the run ended (as a document under `json`) and gives the completion. The run of `kr setup`
/// calls it with the terminal and this program's own commands; a case calls it with a stand-in.
pub fn run_steps(host: &Host, plan: &Plan, surface: &dyn Surface, json: bool) -> Completion {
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
    let results = steps::execute(host, plan, surface, &mut record);
    let refused = results
        .iter()
        .any(|(_, outcome)| matches!(outcome, Outcome::Refused(_)));
    let recorded = if refused {
        Recorded::Unchanged
    } else {
        match record.keep(&read, &host.state_root, plan::acted(&results)) {
            Ok(Wrote::Unchanged) => Recorded::Unchanged,
            Ok(Wrote::Written(note)) => Recorded::Written(note),
            Err(reason) => Recorded::Failed(reason),
        }
    };
    if json {
        output::document(&report(&results, &recorded, &notes));
    } else {
        closing_lines(&results, &recorded);
    }
    let failed = results
        .iter()
        .filter(|(_, outcome)| outcome.fails())
        .count();
    if failed == 0 && !matches!(recorded, Recorded::Failed(_)) {
        Completion::Done
    } else {
        Completion::Reported(CliError::Other(Shown::said(
            "setup did not finish every step",
        )))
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
    // Reading the recorded identity creates nothing: the commands that read the host's state
    // make the identity where there is none.
    let environment = match paths.recorded_environment_id() {
        Ok(Some(_)) => Environment::Recorded,
        Ok(None) => Environment::Absent,
        Err(error) => Environment::Unreadable(Shown::ipc(&error)),
    };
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
        environment,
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
pub(crate) fn stable_directory(running: &Running) -> PathBuf {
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

/// The text a run ends with.
fn closing_lines(results: &[(Step, Outcome)], recorded: &Recorded) {
    for line in closing_words(results, recorded) {
        output::say(&line);
    }
}

/// The lines a run ends with, in the order they are said. A run that is done ends with the one thing
/// to do next: type `kr` in a terminal. It adds that the session shows on the phone only where this
/// run paired a phone; a phone that an earlier run paired is not known here. A new terminal comes
/// first where this run wrote the files that a new terminal reads.
fn closing_words(results: &[(Step, Outcome)], recorded: &Recorded) -> Vec<Shown> {
    let refused = results
        .iter()
        .any(|(_, outcome)| matches!(outcome, Outcome::Refused(_)));
    if refused {
        return Vec::new();
    }
    let failed = results
        .iter()
        .filter(|(_, outcome)| outcome.fails())
        .count();
    let pending = results
        .iter()
        .filter(|(_, outcome)| matches!(outcome, Outcome::Pending(_) | Outcome::Blocked(_)))
        .count();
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
    let done = failed == 0 && pending == 0 && !unrecorded;
    if failed > 0 {
        words.push(shown!(
            "{} step(s) failed. Run `kr setup` again after you fix what each one says.",
            failed
        ));
    } else if pending > 0 {
        words.push(shown!(
            "{} step(s) are not done yet. Each one says what to run when you can.",
            pending
        ));
    } else if done {
        words.push(Shown::said("Setup is done."));
    }
    if let Some(line) = plan::account_later(results) {
        output::say(&line);
    }
    // A new terminal reads the files that setup wrote for the search path and the shell entry.
    if results.iter().any(|(step, outcome)| {
        matches!(step, Step::Path | Step::Shell) && matches!(outcome, Outcome::Done)
    }) {
        words.push(Shown::said(
            "Open a new terminal so that the search path and the shell entry apply.",
        ));
    }
    if done {
        let paired = results
            .iter()
            .any(|(step, outcome)| *step == Step::Pair && matches!(outcome, Outcome::Done));
        words.push(Shown::said(if paired {
            "Type `kr` in a terminal to start a session. It shows on your phone."
        } else {
            "Type `kr` in a terminal to start a session."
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
                if let Some(detail) = outcome.detail() {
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
    quiet: bool,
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

    fn confirm(&self, question: &Shown, default_yes: bool) -> bool {
        answered(&mut std::io::stdin().lock(), question, default_yes)
    }

    fn invoke_within(&self, call: &Call, bound: Duration) -> Ran {
        run_own_program(
            &self.program,
            call,
            Streams::Captured,
            self.quiet,
            bound.min(COMMAND_BOUND),
        )
        .0
    }

    fn act(&self, call: &Call) -> bool {
        run_own_program(
            &self.program,
            call,
            Streams::Summary,
            self.quiet,
            COMMAND_BOUND,
        )
        .0
        .ok
    }

    fn pause(&self, prompt: &Shown) -> bool {
        paused(&mut std::io::stdin().lock(), prompt)
    }

    fn attach(&self, call: &Call) -> Option<i32> {
        run_own_program(
            &self.program,
            call,
            Streams::Attached,
            false,
            ATTACHED_BOUND,
        )
        .1
    }

    #[cfg(unix)]
    fn enter_ends_waits(&self) -> bool {
        true
    }

    #[cfg(unix)]
    fn wait_or_enter(&self, span: Duration) -> bool {
        let stdin = std::io::stdin();
        enter_within(&stdin, &mut stdin.lock(), span)
    }

    #[cfg(unix)]
    fn discard_typed(&self) {
        // Input that no question has read, a line that is not finished among it, is not the
        // answer to a later question.
        let _ = rustix::termios::tcflush(std::io::stdin(), rustix::termios::QueueSelector::IFlush);
    }
}

/// Waits up to `span` for a whole line on `input`, and reads it: says whether an Enter came. No
/// thread is left behind: the wait is a poll of `descriptor`, and the read starts only where the
/// poll says that something is there. Where something is there and it is no line (the end of the
/// input, a read error), the rest of `span` passes by sleeping, so that a caller that looks again
/// does not spin.
#[cfg(unix)]
fn enter_within(
    descriptor: &impl std::os::fd::AsFd,
    input: &mut impl std::io::BufRead,
    span: Duration,
) -> bool {
    let started = Instant::now();
    let timeout = rustix::event::Timespec {
        tv_sec: i64::try_from(span.as_secs()).unwrap_or(i64::MAX),
        tv_nsec: i64::from(span.subsec_nanos()),
    };
    let mut waiting = [rustix::event::PollFd::new(
        descriptor,
        rustix::event::PollFlags::IN,
    )];
    match rustix::event::poll(&mut waiting, Some(&timeout)) {
        // The time passed, or a signal ended the poll: the caller looks again.
        Ok(0) | Err(rustix::io::Errno::INTR) => return false,
        Ok(_) => {
            if whole_line(input).is_some() {
                return true;
            }
        }
        Err(_) => {}
    }
    std::thread::sleep(span.saturating_sub(started.elapsed()));
    false
}

/// The next line of `input`, only where it is a whole line: one that ends with a line feed. Text
/// that is followed by the end of the input, with no line feed, and a read error are no line, so
/// they are no answer and no Enter.
fn whole_line(input: &mut impl std::io::BufRead) -> Option<String> {
    let mut line = String::new();
    match input.read_line(&mut line) {
        Ok(count) if count > 0 && line.ends_with('\n') => Some(line),
        _ => None,
    }
}

/// Asks a yes or no question and reads the answer from `input`. A bare return gives the answer
/// `default_yes`; the end of the input gives no.
fn answered(input: &mut impl std::io::BufRead, question: &Shown, default_yes: bool) -> bool {
    let hint = if default_yes { "[Y/n]" } else { "[y/N]" };
    // Three tries at an answer, and then no: a question has no answer without end.
    for _ in 0..3 {
        output::say(&shown!("{} {}", question.clone(), hint));
        let Some(answer) = whole_line(input) else {
            return false;
        };
        match answer.trim().to_ascii_lowercase().as_str() {
            "" => return default_yes,
            "y" | "yes" => return true,
            "n" | "no" => return false,
            _ => output::say(&Shown::said("Answer y or n.")),
        }
    }
    false
}

/// Says a prompt and waits for an Enter: a whole line from `input`, whatever it says.
fn paused(input: &mut impl std::io::BufRead, prompt: &Shown) -> bool {
    output::say(prompt);
    whole_line(input).is_some()
}

/// How the streams of a child are set.
#[derive(Clone, Copy)]
enum Streams {
    /// Input closed, output piped and kept up to a bound, errors dropped.
    Captured,
    /// Input closed, output and errors on the terminal, where the person reads the command's own
    /// summary lines (and nowhere, for a script that reads a document).
    Summary,
    /// Input, output and errors are the terminal's own.
    Attached,
}

/// Runs this release's own `kr` with the fixed arguments of `call`, and ends it when it does not
/// finish within `bound`: first with a request to end, then without one. It gives what the command
/// came to, and the code it exited with where it ended on its own.
fn run_own_program(
    program: &Path,
    call: &Call,
    streams: Streams,
    quiet: bool,
    bound: Duration,
) -> (Ran, Option<i32>) {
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
                .stderr(Stdio::null());
        }
        Streams::Summary => {
            command
                .stdin(Stdio::null())
                .stdout(on_terminal())
                .stderr(on_terminal());
        }
        Streams::Attached => {
            command
                .stdin(Stdio::inherit())
                .stdout(Stdio::inherit())
                .stderr(Stdio::inherit());
        }
    }
    let Ok(mut child) = command.spawn() else {
        return (Ran::default(), None);
    };
    let reader = child
        .stdout
        .take()
        .and_then(|pipe| crate::child_output::collect(pipe, OUTPUT_LIMIT, "setup answer").ok());
    let status = wait_within(&mut child, bound, POLITE_WAIT, quiet, call);
    // A program that the child started can hold its pipe open: the reader is not waited for after
    // the child was ended at its limit, and only for a short time after it ended on its own. An
    // answer whose pipe did not end in that time may be the front of the answer only, and that is
    // a failure, never a done.
    let wait = if status.is_some() {
        crate::child_output::GRACE
    } else {
        Duration::ZERO
    };
    let (output, complete) = match reader {
        None => (Vec::new(), true),
        Some(reader) => {
            let answer = reader.finish(wait);
            (answer.bytes, answer.complete)
        }
    };
    let code = status.and_then(|status| status.code());
    let ran = Ran {
        ok: status.is_some_and(|status| status.success()) && complete,
        output,
    };
    (ran, code)
}

/// Ends a child that outlasted its bound: asks it to end, waits `polite` at most (the run passes
/// [`POLITE_WAIT`]), and then ends it. It acts on that one child, by its own handle and number, and
/// only one that nothing has waited for yet. Where a wait fails, the child may be collected already and its number may be
/// another process's, so nothing more is sent to it.
fn end_child(child: &mut impl Outlasting, polite: Duration) {
    if !still_ours(&child.look()) {
        return;
    }
    child.ask_to_end();
    let until = Instant::now() + polite;
    while Instant::now() < until {
        match child.look() {
            Ok(None) => std::thread::sleep(LOOK),
            _ => return,
        }
    }
    // The last look shows whether the child ended in the meantime: only a child that this look
    // finds not collected and still running is sent the hard end.
    if still_ours(&child.look()) {
        child.end_by_force();
    }
}

/// Waits for `child` until `bound` is spent, and ends it then (see [`end_child`]). It gives the
/// status where the child ended on its own, and nothing where it was ended or the wait failed.
fn wait_within(
    child: &mut impl Outlasting,
    bound: Duration,
    polite: Duration,
    quiet: bool,
    call: &Call,
) -> Option<std::process::ExitStatus> {
    let deadline = Instant::now() + bound;
    loop {
        match child.look() {
            Ok(Some(status)) => return Some(status),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(LOOK),
            Ok(None) => {
                end_child(child, polite);
                return None;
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
                return None;
            }
        }
    }
}

/// What setup does to a child that outlasts its bound: look at it without waiting, ask it to end,
/// and end it. Everything setup sends to a child goes through the last two, so that a case can
/// record what is sent. The real child is a [`std::process::Child`]; a case passes a recorder that
/// sends nothing.
trait Outlasting {
    /// What a wait that does not block says: the child still runs, it ended, or the wait failed.
    fn look(&mut self) -> std::io::Result<Option<std::process::ExitStatus>>;
    /// The polite request to end, sent to the child's own process number only.
    fn ask_to_end(&mut self);
    /// The end by force, and the wait until the child is gone. The wait has no bound of its own.
    fn end_by_force(&mut self);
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

    fn end_by_force(&mut self) {
        let _ = self.kill();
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
    use kr_client::shown::Shown;

    use super::{answered, paused, whole_line};

    fn asks(input: &str, default_yes: bool) -> bool {
        answered(&mut input.as_bytes(), &Shown::said("Go on?"), default_yes)
    }

    fn pauses(input: &str) -> bool {
        paused(&mut input.as_bytes(), &Shown::said("Press Enter."))
    }

    #[test]
    fn only_a_whole_line_is_a_line() {
        assert_eq!(whole_line(&mut "y\n".as_bytes()).as_deref(), Some("y\n"));
        assert_eq!(whole_line(&mut "\n".as_bytes()).as_deref(), Some("\n"));
        assert_eq!(whole_line(&mut "y".as_bytes()), None);
        assert_eq!(whole_line(&mut " ".as_bytes()), None);
        assert_eq!(whole_line(&mut "".as_bytes()), None);
        assert_eq!(whole_line(&mut [0xff_u8, b'\n'].as_slice()), None);
    }

    #[test]
    fn text_with_no_line_feed_is_no_yes_and_no_default() {
        // 'y' and then the end of the input: no yes.
        assert!(!asks("y", false));
        assert!(!asks("y", true));
        // A space and then the end: not the default answer of a question whose default is yes.
        assert!(!asks(" ", true));
        // Nothing and then the end: no.
        assert!(!asks("", true));
        // The same text with its line feed is an answer.
        assert!(asks("y\n", false));
        assert!(asks(" \n", true));
        assert!(!asks(" \n", false));
        assert!(!asks("n\n", true));
        assert!(!asks("no\n", true));
    }

    #[test]
    fn a_question_has_three_tries() {
        assert!(asks("what\ny\n", false));
        assert!(!asks("a\nb\nc\ny\n", false));
        assert!(!asks("what\ny", false));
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

    #[test]
    fn only_a_whole_line_is_an_enter() {
        assert!(!pauses(""));
        assert!(!pauses("go"));
        assert!(!pauses(" "));
        assert!(pauses("\n"));
        assert!(pauses("go\n"));
    }
}

/// The timed wait for an Enter, over a pipe in place of the terminal.
#[cfg(all(test, unix))]
mod timed_enter {
    use std::io::{BufReader, Write as _};
    use std::time::Duration;

    use super::enter_within;

    /// How long the wait may last where nothing ends it earlier.
    const SPAN: Duration = Duration::from_millis(50);

    /// Waits for an Enter on a pipe that holds `typed`; the writing end stays open unless
    /// `hangs_up`, so a wait with no line ends by its time and not by the end of the input.
    fn enters(typed: &[u8], hangs_up: bool) -> bool {
        let (read, write) = rustix::pipe::pipe().expect("a pipe");
        let (read, mut write) = (std::fs::File::from(read), std::fs::File::from(write));
        write.write_all(typed).expect("typed text");
        let open = (!hangs_up).then_some(write);
        let came = enter_within(&read, &mut BufReader::new(&read), SPAN);
        drop(open);
        came
    }

    #[test]
    fn a_whole_line_is_an_enter() {
        assert!(enters(b"\n", false));
        assert!(enters(b"go\n", false));
    }

    #[test]
    fn nothing_typed_lets_the_time_pass() {
        assert!(!enters(b"", false));
    }

    #[test]
    fn a_line_that_is_not_finished_or_an_input_that_ended_is_no_enter() {
        assert!(!enters(b"go", true));
        assert!(!enters(b"", true));
    }
}

/// What a run says at its end, in words and as the document for a script.
#[cfg(test)]
mod closing {
    use kr_client::shown::Shown;

    use super::{Outcome, Recorded, Step, closing_words, report};

    /// The words of a run that kept its record, one string for each line.
    fn said(results: &[(Step, Outcome)]) -> Vec<String> {
        closing_words(results, &Recorded::Unchanged)
            .iter()
            .map(|line| line.as_str().to_owned())
            .collect()
    }

    /// A run that is done ends with the one thing to do next, and says nothing of a phone that it
    /// did not pair.
    #[test]
    fn a_run_that_is_done_ends_by_telling_the_person_to_type_kr() {
        let results = vec![(Step::Check, Outcome::Done), (Step::Pair, Outcome::Skipped)];
        assert_eq!(
            said(&results),
            [
                "",
                "Setup is done.",
                "Type `kr` in a terminal to start a session."
            ]
        );
    }

    /// Where this run paired a phone, the session shows there, and the line says so.
    #[test]
    fn a_run_that_paired_a_phone_says_that_the_session_shows_on_it() {
        let results = vec![(Step::Check, Outcome::Done), (Step::Pair, Outcome::Done)];
        assert_eq!(
            said(&results),
            [
                "",
                "Setup is done.",
                "Type `kr` in a terminal to start a session. It shows on your phone."
            ]
        );
    }

    /// Where this run wrote a start file, its own sentence about a new terminal comes before the
    /// one that says to type `kr`.
    #[test]
    fn a_new_terminal_comes_before_the_words_that_say_to_type_kr() {
        let results = vec![(Step::Path, Outcome::Done), (Step::Pair, Outcome::Skipped)];
        assert_eq!(
            said(&results),
            [
                "",
                "Setup is done.",
                "Open a new terminal so that the search path and the shell entry apply.",
                "Type `kr` in a terminal to start a session."
            ]
        );
    }

    /// A run that is not done says what is left and does not say to type `kr`.
    #[test]
    fn a_run_that_is_not_done_does_not_say_to_type_kr() {
        for step in [
            Outcome::Failed(Shown::said("it failed")),
            Outcome::Pending(Shown::said("later")),
        ] {
            let said = said(&[(Step::Check, Outcome::Done), (Step::Pair, step)]);
            assert!(
                said.iter().all(|line| !line.contains("Type `kr`")),
                "{said:?}"
            );
        }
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
        Call, Duration, Instant, Outlasting, POLITE_WAIT, end_child, signalled_number, still_ours,
        wait_within,
    };

    /// How long a case waits for its child to say `ready`.
    const READY_BOUND: Duration = Duration::from_secs(20);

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
        end_child(&mut child, POLITE_WAIT);
        assert!(
            started.elapsed() < POLITE_WAIT,
            "no wait for the polite end: {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_child_that_is_asked_to_end_ends_before_the_hard_end() {
        let mut child = start_ready("echo ready; exec /bin/sleep 60");
        let started = Instant::now();
        end_child(&mut child, POLITE_WAIT);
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
        let started = Instant::now();
        end_child(&mut child, POLITE_WAIT);
        let status = child.wait().expect("the child is gone");
        // The hard end comes after the whole polite wait: an immediate hard end would fail here.
        assert!(
            started.elapsed() >= POLITE_WAIT - Duration::from_secs(1),
            "{:?}",
            started.elapsed()
        );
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
    }

    impl Recorder {
        const MOST_LOOKS: usize = 10_000;

        fn new(script: Script) -> Self {
            Self {
                script,
                looks: 0,
                sent: Vec::new(),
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

        fn end_by_force(&mut self) {
            self.sent.push((Sent::End, Instant::now()));
        }
    }

    fn failed_wait() -> std::io::Result<Option<ExitStatus>> {
        Err(std::io::Error::other("a failed wait"))
    }

    #[test]
    fn a_child_that_somebody_else_collected_is_sent_no_request_and_no_end() {
        let mut child = Recorder::new(Box::new(|_, _| failed_wait()));
        end_child(&mut child, POLITE_WAIT);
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
        end_child(&mut child, POLITE_WAIT);
        assert_eq!(child.calls(), vec![Sent::Request]);
    }

    #[test]
    fn a_child_that_ignores_the_request_gets_the_end_once_after_the_whole_wait() {
        let polite = Duration::from_millis(300);
        let mut child = Recorder::new(Box::new(|_, _| Ok(None)));
        end_child(&mut child, polite);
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
        end_child(&mut child, Duration::ZERO);
        assert_eq!(child.calls(), vec![Sent::Request]);
    }

    #[test]
    fn a_wait_that_fails_in_the_run_leads_to_no_call() {
        let mut child = Recorder::new(Box::new(|_, _| failed_wait()));
        let status = wait_within(
            &mut child,
            Duration::from_secs(60),
            POLITE_WAIT,
            true,
            &Call::ShellStatus,
        );
        assert!(status.is_none());
        assert_eq!(child.calls(), Vec::<Sent>::new());
    }

    #[test]
    fn a_child_that_outlasts_the_bound_of_the_run_is_ended_by_the_run() {
        let mut child = Recorder::new(Box::new(|_, _| Ok(None)));
        let status = wait_within(
            &mut child,
            Duration::from_millis(100),
            Duration::from_millis(100),
            true,
            &Call::ShellStatus,
        );
        assert!(status.is_none());
        assert_eq!(child.calls(), vec![Sent::Request, Sent::End]);
    }
}
