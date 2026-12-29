// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What `kr codex` asks of Windows: the console, its events, and jobs that end what we started.

use crate::system;
use std::ffi::OsString;
use std::io::{self, Write};
use std::os::windows::io::OwnedHandle;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{ExitCode, ExitStatus};
use std::sync::atomic::AtomicU32;
use std::time::Duration;
use tokio::process::{Child, Command};
use tokio::signal::windows::{CtrlBreak, CtrlC, CtrlClose, CtrlLogoff, CtrlShutdown};
use tokio::signal::windows::{ctrl_break, ctrl_c, ctrl_close, ctrl_logoff, ctrl_shutdown};
use tokio::time::timeout;
use windows_sys::Win32::System::Console::{
    CONSOLE_MODE, ENABLE_PROCESSED_OUTPUT, ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode,
    GetStdHandle, STD_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetConsoleMode,
};
use windows_sys::Win32::System::Threading::CREATE_NEW_PROCESS_GROUP;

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

/// Plain Codex. We wait for it, because Windows can't put it in our place.
pub fn plain(codex: &Path, args: &[OsString]) -> ExitCode {
    // Its keys are its own: Ctrl+C must not end us and leave it behind.
    // SAFETY: no handler, only that we ignore it.
    unsafe { windows_sys::Win32::System::Console::SetConsoleCtrlHandler(None, 1) };
    let job = std::process::Command::new(codex).args(args).spawn().and_then(|mut child| {
        use std::os::windows::io::AsRawHandle;
        let _job = system::end_with_us(child.as_raw_handle())?;
        child.wait()
    });
    match job {
        Ok(status) => {
            ExitCode::from(status.code().and_then(|code| code.try_into().ok()).unwrap_or(1))
        }
        Err(why) => {
            eprintln!("codex: {why}");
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
}

/// Windows has no signals that a process is killed by.
pub fn killed_by(_status: &ExitStatus) -> Option<u8> {
    None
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
