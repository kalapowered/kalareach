// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The task that follows one Claude Code process for as long as it runs: its hooks and its
//! transcript, and from them the conversation and the state.

use super::asking::Open;
use super::catalog::{self, Catalog};
use super::held::By;
use super::lines;
use super::links::Links;
use super::live::{self, Live};
use super::moved::Moved;
use super::text::{end_of, first_words, short};
use super::transcript::{Entry, Reading, Round, STOPPED, Typed};
use super::{Screen, behind, held, past, say, screen, sessions, tools};
use crate::agents::made;
use crate::agents::no;
use crate::agents::terminal_card::TerminalCard;
use crate::hub::{Cx, Done, Hook, HookReply, Queued, now, older_elsewhere};
use crate::link::file_ref;
use crate::system::{self, Program};
use kr_wire::{Ask, Got, PickChoice, SessionState, What, When, Why};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::{mpsc, oneshot};
use tokio::time::sleep_until;

/// The one of the two modes that asks more. An empty one is not known.
fn stricter<'a>(one: &'a str, other: &'a str) -> &'a str {
    let loose = |mode: &str| match mode {
        "bypassPermissions" => 3,
        "auto" => 2,
        "acceptEdits" => 1,
        _ => 0,
    };
    if one.is_empty() || loose(other) < loose(one) { other } else { one }
}

/// How often it looks for new lines in the transcript, and every how many of those looks at all the
/// rest.
const LOOK: Duration = Duration::from_millis(150);
const WATCH: u32 = 4;
/// How long Claude Code may take to write down a command that a button typed, in milliseconds. It
/// writes /compact only once it has summarised.
const WRITES: u64 = 600_000;
/// It looks that often for this long after anything came: output, a hook or a phone. Then it rests,
/// so that a laptop on battery doesn't notice a Claude Code that waits.
const BUSY: Duration = Duration::from_secs(3);
const REST: Duration = Duration::from_secs(5);
/// A Claude Code that has just started is timed: it may wait for a key, or never say anything.
const SETTLING: Duration = Duration::from_secs(20);
/// A mode that stayed this long was chosen. Shift+Tab goes through others on its way round.
const CHOSEN: Duration = Duration::from_secs(2);
/// How long the transcript may take to have a message that Claude Code has.
const SAID: Duration = Duration::from_secs(1);
/// Two Esc within this time at rest open a list or empty the prompt.
const AGAIN: Duration = Duration::from_secs(2);
/// How much of the end of a long transcript is read when it is opened.
pub(super) const TAIL: u64 = 4 * 1024 * 1024;
/// How far back a conversation that is opened anew is read, at most.
const FURTHEST: u64 = 16 * TAIL;
/// How many items of an earlier conversation are shown.
const HISTORY: usize = 1000;
/// The most of one run's output that a phone gets.
const OUTPUT: usize = 512 * 1024;
/// How long a message waits for Claude Code to connect before it fails.
const NOT_READY: Duration = Duration::from_secs(20);
/// How long nothing may be asked before what waited for an answer is typed: the next question often
/// follows at once.
const CALM: Duration = Duration::from_millis(600);

/// What a turn begins with that no person asked for: work in the background has ended, or another
/// agent says something.
const NEWS: [&str; 2] = ["<task-notification>", "<agent-message"];
/// What a phone hears of a message that Stop came before.
pub(super) const UNTAKEN: &str = "You stopped Claude Code before it took this.";

pub enum Msg {
    Hook(Hook),
    Say {
        text: String,
        files: Vec<String>,
        when: When,
        done: Done,
    },
    /// A picker was used, and it worked.
    Changed(Changed),
    Run {
        command: String,
        value: Option<String>,
        done: Done,
    },
    Escape {
        done: Done,
    },
    Output {
        item: String,
        done: oneshot::Sender<Got>,
    },
    /// A subagent's question that the desk did not take.
    Ask {
        id: String,
        event: Value,
        hook: HookReply,
    },
    /// Goes on where the follower of an earlier main process was.
    Restore(Vec<u8>),
    Shown,
    /// What a phone sends now, told before it is typed, with the count of stops that it knows. It
    /// hears whether to go on.
    Typing(Typed, u64, oneshot::Sender<bool>),
    /// Claude Code didn't take it. A held message is held again, unless its words may still be in
    /// the box at the desk.
    Unsent {
        serial: u64,
        in_box: bool,
        again: bool,
    },
    /// What waits in Claude Code's queue, as far as the transcript says by now.
    Queue(oneshot::Sender<Waiting>),
    /// Claude Code took the held command that was sent. It writes some down under another name,
    /// such as /review as /code-review, so its row may hear nothing else.
    Sent {
        serial: u64,
        command: bool,
    },
    /// Stop is under way from now on. `halts`: a person stopped work, so nothing begins by itself.
    Taking {
        halts: bool,
    },
    /// Stop is done, with what became of the messages that waited. `rests`: nothing runs.
    Took {
        back: Back,
        rests: bool,
    },
    /// How things are, for whoever has the keyboard in hand and types next.
    Now(oneshot::Sender<Now>),
    /// An ask is over, with what it came to if that is known.
    AskOver {
        ask: String,
        reply: Option<String>,
    },
    /// What a yes was for reads differently now: `card` takes the place of `old`.
    AskAgain {
        old: String,
        card: Box<Ask>,
        from: String,
        event: Value,
        hook: HookReply,
    },
    Catalog(Catalog),
    /// The ports below Claude Code, before a command and at any time.
    PortsBefore(BTreeSet<u16>),
    Ports(BTreeSet<u16>),
}

pub enum Changed {
    /// A phone picked `to` while `from` was on.
    Mode {
        from: &'static str,
        to: String,
    },
    Model {
        full: String,
        name: String,
    },
    Effort(String),
    /// A button's command is in: what the conversation says of it.
    Pressed(String),
    /// A button's command did not go in.
    NotTyped(String),
}

#[derive(Default)]
pub struct Waiting {
    /// The words of the messages in the queue, oldest first.
    pub queued: Vec<String>,
    /// A phone's message was typed just now and isn't written down yet.
    pub coming: bool,
    /// Every one of them can be held with all that it says and carries.
    pub keeps: bool,
    /// The words of the last message that left the queue since Stop, while nothing says that its
    /// turn is over. Claude Code has begun it, or put it back into the box.
    pub begun: Option<String>,
    /// How many have left the queue since Stop.
    pub left: usize,
    /// How many turns have begun that nobody asked for.
    pub unasked: usize,
    /// Claude Code works, as far as it writes that down.
    pub works: bool,
    /// Nothing at all says that it works. Neither is so while that isn't sure.
    pub rests: bool,
    /// A Stop has left it at rest just now.
    pub just: bool,
    /// The person stopped Claude Code and has said nothing since.
    pub halted: bool,
}

/// What may have changed while a message waited for its turn at the keyboard.
pub struct Now {
    /// The conversation that Claude Code is in, if that is sure.
    pub conversation: Option<String>,
    /// Why what is typed wouldn't reach it.
    pub elsewhere: Option<&'static str>,
    /// Somebody typed at the desk since the last message.
    pub draft: bool,
    /// No turn runs.
    pub idle: bool,
    /// How often a person has stopped Claude Code.
    pub stops: u64,
}

/// What a stop did with the messages that waited.
#[derive(Clone, Copy)]
pub enum Back {
    /// They are out of Claude Code again, and kr has them.
    Held,
    /// They stand in the box at the desk.
    InBox,
    /// Claude Code began them before it was stopped.
    Begun,
}

/// What left Claude Code's queue while Stop is under way.
#[derive(Default)]
struct Taking {
    /// The items that went into the box by Up.
    popped: Vec<String>,
    /// The messages that Claude Code took, and whether their own record is there.
    begun: Vec<(Entry, bool)>,
    left: usize,
    halts: bool,
}

/// A message that waited comes again where it was taken, behind what was written meanwhile: it
/// stands there alone, and the hub moves its row.
fn taken_after_waiting(before: &Entry, now: &Entry) -> bool {
    matches!(before.what, What::Said { queued: true, .. })
        && matches!(now.what, What::Said { queued: false, .. })
}

/// What a follower of a later main process needs.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Kept {
    transcript: Option<PathBuf>,
    /// Everything in the transcript before this has its items.
    read: u64,
    folder: Option<String>,
    /// When a message was last submitted.
    submitted: u64,
    owner: Option<u32>,
    /// With `config`, what tells a conversation that moved into the background.
    #[serde(default)]
    viewer: Option<u32>,
    #[serde(default)]
    config: PathBuf,
    model: String,
    effort: String,
    mode: String,
    bypass: bool,
    /// Messages that were shown while they were written and aren't in the transcript yet. None
    /// only in what a version from before this field kept.
    unwritten: Option<Vec<live::Message>>,
    /// When this Claude Code started, for what the transcript says waited before.
    #[serde(default)]
    began: u64,
    /// The messages that were typed and aren't written down, and the rows of held ones that were
    /// sent: without these a message would wait for ever beside its own record.
    typed: Vec<Typed>,
    #[serde(default)]
    later: Vec<Typed>,
    rows: BTreeMap<String, String>,
    /// Of those that wait, the ones that phones sent: their rows keep their files.
    ours: BTreeSet<String>,
    halted: bool,
    /// The card of a plan says what follows it, so it has to read the same after a restart.
    before_plan: String,
    /// What waits for an answer without a hook: under the same id after a restart, so that no
    /// phone rings twice for it.
    #[serde(default)]
    yes_no: Option<(String, String)>,
    #[serde(default)]
    card: Option<(u64, String)>,
    /// The calls of the questions that are open, by the hooks that ask them.
    asked: BTreeMap<String, String>,
    /// Its Stop hooks were running.
    stopping: bool,
}

/// The reply to a message that the transcript doesn't have yet: it waits, so that it stands below.
struct Early {
    since: Instant,
    /// How many the transcript had.
    said: usize,
    pieces: Vec<(String, What)>,
}

/// A message that waits until Claude Code can take it.
struct Pending {
    text: String,
    files: Vec<String>,
    when: When,
    done: Done,
    since: Instant,
}

pub struct Follow {
    pub(super) cx: Cx,
    pub(super) me: mpsc::WeakUnboundedSender<Msg>,
    pub(super) screen: Screen,
    pub(super) program: Program,
    kept: Arc<Mutex<Kept>>,
    pub(super) born: Instant,
    /// Since when no screen that we know has waited for an answer.
    pub(super) quiet_since: Instant,
    /// Set while Claude Code waits for a sign-in code, to the address of its page or to nothing.
    pub(super) sign_in: Option<String>,
    /// The process whose hooks count. A Claude Code that runs below this one is another matter.
    pub(super) owner: Option<u32>,
    pub(super) moved: Moved,
    pub(super) path: Option<PathBuf>,
    /// Where it was started, which is where it finds the conversation again.
    folder: Option<String>,
    pub(super) read: u64,
    pub(super) reading: Reading,
    /// Where the whole output of a run is in the transcript.
    outputs: BTreeMap<String, u64>,
    /// Tool calls of hooks, for the ones that aren't in this transcript: subagent, name, input, id.
    pub(super) calls: Vec<(Option<String>, String, Value, String)>,
    /// The calls that were allowed or are over, the newest last. No question about them is open.
    pub(super) decided: VecDeque<String>,
    live: Live,
    early: Option<Early>,
    pub(super) asks: BTreeMap<String, Open>,
    /// The calls of hooks whose question isn't on the phones yet: a new one, or one that the main
    /// process before this one had asked and that asks again.
    pub(super) asking: BTreeMap<String, String>,
    /// Says to an open question with a yes and a no that it was answered at the terminal.
    pub(super) yes_no: Option<(&'static screen::YesNo, oneshot::Sender<()>)>,
    /// Its yes and its id, also after a restart, until it is answered.
    pub(super) yes_no_id: Option<(String, String)>,
    /// Whatever else waits for a key and that nothing tells.
    pub(super) card: TerminalCard,
    /// Conversation has said that no hook came.
    pub(super) silent: bool,
    /// Since when a hook has arrived, so that this Claude Code is connected.
    pub(super) connected: Option<Instant>,
    waiting: Vec<Pending>,
    /// The messages that come after what Claude Code asks now, each with its row. Claude Code
    /// can't have them before the answer: their words would answer the question.
    later: Vec<Typed>,
    /// Since when nothing has been asked.
    calm: Option<Instant>,
    pub(super) working: Option<u64>,
    /// The person stopped this turn. A Claude Code from before the `Interrupt` hook says so only
    /// in its transcript.
    pub(super) stopped: bool,
    /// Claude has stopped and its Stop hooks run. One of the person's own may send it on.
    stopping: bool,
    /// What the turn has written and run so far, for the files that it made.
    made: Option<made::Turn>,
    /// When each tool call of the turn began, by its id.
    began: HashMap<String, SystemTime>,
    /// Whether a turn was seen to begin, or taken up. Until then what comes in may belong to one
    /// that began before the main process did.
    turned: bool,
    /// When the turn before was over: what was written by then is not this turn's.
    over: SystemTime,
    /// The last thing that Claude Code wrote in this turn.
    said: String,
    /// The commands that buttons typed of late, and when.
    pressed: Vec<(String, u64)>,
    pub(super) submitted: u64,
    /// Since when what Claude Code writes about itself, that it works or doesn't, isn't what we
    /// take it for.
    pub(super) differs_since: Option<Instant>,
    pub(super) model: String,
    pub(super) effort: String,
    pub(super) mode: String,
    /// The mode that the last plan was made from, which a plain yes to it goes back to.
    pub(super) before_plan: String,
    /// The last mode other than plan that was chosen, and since when `mode` is on.
    chosen_mode: String,
    mode_since: Instant,
    /// The screen alone says that Claude Code works: it summarises the conversation at rest.
    pub(super) summarising: bool,
    /// While Stop is under way.
    taking: Option<Taking>,
    /// When the last Stop left Claude Code at rest.
    rested: Option<Instant>,
    /// The person stopped Claude Code and has said nothing since.
    pub(super) halted: bool,
    pub(super) stops: u64,
    pub(super) bypass: bool,
    pub(super) catalog: Catalog,
    asked_catalog: bool,
    pub(super) past: Vec<PickChoice>,
    pub(super) links: Links,
    /// Held while something is typed, so that two things never mix.
    pub(super) keyboard: Arc<tokio::sync::Mutex<()>>,
    /// The name of its folder, if it has a terminal of its own: see [`super::behind`].
    pub(super) behind: Option<String>,
}

/// Somebody's words stand in the prompt.
fn half_typed(rows: &[String]) -> bool {
    screen::prompt(rows).is_some_and(|held| !say::empty(&held))
}

/// The person said something. A conversation that `/clear` began has only that at first.
fn is_message(what: &What) -> bool {
    matches!(what, What::Said { text, queued: false, .. } if text != "/clear")
}

impl Follow {
    pub fn new(
        cx: Cx,
        me: mpsc::WeakUnboundedSender<Msg>,
        kept: Arc<Mutex<Kept>>,
        screen: Screen,
        program: Program,
    ) -> Follow {
        Follow {
            cx,
            me,
            screen,
            program,
            kept,
            born: Instant::now(),
            quiet_since: Instant::now(),
            sign_in: None,
            owner: None,
            moved: Moved::default(),
            path: None,
            folder: None,
            read: 0,
            reading: Reading::default(),
            outputs: BTreeMap::new(),
            calls: Vec::new(),
            decided: VecDeque::new(),
            live: Live::default(),
            early: None,
            asks: BTreeMap::new(),
            asking: BTreeMap::new(),
            yes_no: None,
            yes_no_id: None,
            card: TerminalCard::default(),
            silent: false,
            connected: None,
            waiting: Vec::new(),
            later: Vec::new(),
            calm: None,
            working: None,
            stopped: false,
            stopping: false,
            made: None,
            began: HashMap::new(),
            turned: false,
            over: UNIX_EPOCH,
            said: String::new(),
            pressed: Vec::new(),
            submitted: 0,
            differs_since: None,
            model: String::new(),
            effort: String::new(),
            mode: String::new(),
            before_plan: String::new(),
            chosen_mode: String::new(),
            mode_since: Instant::now(),
            summarising: false,
            taking: None,
            rested: None,
            halted: false,
            stops: 0,
            bypass: false,
            catalog: Catalog::default(),
            asked_catalog: false,
            past: Vec::new(),
            links: Links::default(),
            keyboard: Arc::default(),
            behind: None,
        }
    }

    /// Nothing that it times is under way.
    fn can_rest(&self) -> bool {
        self.waiting.is_empty()
            && self.born.elapsed() > SETTLING
            && self.differs_since.is_none()
            // The end of its hooks is in the transcript, which nothing need stir for.
            && !self.stopping
            && !self.links.watching()
            && !self.card.coming()
    }

    pub async fn run(mut self, mut mail: mpsc::UnboundedReceiver<Msg>) {
        let stirred = Arc::clone(&self.screen.stirred);
        let mut busy_until = Instant::now() + BUSY;
        let mut next = Instant::now();
        let mut looks = 0_u32;
        loop {
            let busy = Instant::now() < busy_until;
            tokio::select! {
                message = mail.recv() => match message {
                    Some(message) => {
                        // What it sends itself is no reason to look often.
                        let own = matches!(
                            message,
                            Msg::Catalog(_) | Msg::PortsBefore(_) | Msg::Ports(_)
                        );
                        self.message(message);
                        if !own {
                            busy_until = Instant::now() + BUSY;
                            next = next.min(Instant::now() + LOOK);
                        }
                    }
                    None => break,
                },
                // While busy it looks anyway, so output need not wake it.
                () = stirred.notified(), if !busy => {
                    busy_until = Instant::now() + BUSY;
                    next = next.min(Instant::now() + LOOK);
                }
                () = self.card.tapped() => {
                    busy_until = Instant::now() + BUSY;
                    next = Instant::now();
                }
                () = sleep_until(next.into()) => {
                    let asked = (self.yes_no_id.clone(), self.card.kept());
                    self.follow();
                    self.look_for_said();
                    self.look_for_dialog();
                    self.deliver();
                    looks = looks.wrapping_add(1);
                    // At rest every look counts.
                    let rests = !busy && self.can_rest();
                    if (rests || looks.is_multiple_of(WATCH)) && !self.watch() {
                        break;
                    }
                    // No hook says so: these have to be kept when they change.
                    if (self.yes_no_id.clone(), self.card.kept()) != asked {
                        self.keep();
                    }
                    // `watch` may have begun to time something.
                    let rests = rests && self.can_rest();
                    next = Instant::now() + if rests { REST } else { LOOK };
                }
            }
        }
    }

    /// The session's task waits while a message is handled, and it is what reads the screen. So
    /// nothing here waits: what takes time runs in a task of its own.
    pub(super) fn message(&mut self, message: Msg) {
        match message {
            Msg::Hook(hook) => self.hook(hook),
            Msg::Say { text, files, done, .. } if screen::asks_code(&self.screen.rows()) => {
                self.send_code(&text, &files, done);
            }
            Msg::Say { text, files, when, done } => {
                self.waiting.push(Pending { text, files, when, done, since: Instant::now() });
                self.deliver();
            }
            Msg::Changed(changed) => self.changed(changed),
            Msg::Ask { id, event, hook } => self.ask_phones(id, &event, hook),
            Msg::Run { command, value, done } => {
                self.command(&command, value.as_deref(), done);
            }
            // It is also a key, such as the one that leaves a list.
            Msg::Escape { done } => self.stop(By::Key, done),
            Msg::Output { item, done } => {
                let _ = done.send(self.output(&item));
            }
            Msg::Restore(blob) => self.restore(&blob),
            Msg::Shown => self.palette(),
            Msg::AskOver { ask, reply } => self.ask_over(ask, reply),
            Msg::AskAgain { old, card, from, event, hook } => {
                self.ask_again(&old, *card, from, &event, hook);
            }
            Msg::Typing(typed, stops, heard) => {
                // A stop came first, and waits for the keyboard.
                if stops != self.stops {
                    let _ = heard.send(false);
                    return;
                }
                self.later.retain(|later| later.id != typed.id);
                // A message that was never written down is forgotten in time.
                let old = now().saturating_sub(WRITES);
                let waits = |typed: &Typed| typed.id.is_some() && !typed.taken;
                self.reading.typed.retain(|typed| waits(typed) || typed.at > old);
                self.reading.typed.push(typed);
                self.submitted = now();
                self.keep();
                let _ = heard.send(true);
            }
            Msg::Unsent { serial, in_box, again } => self.unsent(serial, in_box, again),
            Msg::Queue(reply) => {
                self.follow();
                let _ = reply.send(self.what_waits());
            }
            Msg::Now(reply) => {
                let now = Now {
                    conversation: self.conversation_now(),
                    elsewhere: self.elsewhere(),
                    draft: self.draft(),
                    idle: self.working.is_none(),
                    stops: self.stops,
                };
                let _ = reply.send(now);
            }
            Msg::Sent { serial, command } => {
                self.halted = false;
                self.follow();
                let typed = self.reading.typed.iter_mut().find(|typed| typed.serial == serial);
                if command
                    && let Some(typed) = typed
                    && let Some(id) = &typed.id
                {
                    typed.taken = true;
                    self.cx.took(id);
                }
                self.keep();
            }
            Msg::Taking { halts } => {
                // A message that was being typed when Stop came has ended that.
                self.halted |= halts;
                self.taking = Some(Taking { halts, ..Taking::default() });
            }
            Msg::Took { back, rests } => {
                self.follow();
                self.took(back, rests);
                self.keep();
            }
            Msg::Catalog(catalog) => {
                self.catalog = catalog;
                self.palette();
            }
            Msg::PortsBefore(ports) => self.links.before(ports),
            Msg::Ports(ports) => {
                for port in self.links.found(&ports) {
                    self.cx.web_app(port, None);
                }
            }
        }
    }

    fn hook(&mut self, hook: Hook) {
        let Hook { of, id, event, about, reply } = hook;
        let name = event["hook_event_name"].as_str().unwrap_or_default();
        if let Some(pid) = event["kr_pid"].as_str().and_then(|pid| pid.parse().ok()) {
            let config = PathBuf::from(event["kr_config"].as_str().unwrap_or_default());
            // Before ours has said anything, one in a pane would be taken for it.
            if event["kr_panes_of"].is_string() && self.in_a_pane(pid, &config) {
                return behind::hook(&self.cx, pid, Hook { of, id, event, about, reply });
            }
            // Dropping the reply leaves it alone.
            if !self.takes(pid, config) {
                return;
            }
        }
        let agent = event["agent_id"].as_str().map(str::to_owned);
        if self.connected.is_none() {
            self.connected = Some(Instant::now());
            if self.silent {
                let text = "Claude Code is connected.".to_owned();
                self.cx.put("claude:connected", What::Note { text, bad: false });
            }
            self.palette();
        }
        if !self.asked_catalog
            && let Some(folder) = event["cwd"].as_str()
        {
            self.asked_catalog = true;
            self.ask_catalog(PathBuf::from(folder));
        }
        if agent.is_none() {
            if name == "SessionStart"
                && matches!(event["source"].as_str(), Some("startup" | "resume"))
            {
                self.folder = event["cwd"].as_str().map(str::to_owned);
            }
            if let Some(path) = event["transcript_path"].as_str() {
                self.open_transcript(Path::new(path), event["source"].as_str());
            }
            self.settings(&event);
        }
        // What the transcript says up to now comes before what this hook says.
        self.follow();
        let tool = event["tool_name"].as_str().unwrap_or_default();
        let inside = matches!(name, "PreToolUse" | "PostToolUse" | "PostToolUseFailure" | "Stop");
        if !self.turned && agent.is_none() && inside && self.reading.asked_at > 0 {
            // The turn began with the person's last message, before this main process did.
            let since = UNIX_EPOCH + Duration::from_millis(self.reading.asked_at);
            self.turned = true;
            self.made = Some(files_of_turn(&event, since));
        }
        match name {
            "SessionStart" => {
                // A Claude Code that starts, also on an old conversation, has nothing waiting.
                // What the one before it didn't take is held, so that the person can send it.
                if matches!(event["source"].as_str(), Some("startup" | "resume")) {
                    self.hold_waiting();
                    self.keep();
                }
                if event["source"] != "compact" {
                    self.halted = false;
                    self.rest(SessionState::Idle);
                }
            }
            // A command or a subagent in the background has ended, and Claude Code begins a turn
            // for that. After a stop nothing begins by itself: Claude reads of it with the next
            // message.
            "UserPromptSubmit"
                if self.halted
                    && event["prompt"]
                        .as_str()
                        .is_some_and(|prompt| NEWS.iter().any(|news| prompt.starts_with(news))) =>
            {
                self.stop(By::Itself, oneshot::channel().0);
            }
            // Also for a message that waits its turn, so an open ask stays.
            "UserPromptSubmit" => {
                self.turned = true;
                self.halted = false;
                // A turn of its own, which its end ends.
                self.summarising = false;
                // However soon this turn began after that one.
                let since = SystemTime::now().max(self.over + made::COARSE);
                self.made.get_or_insert_with(|| files_of_turn(&event, since));
                self.submitted = now();
                self.said.clear();
                self.live.new_turn();
                let (since, said) = (Instant::now(), self.reading.said);
                self.early = Some(Early { since, said, pieces: Vec::new() });
                self.work();
            }
            "MessageDisplay" if agent.is_none() => {
                if let Some(piece) = self.live.piece(&event) {
                    self.writes(piece);
                }
            }
            "PreToolUse" => {
                // A subagent may go on in the background after Claude Code has finished.
                if agent.is_none() {
                    self.work();
                }
                self.called(agent, tool, &event);
                if let Some(call) = event["tool_use_id"].as_str() {
                    self.began.insert(call.to_owned(), SystemTime::now());
                }
                if self.working.is_some() && !tools::hidden(tool) {
                    self.cx.line(tools::title(tool, &event["tool_input"]).0);
                }
                if matches!(tool, "Bash" | "PowerShell") && self.links.command_starts() {
                    self.look_at_ports(Msg::PortsBefore);
                }
            }
            "PostToolUse" | "PostToolUseFailure" => {
                self.note_for_files(tool, &event, name == "PostToolUse");
                let how = how_it_ended(tool, &event);
                let call = event["tool_use_id"].as_str().unwrap_or_default();
                self.settle_call(call, &agent, tool, &event["tool_input"], &how);
                if matches!(tool, "Bash" | "PowerShell") {
                    self.links.command_ran();
                }
            }
            "PermissionRequest" => self.ask(id, &event, reply),
            "Stop" => {
                // The transcript may not have it yet.
                self.wrote(event["last_assistant_message"].as_str().unwrap_or_default());
                // A Stop hook of the person's own may send Claude on, round after round, and each
                // "finished" rings the phones. So it has finished only once Claude Code writes down
                // that the turn ended. Where it says nothing about itself, nothing else would tell
                // if that line stayed away.
                // What this round asked about and what it was writing is over either way.
                self.settle_of(&None);
                for piece in self.live.stop() {
                    self.writes(piece);
                }
                self.stopping = self.reading.turn && (self.status().is_some() || self.runs());
                if !self.stopping {
                    self.turn_over(SessionState::Finished { at: now(), failed: false });
                }
            }
            "StopFailure" => {
                self.turn_over(SessionState::Finished { at: now(), failed: true });
                let message = event["last_assistant_message"].as_str().unwrap_or_default();
                self.cx.line(short(message, 120));
            }
            "Interrupt" => self.turn_over(SessionState::Idle),
            "SubagentStop" => self.settle_of(&agent),
            "SessionEnd" => {
                self.settle_all();
                self.turn_over(SessionState::Idle);
                // Left by the person, and not ended by a computer that goes down.
                if event["reason"] == "prompt_input_exit" {
                    self.cx.nothing_to_open();
                }
            }
            _ => {}
        }
        self.keep();
    }

    /// Notes a tool call, which a question may be about.
    pub(super) fn called(&mut self, agent: Option<String>, tool: &str, event: &Value) {
        let call = event["tool_use_id"].as_str().unwrap_or_default().to_owned();
        self.calls.push((agent, tool.to_owned(), event["tool_input"].clone(), call));
        if self.calls.len() > 64 {
            self.calls.remove(0);
        }
    }

    /// The model, effort and permission mode, which hooks carry.
    pub(super) fn settings(&mut self, event: &Value) {
        let mut changed = false;
        let news = [
            (event["model"].as_str(), &mut self.model),
            (event["effort"]["level"].as_str(), &mut self.effort),
        ];
        for (new, old) in news {
            if let Some(new) = new.filter(|new| !new.is_empty() && new != old) {
                new.clone_into(old);
                changed = true;
            }
        }
        if let Some(mode) = event["permission_mode"].as_str().filter(|mode| !mode.is_empty()) {
            changed |= self.set_mode(mode);
        }
        if changed {
            self.palette();
        }
    }

    /// Notes the permission mode. True if it is another one now.
    pub(super) fn set_mode(&mut self, mode: &str) -> bool {
        if mode == self.mode {
            return false;
        }
        if self.mode != "plan" && self.mode_since.elapsed() >= CHOSEN {
            self.chosen_mode.clone_from(&self.mode);
        }
        // Where two could be the mode that was on, a plan goes back to the one that asks more.
        if mode == "plan" {
            self.before_plan = stricter(&self.chosen_mode, &self.mode).to_owned();
        }
        mode.clone_into(&mut self.mode);
        self.mode_since = Instant::now();
        self.bypass |= mode == "bypassPermissions";
        true
    }

    /// A picker of the phone left `from` for `to`. What the footer showed on the way counts for
    /// nothing, and nor does what the hooks and the screen said of `to` before this.
    pub(super) fn picked_mode(&mut self, from: &str, to: String) {
        if from != "plan" {
            let chosen = if to == "plan" { from } else { &to };
            chosen.clone_into(&mut self.chosen_mode);
            if to == "plan" {
                from.clone_into(&mut self.before_plan);
            }
        }
        self.bypass |= to == "bypassPermissions";
        self.mode = to;
        self.mode_since = Instant::now();
    }

    fn ask_catalog(&self, folder: PathBuf) {
        // Looked at anew: what was seen first may have been our own `claude`, before it became
        // Claude Code.
        let program = system::program(self.program.pid).unwrap_or_else(|| self.program.clone());
        let me = self.me.clone();
        let mut config = self.moved.config.clone();
        if config.as_os_str().is_empty() {
            config = std::env::home_dir().unwrap_or_default().join(".claude");
        }
        tokio::spawn(async move {
            if let Some(catalog) = catalog::fetch(program, &folder, &config).await
                && let Some(me) = me.upgrade()
            {
                let _ = me.send(Msg::Catalog(catalog));
            }
        });
    }

    pub(super) fn work(&mut self) {
        self.stopped = false;
        if self.working.is_none() {
            let since = now();
            self.working = Some(since);
            self.cx.state(SessionState::Working { since });
            self.cx.line("");
            self.cx.can_queue(true);
            self.palette();
        }
    }

    pub(super) fn turn_over(&mut self, state: SessionState) {
        self.settle_of(&None);
        for piece in self.live.stop() {
            self.writes(piece);
        }
        self.began.clear();
        if let Some(made) = self.made.take() {
            let began = made.since.duration_since(UNIX_EPOCH).unwrap_or_default().as_millis();
            made::show(&self.cx, &format!("claude-{began}"), move || made);
            self.over = SystemTime::now();
        }
        let finished = matches!(state, SessionState::Finished { .. });
        self.rest(state);
        if finished {
            self.cx.line(first_words(&self.said));
        }
    }

    /// Shows a reply as far as it has come, once the message before it is there.
    fn writes(&mut self, piece: (String, What)) {
        self.look_for_said();
        match &mut self.early {
            Some(early) => early.pieces.push(piece),
            None => self.cx.put(piece.0, piece.1),
        }
    }

    /// The transcript has the message now, or it takes too long.
    fn look_for_said(&mut self) {
        let there = |early: &Early| self.reading.said > early.said;
        let over = |early: &mut Early| there(early) || early.since.elapsed() > SAID;
        for (id, what) in self.early.take_if(over).into_iter().flat_map(|early| early.pieces) {
            self.cx.put(id, what);
        }
    }

    fn wrote(&mut self, text: &str) {
        if !text.trim().is_empty() {
            text.clone_into(&mut self.said);
        }
        if let Some(made) = &mut self.made {
            made.reply.push_str(text);
            made.reply.push('\n');
        }
    }

    /// A command, or a script that an edit tool wrote, may have made the files that it names. What
    /// the edit tool wrote shows already.
    fn note_for_files(&mut self, tool: &str, event: &Value, worked: bool) {
        let began = event["tool_use_id"].as_str().and_then(|call| self.began.remove(call));
        let Some(made) = &mut self.made else { return };
        // One that ran while we were away for an update began at some time in the turn.
        let began = began.unwrap_or(made.since);
        let input = &event["tool_input"];
        let folder = event["cwd"].as_str().map_or_else(|| made.folder.clone(), PathBuf::from);
        let text = match tool {
            "Bash" | "PowerShell" => {
                if let Some(command) = input["command"].as_str() {
                    let named = made::in_command(command, Some(tool), &folder, began, &made.shown);
                    made.named.extend(named);
                }
                return;
            }
            // One that failed shows nothing, so a command may still make the file.
            "Write" if worked => &input["content"],
            "Edit" if worked => &input["new_string"],
            "NotebookEdit" if worked => &input["new_source"],
            _ => return,
        };
        let path = input["file_path"].as_str().or_else(|| input["notebook_path"].as_str());
        let Some(path) = path.map(PathBuf::from) else { return };
        if let Some(text) = text.as_str() {
            made.named.extend(made::in_text(&path, text, &folder, began));
        }
        made.shown.push(path);
    }

    fn rest(&mut self, state: SessionState) {
        self.working = None;
        self.stopping = false;
        self.cx.state(state);
        self.cx.line("");
        self.cx.can_queue(false);
        self.past = self.path.as_deref().map(past::conversations).unwrap_or_default();
        self.palette();
    }

    /// Something is half typed at the desk, as far as the keys tell.
    pub(super) fn draft(&self) -> bool {
        // Also once the window is closed: the line stays in Claude Code's prompt.
        self.cx.desk().typed > self.submitted
    }

    /// A question with a yes and a no is on the phones that no hook reported.
    pub(super) fn asks_yes_no(&self) -> bool {
        self.yes_no.as_ref().is_some_and(|(_, open)| !open.is_closed())
    }

    /// Why a message can't be typed now, if something stands in its way. Text and Enter would
    /// answer a dialog.
    pub(super) fn held(&mut self) -> Option<&'static str> {
        if let Some(why) = self.elsewhere() {
            Some(why)
        } else if self.card.up() {
            Some("Claude Code asks in the terminal. Answer that first.")
        } else if !self.asks.is_empty()
            // The desk may have answered since the last look.
            || self.asks_yes_no() && screen::dialog(&self.screen.rows()).is_some()
        {
            Some("Claude Code waits for your answer first.")
        } else {
            None
        }
    }

    /// Types the messages that wait, once Claude Code can take them: it has connected and its
    /// input line is there. It may still be starting, or ask something that only a person can
    /// answer.
    pub(super) fn deliver(&mut self) {
        self.keep_for_later();
        self.give_later();
        if self.waiting.is_empty() {
            return;
        }
        let connected = self.connected.is_some();
        let ready = screen::input(&self.screen.rows());
        if connected {
            if let Some(why) = self.held() {
                for pending in std::mem::take(&mut self.waiting) {
                    let _ = pending.done.send(no(Why::NotNow, why));
                }
                return;
            }
            if ready {
                for pending in std::mem::take(&mut self.waiting) {
                    let done = Some(pending.done);
                    self.type_message(pending.text, pending.files, pending.when, done);
                }
                return;
            }
        }
        let text = if ready {
            "Conversation can't reach this Claude Code. Type in the terminal."
        } else {
            "Claude Code is asking something in the terminal. Answer it, then send this again."
        };
        let (late, waiting): (Vec<_>, Vec<_>) = std::mem::take(&mut self.waiting)
            .into_iter()
            .partition(|pending| pending.since.elapsed() >= NOT_READY);
        self.waiting = waiting;
        for pending in late {
            let _ = pending.done.send(no(Why::NotNow, text));
        }
    }

    /// A message for the queue while Claude Code asks something: it has a row that says that it
    /// waits, and what comes after it waits behind it.
    fn keep_for_later(&mut self) {
        let asks = (self.working.is_some() || !self.asks.is_empty())
            && self.elsewhere().is_none()
            && self.held().is_some();
        // An app from before couldn't send it if a stop held it back.
        if self.waiting.is_empty() || !(asks || !self.later.is_empty()) || !self.cx.shows_held() {
            return;
        }
        let Some(conversation) = self.conversation() else { return };
        let queues = |pending: &mut Pending| pending.when == When::Queue;
        for pending in self.waiting.extract_if(.., queues).collect::<Vec<_>>() {
            let (at, serial) = (now(), held::serial());
            let id = format!("later-{at}-{serial}");
            let words = say::typed(&pending.text).trim().to_owned();
            let files = pending.files.iter().map(|path| file_ref(path)).collect();
            let send = json!({ "files": pending.files });
            let conversation = conversation.clone();
            let message =
                Queued { conversation, text: pending.text, files, send, ..Queued::default() };
            let row = message.row(true, false);
            self.cx.queue(&id, message);
            self.cx.put(id.clone(), row);
            let (id, files) = (Some(id), pending.files);
            self.later.push(Typed { serial, id, words, files, at, taken: false });
            let _ = pending.done.send(Got::Done);
        }
        self.keep();
    }

    /// Gives Claude Code the first of them once it has its answer.
    fn give_later(&mut self) {
        // One that was refused is the person's to send.
        let cx = &self.cx;
        self.later.retain(|typed| !typed.id.as_deref().is_some_and(|id| cx.is_held(id)));
        let Some(id) = self.later.first().and_then(|typed| typed.id.clone()) else { return };
        // After a restart the hook that asks may not be back yet.
        let asked = self.asking.values().any(|call| !self.reading.has_ended(call));
        let ready = self.connected.is_some() && screen::input(&self.screen.rows());
        if asked || !ready || self.held().is_some() {
            self.calm = None;
            return;
        }
        if self.calm.get_or_insert_with(Instant::now).elapsed() < CALM {
            return;
        }
        // It has the keyboard from here on, or what a phone sends now could come before it.
        if let Ok(turn) = Arc::clone(&self.keyboard).try_lock_owned() {
            self.send_later(&id, turn);
        }
    }

    /// Only the person sends these now.
    pub(super) fn hold_later(&mut self) {
        for id in std::mem::take(&mut self.later).into_iter().filter_map(|typed| typed.id) {
            self.cx.hold(&id);
        }
    }

    /// What still waits for Claude Code was never typed, and isn't now.
    pub(super) fn drop_waiting(&mut self, why: &str) {
        for pending in std::mem::take(&mut self.waiting) {
            let _ = pending.done.send(no(Why::NotNow, why));
        }
    }

    fn what_waits(&self) -> Waiting {
        let fresh = now().saturating_sub(10_000);
        let coming = self.reading.typed.iter().any(|typed| typed.at > fresh);
        let begun = self.taking.iter().flat_map(|taking| &taking.begun);
        let mut begun = begun.map(|(entry, _)| entry);
        let ids = begun.clone().map(|entry| entry.id.as_str());
        let mut ids = ids.chain(self.reading.waiting_rows());
        let keeps = self.conversation().is_some_and(|conversation| {
            ids.all(|id| self.cx.keeps(&conversation, id, self.reading.is_pictured(id)))
        });
        let begun = begun.next_back().and_then(|entry| match &entry.what {
            What::Said { text, .. } => Some(text.clone()),
            _ => None,
        });
        let rows = self.screen.rows();
        let in_view = screen::mode(&rows).is_some() && screen::panel(&rows).is_none();
        let works = match self.status() {
            Some(false) => false,
            _ if in_view => self.runs(),
            status => begun.is_some() || status == Some(true) && self.reading.turn,
        };
        let silent = !self.summarising && !say::turns(&rows);
        let idle = self.status() == Some(false) && screen::input(&rows);
        let rests = silent && (idle || in_view && !works && !half_typed(&rows));
        let just = self.rested.is_some_and(|at| at.elapsed() < AGAIN);
        let unasked = self.reading.unasked;
        let left = self.taking.as_ref().map_or(0, |taking| taking.left);
        let queued = self.reading.waiting();
        let halted = self.halted;
        Waiting { queued, coming, keeps, begun, left, unasked, works, rests, just, halted }
    }

    /// Whether Claude Code writes down that it is busy. It does that too while only a subagent
    /// works in the background.
    pub(super) fn status(&self) -> Option<bool> {
        let written = sessions::of(&self.moved.config, self.owner?)?.status?;
        Some(!matches!(written.as_str(), "idle" | "shell"))
    }

    /// Whether it says below its prompt that a turn runs. A subagent in the background is none.
    /// With a half line in the prompt it doesn't say so, and only what it writes down tells: a turn
    /// that nobody asked for always gets its end there. A person's that is stopped before the
    /// answer has none, and then work in the background keeps it busy too.
    pub(super) fn runs(&self) -> bool {
        let (rows, reading) = (self.screen.rows(), &self.reading);
        let open = reading.turn && !reading.answered;
        let sure = open && (reading.news || !reading.is_in_background());
        say::turns(&rows) || half_typed(&rows) && sure && self.status() == Some(true)
    }

    /// Stop is done.
    fn took(&mut self, back: Back, rests: bool) {
        let Some(taking) = self.taking.take() else { return };
        self.rested = rests.then(Instant::now);
        if rests {
            self.reading.turn = false;
            // What waited and began has ended that too.
            self.halted |= taking.halts;
        }
        let begun = taking.begun.into_iter().map(|(entry, _)| entry);
        if matches!(back, Back::Begun) {
            begun.for_each(|entry| self.put(entry));
            return taking.popped.iter().for_each(|id| self.taken_at_desk(id));
        }
        for id in taking.popped.into_iter().chain(begun.map(|entry| entry.id)) {
            match back {
                Back::Held => self.cx.hold(&id),
                _ => self.taken_at_desk(&id),
            }
        }
    }

    /// What Claude Code calls the conversation that it is in, as its last hook said.
    pub(super) fn conversation(&self) -> Option<String> {
        Some(self.path.as_deref()?.file_stem()?.to_str()?.to_owned())
    }

    /// So that a phone can open it again after a restart of the computer.
    fn goes_on(&self) {
        // One that has left may still read its last lines while the next one runs.
        if !system::alive(self.program.pid) {
            return;
        }
        let plain = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'-';
        if let Some(conversation) = self.conversation().filter(|id| id.bytes().all(plain)) {
            let opens = format!("--resume {conversation}");
            self.cx.goes_on_in(self.folder.as_deref(), "claude", "Claude Code", &opens);
        }
    }

    /// The same, unless Claude Code writes down another: it may have gone there while the main
    /// process was away, and no hook says so until the next message.
    fn conversation_now(&self) -> Option<String> {
        let written = self.owner.and_then(|pid| sessions::of(&self.moved.config, pid));
        let written = written.and_then(|written| written.session_id);
        self.conversation().filter(|ours| written.is_none_or(|written| written == *ours))
    }

    /// A message was typed and not taken, unless the transcript has it after all.
    /// `again`: nothing of it was typed, because the next question came just before it.
    fn unsent(&mut self, serial: u64, in_box: bool, again: bool) {
        self.follow();
        let Some(at) = self.reading.typed.iter().position(|typed| typed.serial == serial) else {
            return;
        };
        let typed = self.reading.typed.remove(at);
        if again && !self.halted {
            self.later.insert(0, typed);
            return self.keep();
        }
        self.keep();
        let Some(id) = typed.id else { return };
        if in_box {
            let text = "This wasn't sent. It may still be in the box at the computer.".to_owned();
            self.cx.put(id, What::Note { text, bad: true });
        } else {
            self.cx.hold(&id);
        }
    }

    /// A message that waited went back into the box at the desk, where the person has it.
    fn taken_at_desk(&mut self, id: &str) {
        let waits = self.conversation().map(|conversation| self.cx.queued(&conversation));
        if waits.is_some_and(|waits| waits.iter().any(|queued| queued == id)) {
            let text = "Taken back at the computer.".to_owned();
            self.cx.put(id, What::Note { text, bad: false });
        }
    }

    /// Claude Code is gone: a held message that was sent and never written down is held again.
    pub(super) fn hold_unsent(&mut self) {
        self.hold_later();
        for typed in std::mem::take(&mut self.reading.typed) {
            if let Some(id) = typed.id {
                self.cx.hold(&id);
            }
        }
    }

    /// Claude Code is gone, and its queue with it.
    pub(super) fn hold_waiting(&mut self) {
        self.hold_later();
        let conversation = self.conversation().unwrap_or_default();
        for (id, words) in self.reading.forget_waiting(now()) {
            let pictured = self.reading.is_pictured(&id);
            let lost = pictured && !self.cx.keeps(&conversation, &id, true);
            // A picture alone leaves nothing to send.
            if !lost || !words.is_empty() {
                self.cx.hold(&id);
            }
            if lost {
                let text = "The picture of this message was only at the computer, and is gone.";
                let what = What::Note { text: text.to_owned(), bad: true };
                self.cx.put(if words.is_empty() { id } else { format!("lost:{id}") }, what);
            }
        }
    }

    /// `done`: hears whether Claude Code took the message from its prompt.
    pub(super) fn type_message(
        &mut self,
        text: String,
        files: Vec<String>,
        when: When,
        done: Option<Done>,
    ) {
        let stops = self.stops;
        let (cx, keyboard) = (self.cx.clone(), Arc::clone(&self.keyboard));
        let (screen, me) = (self.screen.clone(), self.me.clone());
        tokio::spawn(async move {
            let _turn = keyboard.lock().await;
            let got = match held::now_of(&me).await {
                Some(now) if now.stops != stops => no(Why::NotNow, UNTAKEN),
                Some(Now { elsewhere: Some(why), .. }) => no(Why::NotNow, why),
                Some(now) => {
                    let what = (text.as_str(), files.as_slice());
                    let at_once = when == When::Now && !now.idle;
                    say::got(held::type_told(&cx, &screen, &me, None, what, &now, at_once).await)
                }
                None => no(Why::Gone, "Claude Code isn't there any more."),
            };
            if let Some(done) = done {
                let _ = done.send(got);
            }
        });
    }

    /// Follows the transcript that the hooks name now.
    fn open_transcript(&mut self, path: &Path, source: Option<&str>) {
        if self.path.as_deref() == Some(path) {
            return;
        }
        if self.path.is_some() {
            let text = match source {
                Some("clear") => "New conversation.",
                _ => "Another conversation, from here on.",
            };
            let what = What::Note { text: text.to_owned(), bad: false };
            self.cx.put(format!("switch:{}", now()), what);
        }
        self.load(path.to_owned(), 0, false);
    }

    /// Reads a transcript from the start of its end. Lines before `shown` have their items already.
    /// `knows`: which messages weren't written down then is known.
    fn load(&mut self, path: PathBuf, shown: u64, knows: bool) {
        let length = std::fs::metadata(&path).map_or(0, |file| file.len());
        // A conversation that is opened anew is read back until there is enough to scroll
        // through: pictures and large results make a few entries of many bytes.
        let mut back = TAIL;
        let (mut entries, end, whole) = loop {
            let start = lines::start_of(&path, length.saturating_sub(back));
            let (entries, end) = self.read_from(&path, start, shown);
            if shown > 0 || start == 0 || back >= FURTHEST || entries.len() >= HISTORY {
                break (entries, end, start == 0);
            }
            back *= 4;
        };
        let left_out = shown == 0 && (!whole || entries.len() > HISTORY);
        let mut entries = entries.split_off(entries.len().saturating_sub(HISTORY));
        self.path = Some(path);
        self.keep_ids(&mut entries, shown > 0 && knows);
        // One without a message yet can't be opened again.
        match whole && !self.reading.talked {
            true => self.cx.nothing_to_open(),
            false => self.goes_on(),
        }
        // Read from the start, the conversation may be there already, or only its newest part: from
        // before a restart or an update. What is older than the first item that is there would be
        // added after the newest. After a restart the rest is read from where it was left, and all of
        // it is new, though some of it changes items that are there, such as the list of tasks.
        let first = match shown {
            0 => entries.iter().position(|entry| self.cx.has(&entry.id)),
            _ => None,
        };
        if left_out && first.is_none() {
            let conversation = self.conversation().unwrap_or_default();
            let at = entries.first().map_or_else(now, |entry| entry.at);
            self.cx.put_at(format!("older:{conversation}"), older_elsewhere(), at);
        }
        for entry in entries.into_iter().skip(first.unwrap_or(0)) {
            self.put(entry);
        }
        self.left_the_queue();
        // The desk may have answered while the main process was away, and then the hook asks again.
        self.look_for_started();
        self.read = end;
        self.keep();
    }

    /// Messages that were shown while they were written keep the id that they got then.
    fn keep_ids(&mut self, entries: &mut [Entry], restarted: bool) {
        if restarted {
            // After a restart only those that weren't written down when the main process stopped:
            // an earlier reply may have had the same words.
            for entry in entries {
                if let What::Wrote { text, .. } = &entry.what
                    && let Some(id) = self.live.taken(text)
                {
                    entry.id = id;
                }
            }
            return;
        }
        // A conversation that is read from its end again: by their words, the newest first, as of
        // two the older one may be gone. A record that has a row of its own stays with that.
        let mut streamed: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (text, id) in self.cx.written("live:") {
            streamed.entry(text).or_default().push(id);
        }
        for entry in entries.iter_mut().rev() {
            if let What::Wrote { text, .. } = &entry.what
                && !self.cx.has(&entry.id)
                && let Some(id) = streamed.get_mut(text).and_then(Vec::pop)
            {
                entry.id = id;
            }
        }
    }

    /// What the lines from `start` on make, and where they end.
    fn read_from(&mut self, path: &Path, start: u64, shown: u64) -> (Vec<Entry>, u64) {
        let before = std::mem::take(&mut self.reading);
        self.reading.carry(before);
        // Where Claude Code keeps its plans, beside its conversations.
        let config = path.ancestors().nth(3);
        self.reading.plans = config.map(|config| config.join("plans")).unwrap_or_default();
        self.outputs.clear();
        let mut entries: Vec<Entry> = Vec::new();
        let mut places: BTreeMap<String, usize> = BTreeMap::new();
        let mut place = start;
        loop {
            // A piece at a time, so that the whole of it is never in memory.
            let (lines, end) = lines::after(path, place, 2 * TAIL);
            if end == place {
                return (entries, end);
            }
            for (at, line) in lines {
                let read = self.reading.line(at, &line);
                // What left the queue before the saved place has its row already.
                if at < shown {
                    self.reading.popped.clear();
                }
                for entry in read {
                    self.reading.talked |= is_message(&entry.what);
                    if at < shown {
                        if let Some(output) = entry.output_at {
                            self.outputs.insert(entry.id, output);
                        }
                    } else if let Some(&known) = places.get(&entry.id)
                        && !taken_after_waiting(&entries[known], &entry)
                    {
                        entries[known] = entry;
                    } else {
                        if let Some(waited) = places.get(&entry.id).copied() {
                            entries.remove(waited);
                            places.values_mut().filter(|at| **at > waited).for_each(|at| *at -= 1);
                        }
                        places.insert(entry.id.clone(), entries.len());
                        entries.push(entry);
                    }
                }
            }
            place = end;
        }
    }

    /// The new lines of the transcript.
    pub(super) fn follow(&mut self) {
        let Some(path) = &self.path else { return };
        let (lines, end) = lines::after(path, self.read, 2 * TAIL);
        if end == self.read {
            return;
        }
        for (place, line) in lines {
            for mut entry in self.reading.line(place, &line) {
                if let What::Wrote { text, .. } = &entry.what {
                    self.wrote(text);
                    if let Some(id) = self.live.taken(text) {
                        // This is all of it, so what is held of it has less.
                        if let Some(early) = &mut self.early {
                            early.pieces.retain(|(piece, _)| *piece != id);
                        }
                        entry.id = id;
                    }
                }
                self.stopped |= matches!(&entry.what, What::Note { text, .. } if text == STOPPED);
                self.put(entry);
            }
            self.look_for_said();
            // At once: what the next line begins is another turn. An error of the service ends
            // one too, and `StopFailure` says that.
            match self.reading.round {
                Some(Round::Over) if self.stopping => {
                    let done = SessionState::Finished { at: now(), failed: false };
                    self.turn_over(if self.stopped { SessionState::Idle } else { done });
                }
                Some(Round::SentOn) => self.stopping = false,
                _ => {}
            }
        }
        self.left_the_queue();
        self.read = end;
        self.look_for_started();
        self.keep();
    }

    /// The transcript says at once that a tool runs, and no hook does.
    fn look_for_started(&mut self) {
        let started = std::mem::take(&mut self.reading.started);
        self.settle_started(&started);
    }

    /// The same where the conversation itself isn't followed. Nothing else of it is shown.
    pub(super) fn follow_calls(&mut self) {
        let Some(path) = &self.path else { return };
        let (lines, end) = lines::after(path, self.read, 2 * TAIL);
        self.read = end;
        for (place, line) in lines {
            let _ = self.reading.line(place, &line);
        }
        self.look_for_started();
    }

    /// What went from the queue back into the box: Stop's to hold, or the person's at the desk.
    fn left_the_queue(&mut self) {
        for id in std::mem::take(&mut self.reading.popped) {
            match &mut self.taking {
                Some(taking) => taking.popped.push(id),
                None => self.taken_at_desk(&id),
            }
        }
    }

    /// A button types this command now.
    pub(super) fn presses(&mut self, command: &str) {
        let name = command.split_whitespace().next().unwrap_or_default();
        self.pressed.push((name.to_owned(), now()));
    }

    /// The command of a button did not go in after all.
    pub(super) fn not_pressed(&mut self, command: &str) {
        let name = command.split_whitespace().next().unwrap_or_default();
        if let Some(at) = self.pressed.iter().rposition(|(pressed, _)| pressed == name) {
            self.pressed.remove(at);
        }
    }

    /// True for a command that a button typed. Claude Code writes it down as the person's own
    /// words, which it isn't.
    fn of_a_button(&mut self, text: &str, written: u64) -> bool {
        self.pressed.retain(|(_, at)| now().saturating_sub(*at) < WRITES);
        let name = text.split_whitespace().next().unwrap_or_default();
        // Not one that an earlier part of the conversation holds.
        let found =
            self.pressed.iter().position(|(command, at)| command == name && written + 5000 >= *at);
        found.map(|found| self.pressed.remove(found)).is_some()
    }

    /// While Stop is under way, a message that leaves the queue waits here for what becomes of it.
    /// Anything that Claude Code writes after such a message says that its turn ran.
    fn set_aside(&mut self, entry: Entry) -> Option<Entry> {
        let Some(mut taking) = self.taking.take() else { return Some(entry) };
        let conversation = self.conversation().unwrap_or_default();
        let known = taking.begun.iter().position(|(begun, _)| begun.id == entry.id);
        let left = match (&entry.what, known) {
            (What::Said { queued: false, .. }, Some(known)) => {
                taking.begun[known].1 = true;
                None
            }
            (What::Said { queued: false, .. }, None)
                if self.cx.queued(&conversation).contains(&entry.id) =>
            {
                taking.begun.push((entry, false));
                taking.left += 1;
                None
            }
            _ => {
                let begun = std::mem::take(&mut taking.begun);
                let (ran, begun) = begun.into_iter().partition(|(_, written)| *written);
                taking.begun = begun;
                let ran: Vec<(Entry, bool)> = ran;
                ran.into_iter().for_each(|(entry, _)| self.put(entry));
                Some(entry)
            }
        };
        self.taking = Some(taking);
        left
    }

    fn put(&mut self, entry: Entry) {
        if let What::Said { text, .. } = &entry.what
            && self.of_a_button(text, entry.at)
        {
            return;
        }
        let Some(entry) = self.set_aside(entry) else { return };
        let mut what = entry.what;
        if is_message(&what) {
            self.goes_on();
        }
        match &what {
            // An old record: this message is out of Claude Code again.
            What::Said { queued: false, .. } if self.cx.is_held(&entry.id) => return,
            // Its row may be further on than what is read again: held, sent or deleted.
            What::Said { queued: true, .. } if self.cx.has(&entry.id) => return,
            What::Said { text, queued: true, .. } => {
                if let Some(conversation) = self.conversation() {
                    // A phone's own words and files, where Claude Code writes a file as its path.
                    let (text, paths) = entry.phone.unwrap_or_else(|| (text.clone(), Vec::new()));
                    let files = paths.iter().map(|path| file_ref(path)).collect();
                    let send = json!({ "files": paths });
                    let message = Queued { conversation, text, files, send, ..Queued::default() };
                    what = message.row(true, false);
                    self.cx.queue(&entry.id, message);
                }
            }
            // What a phone sent waited: its row says what the phone sent, with its files.
            What::Said { queued: false, .. }
                if self.reading.is_ours(&entry.id) && self.cx.took(&entry.id) =>
            {
                return;
            }
            _ => {}
        }
        if let Some(place) = entry.output_at {
            self.outputs.insert(entry.id.clone(), place);
        }
        let at = if entry.at == 0 { now() } else { entry.at };
        self.cx.put_at(entry.id, what, at);
    }

    pub(super) fn keep(&self) {
        let kept = Kept {
            transcript: self.path.clone(),
            read: self.read,
            folder: self.folder.clone(),
            submitted: self.submitted,
            began: self.reading.began,
            owner: self.owner,
            viewer: self.moved.viewer,
            config: self.moved.config.clone(),
            model: self.model.clone(),
            effort: self.effort.clone(),
            mode: self.mode.clone(),
            bypass: self.bypass,
            unwritten: Some(self.live.unwritten()),
            typed: self.reading.typed.clone(),
            later: self.later.clone(),
            rows: self.reading.rows.clone(),
            ours: self.reading.ours_waiting(),
            halted: self.halted,
            before_plan: self.before_plan.clone(),
            yes_no: self.yes_no_id.clone(),
            card: self.card.kept(),
            asked: self.asked_calls(),
            stopping: self.stopping,
        };
        *self.kept.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = kept;
    }

    fn restore(&mut self, blob: &[u8]) {
        let Ok(kept) = serde_json::from_slice::<Kept>(blob) else { return };
        self.connected = kept.transcript.is_some().then(Instant::now);
        self.submitted = kept.submitted;
        self.folder = kept.folder;
        self.owner = kept.owner;
        self.moved.viewer = kept.viewer;
        self.moved.config = kept.config;
        self.model = kept.model;
        self.effort = kept.effort;
        self.mode = kept.mode;
        self.bypass = kept.bypass;
        self.reading.began = kept.began;
        self.reading.typed = kept.typed;
        // Claude Code may have taken one just before the last main process ended, too late to be
        // saved. Then it is in what is read now.
        self.reading.typed.extend(kept.later.iter().cloned());
        for typed in &mut self.reading.typed {
            // The numbers of the last main process mean other messages in this one.
            typed.serial = held::serial();
        }
        self.reading.rows = kept.rows;
        self.reading.ours = kept.ours;
        self.halted = kept.halted;
        self.stopping = kept.stopping;
        let knows = kept.unwritten.is_some();
        self.live.restore(kept.unwritten.unwrap_or_default());
        self.before_plan = kept.before_plan;
        self.yes_no_id = kept.yes_no;
        self.card.restore(kept.card);
        self.asking = kept.asked;
        if let Some(path) = kept.transcript {
            self.load(path, kept.read, knows);
            let typed = &mut self.reading.typed;
            let waits = |later: &Typed| typed.iter().any(|typed| typed.id == later.id);
            self.later = kept.later.into_iter().filter(waits).collect();
            typed.retain(|typed| self.later.iter().all(|later| later.id != typed.id));
            // Its hooks may have run out while no kr was there to see it.
            if self.stopping && !self.reading.turn {
                self.turn_over(SessionState::Finished { at: now(), failed: false });
            }
            self.past = self.path.as_deref().map(past::conversations).unwrap_or_default();
            self.palette();
            // Until the next message no hook would say where it runs, and the buttons for the
            // model and the effort need that.
            if let Some(folder) = self.cx.info().map(|info| info.folder)
                && !folder.is_empty()
            {
                self.asked_catalog = true;
                self.ask_catalog(PathBuf::from(folder));
            }
        }
    }

    /// The whole output of a run, from the transcript.
    fn output(&self, item: &str) -> Got {
        let found = self.path.as_deref().zip(self.outputs.get(item)).and_then(|(path, &place)| {
            let (lines, _) = lines::after(path, place, 1);
            let record: Value = serde_json::from_str(&lines.first()?.1).ok()?;
            let blocks = record["message"]["content"].as_array()?;
            let result = blocks.iter().find(|block| block["tool_use_id"] == item)?;
            Some(end_of(&tools::result_text(&result["content"]), OUTPUT).0)
        });
        match found {
            Some(text) => Got::Text { text },
            None => no(Why::Gone, "That output isn't there any more."),
        }
    }
}

/// A turn's record of its files, empty, begun at `since` in the folder that the hook names.
fn files_of_turn(event: &Value, since: SystemTime) -> made::Turn {
    made::Turn {
        folder: event["cwd"].as_str().unwrap_or_default().into(),
        since,
        reply: String::new(),
        named: Vec::new(),
        shown: Vec::new(),
    }
}

/// What a call that has run says about the question before it.
pub(super) fn how_it_ended(tool: &str, event: &Value) -> String {
    match tool {
        "AskUserQuestion" => tools::answers(&event["tool_response"]),
        "ExitPlanMode" => "Approved".to_owned(),
        _ => "Allowed".to_owned(),
    }
}
