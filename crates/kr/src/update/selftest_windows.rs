// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The Windows half of `kr selftest`: the window is in a pseudoconsole. The updater keeps what is
//! started here in a job, so it goes with the test.

use crate::hold::{self, Start};
use crate::hub::client::Main;
use crate::hub::{FromMain, ToMain};
use crate::{paths, system};
use anyhow::{Context, ensure};
use kr_hold::windows::conpty::Pseudoconsole;
use kr_wire::TermSize;
use std::ffi::OsString;
use std::io::{Read, Write};
use std::os::windows::io::AsRawHandle;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
use windows_sys::Win32::System::Threading::{
    GetExitCodeProcess, TerminateProcess, WaitForSingleObject,
};

/// Each step has this long.
const STEP: Duration = Duration::from_secs(15);
/// The updater gives the whole test a minute. What it started has to be gone before that.
const ALL: Duration = Duration::from_secs(45);

/// `started` is when the whole test did.
pub fn session(started: Instant) -> anyhow::Result<()> {
    for folder in [paths::root(), paths::run(), paths::sockets()] {
        std::fs::create_dir_all(&folder)?;
        system::make_private(&folder)?;
    }
    let windows =
        std::env::var_os("SystemRoot").map_or_else(|| r"C:\Windows".into(), PathBuf::from);
    let shell = system::tools::command_line();
    let home = paths::root();
    let mut env: Vec<(OsString, OsString)> = ["SystemRoot", "SystemDrive", "TEMP", "TMP"]
        .into_iter()
        .filter_map(|name| Some((name.into(), std::env::var_os(name)?)))
        .collect();
    env.push(("PATH".into(), windows.join("System32").into()));
    let session = hold::new_id();
    let start = Start {
        login: false,
        ..Start::new(&session, paths::session_socket(&session), shell, home, env)
    };
    deadline(paths::session_socket(&session), started);
    hold::start(&start).context("no holder")?;
    let _session = Holder(paths::session_socket(&session));

    let mut main = Command::new(std::env::current_exe()?);
    main.arg("main").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    let mut main = Running(main.spawn().context("no main process")?);
    wait_for_main(&session).context("the main process doesn't find the session")?;
    window(&session).context("the window doesn't work")?;
    // The window talks to the holder, so it works without one: the main process has to have stayed.
    ensure!(main.0.try_wait()?.is_none() && answers(), "the main process didn't stay");
    Ok(())
}

/// A test that hangs ends itself. A holder is a process of its own, so it is closed first.
fn deadline(socket: PathBuf, started: Instant) {
    std::thread::spawn(move || {
        std::thread::sleep(ALL.saturating_sub(started.elapsed()));
        drop(Holder(socket));
        eprintln!("not done within {ALL:?}");
        std::process::exit(1);
    });
}

/// Whether the main process says anything at all.
fn answers() -> bool {
    let reply = Main::connect().and_then(|mut main| {
        main.send(&ToMain::Status)?;
        main.recv()
    });
    matches!(reply, Ok(FromMain::Status { .. }))
}

fn wait_for_main(session: &str) -> anyhow::Result<()> {
    let start = Instant::now();
    loop {
        let listed = Main::connect().and_then(|mut main| {
            main.send(&ToMain::Status)?;
            main.recv()
        });
        if let Ok(FromMain::Status { status }) = listed
            && status.sessions.iter().any(|listed| listed.session.id == session)
        {
            return Ok(());
        }
        ensure!(start.elapsed() < STEP, "not within {STEP:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// `kr window` in a pseudoconsole that we hold the other end of: types a command, reads what the
/// shell printed and ends the shell.
fn window(session: &str) -> anyhow::Result<()> {
    let root = paths::root();
    let size = TermSize { cols: 80, rows: 24 };
    let (console, mut keyboard, mut screen) = Pseudoconsole::open(&root, size)?;
    let mut env: Vec<(OsString, OsString)> =
        std::env::vars_os().filter(|(name, _)| !name.eq_ignore_ascii_case("KR_SESSION")).collect();
    env.push((crate::update::IN_SELFTEST.into(), "1".into()));
    let args = ["window".as_ref(), session.as_ref()];
    let (window, _) = console.spawn(&std::env::current_exe()?, &args, &env, &root)?;

    let (tell, output) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = [0; 4096];
        while let Ok(read @ 1..) = screen.read(&mut bytes) {
            if tell.send(bytes[..read].to_vec()).is_err() {
                break;
            }
        }
    });
    let mut said = Vec::new();
    let mut hear = |wanted: &[u8]| -> anyhow::Result<()> {
        let start = Instant::now();
        while !said.windows(wanted.len()).any(|part| part == wanted) {
            let left = STEP.checked_sub(start.elapsed()).context("no answer")?;
            said.extend(output.recv_timeout(left).context("no answer")?);
        }
        Ok(())
    };
    // The prompt, so that nothing is typed before the window reads.
    hear(b">").context("it shows nothing")?;
    // Only what the shell ran can spell it out: the typed line has a sum in it.
    keyboard.write_all(b"set /a 4321*1000+7\r")?;
    hear(b"4321007").context("typing gets no answer")?;
    keyboard.write_all(b"exit\r")?;

    let start = Instant::now();
    let mut code = 1;
    // It ends as the shell did. Its last words have to be read, or it can't finish writing them.
    // SAFETY: a handle that lives, and a pointer to the code.
    unsafe {
        while WaitForSingleObject(window.as_raw_handle(), 50) != WAIT_OBJECT_0 {
            while output.try_recv().is_ok() {}
            if start.elapsed() >= STEP {
                TerminateProcess(window.as_raw_handle(), 1);
                anyhow::bail!("it doesn't close");
            }
        }
        GetExitCodeProcess(window.as_raw_handle(), &mut code);
    }
    console.close();
    ensure!(code == 0, "it ended with {code}");
    Ok(())
}

/// Closes the session, and with it its shell.
struct Holder(PathBuf);

impl Drop for Holder {
    fn drop(&mut self) {
        if let Ok(mut holder) = kr_hold::Conn::connect(&self.0, "selftest", false) {
            let _ = holder.close();
        }
    }
}

/// A process of ours, ended when we are done with it.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        if self.0.try_wait().is_ok_and(|done| done.is_none()) {
            system::ask(self.0.id(), "stop");
            for _ in 0..100 {
                if self.0.try_wait().is_ok_and(|done| done.is_some()) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}
