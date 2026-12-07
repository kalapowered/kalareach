//! `kr setup`: the guided first run of a host.
//!
//! Setup runs numbered steps, each said in one line before it acts, each one skippable, and each
//! one reading what is already done first, so that a second run changes nothing. It runs as the
//! person's own user and never as root. Where a step needs one of this program's own commands, it
//! runs that command as a child, with one fixed argument list, through the [`steps::Surface`]
//! seam. The child is the `kr` of this very release, so that the command a step runs is the one
//! that the person started setup with, whatever an update has made current since. What the run
//! did is kept in `setup.json` in the state directory.

pub mod path;
pub mod plan;
pub mod steps;

use std::io::{IsTerminal as _, Read as _};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use kr_client::shown;
use kr_client::shown::Shown;
use kr_ipc::install::{Program, Running};
use kr_ipc::paths::HostPaths;

use crate::cli::SetupArguments;
use crate::error::{CliError, Result};
use crate::output::{self, Document};
use crate::report::Completion;

use self::plan::{Outcome, Plan, Record, Step};
use self::steps::{Call, Host, Ran, Surface};

/// How long one command of this program may run before setup ends it.
const COMMAND_BOUND: Duration = Duration::from_secs(120);

/// How long the person may take over a command that setup runs attached to the terminal, such as
/// the pairing: the person answers it, so the bound is long, and it ends a child that outlasts it.
const ATTACHED_BOUND: Duration = Duration::from_secs(30 * 60);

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
    if json && !arguments.yes {
        return Err(CliError::Usage(Shown::said(
            "--json needs --yes: a script cannot answer questions",
        )));
    }
    if !arguments.yes && !std::io::stdin().is_terminal() {
        return Err(CliError::Usage(Shown::said(
            "setup asks questions, so it needs a terminal: run it in one, or add --yes",
        )));
    }
    let running = kr_ipc::install::this_process()
        .map_err(|error| CliError::Other(crate::update::said(error)))?;
    let host = discover(paths.state_root(), running)?;
    let console = Console {
        program: running.own(Program::Kr),
        quiet: json,
    };
    let mut record = Record::read(&host.state_root);
    let results = steps::execute(&host, &plan, &console, &mut record);
    let refused = results
        .iter()
        .any(|(_, outcome)| matches!(outcome, Outcome::Refused(_)));
    let recorded = if refused {
        Ok(())
    } else {
        record.write(&host.state_root)
    };
    if json {
        output::document(&report(&results, recorded.is_ok()));
    } else {
        closing_lines(&results, &recorded);
    }
    let failed = results
        .iter()
        .filter(|(_, outcome)| outcome.fails())
        .count();
    if failed == 0 && recorded.is_ok() {
        Ok(Completion::Done)
    } else {
        Ok(Completion::Reported(CliError::Other(Shown::said(
            "setup did not finish every step",
        ))))
    }
}

/// Reads this machine and this account.
fn discover(state_root: &Path, running: &Running) -> Result<Host> {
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
        home,
        shell,
        search_path,
        kr_directory: stable_directory(running),
        state_root: state_root.to_path_buf(),
        root: running_as_root(),
        macos: system == "macos",
        supported: system == "macos" || system == "linux",
        in_session: std::env::var_os("KR_SESSION").is_some()
            || std::env::var_os("KR_ATTACHMENT").is_some(),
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

/// The text a run ends with.
fn closing_lines(results: &[(Step, Outcome)], recorded: &std::result::Result<(), Shown>) {
    let refused = results
        .iter()
        .any(|(_, outcome)| matches!(outcome, Outcome::Refused(_)));
    if refused {
        return;
    }
    let failed = results
        .iter()
        .filter(|(_, outcome)| outcome.fails())
        .count();
    let pending = results
        .iter()
        .filter(|(_, outcome)| matches!(outcome, Outcome::Pending(_)))
        .count();
    output::say(&Shown::said(""));
    if failed > 0 {
        output::say(&shown!(
            "{} step(s) failed. Run `kr setup` again after you fix what each one says.",
            failed
        ));
    } else if pending > 0 {
        output::say(&shown!(
            "{} step(s) are not done yet. Each one says what to run when you can.",
            pending
        ));
    } else {
        output::say(&Shown::said("Setup is done."));
    }
    output::say(&Shown::said(
        "Open a new terminal so that the search path and the shell entry apply.",
    ));
    if let Err(reason) = recorded {
        output::say(reason);
    }
}

/// The run as a document for a script.
fn report(results: &[(Step, Outcome)], recorded: bool) -> Document {
    let ok = recorded && results.iter().all(|(_, outcome)| !outcome.fails());
    Document::new().with("ok", ok).with(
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
    )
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

    fn confirm(&self, question: &Shown, default_yes: bool) -> bool {
        let hint = if default_yes { "[Y/n]" } else { "[y/N]" };
        // Three tries at an answer, and then no: a question has no answer without end.
        for _ in 0..3 {
            output::say(&shown!("{} {}", question.clone(), hint));
            let mut answer = String::new();
            match std::io::stdin().read_line(&mut answer) {
                Ok(0) | Err(_) => return false,
                Ok(_) => {}
            }
            match answer.trim().to_ascii_lowercase().as_str() {
                "" => return default_yes,
                "y" | "yes" => return true,
                "n" | "no" => return false,
                _ => output::say(&Shown::said("Answer y or n.")),
            }
        }
        false
    }

    fn invoke(&self, call: &Call) -> Ran {
        run_own_program(&self.program, call)
    }

    fn pause(&self, prompt: &Shown) {
        output::say(prompt);
        let mut line = String::new();
        let _ = std::io::stdin().read_line(&mut line);
    }

    fn attach(&self, call: &Call) -> bool {
        attach_own_program(&self.program, call)
    }
}

/// Runs this very program with the fixed arguments of `call`, and ends it when it does not finish
/// within [`COMMAND_BOUND`].
fn run_own_program(program: &Path, call: &Call) -> Ran {
    let Ok(mut child) = std::process::Command::new(program)
        .args(call.arguments())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return Ran::default();
    };
    let reader = child.stdout.take().and_then(|pipe| {
        std::thread::Builder::new()
            .name("setup answer".to_owned())
            .spawn(move || {
                let mut pipe = pipe;
                let mut bytes = Vec::new();
                let _ = pipe.read_to_end(&mut bytes);
                bytes
            })
            .ok()
    });
    let deadline = Instant::now() + COMMAND_BOUND;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Ok(None) | Err(_) => {
                // This process's own child, not collected yet, so the number is still its.
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let output = reader
        .and_then(|reader| reader.join().ok())
        .unwrap_or_default();
    Ran {
        ok: status.is_some_and(|status| status.success()),
        output,
    }
}

/// Runs this very program with the fixed arguments of `call` as ONE child that holds this
/// terminal's input, output and errors, and ends it when it does not finish within
/// [`ATTACHED_BOUND`]. Nothing is piped and nothing is read back but how it ended.
fn attach_own_program(program: &Path, call: &Call) -> bool {
    let Ok(mut child) = std::process::Command::new(program)
        .args(call.arguments())
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()
    else {
        return false;
    };
    let deadline = Instant::now() + ATTACHED_BOUND;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Ok(None) | Err(_) => {
                // This process's own child, not collected yet, so the number is still its.
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}
