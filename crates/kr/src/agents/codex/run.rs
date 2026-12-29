// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! `kr codex`, in the terminal. It starts a private app server, stands between it and the Codex
//! screen until that screen ends, and runs plain Codex whenever it can't.
//!
//! Nothing of ours outlives the screen: the server lives on its standard input, which only this
//! process holds.

use super::args::{self, Plan};
use super::link;
use super::relay::{self, Setup, Told};
use super::sock::Listener;
use super::sys::{self, Stops, Terminal, Tree, Watch};
use crate::agents::which::real_program;
use crate::system;
use std::ffi::OsString;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{ExitCode, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::mpsc;
use tokio::time::timeout;

/// How long our part may take to start before plain Codex runs instead. An old computer just after
/// a restart is slow, and so is a first start that a virus scanner looks at. A Codex that runs
/// without us is one that a phone can't talk to.
const READY: Duration = Duration::from_secs(10);
/// After this long, the terminal says that something is going on.
const QUIET: Duration = Duration::from_secs(2);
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
        && sys::on_a_terminal()
        && crate::window::inside()
        && !crate::system::switched_off()
    {
        let sockets = Sockets::ours();
        // Before the runtime, which may start threads.
        let watch = sys::watch(UNDO.as_bytes(), &[&sockets.screen, &sockets.main]);
        if let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build() {
            match runtime.block_on(stand_in(&codex, plan, sockets, watch.as_ref())) {
                Ok(code) => return code,
                Err(why) => {
                    crate::hub::log::start();
                    tracing::warn!("codex runs without KalaReach: {why}");
                }
            }
            // On Windows a read of a pipe that a slow server still holds would be waited for, and
            // plain Codex with it.
            runtime.shutdown_background();
        }
    }
    sys::plain(&codex, &args)
}

/// Where the screen and the main process reach us. Removed however we leave.
struct Sockets {
    screen: PathBuf,
    main: PathBuf,
}

impl Sockets {
    fn ours() -> Self {
        let main = link::socket(sys::group());
        let screen = main.with_file_name(format!("{}.screen", std::process::id()));
        Self { screen, main }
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
    sys::private_folder(run).map_err(|_| no_socket)?;
    let screen = Listener::bind(&sockets.screen).map_err(|_| no_socket)?;
    let main = Listener::bind(&sockets.main).map_err(|_| no_socket)?;
    let (mut server, mut tree, server_in, server_out) = start_server(codex, &plan.server, &folder)
        .await
        .ok_or("its app server didn't answer in time")?;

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

    sys::end_on_panic(&SCREEN);
    let ours = Ours { server: &mut server, socket: &sockets.screen, told, watch };
    let ended = show(codex, &plan, &folder, current, ours).await;

    // One that ended before we asked it to has broken. On Windows its job still has what it ran.
    let broke = cfg!(windows) && server.try_wait().is_ok_and(|status| status.is_some());
    // Its input closes with the relay, and the server ends what it runs and then itself.
    relay.abort();
    let _ = relay.await;
    match timeout(LEAVE, server.wait()).await {
        Ok(_) if !broke => tree.leave(),
        _ => tree.end(),
    }
    match ended.ok_or("its screen didn't start")? {
        // An older Codex, or words or settings that only the plain one takes. Nothing was said.
        Ended::Failed => Err("its screen stopped before it opened a conversation"),
        Ended::Left(code) => Ok(ExitCode::from(code)),
    }
}

type Server = (Child, Tree, ChildStdin, Lines<BufReader<ChildStdout>>);

/// A server that is too slow is not killed: in the middle of its first start it may hold a lock
/// that the plain Codex after it would wait for. Its input closes, and it ends by itself.
async fn start_server(codex: &Path, settings: &[OsString], folder: &Path) -> Option<Server> {
    let mut command = Command::from(sys::command(codex));
    command
        .arg("app-server")
        .args(settings)
        .current_dir(folder)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    sys::apart(&mut command);
    let mut server = command.spawn().ok()?;
    let mut tree = Tree::of(&server);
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
    let ready = async {
        tokio::select! {
            ready = answered => ready,
            // A wrapper that has ended may have left its pipes to another process.
            _ = server.wait() => None,
        }
    };
    if saying("Starting Codex ...", timeout(READY, ready)).await.ok().flatten().is_none() {
        tree.leave();
        return None;
    }
    Some((server, tree, input, output))
}

/// Shows `words` in the terminal if `work` takes a while, and takes them away again.
async fn saying<T>(words: &str, work: impl Future<Output = T>) -> T {
    let mut work = std::pin::pin!(work);
    if let Ok(done) = timeout(QUIET, &mut work).await {
        return done;
    }
    let show = |text: &str| {
        let mut terminal = std::io::stdout();
        let _ = terminal.write_all(text.as_bytes()).and_then(|()| terminal.flush());
    };
    show(words);
    let done = work.await;
    // Spaces, which every terminal understands.
    show(&format!("\r{:width$}\r", "", width = words.len()));
    done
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

/// The screen's own last words name our socket, which is gone by now.
fn go_on_later(conversation: Option<&str>) {
    if let Some(id) = conversation {
        eprintln!("To go on with this conversation later, run: codex resume {id}");
    }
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
    let saved = Terminal::save();
    let mut stops = Stops::new()?;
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
        let mut command = Command::from(sys::command(codex));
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
        let mut tree = Tree::of(&screen);
        let running = |process| {
            SCREEN.store(process, Ordering::Relaxed);
            if let Some(watch) = watch {
                watch.screen(process);
            }
        };
        // The process that draws. `codex` may be a script that runs it as a child.
        let started = screen.id().unwrap_or_default();
        let mut drawing = started;
        running(drawing);
        let mut opened = false;
        let again = loop {
            tokio::select! {
                status = screen.wait() => {
                    running(0);
                    // On Windows a screen whose script was ended alone would stay on the console,
                    // beside the shell.
                    if cfg!(windows) && drawing != started && system::alive(drawing) {
                        tree.end();
                    } else {
                        tree.leave();
                    }
                    let status = status.ok()?;
                    if let Some(code) = sys::killed_by(&status) {
                        // So it didn't put the terminal back itself.
                        saved.undo(UNDO);
                        return Some(Ended::Left(code));
                    }
                    let code = status.code().and_then(|code| u8::try_from(code).ok()).unwrap_or(1);
                    if code != 0 {
                        saved.undo(UNDO);
                        if !opened && let Some(thread) = back.take() {
                            words = resume(&thread);
                            here = !plan.folder && current;
                            break None;
                        }
                        return Some(if begun { Ended::Left(code) } else { Ended::Failed });
                    }
                    go_on_later(conversation.as_deref());
                    return Some(Ended::Left(0));
                }
                Some(said) = told.recv() => match said {
                    Told::Restart(other) => break Some(other),
                    Told::Quit => {
                        sys::stop(&mut screen, drawing, &mut tree, LEAVE).await;
                        running(0);
                        saved.undo(UNDO);
                        go_on_later(conversation.as_deref());
                        return Some(Ended::Left(0));
                    }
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
                    sys::stop(&mut screen, drawing, &mut tree, LEAVE).await;
                    running(0);
                    saved.undo(UNDO);
                    let how = status.map_or_else(|why| why.to_string(), |status| status.to_string());
                    let id = conversation.unwrap_or_default();
                    eprintln!("codex: its app server stopped ({how}). Go on with: codex resume {id}");
                    return Some(Ended::Left(1));
                }
                how = stops.next() => {
                    sys::stop(&mut screen, drawing, &mut tree, LEAVE).await;
                    running(0);
                    if how.restore {
                        saved.undo(UNDO);
                    }
                    return Some(Ended::Left(how.code));
                }
            }
        };
        // Nothing when the screen has already gone and the words for the next one are set.
        let Some(other) = again else { continue };
        sys::stop(&mut screen, drawing, &mut tree, LEAVE).await;
        running(0);
        saved.undo(UNDO);
        back = conversation.clone();
        here = !plan.folder && (current || other.is_none());
        words = match other {
            None => plan.options.clone(),
            Some(thread) => resume(&thread),
        };
    }
}
