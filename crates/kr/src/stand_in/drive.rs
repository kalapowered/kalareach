// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Does what a plugin asks for in the place of its program, and tells it what happens. The plugin
//! decides, and everything that can hurt a terminal is done here: if the plugin fails, the person
//! still gets their program, or a terminal that is right again.

use super::json::{self, shortened};
use super::kept::Kept;
use super::links::{self, Came, Main, Out, Shown, Task};
use super::{Ended, Head, LEAVE, Piped, Place, Plainly, Proxy, Screen, Stop, Stops, Target};
use futures_util::FutureExt;
use kr_plugin_api::Error;
use kr_plugin_api::stand_in::{Act, Frames, Happened, Side};
use std::collections::BTreeMap;
use std::io::Write as _;
use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, MissedTickBehavior, interval, sleep, sleep_until, timeout};

/// How many seconds the plugin may take to say that it works on it. The person waits for their
/// program.
const GO: u32 = 10;
/// And from then on, until it asks for something. It may have to read a file first.
const WORKS: u32 = 30;
/// And while no screen runs, from one start of a program to the next, or to the end. An agent's
/// first start can move its data for two minutes. What it says to the person buys it no more time.
const SHOWS: u32 = 180;
/// How long it may take to leave when we are asked to go.
const LAST: Duration = Duration::from_secs(3);
/// A side that has ended may have said something just before. If nothing more has come for this long,
/// that was all, though something that it started may hold its end open.
const REST: Duration = Duration::from_millis(200);
/// A message that is longer comes shortened.
const WHOLE: usize = 256 << 10;

/// So many messages wait here for the plugin at most. Then whoever sends them waits.
const WAIT: usize = 64;
/// How soon we look again whether it can be told more.
const AGAIN: Duration = Duration::from_millis(2);
/// The proxy goes by such a word, so a shorter one would make a request ours that isn't.
const WORD: usize = 16;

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
    /// Hears why it was given up when it was silent for too long.
    pub stalled: Box<dyn Fn(&str)>,
    pub asks: mpsc::UnboundedReceiver<Asks>,
}

/// How it ends.
enum Over {
    /// With this exit code.
    Left(u8),
    /// The program runs plainly instead.
    Plain(Plainly),
}

/// The server that runs now.
struct Server {
    /// The request that started it.
    number: u64,
    process: Piped,
    frames: Frames,
    input: Option<Out>,
    /// Reads what it prints, and passes it on for as long as `_wanted` is there.
    _reads: Task,
    _wanted: oneshot::Sender<()>,
    /// All that it said is here.
    silent: bool,
    /// The process is no more.
    over: bool,
}

/// A side that has ended by itself. The plugin hears of it behind all that this side said before.
struct Rest {
    side: Side,
    /// The request that started it.
    of: u64,
    code: u8,
    until: Instant,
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
    /// Those that have ended, and may have said something that isn't here yet.
    rests: Vec<Rest>,
    /// Once we were asked to go: with which code, and how long the plugin has for it. From then on
    /// nothing is started any more.
    going: Option<(u8, Instant)>,
    kept: Kept,
    came: mpsc::Sender<Came>,
    /// "I am working on it."
    goes: bool,
    /// It has asked for something else.
    works: bool,
    /// How many seconds it has been silent for since the start, since it said that it goes, or since
    /// it started a program.
    quiet: u32,
    /// How to go on by hand, and the words with which the program does by itself. Something here says
    /// that the person's own may have been said, so the plain program can't have them any more.
    later: Option<(Option<String>, Option<Vec<String>>)>,
    proxy: Option<Proxy>,
    /// The request that started the last one.
    drawn: Option<u64>,
    /// Connections with a lower number were made to an earlier screen.
    since: u64,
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
) -> Result<u8, Plainly> {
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
        rests: Vec::new(),
        going: None,
        kept: Kept::default(),
        came,
        goes: false,
        works: false,
        quiet: 0,
        later: None,
        proxy,
        drawn: None,
        since: 0,
        waits: 0,
    };
    // Counted one by one: a process that was suspended meanwhile has lost one of them and not all.
    let mut seconds = interval(Duration::from_secs(1));
    seconds.set_missed_tick_behavior(MissedTickBehavior::Delay);
    seconds.tick().await;
    let over = loop {
        let keeps_up = (drive.module.keeps_up)();
        let (looked, rest) = (Instant::now(), drive.rests.iter().map(|rest| rest.until).min());
        tokio::select! {
            // First what comes seldom and must not wait behind what always comes. Then what the
            // plugin wants, or a server that says much would hold it up.
            biased;
            how = stops.next(drive.screen.runs()), if drive.going.is_none() => {
                drive.stopped(&how).await;
            }
            () = at(drive.going.map(|(_, until)| until)) => {
                break Over::Left(drive.going.map_or(1, |(code, _)| code));
            }
            _ = seconds.tick(), if drive.patience().is_some() && drive.going.is_none() => {
                drive.quiet += 1;
                if let Some(limit) = drive.patience().filter(|limit| drive.quiet >= *limit) {
                    let why = format!("its plugin said nothing for {limit} seconds");
                    (drive.module.stalled)(&why);
                    break drive.failed(why).await;
                }
            }
            ended = drive.screen.ended() => {
                let code = match ended {
                    Some(Ended::Left(code) | Ended::Killed(code)) => code,
                    None => 1,
                };
                // It may not have put the terminal back.
                if code != 0 {
                    drive.screen.undo();
                }
                let of = drive.drawn.unwrap_or_default();
                // What it said may still wait behind its connection.
                let silent = drive.shown.is_none() && drive.listens.is_none();
                drive.ended(Side::Screen, of, code, silent);
            }
            broke = ended(&mut drive.server, drive.proxy.as_ref()) => drive.broke(Some(broke)),
            Some(head) = head(&mut heads) => {
                let Head { number: head, method, path, headers } = head;
                drive.tell(Happened::Head { head, method, path, headers });
            }
            Some(asks) = drive.module.asks.recv() => match asks {
                Asks::Act(id, act, tail, answer) => {
                    if let Some(over) = drive.act(id, act, tail, answer, &mut stops).await {
                        break over;
                    }
                }
                Asks::Failed(why) => break drive.failed(why).await,
            },
            Some(came) = inbox.recv(), if keeps_up => drive.came(came),
            () = sleep(AGAIN), if !keeps_up => {}
            () = at(rest), if keeps_up => {
                let late = drive.rests.iter().find(|one| Some(one.until) == rest);
                if let Some(side) = late.map(|rest| rest.side) {
                    drive.said_all(side);
                }
            }
        }
        // Only the plugin holds up what they said, so this time isn't theirs.
        if !keeps_up {
            drive.rests.iter_mut().for_each(|rest| rest.until += looked.elapsed());
        }
    };
    // Nobody reads it any more, and who writes to it must not wait for that.
    drop(inbox);
    drive.end().await;
    // Asked to go meanwhile, so the plain program isn't wanted either.
    match over {
        Over::Left(code) => Ok(code),
        Over::Plain(why) => stops.next(false).now_or_never().map_or(Err(why), |how| Ok(how.code)),
    }
}

/// The server's number and exit code, once it has broken, and whether all that it said is here.
type Broke = (u64, u8, bool);

async fn ended(server: &mut Option<Server>, proxy: Option<&Proxy>) -> Broke {
    match server {
        Some(server) if !server.over => {
            let code = server.process.ended().await;
            // Before anything else: its port may be anybody's from now on.
            if let Some(proxy) = proxy {
                proxy.aim(None);
            }
            server.over = true;
            server.input = None;
            (server.number, code, server.silent)
        }
        _ => std::future::pending().await,
    }
}

/// Does what takes a while, and still sees at once when the server breaks.
async fn beside(
    server: &mut Option<Server>,
    proxy: Option<&Proxy>,
    work: impl Future<Output = ()>,
) -> Option<Broke> {
    let mut work = std::pin::pin!(work);
    let mut broke = None;
    loop {
        tokio::select! {
            () = &mut work => return broke,
            now = ended(server, proxy) => broke = Some(now),
        }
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
    /// How many seconds it may be silent for now. Once its screen runs, as long as the person is.
    fn patience(&self) -> Option<u32> {
        match (self.goes, self.works) {
            (false, _) => Some(GO),
            (true, false) => Some(WORKS),
            (true, true) if !self.screen.runs() => Some(SHOWS),
            (true, true) => None,
        }
    }

    fn tell(&self, happened: Happened) {
        (self.module.tell)(happened, &[]);
    }

    /// Notes that a side has ended, and says so once all that it said before has been told.
    fn ended(&mut self, side: Side, of: u64, code: u8, silent: bool) {
        self.rests.push(Rest { side, of, code, until: Instant::now() + REST });
        if silent {
            self.said_all(side);
        }
    }

    fn broke(&mut self, broke: Option<Broke>) {
        if let Some((of, code, silent)) = broke {
            self.ended(Side::Server, of, code, silent);
        }
    }

    /// We were asked to go.
    async fn stopped(&mut self, how: &Stop) {
        self.going = Some((how.code, Instant::now() + LAST));
        let left = self.screen.leave(how);
        let broke = beside(&mut self.server, self.proxy.as_ref(), left).await;
        self.no_screen();
        self.tell(Happened::Signal { code: how.code.into(), gone: !how.restore });
        self.broke(broke);
    }

    /// Whether we were asked to go while something else took its time.
    async fn stops(&mut self, stops: &mut Stops) -> bool {
        let how = stops.next(self.screen.runs()).now_or_never();
        if let Some(how) = &how {
            self.stopped(how).await;
        }
        how.is_some()
    }

    /// Nothing more comes from this side. If it has ended, the plugin hears that now.
    fn said_all(&mut self, side: Side) {
        let Some(at) = self.rests.iter().position(|rest| rest.side == side) else { return };
        let Rest { of, code, .. } = self.rests.remove(at);
        match side {
            Side::Server => self.server = None,
            _ => self.shown = None,
        }
        self.tell(Happened::Ended { side, of, code: code.into() });
    }

    /// What the last screen still says is nobody's any more.
    fn no_screen(&mut self) {
        self.shown = None;
        self.rests.retain(|rest| rest.side != Side::Screen);
    }

    fn came(&mut self, came: Came) {
        match came {
            Came::FromServer(number, line) => {
                if let Some(server) = self.server.as_ref().filter(|now| now.number == number) {
                    self.message(Side::Server, number, server.frames, line);
                }
            }
            Came::ServerGone(number) => {
                if let Some(server) = self.server.as_mut().filter(|now| now.number == number) {
                    server.silent = true;
                    self.said_all(Side::Server);
                }
            }
            Came::Screen(shown) => {
                // One that connected as it was ended, and another may run by now. Or a slow one of
                // before, behind the one that is there.
                let ended = self.rests.iter().any(|rest| rest.side == Side::Screen);
                let (conn, process) = (shown.conn, shown.process);
                let runs = self.screen.runs() && process.is_none_or(crate::system::alive);
                if !(runs || ended) || conn < self.since {
                    return;
                }
                self.since = conn;
                // A screen has one at a time, so the last one ends here.
                self.shown = Some(shown);
                // Never ourselves: this is what is ended with the screen.
                if let Some(process) = process.filter(|process| *process != std::process::id())
                    && self.screen.runs()
                {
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
                    self.said_all(Side::Screen);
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
    fn message(&mut self, from: Side, of: u64, frames: Frames, mut bytes: Vec<u8>) {
        if frames == Frames::WebSocket {
            // It may go on as one line. In JSON a break is only ever space between two words.
            bytes.iter_mut().filter(|byte| matches!(byte, b'\n' | b'\r')).for_each(|it| *it = b' ');
        }
        if let Some(rest) = self.rests.iter_mut().find(|rest| rest.side == from) {
            rest.until = Instant::now() + REST;
        }
        let size = bytes.len() as u64;
        if frames == Frames::Text {
            let (message, id, method) = (self.kept.number(), None, None);
            let short = bytes.len() > WHOLE;
            let mut end = bytes.len().min(WHOLE);
            while short && bytes[end] & 0xc0 == 0x80 {
                end -= 1; // not in the middle of a character
            }
            let message = Happened::Message { from, of, message, id, method, size, short };
            return (self.module.tell)(message, &bytes[..end]);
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
    async fn act(
        &mut self,
        id: u64,
        act: Act,
        tail: Vec<u8>,
        answer: Answer,
        stops: &mut Stops,
    ) -> Option<Over> {
        let refused = |error: Error, words: &str| Err((error, words.to_owned()));
        self.works |= !matches!(act, Act::Go);
        if matches!(act, Act::Serve { .. } | Act::Draw { .. }) {
            self.quiet = 0;
        }
        let done = match act {
            Act::Plain | Act::Serve { .. } | Act::Draw { .. } if self.going.is_some() => {
                answer(refused(Error::NotAllowed, "we were asked to go"));
                // It has nothing else in mind.
                let plain = matches!(act, Act::Plain);
                return self.going.filter(|_| plain).map(|(code, _)| Over::Left(code));
            }
            Act::Plain if self.later.is_some() => {
                refused(Error::NotAllowed, "the person's words may have been said")
            }
            Act::Plain => {
                answer(Ok(()));
                return Some(Over::Plain("its plugin leaves it alone".into()));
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
                if !std::mem::replace(&mut self.goes, true) {
                    self.quiet = 0;
                }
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
            Act::Later { text, args } => {
                self.later = Some((text, args));
                Ok(())
            }
            Act::Serve { args, set, unset, frames } => {
                self.end_server(false).await;
                if self.stops(stops).await {
                    refused(Error::NotAllowed, "we were asked to go")
                } else if self.serve(id, &args, &set, &unset, frames) {
                    Ok(())
                } else {
                    refused(Error::Failed, "it couldn't be started")
                }
            }
            Act::EndServer { leave } => {
                self.end_server(leave).await;
                Ok(())
            }
            Act::Draw { args, set, unset } => {
                self.end_screen().await;
                self.wait_with("");
                if self.stops(stops).await {
                    refused(Error::NotAllowed, "we were asked to go")
                } else {
                    (self.drawn, self.since) = (Some(id), links::number());
                    let command = self.command(&args, &set, &unset);
                    let started = self.screen.start(command);
                    started.map_err(|why| (Error::Failed, why.to_string()))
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
                    Some(bytes) => {
                        let sent = self.send(to, conn, bytes);
                        if sent.is_ok() {
                            self.kept.went(message);
                        }
                        sent
                    }
                    None => refused(Error::NotFound, "that message isn't kept any more"),
                }
            }
            Act::Tell => self.send(Side::Main, None, tail),
            Act::Proxy { target, change, show } => self.aim(&target, change, show).await,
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
        let Some((mut process, said)) = Piped::start(command) else { return false };
        let (wanted, still) = oneshot::channel();
        self.server = Some(Server {
            number,
            input: process.input().map(links::to_server),
            process,
            frames,
            _reads: Task::run(links::from_server(number, said, still, self.came.clone())),
            _wanted: wanted,
            silent: false,
            over: false,
        });
        true
    }

    /// Puts the server that runs now behind the proxy.
    async fn aim(
        &self,
        target: &str,
        change: Vec<(String, String)>,
        show: Vec<String>,
    ) -> Result<(), (Error, String)> {
        let refused = |words: &str| Err((Error::NotAllowed, words.to_owned()));
        let Some(proxy) = &self.proxy else { return refused("its manifest asks for no proxy") };
        if change.is_empty() || change.iter().any(|(ours, _)| ours.len() < WORD) {
            return refused("a request can't be told by a word that short");
        }
        // The address is good for as long as the process that has it.
        let server = self.server.as_ref().filter(|server| !server.over);
        let Some(pid) = server.and_then(|server| server.process.id()) else {
            return refused("no server runs");
        };
        let address = target.strip_prefix("http://").unwrap_or(target).trim_end_matches('/');
        match address.parse::<SocketAddr>() {
            Ok(address) if address.ip().is_loopback() => {
                // The words that the proxy puts in are for this server only.
                let look = move || crate::system::answers_at(pid, address);
                if !tokio::task::spawn_blocking(look).await.unwrap_or_default() {
                    return refused("the server doesn't listen there");
                }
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
        self.rests.retain(|rest| rest.side != Side::Server);
        let Some(server) = self.server.take().filter(|server| !server.over) else { return };
        let Server { process, input, _reads, _wanted, .. } = server;
        // Closes its input once it has had all that was sent. What it still says is only read.
        drop((input, _wanted));
        if leave {
            process.let_go();
            // One that prints on its way out must not find its output closed.
            _reads.let_go();
        } else {
            process.stop().await;
        }
    }

    /// Ends the screen, and says nothing about it.
    async fn end_screen(&mut self) {
        let broke = match self.screen.runs() {
            true => beside(&mut self.server, self.proxy.as_ref(), self.screen.stop()).await,
            false => None,
        };
        self.no_screen();
        self.broke(broke);
    }

    /// `conn`: only to that connection, or to the server that this request started.
    fn send(&mut self, to: Side, conn: Option<u64>, bytes: Vec<u8>) -> Result<(), (Error, String)> {
        let meant = |now: u64| conn.is_none_or(|conn| conn == now);
        let sent = match to {
            Side::Server => {
                let server = self.server.as_ref().filter(|server| meant(server.number));
                let input = server.and_then(|server| server.input.as_ref());
                input.is_some_and(|input| input.send(bytes).is_ok())
            }
            Side::Screen => {
                self.shown.as_mut().is_some_and(|shown| meant(shown.conn) && shown.send(bytes))
            }
            Side::Main => {
                self.main.as_mut().is_some_and(|(now, main)| meant(*now) && main.tell(bytes))
            }
        };
        sent.then_some(()).ok_or_else(|| (Error::Gone, "nobody is there".to_owned()))
    }

    /// The plugin failed. The person gets their program all the same, on the same conversation if
    /// there is one. Its turn is over, but nothing else of their work.
    async fn failed(&mut self, why: String) -> Over {
        let name = self.place.name();
        if let Some((code, _)) = self.going {
            tracing::error!("{name}: {why}");
            return Over::Left(code);
        }
        let Some((later, args)) = self.later.take() else { return Over::Plain(why.into()) };
        self.end_screen().await;
        let known = crate::plugins::for_command(name);
        let title = known.as_ref().map_or(name, |plugin| &plugin.name);
        if args.is_some() {
            self.line(&format!(
                "KalaReach had a problem. {title} goes on, but your phone shows only its screen now."
            ));
            return Over::Plain(Plainly { why, args });
        }
        tracing::error!("{name} ended: {why}");
        self.line(&format!("KalaReach lost track of {title} and had to close it."));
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
