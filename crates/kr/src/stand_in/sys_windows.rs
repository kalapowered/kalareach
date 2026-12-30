// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a stand-in asks of Windows: the console, its events, and jobs that end what we started.

use super::{npm, real_program, socket};
use crate::system;
use std::ffi::OsString;
use std::io::{self, Write};
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{ExitCode, ExitStatus};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;
use tokio::process::{Child, Command};
use tokio::signal::windows::{CtrlBreak, CtrlC, CtrlClose, CtrlLogoff, CtrlShutdown};
use tokio::signal::windows::{ctrl_break, ctrl_c, ctrl_close, ctrl_logoff, ctrl_shutdown};
use tokio::time::timeout;
use windows_sys::Win32::Foundation::STATUS_CONTROL_C_EXIT;
use windows_sys::Win32::System::Console::{
    CONSOLE_MODE, CTRL_BREAK_EVENT, CTRL_C_EVENT, ENABLE_PROCESSED_OUTPUT,
    ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode, GetStdHandle, STD_HANDLE, STD_INPUT_HANDLE,
    STD_OUTPUT_HANDLE, SetConsoleCtrlHandler, SetConsoleMode,
};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
use windows_sys::core::BOOL;

/// Windows ends a job, with all that is in it, when we end. So nothing has to watch over us.
pub enum Watch {}

impl Watch {
    pub fn screen(&self, _process: u32) {
        match *self {}
    }

    pub fn over(&self) {
        match *self {}
    }
}

pub fn watch(_undo: &'static [u8], _names: &[&Path]) -> Option<Watch> {
    None
}

pub fn on_a_terminal() -> bool {
    mode(STD_INPUT_HANDLE).is_some() && mode(STD_OUTPUT_HANDLE).is_some()
}

/// Windows has no process groups that a program in front could be asked for. The session finds
/// this process itself.
pub fn group() -> u32 {
    std::process::id()
}

/// The number is that of the stand-in itself.
pub fn group_of(process: u32) -> Option<u32> {
    Some(process)
}

/// The program, or what npm's script for it runs.
pub fn command(program: &Path, packages: &[String]) -> std::process::Command {
    let ends = |file: &Path, with: &[&str]| {
        let end = file.extension().unwrap_or_default();
        with.iter().any(|one| end.eq_ignore_ascii_case(one))
    };
    let behind = ends(program, &["cmd"]).then(|| npm::behind(program, packages)).flatten();
    match behind {
        Some(native) if ends(&native, &["exe"]) => std::process::Command::new(native),
        Some(script) if ends(&script, &["js", "mjs", "cjs"]) => {
            let beside = program.with_file_name("node.exe");
            match beside.is_file().then_some(beside).or_else(|| real_program("node")) {
                Some(node) => {
                    let mut command = std::process::Command::new(node);
                    command.arg(script);
                    command
                }
                None => std::process::Command::new(program),
            }
        }
        _ => std::process::Command::new(program),
    }
}

/// Where a stand-in says that it has the plain program running.
fn says_plain(name: &str, process: u32) -> PathBuf {
    socket(name, process).with_added_extension("plain")
}

/// Whether this process, which was a stand-in, has only the plain program running by now. What one
/// that was killed has said doesn't count for a later process with its number.
pub fn runs_plainly(name: &str, process: u32) -> bool {
    std::fs::read_to_string(says_plain(name, process))
        .is_ok_and(|at| kr_hold::started(process).is_some_and(|started| at == started.to_string()))
}

/// The program as it is. We wait for it, because Windows can't put it in our place, and say so for
/// the main process, which sees us in front of it.
pub fn plain(name: &str, mut program: std::process::Command, args: &[OsString]) -> ExitCode {
    // Its keys are its own: Ctrl+C must not end us and leave it behind. A handler of ours stays
    // here, where the setting that ignores Ctrl+C would be handed down to the program too.
    unsafe extern "system" fn stay(event: u32) -> BOOL {
        BOOL::from(matches!(event, CTRL_C_EVENT | CTRL_BREAK_EVENT))
    }
    // SAFETY: a handler that only answers.
    unsafe { SetConsoleCtrlHandler(Some(stay), 1) };
    let says = says_plain(name, group());
    if let (Some(folder), Some(started)) = (says.parent(), kr_hold::started(group())) {
        let _ = private_folder(folder).and_then(|()| std::fs::write(&says, started.to_string()));
    }
    let ran = program.args(args).spawn().and_then(|mut child| {
        // Without a job it runs all the same, and is waited for.
        let job = system::end_with_us(child.as_raw_handle()).ok();
        let status = child.wait();
        // It ended by itself, so what it left running stays, as a browser that signing in opened.
        if let Some(job) = &job {
            system::let_go(job);
        }
        status
    });
    let _ = std::fs::remove_file(&says);
    match ran {
        // As it is: codes have 32 bits here, and an `ExitCode` has eight.
        Ok(status) => std::process::exit(status.code().unwrap_or(1)),
        Err(why) => {
            eprintln!("{name}: {why}");
            ExitCode::from(126)
        }
    }
}

/// It has no limit here.
pub fn can_watch_files() -> bool {
    true
}

/// A folder that only this person can read. What it is in must be there: `kr uninstall` may just have
/// taken all of it away.
pub fn private_folder(folder: &Path) -> io::Result<()> {
    match std::fs::create_dir(folder) {
        Err(why) if why.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(why) => Err(why),
        Ok(()) => system::make_private(folder),
    }
}

/// It has a console of its own that nobody sees, and so has what it runs. Ctrl+Break and the end of
/// the person's window go to all that share a console, whatever group they are in.
pub fn own_session(command: &mut Command) {
    command.as_std_mut().creation_flags(CREATE_NO_WINDOW);
}

/// What a process of ours started, in a job that ends with us.
pub struct Tree(Option<OwnedHandle>);

impl Tree {
    pub fn of(child: &Child) -> Tree {
        Tree(child.raw_handle().and_then(|process| system::end_with_us(process).ok()))
    }

    /// Ends everything in it.
    pub fn end(&mut self) {
        self.0 = None;
    }

    /// Lets what still runs in it stay.
    pub fn leave(&mut self) {
        if let Some(job) = self.0.take() {
            system::let_go(&job);
        }
    }
}

/// Windows has no signals. Ctrl+C that reaches a screen before it takes the keys ends it with a
/// code of its own, which reads here as the signal does elsewhere.
pub fn killed_by(status: &ExitStatus) -> Option<u8> {
    (status.code() == Some(STATUS_CONTROL_C_EXIT)).then_some(130)
}

/// The exit code, or what a shell gives for a process that a signal ended.
pub fn code_of(status: &ExitStatus) -> u8 {
    let code = || status.code().and_then(|code| u8::try_from(code).ok()).unwrap_or(1);
    killed_by(status).unwrap_or_else(code)
}

/// Ends the screen, at once: a console program that reads its own keys can't be asked. What we
/// started may be a script, and the job takes what it started too.
pub async fn stop(screen: &mut Child, drawing: u32, tree: &mut Tree, leave: Duration) {
    if tree.0.is_none() {
        system::kill(drawing);
    }
    tree.end();
    if timeout(leave, screen.wait()).await.is_err() {
        let _ = screen.kill().await;
    }
}

/// The job ends the screen when we are gone, but nobody would put the console right after that.
pub fn end_on_panic(screen: &'static AtomicU32) {
    let (saved, broke) = (Terminal::save(), std::panic::take_hook());
    std::panic::set_hook(Box::new(move |info| {
        let drawing = screen.load(Ordering::Relaxed);
        if drawing != 0 && !crate::term::is_contained() {
            system::kill(drawing);
            saved.undo(crate::term::SCREEN_UNDO);
        }
        broke(info);
    }));
}

/// What tells us to end.
pub struct Stops {
    /// Ctrl+C and Ctrl+Break are the screen's business while it runs.
    interrupt: CtrlC,
    pause: CtrlBreak,
    close: CtrlClose,
    logoff: CtrlLogoff,
    shutdown: CtrlShutdown,
}

pub struct Stop {
    pub code: u8,
    /// The terminal is still there, to be put back.
    pub restore: bool,
}

impl Stops {
    pub fn new() -> Option<Stops> {
        Some(Stops {
            interrupt: ctrl_c().ok()?,
            pause: ctrl_break().ok()?,
            close: ctrl_close().ok()?,
            logoff: ctrl_logoff().ok()?,
            shutdown: ctrl_shutdown().ok()?,
        })
    }

    /// `screen`: one runs.
    pub async fn next(&mut self, screen: bool) -> Stop {
        loop {
            tokio::select! {
                _ = self.close.recv() => return Stop { code: 1, restore: false },
                _ = self.logoff.recv() => return Stop { code: 1, restore: false },
                _ = self.shutdown.recv() => return Stop { code: 1, restore: false },
                _ = self.interrupt.recv() => {
                    if !screen {
                        return Stop { code: 130, restore: true };
                    }
                }
                _ = self.pause.recv() => {}
            }
        }
    }
}

fn mode(handle: STD_HANDLE) -> Option<CONSOLE_MODE> {
    let mut mode = 0;
    // SAFETY: a pointer to what the call fills in. A handle that isn't a console makes it fail.
    let got = unsafe { GetConsoleMode(GetStdHandle(handle), &mut mode) };
    (got != 0).then_some(mode)
}

fn set_mode(handle: STD_HANDLE, mode: CONSOLE_MODE) {
    // SAFETY: no pointers.
    unsafe { SetConsoleMode(GetStdHandle(handle), mode) };
}

/// The console's modes as they were before the screen.
pub struct Terminal {
    input: Option<CONSOLE_MODE>,
    output: Option<CONSOLE_MODE>,
}

impl Terminal {
    pub fn save() -> Terminal {
        Terminal { input: mode(STD_INPUT_HANDLE), output: mode(STD_OUTPUT_HANDLE) }
    }

    /// Undoes what a screen that didn't end by itself left behind.
    pub fn undo(&self, switched_on: &str) {
        let drawing = ENABLE_PROCESSED_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING;
        set_mode(STD_OUTPUT_HANDLE, self.output.unwrap_or_default() | drawing);
        let mut out = std::io::stdout();
        let _ = out.write_all(switched_on.as_bytes()).and_then(|()| out.flush());
        if let Some(input) = self.input {
            set_mode(STD_INPUT_HANDLE, input);
        }
        if let Some(output) = self.output {
            set_mode(STD_OUTPUT_HANDLE, output);
        }
    }
}
