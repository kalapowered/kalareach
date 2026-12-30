// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a new version has to manage before it takes over: its plugins, a holder with a shell, a main
//! process that finds it, and a window in a terminal of its own that types into it.
//!
//! The installed version runs the new one as `kr selftest` with a `KR_HOME` of its own, waits a
//! limited time, and believes only an exit code of 0 with "ok <version>" as the last line.

use super::VERSION;
use crate::plugins::module;
use anyhow::{Context, bail, ensure};
use kr_plugin_api::call::{Answer, Call};
use kr_plugin_api::{Process, Program, Role, Start};
use std::process::ExitCode;

pub fn run() -> ExitCode {
    match check() {
        Ok(()) => {
            println!("ok {VERSION}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error:#}");
            ExitCode::FAILURE
        }
    }
}

fn check() -> anyhow::Result<()> {
    // Everything it makes goes there, and the computer's own sessions stay out of it.
    ensure!(std::env::var_os("KR_HOME").is_some(), "Set KR_HOME to an empty folder first.");
    crate::web::client().context("no secure connections")?;
    for id in kr_plugins::CODED {
        plugin(id).with_context(|| format!("the plugin {id} doesn't work"))?;
    }
    #[cfg(unix)]
    unix::session()?;
    #[cfg(windows)]
    windows::session()?;
    Ok(())
}

/// Reads all of a plugin that came with this version, which nothing does later, and has it do
/// something: that of a shell writes a word, and any other starts, with nobody who does what it
/// asks for.
fn plugin(id: &str) -> anyhow::Result<()> {
    let module = module::inside_in_full(id).map_err(anyhow::Error::msg)?;
    if let Some(shell) = &module.manifest.shell {
        for kind in &shell.kinds {
            let word = "it's in $HOME".to_owned();
            match module.code.ask(&Call::Quote { shell: kind.name.clone(), word }, &[]) {
                Ok(Answer::Text { .. }) => {}
                Ok(other) => bail!("it answers {other:?}"),
                Err(why) => bail!("{why}"),
            }
        }
        return Ok(());
    }
    let process = Process {
        pid: std::process::id(),
        started: 0,
        group: 0,
        name: id.to_owned(),
        path: String::new(),
        args: Vec::new(),
        folder: None,
        elsewhere: false,
        stand_in: false,
    };
    let program = Program {
        session: "selftest".to_owned(),
        process,
        folder: String::new(),
        front: None,
        typed: None,
        saved: None,
        known: Vec::new(),
        waits: Vec::new(),
        drawn: false,
        away: false,
        parcel: None,
    };
    let host = module::host(module::configs(&module.manifest.allow, |_| None));
    let start = Start { host, role: Role::Program(program), can: Vec::new() };
    module.code.starts(&start).map_err(|why| anyhow::anyhow!("{why}"))
}

#[cfg(windows)]
#[path = "selftest_windows.rs"]
mod windows;

#[cfg(unix)]
mod unix {
    use crate::hold::{self, Start};
    use crate::hub::client::Main;
    use crate::hub::{FromMain, ToMain};
    use crate::{paths, system};
    use anyhow::{Context, ensure};
    use std::fs::File;
    use std::io::{Read, Write};
    use std::os::fd::{FromRawFd, OwnedFd};
    use std::os::unix::process::CommandExt;
    use std::path::PathBuf;
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicI32, Ordering};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    /// Each step has this long.
    const STEP: Duration = Duration::from_secs(15);
    /// The updater gives the whole test a minute. What it started has to be gone before that.
    const ALL: Duration = Duration::from_secs(45);
    /// The main process of the test, for the deadline.
    static MAIN: AtomicI32 = AtomicI32::new(0);

    pub fn session() -> anyhow::Result<()> {
        for folder in [paths::root(), paths::run(), paths::sockets()] {
            std::fs::create_dir_all(&folder)?;
            system::make_private(&folder)?;
        }
        let session = hold::new_id();
        let home = paths::root();
        let env = [
            ("HOME", home.clone().into_os_string()),
            ("PATH", "/usr/bin:/bin".into()),
            ("TERM", "xterm-256color".into()),
        ]
        .map(|(name, value)| (name.into(), value));
        let start = Start {
            login: false,
            ..Start::new(
                &session,
                paths::session_socket(&session),
                "/bin/sh".into(),
                home,
                env.into(),
            )
        };
        deadline(paths::session_socket(&session));
        hold::start(&start).context("no holder")?;
        let _session = Holder(paths::session_socket(&session));

        let mut main = Command::new(std::env::current_exe()?);
        main.arg("main").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        let mut main = Running(main.spawn().context("no main process")?);
        MAIN.store(main.0.id() as i32, Ordering::SeqCst);
        wait_for_main(&session).context("the main process doesn't find the session")?;
        window(&session).context("the window doesn't work")?;
        // The window talks to the holder, so it works without one: the main process has to have stayed.
        ensure!(main.0.try_wait()?.is_none() && answers(), "the main process didn't stay");
        Ok(())
    }

    /// A test that hangs ends itself. A holder is a process of its own, so nobody else would.
    fn deadline(socket: PathBuf) {
        std::thread::spawn(move || {
            std::thread::sleep(ALL);
            drop(Holder(socket));
            let main = MAIN.load(Ordering::SeqCst);
            if main > 0 {
                // SAFETY: a plain system call on our own child. This test is over.
                unsafe { libc::kill(main, libc::SIGKILL) };
            }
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

    /// `kr window` in a terminal that we hold the other end of: types a command, reads what the
    /// shell printed and ends the shell.
    fn window(session: &str) -> anyhow::Result<()> {
        let (screen, terminal) = open_terminal()?;
        let mut command = Command::new(std::env::current_exe()?);
        command
            .args(["window", session])
            .env(crate::update::IN_SELFTEST, "1")
            .env_remove("KR_SESSION")
            .env_remove("KR_TTY")
            // A window in the Mac's Terminal tidies up after itself. This one is not in it.
            .env_remove("TERM_PROGRAM")
            .env("TERM", "xterm-256color")
            .stdin(terminal.try_clone()?)
            .stdout(terminal.try_clone()?)
            .stderr(terminal);
        // SAFETY: only system calls that are safe between fork and exec.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut window = Running(command.spawn()?);
        // Its copies of the terminal go, so reading ends when the window does.
        drop(command);

        let (tell, output) = mpsc::channel();
        let mut reader = File::from(screen.try_clone()?);
        std::thread::spawn(move || {
            let mut bytes = [0; 4096];
            while let Ok(read @ 1..) = reader.read(&mut bytes) {
                if tell.send(bytes[..read].to_vec()).is_err() {
                    break;
                }
            }
        });
        let mut keyboard = File::from(screen);
        let mut said = Vec::new();
        // The prompt, so that nothing is typed before the window reads.
        said.extend(output.recv_timeout(STEP).context("it shows nothing")?);
        // Only what the shell ran can spell it out: the typed line has a gap in it.
        keyboard.write_all(b"printf 'kr-%s\\n' works\r")?;
        let start = Instant::now();
        while !said.windows(8).any(|part| part == b"kr-works") {
            let left = STEP.checked_sub(start.elapsed()).context("typing gets no answer")?;
            said.extend(output.recv_timeout(left).context("typing gets no answer")?);
        }
        keyboard.write_all(b"exit\r")?;
        let start = Instant::now();
        loop {
            // It ends as the shell did.
            if let Some(status) = window.0.try_wait()? {
                ensure!(status.success(), "it ended with {status}");
                return Ok(());
            }
            ensure!(start.elapsed() < STEP, "it doesn't close");
            // Its last words have to be read, or it can't finish writing them.
            let _ = output.recv_timeout(Duration::from_millis(50));
        }
    }

    fn open_terminal() -> anyhow::Result<(OwnedFd, OwnedFd)> {
        let (mut screen, mut terminal) = (0, 0);
        let mut size = libc::winsize { ws_row: 24, ws_col: 80, ws_xpixel: 0, ws_ypixel: 0 };
        // SAFETY: openpty writes two descriptors and reads the size. Null means the usual settings.
        let made = unsafe {
            libc::openpty(
                &mut screen,
                &mut terminal,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &raw mut size,
            )
        };
        ensure!(made == 0, "no terminal: {}", std::io::Error::last_os_error());
        // SAFETY: both were just opened and belong to nobody else.
        let pair = unsafe { (OwnedFd::from_raw_fd(screen), OwnedFd::from_raw_fd(terminal)) };
        for end in [screen, terminal] {
            // SAFETY: a plain call on a descriptor that we own. What we start gets its own copies.
            unsafe { libc::fcntl(end, libc::F_SETFD, libc::FD_CLOEXEC) };
        }
        Ok(pair)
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
                // SAFETY: a plain system call on our own child, which isn't reaped yet.
                unsafe { libc::kill(self.0.id() as libc::pid_t, libc::SIGTERM) };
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
}
