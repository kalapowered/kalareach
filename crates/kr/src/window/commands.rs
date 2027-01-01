// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

use super::record::{Wanted, record};
use super::show::{Over, show};
use super::tty;
use crate::hold::{self, Start};
use crate::{paths, plugins};
use kr_hold::Ended;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

/// A session that fails this soon, with nothing typed into it, didn't work.
const YOUNG: u64 = Duration::from_secs(5).as_millis() as u64;

/// The lines in a start file became `kr window`. This is their shell, which takes the terminal
/// back if the session can't be shown, so that there is always a prompt.
#[derive(Clone)]
#[cfg_attr(windows, allow(dead_code))]
pub struct Back {
    shell: PathBuf,
    login: bool,
}

/// Our lines in a start file go on to a normal prompt when `kr window` ends with this. On Windows a
/// shell can't be replaced by `kr`, so it waits, and ends as `kr` does.
#[cfg(windows)]
const GIVEN_BACK: i32 = 199;

impl Back {
    #[cfg(windows)]
    pub fn take_over(&self, why: &str) -> ExitCode {
        eprintln!("{why} This is a normal terminal.");
        std::process::exit(GIVEN_BACK)
    }

    /// Returns only if the shell couldn't be started.
    #[cfg(unix)]
    pub fn take_over(&self, why: &str) -> ExitCode {
        use std::os::unix::process::CommandExt;
        eprintln!("{why} This is a normal terminal.");
        let mut shell = std::process::Command::new(&self.shell);
        if self.login {
            shell.arg("-l");
        }
        // So that the lines in its start files don't ask again.
        let error = shell.env("__kr_asked", "1").exec();
        complain(&format!("KalaReach couldn't start {}: {error}.", self.shell.display()))
    }
}

/// What a person is told in a window of [`more_rights_than_usual`].
pub const AS_ADMINISTRATOR: &str = "This window runs as administrator, and KalaReach keeps those \
                                    off your phone. Use a normal window.";

/// `kr` typed by a person: a session in this terminal, like `screen`. It ends when the session ends
/// and gives back the prompt that was there.
pub fn here() -> ExitCode {
    if !tty::on_a_terminal() {
        return complain("kr needs a terminal.");
    }
    if crate::system::switched_off() {
        return complain(crate::system::OFF);
    }
    if more_rights_than_usual() {
        return complain(AS_ADMINISTRATOR);
    }
    // Terminal windows on a Mac start login shells, and elsewhere they don't.
    let wanted = Wanted {
        session: hold::new_id(),
        shell: None,
        login: cfg!(target_os = "macos"),
        from_lines: false,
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

/// `kr window <session> [--back <shell>] [--login]`: a session as what a terminal window runs. It
/// exits as the shell in the session did. With no shell to go back to it shows a session that
/// runs, or is the window that the main process opened for one that a phone asked for.
pub fn run(args: &[String]) -> ExitCode {
    let mut session = None;
    let mut shell = None;
    let mut login = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--back" => shell = args.next().map(PathBuf::from),
            "--login" => login = true,
            id if session.is_none() && is_id(id) => session = Some(id.to_owned()),
            _ => return complain("That isn't a session."),
        }
    }
    let Some(session) = session else { return complain("That isn't a session.") };
    if !tty::on_a_terminal() {
        // Also the lines in a start file get their shell back.
        return match shell {
            Some(shell) => Back { shell, login }.take_over("kr needs a terminal."),
            None => complain("kr needs a terminal."),
        };
    }
    // A window of KalaReach's is named like one without it: after its shell. One that `kr` opened
    // has a login shell.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let named = shell.clone().unwrap_or_else(crate::system::login_shell);
    #[cfg(target_os = "linux")]
    crate::system::name_process(&named);
    #[cfg(target_os = "macos")]
    if shell.is_some() || login {
        crate::system::name_window(&named, login);
    }
    let back = shell.map(|shell| Back { shell, login });
    // Whether the session was started for this window a moment ago, so that all it has printed is
    // still to be seen. With a shell to go back to, it was.
    let new = back.is_some() || {
        // What opened this window has done its part.
        crate::system::forget_window(&session);
        // A session that a phone asked for starts now, and the main process starts it.
        !paths::session_socket(&session).exists() && {
            // It gets the account's shell, as it does without a window. SHELL is as old here as the
            // desktop's own start.
            let shell = crate::system::login_shell();
            let wanted = Wanted {
                session: session.clone(),
                shell: Some(shell.clone()),
                login: true,
                from_lines: false,
            };
            let mut start = record(&wanted);
            if cfg!(unix) {
                start.env.retain(|(name, _)| name != "SHELL");
                start.env.push(("SHELL".into(), shell.into()));
            }
            crate::hub::client::start_for_window(start)
        }
    };
    // A window that the lines in a start file opened, whose shell hasn't shown its first prompt.
    // What is printed here is the window's own: no phone sees it.
    if back.is_some() {
        say_what_waits();
        say_what_runs(&session);
    }
    match attach(&session, new, back.as_ref()) {
        Ok(code) => over(code),
        Err(why) => match back {
            Some(back) => back.take_over(&why),
            None => complain(&why),
        },
    }
}

/// The first new window after a restart of the computer says which sessions from before still wait
/// for a window.
fn say_what_waits() {
    // Windows that the system opens again take their places by themselves.
    if crate::system::windows_coming_back() {
        return;
    }
    let Ok(folder) = std::env::current_dir() else { return };
    // The main process first gives windows that open together a moment to take their sessions.
    let within = Duration::from_secs(5);
    let numbers = crate::hub::client::waiting(&folder.to_string_lossy(), within);
    if let Some(line) = waiting_line(&numbers) {
        let _ = writeln!(std::io::stdout(), "{line}");
    }
}

/// Over SSH none of this computer's windows is in sight, and what a connection that hangs or dropped
/// left running would be easy to start a second time. (Until the server notices, a hung connection
/// still has its window.)
fn say_what_runs(own: &str) {
    if std::env::var_os("SSH_CONNECTION").is_none() {
        return;
    }
    let numbers = crate::hub::client::running(own, Duration::from_secs(2));
    if let Some(line) = named(&numbers, "is still running here", "are still running here") {
        let _ = writeln!(std::io::stdout(), "{line}");
    }
}

fn waiting_line(numbers: &[u32]) -> Option<String> {
    named(numbers, "from before the restart is waiting", "from before the restart are waiting")
}

/// One line that names sessions by their numbers, with what they do after "session" or "sessions".
fn named(numbers: &[u32], one: &str, more: &str) -> Option<String> {
    let (last, rest) = numbers.split_last()?;
    let count = numbers.len();
    Some(match count {
        1 => format!("1 session {one}: kr open {last}"),
        2..=4 => {
            let rest: Vec<String> = rest.iter().map(u32::to_string).collect();
            let rest = rest.join(", ");
            format!("{count} sessions {more}: kr open {rest} or {last}")
        }
        _ => format!("{count} sessions {more}. Type kr to see them."),
    })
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
    // Our lines in a start file ask whether to mark a session or to join one.
    if args.iter().any(|arg| arg == "--inside") {
        return if inside() { ExitCode::SUCCESS } else { ExitCode::FAILURE };
    }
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
    // The shell reads standard output: a name to open, "@" and a name where this terminal is the
    // window that a phone asked for, "-" for nothing to do, or else why not.
    if inside() || left_alone() || more_rights_than_usual() || !console_to_show_it() {
        println!("-");
        return ExitCode::SUCCESS;
    }
    crate::system::remember_terminal();
    crate::update::nudge();
    // The shell prints it and goes on as a normal terminal.
    if crate::system::switched_off() {
        println!("{}", crate::system::OFF);
        return ExitCode::FAILURE;
    }
    if let Some(session) = crate::system::claim_window() {
        println!("@{session}");
        return ExitCode::SUCCESS;
    }
    if crate::system::opening_a_window() {
        println!("-");
        return ExitCode::SUCCESS;
    }
    let session = hold::new_id();
    let wanted = Wanted { session, shell, login, from_lines: true };
    let mut start = record(&wanted);
    start.from_window = true;
    match begin(&start) {
        Ok(()) => {
            // A shell that gave up has stopped listening, and nobody will come for the session.
            if writeln!(std::io::stdout(), "{}", wanted.session).is_err() {
                let within = Duration::from_secs(2);
                let holder = kr_hold::Conn::connect_within(&start.socket, "new", false, within);
                let _ = holder.and_then(|mut holder| holder.close());
            }
            ExitCode::SUCCESS
        }
        Err(why) => {
            println!("{why}");
            ExitCode::FAILURE
        }
    }
}

/// Whether the lines in a start file leave this terminal alone: it is in an editor or in a pane of
/// another program, or it can't draw. In all of them, typing `kr` still starts a session.
pub fn left_alone() -> bool {
    let term = std::env::var("TERM").unwrap_or_default().to_lowercase();
    let cant_draw = match &*term {
        "dumb" => true,
        "" => cfg!(unix),
        // Linux's own console: many start their desktop from its login, which only works there.
        // Over ssh from such a console the terminal is another one.
        #[cfg(unix)]
        "linux" => tty::on_the_console(),
        _ => false,
    };
    cant_draw
        || std::env::var_os("KR_OFF").is_some()
        || !plugins::around().is_empty()
        || crate::system::in_a_panel()
}

/// A window of MSYS can come without a console for the programs of Windows
/// (`MSYS=disable_pcon`). A session couldn't be shown in it, so none is started for it.
fn console_to_show_it() -> bool {
    #[cfg(windows)]
    return tty::input_is_a_console();
    #[cfg(not(windows))]
    true
}

/// Somebody chose to run this window as administrator. A session would let a phone, and every
/// program of this person, do what they can do.
pub fn more_rights_than_usual() -> bool {
    #[cfg(windows)]
    return kr_hold::windows::sys::elevated_by_choice();
    #[cfg(not(windows))]
    false
}

/// This terminal is a session already.
#[cfg(unix)]
pub fn inside() -> bool {
    let Some(terminal) = tty::name() else { return false };
    let told = std::env::var_os("KR_SESSION").is_some()
        && std::env::var_os("KR_TTY").is_some_and(|name| name == terminal);
    if told {
        return true;
    }
    let by = started_by();
    // A holder starts the first program of its terminal itself. Where something else did, there is
    // no holder to ask, and asking all of them takes longer with every session.
    if by.as_ref().is_some_and(|name| name != "kr") {
        return false;
    }
    // Without the variables, the holders know which terminals are theirs. One that is too slow to
    // say so counts as yes, but only where `kr` is seen to have started this: nobody can see who
    // started a window over ssh, and one stuck session would leave all of those without theirs.
    asked().any(|holder| match holder.and_then(|mut holder| holder.info()) {
        Ok(info) => std::ffi::OsStr::new(&info.tty) == terminal,
        Err(e) => match e.kind() {
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => by.is_some(),
            _ => false,
        },
    })
}

/// The name of what started the first program of this terminal, where that can be seen.
#[cfg(unix)]
fn started_by() -> Option<String> {
    // SAFETY: takes no pointer.
    let first = unsafe { libc::getsid(0) };
    let by = kr_hold::parent(u32::try_from(first).ok()?)?;
    kr_hold::program(i32::try_from(by).ok()?)
}

/// This console is a session already: the shell of a session is one of those that use it. A
/// variable alone doesn't say that, because a window that was opened from a session inherits it.
#[cfg(windows)]
pub fn inside() -> bool {
    let here = kr_hold::windows::console::mine();
    may_be_a_session(&here)
        && holders().any(|mut holder| holder.info().is_ok_and(|info| here.contains(&info.shell)))
}

/// A holder starts the shell of its console itself, so one of those here then has a `kr` for its
/// parent. Where none has, there is no holder to ask, and asking all of them takes longer with
/// every session.
#[cfg(windows)]
fn may_be_a_session(here: &[u32]) -> bool {
    let all = kr_hold::windows::console::processes();
    // Not to be seen counts as yes.
    all.is_empty()
        || here.iter().filter_map(|id| all.get(id)).any(|(parent, _)| {
            all.get(parent).is_some_and(|(_, name)| name.eq_ignore_ascii_case("kr.exe"))
        })
}

/// How many sessions run, asked of their holders, for when there is no main process to ask.
pub fn running() -> usize {
    holders().count()
}

fn holders() -> impl Iterator<Item = kr_hold::Conn> {
    asked().filter_map(Result::ok)
}

/// Every holder there is, or why it can't be asked.
fn asked() -> impl Iterator<Item = std::io::Result<kr_hold::Conn>> {
    let folder = paths::run().join("s");
    let sockets = std::fs::read_dir(folder).into_iter().flatten().flatten();
    // Every new window looks. One holder that is stuck must not use up the time that it has.
    let within = Duration::from_millis(300);
    sockets.map(move |entry| kr_hold::Conn::connect_within(&entry.path(), "look", false, within))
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
        Ok(Over::Ended(how)) if how.failed() && !how.typed && !how.closed && how.age < YOUNG => {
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
#[cfg(windows)]
fn as_the_shell(how: Ended) -> ExitCode {
    match how.exit {
        None => ExitCode::SUCCESS,
        Some(code) => ExitCode::from(u8::try_from(code).unwrap_or(1)),
    }
}

#[cfg(unix)]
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

#[cfg(test)]
mod tests {
    use super::waiting_line;

    #[test]
    fn what_waits_after_a_restart_is_said_in_one_line() {
        let said = |numbers: &[u32]| waiting_line(numbers).unwrap_or_default();
        assert_eq!(said(&[]), "");
        assert_eq!(said(&[3]), "1 session from before the restart is waiting: kr open 3");
        assert_eq!(said(&[3, 4]), "2 sessions from before the restart are waiting: kr open 3 or 4");
        assert_eq!(
            said(&[3, 4, 5]),
            "3 sessions from before the restart are waiting: kr open 3, 4 or 5"
        );
        assert_eq!(
            said(&[2, 3, 4, 5, 6, 7, 8]),
            "7 sessions from before the restart are waiting. Type kr to see them."
        );
    }
}
