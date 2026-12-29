// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! `kr opencode`, in the terminal. It starts a private server, runs the OpenCode screen on it
//! through our proxy until that screen ends, and runs plain OpenCode whenever it can't.

use super::api::Api;
use super::args::{self, Plan};
use super::host::Host;
use super::link;
use super::prepare::Prepare;
use super::proxy::Proxy;
use super::server::Server;
use crate::agents::which::real_program;
use std::ffi::OsString;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};
use tokio::net::{TcpListener, UnixListener};
use tokio::process::{Child, Command};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::{mpsc, watch};
use tokio::time::timeout;

/// How long the screen may take to end when asked.
const LEAVE: Duration = Duration::from_secs(2);
/// Undoes what the OpenCode screen switches on in the terminal, for a screen that we ended.
const UNDO: &str = "\x1b[?1049l\x1b[<u\x1b[>4;0m\x1b[?2004l\x1b[?1004l\x1b[?1000l\x1b[?1002l\
\x1b[?1003l\x1b[?1006l\x1b[?1007l\x1b[r\x1b[0 q\x1b[?25h";

/// The screen's process, so that it doesn't stay behind if this one breaks.
static SCREEN: AtomicU32 = AtomicU32::new(0);

pub fn launch(args: Vec<OsString>) -> ExitCode {
    let Some(opencode) = real_program("opencode") else {
        eprintln!("opencode: command not found");
        return ExitCode::from(127);
    };
    if let Some(plan) = args::plan(&args)
        && on_a_terminal()
        && crate::window::inside()
        && let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build()
    {
        match runtime.block_on(stand_in(&opencode, &plan)) {
            Ok(code) => return code,
            Err(why) => {
                crate::hub::log::start();
                tracing::warn!("opencode runs without KalaReach: {why}");
            }
        }
    }
    let why = std::process::Command::new(&opencode).args(&args).exec();
    eprintln!("opencode: {why}");
    ExitCode::from(126)
}

fn on_a_terminal() -> bool {
    // SAFETY: takes no pointer.
    unsafe { libc::isatty(0) == 1 && libc::isatty(1) == 1 }
}

/// Removes our socket however we leave.
struct Socket(PathBuf);

impl Drop for Socket {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// What the main process may join. Only this person can open it.
fn bind(socket: &Path) -> Option<UnixListener> {
    let run = socket.parent()?;
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(run).ok()?;
    let _ = std::fs::remove_file(socket);
    let listener = UnixListener::bind(socket).ok()?;
    std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o600)).ok()?;
    Some(listener)
}

/// Two words that nobody can guess: a password, and a name for this run.
fn secret() -> Option<String> {
    let mut bytes = [0; 24];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut bytes).ok()?;
    Some(data_encoding::BASE64URL_NOPAD.encode(&bytes))
}

/// The reason, when plain OpenCode has to run after all.
async fn stand_in(opencode: &Path, plan: &Plan) -> Result<ExitCode, &'static str> {
    let here = std::env::current_dir().map_err(|_| "its folder is gone")?;
    let folder = plan.folder.as_deref().unwrap_or(&here).canonicalize();
    let folder = folder.map_err(|_| "its folder is gone")?.to_string_lossy().into_owned();
    let password = secret().ok_or("there is no randomness")?;
    let instance = secret().ok_or("there is no randomness")?.chars().take(8).collect();
    // SAFETY: takes nothing and can't fail.
    let group = unsafe { libc::getpgrp() } as u32;
    let path = link::socket(group);
    let main = bind(&path).ok_or("a socket can't be made")?;
    let _socket = Socket(path);

    let server =
        Server::start(opencode, &password, &here).await.ok_or("its server didn't start")?;
    let api = |url: &str| Api::new(url, password.clone(), folder.clone());
    let first = api(&server.url).ok_or("its server can't be reached")?;
    let info = first.get("/api/info").await.map_err(|_| "its server can't be reached")?;
    if !info["version"].as_str().is_some_and(|version| version.starts_with("2.")) {
        return Err("this version of OpenCode isn't one that we know");
    }

    let front = TcpListener::bind("127.0.0.1:0").await.map_err(|_| "it can't listen")?;
    let address = front.local_addr().map_err(|_| "it can't listen")?;
    let (at, server_at) = watch::channel(server.address);
    let (screen, shown) = watch::channel(None);
    let (show, show_asked) = mpsc::unbounded_channel();
    let prepare = Arc::new(Prepare::new(first));
    let seen = Arc::new(AtomicBool::new(false));
    let proxy = Proxy {
        server: server_at,
        prepare: prepare.clone(),
        screen: Arc::new(screen),
        seen: seen.clone(),
    };
    tokio::spawn(proxy.run(front));
    let url = format!("http://{address}");
    let host = Host {
        instance,
        url,
        password: password.clone(),
        folder: folder.clone(),
        screen: shown,
        show,
    };
    tokio::spawn(host.run(main));

    let broke = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        end(SCREEN.load(Ordering::Relaxed), libc::SIGTERM);
        broke(info);
    }));
    let mut run = Run {
        opencode,
        plan,
        password: &password,
        folder: &folder,
        here: &here,
        address,
        server: Some(server),
        at,
        prepare: prepare.clone(),
        restarted: Vec::new(),
    };
    let code = run.screen(show_asked).await;
    prepare.take_back().await;
    if let Some(server) = run.server {
        server.stop().await;
    }
    let code = code.ok_or("its screen didn't start")?;
    // A screen that gave up before it reached us: words that only the plain one takes.
    if code != 0 && !seen.load(Ordering::Relaxed) {
        return Err("its screen stopped before it reached the server");
    }
    Ok(ExitCode::from(code))
}

struct Run<'a> {
    opencode: &'a Path,
    plan: &'a Plan,
    password: &'a str,
    /// Where OpenCode works, and where this was started from.
    folder: &'a str,
    here: &'a Path,
    /// The proxy.
    address: std::net::SocketAddr,
    server: Option<Server>,
    /// Tells the proxy where the server is.
    at: watch::Sender<std::net::SocketAddr>,
    prepare: Arc<Prepare>,
    /// When the server was started again.
    restarted: Vec<Instant>,
}

async fn ended(server: &mut Option<Server>) {
    match server {
        Some(server) => server.ended().await,
        None => std::future::pending().await,
    }
}

impl Run<'_> {
    /// Runs the OpenCode screen until the person leaves it. Gives its exit code, or nothing if it
    /// couldn't be started at all.
    async fn screen(&mut self, mut show: mpsc::UnboundedReceiver<String>) -> Option<u8> {
        let saved = terminal_settings();
        let mut hangup = signal(SignalKind::hangup()).ok()?;
        let mut terminate = signal(SignalKind::terminate()).ok()?;
        // Ctrl+C and Ctrl+\ are the screen's business while it runs.
        let mut interrupt = signal(SignalKind::interrupt()).ok()?;
        let mut quit = signal(SignalKind::quit()).ok()?;
        let mut words = self.plan.first.clone();
        loop {
            let mut screen = Command::new(self.opencode)
                .args(&words)
                .arg("--server")
                .arg(format!("http://{}", self.address))
                .env("OPENCODE_PASSWORD", self.password)
                .env_remove("OPENCODE_SERVER_PASSWORD")
                .spawn()
                .ok()?;
            SCREEN.store(screen.id().unwrap_or_default(), Ordering::Relaxed);
            let session = loop {
                tokio::select! {
                    status = screen.wait() => {
                        SCREEN.store(0, Ordering::Relaxed);
                        let status = status.ok()?;
                        let code = status.code().or_else(|| Some(128 + status.signal()?))?;
                        return Some(code as u8);
                    }
                    // The screen waits for a server at the same place and goes on.
                    () = ended(&mut self.server) => self.again().await,
                    Some(session) = show.recv() => break session,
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
            undo(saved.as_ref());
            words = self.plan.again.clone();
            words.push("--session".into());
            words.push(session.into());
        }
    }

    /// Starts the server again after it ended by itself, a few times a minute at most.
    async fn again(&mut self) {
        self.server = None;
        self.restarted.retain(|at| at.elapsed() < Duration::from_secs(60));
        if self.restarted.len() >= 3 {
            return;
        }
        self.restarted.push(Instant::now());
        let Some(server) = Server::start(self.opencode, self.password, self.here).await else {
            return;
        };
        if let Some(api) = Api::new(&server.url, self.password.to_owned(), self.folder.to_owned()) {
            self.prepare.server(api).await;
        }
        let _ = self.at.send(server.address);
        self.server = Some(server);
    }
}

fn end(process: u32, with: libc::c_int) {
    if process > 0 {
        // SAFETY: takes no pointer.
        unsafe { libc::kill(process as libc::pid_t, with) };
    }
}

/// Ends the screen. `opencode` may be a script that passes the signal on, so it is asked first.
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
