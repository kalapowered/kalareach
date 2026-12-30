// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! `kr codex`, in the terminal. It starts a private app server, stands between it and the Codex
//! screen until that screen ends, and runs plain Codex whenever it can't.
//!
//! Nothing of ours outlives the screen: the server lives on its standard input, which only this
//! process holds.

use super::args::{self, Plan};
use super::link;
use super::relay::{self, Setup, Told};
use crate::stand_in::{self, Apart, Ended, Piped, Place, Said, Screen, Stops, Wraps};
use std::ffi::OsString;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::process::ChildStdin;
use tokio::sync::mpsc;
use tokio::time::timeout;

const CODEX: Wraps = Wraps { name: link::NAME, npm: r"node_modules\@openai\codex\bin\codex.js" };

/// How long our part may take to start before plain Codex runs instead. An old computer just after
/// a restart is slow, and so is a first start that a virus scanner looks at. A Codex that runs
/// without us is one that a phone can't talk to.
const READY: Duration = Duration::from_secs(10);
/// After this long, the terminal says that something is going on.
const QUIET: Duration = Duration::from_secs(2);

pub fn launch(args: Vec<OsString>) -> ExitCode {
    stand_in::launch(&CODEX, &args, args::plan, stand_in)
}

/// The reason, when plain Codex has to run after all.
async fn stand_in(place: Place, plan: Plan) -> Result<ExitCode, &'static str> {
    let folder = std::env::current_dir().map_err(|_| "its folder is gone")?;
    // With this setting Codex takes the folder that it is started in, and on a server that is
    // given to it, it wants to be told which.
    let current =
        plan.resume_cwd.clone().or_else(configured_resume_cwd).as_deref() == Some("current");
    let no_socket = "a socket can't be made";
    let screen = place.listen(&place.beside).ok_or(no_socket)?;
    let main = place.listen(&place.main).ok_or(no_socket)?;
    let (mut server, server_in, server_out) = start_server(&place, &plan.server, &folder)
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

    let shown = show(&place, &plan, &folder, current, &mut server, told).await;

    // One that ended before we asked it to has broken. On Windows its job still has what it ran.
    let broke = server.has_ended();
    // Its input closes with the relay, and the server ends what it runs and then itself.
    relay.abort();
    let _ = relay.await;
    match broke {
        true => drop(server),
        false => server.stop().await,
    }
    match shown.ok_or("its screen didn't start")? {
        // An older Codex, or words or settings that only the plain one takes. Nothing was said.
        Shown::Failed => Err("its screen stopped before it opened a conversation"),
        Shown::Left(code) => Ok(ExitCode::from(code)),
    }
}

/// A server that is too slow is not killed: in the middle of its first start it may hold a lock
/// that the plain Codex after it would wait for. Its input closes, and it ends by itself.
async fn start_server(
    place: &Place,
    settings: &[OsString],
    folder: &Path,
) -> Option<(Piped, ChildStdin, Said)> {
    let mut command = place.command();
    command.arg("app-server").args(settings).current_dir(folder);
    let (mut server, mut output) = Piped::start(command, Apart::Group)?;
    let mut input = server.input()?;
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
            _ = server.ended() => None,
        }
    };
    if saying("Starting Codex ...", timeout(READY, ready)).await.ok().flatten().is_none() {
        server.let_go();
        return None;
    }
    Some((server, input, output))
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

/// How the screen ended.
enum Shown {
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
    place: &Place,
    plan: &Plan,
    folder: &Path,
    current: bool,
    server: &mut Piped,
    mut told: mpsc::UnboundedReceiver<Told>,
) -> Option<Shown> {
    let mut remote = OsString::from("unix://");
    remote.push(&place.beside);
    let mut screen = Screen::new(place);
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
        let mut command = place.command();
        command.arg("--remote").arg(&remote);
        if here {
            command.arg("-C").arg(folder);
        }
        command.args(&words);
        match screen.start(command) {
            Ok(()) => {}
            Err(why) if begun => {
                eprintln!("codex: it couldn't be started again ({why})");
                return Some(Shown::Left(1));
            }
            Err(_) => return None,
        }
        let mut opened = false;
        let again = loop {
            tokio::select! {
                ended = screen.ended() => match ended? {
                    Ended::Left(0) => {
                        go_on_later(conversation.as_deref());
                        return Some(Shown::Left(0));
                    }
                    Ended::Killed(code) => {
                        screen.undo();
                        return Some(Shown::Left(code));
                    }
                    Ended::Left(code) => {
                        screen.undo();
                        if !opened && let Some(thread) = back.take() {
                            words = resume(&thread);
                            here = !plan.folder && current;
                            break None;
                        }
                        return Some(if begun { Shown::Left(code) } else { Shown::Failed });
                    }
                },
                Some(said) = told.recv() => match said {
                    Told::Restart(other) => break Some(other),
                    Told::Quit => {
                        screen.stop().await;
                        go_on_later(conversation.as_deref());
                        return Some(Shown::Left(0));
                    }
                    Told::Screen(process) => screen.drawn_by(process),
                    Told::Conversation(id) => {
                        (opened, begun) = (true, true);
                        conversation = id;
                    }
                },
                _ = server.ended() => {
                    // A screen without its server only tries to reach it again and again.
                    screen.stop().await;
                    let id = conversation.unwrap_or_default();
                    eprintln!("codex: stopped unexpectedly. Go on with: codex resume {id}");
                    return Some(Shown::Left(1));
                }
                how = stops.next(true) => {
                    screen.leave(&how).await;
                    return Some(Shown::Left(how.code));
                }
            }
        };
        // Nothing when the screen has already gone and the words for the next one are set.
        let Some(other) = again else { continue };
        screen.stop().await;
        back = conversation.clone();
        here = !plan.folder && (current || other.is_none());
        words = match other {
            None => plan.options.clone(),
            Some(thread) => resume(&thread),
        };
    }
}
