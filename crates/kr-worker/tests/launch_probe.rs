//! Running a package's launch probe.
//!
//! A package can declare how to read the mode its application will run in: the application's own
//! diagnostic, run before a launch with the options of the launch that decide which configuration
//! it reads. The probe is a program the package chose, run on this host, so what it may cost is
//! bounded: no input, no shell, a deadline, a cap on what it prints, and a job (a process group on
//! Unix) that ends with it, within the limits that the probe module's documentation states. The
//! stand-in for the application is a real program the platform has: `sh` on Unix and Windows
//! PowerShell on Windows, each given the script a test needs.
//!
//! | Row | What is checked here |
//! | --- | --- |
//! | KR-REQ-07.64 | The mode is read from what the program prints, and a nonzero exit status does not change that; the program runs in the launch's directory with no input; one that prints too much or never finishes records no mode and is ended with everything it started; one that cannot start says so; a program is held to the deadline it is given, and an answer after it is not taken; the probe runs in the environment it is given and in no other; one that is created after the deadline is ended by the thread that created it, and the call returns at the deadline; one that prints and keeps running, or whose descendant holds the output, is ended within the cleanup bound; the whole call, a wait for a thread included, takes no longer than the deadline and the cleanup bound; a call that returns at the probe's answer leaves the ending of the process to the probe's thread, which keeps what the call was given until the process is ended, and the call that waits for the cleanup still does; a call that starts no thread says that no process was made; a job that is not empty when the cleanup ends is told apart from an empty one and from one that cannot be read; on Windows a probe that the system has not let go of within the cleanup bound is waited for by its thread, which keeps the process's handle and what the call kept until the process has ended |

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use kr_plugin_sdk::launch_probe::LaunchProbe;
use kr_worker::broker::probe::{self, LeftInJob, ProbeRun, Probed, ThreadEnd};

/// How long a probe is given in the tests that do not test the deadline.
const GENEROUS: Duration = Duration::from_secs(60);

/// One platform's stand-in for the application: the program and the arguments that run `script`.
struct Standin {
    program: PathBuf,
    arguments: Vec<String>,
    /// The modes its package says it cannot run with in a Windows service session.
    refused: Vec<String>,
}

/// Windows PowerShell reads a script it is given encoded as base64 of its UTF-16 text, which
/// carries no quotation or escaping for the command line to disturb.
#[cfg(windows)]
fn encoded(script: &str) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let mut text = String::new();
    for chunk in bytes.chunks(3) {
        let word = u32::from(chunk[0]) << 16
            | u32::from(*chunk.get(1).unwrap_or(&0)) << 8
            | u32::from(*chunk.get(2).unwrap_or(&0));
        for index in 0..4 {
            if index <= chunk.len() {
                text.push(char::from(
                    ALPHABET[(word >> (18 - 6 * index) & 63) as usize],
                ));
            } else {
                text.push('=');
            }
        }
    }
    text
}

/// The Windows stand-in's program: the interpreter that the platform has, or why this program
/// cannot name it.
#[cfg(windows)]
fn interpreter() -> Result<PathBuf, String> {
    std::env::var_os("SystemRoot")
        .map(|root| Path::new(&root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe"))
        .ok_or_else(|| "SystemRoot is not set in this program".to_owned())
}

/// The arguments that run `script` in the Windows stand-in's interpreter.
#[cfg(windows)]
fn interpreter_arguments(script: &str) -> Vec<String> {
    [
        "-NoProfile",
        "-NonInteractive",
        "-ExecutionPolicy",
        "Bypass",
        "-EncodedCommand",
    ]
    .iter()
    .map(|argument| (*argument).to_owned())
    .chain(std::iter::once(encoded(script)))
    .collect()
}

/// The longest that the runs of the machine's first start of the stand-in's interpreter are waited
/// for, all together. It limits this program's own waits and checks, which `one_run` and
/// `first_start` make at the points they name: it is not a limit on the time that the first start
/// takes, which also holds the scheduling of threads, a poll's last sleep, the writes of the
/// diagnostic lines, up to `END_WAIT` for a run that is asked to end, and the calls to which the
/// standard library gives no bound, such as the reads and writes of files. A run starts only when
/// the bound has not passed at the check just before its start, and a run that ends after the bound
/// is the bound's error whatever its status. The `spawn` call runs on a thread of its own, as the
/// product's probe does, and the caller's wait for it ends at the bound: a timeout proves only that
/// nothing was handed over within it. A thread whose spawn never returns stays until the program
/// ends, and the interpreter's own start has no bound.
///
/// A process that a spawn gives after the bound is a member of the program's job from its creation
/// (`placed_in_a_job`). The thread asks it to end only if the thread runs before the program's
/// exit; the job covers the exit without that, because the system ends the process when the
/// program's handle to the job closes. The job does not bound a process creation that stands in
/// the system. Such a creation holds the standard library's lock for creating processes, which
/// stops only the other `std::process::Command` spawns of this program, and the product's own start
/// has a lock of its own; each Windows case asserts the first start's result before its stand-in
/// is made. A creation that stands can hold the program's exit, and the time limit of the
/// workflow's step bounds that exit in CI. When no run is warm within the bound, each Windows case
/// fails with the first start's error.
#[cfg(windows)]
const FIRST_START_BOUND: Duration = Duration::from_secs(300);

/// How long a run's process is waited for after it has been asked to end, before the first start
/// gives up on it and says that it may still run.
#[cfg(windows)]
const END_WAIT: Duration = Duration::from_secs(10);

/// The age that the interpreter's process has when the first start's script has run its commands,
/// read in the script from the process's own start time. A run is warm when its age is from 0 up to
/// but not including it, so that a negative age is not warm; the script holds its process from it.
/// "Warm" is one process's time measured alone: the interpreter was up and had run the four
/// commands in under this time of its life. That is a reading, which the writes at 1.1 to 1.2 s that
/// the proofs showed support, and it promises nothing for a loaded runner. The age is a difference
/// of two readings of the wall clock in universal time. A step forward holds the run only when it
/// makes the age 5,000 ms or more, and the run is then not warm, which costs one run or more, as
/// many as the step and the runs after it make. A step backward makes the age smaller, and negative
/// only when the step is larger than the age; a negative age is no error and is not warm. A
/// backward step smaller than the age can make a cold run look warm, and nothing guards that. The
/// two times that the first start prints for a run show a gap that a slow creation of the process
/// also gives, so they do not identify a clock step.
#[cfg(windows)]
const AGE_LIMIT: Duration = Duration::from_secs(5);

/// How long the first start's script holds its process when its age is at or above `AGE_LIMIT`.
#[cfg(windows)]
const HOLD: Duration = Duration::from_secs(20);

/// The creation flag that gives a process no console window.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// The script of the machine's first start of the stand-in's interpreter. It runs `Out-File` and
/// `Start-Sleep` (the utility module), `Split-Path` (the management module) and a lookup of
/// `Start-Process` that does not run it, so it starts no process. It writes the files that the
/// first start checks, `main.pid`, `ran.txt`, `leaf.txt` and `found.txt`, and the process's age at
/// the check to `age.txt`, and it stops at an error. From `AGE_LIMIT` of age it holds its process
/// for `HOLD` by a .NET wait, which needs no command lookup.
///
/// What is shown, in the runs that were measured, is that one finished run does not leave the next
/// process fast, and that a run which lives 20 s longer does. The reading is that the interpreter
/// stores its analysis of the modules for the user some seconds after an analysis, in a process
/// that still lives: Windows PowerShell documents that its cache is written on a background thread
/// sometime after a module is imported, and the open-source interpreter queues that write for 10 s
/// after the first queued change and then until 3 s pass without a further one. A timer interval
/// does not say when the write completes. Machine-wide work after the machine's start would fit the
/// same lines. No case depends on the reading: the state of the store file is printed after each
/// run that `one_run` gave as `Ok`, and after no other. Nothing checks that this script names every
/// command of the stand-in scripts, so a later stand-in command from a module that they do not use
/// now may start cold, if the store does not already hold that module.
#[cfg(windows)]
fn first_start_script() -> String {
    format!(
        "$ErrorActionPreference = 'Stop'; \
         [IO.File]::WriteAllText('main.pid', [string]$PID); \
         'ran' | Out-File -Encoding ascii ran.txt; \
         Start-Sleep -Milliseconds 1; \
         [IO.File]::WriteAllText('leaf.txt', (Split-Path -Leaf $PWD)); \
         [IO.File]::WriteAllText('found.txt', (Get-Command Start-Process).Name); \
         $span = [DateTime]::UtcNow - [Diagnostics.Process]::GetCurrentProcess().StartTime.ToUniversalTime(); \
         $age = [long]$span.TotalMilliseconds; \
         [IO.File]::WriteAllText('age.txt', [string]$age); \
         if ($age -ge {limit}) {{ [Threading.Thread]::Sleep({hold}) }}; \
         exit 0",
        limit = AGE_LIMIT.as_millis(),
        hold = HOLD.as_millis()
    )
}

/// Asks the system to end `child`, which the caller keeps, and polls every 20 ms for up to
/// `END_WAIT` for the process to have ended; the last sleep can pass that time by up to 20 ms. The
/// clean-up is an attempt: it says what did not go as asked, the kill's error, the wait's error
/// with the note that the process may still run, or that the process had not ended and may still
/// run.
#[cfg(windows)]
fn asked_to_end(child: &mut std::process::Child) -> String {
    let mut said = Vec::new();
    if let Err(error) = child.kill() {
        said.push(format!("the kill failed: {error}"));
    }
    let until = Instant::now() + END_WAIT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(20)),
            Ok(None) => {
                said.push(format!(
                    "process {} had not ended {} ms after it was asked to end, and may still run",
                    child.id(),
                    END_WAIT.as_millis()
                ));
                break;
            }
            Err(error) => {
                said.push(format!(
                    "the wait failed: {error}; process {} may still run",
                    child.id()
                ));
                break;
            }
        }
    }
    said.iter().map(|what| format!("; {what}")).collect()
}

/// What the interpreter wrote to its standard error in `here`, the first 2,000 characters of it.
#[cfg(windows)]
fn standard_error(here: &Path) -> String {
    match std::fs::read(here.join("stderr.txt")) {
        Ok(bytes) => {
            let text = String::from_utf8_lossy(&bytes);
            if text.trim().is_empty() {
                "; nothing on its standard error".to_owned()
            } else {
                format!(
                    "; its standard error: {:?}",
                    text.chars().take(2000).collect::<String>()
                )
            }
        }
        Err(error) => format!("; its standard error could not be read: {error}"),
    }
}

/// What one run of the first start gave.
#[cfg(windows)]
struct Run {
    /// From just before the command is built and its thread made to the exit as this program saw
    /// it, so that it holds that preparation and the thread's scheduling.
    took: Duration,
    /// The process's age at the check in the script, in milliseconds as it wrote them to
    /// `age.txt`, which are negative only when the machine's clock stepped back by more than the
    /// age.
    age_ms: i64,
}

#[cfg(windows)]
impl Run {
    /// Whether the age is from 0 up to but not including `AGE_LIMIT`: a negative age is not warm.
    fn is_warm(&self) -> bool {
        u128::try_from(self.age_ms).is_ok_and(|age| age < AGE_LIMIT.as_millis())
    }
}

/// Starts `command` on a thread of its own, as the product's probe is started, and waits until
/// `FIRST_START_BOUND` has passed from `begun` for the thread to hand over the result of the
/// `spawn`. The thread hands it over a channel with no room, so that it is either taken by this
/// wait or comes back to the thread in the error of its send when this wait has ended: a started
/// process has exactly one owner. In that second case the thread asks the process to end with
/// `asked_to_end`, an attempt, and writes what that said, if it said anything, with a failed write
/// ignored; a spawn that gave an error is let go. The thread asks only if it runs before the
/// program's exit. The process of that case is a member of the program's job from its creation,
/// which the system ends when the program ends, with or without that ask. The thread is not
/// joined. Gives the started process, or why there is none: the spawn's own error, that nothing was
/// handed over within the bound (which does not say that the spawn had not returned: it may have
/// returned before its thread sent), that the thread could not be made, or that it ended without an
/// answer.
#[cfg(windows)]
fn spawned_on_a_thread(
    mut command: std::process::Command,
    begun: Instant,
) -> Result<std::process::Child, String> {
    use std::io::Write;
    use std::sync::mpsc::{RecvTimeoutError, SendError, sync_channel};

    let (sender, receiver) = sync_channel::<std::io::Result<std::process::Child>>(0);
    std::thread::Builder::new()
        .name("first start spawn".to_owned())
        .spawn(move || {
            let Err(SendError(Ok(mut child))) = sender.send(command.spawn()) else {
                return;
            };
            let said = asked_to_end(&mut child);
            if !said.is_empty() {
                let _ = writeln!(
                    std::io::stdout().lock(),
                    "launch probe timing: the first start's process, whose hand-over failed once the wait had ended: {}",
                    said.trim_start_matches("; ")
                );
            }
        })
        .map_err(|error| {
            format!("the thread that starts the interpreter could not be made: {error}")
        })?;
    match receiver.recv_timeout(FIRST_START_BOUND.saturating_sub(begun.elapsed())) {
        Ok(Ok(child)) => Ok(child),
        Ok(Err(error)) => Err(format!("could not be started: {error}")),
        Err(RecvTimeoutError::Timeout) => Err(format!(
            "nothing was handed over within the bound of {} ms; a process may already exist or may come from the spawn later, and the program's job holds it, and its thread asks it to end if it runs before the program's exit",
            FIRST_START_BOUND.as_millis()
        )),
        Err(RecvTimeoutError::Disconnected) => {
            Err("the thread that starts the interpreter ended without an answer".to_owned())
        }
    }
}

/// One run of the first start: the stand-in's interpreter, started with the same program, argument
/// form and variables as in a case, with no input and no window, runs `first_start_script()` in a
/// directory of its own, with its standard error in a file there. The start is not the product's
/// start of a probe. Gives the run once the interpreter has ended with a success before the bound
/// and the files that are checked hold what they should, or why not. Each error from the making of
/// the start's thread on names this run's own time and the interpreter's standard error; the errors
/// of the preparation before it, of the interpreter's path, the directory, `stderr.txt` and the
/// bound at the start, carry neither. The bound `FIRST_START_BOUND` from `begun` is checked after
/// the run's directory and error file are made and directly before the start, waited for in
/// `spawned_on_a_thread`, at each poll, and after the exit before the status. A run still going at
/// the bound is asked to end, an attempt that waits up to `END_WAIT`. Each failure of its own is an
/// error and not a panic: `encoded` takes chunks that are never empty and indexes its alphabet with
/// six bits, so it cannot fail.
#[cfg(windows)]
fn one_run(begun: Instant) -> Result<Run, String> {
    use std::os::windows::process::CommandExt;

    let program = interpreter()?;
    let here = tempfile::tempdir()
        .map_err(|error| format!("this run's directory could not be made: {error}"))?;
    let standard_error_file = std::fs::File::create(here.path().join("stderr.txt"))
        .map_err(|error| format!("stderr.txt could not be made: {error}"))?;
    if begun.elapsed() >= FIRST_START_BOUND {
        return Err(format!(
            "the bound of {} ms had passed before this run started",
            FIRST_START_BOUND.as_millis()
        ));
    }
    let started = Instant::now();
    let fail = |why: String, lasted: Duration| {
        format!(
            "{why}; this run lasted {} ms{}",
            lasted.as_millis(),
            standard_error(here.path())
        )
    };
    let mut command = std::process::Command::new(program);
    command
        .args(interpreter_arguments(&first_start_script()))
        .current_dir(here.path())
        .env_clear()
        .envs(given(&[]))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::from(standard_error_file))
        .creation_flags(CREATE_NO_WINDOW);
    let mut child =
        spawned_on_a_thread(command, begun).map_err(|why| fail(why, started.elapsed()))?;
    let id = child.id();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if begun.elapsed() < FIRST_START_BOUND => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Ok(None) => {
                let lasted = started.elapsed();
                let ended = asked_to_end(&mut child);
                return Err(fail(
                    format!(
                        "was still running when the bound of {} ms passed{ended}",
                        FIRST_START_BOUND.as_millis()
                    ),
                    lasted,
                ));
            }
            Err(error) => {
                let lasted = started.elapsed();
                let ended = asked_to_end(&mut child);
                return Err(fail(
                    format!("could not be waited for: {error}{ended}"),
                    lasted,
                ));
            }
        }
    };
    let lasted = started.elapsed();
    if begun.elapsed() >= FIRST_START_BOUND {
        return Err(fail(
            format!(
                "ended with {status}, after the bound of {} ms",
                FIRST_START_BOUND.as_millis()
            ),
            lasted,
        ));
    }
    if !status.success() {
        return Err(fail(format!("ended with {status}"), lasted));
    }
    let name = here
        .path()
        .file_name()
        .and_then(std::ffi::OsStr::to_str)
        .ok_or_else(|| fail("the directory has no name".to_owned(), lasted))?;
    let read = |file: &str| {
        std::fs::read_to_string(here.path().join(file))
            .map(|text| text.trim().to_owned())
            .map_err(|error| fail(format!("{file} was not written: {error}"), lasted))
    };
    for (file, wanted) in [
        ("main.pid", id.to_string()),
        ("ran.txt", "ran".to_owned()),
        ("leaf.txt", name.to_owned()),
        ("found.txt", "Start-Process".to_owned()),
    ] {
        let held = read(file)?;
        if held != wanted {
            return Err(fail(
                format!("{file} holds {held:?} and not {wanted:?}"),
                lasted,
            ));
        }
    }
    let age_ms = read("age.txt")?
        .parse::<i64>()
        .map_err(|error| fail(format!("age.txt does not hold a number: {error}"), lasted))?;
    Ok(Run {
        took: lasted,
        age_ms,
    })
}

/// The state of the file in which Windows PowerShell 5.1 keeps its analysis of modules for the user,
/// `%LOCALAPPDATA%\Microsoft\Windows\PowerShell\ModuleAnalysisCache` by the documentation of its
/// environment variables, as a phrase: its size and how long ago it was modified, that no file
/// stands there, or that it could not be read. The path is under THIS program's own `LOCALAPPDATA`,
/// which may not be where the interpreter keeps its store: the stand-in is given no such variable.
/// The phrase is printed after each run that `one_run` gave as `Ok`, as a diagnostic of a reading:
/// no case depends on it.
#[cfg(windows)]
fn store_state() -> String {
    const STORE: &str = r"Microsoft\Windows\PowerShell\ModuleAnalysisCache";
    let Some(local) = std::env::var_os("LOCALAPPDATA") else {
        return "LOCALAPPDATA is not set in this program, so no file was looked for".to_owned();
    };
    match std::fs::metadata(Path::new(&local).join(STORE)) {
        Ok(found) => {
            let modified = found
                .modified()
                .ok()
                .and_then(|at| SystemTime::now().duration_since(at).ok())
                .map_or_else(
                    || "at a time that could not be read".to_owned(),
                    |ago| format!("{} s ago", ago.as_secs()),
                );
            format!(
                "a file of {} bytes stands at %LOCALAPPDATA%\\{STORE}, modified {modified}",
                found.len()
            )
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            format!("no file stands at %LOCALAPPDATA%\\{STORE}")
        }
        Err(error) => format!("the file at %LOCALAPPDATA%\\{STORE} could not be read: {error}"),
    }
}

/// Places this test program in a job of its own, before the first start starts anything. The job
/// has kill-on-close and no other limit, so a process that the first start's spawn gives late is a
/// member of it from its creation, and the system ends it when the program's handle to the job
/// closes at the program's exit, whether or not the thread that was to ask it to end has run. The
/// product's probe makes a job of its own, which nests in this one, and no case reads the job that
/// the program stands in. The job does not bound a process creation that stands in the system,
/// which can hold the program's exit: the time limit of the workflow's step bounds that exit in CI.
///
/// The job is put in its static before the program is placed in it and is never closed by this
/// code, whatever `assign` gives: closing its handle while the program is a member would end the
/// program itself. Gives the first error, which names the call and the error it gave: the
/// system's, or the text of `AgentJob`'s own checks of the job's limits and of its membership.
#[cfg(windows)]
fn placed_in_a_job() -> Result<(), String> {
    use kr_worker::windows::job::AgentJob;

    static PROGRAM_JOB: OnceLock<AgentJob> = OnceLock::new();
    let created = AgentJob::create_owning()
        .map_err(|error| format!("AgentJob::create_owning failed: {error}"))?;
    let job = PROGRAM_JOB.get_or_init(|| created);
    let process = std::process::id();
    job.assign(process).map_err(|error| {
        format!("AgentJob::assign of this program (process {process}) failed: {error}")
    })
}

/// The machine's first start of the stand-in's interpreter, made once in this test program: it
/// first places the program in a job (`placed_in_a_job`), then runs `first_start_script()` until one
/// run is warm, which is one whose age is from 0 up to but not including `AGE_LIMIT`, within
/// `FIRST_START_BOUND`. Gives the time of the start, or why it did not end with a warm run: the
/// error of a run names its number and every earlier run's time and age, and an error of a run's
/// preparation, before its start, carries no duration of that run.
///
/// What is shown, in the runs that were measured, is that one finished run does not leave the next
/// process fast, and that a run which lives 20 s longer does (`first_start_script` says what is
/// read from that). So every stand-in waits for this start, which no case's deadline holds, and in
/// the measured runs it then starts after a warm run of the same interpreter. Each run that
/// `one_run` gave as `Ok` writes its times and the state of the analysis store file, with a failed
/// write ignored; no other run writes them. The bound is checked once more before the start gives
/// its success.
#[cfg(windows)]
fn first_start() -> &'static Result<Duration, String> {
    use std::io::Write;

    static FIRST: OnceLock<Result<Duration, String>> = OnceLock::new();
    FIRST.get_or_init(|| {
        placed_in_a_job()?;
        let begun = Instant::now();
        let mut runs: Vec<String> = Vec::new();
        loop {
            let number = runs.len() + 1;
            let run = one_run(begun).map_err(|why| {
                format!(
                    "run {number} failed: {why}; the runs before it: [{}]",
                    runs.join(", ")
                )
            })?;
            let store = store_state();
            let _ = writeln!(
                std::io::stdout().lock(),
                "launch probe timing: the first start of the stand-in's interpreter and its commands, run {number}, took {} ms from before its command was built to the exit, and the process was {} ms old at its check",
                run.took.as_millis(),
                run.age_ms
            );
            let _ = writeln!(
                std::io::stdout().lock(),
                "launch probe timing: the first start of the stand-in's interpreter and its commands, run {number}, analysis store: {store}"
            );
            runs.push(format!(
                "run {number} took {} ms, age {} ms",
                run.took.as_millis(),
                run.age_ms
            ));
            if run.is_warm() {
                let spent = begun.elapsed();
                if spent >= FIRST_START_BOUND {
                    return Err(format!(
                        "the bound of {} ms passed before the first start ended: [{}]",
                        FIRST_START_BOUND.as_millis(),
                        runs.join(", ")
                    ));
                }
                return Ok(spent);
            }
            if begun.elapsed() >= FIRST_START_BOUND {
                return Err(format!(
                    "no run was warm within the bound of {} ms: [{}]",
                    FIRST_START_BOUND.as_millis(),
                    runs.join(", ")
                ));
            }
        }
    })
}

impl Standin {
    /// A program that runs the script written for this platform.
    #[cfg(unix)]
    fn running(unix: &str, _windows: &str) -> Self {
        Self {
            program: PathBuf::from("/bin/sh"),
            arguments: vec!["-c".to_owned(), unix.to_owned()],
            refused: vec!["elevated".to_owned()],
        }
    }

    /// A program that runs the script written for this platform. Every stand-in waits for the
    /// machine's first start of the interpreter, the two cases that never run theirs included.
    #[cfg(windows)]
    fn running(_unix: &str, windows: &str) -> Self {
        let first = first_start();
        assert!(
            first.is_ok(),
            "the machine's first start of the stand-in's interpreter: {first:?}"
        );
        Self {
            program: interpreter().expect("the interpreter, which the first start has named"),
            arguments: interpreter_arguments(windows),
            refused: vec!["elevated".to_owned()],
        }
    }

    /// The probe a package declares for it: its own arguments, and the mode at `/mode`.
    fn probe(&self, carried: &[&str]) -> LaunchProbe {
        LaunchProbe {
            arguments: self.arguments.clone(),
            carried_options: carried.iter().map(|option| (*option).to_owned()).collect(),
            mode: "/mode".to_owned(),
            refused_in_service_session: self.refused.clone(),
            grant_statement: kr_plugin_sdk::text::Summary::new("Reads the mode for a launch")
                .expect("a literal summary"),
        }
    }

    fn run(&self, directory: &Path) -> Probed {
        probe::run_within(
            &self.program,
            &self.probe(&[]),
            &[],
            directory,
            &given(&[]),
            &ProbeRun::within(GENEROUS),
            probe::MAX_OUTPUT_BYTES,
        )
    }
}

fn directory() -> tempfile::TempDir {
    tempfile::tempdir().expect("a directory")
}

/// KR-REQ-07.64: the mode is what the program prints at the declared pointer, and an application's
/// diagnostic exits nonzero for a problem it reports in that output, so the exit status is not the
/// answer.
#[test]
fn kr_req_07_64_the_mode_is_read_from_what_the_program_prints_whatever_it_exits_with() {
    let standin = Standin::running(
        r#"printf '{"mode":"elevated"}'; exit 1"#,
        r#"[Console]::Out.Write('{"mode":"elevated"}'); exit 1"#,
    );
    let probed = standin.run(directory().path());
    assert_eq!(probed.mode.as_deref(), Some("elevated"), "{probed:?}");
    assert_eq!(probed.unread, None);
}

/// The variables a stand-in needs to start at all, and `extra` beside them: the whole environment a
/// probe is given, since it is given no other.
fn given(extra: &[(&str, &str)]) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    ["PATH", "SystemRoot", "windir"]
        .iter()
        .filter_map(|name| std::env::var_os(name).map(|value| ((*name).into(), value)))
        .chain(
            extra
                .iter()
                .map(|(name, value)| ((*name).into(), (*value).into())),
        )
        .collect()
}

/// KR-REQ-07.64: the probe runs in the environment it is given and in no other: a variable of this
/// process that is not in the set is absent, and one that is in it is present.
#[test]
fn kr_req_07_64_the_probe_runs_in_the_environment_it_is_given() {
    // `CARGO_MANIFEST_DIR` is a variable of this test program, which the set does not hold.
    let standin = Standin::running(
        r#"printf '{"mode":"%s|%s"}' "${KR_PROBE_GIVEN:-none}" "${CARGO_MANIFEST_DIR:-none}""#,
        r#"[Console]::Out.Write('{"mode":"' + $(if ($env:KR_PROBE_GIVEN) { $env:KR_PROBE_GIVEN } else { 'none' }) + '|' + $(if ($env:CARGO_MANIFEST_DIR) { $env:CARGO_MANIFEST_DIR } else { 'none' }) + '"}')"#,
    );
    assert!(
        std::env::var_os("CARGO_MANIFEST_DIR").is_some(),
        "this program has a variable that the set below does not"
    );
    let probed = probe::run_within(
        &standin.program,
        &standin.probe(&[]),
        &[],
        directory().path(),
        &given(&[("KR_PROBE_GIVEN", "yes")]),
        &ProbeRun::within(GENEROUS),
        probe::MAX_OUTPUT_BYTES,
    );
    assert_eq!(probed.mode.as_deref(), Some("yes|none"), "{probed:?}");
}

/// KR-REQ-07.64: the program runs in the directory the launch runs in and is given no input, so a
/// diagnostic that reads its input is at the end of it and never waits for one.
#[test]
fn kr_req_07_64_the_program_runs_in_the_launch_directory_and_is_given_no_input() {
    let here = directory();
    let name = here
        .path()
        .file_name()
        .and_then(std::ffi::OsStr::to_str)
        .expect("a name")
        .to_owned();
    let standin = Standin::running(
        r#"read line; printf '{"mode":"%s|%s"}' "$(basename "$PWD")" "${line:-end}""#,
        r#"$line = [Console]::In.ReadLine(); if ($null -eq $line) { $line = 'end' }; [Console]::Out.Write('{"mode":"' + (Split-Path -Leaf $PWD) + '|' + $line + '"}')"#,
    );
    let probed = standin.run(here.path());
    assert_eq!(probed.mode, Some(format!("{name}|end")), "{probed:?}");
}

/// KR-REQ-07.64: what the program prints that the declaration cannot read records no mode and says
/// why: not JSON, and a string that is not a mode.
#[test]
fn kr_req_07_64_output_the_declaration_cannot_read_records_no_mode() {
    let not_json = Standin::running("printf 'not json'", "[Console]::Out.Write('not json')");
    let probed = not_json.run(directory().path());
    assert_eq!(probed.mode, None);
    assert!(probed.unread.is_some(), "{probed:?}");
    assert!(
        !probed.late,
        "it answered, with nothing a mode can be read from"
    );
    let not_a_string = Standin::running(
        r#"printf '{"mode":7}'"#,
        r#"[Console]::Out.Write('{"mode":7}')"#,
    );
    assert_eq!(not_a_string.run(directory().path()).mode, None);
}

/// KR-REQ-07.64: a program that prints more than the cap records no mode and is not read further.
#[test]
fn kr_req_07_64_a_program_that_prints_more_than_the_cap_records_no_mode() {
    let standin = Standin::running(
        r"head -c 20000 /dev/zero | tr '\0' x",
        "[Console]::Out.Write('x' * 20000)",
    );
    let probed = probe::run_within(
        &standin.program,
        &standin.probe(&[]),
        &[],
        directory().path(),
        &given(&[]),
        &ProbeRun::within(GENEROUS),
        1000,
    );
    assert_eq!(probed.mode, None);
    assert!(
        probed
            .unread
            .as_deref()
            .is_some_and(|why| why.contains("more than 1000 bytes")),
        "{probed:?}"
    );
    assert!(!probed.late, "it printed, and printed too much");
}

/// The process identifier a stand-in wrote to `file` in `directory`, once it has written all of it.
fn written_pid(directory: &Path, file: &str) -> Option<u32> {
    std::fs::read_to_string(directory.join(file))
        .ok()?
        .trim()
        .parse()
        .ok()
}

/// One run of a case's probe, the last that the case made.
struct Attempt {
    /// The directory the stand-in ran in, and wrote its process numbers to.
    here: tempfile::TempDir,
    probed: Probed,
    /// The deadline this run was given: the one every bound of the case is read against.
    deadline: Duration,
    /// Whether the stand-in had written every file the case waits for.
    started: bool,
}

/// How long after `begun` the stand-in wrote `file` in `directory`, to the resolution of the file
/// system's clock, or `None` where it has not written it.
fn written_after(directory: &Path, file: &str, begun: SystemTime) -> Option<Duration> {
    written_pid(directory, file)?;
    let modified = std::fs::metadata(directory.join(file))
        .ok()?
        .modified()
        .ok()?;
    Some(modified.duration_since(begun).unwrap_or_default())
}

/// Runs a case's probe, with the deadline given to it doubling from `first` up to `GENEROUS`, until
/// the stand-in it ran has written every file in `files` or no longer deadline is left, and gives the
/// last run.
///
/// How soon a stand-in starts what it starts is the machine's to say: a Windows PowerShell that runs
/// a cmdlet took 15 to 44 seconds to its first effect on a hosted runner. So the deadline is not what
/// the case decides by. Each run has a directory of its own and a clock of its own, which `attempt`
/// makes with the deadline it is given, and what the case decides is the state of the processes of
/// the last run, read against the deadline of that run. A case whose stand-in never started says so
/// in its own body, by `started`.
///
/// One line per run says how long the stand-in took to write each file, and how many variables the
/// probe was given, so that a run on another machine measures what the stand-in needs.
fn until_started(
    label: &str,
    first: Duration,
    files: &[&str],
    mut attempt: impl FnMut(&Path, Duration, &[(std::ffi::OsString, std::ffi::OsString)]) -> Probed,
) -> Attempt {
    let environment = given(&[]);
    let mut deadline = first;
    let mut number = 0;
    loop {
        number += 1;
        let here = directory();
        let begun = SystemTime::now();
        let probed = attempt(here.path(), deadline, &environment);
        let written: Vec<String> = files
            .iter()
            .map(|file| match written_after(here.path(), file, begun) {
                Some(after) => format!("{file} written {} ms after the start", after.as_millis()),
                None => format!("{file} not written"),
            })
            .collect();
        println!(
            "launch probe timing: {label}: attempt {number}, deadline {} ms, {}, the stand-in was given {} variables",
            deadline.as_millis(),
            written.join(", "),
            environment.len()
        );
        let started = files
            .iter()
            .all(|file| written_pid(here.path(), file).is_some());
        if started || deadline >= GENEROUS {
            return Attempt {
                here,
                probed,
                deadline,
                started,
            };
        }
        deadline = (deadline * 2).min(GENEROUS);
    }
}

/// KR-REQ-07.64: a program that never finishes is ended when its deadline passes, with what it
/// started, and records no mode. Neither the program nor its child is left running.
///
/// The deadline has to pass after the program has started what it starts, and how soon it does that
/// is the machine's to say. So the probe is given a longer deadline, up to `GENEROUS`, each time
/// the program is found not to have started it yet, and what is decided is the state of the
/// processes once a probe that the program was running in has been ended.
#[test]
fn kr_req_07_64_a_program_that_never_finishes_is_ended_with_everything_it_started() {
    let standin = Standin::running(
        r#"echo $$ > main.pid; sleep 600 & echo $! > child.pid; wait"#,
        r#"$PID | Out-File -Encoding ascii main.pid; $child = Start-Process "$env:SystemRoot\System32\ping.exe" -ArgumentList '-n','600','127.0.0.1' -PassThru -WindowStyle Hidden; $child.Id | Out-File -Encoding ascii child.pid; Start-Sleep 600"#,
    );
    let Attempt {
        here,
        probed,
        deadline,
        started,
    } = until_started(
        "a program that never finishes",
        if cfg!(windows) {
            Duration::from_secs(10)
        } else {
            Duration::from_secs(3)
        },
        &["main.pid", "child.pid"],
        |directory, deadline, environment| {
            probe::run_within(
                &standin.program,
                &standin.probe(&[]),
                &[],
                directory,
                environment,
                &ProbeRun::within(deadline),
                probe::MAX_OUTPUT_BYTES,
            )
        },
    );
    assert!(
        started,
        "premise: the stand-in wrote main.pid and child.pid within the longest deadline tried, {deadline:?}: {probed:?}"
    );
    assert_eq!(probed.mode, None);
    assert!(
        probed
            .unread
            .as_deref()
            .is_some_and(|why| why.contains("did not finish")),
        "{probed:?}"
    );
    assert!(probed.late, "a probe that never finishes is late");
    let end = thread_end(&probed);
    assert!(
        end.collected_in_bound,
        "the probe was ended and collected within the cleanup bound: {end:?}"
    );
    assert!(
        end.took <= deadline + probe::CLEANUP_BOUND + SLACK,
        "the thread's total, cleanup included: {:?}",
        end.took
    );
    let left = survivors(here.path(), &["main.pid", "child.pid"]);
    assert!(
        left.is_empty(),
        "left running after the thread ended: {left:?}"
    );
}

/// KR-REQ-07.64: a program that cannot be started says so, by what it was.
#[test]
fn kr_req_07_64_a_program_that_cannot_start_records_no_mode_and_says_so() {
    let standin = Standin::running("true", "exit 0");
    let missing = directory().path().join("no-such-application");
    let probed = probe::run_within(
        &missing,
        &standin.probe(&[]),
        &[],
        directory().path(),
        &given(&[]),
        &ProbeRun::within(GENEROUS),
        probe::MAX_OUTPUT_BYTES,
    );
    assert_eq!(probed.mode, None);
    assert!(
        probed
            .unread
            .as_deref()
            .is_some_and(|why| why.contains("could not be started")),
        "{probed:?}"
    );
    assert!(!probed.late, "it never ran, so it was not late");
}

/// A digest of the names and bytes under `root`, to tell a tree that a probe ran in from one it
/// changed.
fn tree_state(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    fn walk(directory: &Path, found: &mut Vec<(PathBuf, Vec<u8>)>) {
        let mut paths: Vec<_> = std::fs::read_dir(directory)
            .expect("lists the directory")
            .map(|entry| entry.expect("an entry").path())
            .collect();
        paths.sort();
        for path in paths {
            if path.is_dir() {
                found.push((path.clone(), Vec::new()));
                walk(&path, found);
            } else {
                let bytes = std::fs::read(&path).expect("reads the file");
                found.push((path, bytes));
            }
        }
    }
    let mut found = Vec::new();
    walk(root, &mut found);
    found
}

/// How long the slow stand-in takes to print its answer, in seconds.
const SLOW_SECONDS: u64 = 10;

/// KR-REQ-07.64: a probe is held to the deadline it is given. An answer that comes after the
/// deadline is not taken, and the same program is read under a deadline longer than it takes.
///
/// The stand-in names a mode, but only after `SLOW_SECONDS`. Given a deadline of two seconds, the
/// runner returns late with no mode, though the answer the stand-in would give names one. Given
/// `GENEROUS`, the runner reads that same answer, so what ended the first run is the deadline it
/// was given and not a refusal of the stand-in's answer. A runner that keeps a bound of its own,
/// whatever deadline it is given, fails one of the two runs: one at or past the stand-in's answer
/// takes the answer in the first, and a shorter one gives up in the second. A bound that exceeds
/// the given deadline by less than the stand-in's delay is not told apart from the deadline here.
///
/// The case decides by the two results and by no measured time. The stand-ins write nothing, so a
/// change to the directory the runner ran in after either run is the runner's own.
#[test]
fn kr_req_07_64_a_probe_is_held_to_the_deadline_it_is_given_and_a_late_answer_is_not_taken() {
    let tree = kr_ipc::testing::PrivateTempDir::create();
    let root = tree.path();
    std::fs::create_dir_all(root.join("projects").join("notes")).expect("makes the directories");
    std::fs::write(root.join("projects").join("notes").join("a.txt"), b"a file").expect("a file");
    std::fs::write(root.join("top.txt"), b"another file").expect("another file");
    let before = tree_state(root);

    let slow = Standin::running(
        &format!(r#"sleep {SLOW_SECONDS}; printf '{{"mode":"elevated"}}'"#),
        &format!(r#"Start-Sleep {SLOW_SECONDS}; [Console]::Out.Write('{{"mode":"elevated"}}')"#),
    );
    let within = |deadline: Duration| {
        probe::run_within(
            &slow.program,
            &slow.probe(&[]),
            &[],
            root,
            &given(&[]),
            &ProbeRun::within(deadline),
            probe::MAX_OUTPUT_BYTES,
        )
    };

    let late = within(Duration::from_secs(2));
    assert_eq!(
        late.mode, None,
        "the answer that comes after the deadline is not taken: {late:?}"
    );
    assert!(late.late, "{late:?}");
    assert_eq!(
        tree_state(root),
        before,
        "the directory is as it was after a late probe"
    );

    let read = within(GENEROUS);
    assert_eq!(
        read.mode.as_deref(),
        Some("elevated"),
        "the same program is read under a deadline longer than it takes: {read:?}"
    );
    assert!(!read.late, "{read:?}");
    assert_eq!(
        tree_state(root),
        before,
        "the directory is as it was after an answered probe"
    );
}

/// How long a case waits for the probe's own thread to end after the call has returned.
const THREAD_PATIENCE: Duration = Duration::from_secs(30);

/// How much later than its bound a call may be for a loaded machine's scheduling.
const SLACK: Duration = Duration::from_millis(1500);

/// How long the create itself may take on a loaded machine; the limits of the cases that include a
/// create allow for it.
const CREATE_ALLOWANCE: Duration = Duration::from_secs(5);

/// How the probe's thread ended, waited for until it has.
fn thread_end(probed: &Probed) -> ThreadEnd {
    let started = Instant::now();
    loop {
        if let Some(end) = probed.thread.get() {
            return *end;
        }
        assert!(
            started.elapsed() < THREAD_PATIENCE,
            "the probe's thread never ended"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Waits until the probe's thread is held at `point` in `directory` or has ended, whichever comes
/// first, and says whether it came to the point. A thread that did neither within `THREAD_PATIENCE`
/// did not come to it either.
#[cfg(windows)]
fn came_to(point: probe::seams::Point, directory: &Path, probed: &Probed) -> bool {
    let started = Instant::now();
    while !probe::seams::point_reached(point, directory) {
        if probed.thread.get().is_some() || started.elapsed() >= THREAD_PATIENCE {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

/// The time the probe's thread took in all, waited for until it has ended.
fn thread_total(probed: &Probed) -> Duration {
    thread_end(probed).took
}

/// The processes a stand-in wrote to `files` that are still there `SLACK` after the probe's thread
/// has ended.
fn survivors(directory: &Path, files: &[&str]) -> Vec<String> {
    let started = Instant::now();
    let mut left = Vec::new();
    for file in files {
        let pid = written_pid(directory, file).unwrap_or_else(|| panic!("{file} was not written"));
        while kr_ipc::identity::process_start_identity(pid).is_ok() {
            if started.elapsed() >= SLACK {
                left.push(format!("{file} ({pid})"));
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    left
}

/// How long the first run of a case is given for its stand-in to start what it starts, where the case
/// needs that to have happened. A case whose stand-in had not started runs again with twice as much,
/// up to `GENEROUS`.
fn start_allowance() -> Duration {
    if cfg!(windows) {
        Duration::from_secs(15)
    } else {
        Duration::from_secs(5)
    }
}

/// How long the case of a late create holds the create back.
const LATE_CREATE: Duration = Duration::from_secs(5);

/// KR-REQ-07.64: a process created after the deadline is ended by the thread that created it, at
/// once, and the call has returned at the deadline without waiting for the create.
///
/// The create is held back for `LATE_CREATE`, which is far longer than the deadline and the slack a
/// call may take, so that a call that waited for the create would be seen on a machine of any speed.
/// The stand-in would write `ran.txt` a second after it starts, and it never does, because it is
/// ended as it is made.
#[test]
fn kr_req_07_64_a_probe_created_after_the_deadline_is_ended_by_its_creator() {
    let here = directory();
    let standin = Standin::running(
        "sleep 1; echo ran > ran.txt; sleep 600",
        "Start-Sleep 1; 'ran' | Out-File ran.txt; Start-Sleep 600",
    );
    let deadline = Duration::from_secs(1);
    probe::seams::delay_at(probe::seams::Point::Create, here.path(), Some(LATE_CREATE));
    let run = ProbeRun::within(deadline);
    let probed = probe::run_within(
        &standin.program,
        &standin.probe(&[]),
        &[],
        here.path(),
        &given(&[]),
        &run,
        probe::MAX_OUTPUT_BYTES,
    );
    probe::seams::delay_at(probe::seams::Point::Create, here.path(), None);
    assert!(probed.late, "{probed:?}");
    assert_eq!(probed.mode, None);
    assert!(
        probed.took >= deadline && probed.took < deadline + SLACK,
        "the call returned at the deadline, not when the create did: {:?}",
        probed.took
    );
    let total = thread_total(&probed);
    assert!(
        total < LATE_CREATE + CREATE_ALLOWANCE + probe::CLEANUP_BOUND + SLACK,
        "the thread ended what it made at once: {total:?}"
    );
    // Longer than the stand-in's own second, and than a Windows shell takes to begin.
    std::thread::sleep(Duration::from_secs(if cfg!(windows) { 8 } else { 3 }));
    assert!(
        !here.path().join("ran.txt").exists(),
        "a probe created after the deadline ran"
    );
}

/// KR-REQ-07.64: a probe that prints a mode and goes on running is late, is ended within the cleanup
/// bound after the deadline, and nothing it ran is left.
#[test]
fn kr_req_07_64_a_probe_that_prints_and_keeps_running_is_ended_within_the_cleanup_bound() {
    let standin = Standin::running(
        r#"echo $$ > main.pid; printf '{"mode":"elevated"}'; sleep 600"#,
        r#"[IO.File]::WriteAllText('main.pid', [string]$PID); [Console]::Out.Write('{"mode":"elevated"}'); Start-Sleep 600"#,
    );
    let Attempt {
        here,
        probed,
        deadline,
        started,
    } = until_started(
        "a probe that prints and keeps running",
        start_allowance(),
        &["main.pid"],
        |directory, deadline, environment| {
            probe::run_within(
                &standin.program,
                &standin.probe(&[]),
                &[],
                directory,
                environment,
                &ProbeRun::within(deadline),
                probe::MAX_OUTPUT_BYTES,
            )
        },
    );
    assert!(
        started,
        "premise: the stand-in wrote main.pid within the longest deadline tried, {deadline:?}: {probed:?}"
    );
    assert!(probed.late, "its output had not ended: {probed:?}");
    assert!(
        probed.took <= deadline + probe::CLEANUP_BOUND + SLACK,
        "{:?}",
        probed.took
    );
    let end = thread_end(&probed);
    assert!(
        end.collected_in_bound,
        "the probe was ended and collected within the cleanup bound: {end:?}"
    );
    assert!(
        end.took <= deadline + probe::CLEANUP_BOUND + SLACK,
        "the thread's total, cleanup included: {:?}",
        end.took
    );
    let left = survivors(here.path(), &["main.pid"]);
    assert!(
        left.is_empty(),
        "left running after the thread ended: {left:?}"
    );
}

/// KR-REQ-07.64: the whole call, a wait for a thread before it included, is bounded by the deadline
/// and the cleanup bound, and a call whose deadline passed in the wait starts nothing.
#[test]
fn kr_req_07_64_the_total_time_is_bounded_by_the_deadline_plus_the_cleanup_bound() {
    let standin = Standin::running(
        "echo $$ > main.pid; sleep 600",
        "[IO.File]::WriteAllText('main.pid', [string]$PID); Start-Sleep 600",
    );
    let Attempt {
        here,
        probed,
        deadline,
        started,
    } = until_started(
        "the total time",
        start_allowance(),
        &["main.pid"],
        |directory, deadline, environment| {
            let run = ProbeRun::within(deadline);
            // A queue: a second of the deadline goes before the call is made.
            std::thread::sleep(Duration::from_secs(1));
            probe::run_within(
                &standin.program,
                &standin.probe(&[]),
                &[],
                directory,
                environment,
                &run,
                probe::MAX_OUTPUT_BYTES,
            )
        },
    );
    assert!(
        started,
        "premise: the stand-in wrote main.pid within the longest deadline tried, {deadline:?}: {probed:?}"
    );
    assert!(probed.late, "{probed:?}");
    assert!(
        probed.took >= deadline && probed.took <= deadline + probe::CLEANUP_BOUND + SLACK,
        "from the caller's first instant, the wait included: {:?}",
        probed.took
    );
    let total = thread_total(&probed);
    assert!(
        total <= deadline + probe::CLEANUP_BOUND + SLACK,
        "the thread's total, cleanup included: {total:?}"
    );
    let end = thread_end(&probed);
    assert!(
        end.collected_in_bound,
        "the probe was ended and collected within the cleanup bound: {end:?}"
    );
    let left = survivors(here.path(), &["main.pid"]);
    assert!(
        left.is_empty(),
        "left running after the thread ended: {left:?}"
    );

    let queued = directory();
    let standin = Standin::running(
        "echo ran > ran.txt; sleep 600",
        "'ran' | Out-File ran.txt; Start-Sleep 600",
    );
    let run = ProbeRun::within(Duration::from_millis(200));
    std::thread::sleep(Duration::from_millis(400));
    // The count of started threads shows a thread that started, whatever it does afterwards. The delay
    // before the create only keeps such a thread from ending before the check; the check does not rest
    // on it.
    probe::seams::delay_at(
        probe::seams::Point::Create,
        queued.path(),
        Some(Duration::from_secs(3)),
    );
    let probed = probe::run_within(
        &standin.program,
        &standin.probe(&[]),
        &[],
        queued.path(),
        &given(&[]),
        &run,
        probe::MAX_OUTPUT_BYTES,
    );
    probe::seams::delay_at(probe::seams::Point::Create, queued.path(), None);
    assert!(probed.late, "{probed:?}");
    assert_eq!(
        probe::seams::threads_started(queued.path()),
        0,
        "a call whose deadline passed in the queue started a thread"
    );
}

/// KR-REQ-07.64: a descendant that holds the output open after the probe has printed and ended does
/// not hold the call: it returns at the deadline, and the descendant is ended with the probe.
#[test]
fn kr_req_07_64_a_probe_whose_descendant_holds_the_output_does_not_hold_the_call() {
    let standin = Standin::running(
        r#"(sleep 600 & echo $! > child.pid); printf '{"mode":"elevated"}'; exit 0"#,
        r#"$child = Start-Process "$env:SystemRoot\System32\ping.exe" -ArgumentList '-n','600','127.0.0.1' -PassThru -NoNewWindow; $child.Id | Out-File -Encoding ascii child.pid; [Console]::Out.Write('{"mode":"elevated"}')"#,
    );
    let Attempt {
        here,
        probed,
        deadline,
        started,
    } = until_started(
        "a probe whose descendant holds the output",
        start_allowance(),
        &["child.pid"],
        |directory, deadline, environment| {
            probe::run_within(
                &standin.program,
                &standin.probe(&[]),
                &[],
                directory,
                environment,
                &ProbeRun::within(deadline),
                probe::MAX_OUTPUT_BYTES,
            )
        },
    );
    assert!(
        started,
        "premise: the stand-in wrote child.pid within the longest deadline tried, {deadline:?}: {probed:?}"
    );
    assert!(probed.late, "the output had not ended: {probed:?}");
    assert!(
        probed.took <= deadline + probe::CLEANUP_BOUND + SLACK,
        "{:?}",
        probed.took
    );
    let end = thread_end(&probed);
    assert!(
        end.collected_in_bound,
        "the probe was ended and collected within the cleanup bound: {end:?}"
    );
    assert!(
        end.took <= deadline + probe::CLEANUP_BOUND + SLACK,
        "the thread's total, cleanup included: {:?}",
        end.took
    );
    let left = survivors(here.path(), &["child.pid"]);
    assert!(
        left.is_empty(),
        "left running after the thread ended: {left:?}"
    );
}

/// Whether the process table still holds `pid`, a process that has ended and has not been collected
/// included.
#[cfg(unix)]
fn in_process_table(pid: u32) -> bool {
    i32::try_from(pid)
        .ok()
        .and_then(rustix::process::Pid::from_raw)
        .is_some_and(|pid| rustix::process::test_kill_process(pid).is_ok())
}

/// KR-REQ-07.64: on Unix a probe that the kernel has not let go of within the cleanup bound is
/// collected later by the thread that owns it, and the call keeps its bound.
///
/// The case holds the probe's collection back for four seconds, past the deadline of two and the
/// bound of one. The probe is ended at the deadline, so that it is a process that has ended and is
/// not yet collected until the hold is over.
#[cfg(unix)]
#[test]
fn kr_req_07_64_a_probe_not_collected_within_the_bound_is_collected_later() {
    let here = directory();
    let standin = Standin::running("echo $$ > main.pid; sleep 600", "");
    let deadline = Duration::from_secs(2);
    let hold = Duration::from_secs(4);
    probe::seams::hold_collection(here.path(), Some(hold));
    // A second directory is held too: setting it must not release this one.
    let other = directory();
    probe::seams::hold_collection(other.path(), Some(hold));
    let run = ProbeRun::within(deadline);
    let probed = probe::run_within(
        &standin.program,
        &standin.probe(&[]),
        &[],
        here.path(),
        &given(&[]),
        &run,
        probe::MAX_OUTPUT_BYTES,
    );
    probe::seams::hold_collection(here.path(), None);
    probe::seams::hold_collection(other.path(), None);
    assert!(probed.late, "{probed:?}");
    assert!(
        probed.took >= deadline && probed.took <= deadline + probe::CLEANUP_BOUND + SLACK,
        "the caller keeps its deadline: {:?}",
        probed.took
    );
    let pid = written_pid(here.path(), "main.pid").expect("main.pid was written");
    assert!(
        in_process_table(pid),
        "the premise: the probe is still in the process table"
    );
    let end = thread_end(&probed);
    assert!(
        !end.collected_in_bound,
        "the collection was held past the bound: {end:?}"
    );
    assert!(
        end.took >= hold,
        "the thread kept the probe until it collected it: {end:?}"
    );
    assert!(
        !in_process_table(pid),
        "the probe was collected, not left to the end of this process"
    );
}

/// KR-REQ-07.64: a probe that moved itself to another process group is ended all the same.
///
/// The stand-in joins the group of the process that made it, which is in the same session, writes
/// the number of its group and runs on. The thread must end it within the cleanup bound, though the
/// kill of the group it was started in no longer reaches it.
#[cfg(unix)]
#[test]
fn kr_req_07_64_a_probe_that_left_its_process_group_is_ended_by_its_own_number() {
    let here = directory();
    let standin = Standin::running(
        r#"exec perl -e 'setpgrp(0, getpgrp(getppid())); open(F, ">main.pid"); print F $$; close(F); open(G, ">group.txt"); print G getpgrp(0); close(G); sleep 12'"#,
        "",
    );
    let deadline = start_allowance();
    let probed = probe::run_within(
        &standin.program,
        &standin.probe(&[]),
        &[],
        here.path(),
        &given(&[]),
        &ProbeRun::within(deadline),
        probe::MAX_OUTPUT_BYTES,
    );
    assert!(probed.late, "{probed:?}");
    let pid = written_pid(here.path(), "main.pid").expect("main.pid was written");
    let group = written_pid(here.path(), "group.txt").expect("group.txt was written");
    assert_ne!(
        group, pid,
        "the premise: the stand-in left its own group (its group {group}, its number {pid})"
    );
    let end = thread_end(&probed);
    assert!(
        end.collected_in_bound,
        "the probe that left its group was ended and collected within the cleanup bound: {end:?}"
    );
    assert!(
        end.took <= deadline + probe::CLEANUP_BOUND + SLACK,
        "the thread's total, cleanup included: {:?}",
        end.took
    );
    let left = survivors(here.path(), &["main.pid"]);
    assert!(
        left.is_empty(),
        "left running after the thread ended: {left:?}"
    );
}

/// KR-REQ-07.64: a start that fails after the process was created, and cannot end it, gives up on
/// ending it within the cleanup bound and not after the launch's own longer wait.
///
/// The start is made to fail after its create, with a handle that cannot end the process, so the
/// process shows no sign of ending. A launch waits ten seconds for that; the probe's one second is
/// what the call and its thread keep.
#[cfg(windows)]
#[test]
fn kr_req_07_64_a_start_that_fails_after_the_create_gives_up_within_the_cleanup_bound() {
    let here = directory();
    let standin = Standin::running("", "Start-Sleep 600");
    kr_worker::windows::launch::seams::fail_start_in(here.path(), true);
    let other = directory();
    kr_worker::windows::launch::seams::fail_start_in(other.path(), true);
    let probed = probe::run_within(
        &standin.program,
        &standin.probe(&[]),
        &[],
        here.path(),
        &given(&[]),
        &ProbeRun::within(start_allowance()),
        probe::MAX_OUTPUT_BYTES,
    );
    kr_worker::windows::launch::seams::fail_start_in(here.path(), false);
    kr_worker::windows::launch::seams::fail_start_in(other.path(), false);
    let why = probed.unread.as_deref().unwrap_or_default();
    assert!(
        why.contains("could not be ended either"),
        "the premise: the process could not be ended: {probed:?}"
    );
    assert!(
        probed.took < CREATE_ALLOWANCE + probe::CLEANUP_BOUND + SLACK,
        "the call gave up on the end within the cleanup bound: {:?}",
        probed.took
    );
    let total = thread_total(&probed);
    assert!(
        total < CREATE_ALLOWANCE + probe::CLEANUP_BOUND + SLACK,
        "the thread gave up on the end within the cleanup bound: {total:?}"
    );
}

/// KR-REQ-07.64: an answer whose output ended after the deadline is late, however soon the call has
/// it: the call's wait is held back past the deadline, so that it takes the thread's answer after the
/// moment it ought to have given up.
///
/// The stand-in prints a mode at once. A control run under the same deadline reads it. Then the
/// thread is held back after its final read, past the deadline, and the call is held back before it
/// waits, until the deadline has passed. The call then has the answer in hand, and the answer is
/// late all the same.
#[test]
fn kr_req_07_64_an_answer_that_ended_after_the_deadline_is_late_though_the_call_has_it() {
    let here = directory();
    let standin = Standin::running(
        r#"printf '{"mode":"elevated"}'"#,
        r#"[Console]::Out.Write('{"mode":"elevated"}')"#,
    );
    let deadline = if cfg!(windows) {
        start_allowance()
    } else {
        Duration::from_secs(2)
    };
    let within = || {
        probe::run_within(
            &standin.program,
            &standin.probe(&[]),
            &[],
            here.path(),
            &given(&[]),
            &ProbeRun::within(deadline),
            probe::MAX_OUTPUT_BYTES,
        )
    };
    let control = within();
    assert_eq!(
        control.mode.as_deref(),
        Some("elevated"),
        "the premise: the program prints its mode within the deadline: {control:?}"
    );
    assert!(!control.late, "{control:?}");

    probe::seams::delay_at(
        probe::seams::Point::FinalRead,
        here.path(),
        Some(deadline + Duration::from_millis(300)),
    );
    probe::seams::delay_at(
        probe::seams::Point::Receive,
        here.path(),
        Some(deadline + Duration::from_millis(100)),
    );
    let probed = within();
    probe::seams::delay_at(probe::seams::Point::FinalRead, here.path(), None);
    probe::seams::delay_at(probe::seams::Point::Receive, here.path(), None);
    assert!(
        probed.late,
        "an answer that ended after the deadline is late: {probed:?}"
    );
    assert_eq!(probed.mode, None, "{probed:?}");
}

/// KR-REQ-07.64: an answer whose output ended after the caller gave up is late, though the deadline
/// has not passed.
///
/// The stand-in prints a mode at once. The thread is held back after its final read. The case waits
/// until the thread has come to that point and only then sets the cancel flag, long before the
/// deadline. The thread notes that the output ended before the deadline, but the flag is set, so the
/// answer is late.
#[test]
fn kr_req_07_64_an_answer_that_ended_after_the_caller_gave_up_is_late_before_the_deadline() {
    let here = directory();
    let standin = Standin::running(
        r#"printf '{"mode":"elevated"}'"#,
        r#"[Console]::Out.Write('{"mode":"elevated"}')"#,
    );
    let deadline = start_allowance();
    let hold = Duration::from_secs(1);
    probe::seams::delay_at(probe::seams::Point::FinalRead, here.path(), Some(hold));
    let run = ProbeRun::within(deadline);
    let cancel = std::sync::Arc::clone(&run.cancel);
    let watched = here.path().to_path_buf();
    let giving_up = std::thread::spawn(move || {
        let until = std::time::Instant::now() + deadline;
        while !probe::seams::point_reached(probe::seams::Point::FinalRead, &watched) {
            if std::time::Instant::now() >= until {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        cancel.store(true, std::sync::atomic::Ordering::SeqCst);
        true
    });
    let probed = probe::run_within(
        &standin.program,
        &standin.probe(&[]),
        &[],
        here.path(),
        &given(&[]),
        &run,
        probe::MAX_OUTPUT_BYTES,
    );
    probe::seams::delay_at(probe::seams::Point::FinalRead, here.path(), None);
    let set_at_the_seam = giving_up
        .join()
        .expect("the thread that sets the flag ended");
    assert!(
        set_at_the_seam,
        "the premise: the thread had come to its final read before the flag was set"
    );
    assert!(
        probed.took < deadline,
        "the premise: the deadline had not passed when the call returned: {probed:?}"
    );
    assert!(
        probed.late,
        "an answer that ended after the caller gave up is late: {probed:?}"
    );
    assert_eq!(probed.mode, None, "{probed:?}");
}

/// KR-REQ-07.64: a program that prints more than the cap, and whose output the thread reads after the
/// deadline, is late, as output that ended after the deadline is.
///
/// A control run under the same deadline records that the program printed too much. Then the thread
/// is held back after its final read, past the deadline, and the call is held back before it waits,
/// so that the call has the answer in hand. The answer is late all the same.
#[test]
fn kr_req_07_64_output_past_the_cap_that_is_read_after_the_deadline_is_late() {
    let here = directory();
    let standin = Standin::running(
        "printf 'abcdefghijklmnopqrstuvwxyz'",
        "[Console]::Out.Write('abcdefghijklmnopqrstuvwxyz')",
    );
    let deadline = if cfg!(windows) {
        start_allowance()
    } else {
        Duration::from_secs(2)
    };
    let cap = 8;
    let within = || {
        probe::run_within(
            &standin.program,
            &standin.probe(&[]),
            &[],
            here.path(),
            &given(&[]),
            &ProbeRun::within(deadline),
            cap,
        )
    };
    let control = within();
    assert!(
        !control.late
            && control
                .unread
                .as_deref()
                .is_some_and(|why| why.contains("more than 8 bytes")),
        "the premise: the program prints more than the cap within the deadline: {control:?}"
    );

    probe::seams::delay_at(
        probe::seams::Point::FinalRead,
        here.path(),
        Some(deadline + Duration::from_millis(300)),
    );
    probe::seams::delay_at(
        probe::seams::Point::Receive,
        here.path(),
        Some(deadline + Duration::from_millis(100)),
    );
    let probed = within();
    probe::seams::delay_at(probe::seams::Point::FinalRead, here.path(), None);
    probe::seams::delay_at(probe::seams::Point::Receive, here.path(), None);
    assert!(
        probed.late,
        "output past the cap that was read after the deadline is late: {probed:?}"
    );
    assert_eq!(probed.mode, None, "{probed:?}");
}

/// What a call is asked to keep until the probe's thread has ended the process: it records when it
/// is dropped, whether the stand-in's process was gone by then, and whether the cell that the end is
/// noted in was already set.
struct Kept {
    directory: PathBuf,
    end: Arc<OnceLock<ThreadEnd>>,
    dropped: Arc<AtomicBool>,
    process_gone: Arc<AtomicBool>,
    noted_before: Arc<AtomicBool>,
}

/// What a case reads of a [`Kept`] it has handed over.
struct Watch {
    dropped: Arc<AtomicBool>,
    process_gone: Arc<AtomicBool>,
    noted_before: Arc<AtomicBool>,
}

impl Drop for Kept {
    fn drop(&mut self) {
        let gone = written_pid(&self.directory, "main.pid")
            .is_some_and(|pid| kr_ipc::identity::process_start_identity(pid).is_err());
        self.process_gone.store(gone, Ordering::SeqCst);
        self.noted_before
            .store(self.end.get().is_some(), Ordering::SeqCst);
        self.dropped.store(true, Ordering::SeqCst);
    }
}

/// What a call to `run` is given to keep in `directory`, and what its case reads of it.
fn kept_in(directory: &Path, run: &ProbeRun) -> (Kept, Watch) {
    let dropped = Arc::new(AtomicBool::new(false));
    let process_gone = Arc::new(AtomicBool::new(false));
    let noted_before = Arc::new(AtomicBool::new(false));
    (
        Kept {
            directory: directory.to_path_buf(),
            end: Arc::clone(&run.end),
            dropped: Arc::clone(&dropped),
            process_gone: Arc::clone(&process_gone),
            noted_before: Arc::clone(&noted_before),
        },
        Watch {
            dropped,
            process_gone,
            noted_before,
        },
    )
}

/// What a call reports of its end is the cell the caller made beside the deadline, so that a caller
/// that gave up early still finds the end there.
fn assert_the_callers_cell(probed: &Probed, run: &ProbeRun) {
    assert!(
        Arc::ptr_eq(&probed.thread, &run.end),
        "the call reports the end in the cell the caller made: {probed:?}"
    );
}

/// The stand-in that writes its number and prints a mode. On Unix it closes its output and goes on
/// running, so that the answer is complete and the process is still there for the probe to end; a
/// Windows stand-in's output ends with it.
fn printing_and_running() -> Standin {
    Standin::running(
        r#"echo $$ > main.pid; printf '{"mode":"elevated"}'; exec 1>&-; sleep 600"#,
        r#"[IO.File]::WriteAllText('main.pid', [string]$PID); [Console]::Out.Write('{"mode":"elevated"}')"#,
    )
}

/// How long a case holds the process's collection back: past the cleanup bound, so that the
/// cleanup is still going when the call that returns at the answer has returned.
const COLLECTION_HELD: Duration = Duration::from_secs(5);

/// How long a case holds the thread back before it ends the process, so that the call that returns
/// at the answer has returned while the process still runs.
const CLEANUP_HELD_BACK: Duration = Duration::from_secs(2);

/// KR-REQ-07.64: a call that returns at the probe's answer leaves the ending of the process to the
/// probe's thread, and what the call was given to keep stays with that thread until the process has
/// been ended.
///
/// The thread is held back after it has told the call its answer and before it ends the process. So
/// when the call returns, the stand-in is still running, the thread's end is not yet noted and what
/// the call kept is not yet dropped. The case decides by those states and not by a time. When the
/// thread has ended, the keep was dropped before the end was noted, and after the process was gone.
#[test]
fn kr_req_07_64_an_answer_is_returned_while_the_process_is_still_running() {
    let here = directory();
    let standin = printing_and_running();
    probe::seams::delay_at(
        probe::seams::Point::Cleanup,
        here.path(),
        Some(CLEANUP_HELD_BACK),
    );
    let run = ProbeRun::within(GENEROUS);
    let (kept, watch) = kept_in(here.path(), &run);
    let probed = probe::answer_within(
        &standin.program,
        &standin.probe(&[]),
        &[],
        here.path(),
        &given(&[]),
        &run,
        probe::MAX_OUTPUT_BYTES,
        kept,
    );
    assert_the_callers_cell(&probed, &run);
    assert_eq!(probed.mode.as_deref(), Some("elevated"), "{probed:?}");
    assert!(!probed.late, "{probed:?}");
    let pid = written_pid(here.path(), "main.pid").expect("main.pid was written");
    if cfg!(unix) {
        assert!(
            kr_ipc::identity::process_start_identity(pid).is_ok(),
            "the call returned at the answer, while the stand-in was still running"
        );
    }
    assert!(
        probed.thread.get().is_none(),
        "the thread had not ended when the call returned: {probed:?}"
    );
    assert!(
        !watch.dropped.load(Ordering::SeqCst),
        "what the call kept was dropped before the process was ended"
    );
    let end = thread_end(&probed);
    probe::seams::delay_at(probe::seams::Point::Cleanup, here.path(), None);
    assert!(
        end.collected_in_bound,
        "the process was ended and collected within the bound: {end:?}"
    );
    assert_eq!(
        end.left_in_job,
        if cfg!(windows) {
            LeftInJob::Count(0)
        } else {
            LeftInJob::NoJob
        },
        "a job whose processes were ended is empty, and Unix keeps none: {end:?}"
    );
    assert!(
        watch.dropped.load(Ordering::SeqCst),
        "the thread dropped what it kept before it noted its end"
    );
    assert!(
        watch.process_gone.load(Ordering::SeqCst),
        "the process was gone when what the call kept was dropped"
    );
    assert!(
        !watch.noted_before.load(Ordering::SeqCst),
        "the end was noted before what the call kept was dropped"
    );
}

/// KR-REQ-07.64: a cleanup that outlasts the bound is noted as one, and what the call kept is let go
/// after the process has been collected, however long that took.
///
/// The process's collection is held past the cleanup bound, so the thread is at its cleanup when the
/// call returns, and gives up on the bound and then collects the process when the hold is over.
#[test]
fn kr_req_07_64_a_cleanup_that_outlasts_the_bound_keeps_what_the_call_kept_until_it_ends() {
    let here = directory();
    let standin = printing_and_running();
    probe::seams::hold_collection(here.path(), Some(COLLECTION_HELD));
    let run = ProbeRun::within(GENEROUS);
    let (kept, watch) = kept_in(here.path(), &run);
    let probed = probe::answer_within(
        &standin.program,
        &standin.probe(&[]),
        &[],
        here.path(),
        &given(&[]),
        &run,
        probe::MAX_OUTPUT_BYTES,
        kept,
    );
    assert_the_callers_cell(&probed, &run);
    assert_eq!(probed.mode.as_deref(), Some("elevated"), "{probed:?}");
    assert!(
        probed.thread.get().is_none(),
        "the thread was still at its cleanup when the call returned: {probed:?}"
    );
    assert!(
        !watch.dropped.load(Ordering::SeqCst),
        "what the call kept was dropped before the process was collected"
    );
    let end = thread_end(&probed);
    probe::seams::hold_collection(here.path(), None);
    assert!(
        !end.collected_in_bound,
        "the collection was held past the cleanup bound: {end:?}"
    );
    assert!(
        watch.dropped.load(Ordering::SeqCst),
        "the thread dropped what it kept before it noted its end"
    );
    assert!(
        watch.process_gone.load(Ordering::SeqCst),
        "the process was collected when what the call kept was dropped"
    );
    assert!(
        !watch.noted_before.load(Ordering::SeqCst),
        "the end was noted before what the call kept was dropped"
    );
}

/// KR-REQ-07.64: the call that waits for the cleanup still does, whether the thread answered with a
/// mode or answered that it was late, and its time is taken after the wait.
///
/// The collection is held past the bound, so the thread's cleanup takes all of it, and a call that
/// returned before it would have a time shorter than the bound. A call that is held back until its
/// deadline has passed has the thread's answer in hand and says late all the same.
#[test]
fn kr_req_07_64_the_call_that_waits_for_the_cleanup_still_waits_and_counts_its_time() {
    let here = directory();
    let standin = printing_and_running();
    probe::seams::hold_collection(here.path(), Some(COLLECTION_HELD));
    let probed = probe::run_within(
        &standin.program,
        &standin.probe(&[]),
        &[],
        here.path(),
        &given(&[]),
        &ProbeRun::within(GENEROUS),
        probe::MAX_OUTPUT_BYTES,
    );
    probe::seams::hold_collection(here.path(), None);
    assert_eq!(probed.mode.as_deref(), Some("elevated"), "{probed:?}");
    assert!(
        probed.took >= probe::CLEANUP_BOUND,
        "the call waited for the process to be collected, to the bound: {:?}",
        probed.took
    );

    let waiting = directory();
    let never_prints = Standin::running(
        "echo $$ > main.pid; sleep 600",
        "[IO.File]::WriteAllText('main.pid', [string]$PID); Start-Sleep 600",
    );
    let deadline = Duration::from_secs(2);
    probe::seams::hold_collection(waiting.path(), Some(COLLECTION_HELD));
    probe::seams::delay_at(
        probe::seams::Point::Receive,
        waiting.path(),
        Some(deadline + Duration::from_millis(300)),
    );
    let late = probe::run_within(
        &never_prints.program,
        &never_prints.probe(&[]),
        &[],
        waiting.path(),
        &given(&[]),
        &ProbeRun::within(deadline),
        probe::MAX_OUTPUT_BYTES,
    );
    probe::seams::delay_at(probe::seams::Point::Receive, waiting.path(), None);
    probe::seams::hold_collection(waiting.path(), None);
    assert!(late.late, "{late:?}");
    assert_eq!(late.mode, None, "{late:?}");
    assert!(
        late.took >= deadline + probe::CLEANUP_BOUND,
        "a late answer that the call has in hand is still followed by the wait for the cleanup: {:?}",
        late.took
    );
}

/// KR-REQ-07.64: a call that starts no thread says so in the thread's cell, as a thread that holds no
/// process does, and drops what it was given to keep.
///
/// Three calls start no thread: one whose launch passes an option with no value, one whose deadline
/// has passed before it starts, and one whose system refuses the thread. The first two never reach a
/// thread; the third is made to by the seam. Each leaves its cell set at once, so that nobody who
/// waits on the cell waits for a process that was never made, and none leaves a process.
#[test]
fn kr_req_07_64_a_call_that_starts_no_thread_says_that_no_process_was_made() {
    let standin = printing_and_running();
    let no_process = |label: &str, probed: &Probed, run: &ProbeRun, watch: &Watch| {
        assert!(
            Arc::ptr_eq(&probed.thread, &run.end),
            "{label}: the call reports the end in the cell the caller made: {probed:?}"
        );
        let end = probed.thread.get().copied();
        assert!(end.is_some(), "{label}: the cell was not set: {probed:?}");
        let end = end.expect("the cell is set");
        assert!(end.collected_in_bound, "{label}: {end:?}");
        assert_eq!(end.left_in_job, LeftInJob::NoJob, "{label}: {end:?}");
        assert!(
            watch.dropped.load(Ordering::SeqCst),
            "{label}: the call did not drop what it was to keep"
        );
        assert!(
            !watch.noted_before.load(Ordering::SeqCst),
            "{label}: the end was noted before what the call kept was dropped"
        );
        assert_eq!(probed.mode, None, "{label}: {probed:?}");
    };

    let here = directory();
    let run = ProbeRun::within(GENEROUS);
    let (kept, watch) = kept_in(here.path(), &run);
    let valueless = probe::answer_within(
        &standin.program,
        &standin.probe(&["-c"]),
        &["-c".to_owned()],
        here.path(),
        &given(&[]),
        &run,
        probe::MAX_OUTPUT_BYTES,
        kept,
    );
    assert!(
        valueless
            .unread
            .as_deref()
            .is_some_and(|why| why.contains("with no value")),
        "{valueless:?}"
    );
    assert!(!valueless.late, "{valueless:?}");
    no_process("an option with no value", &valueless, &run, &watch);

    let passed = directory();
    let run = ProbeRun::within(Duration::ZERO);
    let (kept, watch) = kept_in(passed.path(), &run);
    let expired = probe::answer_within(
        &standin.program,
        &standin.probe(&[]),
        &[],
        passed.path(),
        &given(&[]),
        &run,
        probe::MAX_OUTPUT_BYTES,
        kept,
    );
    assert!(expired.late, "{expired:?}");
    assert_eq!(probe::seams::threads_started(passed.path()), 0);
    no_process("a deadline that had passed", &expired, &run, &watch);

    let refused = directory();
    let run = ProbeRun::within(GENEROUS);
    let (kept, watch) = kept_in(refused.path(), &run);
    probe::seams::refuse_thread(refused.path(), true);
    let thread_refused = probe::answer_within(
        &standin.program,
        &standin.probe(&[]),
        &[],
        refused.path(),
        &given(&[]),
        &run,
        probe::MAX_OUTPUT_BYTES,
        kept,
    );
    probe::seams::refuse_thread(refused.path(), false);
    assert!(
        thread_refused
            .unread
            .as_deref()
            .is_some_and(|why| why.contains("could not be started")),
        "{thread_refused:?}"
    );
    assert!(!thread_refused.late, "{thread_refused:?}");
    assert!(
        written_pid(refused.path(), "main.pid").is_none(),
        "the stand-in ran though no thread was started"
    );
    no_process("a refused thread", &thread_refused, &run, &watch);
}

/// KR-REQ-07.64: on Windows a job that still holds a process when the cleanup ends is told apart from
/// an empty one, from one that holds more, and from one that cannot be read.
///
/// The count is of the processes the job holds now, which falls to 0 once everything is ended and
/// not of those it has ever held. The job is made to refuse to end, so that it keeps the stand-in,
/// and a run in which the stand-in has started a process of its own is compared with one in which it
/// has not: the job holds more. Then it is made to refuse to say what it holds. The probe is late in
/// each run, so the cleanup is read whether or not the stand-in ever prints. Closing the job ends
/// what it kept, so nothing is left.
#[cfg(windows)]
#[test]
fn kr_req_07_64_a_job_that_keeps_a_process_is_told_apart_from_an_empty_one_and_an_unreadable_one() {
    let alone = Standin::running(
        "",
        "[IO.File]::WriteAllText('main.pid', [string]$PID); Start-Sleep 600",
    );
    let with_a_descendant = Standin::running(
        "",
        r#"[IO.File]::WriteAllText('main.pid', [string]$PID); $child = Start-Process "$env:SystemRoot\System32\ping.exe" -ArgumentList '-n','600','127.0.0.1' -PassThru -WindowStyle Hidden; [IO.File]::WriteAllText('child.pid', [string]$child.Id); Start-Sleep 600"#,
    );
    let kept = |standin: &Standin, label: &str, files: &[&str]| {
        let Attempt {
            here,
            probed,
            deadline,
            started,
        } = until_started(
            label,
            start_allowance(),
            files,
            |directory, deadline, environment| {
                probe::seams::leave_in_job(directory, true);
                probe::answer_within(
                    &standin.program,
                    &standin.probe(&[]),
                    &[],
                    directory,
                    environment,
                    &ProbeRun::within(deadline),
                    probe::MAX_OUTPUT_BYTES,
                    (),
                )
            },
        );
        assert!(
            started,
            "premise: the stand-in wrote {files:?} within the longest deadline tried, {deadline:?}: {probed:?}"
        );
        let end = thread_end(&probed);
        probe::seams::leave_in_job(here.path(), false);
        assert!(
            !end.collected_in_bound,
            "the job was refused its ending, so the stand-in was still there: {end:?}"
        );
        let LeftInJob::Count(held) = end.left_in_job else {
            panic!("the job was read: {end:?}");
        };
        assert!(held >= 1, "the job still held a process: {end:?}");
        let left = survivors(here.path(), files);
        assert!(
            left.is_empty(),
            "closing the job ended what it kept: {left:?}"
        );
        held
    };
    let one = kept(&alone, "a job that keeps its probe", &["main.pid"]);
    let more = kept(
        &with_a_descendant,
        "a job that keeps its probe and a process it started",
        &["main.pid", "child.pid"],
    );
    assert!(
        more > one,
        "a job that holds a process the probe started holds more: {one} against {more}"
    );

    let unreadable = directory();
    probe::seams::unread_in_job(unreadable.path(), true);
    let probed = probe::answer_within(
        &alone.program,
        &alone.probe(&[]),
        &[],
        unreadable.path(),
        &given(&[]),
        &ProbeRun::within(Duration::from_secs(3)),
        probe::MAX_OUTPUT_BYTES,
        (),
    );
    let end = thread_end(&probed);
    probe::seams::unread_in_job(unreadable.path(), false);
    assert_eq!(
        end.left_in_job,
        LeftInJob::Unreadable,
        "a job that will not say what it holds is not an empty one: {end:?}"
    );
}

/// KR-REQ-07.64: on Windows a probe that the system has not let go of within the cleanup bound is
/// waited for by its thread, which keeps the process's handle and what the call kept until the
/// process has ended.
///
/// The job is made to refuse its ending, so the stand-in is really still running after the bound,
/// and its collection is held past the bound. The case reads the states at the point where the
/// thread comes to wait for the process: the process is running, what the call kept is not yet
/// dropped and the thread has not ended. Then it lets the thread end: closing the job ended the
/// process, and what the call kept was dropped after the process was gone and before the end was
/// noted. A probe that was let go of at that point, with what the call kept, would fail the first
/// reading.
#[cfg(windows)]
#[test]
fn kr_req_07_64_a_windows_probe_the_system_has_not_let_go_of_keeps_its_handle_and_what_the_call_kept()
 {
    let standin = Standin::running(
        "",
        "[IO.File]::WriteAllText('main.pid', [string]$PID); Start-Sleep 600",
    );
    let watches = std::cell::RefCell::new(Vec::new());
    let Attempt {
        here,
        probed,
        deadline,
        started,
    } = until_started(
        "a probe the system has not let go of",
        start_allowance(),
        &["main.pid"],
        |directory, deadline, environment| {
            probe::seams::leave_in_job(directory, true);
            probe::seams::hold_collection(directory, Some(COLLECTION_HELD));
            let run = ProbeRun::within(deadline);
            let (kept, watch) = kept_in(directory, &run);
            watches.borrow_mut().push(watch);
            probe::answer_within(
                &standin.program,
                &standin.probe(&[]),
                &[],
                directory,
                environment,
                &run,
                probe::MAX_OUTPUT_BYTES,
                kept,
            )
        },
    );
    assert!(
        started,
        "premise: the stand-in wrote main.pid within the longest deadline tried, {deadline:?}: {probed:?}"
    );
    let watch = watches.borrow_mut().pop().expect("the last run's watch");
    let pid = written_pid(here.path(), "main.pid").expect("main.pid was written");
    assert!(
        came_to(probe::seams::Point::Collect, here.path(), &probed),
        "premise: the thread ended without coming to wait for a process the system had not let go of: {probed:?}"
    );
    assert!(
        kr_ipc::identity::process_start_identity(pid).is_ok(),
        "the process was still running when the thread came to wait for it"
    );
    assert!(
        !watch.dropped.load(Ordering::SeqCst),
        "what the call kept was dropped while the process was still running"
    );
    assert!(
        probed.thread.get().is_none(),
        "the thread had ended while the process was still running: {probed:?}"
    );
    let end = thread_end(&probed);
    probe::seams::hold_collection(here.path(), None);
    probe::seams::leave_in_job(here.path(), false);
    assert!(
        !end.collected_in_bound,
        "the job was refused its ending, so the process was not collected in the bound: {end:?}"
    );
    let LeftInJob::Count(held) = end.left_in_job else {
        panic!("the job was read: {end:?}");
    };
    assert!(
        held >= 1,
        "the job still held the process when the bound passed: {end:?}"
    );
    assert!(
        watch.dropped.load(Ordering::SeqCst),
        "the thread dropped what it kept before it noted its end"
    );
    assert!(
        watch.process_gone.load(Ordering::SeqCst),
        "the process was gone when what the call kept was dropped"
    );
    assert!(
        !watch.noted_before.load(Ordering::SeqCst),
        "the end was noted before what the call kept was dropped"
    );
    let left = survivors(here.path(), &["main.pid"]);
    assert!(
        left.is_empty(),
        "closing the job ended what it kept: {left:?}"
    );
}
