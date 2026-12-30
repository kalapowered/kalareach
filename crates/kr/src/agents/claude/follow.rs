// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The task that follows one Claude Code process for as long as it runs: its hooks and its
//! transcript, and from them the conversation and the state.

use super::asking::Open;
use super::catalog::{self, Catalog};
use super::lines;
use super::links::Links;
use super::live::{self, Live};
use super::moved::Moved;
use super::text::{end_of, first_words, short};
use super::transcript::{Entry, Reading, STOPPED, Typed};
use super::{Screen, held, past, say, screen, tools};
use crate::agents::made;
use crate::agents::no;
use crate::agents::terminal_card::TerminalCard;
use crate::hub::{Cx, Done, Hook, HookReply, Queued, now};
use crate::link::file_ref;
use crate::system::{self, Program};
use kr_wire::{Ask, Got, PickChoice, SessionState, What, When, Why};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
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
// A little over `links::LATER`, so that each look at rest finds the ports due.
const REST: Duration = Duration::from_millis(5100);
/// A Claude Code that has just started is timed: it may wait for a key, or never say anything.
const SETTLING: Duration = Duration::from_secs(20);
/// A mode that stayed this long was chosen. Shift+Tab goes through others on its way round.
const CHOSEN: Duration = Duration::from_secs(2);
/// How much of the end of a long transcript is read when it is opened.
const TAIL: u64 = 4 * 1024 * 1024;
/// How far back a conversation that is opened anew is read, at most.
const FURTHEST: u64 = 16 * TAIL;
/// How many items of an earlier conversation are shown.
const HISTORY: usize = 1000;
/// The most of one run's output that a phone gets.
const OUTPUT: usize = 512 * 1024;
/// How long a message waits for Claude Code to connect before it fails.
const NOT_READY: Duration = Duration::from_secs(20);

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
    /// What a phone sends now, told before it is typed.
    Typing(Typed, oneshot::Sender<()>),
    /// Claude Code didn't take it. A held message is held again, unless its words may still be in
    /// the box at the desk.
    Unsent {
        serial: u64,
        in_box: bool,
    },
    /// What waits in Claude Code's queue, as far as the transcript says by now.
    Queue(oneshot::Sender<Waiting>),
    /// Claude Code took the held command that was sent. It writes some down under another name,
    /// such as /review as /code-review, so its row may hear nothing else.
    Sent {
        serial: u64,
    },
    /// Stop takes what waits back into the box from now on, or is done with it: `cleared` if it
    /// emptied the box of those words.
    Taking,
    Took {
        cleared: bool,
    },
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
    /// The card of a plan says what follows it, so it has to read the same after a restart.
    before_plan: String,
    /// What waits for an answer without a hook: under the same id after a restart, so that no
    /// phone rings twice for it.
    #[serde(default)]
    trust: Option<String>,
    #[serde(default)]
    card: Option<(u64, String)>,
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
    read: u64,
    pub(super) reading: Reading,
    /// Where the whole output of a run is in the transcript.
    outputs: BTreeMap<String, u64>,
    /// Tool calls of hooks, for the ones that aren't in this transcript: subagent, name, input, id.
    pub(super) calls: Vec<(Option<String>, String, Value, String)>,
    live: Live,
    pub(super) asks: BTreeMap<String, Open>,
    /// Says to the question about the folder's trust that it was answered at the terminal.
    pub(super) trust: Option<oneshot::Sender<()>>,
    /// The id of that question, also after a restart, until it is answered.
    pub(super) trust_id: Option<String>,
    /// Whatever else waits for a key and that nothing tells.
    pub(super) card: TerminalCard,
    /// Conversation has said that no hook came.
    pub(super) silent: bool,
    /// Since when a hook has arrived, so that this Claude Code is connected.
    pub(super) connected: Option<Instant>,
    waiting: Vec<Pending>,
    pub(super) working: Option<u64>,
    /// The person stopped this turn. A Claude Code from before the `Interrupt` hook says so only
    /// in its transcript.
    pub(super) stopped: bool,
    /// What the turn has written and run so far, for the files that it made.
    made: Option<made::Turn>,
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
    /// Since when Claude Code has written itself down as idle, while we take it for working.
    pub(super) resting_since: Option<Instant>,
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
    /// While Stop takes the queue back: the items that have left it for the box.
    taking: Option<Vec<String>>,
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
            read: 0,
            reading: Reading::default(),
            outputs: BTreeMap::new(),
            calls: Vec::new(),
            live: Live::default(),
            asks: BTreeMap::new(),
            trust: None,
            trust_id: None,
            card: TerminalCard::default(),
            silent: false,
            connected: None,
            waiting: Vec::new(),
            working: None,
            stopped: false,
            made: None,
            turned: false,
            over: UNIX_EPOCH,
            said: String::new(),
            pressed: Vec::new(),
            submitted: 0,
            resting_since: None,
            model: String::new(),
            effort: String::new(),
            mode: String::new(),
            before_plan: String::new(),
            chosen_mode: String::new(),
            mode_since: Instant::now(),
            summarising: false,
            taking: None,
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
            && self.resting_since.is_none()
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
                    let asked = (self.trust_id.clone(), self.card.kept());
                    self.follow();
                    self.look_for_dialog();
                    self.deliver();
                    looks = looks.wrapping_add(1);
                    // At rest every look counts.
                    let rests = !busy && self.can_rest();
                    if (rests || looks.is_multiple_of(WATCH)) && !self.watch() {
                        break;
                    }
                    // No hook says so: these have to be kept when they change.
                    if (self.trust_id.clone(), self.card.kept()) != asked {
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
            Msg::Escape { done } => self.stop(done),
            Msg::Output { item, done } => {
                let _ = done.send(self.output(&item));
            }
            Msg::Restore(blob) => self.restore(&blob),
            Msg::Shown => self.palette(),
            Msg::AskOver { ask, reply } => self.ask_over(ask, reply),
            Msg::AskAgain { old, card, from, event, hook } => {
                self.ask_again(&old, *card, from, &event, hook);
            }
            Msg::Typing(typed, heard) => {
                // A message that was never written down is forgotten in time.
                let old = now().saturating_sub(WRITES);
                self.reading.typed.retain(|typed| typed.id.is_some() || typed.at > old);
                self.reading.typed.push(typed);
                let _ = heard.send(());
            }
            Msg::Unsent { serial, in_box } => self.unsent(serial, in_box),
            Msg::Queue(reply) => {
                self.follow();
                let fresh = now().saturating_sub(10_000);
                let coming = self.reading.typed.iter().any(|typed| typed.at > fresh);
                let keeps = self.conversation().is_some_and(|conversation| {
                    let mut rows = self.reading.waiting_rows();
                    rows.all(|(id, pictured)| self.cx.keeps(&conversation, id, pictured))
                });
                let _ = reply.send(Waiting { queued: self.reading.waiting(), coming, keeps });
            }
            Msg::Sent { serial } => {
                self.follow();
                let typed = self.reading.typed.iter().find(|typed| typed.serial == serial);
                if let Some(id) = typed.and_then(|typed| typed.id.as_deref()) {
                    self.cx.took(id);
                }
            }
            Msg::Taking => self.taking = Some(Vec::new()),
            Msg::Took { cleared } => {
                self.follow();
                for id in self.taking.take().unwrap_or_default() {
                    if cleared {
                        self.cx.hold(&id);
                    } else {
                        self.taken_at_desk(&id);
                    }
                }
            }
            Msg::Catalog(catalog) => {
                self.catalog = catalog;
                self.palette();
            }
            Msg::PortsBefore(ports) => self.links.before(ports),
            Msg::Ports(ports) => {
                for (id, what) in self.links.found(&ports) {
                    self.cx.put(id, what);
                }
            }
        }
    }

    fn hook(&mut self, hook: Hook) {
        let Hook { id, event, reply, .. } = hook;
        let name = event["hook_event_name"].as_str().unwrap_or_default();
        if let Some(pid) = event["kr_pid"].as_str().and_then(|pid| pid.parse().ok()) {
            let config = PathBuf::from(event["kr_config"].as_str().unwrap_or_default());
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
                    for id in self.reading.forget_waiting(now()) {
                        self.cx.hold(&id);
                    }
                    self.keep();
                }
                if event["source"] != "compact" {
                    self.rest(SessionState::Idle);
                }
            }
            // Also for a message that waits its turn, so an open ask stays.
            "UserPromptSubmit" => {
                self.turned = true;
                // A turn of its own, which its end ends.
                self.summarising = false;
                // However soon this turn began after that one.
                let since = SystemTime::now().max(self.over + made::COARSE);
                self.made.get_or_insert_with(|| files_of_turn(&event, since));
                self.submitted = now();
                self.said.clear();
                self.live.new_turn();
                self.work();
            }
            "MessageDisplay" if agent.is_none() => {
                if let Some((id, what)) = self.live.piece(&event) {
                    self.cx.put(id, what);
                }
            }
            "PreToolUse" => {
                // A subagent may go on in the background after Claude Code has finished.
                if agent.is_none() {
                    self.work();
                }
                self.called(agent, tool, &event);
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
                self.turn_over(SessionState::Finished { at: now(), failed: false });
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
        for (id, what) in self.live.stop() {
            self.cx.put(id, what);
        }
        if let Some(made) = self.made.take() {
            let began = made.since.duration_since(UNIX_EPOCH).unwrap_or_default().as_millis();
            made::show(&self.cx, &format!("claude-{began}"), made);
            self.over = SystemTime::now();
        }
        let finished = matches!(state, SessionState::Finished { .. });
        self.rest(state);
        if finished {
            self.cx.line(first_words(&self.said));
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

    /// A command may have made files. What an edit tool wrote shows already.
    fn note_for_files(&mut self, tool: &str, event: &Value, worked: bool) {
        let Some(made) = &mut self.made else { return };
        let input = &event["tool_input"];
        match tool {
            "Bash" | "PowerShell" => {
                if let Some(command) = input["command"].as_str() {
                    let folder = event["cwd"].as_str().map(PathBuf::from);
                    let folder = folder.unwrap_or_else(|| made.folder.clone());
                    made.ran.push((command.to_owned(), folder));
                }
            }
            // One that failed shows nothing, so a command may still make the file.
            "Write" | "Edit" | "NotebookEdit" if worked => {
                let path = input["file_path"].as_str().or_else(|| input["notebook_path"].as_str());
                made.shown.extend(path.map(PathBuf::from));
            }
            _ => {}
        }
    }

    fn rest(&mut self, state: SessionState) {
        self.working = None;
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

    /// Why a message can't be typed now, if something stands in its way. Text and Enter would
    /// answer a dialog.
    pub(super) fn held(&mut self) -> Option<&'static str> {
        if let Some(why) = self.elsewhere() {
            Some(why)
        } else if self.card.up() {
            Some("Claude Code asks in the terminal. Answer that first.")
        } else if !self.asks.is_empty() {
            Some("Claude Code waits for your answer first.")
        } else {
            None
        }
    }

    /// Types the messages that wait, once Claude Code can take them: it has connected and its
    /// input line is there. It may still be starting, or ask something that only a person can
    /// answer.
    pub(super) fn deliver(&mut self) {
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

    /// Claude Code is gone, so what still waits for it was never typed.
    pub(super) fn drop_waiting(&mut self) {
        for pending in std::mem::take(&mut self.waiting) {
            let text = "Claude Code was closed before it took this.";
            let _ = pending.done.send(no(Why::NotNow, text));
        }
    }

    /// What Claude Code calls the conversation that it is in.
    pub(super) fn conversation(&self) -> Option<String> {
        Some(self.path.as_deref()?.file_stem()?.to_str()?.to_owned())
    }

    /// A message was typed and not taken, unless the transcript has it after all.
    fn unsent(&mut self, serial: u64, in_box: bool) {
        self.follow();
        let Some(at) = self.reading.typed.iter().position(|typed| typed.serial == serial) else {
            return;
        };
        let Some(id) = self.reading.typed.remove(at).id else { return };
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
        for typed in std::mem::take(&mut self.reading.typed) {
            if let Some(id) = typed.id {
                self.cx.hold(&id);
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
        let now_too = when == When::Now && self.working.is_some();
        let (draft, idle) = (self.draft(), self.working.is_none());
        self.submitted = now();
        let (cx, keyboard) = (self.cx.clone(), Arc::clone(&self.keyboard));
        let (screen, me) = (self.screen.clone(), self.me.clone());
        tokio::spawn(async move {
            let _turn = keyboard.lock().await;
            let what = (text.as_str(), files.as_slice());
            let said = held::type_told(&cx, &screen, &me, None, what, (draft, idle, now_too)).await;
            if let Some(done) = done {
                let _ = done.send(say::got(said));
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
        let (mut entries, end) = loop {
            let start = lines::start_of(&path, length.saturating_sub(back));
            let (entries, end) = self.read_from(&path, start, shown);
            if shown > 0 || start == 0 || back >= FURTHEST || entries.len() >= HISTORY {
                break (entries, end);
            }
            back *= 4;
        };
        let mut entries = entries.split_off(entries.len().saturating_sub(HISTORY));
        self.path = Some(path);
        self.keep_ids(&mut entries, shown > 0 && knows);
        // Read from the start, the conversation may be there already, or only its newest part: from
        // before a restart or an update. What is older than the first item that is there would be
        // added after the newest. After a restart the rest is read from where it was left, and all of
        // it is new, though some of it changes items that are there, such as the list of tasks.
        let first = match shown {
            0 => entries.iter().position(|entry| self.cx.has(&entry.id)),
            _ => None,
        };
        for entry in entries.into_iter().skip(first.unwrap_or(0)) {
            self.put(entry);
        }
        self.left_the_queue();
        self.reading.started.clear();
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
                        entry.id = id;
                    }
                }
                self.stopped |= matches!(&entry.what, What::Note { text, .. } if text == STOPPED);
                self.put(entry);
            }
        }
        self.left_the_queue();
        self.read = end;
        let started = std::mem::take(&mut self.reading.started);
        self.settle_started(&started);
        self.keep();
    }

    /// What went from the queue back into the box: Stop's to hold, or the person's at the desk.
    fn left_the_queue(&mut self) {
        for id in std::mem::take(&mut self.reading.popped) {
            match &mut self.taking {
                Some(taken) => taken.push(id),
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

    fn put(&mut self, entry: Entry) {
        if let What::Said { text, .. } = &entry.what
            && self.of_a_button(text, entry.at)
        {
            return;
        }
        let mut what = entry.what;
        match &what {
            // Its row may be further on than what is read again: held, sent or deleted.
            What::Said { queued: true, .. } if self.cx.has(&entry.id) => return,
            What::Said { text, queued: true, .. } => {
                if let Some(conversation) = self.conversation() {
                    // A phone's own words and files, where Claude Code writes a file as its path.
                    let (text, paths) = entry.phone.unwrap_or_else(|| (text.clone(), Vec::new()));
                    let files = paths.iter().map(|path| file_ref(path)).collect();
                    let send = json!({ "files": paths });
                    let message = Queued { conversation, text, files, send };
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

    fn keep(&self) {
        let kept = Kept {
            transcript: self.path.clone(),
            read: self.read,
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
            before_plan: self.before_plan.clone(),
            trust: self.trust_id.clone(),
            card: self.card.kept(),
        };
        *self.kept.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = kept;
    }

    fn restore(&mut self, blob: &[u8]) {
        let Ok(kept) = serde_json::from_slice::<Kept>(blob) else { return };
        self.connected = kept.transcript.is_some().then(Instant::now);
        self.submitted = kept.submitted;
        self.owner = kept.owner;
        self.moved.viewer = kept.viewer;
        self.moved.config = kept.config;
        self.model = kept.model;
        self.effort = kept.effort;
        self.mode = kept.mode;
        self.bypass = kept.bypass;
        self.reading.began = kept.began;
        let knows = kept.unwritten.is_some();
        self.live.restore(kept.unwritten.unwrap_or_default());
        self.before_plan = kept.before_plan;
        self.trust_id = kept.trust;
        self.card.restore(kept.card);
        if let Some(path) = kept.transcript {
            self.load(path, kept.read, knows);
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
        ran: Vec::new(),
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
