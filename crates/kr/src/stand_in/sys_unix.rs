// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a stand-in asks of Unix: signals, process groups and the terminal's settings.

pub use super::watch::Watch;
use std::ffi::{CString, OsString};
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{ExitCode, ExitStatus};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;
use tokio::process::{Child, Command};
use tokio::signal::unix::{Signal, SignalKind, signal};
use tokio::time::{sleep, timeout};

pub fn on_a_terminal() -> bool {
    // SAFETY: takes no pointer.
    unsafe { libc::isatty(0) == 1 && libc::isatty(1) == 1 }
}

/// The process group of this terminal's program, which the screen is in too.
pub fn group() -> u32 {
    // SAFETY: takes nothing and can't fail.
    unsafe { libc::getpgrp() as u32 }
}

/// The process group of another process, if there is such a process.
pub fn group_of(process: u32) -> Option<u32> {
    // SAFETY: takes no pointer.
    u32::try_from(unsafe { libc::getpgid(process as libc::pid_t) }).ok()
}

/// Whether anything of this process group still runs. It may outlive the process that led it.
#[cfg(test)]
pub fn group_runs(group: u32) -> bool {
    // SAFETY: takes no pointer.
    unsafe { libc::killpg(group as libc::pid_t, 0) == 0 }
}

/// A copy of us that removes `names` and puts the terminal back if we are killed.
pub fn watch(undo: &'static [u8], names: &[&Path]) -> Option<Watch> {
    let names = names.iter().filter_map(|name| CString::new(name.as_os_str().as_bytes()).ok());
    Watch::start(undo, names.collect())
}

pub fn command(program: &Path, _packages: &[String]) -> std::process::Command {
    std::process::Command::new(program)
}

/// The plain program comes in the place of its stand-in here, so there is none any more.
pub fn runs_plainly(_name: &str, _process: u32) -> bool {
    false
}

/// The program as it is, in our place.
pub fn plain(name: &str, mut program: std::process::Command, args: &[OsString]) -> ExitCode {
    let why = program.args(args).exec();
    eprintln!("{name}: {why}");
    ExitCode::from(126)
}

/// Whether the person still has room to watch files. One place is for a library that watches, and
/// one for the runtime around it.
pub fn can_watch_files() -> bool {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: plain calls, and what they gave is closed again at once.
        let tried = [(); 2].map(|()| unsafe { libc::inotify_init1(libc::IN_CLOEXEC) });
        for place in tried.into_iter().filter(|&place| place >= 0) {
            // SAFETY: it was just made here.
            unsafe { libc::close(place) };
        }
        tried.iter().all(|&place| place >= 0)
    }
    #[cfg(not(target_os = "linux"))]
    true
}

/// A folder that only this person can read. What it is in must be there: `kr uninstall` may just have
/// taken all of it away.
pub fn private_folder(folder: &Path) -> io::Result<()> {
    match std::fs::DirBuilder::new().mode(0o700).create(folder) {
        Err(why) if why.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        made => made,
    }
}

pub fn own_session(command: &mut Command) {
    // SAFETY: setsid is safe to call between fork and exec.
    unsafe {
        command.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
}

/// What a process of ours started, to end all of it.
pub struct Tree(Option<u32>);

impl Tree {
    pub fn of(child: &Child) -> Tree {
        Tree(child.id())
    }

    /// Ends the group that the process leads.
    pub fn end(&mut self) {
        if let Some(group) = self.0.take() {
            // SAFETY: takes no pointer. The server leads a process group of its own.
            unsafe { libc::killpg(group as libc::pid_t, libc::SIGKILL) };
        }
    }

    /// Lets what still runs in the group stay.
    pub fn leave(&mut self) {
        self.0 = None;
    }
}

/// The status of a screen that was killed, so that it didn't put the terminal back itself.
pub fn killed_by(status: &ExitStatus) -> Option<u8> {
    status.signal().map(|signal| (128 + signal) as u8)
}

fn end(process: u32, with: libc::c_int) -> bool {
    // SAFETY: takes no pointer.
    process > 0 && unsafe { libc::kill(process as libc::pid_t, with) } == 0
}

/// The exit code, or what a shell gives for a process that a signal ended.
pub fn code_of(status: &ExitStatus) -> u8 {
    let code = || status.code().and_then(|code| u8::try_from(code).ok()).unwrap_or(1);
    killed_by(status).unwrap_or_else(code)
}

/// Ends the screen. What we started may be a script, so both it and the process that draws are
/// asked.
pub async fn stop(screen: &mut Child, drawing: u32, _tree: &mut Tree, leave: Duration) {
    let started = screen.id().unwrap_or_default();
    end(started, libc::SIGTERM);
    if drawing != started {
        end(drawing, libc::SIGTERM);
    }
    let gone = async {
        let _ = screen.wait().await;
        while drawing != started && end(drawing, 0) {
            sleep(Duration::from_millis(20)).await;
        }
    };
    if timeout(leave, gone).await.is_err() {
        if drawing != started {
            end(drawing, libc::SIGKILL);
        }
        let _ = screen.kill().await;
    }
}

/// So that the screen doesn't stay behind if we break.
pub fn end_on_panic(screen: &'static AtomicU32) {
    let broke = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if !crate::term::is_contained() {
            end(screen.load(Ordering::Relaxed), libc::SIGTERM);
        }
        broke(info);
    }));
}

/// What tells us to end.
pub struct Stops {
    hangup: Signal,
    terminate: Signal,
    /// Ctrl+C and Ctrl+\ are the screen's business while it runs.
    interrupt: Signal,
    quit: Signal,
}

pub struct Stop {
    pub code: u8,
    /// The terminal is still there, to be put back.
    pub restore: bool,
}

impl Stops {
    pub fn new() -> Option<Stops> {
        Some(Stops {
            hangup: signal(SignalKind::hangup()).ok()?,
            terminate: signal(SignalKind::terminate()).ok()?,
            interrupt: signal(SignalKind::interrupt()).ok()?,
            quit: signal(SignalKind::quit()).ok()?,
        })
    }

    /// `screen`: one runs.
    pub async fn next(&mut self, screen: bool) -> Stop {
        loop {
            tokio::select! {
                _ = self.hangup.recv() => {
                    return Stop { code: 128 + libc::SIGHUP as u8, restore: false };
                }
                _ = self.terminate.recv() => {
                    return Stop { code: 128 + libc::SIGTERM as u8, restore: true };
                }
                _ = self.interrupt.recv() => {
                    if !screen {
                        return Stop { code: 128 + libc::SIGINT as u8, restore: true };
                    }
                }
                _ = self.quit.recv() => {}
            }
        }
    }
}

/// The terminal's settings as they were before the screen.
pub struct Terminal(Option<libc::termios>);

impl Terminal {
    pub fn save() -> Terminal {
        // SAFETY: a pointer to the settings that the call fills in.
        unsafe {
            let mut settings: libc::termios = std::mem::zeroed();
            Terminal((libc::tcgetattr(0, &mut settings) == 0).then_some(settings))
        }
    }

    /// Undoes what a screen that didn't end by itself left behind.
    pub fn undo(&self, switched_on: &str) {
        // Behind another program, or the shell after Ctrl+Z, it isn't ours to change, and trying to
        // would stop us.
        // SAFETY: takes no pointer.
        if unsafe { libc::tcgetpgrp(0) != libc::getpgrp() } {
            return;
        }
        let mut out = std::io::stdout();
        let _ = out.write_all(switched_on.as_bytes()).and_then(|()| out.flush());
        if let Some(saved) = &self.0 {
            // SAFETY: settings that tcgetattr filled in.
            unsafe { libc::tcsetattr(0, libc::TCSADRAIN, saved) };
        }
    }
}
