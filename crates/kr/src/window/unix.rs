// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

use super::record::{Wanted, record};
use super::show::{Over, show};
use super::{ENDED, tty};
use crate::hold::{self, Start};
use crate::paths;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

/// A session that fails this soon, with nothing typed into it, didn't work.
const YOUNG: u64 = Duration::from_secs(5).as_millis() as u64;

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
        Ok(()) => attach(&wanted.session, ExitCode::SUCCESS),
        Err(why) => complain(&why),
    }
}

/// `kr open <session>`: a session that runs, in this terminal.
pub fn open(session: &str) -> ExitCode {
    if !tty::on_a_terminal() {
        return complain("kr needs a terminal.");
    }
    attach(session, ExitCode::SUCCESS)
}

/// `kr window <session> [--new] [--folder <folder>]`.
pub fn run(args: &[String]) -> ExitCode {
    let mut session = None;
    let mut new = false;
    let mut folder = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--new" => new = true,
            "--folder" => folder = args.next().map(PathBuf::from),
            id if session.is_none() && is_id(id) => session = Some(id.to_owned()),
            _ => return complain("That isn't a session."),
        }
    }
    let Some(session) = session else { return complain("That isn't a session.") };
    if !tty::on_a_terminal() {
        return complain("kr needs a terminal.");
    }
    if new {
        // A window that `kr` opened itself, for a session that it asked for.
        let wanted = Wanted { session, shell: None, login: true, from_lines: false, folder };
        let mut start = record(&wanted);
        start.own_window = true;
        return match begin(&start) {
            Ok(()) => attach(&wanted.session, ExitCode::from(ENDED)),
            Err(why) => complain(&why),
        };
    }
    attach(&session, ExitCode::from(ENDED))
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
    // Not through standard output, which the shell reads.
    if inside() {
        return ExitCode::FAILURE;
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
        Err(why) => complain(&why),
    }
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

/// Shows the session and turns how it ended into an exit code.
fn attach(session: &str, ended: ExitCode) -> ExitCode {
    match show(session) {
        Ok(Over::Ended(how)) if how.failed() && !how.typed && how.age < YOUNG => {
            complain("KalaReach: the session stopped right after it started.")
        }
        Ok(Over::Ended(_)) => ended,
        Ok(Over::Lost) => complain("KalaReach: this session stopped unexpectedly."),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => complain("That session has ended."),
        Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => {
            complain("That session has ended.")
        }
        Err(e) => complain(&format!("KalaReach can't show this session: {e}.")),
    }
}

fn complain(why: &str) -> ExitCode {
    eprintln!("{why}");
    ExitCode::FAILURE
}
