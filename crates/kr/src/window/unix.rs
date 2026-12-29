// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

use super::record::{Wanted, record};
use super::show::{Over, show};
use super::tty;
use crate::hold::{self, Start};
use crate::paths;
use kr_hold::Ended;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, ExitCode};
use std::time::Duration;

/// A session that fails this soon, with nothing typed into it, didn't work.
const YOUNG: u64 = Duration::from_secs(5).as_millis() as u64;

/// How long a window that `kr` is opening may take to start.
const OPENING: Duration = Duration::from_secs(15);

/// The lines in a start file became `kr window`. This is their shell, which takes the terminal
/// back if the session can't be shown, so that there is always a prompt.
#[derive(Clone)]
pub struct Back {
    shell: PathBuf,
    login: bool,
}

impl Back {
    /// Returns only if the shell couldn't be started.
    pub fn take_over(&self, why: &str) -> ExitCode {
        eprintln!("{why} This is a normal terminal.");
        let mut shell = Command::new(&self.shell);
        if self.login {
            shell.arg("-l");
        }
        // So that the lines in its start files don't ask again.
        let error = shell.env("__kr_asked", "1").exec();
        complain(&format!("KalaReach couldn't start {}: {error}.", self.shell.display()))
    }
}

/// `kr` typed by a person: a session in this terminal, like `screen`. It ends when the session ends
/// and gives back the prompt that was there.
pub fn here() -> ExitCode {
    if !tty::on_a_terminal() {
        return complain("kr needs a terminal.");
    }
    // Terminal windows on a Mac start login shells, and elsewhere they don't.
    let wanted = Wanted {
        session: hold::new_id(),
        shell: None,
        login: cfg!(target_os = "macos"),
        from_lines: false,
        folder: None,
    };
    let mut start = record(&wanted);
    start.from_window = true;
    match begin(&start) {
        Ok(()) => match attach(&wanted.session, true, None) {
            // `kr` did its job: how the shell in the session ended isn't its result.
            Ok(_) => ExitCode::SUCCESS,
            Err(why) => complain(&why),
        },
        Err(why) => complain(&why),
    }
}

/// `kr open <session>`: a session that runs, in this terminal.
pub fn open(session: &str) -> ExitCode {
    if !tty::on_a_terminal() {
        return complain("kr needs a terminal.");
    }
    match attach(session, false, None) {
        Ok(_) => ExitCode::SUCCESS,
        Err(why) => complain(&why),
    }
}

/// `kr window <session> [--new] [--folder <folder>] [--back <shell>] [--login]`: a session as
/// what a terminal window runs. It exits as the shell in the session did.
pub fn run(args: &[String]) -> ExitCode {
    let mut session = None;
    let mut new = false;
    let mut folder = None;
    let mut shell = None;
    let mut login = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--new" => new = true,
            "--folder" => folder = args.next().map(PathBuf::from),
            "--back" => shell = args.next().map(PathBuf::from),
            "--login" => login = true,
            id if session.is_none() && is_id(id) => session = Some(id.to_owned()),
            _ => return complain("That isn't a session."),
        }
    }
    let Some(session) = session else { return complain("That isn't a session.") };
    if !tty::on_a_terminal() {
        return complain("kr needs a terminal.");
    }
    let back = shell.map(|shell| Back { shell, login });
    if new {
        // The file that opened this window has done its part.
        let _ = std::fs::remove_file(paths::run().join("open").join(format!("{session}.command")));
        // A window that `kr` opened itself, for a session that it asked for.
        let wanted = Wanted { session, shell: None, login: true, from_lines: false, folder };
        let mut start = record(&wanted);
        start.own_window = true;
        return match begin(&start).and_then(|()| attach(&wanted.session, true, None)) {
            Ok(code) => over(code),
            Err(why) => complain(&why),
        };
    }
    // With a shell to go back to, the session was started for this terminal a moment ago.
    match attach(&session, back.is_some(), back.as_ref()) {
        Ok(code) => over(code),
        Err(why) => match back {
            Some(back) => back.take_over(&why),
            None => complain(&why),
        },
    }
}

/// The session is over, so the window that it was is over too.
fn over(code: ExitCode) -> ExitCode {
    #[cfg(target_os = "macos")]
    super::close::when_gone();
    code
}

/// `kr new [--shell <path>] [--login]`: the first step of the lines in a start file. Starts a
/// session and prints its name. The shell waits two seconds for that and then goes on without us.
pub fn new(args: &[String]) -> ExitCode {
    let mut shell = None;
    let mut login = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--shell" => shell = args.next().map(PathBuf::from),
            "--login" => login = true,
            _ => {}
        }
    }
    // The shell reads standard output: a name to open, "-" for nothing to do, or else why not.
    if inside() || opening_a_window() {
        println!("-");
        return ExitCode::SUCCESS;
    }
    let session = hold::new_id();
    let wanted = Wanted { session, shell, login, from_lines: true, folder: None };
    let mut start = record(&wanted);
    start.from_window = true;
    match begin(&start) {
        Ok(()) => {
            println!("{}", wanted.session);
            ExitCode::SUCCESS
        }
        Err(why) => {
            println!("{why}");
            ExitCode::FAILURE
        }
    }
}

/// A terminal app that opens a file runs the person's start files first and only then types the
/// file's name, so the lines in them must leave such a window alone.
fn opening_a_window() -> bool {
    let files = std::fs::read_dir(paths::run().join("open")).into_iter().flatten().flatten();
    files.into_iter().any(|file| {
        let written = file.metadata().and_then(|file| file.modified());
        written.is_ok_and(|at| at.elapsed().is_ok_and(|age| age < OPENING))
    })
}

/// This terminal is a session already.
pub fn inside() -> bool {
    let Some(terminal) = tty::name() else { return false };
    let told = std::env::var_os("KR_SESSION").is_some()
        && std::env::var_os("KR_TTY").is_some_and(|name| name == terminal);
    // Without the variables, the holders know which terminals are theirs.
    told || holders().any(|mut holder| {
        holder.info().is_ok_and(|info| std::ffi::OsStr::new(&info.tty) == terminal)
    })
}

fn holders() -> impl Iterator<Item = kr_hold::Conn> {
    let folder = paths::run().join("s");
    let sockets = std::fs::read_dir(folder).into_iter().flatten().flatten();
    sockets.filter_map(|entry| kr_hold::Conn::connect(&entry.path(), "look", false).ok())
}

fn is_id(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 40
        && text.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

fn begin(start: &Start) -> Result<(), String> {
    hold::start(start).map(drop).map_err(|e| format!("KalaReach couldn't start a session: {e}."))
}

/// Shows the session until it ends. The error is what to tell the person.
fn attach(session: &str, fresh: bool, back: Option<&Back>) -> Result<ExitCode, String> {
    match show(session, fresh, back) {
        Ok(Over::Ended(how)) if how.failed() && !how.typed && how.age < YOUNG => {
            Err("KalaReach: the session stopped right after it started.".into())
        }
        Ok(Over::Ended(how)) => Ok(as_the_shell(how)),
        Ok(Over::Lost) => Err("KalaReach: this session stopped unexpectedly.".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err("That session has ended.".into()),
        Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => {
            Err("That session has ended.".into())
        }
        Err(e) => Err(format!("KalaReach can't show this session: {e}.")),
    }
}

/// The exit status of the shell, so that the terminal treats its window as it would have without
/// `kr`. Closing a session on request is no failure.
fn as_the_shell(how: Ended) -> ExitCode {
    match (how.exit, how.signal) {
        (Some(code), _) => ExitCode::from(u8::try_from(code).unwrap_or(1)),
        (None, None | Some(libc::SIGHUP | libc::SIGKILL)) => ExitCode::SUCCESS,
        (None, Some(signal)) => ExitCode::from(128u8.wrapping_add(signal as u8)),
    }
}

fn complain(why: &str) -> ExitCode {
    eprintln!("{why}");
    ExitCode::FAILURE
}
