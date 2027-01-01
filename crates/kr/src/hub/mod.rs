// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The middle of the main process: what runs on this machine and what waits for an answer.
//!
//! One [`Hub`] for everything. It has one lock that is held only for moments and never across an
//! `await`. Every change goes out on a channel, and phones, pushes and `kr status` listen to it.
//! Each session has one task (`session.rs`) that follows its holder and owns the module for the
//! program in front.

mod asks;
mod attach;
mod bounds;
pub mod buttons;
pub mod call;
pub mod client;
mod front;
mod guard;
mod list;
#[cfg_attr(unix, path = "listen_unix.rs")]
#[cfg_attr(windows, path = "listen_windows.rs")]
mod listen;
mod lock;
pub mod log;
mod made;
mod password;
mod plugin;
mod proto;
mod question;
mod ran;
mod row;
mod run;
mod screen;
mod serve;
mod session;
mod settings;
mod shell;
mod silent;
mod start;
mod stash;
mod talk;
mod terminal_card;
mod typing;
mod waits;
mod watch;
mod web_apps;

pub use asks::{AskTicket, Reply, Tap, size, split_asks};
pub use bounds::split_buttons;
pub use lock::{elsewhere, ended, folders, runs};
pub use plugin::InFront;
pub use proto::{FromMain, Listed, Status, Staying, ToMain};
pub use run::main;
pub use session::{Cx, Done, Mail, now, within};
pub use talk::{Owner, Queued};

use crate::hold::{Client, Desk};
use crate::link::Link;
use crate::plugins;
use crate::plugins::apps;
use crate::shells::aliases::{self, Alias};
use crate::system;
use kr_hold::holder::stops;
use kr_wire::{
    Ask, AskWhat, Call, DetailIs, Event, Got, InstalledApp, Item, Machine, ScreenText, Session,
    SessionKind, SessionState, TermSize, What,
};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::panic::Location;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, TryLockError};
use std::time::Duration;
use talk::Talk;
use tokio::sync::{Notify, broadcast, mpsc, oneshot};
use tokio::time::{Instant, timeout_at};

/// Who does something: a phone, or somebody at this machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Who {
    Phone { id: String, name: String },
    Here,
}

impl Who {
    /// Empty for `kr` itself.
    pub fn id(&self) -> &str {
        match self {
            Who::Phone { id, .. } => id,
            Who::Here => "",
        }
    }
}

pub struct Hub {
    state: Mutex<State>,
    changes: broadcast::Sender<Event>,
    words: (mpsc::UnboundedSender<Word>, Mutex<Option<mpsc::UnboundedReceiver<Word>>>),
    /// The connection to the phones, once it is there.
    link: OnceLock<Link>,
    /// Why there will be none, if starting it failed.
    no_link: OnceLock<String>,
    /// The list of open sessions changed and has to be written.
    list: Notify,
    /// The computer or the service stops. What is open now is what comes back.
    frozen: AtomicBool,
    /// How many commands are showing a phone's code or asking for a mailed one.
    with_a_code: AtomicUsize,
    /// The phone that last said how it draws its terminal draws it dark.
    dark: AtomicBool,
    /// One holder at a time is taken in.
    /// Whose turn it is to take a session in, for each one that somebody has asked about.
    attaching: Mutex<BTreeMap<String, Arc<tokio::sync::Mutex<()>>>>,
    plugins: plugin::Plugins,
    /// Where the lock over `state` was taken last, for what the guard writes down.
    taker: Mutex<Option<&'static Location<'static>>>,
    /// When this main process started, which on a Mac is when somebody logs in.
    since: Instant,
}

/// What a program has to say to the person, wherever they are, and needs no answer to.
#[derive(Clone)]
pub struct Word {
    pub session: String,
    pub app_name: String,
    pub text: String,
    pub at: u64,
}

struct State {
    machine: Machine,
    apps: Vec<InstalledApp>,
    aliases: Vec<Alias>,
    sessions: BTreeMap<String, Live>,
    asks: asks::Asks,
    /// Folders that sessions were in, the newest first.
    recent: Vec<String>,
    /// Sessions that are about to start.
    pending: BTreeMap<String, attach::Pending>,
    /// What `sessions.json` said when the main process started.
    before: Vec<list::Entry>,
    /// Sessions whose holder went without a word. They stay in the list until the next reboot.
    lost: Vec<list::Entry>,
    /// Those whose holder is there and hasn't answered yet, as the phones see them until then.
    silent: BTreeMap<String, Session>,
    /// Whether the computer is kept awake.
    awake: Staying,
    /// The last sessions that ended. Their holders linger for a moment and are not taken in again.
    ended: Vec<String>,
    /// When the last session went off the list.
    struck: Option<Instant>,
    /// Sessions that are gone, and the phones haven't been told.
    going: BTreeSet<String>,
    /// Sessions of windows that have taken the place of a restored one. Each takes one.
    stood_for: BTreeSet<String>,
    /// A window has said since this start of the computer which sessions wait for one.
    told: bool,
    /// A window is waiting for the others to take their sessions before it says which are left.
    telling: bool,
}

/// How long no session from before may be taken before a window says which are left, and how long
/// that window waits at most: its shell shows no prompt meanwhile.
const SETTLED: Duration = Duration::from_millis(1500);
const SETTLE_AT_MOST: Duration = Duration::from_secs(3);

/// How long the sessions may take for their last save. Whoever wants the main process to end waits
/// for longer than that, see `lock`.
const SAVES: Duration = Duration::from_secs(10);

impl State {
    /// The sessions that a person is shown.
    fn shown(&self) -> impl Iterator<Item = &Live> {
        self.sessions.values().filter(|live| !live.hidden)
    }

    /// The sessions from before a restart that had a window and have none yet: id, folder and
    /// number of each.
    fn waiting(&self) -> Vec<(String, String, u32)> {
        let running = self.sessions.values().filter(|live| live.restored && live.had_window);
        let running =
            running.map(|live| (live.info.id.clone(), live.info.folder.clone(), live.number));
        let later = self.lost.iter().filter(|entry| entry.restored && entry.had_window);
        let later = later.map(|entry| (entry.id.clone(), entry.folder.clone(), entry.number));
        running.chain(later).collect()
    }
}

/// The window's session takes over the number of the one it stands for, so that it is the same
/// terminal in `kr status`. Whoever has that number meanwhile gets the window's.
fn renumber(state: &mut State, window: &str, number: u32) {
    let Some(old) = state.sessions.get(window).map(|live| live.number) else { return };
    if let Some(other) = state.sessions.values_mut().find(|live| live.number == number) {
        other.number = old;
    }
    if let Some(live) = state.sessions.get_mut(window) {
        live.number = number;
        // Only a session that somebody used comes back, and this one is that one now.
        live.untouched = false;
    }
}

/// When a request came in, and when whoever asked gives up: what is typed isn't begun after that.
#[derive(Clone, Copy)]
pub struct Times {
    pub read: Instant,
    pub by: Option<Instant>,
}

/// A session that runs now.
struct Live {
    /// What the phones see of it.
    info: Session,
    /// What it does and says by itself. An open ask goes over this.
    state: SessionState,
    line: String,
    /// What its shell ran last, as it may be shown.
    ran: String,
    /// The programs that it names, one of which can be the person's own alias for an agent.
    starts: String,
    /// The password question that is open, by its number: when it was asked.
    password: Option<u64>,
    talk: talk::Talk,
    /// The text of a full-screen program.
    screen: Option<ScreenText>,
    /// To its task.
    mail: mpsc::Sender<session::Mail>,
    /// Wakes its task when something changed that it has to know about.
    wake: Arc<Notify>,
    /// Rung for all who wait when a phone comes to look.
    arrived: Arc<Notify>,
    /// The conversation or the state changed since it was last saved.
    dirty: bool,
    /// And that is to be saved at once, whatever else goes on.
    soon: bool,
    /// The phones that look at it now.
    lookers: Vec<String>,
    /// When a phone last typed into it, in milliseconds since 1970.
    phone_typed: u64,
    /// When a phone last pressed a key in it, and which phone: that may have ended a program.
    pressed: (u64, String),
    /// When a phone last showed it.
    looked: u64,
    /// When its window was last closed.
    closed: u64,
    /// In no list: `kr open` came in front, so its window shows another session, which has a row
    /// of its own. That is decided once. Who has this session open on a phone then keeps it, and it
    /// is back for good when somebody asks for it or it asks something.
    hidden: bool,
    /// What finished in it came after the window that showed it with `kr open` had closed.
    unseen: bool,
    /// To its holder. None in a test.
    hold: Option<Client>,
    /// The process of its own shell. 0 where that isn't known.
    shell: u32,
    /// The program that has the number in `info.front`, or None for the shell.
    program: Option<u32>,
    /// A phone typed Ctrl-C, and the session's task has not heard of it yet.
    phone_stopped: bool,
    /// Somebody typed in a phone's Terminal, and the session's task has not heard of it yet.
    phone_keys: bool,
    /// How often a program in front was given a key or a line from below a conversation. What is typed
    /// in a Terminal is counted by the holder.
    typed_below: u64,
    /// When a phone last asked for that. What it had asked before is not typed any more.
    stopped: Option<Instant>,
    desk: Desk,
    /// Its short number in `kr status`.
    number: u32,
    from_window: bool,
    /// A window has shown it. A window that opens after a restart takes only such a session's
    /// place: a terminal app opens its own windows again, and nothing else.
    had_window: bool,
    /// Nobody ever typed into it, at the desk or on a phone, and it was started for no program. A
    /// look at it changes nothing.
    untouched: bool,
    /// Started again after a reboot, and not used since.
    restored: bool,
    /// How many restarts it has come back through like that.
    unused: u32,
    /// Another main process had it, and its program has reported nothing to this one.
    taken_over: bool,
    /// What waited for the person in that one and hasn't been asked again, by its id, and since when.
    asked: BTreeMap<String, u64>,
    /// What opens its agent's conversation again after a reboot.
    agent: Option<list::Agent>,
    web_apps: web_apps::WebApps,
}

impl Live {
    /// The agent as the list of sessions keeps it, with the last message to it.
    fn noted_agent(&self) -> Option<list::Agent> {
        let mut agent = self.agent.clone()?;
        if !agent.stopped {
            agent.said = self.talk.last_said().unwrap_or_default().to_owned();
        }
        Some(agent)
    }

    /// What the phones see follows from what the session does and what it waits for.
    fn refresh(&mut self, asks: &asks::Asks) {
        self.note_question();
        match asks.waiting(&self.info.id) {
            Some(ask) => {
                self.hidden = false;
                self.info.state = SessionState::NeedsYou { since: ask.since };
                self.info.line = waits_for(ask);
            }
            None => match self.password {
                // Working, and not waiting for an answer to a card: an app from before the
                // password line keeps what is typed into a working command out of sight, and asks
                // before it ends one. The others read `password`.
                Some(since) => {
                    self.info.state = match self.state {
                        SessionState::Working { .. } => self.state,
                        _ => SessionState::Working { since },
                    };
                    self.info.line = "Waits for a password".to_owned();
                }
                None => {
                    self.info.state = self.state;
                    let runs = matches!(self.state, SessionState::Working { .. });
                    self.info.line = match runs && self.info.kind != SessionKind::Agent {
                        true => row::rest(&self.info.title, &self.line).to_owned(),
                        false => self.line.clone(),
                    };
                }
            },
        }
        self.info.password = self.password;
        let at_the_prompt = self.info.state == SessionState::Idle
            && self.info.app.as_deref() == Some("shell")
            && self.info.kind == SessionKind::Shell;
        let at_rest = self.info.kind == SessionKind::Agent
            && matches!(self.info.state, SessionState::Idle | SessionState::Finished { .. });
        self.info.detail = match (at_the_prompt, at_rest) {
            (true, _) => self.ran.clone(),
            // What it asks wants an answer. Otherwise what it was asked last tells two agents in one
            // folder apart.
            (_, true) => {
                let said = || self.talk.last_said().map(str::to_owned);
                self.asks().or_else(said).unwrap_or_default()
            }
            _ => String::new(),
        };
        if at_rest && self.info.state == SessionState::Idle && self.info.line.is_empty() {
            // Where the iPhone's list looks.
            self.info.line.clone_from(&self.info.detail);
        }
        let stopped = self.agent.as_ref().filter(|agent| agent.stopped && !agent.passed);
        if let Some(agent) = stopped.filter(|_| at_the_prompt) {
            let colon = if agent.said.is_empty() { "" } else { ": " };
            self.info.detail = format!("{} stopped{colon}{}", agent.name, agent.said);
            // Where the iPhone's list looks.
            self.info.line.clone_from(&self.info.detail);
        }
        bounds::lines(&mut self.info);
    }

    /// Whether somebody has seen it on a phone since then, or typed in it.
    fn met_since(&self, at: u64) -> bool {
        [self.looked, self.phone_typed, self.desk.typed].iter().any(|when| *when > at)
    }

    /// Somebody has it in front of them, so what finished has been looked at now.
    fn seen(&mut self) {
        self.looked = now();
        self.no_news();
    }

    /// Whoever closes its window has seen that it finished, if perhaps not what it asks.
    fn closes(&mut self) {
        self.closed = now();
        self.no_news();
    }

    fn no_news(&mut self) {
        if matches!(self.state, SessionState::Finished { .. }) {
            self.state = SessionState::Idle;
        }
    }
}

fn waits_for(ask: &Ask) -> String {
    match &ask.what {
        AskWhat::Permission { title, detail, detail_is, .. } => {
            format!("Waits for you: {}", wanted(title, detail, *detail_is))
        }
        AskWhat::Question { questions } => {
            let first = questions.first().map(|question| question.text.as_str());
            format!("Asks you: {}", first.unwrap_or_default())
        }
        AskWhat::InTerminal { text, .. } => crate::push::in_words(text).to_owned(),
        AskWhat::Unknown => "Waits for you".to_owned(),
    }
}

/// What it wants to do, in few words and those of the card on the phone: a command says it itself,
/// a file is named with what happens to it.
fn wanted(title: &str, detail: &str, is: DetailIs) -> String {
    let mut lines = detail.lines();
    let first = lines.next().unwrap_or_default();
    // An ask carries all of a command, which a list of sessions has no room for.
    let first = &first[..first.floor_char_boundary(200)];
    if first.is_empty() {
        return title.to_owned();
    }
    match is {
        DetailIs::Command => first.to_owned(),
        // The first of several lines is a heading, which says less than the title does.
        DetailIs::Text if lines.next().is_some() => title.to_owned(),
        DetailIs::Paths => {
            let name = Path::new(first).file_name().unwrap_or(OsStr::new(first)).to_string_lossy();
            // Words may come after an empty line.
            let more = match lines.take_while(|line| !line.is_empty()).count() {
                0 => String::new(),
                more => format!(" and {more} more"),
            };
            format!("{title}: {name}{more}")
        }
        DetailIs::Text | DetailIs::Other => format!("{title}: {first}"),
    }
}

/// What a phone can start a new session with: everything that starts without a question first.
fn offered(apps: &[InstalledApp]) -> Vec<InstalledApp> {
    let asks = |app: &&InstalledApp| {
        plugins::with_id(&app.id)
            .is_some_and(|app| app.start.ask.is_some() || app.start.pick.is_some())
    };
    apps.iter().filter(|app| !asks(app)).cloned().collect()
}

/// A shell reports the folder it went to, the system the folder behind the links.
pub fn same_folder(one: &str, other: &str) -> bool {
    let real = |folder: &str| std::fs::canonicalize(folder).unwrap_or_else(|_| folder.into());
    one == other || real(one) == real(other)
}

/// The first of these sessions that is in this folder. The file system is asked, which may take a
/// while and on a Mac may bring up a question, so that happens aside.
async fn same_place(folder: &str, sessions: Vec<(String, String)>) -> Option<String> {
    if sessions.is_empty() {
        return None;
    }
    let folder = folder.to_owned();
    let found = move || sessions.into_iter().find(|(_, theirs)| same_folder(theirs, &folder));
    system::aside(found).await.flatten().map(|(id, _)| id)
}

/// What a phone gets when it connects.
pub struct Now {
    pub machine: Machine,
    pub sessions: Vec<Session>,
    pub asks: Vec<Ask>,
    pub apps: Vec<InstalledApp>,
}

/// A phone that looks at a session, for as long as this is alive.
pub struct Looking {
    hub: Arc<Hub>,
    session: String,
    phone: String,
    /// It has shown the session to the end. Of a phone whose link died nobody knows that.
    pub to_the_end: bool,
}

impl Drop for Looking {
    fn drop(&mut self) {
        self.hub.update(&self.session, |live| {
            if let Some(at) = live.lookers.iter().position(|phone| *phone == self.phone) {
                live.lookers.remove(at);
            }
            if self.to_the_end {
                live.looked = now();
            }
            live.wake.notify_one();
        });
    }
}

impl Hub {
    pub fn new(machine: Machine) -> Arc<Hub> {
        let (changes, _) = broadcast::channel(1024);
        let (words, listens) = mpsc::unbounded_channel();
        let state = State {
            machine,
            apps: Vec::new(),
            aliases: aliases::kept(),
            sessions: BTreeMap::new(),
            asks: asks::Asks::default(),
            recent: Vec::new(),
            pending: BTreeMap::new(),
            before: Vec::new(),
            lost: Vec::new(),
            silent: BTreeMap::new(),
            ended: Vec::new(),
            struck: None,
            going: BTreeSet::new(),
            awake: Staying::default(),
            stood_for: BTreeSet::new(),
            told: false,
            telling: false,
        };
        Arc::new(Hub {
            state: Mutex::new(state),
            changes,
            words: (words, Mutex::new(Some(listens))),
            link: OnceLock::new(),
            no_link: OnceLock::new(),
            list: Notify::new(),
            frozen: AtomicBool::new(false),
            with_a_code: AtomicUsize::new(0),
            // Until a phone says how it draws, as most terminals are.
            dark: AtomicBool::new(true),
            attaching: Mutex::default(),
            plugins: plugin::Plugins::default(),
            taker: Mutex::default(),
            since: Instant::now(),
        })
    }

    #[track_caller]
    fn state(&self) -> MutexGuard<'_, State> {
        let state = self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        *self.taker.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) =
            Some(Location::caller());
        state
    }

    /// Takes every lock that a window's question takes and reads no file: a slow disk is no hang.
    fn ping(&self) {
        if let Some(link) = self.link() {
            let _ = (link.phones(), link.reach(), link.signed_in());
        }
        drop(self.state());
    }

    /// Where the lock was taken, if somebody has it now.
    fn held_by(&self) -> Option<&'static Location<'static>> {
        let held = matches!(self.state.try_lock(), Err(TryLockError::WouldBlock));
        held.then(|| *self.taker.lock().unwrap_or_else(|poisoned| poisoned.into_inner())).flatten()
    }

    /// The test switch: takes the lock and keeps it.
    #[cfg(debug_assertions)]
    fn hang(&self) {
        let _held = self.state();
        loop {
            std::thread::park();
        }
    }

    /// Everything as it is now, and every change after it, with nothing lost in between.
    ///
    /// A listener that falls more than 1024 changes behind gets an error from the channel. It then
    /// drops what it has and calls this again.
    pub fn watch(&self) -> (Now, broadcast::Receiver<Event>) {
        let state = self.state();
        let shown = state.shown().map(|live| live.info.clone());
        let now = Now {
            machine: state.machine.clone(),
            sessions: shown.chain(state.silent.values().cloned()).collect(),
            asks: state.asks.open(),
            apps: offered(&state.apps),
        };
        (now, self.changes.subscribe())
    }

    /// What programs have to say, also what they said while the way to the phones was still being
    /// made. For one listener, and once that is gone nothing more is kept.
    pub fn words(&self) -> Option<mpsc::UnboundedReceiver<Word>> {
        self.words.1.lock().unwrap_or_else(PoisonError::into_inner).take()
    }

    pub fn word(&self, word: Word) {
        self.update(&word.session, |live| live.says(&word.text, word.at));
        // Without a way to the phones nobody listens.
        let _ = self.words.0.send(word);
    }

    /// The conversation of a session after a revision. New items come through [`Hub::watch`].
    pub fn items(&self, session: &str, epoch: &str, after: u64) -> Option<Event> {
        let state = self.state();
        Some(state.sessions.get(session)?.talk.after(session, epoch, after))
    }

    /// Rings when a phone comes to look at the session.
    pub fn arrived(&self, session: &str) -> Arc<Notify> {
        let state = self.state();
        state.sessions.get(session).map(|live| live.arrived.clone()).unwrap_or_default()
    }

    pub fn session(&self, session: &str) -> Option<Session> {
        Some(self.state().sessions.get(session)?.info.clone())
    }

    /// A phone was removed: what it typed and no program has taken yet is dropped.
    pub fn forget_typed(&self, phone: &str) {
        // Every holder that has a socket, also one that isn't taken in at the moment.
        for socket in std::fs::read_dir(crate::paths::sockets()).into_iter().flatten().flatten() {
            let Ok(session) = socket.file_name().into_string() else { continue };
            let phone = phone.to_owned();
            tokio::spawn(async move {
                if let Err(error) = crate::hold::forget(&session, &phone).await {
                    tracing::warn!("couldn't drop what a removed phone typed: {error}");
                }
            });
        }
    }

    /// The text of the full-screen program in a session.
    pub fn screen(&self, session: &str) -> Option<ScreenText> {
        self.state().sessions.get(session)?.screen.clone()
    }

    /// What draws a session's terminal: an offset, the size, and escape sequences, of at most
    /// `most` bytes where less history does that, or of the screen alone with 0.
    pub async fn snapshot(&self, session: &str, most: usize) -> Option<(u64, TermSize, Vec<u8>)> {
        let mail = self.state().sessions.get(session)?.mail.clone();
        let (done, got) = oneshot::channel();
        mail.send(Mail::Snapshot(most, done)).await.ok()?;
        got.await.ok()
    }

    /// Who is at the desk of a session, and when they last typed there.
    pub fn desk(&self, session: &str) -> Option<Desk> {
        Some(self.state().sessions.get(session)?.desk)
    }

    /// A phone shows this session now, so it stays and needs no push about it.
    pub fn looking(self: &Arc<Self>, session: &str, phone: &str) -> Looking {
        apps::look_again();
        self.update(session, |live| {
            live.lookers.push(phone.to_owned());
            live.hidden = false;
            live.unseen = false;
            live.restored = false;
            live.seen();
            live.wake.notify_one();
            live.arrived.notify_waiters();
        });
        let (session, phone) = (session.to_owned(), phone.to_owned());
        Looking { hub: self.clone(), session, phone, to_the_end: true }
    }

    /// A `kr open` ends whose window closed some time ago: what has finished since then in the
    /// session that it showed, nobody has seen. `named` is what was typed, a number or an id.
    fn unseen_since(&self, named: &str, closed: u64) {
        let number = named.parse::<u32>().ok();
        for live in self.state().sessions.values_mut() {
            let shown = match number {
                Some(number) => live.number == number,
                None => live.info.id.starts_with(named),
            };
            live.unseen |=
                shown && matches!(live.state, SessionState::Finished { at, .. } if at >= closed);
        }
    }

    /// The answer that an agent gave last, in Markdown. Empty when there is none.
    pub fn last_wrote(&self, session: &str) -> String {
        let state = self.state();
        let talk = state.sessions.get(session).map(|live| &live.talk);
        talk.and_then(|talk| talk.last_wrote()).unwrap_or_default().to_owned()
    }

    /// Whether somebody has seen this session on a phone since then, or typed in it.
    pub fn met_since(&self, session: &str, at: u64) -> bool {
        self.state().sessions.get(session).is_some_and(|live| live.met_since(at))
    }

    /// Since when its last words ask something, whether as a word or at the end of a turn.
    pub fn asks_since(&self, session: &str) -> Option<u64> {
        self.state().sessions.get(session)?.asks_since()
    }

    /// Whether the window of this session was closed since then.
    pub fn closed_since(&self, session: &str, at: u64) -> bool {
        self.state().sessions.get(session).is_some_and(|live| live.closed > at)
    }

    /// The phones that look at a session now.
    pub fn lookers(&self, session: &str) -> Vec<String> {
        self.state().sessions.get(session).map(|live| live.lookers.clone()).unwrap_or_default()
    }

    pub fn apps(&self) -> Vec<InstalledApp> {
        self.state().apps.clone()
    }

    /// What phones can start a session with: the installed programs, and the person's aliases
    /// that start an agent or are used most.
    pub fn set_apps(&self, mut apps: Vec<InstalledApp>) {
        let mut state = self.state();
        apps.retain(|app| !app.id.starts_with("alias/"));
        apps.extend(aliases::installed(&state.aliases));
        bounds::apps(&mut apps);
        if state.apps != apps {
            state.apps.clone_from(&apps);
            // A shell that already stands at its prompt offers what is installed now.
            for live in state.sessions.values() {
                let _ = live.mail.try_send(Mail::Apps);
            }
            self.send(Event::Apps { apps: offered(&apps) });
        }
    }

    /// A plugin changed, so open sessions say their buttons again.
    pub fn new_buttons(&self) {
        self.plugins.changed();
        let apps = {
            let state = self.state();
            for live in state.sessions.values() {
                let mail = live.mail.clone();
                // A session that is busy right now must not miss it.
                tokio::spawn(async move {
                    let _ = mail.send(Mail::Apps).await;
                });
            }
            offered(&state.apps)
        };
        // Which programs start without a question may have changed too.
        self.send(Event::Apps { apps });
    }

    /// As the last shell that started knows them.
    pub fn set_aliases(&self, aliases: Vec<Alias>) {
        let mut state = self.state();
        if state.aliases == aliases {
            return;
        }
        aliases::keep(&aliases);
        state.aliases = aliases;
        drop(state);
        self.set_apps(self.apps());
    }

    pub fn has_alias(&self, name: &str) -> bool {
        self.state().aliases.iter().any(|alias| alias.name == name)
    }

    pub fn machine(&self) -> Machine {
        self.state().machine.clone()
    }

    pub fn update_machine(&self, change: impl FnOnce(&mut Machine)) {
        let mut state = self.state();
        let before = state.machine.clone();
        change(&mut state.machine);
        if state.machine != before {
            self.send(Event::Machine { machine: state.machine.clone() });
        }
    }

    /// Does what a phone or `kr` asks for. Streams (terminal, files, ports) don't come through
    /// here. `key` is the request's own, the same when it is sent again.
    pub async fn call(
        self: &Arc<Self>,
        who: &Who,
        call: Call,
        key: Option<&str>,
        times: Times,
    ) -> Got {
        call::call(self, who, call, key, times).await
    }

    /// Saves every session with its holder, before the main process ends on purpose.
    pub async fn save_all(&self) {
        let until = Instant::now() + SAVES;
        let save = |(id, live): (&String, &Live)| {
            let mail = live.mail.clone();
            let save = async move {
                let (done, got) = oneshot::channel();
                // Nobody is there to save one that has ended.
                mail.send(Mail::Save(done)).await.is_err() || got.await.unwrap_or(true)
            };
            (id.clone(), tokio::spawn(timeout_at(until, save)))
        };
        let saves: Vec<_> = self.state().sessions.iter().map(save).collect();
        let mut missed = Vec::new();
        for (id, saved) in saves {
            if !matches!(saved.await, Ok(Ok(true))) {
                missed.push(id);
            }
        }
        if !missed.is_empty() {
            let missed = missed.join(", ");
            tracing::warn!(
                "couldn't save these sessions, what they showed last may be lost: {missed}"
            );
        }
    }

    fn set_link(&self, link: Link) {
        let _ = self.link.set(link);
    }

    pub fn dark(&self) -> bool {
        self.dark.load(Ordering::Relaxed)
    }

    fn set_dark(&self, dark: bool) {
        self.dark.store(dark, Ordering::Relaxed);
    }

    pub fn link(&self) -> Option<&Link> {
        self.link.get()
    }

    fn set_no_link(&self, why: String) {
        let _ = self.no_link.set(why);
    }

    pub fn no_link(&self) -> Option<&str> {
        self.no_link.get().map(String::as_str)
    }

    /// Nobody can answer anything from afar. Until the list was read, one may.
    fn no_phones(&self) -> bool {
        self.link().map_or(self.no_link().is_some(), Link::is_alone)
    }

    /// Everything that `kr status` shows.
    fn status(&self) -> Status {
        let phones = self.link().map(Link::phones).unwrap_or_default();
        let reach = self.link().map(Link::reach).unwrap_or_default();
        let tried = self.link().and_then(Link::code_tried);
        let account = self.link().and_then(Link::signed_in);
        let left = self.link().map(Link::left_lately).unwrap_or_default();
        let unsaved = self.link().is_some_and(Link::unsaved);
        let state = self.state();
        let mut sessions: Vec<Listed> = state
            .shown()
            .map(|live| Listed { number: live.number, session: live.info.clone() })
            .collect();
        sessions.sort_by_key(|listed| listed.number);
        // The last phone may have been removed a moment ago.
        let awake = if phones.is_empty() { Staying::NoPhone } else { state.awake };
        let (machine, apps) = (state.machine.clone(), state.apps.clone());
        let mut status = Status {
            awake,
            machine,
            sessions,
            asks: Vec::new(),
            phones,
            reach,
            tried,
            account,
            apps,
            left,
            unsaved,
        };
        // Nobody here needs what is too much for one answer.
        let all = size(&status);
        split_buttons(status.sessions.iter_mut().map(|listed| &mut listed.session), all);
        let mut asks = state.asks.open();
        split_asks(&mut asks, &status);
        status.asks = asks;
        status
    }

    /// The numbers of the sessions, other than `own`, that run something or wait for an answer.
    /// From what is known here: a login does not wait for the holders.
    fn running(&self, own: &str) -> Vec<u32> {
        let state = self.state();
        let busy = state.sessions.values().filter(|live| {
            let does = live.info.state;
            matches!(does, SessionState::Working { .. } | SessionState::NeedsYou { .. })
                && live.info.id != own
        });
        let mut numbers: Vec<u32> = busy.map(|live| live.number).collect();
        numbers.sort_unstable();
        numbers
    }

    fn set_awake(&self, awake: Staying) {
        self.state().awake = awake;
    }

    fn remember(&self, saved: &list::Saved) {
        let mut state = self.state();
        state.recent.clone_from(&saved.recent);
        // Ids of an earlier start of the computer may come again, on new sessions.
        if saved.boot == system::boot_id() {
            state.before.clone_from(&saved.sessions);
            state.stood_for = saved.stood_for.iter().cloned().collect();
            state.told = saved.told && !saved.signed_out();
        }
    }

    /// What was so of a session when its holder went without a word, which is newer than what the
    /// list said at the start.
    fn entry(&self, session: &str) -> Option<list::Entry> {
        let state = self.state();
        state.lost.iter().chain(&state.before).find(|entry| entry.id == session).cloned()
    }

    fn recent(&self) -> Vec<String> {
        self.state().recent.clone()
    }

    /// The list of sessions as it is to be written.
    fn listed(&self) -> list::Saved {
        let (boot, sign_in) = (system::boot_id(), system::sign_in());
        let mut state = self.state();
        let State { sessions, recent, lost, stood_for, told, .. } = &mut *state;
        let mut open: Vec<list::Entry> = sessions
            .values()
            .map(|live| list::Entry {
                id: live.info.id.clone(),
                number: live.number,
                folder: live.info.folder.clone(),
                had_window: live.had_window,
                untouched: live.untouched,
                restored: live.restored,
                unused: live.unused,
                start: false,
                agent: live.noted_agent(),
            })
            .collect();
        for entry in &open {
            if !recent.contains(&entry.folder) {
                recent.insert(0, entry.folder.clone());
            }
        }
        recent.truncate(30);
        open.extend(lost.iter().cloned());
        let stood_for = stood_for.iter().cloned().collect();
        let (recent, told) = (recent.clone(), *told);
        list::Saved { boot, sign_in, sessions: open, recent, stood_for, told }
    }

    fn pending(&self, session: &str, pending: attach::Pending) {
        self.state().pending.insert(session.to_owned(), pending);
    }

    /// Where the window that asks for this session is heard. It is given once: whoever takes it
    /// answers for how the session starts.
    fn take_window(&self, session: &str) -> Option<oneshot::Sender<attach::Window>> {
        self.state().pending.get_mut(session)?.window.take()
    }

    /// The session is starting and isn't taken in yet.
    fn is_pending(&self, session: &str) -> bool {
        self.state().pending.contains_key(session)
    }

    fn made_here(&self, session: &str) {
        self.state().pending.entry(session.to_owned()).or_default().made_here = true;
    }

    fn take_pending(&self, session: &str) -> attach::Pending {
        self.state().pending.remove(session).unwrap_or_default()
    }

    fn mail_of(&self, session: &str) -> Option<mpsc::Sender<session::Mail>> {
        Some(self.state().sessions.get(session)?.mail.clone())
    }

    /// The session that shows the program of this plugin, one with panes. None where there are
    /// several, as nothing says which of them has the pane that is asked for.
    pub(super) fn that_shows(&self, plugin: &str) -> Option<String> {
        let state = self.state();
        // The command that started it, or its name.
        let named = |title: &str| {
            let found = title.split_whitespace().next().and_then(plugins::for_command);
            found.is_some_and(|found| found.id == plugin)
        };
        let mut shows = state.sessions.values().map(|live| &live.info).filter(|info| {
            info.app.as_deref() == Some(plugin) || info.app.is_none() && named(&info.title)
        });
        shows.next().filter(|_| shows.next().is_none()).map(|info| info.id.clone())
    }

    /// A window's session in this folder that doesn't stand for a restored one yet. Only one that
    /// a window shows or has shown: a shell that stopped waiting for us leaves a session that no
    /// window ever opens, and that one takes no place.
    async fn window_session_in(&self, folder: &str) -> Option<String> {
        let mut windows =
            self.folders_of(|live| live.from_window && live.desk.opened == Some(true));
        windows.retain(|(id, _)| !self.state().stood_for.contains(id));
        same_place(folder, windows).await
    }

    /// Lets the window's session stand for a restored one that hasn't started. False if it has
    /// taken a place already.
    fn stand_for(&self, window: &str, number: u32, agent: Option<list::Agent>) -> bool {
        let mut state = self.state();
        if !state.sessions.contains_key(window) || !state.stood_for.insert(window.to_owned()) {
            return false;
        }
        renumber(&mut state, window, number);
        self.list.notify_one();
        drop(state);
        self.hand_over(window, agent);
        true
    }

    /// The window's session is the one now that an agent ran in before the reboot.
    fn hand_over(&self, window: &str, agent: Option<list::Agent>) {
        let Some(agent) = agent else { return };
        let note = start::agent_note(&agent);
        let mut taken = false;
        self.update(window, |live| {
            // Somebody may have opened a conversation there already.
            taken = live.agent.is_none();
            if taken {
                live.agent = Some(agent);
            }
        });
        if taken {
            let what = What::Note { text: note, bad: false };
            let id = "restarted".to_owned();
            self.put(window, Item { id, rev: 0, place: 0, at: now(), what, from: None });
            if let Some(mail) = self.mail_of(window) {
                // For its button.
                let _ = mail.try_send(Mail::Apps);
            }
        }
    }

    /// Id and folder of each session that fits. Comparing folders asks the file system, which
    /// nothing does while it holds the state.
    fn folders_of(&self, fits: impl Fn(&Live) -> bool) -> Vec<(String, String)> {
        let state = self.state();
        let fitting = state.sessions.values().filter(|live| fits(live));
        fitting.map(|live| (live.info.id.clone(), live.info.folder.clone())).collect()
    }

    /// A session that was started again after a reboot, in this folder, that had a window and that
    /// nobody has used. The window's session `new` takes its place.
    async fn unused_restored(
        &self,
        folder: &str,
        new: &str,
    ) -> Option<mpsc::Sender<session::Mail>> {
        // A terminal app opens its windows all at once: where another one took the session that
        // was found, the next one is taken.
        loop {
            let restored =
                self.folders_of(|live| live.restored && live.had_window && live.info.id != new);
            let id = same_place(folder, restored).await?;
            if let Some(mail) = self.stand_in(new, &id) {
                return Some(mail);
            }
            let state = self.state();
            if state.stood_for.contains(new) || !state.sessions.contains_key(new) {
                return None;
            }
        }
    }

    /// Lets the window's session stand for a restored one, and says how to close that one. Nothing
    /// if it has been used meanwhile, or the window has taken a place already.
    fn stand_in(&self, window: &str, restored: &str) -> Option<mpsc::Sender<session::Mail>> {
        let mut state = self.state();
        let unused = state.sessions.get(restored).is_some_and(|live| live.restored);
        let there = state.sessions.contains_key(window);
        if !unused || !there || !state.stood_for.insert(window.to_owned()) {
            return None;
        }
        let live = state.sessions.get_mut(restored)?;
        live.restored = false;
        let (mail, number, agent) = (live.mail.clone(), live.number, live.agent.take());
        renumber(&mut state, window, number);
        self.list.notify_one();
        drop(state);
        self.hand_over(window, agent);
        Some(mail)
    }

    /// The numbers of the sessions from before a restart that still wait for a window, for the
    /// window that has just been opened in `folder` to say: once for each restart. The one that
    /// this window takes by itself, in its folder, is left out.
    async fn waiting_for_a_window(&self, folder: &str) -> Vec<u32> {
        let mut waiting = {
            let mut state = self.state();
            let waiting = state.waiting();
            if state.told || state.telling || waiting.is_empty() {
                return Vec::new();
            }
            state.telling = true;
            waiting
        };
        // A terminal that opens its windows again opens them all at once. Only this one waits for
        // the others: they go on and take their sessions, which then wait no longer.
        let started = Instant::now();
        let mut changed = started;
        while changed.elapsed() < SETTLED && started.elapsed() < SETTLE_AT_MOST {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let now = self.state().waiting();
            if now != waiting {
                (waiting, changed) = (now, Instant::now());
            }
        }
        let places = waiting.iter().map(|(id, theirs, _)| (id.clone(), theirs.clone())).collect();
        let own = same_place(folder, places).await;
        let mut numbers: Vec<u32> = waiting
            .into_iter()
            .filter(|(id, ..)| Some(id) != own.as_ref())
            .map(|(.., number)| number)
            .collect();
        numbers.sort_unstable();
        let mut state = self.state();
        state.telling = false;
        if !numbers.is_empty() {
            state.told = true;
            self.list.notify_one();
        }
        numbers
    }

    /// A session that is still to start, or didn't, stays in the list.
    fn keep_for_later(&self, entry: list::Entry) {
        self.state().lost.push(entry);
        self.list.notify_one();
    }

    /// What the disk still lists and is no longer here ended a moment ago, or isn't found yet. It
    /// stays on the list that a main process leaves behind, because the computer may be shutting
    /// down. If it isn't, the next main process sees that these are gone.
    fn keep_listed(&self, saved: list::Saved) {
        // Not taken over from an earlier start of the computer, or an earlier sign-in: those have
        // other ids by now.
        if saved.boot != system::boot_id() || saved.signed_out() {
            return;
        }
        let mut state = self.state();
        let State { sessions, lost, .. } = &mut *state;
        for entry in saved.sessions {
            let here =
                sessions.contains_key(&entry.id) || lost.iter().any(|one| one.id == entry.id);
            if !here {
                // One that was to start and isn't here has been closed, and doesn't start again.
                lost.push(list::Entry { start: false, ..entry });
            }
        }
    }

    fn forget_later(&self, session: &str) {
        let mut state = self.state();
        state.lost.retain(|entry| entry.id != session);
        state.struck = Some(Instant::now());
        self.list.notify_one();
    }

    /// How long the disk must still list the session that went last.
    fn settles(&self) -> Duration {
        let struck = self.state().struck;
        struck.map_or(Duration::ZERO, |at| list::SETTLE.saturating_sub(at.elapsed()))
    }

    fn has_session(&self) -> bool {
        !self.state().sessions.is_empty()
    }

    /// The holder of a session went without saying that the shell ended. It may only have lost the
    /// connection, so it looks again before it lets the session go.
    fn lost(self: &Arc<Self>, session: &str) {
        let mut state = self.state();
        let Some(live) = state.sessions.remove(session) else { return };
        let agent = live.noted_agent();
        // In the list from the start, so that no write leaves it out meanwhile. `add` takes it out
        // again when it is found.
        state.lost.push(list::Entry {
            id: session.to_owned(),
            number: live.number,
            folder: live.info.folder,
            had_window: live.had_window,
            untouched: live.untouched,
            restored: live.restored,
            unused: live.unused,
            start: false,
            agent,
        });
        self.tell_later(&mut state, session);
        drop(state);
        let (hub, session) = (self.clone(), session.to_owned());
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(500)).await;
            attach::attach(&hub, &session).await;
        });
    }

    /// The blob that a session's holder keeps for the next main process.
    fn pack(&self, session: &str, parts: stash::Parts) -> Option<Vec<u8>> {
        let kept = {
            let state = self.state();
            let live = state.sessions.get(session)?;
            let asked = self.asked(&state, session);
            stash::Kept {
                names: Self::names(&state, &asked),
                asked,
                talk: live.talk.clone(),
                state: live.state,
                line: live.line.clone(),
                title: live.info.title.clone(),
                folder: live.info.folder.clone(),
                ran: live.ran.clone(),
                active: live.info.active,
                number: live.number,
                restored: Some(live.restored),
                phone_typed: live.phone_typed,
                hidden: live.hidden,
            }
        };
        stash::pack(&parts, kept)
    }

    fn send(&self, event: Event) {
        // Nobody listening is fine.
        let _ = self.changes.send(event);
    }

    #[track_caller]
    fn live<T>(&self, session: &str, look: impl FnOnce(&mut Live) -> T) -> Option<T> {
        self.state().sessions.get_mut(session).map(look)
    }

    /// A phone typed into this session.
    /// `stops`: it was Ctrl-C or its like, asked for at this time.
    pub fn typed_on_a_phone(&self, session: &str, stops: Option<Instant>) {
        self.typed(session, stops, false);
    }

    /// Somebody types in a phone's Terminal, which goes in beside everything else.
    pub fn typed_in_terminal(&self, session: &str, by: &str, bytes: &[u8]) {
        self.pressed(session, by);
        // Of all keys only Ctrl-C has a shell drop what stands at its prompt.
        self.typed(session, stops(bytes).then(Instant::now), bytes != b"\x03");
    }

    fn typed(&self, session: &str, stops: Option<Instant>, keys: bool) {
        self.live(session, |live| {
            live.phone_typed = now();
            live.phone_stopped |= stops.is_some();
            // What came before it is dropped with the rest.
            live.phone_keys = keys || live.phone_keys && stops.is_none();
            live.stopped = live.stopped.max(stops);
            if let Some(hold) = live.hold.as_ref().filter(|_| stops.is_some()) {
                hold.drop_waiting();
            }
            live.dirty = true;
            live.wake.notify_one();
            if std::mem::take(&mut live.untouched) {
                self.list.notify_one();
            }
        });
    }

    fn pressed(&self, session: &str, by: &str) {
        self.live(session, |live| live.pressed = (now(), by.to_owned()));
    }

    /// Whether another phone than this one was the last to press a key there since then.
    fn another_pressed(&self, session: &str, since: u64, phone: &str) -> bool {
        let another = |live: &mut Live| live.pressed.0 > since && live.pressed.1 != phone;
        self.live(session, another).unwrap_or_default()
    }

    fn phone_typed(&self, session: &str) -> u64 {
        self.live(session, |live| live.phone_typed).unwrap_or_default()
    }

    /// Changes a session, and tells the phones if something that they see really changed.
    #[track_caller]
    fn update(&self, session: &str, change: impl FnOnce(&mut Live)) {
        let mut state = self.state();
        let State { sessions, asks, .. } = &mut *state;
        let Some(live) = sessions.get_mut(session) else { return };
        let (before, was_hidden) = (live.info.clone(), live.hidden);
        let kept = (live.had_window, live.untouched, live.restored);
        let agent = live.agent.clone();
        change(live);
        live.refresh(asks);
        if (live.had_window, live.untouched, live.restored) != kept || live.agent != agent {
            self.list.notify_one();
        }
        let hidden = live.hidden;
        if live.info != before || hidden != was_hidden {
            // A phone drops the screen with this, so the same one is news to it again.
            if live.info.kind != SessionKind::Screen {
                live.screen = None;
            }
            live.dirty = true;
            live.wake.notify_one();
            if live.info.folder != before.folder {
                self.list.notify_one();
            }
            match (was_hidden, hidden) {
                (true, true) => {}
                // The phones know no other word for a row that goes.
                (false, true) => self.send(Event::Ended { session: session.to_owned() }),
                (_, false) => self.send(Event::Session { session: live.info.clone() }),
            }
        }
    }

    fn put(&self, session: &str, mut item: Item) {
        let mut state = self.state();
        let Some(live) = state.sessions.get_mut(session) else { return };
        let links = match &item.what {
            What::Wrote { text, .. } => text.contains("]("),
            What::Ran { words, .. } => *words,
            _ => false,
        };
        if links {
            // What it said once stays where it was said.
            let known = live.talk.item(&item.id).and_then(|known| known.from.clone());
            item.from = known.or_else(|| Some(live.info.folder.clone()));
        }
        if live.agent.is_some() && matches!(item.what, What::Said { queued: false, .. }) {
            self.list.notify_one();
        }
        let said = matches!(item.what, What::Said { .. });
        let event = live.talk.put(session, item);
        live.dirty = true;
        live.wake.notify_one();
        self.send(event);
        drop(state);
        if said {
            // Its row in the list may name this message.
            self.update(session, |_| {});
        }
    }

    /// Reads or changes a conversation, and tells the phones what became of it.
    fn talk<T>(
        &self,
        session: &str,
        change: impl FnOnce(&mut Talk) -> (T, Option<Event>),
    ) -> Option<T> {
        let mut state = self.state();
        let live = state.sessions.get_mut(session)?;
        let (given, event) = change(&mut live.talk);
        live.dirty = true;
        live.wake.notify_one();
        if let Some(event) = event {
            self.send(event);
        }
        Some(given)
    }

    /// Whether every phone that looks can show a held message. An app from before shows one as
    /// waiting, with no way to send it, so for it a stop holds nothing back.
    // Until the oldest app that kr lets in has `HELD`.
    fn shows_held(&self) -> bool {
        self.link().is_none_or(Link::shows_held)
    }

    fn has_item(&self, session: &str, id: &str) -> bool {
        let state = self.state();
        state.sessions.get(session).is_some_and(|live| live.talk.item(id).is_some())
    }

    fn kind(&self, session: &str, kind: SessionKind) {
        self.update(session, |live| live.info.kind = kind);
    }

    fn put_screen(&self, session: &str, screen: ScreenText) {
        let mut state = self.state();
        let Some(live) = state.sessions.get_mut(session) else { return };
        if live.screen.as_ref() == Some(&screen) {
            return;
        }
        live.screen = Some(screen.clone());
        self.send(Event::Screen { session: session.to_owned(), screen });
    }

    /// Takes a new session in. The number of one that was there before is kept if it is free.
    fn add(&self, mut live: Live) {
        let mut state = self.state();
        // The number of one that is still to start waits for it.
        let taken = |number| {
            state.sessions.values().any(|other| other.number == number)
                || state.lost.iter().any(|one| one.number == number && one.id != live.info.id)
        };
        if live.number == 0 || taken(live.number) {
            live.number = (1..).find(|number| !taken(*number)).unwrap_or(1);
        }
        live.refresh(&state.asks);
        let (session, hidden) = (live.info.clone(), live.hidden);
        state.lost.retain(|entry| entry.id != session.id);
        let was_silent = state.silent.remove(&session.id).is_some();
        state.sessions.insert(session.id.clone(), live);
        match hidden {
            false => self.send(Event::Session { session }),
            // The phones have seen it until now.
            true if was_silent => self.send(Event::Ended { session: session.id }),
            true => {}
        }
        drop(state);
        self.list.notify_one();
    }

    /// For a test of what depends on the desk: a session that runs, and when somebody last typed
    /// in its window.
    #[cfg(test)]
    pub fn typed_at_desk(&self, info: Session, typed: u64) {
        if let Some(live) = self.state().sessions.get_mut(&info.id) {
            live.desk.typed = typed;
            return;
        }
        self.add(Live {
            state: info.state,
            line: info.line.clone(),
            ran: String::new(),
            starts: String::new(),
            password: None,
            talk: talk::Talk::new(String::new()),
            screen: None,
            mail: mpsc::channel(1).0,
            wake: Arc::default(),
            arrived: Arc::default(),
            dirty: false,
            soon: false,
            lookers: Vec::new(),
            phone_typed: 0,
            pressed: (0, String::new()),
            looked: 0,
            closed: 0,
            hidden: false,
            unseen: false,
            hold: None,
            shell: 0,
            program: None,
            phone_stopped: false,
            phone_keys: false,
            typed_below: 0,
            stopped: None,
            desk: Desk { window: true, typed, opened: Some(true), ..Desk::default() },
            number: 0,
            from_window: true,
            had_window: true,
            untouched: false,
            unused: 0,
            restored: false,
            taken_over: false,
            asked: BTreeMap::new(),
            agent: None,
            web_apps: Default::default(),
            info,
        });
    }

    #[cfg(test)]
    pub fn writes(&self, session: &str, id: &str, text: &str) {
        let what = What::Wrote { text: text.to_owned(), writing: false };
        self.put(
            session,
            Item { id: id.to_owned(), rev: 0, place: 0, at: now(), what, from: None },
        );
    }

    #[cfg(test)]
    pub fn closes(&self, session: &str) {
        self.update(session, Live::closes);
    }

    /// For a test of what depends on how a session goes on: its state and its line now.
    #[cfg(test)]
    pub fn goes_on(&self, info: Session) {
        self.update(&info.id, |live| (live.state, live.line) = (info.state, info.line));
    }

    fn attaching(&self, session: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut turns = self.attaching.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        turns.entry(session.to_owned()).or_default().clone()
    }

    /// Tells the phones a moment later that a session is over, unless it is there again by then. Not
    /// where this process ends too: a computer that goes down ends the sessions first, and what the
    /// phones show of them is to stay until they are back.
    fn tell_later(self: &Arc<Self>, state: &mut State, session: &str) {
        state.going.insert(session.to_owned());
        let (hub, session) = (self.clone(), session.to_owned());
        tokio::spawn(async move {
            tokio::time::sleep(list::SETTLE).await;
            let mut state = hub.state();
            state.going.remove(&session);
            if !state.sessions.contains_key(&session) && !hub.frozen() {
                hub.send(Event::Ended { session });
            }
        });
    }

    /// Whether a session is over, once that is known. Its holder tells each connection by itself, so
    /// who asks may have heard of the end a moment before this did.
    pub async fn is_over(&self, session: &str) -> bool {
        let asked = Instant::now();
        let unsure = || {
            let state = self.state();
            let early = state.sessions.contains_key(session) && asked.elapsed() < list::SETTLE;
            early || state.going.contains(session)
        };
        while unsure() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        self.session(session).is_none() && !self.is_silent(session) && !self.frozen()
    }

    /// The session is over for good. `meant` as in `News::Ended`.
    fn ended(self: &Arc<Self>, session: &str, meant: bool) {
        self.attaching.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).remove(session);
        let mut state = self.state();
        state.ended.push(session.to_owned());
        if state.ended.len() > 100 {
            state.ended.remove(0);
        }
        if state.sessions.remove(session).is_some() {
            if meant {
                self.send(Event::Ended { session: session.to_owned() });
            } else {
                self.tell_later(&mut state, session);
            }
            state.struck = Some(Instant::now());
            self.list.notify_one();
        }
    }

    pub fn has_ended(&self, session: &str) -> bool {
        self.state().ended.iter().any(|ended| ended == session)
    }

    /// Every session that is open counts as used from now on.
    fn count_as_used(&self) {
        let mut state = self.state();
        state.sessions.values_mut().for_each(|live| live.untouched = false);
        state.lost.iter_mut().for_each(|entry| entry.untouched = false);
    }

    fn freeze(&self) {
        self.frozen.store(true, Ordering::SeqCst);
    }

    /// Counts a command that has to do with a code, for as long as what this returns is held.
    pub fn with_a_code(&self) -> impl Drop + '_ {
        struct Counted<'a>(&'a AtomicUsize);
        impl Drop for Counted<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }
        self.with_a_code.fetch_add(1, Ordering::SeqCst);
        Counted(&self.with_a_code)
    }

    /// Somebody at this computer is in the middle of pairing a phone or of signing in: a restart
    /// now would break it off.
    pub fn in_a_code(&self) -> bool {
        self.with_a_code.load(Ordering::SeqCst) > 0 || self.link().is_some_and(Link::awaits_code)
    }

    fn frozen(&self) -> bool {
        self.frozen.load(Ordering::SeqCst)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use kr_wire::Os;

    /// What a phone shows of a full-screen program after these events, as its core does it.
    fn shown(events: &mut broadcast::Receiver<Event>) -> Option<ScreenText> {
        let mut shown = None;
        while let Ok(event) = events.try_recv() {
            match event {
                Event::Session { session } if session.kind != SessionKind::Screen => shown = None,
                Event::Screen { screen, .. } => shown = Some(screen),
                _ => {}
            }
        }
        shown
    }

    pub(super) fn machine() -> Machine {
        Machine {
            id: "m".into(),
            name: "Studio Mac".into(),
            os: Os::Mac,
            system: "macOS 27.2".into(),
            version: "0.1.0".into(),
            home: "/Users/riley".into(),
            can_show_windows: true,
            updating: false,
            settings: Default::default(),
        }
    }

    pub(super) fn nano() -> Session {
        Session {
            id: "s".into(),
            title: "nano".into(),
            app: Some("nano".into()),
            front: 1,
            folder: "/tmp".into(),
            state: SessionState::Idle,
            line: String::new(),
            kind: SessionKind::Screen,
            window: false,
            size: TermSize { cols: 80, rows: 24 },
            started: 0,
            active: 0,
            commands: Vec::new(),
            can_queue: false,
            detail: String::new(),
            password: None,
            takes_files: false,
            dark: None,
        }
    }

    #[test]
    fn a_screen_that_the_phones_dropped_is_sent_again() {
        let hub = Hub::new(machine());
        let (_, mut events) = hub.watch();
        hub.typed_at_desk(nano(), 0);
        let screen = ScreenText { rows: vec!["third".into()], ..ScreenText::default() };
        // nano draws just as its command starts, before the session counts as its screen again.
        hub.kind("s", SessionKind::Shell);
        hub.put_screen("s", screen.clone());
        hub.update("s", |live| live.info.takes_files = true);
        hub.kind("s", SessionKind::Screen);
        hub.put_screen("s", screen.clone());
        assert_eq!(shown(&mut events), Some(screen));
    }

    /// The last save before an update. An earlier one would do only if nothing was shown since.
    #[tokio::test(start_paused = true)]
    async fn a_busy_session_is_saved_before_the_main_process_ends() {
        let hub = Hub::new(machine());
        hub.typed_at_desk(nano(), 0);
        let (mail, mut letters) = mpsc::channel(1);
        mail.try_send(Mail::Apps).expect("room for one");
        hub.live("s", |live| live.mail = mail);
        let busy = tokio::spawn(async move {
            for _ in 0..2 {
                tokio::time::sleep(Duration::from_secs(3)).await;
                if let Some(Mail::Save(done)) = letters.recv().await {
                    return done.send(true).is_ok();
                }
            }
            false
        });
        hub.save_all().await;
        let saved = tokio::time::timeout(SAVES, busy).await;
        assert!(matches!(saved, Ok(Ok(true))), "nobody waited for it");
    }

    #[test]
    fn the_session_with_the_panes_is_found_by_the_plugin_of_what_has_them() {
        let hub = Hub::new(machine());
        hub.typed_at_desk(nano(), 0);
        assert_eq!(hub.that_shows("gnu-screen"), None);
        hub.update("s", |live| live.info.app = Some("gnu-screen".into()));
        assert_eq!(hub.that_shows("gnu-screen").as_deref(), Some("s"));
        // Nothing says yet what runs there, but how it was started.
        hub.update("s", |live| {
            live.info.app = None;
            live.info.title = "screen -S work".into();
        });
        assert_eq!(hub.that_shows("gnu-screen").as_deref(), Some("s"));
        assert_eq!(hub.that_shows("tmux"), None);
    }

    #[test]
    fn what_it_wants_in_few_words() {
        let command = wanted("Run a command", "npm install\nnpm test", DetailIs::Command);
        assert_eq!(command, "npm install");
        let paths = |title, detail| wanted(title, detail, DetailIs::Paths);
        assert_eq!(paths("Write a file", "/home/riley/notes.txt"), "Write a file: notes.txt");
        assert_eq!(paths("Edit files", "/w/a.rs\n/w/b.rs"), "Edit files: a.rs and 1 more");
        assert_eq!(paths("Move files", "/w/a.rs -> /w/src/a.rs"), "Move files: a.rs");
        assert_eq!(paths("Look outside the folder", "/w/b"), "Look outside the folder: b");
        // The reason isn't another file.
        assert_eq!(paths("Change a file", "/w/a.rs\n\nA hook says: No."), "Change a file: a.rs");
        let plan = wanted("Start on this plan", "1. Look\n2. Do", DetailIs::Text);
        assert_eq!(plan, "Start on this plan");
        let more = wanted("Give more access", "Write anywhere in /w", DetailIs::Text);
        assert_eq!(more, "Give more access: Write anywhere in /w");
        assert_eq!(wanted("Search the web", "rust", DetailIs::Other), "Search the web: rust");
        assert_eq!(wanted("Use the skill", "", DetailIs::Command), "Use the skill");
    }
}
