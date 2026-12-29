// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! `kr codex`, in the terminal. It starts a private app server, stands between it and the Codex
//! screen until that screen ends, and runs plain Codex whenever it can't.
//!
//! Nothing of ours outlives the screen: the server lives on its standard input, which only this
//! process holds.

use super::args::{self, Plan};
use super::link;
use super::relay::{self, Setup};
use super::watch::Watch;
use crate::agents::which::real_program;
use serde_json::{Map, Value};
use std::ffi::OsString;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{ExitCode, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::net::UnixListener;
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc;
use tokio::time::timeout;

/// How long our part may take to start before plain Codex runs instead.
const READY: Duration = Duration::from_secs(2);
/// How long the screen or the server may take to end when asked.
const LEAVE: Duration = Duration::from_secs(2);
/// Undoes what the Codex screen switches on in the terminal, for a screen that we ended.
const UNDO: &str = "\x1b[?1049l\x1b[<u\x1b[>4;0m\x1b[?2004l\x1b[?1004l\x1b[?1000l\x1b[?1002l\
\x1b[?1003l\x1b[?1006l\x1b[?1007l\x1b[r\x1b[0 q\x1b[?25h";

/// The screen's process, so that it doesn't stay behind if this one breaks.
static SCREEN: AtomicU32 = AtomicU32::new(0);

pub fn launch(args: Vec<OsString>) -> ExitCode {
    let Some(codex) = real_program("codex") else {
        eprintln!("codex: command not found");
        return ExitCode::from(127);
    };
    if let Some(plan) = args::plan(&args)
        && on_a_terminal()
        && crate::window::inside()
    {
        // Before the runtime, which may start threads.
        let watch = Watch::start(UNDO.as_bytes());
        if let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build() {
            match runtime.block_on(stand_in(&codex, plan, watch.as_ref())) {
                Ok(code) => return code,
                Err(why) => {
                    crate::hub::log::start();
                    tracing::warn!("codex runs without KalaReach: {why}");
                }
            }
        }
    }
    let why = std::process::Command::new(&codex).args(&args).exec();
    eprintln!("codex: {why}");
    ExitCode::from(126)
}

fn on_a_terminal() -> bool {
    // SAFETY: takes no pointer.
    unsafe { libc::isatty(0) == 1 && libc::isatty(1) == 1 }
}

/// Removes our sockets however we leave.
struct Sockets([PathBuf; 2]);

impl Drop for Sockets {
    fn drop(&mut self) {
        for socket in &self.0 {
            let _ = std::fs::remove_file(socket);
        }
    }
}

/// The reason, when plain Codex has to run after all.
async fn stand_in(
    codex: &Path,
    plan: Plan,
    watch: Option<&Watch>,
) -> Result<ExitCode, &'static str> {
    let folder = std::env::current_dir().map_err(|_| "its folder is gone")?;
    let profile = match &plan.profile {
        // Codex says itself what is wrong with a profile that we can't read.
        Some(name) => read_profile(name).ok_or("its profile can't be read")?,
        None => Map::new(),
    };
    // SAFETY: takes nothing and can't fail.
    let group = unsafe { libc::getpgrp() } as u32;
    let main_socket = link::socket(group);
    let no_socket = "a socket can't be made";
    let run = main_socket.parent().ok_or(no_socket)?.to_owned();
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&run).map_err(|_| no_socket)?;
    let screen_socket = run.join(format!("{}.screen", std::process::id()));
    let _sockets = Sockets([screen_socket.clone(), main_socket.clone()]);
    let screen = bind(&screen_socket).ok_or(no_socket)?;
    let main = bind(&main_socket).ok_or(no_socket)?;
    let (mut server, server_in, server_out) = start_server(codex, &plan.server, &folder)
        .await
        .ok_or("its app server didn't answer in two seconds")?;

    let (restarts, restarted) = mpsc::unbounded_channel();
    let seen = Arc::new(AtomicBool::new(false));
    let relay = tokio::spawn(relay::run(Setup {
        server_in,
        server_out,
        screen,
        main,
        profile,
        folder: folder.clone(),
        restarts,
        seen: seen.clone(),
    }));

    let broke = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        end(SCREEN.load(Ordering::Relaxed), libc::SIGTERM);
        broke(info);
    }));
    let ours = Ours { server: &mut server, socket: &screen_socket, restarts: restarted, watch };
    let code = show(codex, &plan, &folder, ours).await;

    // Its input closes with the relay, and the server ends what it runs and then itself.
    relay.abort();
    let _ = relay.await;
    if timeout(LEAVE, server.wait()).await.is_err()
        && let Some(group) = server.id()
    {
        // SAFETY: the server leads a process group of its own.
        unsafe { libc::killpg(group as libc::pid_t, libc::SIGKILL) };
    }
    let code = code.ok_or("its screen didn't start")?;
    // A screen that gave up before it reached us: an older Codex, or words that only the plain
    // one takes.
    if code != 0 && !seen.load(Ordering::Relaxed) {
        return Err("its screen stopped before it reached the app server");
    }
    Ok(ExitCode::from(code))
}

fn bind(socket: &Path) -> Option<UnixListener> {
    let _ = std::fs::remove_file(socket);
    let listener = UnixListener::bind(socket).ok()?;
    std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o600)).ok()?;
    Some(listener)
}

type Server = (Child, ChildStdin, Lines<BufReader<ChildStdout>>);

/// A server that is too slow is not killed: in the middle of its first start it may hold a lock
/// that the plain Codex after it would wait for. Its input closes, and it ends by itself.
async fn start_server(codex: &Path, settings: &[OsString], folder: &Path) -> Option<Server> {
    let mut server = Command::new(codex)
        .arg("app-server")
        .args(settings)
        .current_dir(folder)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        // Keys at the desk are for the screen only.
        .process_group(0)
        .spawn()
        .ok()?;
    let mut input = server.stdin.take()?;
    let mut output = BufReader::new(server.stdout.take()?).lines();
    // A request before `initialize` is refused, and that is enough to know that it is there.
    let ping = br#"{"id":"kr-ready","method":"thread/loaded/list","params":{}}"#;
    let answered = async {
        input.write_all(ping).await.ok()?;
        input.write_all(b"\n").await.ok()?;
        while !output.next_line().await.ok()??.contains("kr-ready") {}
        Some(())
    };
    timeout(READY, answered).await.ok()??;
    Some((server, input, output))
}

/// `$CODEX_HOME/<name>.config.toml`.
fn read_profile(name: &str) -> Option<Map<String, Value>> {
    let home = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| Some(std::env::home_dir()?.join(".codex")))?;
    let text = std::fs::read_to_string(home.join(format!("{name}.config.toml"))).ok()?;
    let table: toml::Table = toml::from_str(&text).ok()?;
    match serde_json::to_value(table).ok()? {
        Value::Object(settings) => Some(settings),
        _ => None,
    }
}

/// What the screen runs against.
struct Ours<'a> {
    server: &'a mut Child,
    socket: &'a Path,
    restarts: mpsc::UnboundedReceiver<Option<String>>,
    watch: Option<&'a Watch>,
}

/// Runs the Codex screen until the person leaves it. Gives its exit code, or nothing if it
/// couldn't be started at all.
async fn show(codex: &Path, plan: &Plan, folder: &Path, ours: Ours<'_>) -> Option<u8> {
    let Ours { server, socket, mut restarts, watch } = ours;
    let mut remote = OsString::from("unix://");
    remote.push(socket);
    let saved = terminal_settings();
    let mut hangup = signal(SignalKind::hangup()).ok()?;
    let mut terminate = signal(SignalKind::terminate()).ok()?;
    // Ctrl+C and Ctrl+\ are the screen's business while it runs.
    let mut interrupt = signal(SignalKind::interrupt()).ok()?;
    let mut quit = signal(SignalKind::quit()).ok()?;
    let mut words = plan.screen.clone();
    loop {
        let mut command = Command::new(codex);
        command.arg("--remote").arg(&remote);
        if !plan.folder {
            // Without it the screen skips the question whether to trust the folder.
            command.arg("-C").arg(folder);
        }
        let mut screen = command.args(&words).spawn().ok()?;
        let running = |process| {
            SCREEN.store(process, Ordering::Relaxed);
            if let Some(watch) = watch {
                watch.screen(process);
            }
        };
        running(screen.id().unwrap_or_default());
        let again = loop {
            tokio::select! {
                status = screen.wait() => {
                    running(0);
                    let status = status.ok()?;
                    let code = status.code().or_else(|| Some(128 + status.signal()?))?;
                    return Some(code as u8);
                }
                Some(resume) = restarts.recv() => break resume,
                status = server.wait() => {
                    // A screen without its server only tries to reach it again and again.
                    stop(&mut screen).await;
                    running(0);
                    undo(saved.as_ref());
                    let how = status.map_or_else(|why| why.to_string(), |status| status.to_string());
                    eprintln!("codex: its app server stopped ({how}). Go on with: codex resume");
                    return Some(1);
                }
                _ = hangup.recv() => {
                    stop(&mut screen).await;
                    return Some(128 + libc::SIGHUP as u8);
                }
                _ = terminate.recv() => {
                    stop(&mut screen).await;
                    undo(saved.as_ref());
                    return Some(128 + libc::SIGTERM as u8);
                }
                _ = interrupt.recv() => {}
                _ = quit.recv() => {}
            }
        };
        stop(&mut screen).await;
        running(0);
        undo(saved.as_ref());
        words = plan.options.clone();
        if let Some(thread) = again {
            words.push("resume".into());
            words.push(thread.into());
        }
    }
}

fn end(process: u32, with: libc::c_int) {
    if process > 0 {
        // SAFETY: takes no pointer.
        unsafe { libc::kill(process as libc::pid_t, with) };
    }
}

/// Ends the screen. `codex` may be a script that passes the signal on, so it is asked first.
async fn stop(screen: &mut Child) {
    end(screen.id().unwrap_or_default(), libc::SIGTERM);
    if timeout(LEAVE, screen.wait()).await.is_err() {
        let _ = screen.kill().await;
    }
}

fn terminal_settings() -> Option<libc::termios> {
    // SAFETY: a pointer to the settings that the call fills in.
    unsafe {
        let mut settings: libc::termios = std::mem::zeroed();
        (libc::tcgetattr(0, &mut settings) == 0).then_some(settings)
    }
}

fn undo(saved: Option<&libc::termios>) {
    let mut out = std::io::stdout();
    let _ = out.write_all(UNDO.as_bytes()).and_then(|()| out.flush());
    if let Some(saved) = saved {
        // SAFETY: settings that tcgetattr filled in.
        unsafe { libc::tcsetattr(0, libc::TCSADRAIN, saved) };
    }
}
