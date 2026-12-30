// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! `kr opencode`, in the terminal. It starts a private server, runs the OpenCode screen on it
//! through our proxy until that screen ends, and runs plain OpenCode whenever it can't.

use super::api::Api;
use super::args::{self, Plan};
use super::host::{Host, Stage};
use super::link::{self, Down};
use super::prepare::{self, Prepare};
use super::proxy::{self, Proxy};
use super::server::Server;
use super::version;
use crate::agents::codex::sock::Listener;
use crate::agents::codex::sys::{self, Stops, Terminal, Tree, Watch};
use crate::agents::which::real_program;
use crate::term::SCREEN_UNDO;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tokio::net::TcpListener;
use tokio::process::Command;
use tokio::sync::{mpsc, watch};
use tokio::time::{sleep, timeout};

/// How long the screen may take to end when asked.
const LEAVE: Duration = Duration::from_secs(2);
/// A start that takes longer than this is said to take its time.
const SLOW: Duration = Duration::from_secs(2);
/// A server that answers nothing at all for this long has stopped for good. A busy one still
/// answers a small question within a second.
const SILENT: Duration = Duration::from_secs(10);
/// However it answers, its first work doesn't take longer than this.
const LONGEST: Duration = Duration::from_secs(90);

/// The screen's process, so that it doesn't stay behind if this one breaks.
static SCREEN: AtomicU32 = AtomicU32::new(0);

pub fn launch(args: Vec<OsString>) -> ExitCode {
    let Some(opencode) = real_program("opencode") else {
        eprintln!("opencode: command not found");
        return ExitCode::from(127);
    };
    // First, while nothing else runs in this process.
    let blind = spare_the_watcher();
    if let Some(plan) = args::plan(&args)
        && sys::on_a_terminal()
        && crate::window::inside()
        && !crate::system::switched_off()
    {
        let socket = link::socket(sys::group());
        // Before the runtime, which may start threads.
        let watch = sys::watch(SCREEN_UNDO.as_bytes(), &[&socket]);
        crate::hub::log::start();
        if blind {
            tracing::warn!("no inotify instance is left, so OpenCode watches no files");
        }
        if let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build() {
            let ran = runtime.block_on(stand_in(&opencode, &plan, socket, watch.as_ref()));
            // On Windows a read of a pipe that a slow server still holds would be waited for.
            runtime.shutdown_background();
            match ran {
                Ok(code) => return code,
                Err(why) => tracing::warn!("opencode runs without KalaReach: {why}"),
            }
        }
    }
    sys::plain(&opencode, &args)
}

/// On Linux, OpenCode's file watcher waits for ever, and its server with it, when the person has
/// no inotify instance left. Then it is told to watch nothing, so that it starts. True if so.
fn spare_the_watcher() -> bool {
    #[cfg(target_os = "linux")]
    {
        // Two: one for the watcher library and one for its runtime.
        // SAFETY: plain calls, and the descriptors are closed again at once.
        let tried = [(); 2].map(|()| unsafe { libc::inotify_init1(libc::IN_CLOEXEC) });
        let room = tried.iter().all(|&instance| instance >= 0);
        for instance in tried.into_iter().filter(|&instance| instance >= 0) {
            // SAFETY: it was just made here.
            unsafe { libc::close(instance) };
        }
        if !room {
            // Both names, as OpenCode goes by the first of them that is set.
            for name in ["OPENCODE_FILEWATCHER_DISABLE", "OPENCODE_DISABLE_FILEWATCHER"] {
                // SAFETY: no other thread runs yet.
                unsafe { std::env::set_var(name, "1") };
            }
        }
        !room
    }
    #[cfg(not(target_os = "linux"))]
    false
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

    let front = TcpListener::bind("127.0.0.1:0").await.map_err(|_| "it can't listen")?;
    let address = front.local_addr().map_err(|_| "it can't listen")?;
    // Nothing goes to the server until it has proved to be one that answers.
    let (at, server_at) = watch::channel(None);
    let (screen, shown) = watch::channel(None);
    let screen = Arc::new(screen);
    let (ask, mut asked) = mpsc::unbounded_channel();
    let (stage, staged) = watch::channel(Stage::Quick);
    let (told, mut heard) = mpsc::channel(1);
    let url = format!("http://{address}");
    let other = Arc::new(OnceLock::new());
    let host = Host {
        other: other.clone(),
        instance,
        url: url.clone(),
        password: password.clone(),
        folder: folder.clone(),
        screen: shown,
        asked: ask,
        stage: staged,
        told,
    };
    tokio::spawn(host.run(main));
    // With the password, so never to the server's own port, which may be anybody's later.
    let through = Api::new(&url, password.clone(), folder.clone()).ok_or("it can't listen")?;
    let prepare = Arc::new(Prepare::new(through.clone(), record.into()));
    let seen = Arc::new(AtomicBool::new(false));
    let ours = proxy::keys(&password);
    let basic = data_encoding::BASE64.encode(format!("opencode:{password}").as_bytes());
    let proxy = Proxy {
        server: server_at,
        ours,
        prepare: prepare.clone(),
        screen: screen.clone(),
        seen: seen.clone(),
        authorization: format!("Basic {basic}").into(),
        events: Default::default(),
    };
    tokio::spawn(proxy.run(front));

    // The person can leave while it starts, at the desk or from a phone.
    let mut stops = Stops::new().ok_or("it can't hear signals")?;
    let interrupted = tokio::signal::ctrl_c();
    let server = awake(opencode, &here, &folder);
    tokio::pin!(interrupted, server);
    let server = loop {
        tokio::select! {
            // Leaving counts, also when the server came up just then.
            biased;
            how = stops.next() => return Ok(ExitCode::from(how.code)),
            _ = &mut interrupted => return Ok(ExitCode::from(130)),
            Some(down) = asked.recv() => {
                if matches!(down, Down::Quit) {
                    return Ok(ExitCode::SUCCESS);
                }
            }
            server = &mut server => break server,
            () = sleep(SLOW), if *stage.borrow() == Stage::Quick => {
                eprintln!("OpenCode is starting. Press Ctrl+C to stop.");
                stage.send_replace(Stage::Slow);
            }
        }
    };
    let server = match server {
        Ok(server) => server,
        Err(why) => {
            if let Some(words) = version::other(opencode).await {
                let _ = other.set(words);
            }
            // The phone hears what runs here instead before our end of the link is gone.
            stage.send_replace(Stage::Plain);
            let _ = timeout(Duration::from_secs(2), heard.recv()).await;
            // Stop from a phone while we looked counts too.
            while let Ok(down) = asked.try_recv() {
                if matches!(down, Down::Quit) {
                    return Ok(ExitCode::SUCCESS);
                }
            }
            return Err(why);
        }
    };
    stage.send_replace(Stage::Up);
    at.send_replace(Some((server.address, proxy::keys(&server.password))));
    tokio::spawn(async move { prepare::clean_up(through, &run).await });

    sys::end_on_panic(&SCREEN);
    let mut run = Run {
        opencode,
        plan,
        password: &password,
        here: &here,
        folder: &folder,
        address,
        shows: screen,
        server: Some(server),
        at,
        prepare: prepare.clone(),
        restarted: Vec::new(),
        watch,
        signalled: false,
    };
    let code = run.screen(asked, stops).await;
    // A second Ctrl+C can end the screen while it leaves (130). A computer that goes down sends other
    // signals. This goes out while the server is ended.
    if matches!(code, Some(0 | 130)) && !run.signalled {
        stage.send_replace(Stage::Left);
    }
    prepare.take_back().await;
    if let Some(server) = run.server {
        server.stop().await;
    }
    // Once a screen has reached us, the first words may have been said, and nothing says them again.
    let reached = seen.load(Ordering::Relaxed);
    let code = match code {
        Some(code) => code,
        None if reached => {
            eprintln!("OpenCode's screen didn't start. Type opencode to go on.");
            1
        }
        None => return Err("its screen didn't start"),
    };
    // A screen that gave up before it reached us: words that only the plain one takes.
    if code != 0 && !run.signalled && !reached {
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
    /// Where OpenCode works.
    folder: &'a str,
    /// The proxy.
    address: std::net::SocketAddr,
    /// The conversation that the proxy takes to be on the screen.
    shows: Arc<watch::Sender<Option<String>>>,
    server: Option<Server>,
    /// Tells the proxy where the server is.
    at: watch::Sender<Option<proxy::At>>,
    prepare: Arc<Prepare>,
    /// When the server was started again.
    restarted: Vec<Instant>,
    /// Ends the screen if we are killed.
    watch: Option<&'a Watch>,
    /// We were told to end, which is no reason to start plain OpenCode.
    signalled: bool,
}

/// A server of ours that has done its first work. OpenCode's may stop for good while it does it
/// and answer nothing from then on: such a one is ended and another started, twice at most.
async fn awake(opencode: &Path, here: &Path, folder: &str) -> Result<Server, &'static str> {
    for _ in 0..3 {
        let password = secret().ok_or("there is no randomness")?;
        let server = Server::start(opencode, &password, here).await;
        // Every return from here on drops it, which ends all of it.
        let mut server = server.ok_or("its server didn't start")?;
        let api = Api::new(&server.url, password, folder.to_owned());
        let api = api.ok_or("its server can't be reached")?;
        if !api.guarded().await {
            return Err("its server doesn't turn away a request without the password");
        }
        let info = api.get("/api/info").await.map_err(|_| "its server can't be reached")?;
        if !info["version"].as_str().is_some_and(|version| version.starts_with("2.")) {
            return Err("this version of OpenCode isn't one that we know");
        }
        let began = Instant::now();
        // One that exits is not waited for: its port may soon be another program's.
        let woke = tokio::select! {
            woke = wakes(&api) => woke,
            () = server.ended() => false,
        };
        if woke {
            tracing::info!("OpenCode's server was ready after {:.1?}", began.elapsed());
            return Ok(server);
        }
        tracing::warn!("OpenCode's server stopped answering as it started");
        server.end();
        server.ended().await;
    }
    Err("its server stops answering as it starts")
}

/// Asks for the folder's models, which is what a server does its first work for. A slow one still
/// answers other questions meanwhile, one that has stopped answers none.
async fn wakes(api: &Api) -> bool {
    let began = Instant::now();
    let models = async {
        // Asked again if the connection broke: what counts is whether it still answers at all.
        while !api.answers("/api/model", true, LONGEST.saturating_sub(began.elapsed())).await {
            sleep(Duration::from_secs(1)).await;
        }
    };
    let silent = async {
        let mut heard = Instant::now();
        while heard.elapsed() < SILENT && began.elapsed() < LONGEST {
            sleep(Duration::from_secs(1)).await;
            let left = SILENT.saturating_sub(heard.elapsed());
            if api.answers("/api/info", false, left).await {
                heard = Instant::now();
            }
        }
        // One that still answers other questions after all that time is slow, not stopped.
        heard.elapsed() < SILENT
    };
    tokio::select! {
        () = models => true,
        slow = silent => slow,
    }
}

/// A server that is on its way.
type Coming<'a> = Option<Pin<Box<dyn Future<Output = Result<Server, &'static str>> + 'a>>>;

async fn arrived(coming: &mut Coming<'_>) -> Result<Server, &'static str> {
    match coming {
        Some(coming) => coming.await,
        None => std::future::pending().await,
    }
}

async fn ended(server: &mut Option<Server>) {
    match server {
        Some(server) => server.ended().await,
        None => std::future::pending().await,
    }
}

impl<'a> Run<'a> {
    /// Runs the OpenCode screen until the person leaves it. Gives its exit code, or nothing if it
    /// couldn't be started at all.
    async fn screen(
        &mut self,
        mut asked: mpsc::UnboundedReceiver<Down>,
        mut stops: Stops,
    ) -> Option<u8> {
        let saved = Terminal::save();
        let mut coming: Coming<'a> = None;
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
                        // On Windows the person who pressed Ctrl+C before the screen took the keys
                        // left, which is no reason to start plain OpenCode.
                        if cfg!(windows) && let Some(code) = sys::killed_by(&status) {
                            self.signalled = true;
                            saved.undo(SCREEN_UNDO);
                            return Some(code);
                        }
                        let code = status.code().and_then(|code| u8::try_from(code).ok());
                        return code.or_else(|| sys::killed_by(&status)).or(Some(1));
                    }
                    // The screen waits for a server at the same place and goes on.
                    () = ended(&mut self.server) => coming = self.again(),
                    server = arrived(&mut coming) => {
                        coming = None;
                        let Ok(server) = server else {
                            sys::stop(&mut screen, process, &mut tree, LEAVE).await;
                            running(0);
                            saved.undo(SCREEN_UNDO);
                            eprintln!("OpenCode's server stopped and didn't start again. \
                                Type opencode to go on.");
                            return Some(1);
                        };
                        let keys = proxy::keys(&server.password);
                        let _ = self.at.send(Some((server.address, keys)));
                        self.prepare.restarted().await;
                        self.server = Some(server);
                    }
                    Some(down) = asked.recv() => match down {
                        Down::Show { session } => break session,
                        Down::Quit => {
                            sys::stop(&mut screen, process, &mut tree, LEAVE).await;
                            running(0);
                            saved.undo(SCREEN_UNDO);
                            return Some(0);
                        }
                        Down::Unknown => {}
                    },
                    how = stops.next() => {
                        self.signalled = true;
                        sys::stop(&mut screen, process, &mut tree, LEAVE).await;
                        running(0);
                        if how.restore {
                            saved.undo(SCREEN_UNDO);
                        }
                        return Some(how.code);
                    }
                }
            };
            sys::stop(&mut screen, process, &mut tree, LEAVE).await;
            running(0);
            saved.undo(SCREEN_UNDO);
            // So that going back from it to the one before counts as a change.
            self.shows.send_replace(Some(session.clone()));
            words = self.plan.again.clone();
            words.push("--session".into());
            words.push(session.into());
        }
    }

    /// Starts the server again after it ended by itself, a few times a minute at most. The person
    /// is heard while it comes.
    fn again(&mut self) -> Coming<'a> {
        // Nothing with the password goes to the old port, which is free for anybody now.
        let _ = self.at.send(None);
        self.server = None;
        self.restarted.retain(|at| at.elapsed() < Duration::from_secs(60));
        let often = self.restarted.len() >= 3;
        self.restarted.push(Instant::now());
        let (opencode, here, folder) = (self.opencode, self.here, self.folder);
        Some(Box::pin(async move {
            if often {
                return Err("its server keeps stopping");
            }
            awake(opencode, here, folder).await
        }))
    }
}
