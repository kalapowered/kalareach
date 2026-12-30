// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Does what a plugin asks for in the place of its program, and tells it what happens. The plugin
//! decides, and everything that can hurt a terminal is done here: if the plugin fails, the person
//! still gets their program, or a terminal that is right again.

use super::json::{self, shortened};
use super::kept::Kept;
use super::links::{self, Came, Main, Out, Shown, Task};
use super::{Apart, Ended, Head, LEAVE, Piped, Place, Proxy, Screen, Stops, Target};
use kr_plugin_api::Error;
use kr_plugin_api::stand_in::{Act, Frames, Happened, Side};
use std::collections::BTreeMap;
use std::io::Write as _;
use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep, sleep_until, timeout};

/// How long the plugin may take to say that it works on it. The person waits for their program.
const GO: Duration = Duration::from_secs(10);
/// How long it may take to leave when we are asked to go.
const LAST: Duration = Duration::from_secs(3);
/// A side that has ended may have said something just before. That is here within this time, unless
/// something that it started holds its end open.
const REST: Duration = Duration::from_millis(200);
/// A message that is longer comes shortened.
const WHOLE: usize = 256 << 10;

/// So many messages wait here for the plugin at most. Then whoever sends them waits.
const WAIT: usize = 64;
/// How soon we look again whether it can be told more.
const AGAIN: Duration = Duration::from_millis(2);

/// The answer to one act. The words are for the log.
pub type Answer = Box<dyn FnOnce(Result<(), (Error, String)>) + Send>;

/// What comes from the plugin.
pub enum Asks {
    /// With the number of the request.
    Act(u64, Act, Vec<u8>, Answer),
    /// It failed, for this reason, and is not coming back.
    Failed(String),
}

/// Tells the plugin something, with the bytes that belong to it.
pub type Tell = dyn Fn(Happened, &[u8]);

/// The plugin, whatever runs it.
pub struct Module {
    pub tell: Box<Tell>,
    /// It can be told more. If not, the server and the screen wait.
    pub keeps_up: Box<dyn Fn() -> bool>,
    pub asks: mpsc::UnboundedReceiver<Asks>,
}

/// How it ends.
enum Over {
    /// With this exit code.
    Left(u8),
    /// The program runs plainly instead, for this reason.
    Plain(String),
}

/// The server that runs now.
struct Server {
    /// The request that started it.
    number: u64,
    process: Piped,
    frames: Frames,
    input: Option<Out>,
    /// Reads what it prints.
    reads: Option<Task>,
}

struct Drive<'a> {
    place: &'a Place,
    module: Module,
    folder: &'a Path,
    screen: Screen<'a>,
    /// The connection of the screen that runs.
    shown: Option<Shown>,
    /// Takes the screen's connections.
    listens: Option<(Task, Frames)>,
    server: Option<Server>,
    main: Option<(u64, Main)>,
    kept: Kept,
    came: mpsc::Sender<Came>,
    /// "I am working on it."
    goes: bool,
    /// How to go on by hand. Something here says that the person's words may have been said, so the
    /// plain program can't have them any more.
    later: Option<Option<String>>,
    proxy: Option<Proxy>,
    /// The request that started the last one.
    drawn: Option<u64>,
    /// What stands in the terminal only until the screen comes: this many characters.
    waits: usize,
}

/// Runs the program until the person leaves it, and gives its exit code. Or the reason, when it has
/// to run plainly after all.
pub async fn drive(
    place: &Place,
    folder: &Path,
    proxy: Option<(Proxy, mpsc::UnboundedReceiver<Head>)>,
    module: Module,
) -> Result<u8, String> {
    let (came, mut inbox) = mpsc::channel(WAIT);
    let main = place.listen(&place.main).ok_or("a socket can't be made")?;
    let mut stops = Stops::new().ok_or("it can't hear signals")?;
    let (proxy, mut heads) = proxy.unzip();
    let _mains = Task::run(links::mains(main, came.clone()));
    let mut drive = Drive {
        place,
        module,
        folder,
        screen: Screen::new(place),
        shown: None,
        listens: None,
        server: None,
        main: None,
        kept: Kept::default(),
        came,
        goes: false,
        later: None,
        proxy,
        drawn: None,
        waits: 0,
    };
    let until = Instant::now() + GO;
    // Once we were asked to go: with which code, and how long the plugin has for it.
    let mut going: Option<(u8, Instant)> = None;
    let over = loop {
        let keeps_up = (drive.module.keeps_up)();
        tokio::select! {
            // What the plugin wants comes first, or a server that says much would hold it up. Then
            // what was said, because that comes before an end.
            biased;
            how = stops.next(drive.screen.runs()), if going.is_none() => {
                drive.screen.leave(&how).await;
                drive.shown = None;
                going = Some((how.code, Instant::now() + LAST));
                drive.tell(Happened::Signal { code: how.code.into(), gone: !how.restore });
            }
            Some(head) = head(&mut heads) => {
                let Head { number: head, method, path, headers } = head;
                drive.tell(Happened::Head { head, method, path, headers });
            }
            Some(asks) = drive.module.asks.recv() => match asks {
                Asks::Act(id, act, tail, answer) => {
                    if let Some(over) = drive.act(id, act, tail, answer).await {
                        break over;
                    }
                }
                Asks::Failed(why) => break drive.failed(why).await,
            },
            Some(came) = inbox.recv(), if keeps_up => drive.came(came),
            () = sleep(AGAIN), if !keeps_up => {}
            ended = drive.screen.ended() => {
                let code = match ended {
                    Some(Ended::Left(code) | Ended::Killed(code)) => code,
                    None => 1,
                };
                // It may not have put the terminal back.
                if code != 0 {
                    drive.screen.undo();
                }
                if let Some(conn) = drive.shown.as_ref().map(|shown| shown.conn) {
                    let rest = async {
                        while let Some(came) = inbox.recv().await {
                            let last = matches!(came, Came::ScreenGone(gone) if gone == conn);
                            drive.came(came);
                            if last {
                                break;
                            }
                        }
                    };
                    let _ = timeout(REST, rest).await;
                }
                drive.shown = None;
                let of = drive.drawn.unwrap_or_default();
                drive.tell(Happened::Ended { side: Side::Screen, of, code: code.into() });
            }
            code = ended(&mut drive.server) => {
                drive.let_go();
                let mut reads = drive.server.as_mut().and_then(|server| server.reads.take());
                let rest = async {
                    while let Some(reads) = &mut reads {
                        tokio::select! {
                            Some(came) = inbox.recv() => drive.came(came),
                            _ = &mut reads.0 => break,
                        }
                    }
                };
                let _ = timeout(REST, rest).await;
                while let Ok(came) = inbox.try_recv() {
                    drive.came(came);
                }
                // It broke, or we would have taken it away.
                let of = drive.server.take().map_or(0, |server| server.number);
                drive.tell(Happened::Ended { side: Side::Server, of, code: code.into() });
            }
            () = sleep_until(until), if !drive.goes && going.is_none() => {
                break drive.failed(format!("its plugin said nothing in {GO:.0?}")).await;
            }
            () = at(going.map(|(_, until)| until)) => {
                break Over::Left(going.map_or(1, |(code, _)| code));
            }
        }
    };
    drive.end().await;
    match over {
        Over::Left(code) => Ok(code),
        Over::Plain(why) => Err(why),
    }
}

async fn ended(server: &mut Option<Server>) -> u8 {
    match server {
        Some(server) => server.process.ended().await,
        None => std::future::pending().await,
    }
}

async fn head(heads: &mut Option<mpsc::UnboundedReceiver<Head>>) -> Option<Head> {
    match heads {
        Some(heads) => heads.recv().await,
        None => std::future::pending().await,
    }
}

async fn at(when: Option<Instant>) {
    match when {
        Some(when) => sleep_until(when).await,
        None => std::future::pending().await,
    }
}

impl Drive<'_> {
    fn tell(&self, happened: Happened) {
        (self.module.tell)(happened, &[]);
    }

    fn came(&mut self, came: Came) {
        match came {
            Came::FromServer(number, line) => {
                if let Some(server) = self.server.as_ref().filter(|now| now.number == number) {
                    self.message(Side::Server, number, server.frames, line);
                }
            }
            Came::Screen(shown) => {
                // One that connected as it was ended.
                if !self.screen.runs() {
                    return;
                }
                let (conn, process) = (shown.conn, shown.process);
                // A screen has one at a time, so the last one ends here.
                self.shown = Some(shown);
                // Never ourselves: this is what is ended with the screen.
                if let Some(process) = process.filter(|process| *process != std::process::id()) {
                    self.screen.drawn_by(process);
                }
                self.tell(Happened::Connected { conn, pid: process.unwrap_or_default() });
            }
            Came::FromScreen(conn, text) => {
                let frames = self.listens.as_ref().map_or(Frames::Text, |(_, frames)| *frames);
                if self.shown.as_ref().is_some_and(|now| now.conn == conn) {
                    self.message(Side::Screen, conn, frames, text);
                }
            }
            Came::ScreenGone(conn) => {
                if self.shown.take_if(|now| now.conn == conn).is_some() {
                    self.tell(Happened::Disconnected);
                }
            }
            Came::Main(conn, main) => {
                self.main = Some((conn, main));
                self.tell(Happened::Joined { conn });
            }
            Came::FromMain(conn, line) => {
                if self.main.as_ref().is_some_and(|(now, _)| *now == conn) {
                    (self.module.tell)(Happened::Told, &line);
                }
            }
            Came::MainGone(conn) => {
                if self.main.take_if(|(now, _)| *now == conn).is_some() {
                    self.tell(Happened::Left);
                }
            }
        }
    }

    /// `of`: the connection, or the request that started the server.
    fn message(&mut self, from: Side, of: u64, frames: Frames, bytes: Vec<u8>) {
        let size = bytes.len() as u64;
        if frames == Frames::Text {
            let (message, id, method, short) = (self.kept.number(), None, None, false);
            let message = Happened::Message { from, of, message, id, method, size, short };
            return (self.module.tell)(message, &bytes);
        }
        // What isn't a message is nobody's.
        let Some(head) = json::Head::of(&bytes) else { return };
        let (id, method) = (head.id(&bytes), head.method(&bytes));
        let short = bytes.len() > WHOLE;
        let tail = if short { shortened(&bytes) } else { bytes.clone() };
        let message = self.kept.keep(head, bytes);
        (self.module.tell)(Happened::Message { from, of, message, id, method, size, short }, &tail);
    }

    /// Does one thing, and gives the end if that is it.
    async fn act(&mut self, id: u64, act: Act, tail: Vec<u8>, answer: Answer) -> Option<Over> {
        let refused = |error: Error, words: &str| Err((error, words.to_owned()));
        let done = match act {
            Act::Plain if self.later.is_some() => {
                refused(Error::NotAllowed, "the person's words may have been said")
            }
            Act::Plain => {
                answer(Ok(()));
                return Some(Over::Plain("its plugin leaves it alone".to_owned()));
            }
            Act::Leave { code, text } => {
                answer(Ok(()));
                self.end_screen().await;
                if let Some(text) = text {
                    self.line(&text);
                }
                return Some(Over::Left(u8::try_from(code).unwrap_or(1)));
            }
            Act::Go => {
                self.goes = true;
                Ok(())
            }
            Act::Say { .. } if self.screen.runs() => {
                refused(Error::NotAllowed, "the screen has the terminal")
            }
            Act::Say { text } if self.drawn.is_some() => {
                self.line(&text);
                Ok(())
            }
            Act::Say { text } => {
                self.wait_with(&text);
                Ok(())
            }
            Act::Later { text } => {
                self.later = Some(text);
                Ok(())
            }
            Act::Serve { args, set, unset, frames } => {
                self.end_server(false).await;
                match self.serve(id, &args, &set, &unset, frames) {
                    true => Ok(()),
                    false => refused(Error::Failed, "it couldn't be started"),
                }
            }
            Act::EndServer { leave } => {
                self.end_server(leave).await;
                Ok(())
            }
            Act::Draw { args, set, unset } => {
                self.end_screen().await;
                self.wait_with("");
                self.drawn = Some(id);
                let command = self.command(&args, &set, &unset);
                match self.screen.start(command) {
                    Ok(()) => Ok(()),
                    Err(why) => Err((Error::Failed, why.to_string())),
                }
            }
            Act::EndScreen => {
                self.end_screen().await;
                Ok(())
            }
            Act::Listen { frames } => match self.place.listen(&self.place.beside) {
                Some(listener) => {
                    let screens = links::screens(listener, frames, self.came.clone());
                    self.listens = Some((Task::run(screens), frames));
                    Ok(())
                }
                None => refused(Error::Failed, "a socket can't be made"),
            },
            Act::Send { to, conn } => self.send(to, conn, tail),
            Act::Pass { message, to, conn, id, around } => {
                match self.kept.pass(message, id.as_deref(), around.as_ref()) {
                    Some(bytes) => self.send(to, conn, bytes),
                    None => refused(Error::NotFound, "that message isn't kept any more"),
                }
            }
            Act::Tell => self.send(Side::Main, None, tail),
            Act::Proxy { target, change, show } => self.aim(&target, change, show),
            Act::Let { head, pass } => match &self.proxy {
                Some(proxy) => {
                    proxy.answer(head, pass);
                    Ok(())
                }
                None => refused(Error::NotAllowed, "its manifest asks for no proxy"),
            },
            Act::Unknown => refused(Error::NotAllowed, "this can't be done here"),
        };
        answer(done);
        None
    }

    fn command(
        &self,
        args: &[String],
        set: &BTreeMap<String, String>,
        unset: &[String],
    ) -> Command {
        let mut command = self.place.command();
        command.args(args).current_dir(self.folder).envs(set);
        for name in unset {
            command.env_remove(name);
        }
        command
    }

    fn serve(
        &mut self,
        number: u64,
        args: &[String],
        set: &BTreeMap<String, String>,
        unset: &[String],
        frames: Frames,
    ) -> bool {
        let command = self.command(args, set, unset);
        let Some((mut process, said)) = Piped::start(command, Apart::Session) else { return false };
        self.server = Some(Server {
            number,
            input: process.input().map(links::to_server),
            process,
            frames,
            reads: Some(Task::run(links::from_server(number, said, self.came.clone()))),
        });
        true
    }

    /// Puts the server that runs now behind the proxy.
    fn aim(
        &self,
        target: &str,
        change: Vec<(String, String)>,
        show: Vec<String>,
    ) -> Result<(), (Error, String)> {
        let refused = |words: &str| Err((Error::NotAllowed, words.to_owned()));
        let Some(proxy) = &self.proxy else { return refused("its manifest asks for no proxy") };
        // The address is good for as long as the process that has it.
        if self.server.is_none() {
            return refused("no server runs");
        }
        let address = target.strip_prefix("http://").unwrap_or(target).trim_end_matches('/');
        match address.parse::<SocketAddr>() {
            Ok(address) if address.ip().is_loopback() => {
                proxy.aim(Some(Target { address, change, show }));
                Ok(())
            }
            _ => refused("that is no server on this computer"),
        }
    }

    /// The server's port may be anybody's from now on.
    fn let_go(&self) {
        if let Some(proxy) = &self.proxy {
            proxy.aim(None);
        }
    }

    /// Ends the server, and says nothing about it. `leave`: only asks it to.
    async fn end_server(&mut self, leave: bool) {
        self.let_go();
        let Some(server) = self.server.take() else { return };
        // Closes its input once it has had all that was sent.
        drop(server.input);
        match leave {
            true => server.process.let_go(),
            false => server.process.stop().await,
        }
    }

    /// Ends the screen, and says nothing about it.
    async fn end_screen(&mut self) {
        if self.screen.runs() {
            self.screen.stop().await;
        }
        // What it still says is nobody's any more.
        self.shown = None;
    }

    /// `conn`: only to that connection.
    fn send(&mut self, to: Side, conn: Option<u64>, bytes: Vec<u8>) -> Result<(), (Error, String)> {
        let meant = |now: u64| conn.is_none_or(|conn| conn == now);
        let sent = match to {
            Side::Server => {
                let input = self.server.as_ref().and_then(|server| server.input.as_ref());
                input.is_some_and(|input| input.send(bytes).is_ok())
            }
            Side::Screen => {
                let shown = self.shown.as_ref().filter(|shown| meant(shown.conn));
                let sent = shown.map(|shown| shown.send(bytes));
                if sent == Some(false) {
                    self.shown = None;
                    self.tell(Happened::Disconnected);
                }
                sent == Some(true)
            }
            Side::Main => {
                let main = self.main.as_ref().filter(|(now, _)| meant(*now));
                let told = main.map(|(_, main)| main.tell(bytes));
                if told == Some(false) {
                    self.main = None;
                    self.tell(Happened::Left);
                }
                told == Some(true)
            }
        };
        sent.then_some(()).ok_or_else(|| (Error::Gone, "nobody is there".to_owned()))
    }

    /// The plugin failed. The person gets their program all the same, or later the words with which
    /// they can go on.
    async fn failed(&mut self, why: String) -> Over {
        let Some(later) = self.later.take() else { return Over::Plain(why) };
        let name = self.place.name();
        tracing::error!("{name} ended: {why}");
        self.end_screen().await;
        self.line(&format!("{name}: stopped unexpectedly."));
        if let Some(later) = later {
            self.line(&later);
        }
        Over::Left(1)
    }

    /// Ends all that still runs, with the terminal right and the main process told.
    async fn end(&mut self) {
        self.end_screen().await;
        self.wait_with("");
        let main = self.main.take();
        let told = async {
            if let Some((_, main)) = main {
                let _ = timeout(LEAVE, main.close()).await;
            }
        };
        tokio::join!(told, self.end_server(false));
    }

    /// A line for the person. Not `eprintln!`, which ends the process when the terminal is gone.
    fn line(&mut self, text: &str) {
        self.wait_with("");
        let _ = writeln!(std::io::stderr(), "{text}");
    }

    /// Shows words that go away again as soon as something else comes.
    fn wait_with(&mut self, text: &str) {
        let mut terminal = std::io::stdout();
        // Spaces, which every terminal understands.
        let wipe = match self.waits {
            0 => String::new(),
            wide => format!("\r{:wide$}\r", ""),
        };
        self.waits = text.chars().count();
        if !(wipe.is_empty() && text.is_empty()) {
            let shown = terminal.write_all(format!("{wipe}{text}").as_bytes());
            let _ = shown.and_then(|()| terminal.flush());
        }
    }
}

#[cfg(all(test, unix))]
#[path = "drive_tests.rs"]
mod tests;
