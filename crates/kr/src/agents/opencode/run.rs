// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! `kr opencode`, in the terminal. It starts a private server, runs the OpenCode screen on it
//! through our proxy until that screen ends, and runs plain OpenCode whenever it can't.

use super::api::Api;
use super::args::{self, Plan};
use super::host::Host;
use super::link::{self, Down};
use super::prepare::{self, Prepare};
use super::proxy::Proxy;
use super::server::Server;
use crate::agents::codex::sock::Listener;
use crate::agents::codex::sys::{self, Stops, Terminal, Tree, Watch};
use crate::agents::which::real_program;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};
use tokio::net::TcpListener;
use tokio::process::Command;
use tokio::sync::{mpsc, watch};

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
        && sys::on_a_terminal()
        && crate::window::inside()
        && !crate::system::switched_off()
    {
        let socket = link::socket(sys::group());
        // Before the runtime, which may start threads.
        let watch = sys::watch(UNDO.as_bytes(), &[&socket]);
        if let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build() {
            match runtime.block_on(stand_in(&opencode, &plan, socket, watch.as_ref())) {
                Ok(code) => return code,
                Err(why) => {
                    crate::hub::log::start();
                    tracing::warn!("opencode runs without KalaReach: {why}");
                }
            }
            // On Windows a read of a pipe that a slow server still holds would be waited for.
            runtime.shutdown_background();
        }
    }
    sys::plain(&opencode, &args)
}

/// Removes our socket however we leave.
struct Socket(PathBuf);

impl Drop for Socket {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// What the main process may join. Only this person can open it.
fn bind(socket: &Path) -> Option<Listener> {
    sys::private_folder(socket.parent()?).ok()?;
    Listener::bind(socket).ok()
}

/// Two words that nobody can guess: a password, and a name for this run.
fn secret() -> Option<String> {
    let mut bytes = [0; 24];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut bytes).ok()?;
    Some(data_encoding::BASE64URL_NOPAD.encode(&bytes))
}

/// The reason, when plain OpenCode has to run after all.
async fn stand_in(
    opencode: &Path,
    plan: &Plan,
    socket: PathBuf,
    watch: Option<&Watch>,
) -> Result<ExitCode, &'static str> {
    let here = std::env::current_dir().map_err(|_| "its folder is gone")?;
    let given = plan.folder.as_deref().unwrap_or(&here);
    // On Windows the real path starts with "\\?\", which OpenCode would keep and show.
    let folder = if cfg!(windows) { std::path::absolute(given) } else { given.canonicalize() };
    let folder = folder.map_err(|_| "its folder is gone")?.to_string_lossy().into_owned();
    let password = secret().ok_or("there is no randomness")?;
    let instance = secret().ok_or("there is no randomness")?.chars().take(8).collect();
    let main = bind(&socket).ok_or("a socket can't be made")?;
    // Beside the socket, and named after the same process group.
    let mut record = socket.clone().into_os_string();
    record.push(format!("-{instance}.told"));
    let run = socket.parent().map(Path::to_path_buf).unwrap_or_default();
    let _socket = Socket(socket);

    let server =
        Server::start(opencode, &password, &here).await.ok_or("its server didn't start")?;
    let api = |url: &str| Api::new(url, password.clone(), folder.clone());
    let first = api(&server.url).ok_or("its server can't be reached")?;
    if !first.guarded().await {
        return Err("its server doesn't turn away a request without the password");
    }
    let info = first.get("/api/info").await.map_err(|_| "its server can't be reached")?;
    if !info["version"].as_str().is_some_and(|version| version.starts_with("2.")) {
        return Err("this version of OpenCode isn't one that we know");
    }

    let front = TcpListener::bind("127.0.0.1:0").await.map_err(|_| "it can't listen")?;
    let address = front.local_addr().map_err(|_| "it can't listen")?;
    let (at, server_at) = watch::channel(Some(server.address));
    let (screen, shown) = watch::channel(None);
    let screen = Arc::new(screen);
    let (ask, asked) = mpsc::unbounded_channel();
    // With the password, so never to the server's own port, which may be anybody's later.
    let through = api(&format!("http://{address}")).ok_or("its server can't be reached")?;
    let prepare = Arc::new(Prepare::new(through.clone(), record.into()));
    tokio::spawn(async move { prepare::clean_up(through, &run).await });
    let seen = Arc::new(AtomicBool::new(false));
    let basic = data_encoding::BASE64.encode(format!("opencode:{password}").as_bytes());
    let proxy = Proxy {
        server: server_at,
        prepare: prepare.clone(),
        screen: screen.clone(),
        seen: seen.clone(),
        authorization: format!("Basic {basic}").into(),
        events: Default::default(),
    };
    tokio::spawn(proxy.run(front));
    let url = format!("http://{address}");
    let host = Host {
        instance,
        url,
        password: password.clone(),
        folder: folder.clone(),
        screen: shown,
        asked: ask,
    };
    tokio::spawn(host.run(main));

    sys::end_on_panic(&SCREEN);
    let mut run = Run {
        opencode,
        plan,
        password: &password,
        here: &here,
        address,
        shows: screen,
        server: Some(server),
        at,
        prepare: prepare.clone(),
        restarted: Vec::new(),
        watch,
        signalled: false,
    };
    let code = run.screen(asked).await;
    prepare.take_back().await;
    if let Some(server) = run.server {
        server.stop().await;
    }
    let code = code.ok_or("its screen didn't start")?;
    // A screen that gave up before it reached us: words that only the plain one takes.
    if code != 0 && !run.signalled && !seen.load(Ordering::Relaxed) {
        return Err("its screen stopped before it reached the server");
    }
    Ok(ExitCode::from(code))
}

struct Run<'a> {
    opencode: &'a Path,
    plan: &'a Plan,
    password: &'a str,
    /// Where this was started from.
    here: &'a Path,
    /// The proxy.
    address: std::net::SocketAddr,
    /// The conversation that the proxy takes to be on the screen.
    shows: Arc<watch::Sender<Option<String>>>,
    server: Option<Server>,
    /// Tells the proxy where the server is.
    at: watch::Sender<Option<std::net::SocketAddr>>,
    prepare: Arc<Prepare>,
    /// When the server was started again.
    restarted: Vec<Instant>,
    /// Ends the screen if we are killed.
    watch: Option<&'a Watch>,
    /// We were told to end, which is no reason to start plain OpenCode.
    signalled: bool,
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
    async fn screen(&mut self, mut asked: mpsc::UnboundedReceiver<Down>) -> Option<u8> {
        let saved = Terminal::save();
        let mut stops = Stops::new()?;
        let mut words = self.plan.first.clone();
        let watch = self.watch;
        let running = |process| {
            SCREEN.store(process, Ordering::Relaxed);
            if let Some(watch) = watch {
                watch.screen(process);
            }
        };
        loop {
            let mut screen = Command::from(sys::command(self.opencode))
                .args(&words)
                .arg("--server")
                .arg(format!("http://{}", self.address))
                .env("OPENCODE_PASSWORD", self.password)
                .env_remove("OPENCODE_SERVER_PASSWORD")
                .spawn()
                .ok()?;
            let mut tree = Tree::of(&screen);
            let process = screen.id().unwrap_or_default();
            running(process);
            let session = loop {
                tokio::select! {
                    status = screen.wait() => {
                        running(0);
                        tree.leave();
                        let status = status.ok()?;
                        let code = status.code().and_then(|code| u8::try_from(code).ok());
                        return code.or_else(|| sys::killed_by(&status)).or(Some(1));
                    }
                    // The screen waits for a server at the same place and goes on.
                    () = ended(&mut self.server) => {
                        if !self.again().await {
                            sys::stop(&mut screen, process, &mut tree, LEAVE).await;
                            running(0);
                            saved.undo(UNDO);
                            eprintln!("OpenCode's server stopped and didn't start again. Type \
                                opencode to go on.");
                            return Some(1);
                        }
                    }
                    Some(down) = asked.recv() => match down {
                        Down::Show { session } => break session,
                        Down::Quit => {
                            sys::stop(&mut screen, process, &mut tree, LEAVE).await;
                            running(0);
                            saved.undo(UNDO);
                            return Some(0);
                        }
                        Down::Unknown => {}
                    },
                    how = stops.next() => {
                        self.signalled = true;
                        sys::stop(&mut screen, process, &mut tree, LEAVE).await;
                        running(0);
                        if how.restore {
                            saved.undo(UNDO);
                        }
                        return Some(how.code);
                    }
                }
            };
            sys::stop(&mut screen, process, &mut tree, LEAVE).await;
            running(0);
            saved.undo(UNDO);
            // So that going back from it to the one before counts as a change.
            self.shows.send_replace(Some(session.clone()));
            words = self.plan.again.clone();
            words.push("--session".into());
            words.push(session.into());
        }
    }

    /// Starts the server again after it ended by itself, a few times a minute at most. False when
    /// there is none to go on with.
    async fn again(&mut self) -> bool {
        // Nothing with the password goes to the old port, which is free for anybody now.
        let _ = self.at.send(None);
        self.server = None;
        self.restarted.retain(|at| at.elapsed() < Duration::from_secs(60));
        if self.restarted.len() >= 3 {
            return false;
        }
        self.restarted.push(Instant::now());
        let Some(server) = Server::start(self.opencode, self.password, self.here).await else {
            return false;
        };
        let api = Api::new(&server.url, self.password.to_owned(), String::new());
        if !matches!(api, Some(api) if api.guarded().await) {
            return false;
        }
        let _ = self.at.send(Some(server.address));
        self.prepare.restarted().await;
        self.server = Some(server);
        true
    }
}
