// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! `kr codex`, in the terminal. It starts a private app server, stands between it and the Codex
//! screen until that screen ends, and runs plain Codex whenever it can't.
//!
//! Nothing of ours outlives the screen: the server lives on its standard input, which only this
//! process holds.

use super::args::{self, Plan};
use super::link;
use super::relay::{self, Setup, Told};
use super::watch::Watch;
use crate::agents::which::real_program;
use std::ffi::{CString, OsString};
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{ExitCode, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::net::UnixListener;
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc;
use tokio::time::{sleep, timeout};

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
        let sockets = Sockets::ours();
        // Before the runtime, which may start threads.
        let watch = Watch::start(UNDO.as_bytes(), sockets.names());
        if let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build() {
            match runtime.block_on(stand_in(&codex, plan, sockets, watch.as_ref())) {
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

/// Where the screen and the main process reach us. Removed however we leave.
struct Sockets {
    screen: PathBuf,
    main: PathBuf,
}

impl Sockets {
    fn ours() -> Self {
        // SAFETY: takes nothing and can't fail.
        let group = unsafe { libc::getpgrp() } as u32;
        let main = link::socket(group);
        let screen = main.with_file_name(format!("{}.screen", std::process::id()));
        Self { screen, main }
    }

    /// For the copy of us that removes them if we are killed.
    fn names(&self) -> Vec<CString> {
        let names = [&self.screen, &self.main];
        names.iter().filter_map(|name| CString::new(name.as_os_str().as_bytes()).ok()).collect()
    }
}

impl Drop for Sockets {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.screen);
        let _ = std::fs::remove_file(&self.main);
    }
}

/// The reason, when plain Codex has to run after all.
async fn stand_in(
    codex: &Path,
    plan: Plan,
    sockets: Sockets,
    watch: Option<&Watch>,
) -> Result<ExitCode, &'static str> {
    let folder = std::env::current_dir().map_err(|_| "its folder is gone")?;
    // With this setting Codex takes the folder that it is started in, and on a server that is
    // given to it, it wants to be told which.
    let current =
        plan.resume_cwd.clone().or_else(configured_resume_cwd).as_deref() == Some("current");
    let no_socket = "a socket can't be made";
    let run = sockets.main.parent().ok_or(no_socket)?;
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(run).map_err(|_| no_socket)?;
    let screen = bind(&sockets.screen).ok_or(no_socket)?;
    let main = bind(&sockets.main).ok_or(no_socket)?;
    let (mut server, server_in, server_out) = start_server(codex, &plan.server, &folder)
        .await
        .ok_or("its app server didn't answer in two seconds")?;

    let (tell, told) = mpsc::unbounded_channel();
    let relay = tokio::spawn(relay::run(Setup {
        server_in,
        server_out,
        screen,
        main,
        folder: folder.clone(),
        keep_saved_folder: !plan.folder && !current,
        tell,
    }));

    let broke = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        end(SCREEN.load(Ordering::Relaxed), libc::SIGTERM);
        broke(info);
    }));
    let ours = Ours { server: &mut server, socket: &sockets.screen, told, watch };
    let ended = show(codex, &plan, &folder, current, ours).await;

    // Its input closes with the relay, and the server ends what it runs and then itself.
    relay.abort();
    let _ = relay.await;
    if timeout(LEAVE, server.wait()).await.is_err()
        && let Some(group) = server.id()
    {
        // SAFETY: the server leads a process group of its own.
        unsafe { libc::killpg(group as libc::pid_t, libc::SIGKILL) };
    }
    match ended.ok_or("its screen didn't start")? {
        // An older Codex, or words or settings that only the plain one takes. Nothing was said.
        Ended::Failed => Err("its screen stopped before it opened a conversation"),
        Ended::Left(code) => Ok(ExitCode::from(code)),
    }
}

fn bind(socket: &Path) -> Option<UnixListener> {
    let _ = std::fs::remove_file(socket);
    let listener = UnixListener::bind(socket).ok()?;
    std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o600)).ok()?;
    Some(listener)
}

/// Pushary's hooks would ask the person next to us. Without a key they do nothing.
fn quiet(mut command: Command) -> Command {
    command.env_remove("PUSHARY_API_KEY");
    command.env("PUSHARY_CONFIG_FILE", crate::paths::root().join("no-pushary"));
    command
}

type Server = (Child, ChildStdin, Lines<BufReader<ChildStdout>>);

/// A server that is too slow is not killed: in the middle of its first start it may hold a lock
/// that the plain Codex after it would wait for. Its input closes, and it ends by itself.
async fn start_server(codex: &Path, settings: &[OsString], folder: &Path) -> Option<Server> {
    let mut server = quiet(Command::new(codex))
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

/// `tui.resume_cwd` of the person's configuration.
fn configured_resume_cwd() -> Option<String> {
    let home = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| Some(std::env::home_dir()?.join(".codex")))?;
    let text = std::fs::read_to_string(home.join("config.toml")).ok()?;
    let config: toml::Table = toml::from_str(&text).ok()?;
    config.get("tui")?.get("resume_cwd")?.as_str().map(str::to_owned)
}

/// What the screen runs against.
struct Ours<'a> {
    server: &'a mut Child,
    socket: &'a Path,
    told: mpsc::UnboundedReceiver<Told>,
    watch: Option<&'a Watch>,
}

/// How the screen ended.
enum Ended {
    /// The person left it, their terminal or system ended it, or it broke in the middle.
    Left(u8),
    /// It stopped with an error before it had opened a conversation.
    Failed,
}

/// Runs the Codex screen until the person leaves it. Gives nothing if it couldn't be started at
/// all.
async fn show(
    codex: &Path,
    plan: &Plan,
    folder: &Path,
    current: bool,
    ours: Ours<'_>,
) -> Option<Ended> {
    let Ours { server, socket, mut told, watch } = ours;
    let mut remote = OsString::from("unix://");
    remote.push(socket);
    let saved = terminal_settings();
    let mut hangup = signal(SignalKind::hangup()).ok()?;
    let mut terminate = signal(SignalKind::terminate()).ok()?;
    // Ctrl+C and Ctrl+\ are the screen's business while it runs.
    let mut interrupt = signal(SignalKind::interrupt()).ok()?;
    let mut quit = signal(SignalKind::quit()).ok()?;
    let resume = |thread: &str| {
        let mut words = plan.kept.clone();
        words.extend(["resume".into(), thread.into()]);
        words
    };
    let mut words = plan.screen.clone();
    // Without `-C` the screen skips the question whether to trust the folder. An old conversation
    // keeps the folder that it was saved with, so none is given where it may be another.
    let mut here = !plan.folder && (current || !plan.elsewhere);
    // What `codex resume` can go on with.
    let mut conversation: Option<String> = None;
    // A conversation has opened at some time, so the person's words may have been said.
    let mut begun = false;
    // Where to go back to if a screen that we started again doesn't get anywhere.
    let mut back: Option<String> = None;
    loop {
        let mut command = quiet(Command::new(codex));
        command.arg("--remote").arg(&remote);
        if here {
            command.arg("-C").arg(folder);
        }
        let mut screen = match command.args(&words).spawn() {
            Ok(screen) => screen,
            Err(why) if begun => {
                eprintln!("codex: it couldn't be started again ({why})");
                return Some(Ended::Left(1));
            }
            Err(_) => return None,
        };
        let running = |process| {
            SCREEN.store(process, Ordering::Relaxed);
            if let Some(watch) = watch {
                watch.screen(process);
            }
        };
        // The process that draws. `codex` may be a script that runs it as a child.
        let mut drawing = screen.id().unwrap_or_default();
        running(drawing);
        let mut opened = false;
        let again = loop {
            tokio::select! {
                status = screen.wait() => {
                    running(0);
                    let status = status.ok()?;
                    let Some(code) = status.code() else {
                        // Killed, so it didn't put the terminal back itself.
                        undo(saved.as_ref());
                        return Some(Ended::Left((128 + status.signal()?) as u8));
                    };
                    if code != 0 {
                        undo(saved.as_ref());
                        if !opened && let Some(thread) = back.take() {
                            words = resume(&thread);
                            here = !plan.folder && current;
                            break None;
                        }
                        return Some(if begun { Ended::Left(code as u8) } else { Ended::Failed });
                    }
                    if let Some(id) = &conversation {
                        // The screen's own last words name our socket, which is gone now.
                        eprintln!("To go on with this conversation later, run: codex resume {id}");
                    }
                    return Some(Ended::Left(0));
                }
                Some(said) = told.recv() => match said {
                    Told::Restart(other) => break Some(other),
                    Told::Screen(process) => {
                        drawing = process;
                        running(process);
                    }
                    Told::Conversation(id) => {
                        (opened, begun) = (true, true);
                        conversation = id;
                    }
                },
                status = server.wait() => {
                    // A screen without its server only tries to reach it again and again.
                    stop(&mut screen, drawing).await;
                    running(0);
                    undo(saved.as_ref());
                    let how = status.map_or_else(|why| why.to_string(), |status| status.to_string());
                    let id = conversation.unwrap_or_default();
                    eprintln!("codex: its app server stopped ({how}). Go on with: codex resume {id}");
                    return Some(Ended::Left(1));
                }
                _ = hangup.recv() => {
                    stop(&mut screen, drawing).await;
                    running(0);
                    return Some(Ended::Left(128 + libc::SIGHUP as u8));
                }
                _ = terminate.recv() => {
                    stop(&mut screen, drawing).await;
                    running(0);
                    undo(saved.as_ref());
                    return Some(Ended::Left(128 + libc::SIGTERM as u8));
                }
                _ = interrupt.recv() => {}
                _ = quit.recv() => {}
            }
        };
        // Nothing when the screen has already gone and the words for the next one are set.
        let Some(other) = again else { continue };
        stop(&mut screen, drawing).await;
        running(0);
        undo(saved.as_ref());
        back = conversation.clone();
        here = !plan.folder && (current || other.is_none());
        words = match other {
            None => plan.options.clone(),
            Some(thread) => resume(&thread),
        };
    }
}

fn end(process: u32, with: libc::c_int) -> bool {
    // SAFETY: takes no pointer.
    process > 0 && unsafe { libc::kill(process as libc::pid_t, with) } == 0
}

/// Ends the screen. `codex` may be a script, so both it and the process that draws are asked.
async fn stop(screen: &mut Child, drawing: u32) {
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
    if timeout(LEAVE, gone).await.is_err() {
        if drawing != started {
            end(drawing, libc::SIGKILL);
        }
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
