// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What `kr codex` asks of Windows: the console, its events, and jobs that end what we started.

use crate::agents::which::real_program;
use crate::system;
use std::ffi::OsString;
use std::io::{self, Write};
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{ExitCode, ExitStatus};
use std::sync::atomic::AtomicU32;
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
use windows_sys::Win32::System::Threading::CREATE_NEW_PROCESS_GROUP;
use windows_sys::core::BOOL;

/// Windows ends a job, with all that is in it, when we end. So nothing has to watch over us.
pub enum Watch {}

impl Watch {
    pub fn screen(&self, _process: u32) {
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

/// What npm's `.cmd` script for a program runs, from the folder that the script is in.
const NPM: &[(&str, &str)] = &[
    ("codex", r"node_modules\@openai\codex\bin\codex.js"),
    ("opencode", r"node_modules\@opencode\cli\bin\opencode.exe"),
];

/// npm puts a program in place as a `.cmd` script. `cmd` takes no argument with a line break in
/// it, and asks "Terminate batch job (Y/N)?" after Ctrl+C, so we run what the script would.
pub fn command(program: &Path) -> std::process::Command {
    let ran = NPM.iter().find_map(|(name, ran)| {
        let ours = program.extension().is_some_and(|end| end.eq_ignore_ascii_case("cmd"))
            && program.file_stem().is_some_and(|stem| stem.eq_ignore_ascii_case(name));
        ours.then(|| program.with_file_name(ran)).filter(|ran| ran.is_file())
    });
    match ran {
        Some(script) if script.extension().is_some_and(|end| end == "js") => {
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
        Some(native) => std::process::Command::new(native),
        None => std::process::Command::new(program),
    }
}

/// Plain Codex. We wait for it, because Windows can't put it in our place.
pub fn plain(codex: &Path, args: &[OsString]) -> ExitCode {
    // Its keys are its own: Ctrl+C must not end us and leave it behind. A handler of ours stays
    // here, where the setting that ignores Ctrl+C would be handed down to Codex too.
    unsafe extern "system" fn stay(event: u32) -> BOOL {
        BOOL::from(matches!(event, CTRL_C_EVENT | CTRL_BREAK_EVENT))
    }
    // SAFETY: a handler that only answers.
    unsafe { SetConsoleCtrlHandler(Some(stay), 1) };
    let ran = command(codex).args(args).spawn().and_then(|mut child| {
        // Without a job it runs all the same, and is waited for.
        let job = system::end_with_us(child.as_raw_handle()).ok();
        let status = child.wait();
        // It ended by itself, so what it left running stays, as a browser that signing in opened.
        if let Some(job) = &job {
            system::let_go(job);
        }
        status
    });
    match ran {
        Ok(status) => {
            ExitCode::from(status.code().and_then(|code| code.try_into().ok()).unwrap_or(1))
        }
        Err(why) => {
            eprintln!("{}: {why}", codex.file_stem().unwrap_or_default().to_string_lossy());
            ExitCode::from(126)
        }
    }
}

/// A folder that only this person can read.
pub fn private_folder(folder: &Path) -> io::Result<()> {
    std::fs::create_dir_all(folder)?;
    system::make_private(folder)
}

/// Ctrl+C at the desk is for the screen only.
pub fn apart(command: &mut Command) {
    command.as_std_mut().creation_flags(CREATE_NEW_PROCESS_GROUP);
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

/// Ends the screen. `codex` may be a script, and the job takes what it started too.
pub async fn stop(screen: &mut Child, _drawing: u32, tree: &mut Tree, leave: Duration) {
    tree.end();
    if timeout(leave, screen.wait()).await.is_err() {
        let _ = screen.kill().await;
    }
}

/// The job does it.
pub fn end_on_panic(_screen: &'static AtomicU32) {}

/// What tells `kr codex` to end.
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

    pub async fn next(&mut self) -> Stop {
        loop {
            tokio::select! {
                _ = self.close.recv() => return Stop { code: 1, restore: false },
                _ = self.logoff.recv() => return Stop { code: 1, restore: false },
                _ = self.shutdown.recv() => return Stop { code: 1, restore: false },
                _ = self.interrupt.recv() => {}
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
