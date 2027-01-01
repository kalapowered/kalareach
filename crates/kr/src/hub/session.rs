// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! One task per session. It follows the holder's output, knows which program is in front, and owns
//! the modules that turn that program into a conversation and a palette.

use super::list::Agent;
use super::password::{self, Asker, Question};
use super::waits::{self, Waits};
use super::{AskTicket, Hub, Queued, Times, attach, bounds, plugin, ran, row, stash};
use crate::change::Files;
use crate::hold::{self, Client, Desk, News};
use crate::hub::call::no;
use crate::hub::front::{Front, for_program};
use crate::hub::screen::now::{Now, keep_half, next};
use crate::hub::screen::text;
use crate::hub::shell::{Reader, SHELL_LINES, STUCK, Told, Unstarted, is_line};
use crate::hub::terminal_card::Keys;
use crate::hub::typing::type_in;
use crate::paths;
use crate::plugins::apps;
use crate::plugins::{self, Plugin, module};
use crate::shells::aliases::Alias;
use crate::shells::{Marks, Shell, Split};
use crate::system::{self, Program};
use crate::term::{Mark, Marked, View, key_bytes};
use kr_hold::holder::{WINDOW_DUE, stops};
use kr_plugin_api::Wish;
use kr_plugin_api::manifest::Where;
use kr_vt::{asks_secret, names_secret};
use kr_wire::{
    Ask, AskWhat, Got, InstalledApp, Item, PaletteCommand, ScreenText, Secret, Session,
    SessionKind, SessionState, Spot, TermSize, What, When, Why,
};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::runtime::Handle;
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::time::{Instant, sleep_until, timeout};

/// How often to look at a program beside the prompt.
const BESIDE: Duration = Duration::from_secs(2);
/// After a mark or a pause in the output, this long until it looks which program is in front.
const LOOK: Duration = Duration::from_millis(80);
/// Output after this long without any means that something new may have started.
const PAUSE: Duration = Duration::from_millis(400);
/// What it knows is saved when the output pauses this long, and at least this often when it doesn't,
/// but never more often than the gap, because a snapshot of a long scrollback costs something.
const QUIET: Duration = Duration::from_secs(1);
const UNSAVED: Duration = Duration::from_secs(20);
const GAP: Duration = Duration::from_secs(3);
/// And this, when a plugin or what became of a message asks for it.
const ASKED: Duration = Duration::from_millis(250);
/// Phones hear that something happened in a session at most this often.
const ACTIVE: u64 = 5000;
/// A window's session goes this long after the window, if nothing runs in it.
const LEAVE: Duration = Duration::from_secs(30);
/// Longer for one that no window has opened yet: a computer that has just started can be slow to
/// open it, and then it would find its session gone.
const UNOPENED: Duration = Duration::from_secs(60);
/// And again after this long, if something else still ran in it.
const LEAVE_AGAIN: Duration = Duration::from_secs(600);
/// And after this long, once its `kr open` was ended: the prompt behind it is not new by then.
const LEAVE_BEHIND: Duration = Duration::from_secs(12);
/// How long a prompt of a shell that says nothing of its commands is too new to tell that it rests,
/// in milliseconds: what follows it may still be on its way.
const NEW_PROMPT: u64 = 10_000;
/// A command that ran longer than this is "finished" until somebody has looked.
const FINISHED: Duration = Duration::from_secs(5);
/// A command that ran longer than this may have had a person answer what it asked.
const ANSWERING: Duration = Duration::from_secs(2);
/// A line that was sent while a plain command ran and arrives this soon after it ended was waiting
/// for the prompt like any other.
const ON_THE_WAY: Duration = Duration::from_secs(2);
/// A shell without our marks has its prompt when it has been quiet this long.
const PROMPT: Duration = Duration::from_millis(1500);
/// How long a program that starts slowly may take to come to the front.
const SLOW_DUE: Duration = Duration::from_secs(15);
/// What is on the screen has stood there this long when a person answers it.
const SEEN: Duration = Duration::from_millis(700);
/// A shell with our marks has printed one by now, also one that is slow to start.
const OVERDUE: Duration = Duration::from_secs(6);
/// How long a window that was asked for may still take, after the session has started without it.
const LATE: Duration = Duration::from_secs(8);
/// The same in the first minutes after somebody has logged in to a Mac, which then opens all that
/// was open before. The terminal app may only be starting, and its folder must still be there then.
const LATE_AFTER_LOGIN: Duration = Duration::from_secs(30);
const LOGIN: Duration = Duration::from_secs(180);
/// A computer that goes down ends an agent long before us at times.
const GOES_DOWN: Duration = Duration::from_secs(30);
/// macOS takes no longer line.
const LONGEST_PASSWORD: usize = 1000;

/// What reaches a session's task.
pub enum Mail {
    /// For the program that was in front when the person did this. Another one never gets it.
    ToFront {
        /// Whose words these are: the phone's id, or nothing for `kr`.
        by: String,
        front: u64,
        times: Times,
        act: Act,
        done: Done,
    },
    /// The whole output of a run.
    Output {
        item: String,
        done: Done,
    },
    /// What a phone draws when it opens the terminal: an offset, and escape sequences.
    Snapshot(usize, oneshot::Sender<(u64, TermSize, Vec<u8>)>),
    Hook(Hook),
    /// What a plugin's module leaves to the host, for the process that it follows.
    Plainly {
        program: hold::Program,
        wish: Wish,
        read: Instant,
        done: Done,
    },
    /// A plugin has something new to keep, and waits to hear that it is kept.
    Saves(oneshot::Sender<bool>),
    /// The plugin for this process wants it to be shown in another way.
    Shows {
        program: hold::Program,
    },
    /// The list of installed programs changed.
    Apps,
    /// The next step of a cursor on its way in the program with this number.
    Step {
        program: u32,
    },
    /// What the session's shell calls its aliases, when it has just started.
    /// From the shell named first.
    Aliases {
        shell: String,
        inner: bool,
        aliases: Vec<Alias>,
    },
    Close {
        done: Done,
    },
    /// What became of a line that is typed into the program in front while a command runs. `read`
    /// is nothing while that has neither read it nor left it.
    Tried {
        id: String,
        told: Told,
    },
    /// Save now, the main process is about to end. It hears whether that worked.
    Save(oneshot::Sender<bool>),
}

pub type Done = oneshot::Sender<Got>;

/// What a person does with the program in front.
pub enum Act {
    Say { text: String, files: Vec<String>, when: When },
    Run { command: String, value: Option<String> },
    Press { keys: Vec<String> },
    MoveCursor { to: Spot },
    Scroll { rows: i32 },
    Password { prompt: u64, text: Secret },
}

impl Act {
    /// Whether this stops what is in front, by a key.
    pub fn stops(&self) -> bool {
        match self {
            Act::Press { keys } => keys == &["ctrl+c"],
            Act::Run { command, .. } => is_stop(command),
            _ => false,
        }
    }
}

/// Whether this button presses the key that stops what is in front.
pub(super) fn is_stop(command: &str) -> bool {
    command == "shell/stop" || command == "screen/stop"
}

/// An agent's hook command (`kr hook <agent>`) passed this on and waits.
pub struct Hook {
    /// Whose it is: the word behind `kr hook`.
    pub of: String,
    /// Made by the hook process and never used again: the id for an ask. It is the same when the
    /// hook connects again after the main process restarted.
    pub id: String,
    /// The JSON that the agent gave the hook.
    pub event: serde_json::Value,
    /// What the hook says of itself, if its plugin has rules for that.
    pub about: Option<kr_plugin_api::Hook>,
    /// What the hook prints for the agent. Drop it to print nothing, which means "carry on as if I
    /// weren't here".
    pub reply: HookReply,
}

/// The way back to a waiting hook.
pub struct HookReply(oneshot::Sender<(serde_json::Value, oneshot::Sender<()>)>);

/// The hook's side of a [`HookReply`]: what to print, and where to say that it was printed.
pub type Printing = oneshot::Receiver<(serde_json::Value, oneshot::Sender<()>)>;

impl HookReply {
    pub fn new() -> (HookReply, Printing) {
        let (send, receive) = oneshot::channel();
        (HookReply(send), receive)
    }

    /// Gives the hook what to print. True once it has printed it, so the program has it. Nothing
    /// where the hook went away with it, which may have printed it.
    pub async fn print(self, value: serde_json::Value) -> Option<bool> {
        let (printed, done) = oneshot::channel();
        match self.0.send((value, printed)) {
            Ok(()) => done.await.ok().map(|()| true),
            Err(_) => Some(false),
        }
    }

    /// Ends when the hook process is gone, for example because the person answered at the desk.
    pub async fn gone(&mut self) {
        self.0.closed().await;
    }
}

/// What the module for the program in front can do to its session.
#[derive(Clone)]
pub struct Cx {
    pub(super) hub: Arc<Hub>,
    pub(super) session: String,
    pub(super) hold: Client,
    /// The program in front that what is typed now is meant for. None for the shell.
    to: Option<hold::Program>,
    /// When the request came in that is being done now.
    pub(super) read: Option<Instant>,
    /// Nothing is typed for it from then on, because whoever asked has been told that it failed.
    by: Option<Instant>,
    /// The one way for what is on the screen: what one program still had to send mustn't come after
    /// the next one's.
    screens: Arc<text::Sender>,
    /// Held while the holder is told which messages are on their way.
    pub(super) keeps: Arc<tokio::sync::Mutex<()>>,
    /// A program was left to be started again, once the shell is back.
    reopen: Arc<Mutex<Option<plugin::Reopen>>>,
}

impl Cx {
    pub(super) fn new(hub: Arc<Hub>, session: String, hold: Client) -> Cx {
        let (screens, keeps, reopen) = (Arc::default(), Arc::default(), Arc::default());
        Cx { hub, session, hold, to: None, read: None, by: None, screens, keeps, reopen }
    }

    /// The same for something that nobody has asked for just now.
    pub(super) fn for_nobody(&self) -> Cx {
        Cx { to: None, read: None, by: None, ..self.clone() }
    }

    /// Shows the text of the screen to the phones. `of`: the process whose screen it is, or 0 for
    /// the shell's. Nothing goes out for one that isn't in front any more.
    pub fn show_screen(&self, of: u32, screen: ScreenText) {
        self.screens.send(self, of, screen);
    }

    /// Whose screen is shown from now on. What another one still had to show stays out.
    fn screen_is_of(&self, of: u32) {
        self.screens.belongs_to(of);
    }

    /// The first program that the command line names that runs now.
    pub(super) fn typed_word(&self) -> Option<String> {
        let word =
            |live: &mut super::Live| live.starts.split_whitespace().next().map(str::to_owned);
        self.hub.live(&self.session, word).flatten()
    }

    /// Tells the task that follows the session, from where nobody can wait for that.
    pub(super) fn mail_later(&self, runtime: &Handle, mail: Mail) {
        if let Some(sender) = self.hub.mail_of(&self.session) {
            runtime.spawn(async move { sender.send(mail).await });
        }
    }

    /// Puts a line under the screen that a phone shows, if it shows one.
    pub fn say_on_screen(&self, text: &str) {
        if let Some(mut screen) = self.hub.screen(&self.session) {
            screen.status = text.to_owned();
            self.screen(screen);
        }
    }

    pub(super) fn reopen_at_prompt(&self, reopen: plugin::Reopen) {
        let before = self.reopens().replace(reopen);
        // It may have an answer for a person, for which nothing may be locked.
        drop(before);
    }

    pub(super) fn forget_reopen(&self) {
        let before = self.reopens().take();
        drop(before);
    }

    /// What is to be started at this prompt, and what goes with the wish of the person who waits for
    /// that.
    fn take_reopen(&self) -> Option<(Cx, plugin::Reopen)> {
        // By itself, because the next look may need a lock of its own.
        let reopen = self.reopens().take()?;
        let (read, by) = reopen.due()?;
        Some((Cx { read: Some(read), by: Some(by), ..self.clone() }, reopen))
    }

    fn reopens(&self) -> MutexGuard<'_, Option<plugin::Reopen>> {
        self.reopen.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn session(&self) -> &str {
        &self.session
    }

    /// Comes back to the cursor that is on its way in `program`, once more has been drawn.
    pub fn step_later(&self, after: Duration, program: u32) {
        if let Some(mail) = self.hub.mail_of(&self.session) {
            tokio::spawn(async move {
                tokio::time::sleep(after).await;
                let _ = mail.send(Mail::Step { program }).await;
            });
        }
    }

    /// A phone shows the session now.
    pub fn looked_at(&self) -> bool {
        !self.hub.lookers(&self.session).is_empty()
    }

    /// Rings for all who wait on it when a phone comes to look.
    pub fn arrived(&self) -> Arc<Notify> {
        self.hub.arrived(&self.session)
    }

    /// The program in front is an agent, in a conversation that its command opens again when these
    /// words follow it. After a restart of the computer a phone offers that. It is forgotten when
    /// the agent leaves.
    ///
    /// `folder`: where the agent is, if that isn't where the shell is. `left`: it has ended already,
    /// so this is kept only for as long as that may be the computer that goes down.
    pub fn goes_on_in(&self, folder: Option<&str>, app: &str, name: &str, opens: &str, left: bool) {
        self.hub.update(&self.session, |live| {
            // Another one is there by now.
            if left && live.agent.as_ref().is_some_and(|agent| !agent.left) {
                return;
            }
            live.untouched = false;
            let typed = live.starts.clone();
            live.agent = Some(Agent {
                app: app.to_owned(),
                name: name.to_owned(),
                opens: opens.to_owned(),
                typed,
                folder: folder.map_or_else(|| live.info.folder.clone(), str::to_owned),
                left,
                ..Agent::default()
            });
        });
    }

    /// The person has left the agent, or begun a conversation without a message, which can't be
    /// opened again. `left`: as for [`Self::goes_on_in`].
    pub fn nothing_to_open(&self, left: bool) {
        self.hub.update(&self.session, |live| {
            // Another one is there by now.
            live.agent.take_if(|agent| !agent.stopped && (agent.left || !left));
        });
    }

    /// Nothing is to open again, unless this is the computer that goes down.
    fn agent_left(&self) {
        let left = self.hub.live(&self.session, |live| {
            let agent = live.agent.as_mut().filter(|agent| !agent.stopped);
            agent.map(|agent| agent.left = true).is_some()
        });
        if left == Some(true) {
            self.forget_left(&Handle::current());
        }
    }

    pub(super) fn forget_left(&self, runtime: &Handle) {
        let (hub, session) = (self.hub.clone(), self.session.clone());
        runtime.spawn(async move {
            tokio::time::sleep(GOES_DOWN).await;
            hub.update(&session, |live| {
                live.agent.take_if(|agent| agent.left);
            });
        });
    }

    /// The agent that a restart of the computer ended here.
    pub fn stopped_agent(&self) -> Option<Agent> {
        self.hub.live(&self.session, |live| live.agent.clone())?.filter(|agent| agent.stopped)
    }

    pub fn info(&self) -> Option<Session> {
        self.hub.session(&self.session)
    }

    /// Adds an item to the conversation, or replaces the one with this id where it stands.
    pub fn put(&self, id: impl Into<String>, what: What) {
        self.put_at(id, what, now());
    }

    /// The same for something that happened at another time than now.
    pub fn put_at(&self, id: impl Into<String>, what: What, at: u64) {
        let item = Item { id: id.into(), rev: 0, place: 0, at, what, from: None };
        self.hub.put(&self.session, item);
    }

    /// The row of an ask, which phones call something else from now on.
    pub fn names_ask(&self, before: &str, now: &str) {
        let session = &self.session;
        self.hub.talk(session, |talk| ((), talk.names_ask(session, before, now)));
    }

    /// Whether the conversation holds an item of this id.
    pub fn has(&self, id: &str) -> bool {
        self.hub.has_item(&self.session, id)
    }

    /// Remembers a message of a phone's that waits its turn, for as long as its row says so.
    pub fn queue(&self, id: &str, message: Queued) {
        self.hub.talk(&self.session, |talk| (talk.queue(id, message), None));
    }

    /// What happens to a message now is so for the next main process too, however soon that comes.
    /// Else it could go out after a Stop, or come back after it was deleted.
    pub fn saves_soon(&self) {
        self.hub.live(&self.session, |live| live.soon = true);
    }

    /// It didn't get to the agent after all.
    pub fn forget(&self, id: &str) {
        self.saves_soon();
        self.hub.talk(&self.session, |talk| (talk.forget(id), None));
    }

    /// The messages whose rows say that they wait their turn in this conversation.
    pub fn queued(&self, conversation: &str) -> Vec<String> {
        // Only a look: the session's task asks at every turn, and `talk` would wake it for that.
        let queued = self.hub.live(&self.session, |live| live.talk.queued(conversation));
        queued.unwrap_or_default()
    }

    /// Whether a stop may hold messages back: the phones can show them.
    pub fn shows_held(&self) -> bool {
        self.hub.shows_held()
    }

    pub fn is_held(&self, id: &str) -> bool {
        self.hub.talk(&self.session, |talk| (talk.is_held(id), None)) == Some(true)
    }

    /// A stop holds this message back, and only a person sends it now.
    pub fn hold(&self, id: &str) {
        self.saves_soon();
        let session = &self.session;
        self.hub.talk(session, |talk| ((), talk.hold(session, id)));
    }

    /// Nobody brings this message to its program any more, nor says that the program has it. If it
    /// surely didn't go out, it is the person's to send. Else they have to look first, so its row
    /// keeps the words and offers nothing.
    pub fn gives_back(&self, id: &str) {
        if !self.waiting(id).is_some_and(|message| message.sent) {
            return self.hold(id);
        }
        self.saves_soon();
        self.took(id);
        let text = "This message may not have arrived. Look before you send it again.";
        self.put(format!("unsure-{id}"), What::Note { text: text.to_owned(), bad: true });
    }

    /// "Send" on a held message: what to send, if nobody has been first and it was written for
    /// this conversation.
    pub fn claim(&self, id: &str, conversation: &str) -> Result<Queued, Got> {
        let session = &self.session;
        let claimed = self.hub.talk(session, |talk| match talk.claim(session, id, conversation) {
            Ok((message, event)) => (Ok(message), Some(event)),
            Err(why) => (Err(why), None),
        });
        claimed
            .unwrap_or(Err("That message isn't waiting any more."))
            .map_err(|why| no(Why::NothingThere, why))
    }

    /// The agent has taken this message. False if it isn't one that a phone's row holds, and then
    /// the agent's own words go in.
    pub fn took(&self, id: &str) -> bool {
        let session = &self.session;
        let took = self.hub.talk(session, |talk| talk.took(session, id, now())) == Some(true);
        if took {
            self.hub.list.notify_one();
        }
        took
    }

    /// "Delete" on a held message, which needs no agent.
    fn delete_held(&self, id: &str) -> bool {
        self.saves_soon();
        let session = &self.session;
        let deleted = self.hub.talk(session, |talk| {
            let event = talk.delete_held(session, id);
            (event.is_some(), event)
        });
        deleted == Some(true)
    }

    /// Who is at the desk, and when they last typed there.
    pub fn desk(&self) -> Desk {
        self.hub.desk(&self.session).unwrap_or_default()
    }

    pub fn state(&self, state: SessionState) {
        self.hub.update(&self.session, |live| {
            // A program's module that has just started has nothing to report, which is no news
            // about what finished before the main process was replaced, and nobody has seen.
            let unseen = matches!(live.state, SessionState::Finished { .. });
            if live.taken_over && unseen && state == SessionState::Idle {
                return;
            }
            live.state = match (live.state, state) {
                // It goes on with a turn, and tells only that. The person saw since when.
                (SessionState::Working { since: before }, SessionState::Working { since })
                    if live.taken_over =>
                {
                    SessionState::Working { since: before.min(since) }
                }
                _ => state,
            };
            live.taken_over = false;
        });
    }

    /// One line about what it is doing now.
    pub fn line(&self, line: impl Into<String>) {
        let line = line.into();
        self.hub.update(&self.session, |live| live.line = line);
    }

    /// Its buttons, as many as a phone takes.
    pub fn commands(&self, commands: Vec<PaletteCommand>) {
        let commands = bounds::buttons(commands);
        self.hub.update(&self.session, |live| live.info.commands = commands);
    }

    pub fn can_queue(&self, can_queue: bool) {
        self.hub.update(&self.session, |live| live.info.can_queue = can_queue);
    }

    /// The program in front takes attached files that a message doesn't name.
    pub fn takes_files(&self, takes: bool) {
        self.hub.update(&self.session, |live| live.info.takes_files = takes);
    }

    /// How Conversation shows the session.
    pub fn kind(&self, kind: SessionKind) {
        self.hub.kind(&self.session, kind);
    }

    /// The text of a full-screen program as it is now.
    pub fn screen(&self, screen: ScreenText) {
        self.hub.put_screen(&self.session, screen);
    }

    /// The programs that are installed here.
    pub fn apps(&self) -> Vec<InstalledApp> {
        self.hub.apps()
    }

    /// The person's aliases, for the list of what a new session can start with.
    pub fn offer_aliases(&self, aliases: Vec<Alias>) {
        self.hub.set_aliases(aliases);
    }

    /// Asks the person. `id` must never have been used before.
    pub fn ask(&self, id: impl Into<String>, app_name: &str, what: AskWhat) -> AskTicket {
        self.ask_change(id, app_name, what, &Files::default())
    }

    /// Asks the person about a change to these files.
    pub fn ask_change(
        &self,
        id: impl Into<String>,
        app_name: &str,
        what: AskWhat,
        files: &Files,
    ) -> AskTicket {
        let mut ask = self.change_ask(app_name, what, files, None);
        ask.id = id.into();
        self.put_ask(ask)
    }

    /// Puts it in front of the person on their phones.
    pub fn put_ask(&self, ask: Ask) -> AskTicket {
        self.hub.ask(ask)
    }

    /// What waited before the last start under this id is over, or something else asks now.
    pub fn not_asked_again(&self, id: &str) {
        self.hub.not_asked_again(&self.session, id);
    }

    /// The ask about a change to these files as a phone will show it, still without an id.
    /// `folder`: where the program works, if that may be elsewhere than its shell.
    pub fn change_ask(
        &self,
        app_name: &str,
        what: AskWhat,
        files: &Files,
        folder: Option<&str>,
    ) -> Ask {
        self.hub.change_ask(&self.session, app_name, what, files, folder)
    }

    /// Types these bytes into the terminal, once. What is meant for a program in front goes to
    /// that program only, as [`Cx::type_to`] does it.
    pub async fn type_in(&self, bytes: &[u8]) -> Result<bool, hold::Closed> {
        match self.to {
            Some(program) => self.type_to(program, bytes).await,
            None if !stops(bytes) && (self.stopped() || self.is_late()) => Ok(false),
            None => self.hold.type_in(bytes).await.map(|()| true),
        }
    }

    /// The same, but only if nobody has typed since the desk was so, there or in a phone's Terminal:
    /// theirs would stand in front of this, or Ctrl-C be meant for it. `reads`: and only while the
    /// terminal reads like this.
    pub async fn type_alone(
        &self,
        since: &Desk,
        reads: Option<hold::Reads>,
        bytes: &[u8],
    ) -> Result<hold::TypedIf, hold::Closed> {
        if self.stopped() {
            return Ok(hold::TypedIf::Refused { failed: "stops".into() });
        }
        let until = Instant::now() + TAKES;
        let until = self.by.map_or(until, |by| by.min(until));
        let (keys, stops) = (Some(since.keys), Some(since.stops));
        let only_if = hold::If { program: self.to, keys, stops, reads, ..hold::If::default() };
        match self.hold.type_if(&only_if, bytes, until).await? {
            // A session that an earlier version holds: remove this once none of those is open.
            hold::TypedIf::Unsupported => Ok(match self.type_in(bytes).await? {
                true => hold::TypedIf::Done,
                false => hold::TypedIf::Part { failed: "program".into(), read: None },
            }),
            typed => Ok(typed),
        }
    }

    /// How often what runs has been stopped, for what is to be typed only if it isn't once more.
    /// Nothing if a phone has stopped it since that was asked for.
    async fn stops_so_far(&self) -> Result<Option<u64>, hold::Closed> {
        // Counted before the look: a phone's Stop is said first and typed then, so one that the look
        // misses comes on top of these.
        let stops = self.hold.info().await?.desk.stops;
        Ok((!self.stopped()).then_some(stops))
    }

    /// Whoever asked for this has been told by now that it failed.
    pub fn is_late(&self) -> bool {
        self.by.is_some_and(|by| by <= Instant::now())
    }

    /// When that is.
    pub fn by(&self) -> Option<Instant> {
        self.by
    }

    /// Whether a phone has stopped what runs since this was asked for.
    fn stopped(&self) -> bool {
        self.read.is_some_and(|read| self.stopped_since(read))
    }

    /// Whether a phone has stopped what runs after this was asked for.
    pub(super) fn stopped_since(&self, read: Instant) -> bool {
        let stopped = self.hub.live(&self.session, |live| live.stopped).flatten();
        stopped.is_some_and(|stopped| stopped > read)
    }

    /// Whether a phone has just stopped what runs, and the session's task has not heard of it yet.
    pub fn stops_now(&self) -> bool {
        self.hub.live(&self.session, |live| live.phone_stopped).unwrap_or(true)
    }

    /// The program that this types into, where that isn't the session's own shell.
    pub fn program(&self) -> Option<u32> {
        self.to.map(|program| program.pid)
    }

    /// Tells the task that follows the session.
    pub async fn mail(&self, mail: Mail) {
        if let Some(sender) = self.hub.mail_of(&self.session) {
            let _ = sender.send(mail).await;
        }
    }

    /// The message of a phone's that the row of this id holds, waiting or held back.
    pub fn waiting(&self, id: &str) -> Option<Queued> {
        self.hub.live(&self.session, |live| live.talk.message(id)).flatten()
    }

    /// Whether the terminal keeps what is typed until a line ends. Also true where no look can be
    /// taken.
    pub async fn line_mode(&self) -> bool {
        self.hold.info().await.map_or(true, |info| system::line_mode(&info.tty))
    }

    /// Whether a shell reads key by key at this moment, as its line editor does: not while it runs
    /// something or draws its prompt. Also false where somebody has typed and the session's task has
    /// not heard of it yet.
    pub async fn edits(&self) -> bool {
        let Ok(info) = self.hold.info().await else { return false };
        let typed = self.hub.live(&self.session, |live| live.phone_keys || live.phone_stopped);
        if typed != Some(false) || info.desk.typed > self.desk().typed {
            return false;
        }
        let shell = info.front == 0 || info.front == info.shell || plugins::runs_shell(info.front);
        shell && (cfg!(windows) || !system::line_mode(&info.tty))
    }

    /// Types these bytes for one program, and only while it is the one that reads: false once it
    /// isn't, and then nothing of them is left for what comes after it.
    pub async fn type_to(
        &self,
        program: hold::Program,
        bytes: &[u8],
    ) -> Result<bool, hold::Closed> {
        // The holder looks at the number only.
        if hold::started(program.pid).unwrap_or_default() != program.started {
            return Ok(false);
        }
        let program = program.pid;
        // Ctrl-C and its like are acted on at once, whatever is still unread, and are nothing that
        // a shell runs. The holder's way would keep them behind what waits, and drop them with it.
        if !stops(bytes) {
            let Some(stops) = self.stops_so_far().await? else { return Ok(false) };
            match self.hold.type_to(program, stops, bytes).await? {
                hold::Typed::Read => return Ok(true),
                hold::Typed::Gone | hold::Typed::Untouched | hold::Typed::Part => return Ok(false),
                // A session that an earlier version holds: it can't look, so we do, below.
                hold::Typed::Unsupported => {}
            }
        }
        // A moment before. A program that runs may still be behind the shell, after Ctrl+Z for one.
        let front = self.hold.info().await?.front;
        if front != program && system::program(front).is_none_or(|now| now.pid != program) {
            return Ok(false);
        }
        self.hold.type_in(bytes).await.map(|()| true)
    }

    /// How often a program was given a key or a line from below a conversation.
    pub fn typed_below(&self) -> u64 {
        self.hub.live(&self.session, |live| live.typed_below).unwrap_or_default()
    }

    /// The program in front is given another one now, which may answer what a card shows.
    pub fn types_below(&self) {
        self.hub.live(&self.session, |live| live.typed_below += 1);
    }

    /// The same for the answer to a question, but only if nothing has been printed since this offset,
    /// which may be another question, and nobody has typed since they had typed so often, which may
    /// be its answer.
    pub async fn type_answer(
        &self,
        pid: u32,
        printed: u64,
        typed: Keys,
        bytes: &[u8],
    ) -> Result<hold::TypedIf, hold::Closed> {
        let Some(started) = hold::started(pid) else {
            return Ok(hold::TypedIf::Refused { failed: "program".into() });
        };
        let program = hold::Program { pid, started };
        if !stops(bytes)
            && let Some(stops) = self.stops_so_far().await?
        {
            let (program, printed) = (Some(program), Some(printed));
            let (keys, stops) = (Some(typed.terminal), Some(stops));
            let only_if = hold::If { program, printed, keys, stops, reads: None };
            if self.typed_below() != typed.below {
                return Ok(hold::TypedIf::Refused { failed: "keys".into() });
            }
            let typed = self.hold.type_if(&only_if, bytes, Instant::now() + TAKES).await?;
            // Unsupported: a session that an earlier version holds.
            if typed != hold::TypedIf::Unsupported {
                return Ok(typed);
            }
        }
        Ok(match self.type_to(program, bytes).await? {
            true => hold::TypedIf::Done,
            false => hold::TypedIf::Refused { failed: "program".into() },
        })
    }

    /// Types a line for a program that reads now, and says what came of it. What it leaves alone for
    /// this long is taken back. The shell may be at its prompt by now, where a line needs its word
    /// that nothing else stands there, so without a question it gets one only as what it runs would.
    pub async fn offer(
        &self,
        reader: Reader,
        bytes: &[u8],
        within: Duration,
    ) -> Result<hold::Typed, hold::Closed> {
        let Some(stops) = self.stops_so_far().await? else { return Ok(hold::Typed::Untouched) };
        let lines = reader.shell && !reader.may_ask;
        self.hold.type_within(reader.program, stops, bytes, within, lines).await
    }

    /// Types the answer to what a program asked, if the terminal takes it now.
    pub fn answer(&self, bytes: &[u8]) {
        self.hold.answer(bytes);
    }
}

/// How long a program may take to read what is typed for it.
const TAKES: Duration = Duration::from_secs(5);

/// How often it is tried to note that a session's first line is typed now, and how long after the
/// last time.
const NOTES: u8 = 5;
const NOTE_AGAIN: Duration = Duration::from_secs(1);

/// A shell that has read for so long without its line editor does without it.
const UNEDITED: Duration = Duration::from_secs(5);
/// And one that has told of no prompt for so long never does.
const NO_PROMPT: Duration = Duration::from_secs(30);

/// The emulator's answer to a program that asks what terminal this is.
const WHAT_WE_ARE: &[u8] = b"\x1b[?6c";

/// The program that this line starts first, if it takes seconds until it takes words. What comes behind
/// another command may never start, and that one reads until then.
fn slow(line: &Split) -> Option<Arc<Plugin>> {
    plugins::slow(line.commands.first()?.command())
}

fn take_out(replies: &mut Vec<u8>, answer: &[u8]) {
    while let Some(at) = replies.windows(answer.len()).position(|bytes| bytes == answer) {
        replies.drain(at..at + answer.len());
    }
}

/// The command that runs now, from the shell's marks.
struct Running {
    line: String,
    since: Instant,
    /// An agent or a full-screen program ran in it, so it ends without anything to report.
    interactive: bool,
    /// Its program read by itself what a person typed. Words that come too late for that aren't the
    /// shell's.
    read: bool,
    /// The number of what was in front when it started. That one and each later one mean this line.
    front: u64,
    /// When it did, in milliseconds.
    began: u64,
    /// What `plain` was then, for the lines that were still on their way.
    sent: Option<Sent>,
}

/// Lines that may still be on their way, and that were written for the shell's prompt.
#[derive(Clone, Copy)]
struct Sent {
    /// The first number that such a line has.
    first: u64,
    /// There is no end before the first prompt.
    until: Option<Instant>,
    /// When the command that had this number began. If somebody has typed at the desk since, that
    /// may have ended a program that read, and what was written for that is no command.
    began: u64,
}

impl Sent {
    fn counts(&self) -> bool {
        self.until.is_none_or(|until| Instant::now() < until)
    }
}

/// What a task starts with: fresh, or what an earlier main process left.
pub(super) struct Start {
    pub view: View,
    pub size: TermSize,
    /// Output before this offset was printed before this task came.
    pub old: u64,
    /// The main process started it, so macOS takes what runs in it for `kr`.
    pub by_kr: bool,
    /// A window shows it or did, so closing the last one ends it if nothing runs in it.
    pub ends_when_left: bool,
    /// A window was asked for and hasn't come yet.
    pub window_late: bool,
    /// The folder of a window's new session, which takes a restored session's place once a window
    /// has opened on it.
    pub takes_place_in: Option<String>,
    pub resumed: Option<stash::Resumed>,
    pub startup: Option<String>,
}

/// Follows one session until it ends.
pub(super) struct Task {
    cx: Cx,
    news: mpsc::Receiver<News>,
    /// What a look ahead has taken from it.
    unread: VecDeque<News>,
    /// The end of the output, where a character or a sequence is only half there.
    half: Vec<u8>,
    mail: mpsc::Receiver<Mail>,
    wake: Arc<Notify>,
    view: View,
    size: TermSize,
    desk: Desk,
    /// Who has the terminal: a process group, or zero for the shell.
    group: u32,
    /// What led the group in front at the last look, the shell too.
    leader: hold::Program,
    /// Who asked last whether the terminal is dark, and what they heard: from us, or from a window
    /// that is gone. Nothing while that window is there.
    told: Option<(u32, Option<bool>)>,
    /// The shell is always there. Programs come in front of it and go.
    shell: Front,
    over: Option<Front>,
    program: Option<Program>,
    /// Which program was in front before the main process restarted, until it has looked.
    kept: Option<hold::Program>,
    /// Goes up with every change of the program in front.
    number: u64,
    full_screen: bool,
    command: Option<Running>,
    /// The line that starts a program again, and what the last one left for it.
    arriving: Option<(String, plugin::Parcel)>,
    /// What becomes of that line.
    starts_again: Option<oneshot::Receiver<Got>>,
    /// The shell prints our marks. One that only says where its prompt is doesn't count.
    marked: bool,
    /// The copies of itself that it had beside it at its first prompt. They belong to the prompt and
    /// are no work of the person's.
    copies: Vec<hold::Program>,
    /// Its shell was ended here, because nobody needs it any more.
    closing: bool,
    /// When its prompt was last there, in milliseconds since 1970.
    prompted_at: u64,
    /// A command left the full screen on, and the prompt is drawn on that.
    left_full: bool,
    old: u64,
    by_kr: bool,
    ends_when_left: bool,
    /// The name of the terminal, which says whether what is typed shows.
    tty: String,
    question: Question,
    waits: Waits,
    /// What the module for this program said that it needs to go on.
    resume: Option<(String, Vec<u8>)>,
    startup: Option<String>,
    startup_at: Option<Instant>,
    /// How often it couldn't be noted that `startup` is typed now.
    unnoted: u8,
    /// Since when the shell, which has `startup` to come, reads without its line editor.
    unedited: Option<Instant>,
    /// It is on its way into the terminal.
    starting: Option<String>,
    /// The command that ran when the last main process stopped, if lines waited for its end. Empty
    /// if one of them may have been typed since.
    waited: Option<String>,
    /// The line of the question that the start file asks.
    asks_first: Option<String>,
    /// How many keys had gone in when that was answered. What came after them may stand at the
    /// prompt.
    keys_before: u64,
    /// Something was typed into the terminal since the session began, so a program that runs before
    /// the shell's first mark may be what that started.
    fed: bool,
    /// The person has seen what is there in place of the shell's first prompt, and sent a line for it.
    looked: bool,
    /// The shell whose start file was looked at for our lines, and whether they are there, so that
    /// it says when it is at its prompt. A start file can end in another shell.
    our_lines: Option<(Shell, bool)>,
    /// When lines that wait for the first prompt wait for the person instead, unless it has come.
    asks_to_look: Option<Instant>,
    /// A program that takes seconds to start, was typed here and hasn't come to the front yet, and
    /// until when that is waited for.
    due: Option<(Arc<Plugin>, Instant)>,
    /// When this began to follow it.
    begun: Instant,
    last_output: Instant,
    look: Option<Instant>,
    /// Where the shell's process was at its prompt.
    prompt_in: Option<PathBuf>,
    /// The shell's process, once it has been looked at.
    shell_pid: u32,
    /// A program was found in front while the mark of its command was still to be read.
    early: bool,
    /// A command has started under a list that the shell itself has opened. The next look tells
    /// whether the list belongs to that command, and needs its buttons back, or is gone.
    covered: bool,
    /// Once the output has stopped. A shell without our marks says no other way that a command
    /// started or ended.
    settled: Option<Instant>,
    /// When a shell without a mark is taken to be without them.
    overdue: Option<Instant>,
    /// A holder says that there is a window while it still waits for one, and nothing when it
    /// stops waiting.
    recheck: Option<Instant>,
    /// Looks left after a command started, until its program is in front.
    tries: u8,
    save: Option<Instant>,
    unsaved: Option<Instant>,
    /// Instances that wait to hear that what they saved is kept.
    asked_to_save: Vec<oneshot::Sender<bool>>,
    save_soon: bool,
    saved: Option<Instant>,
    leave: Option<Instant>,
    /// Its `kr open` was ended because nobody saw it, and the session is to follow.
    goes: bool,
    takes_place_in: Option<String>,
    /// A window was asked for and none has been at the desk yet.
    window_wanted: bool,
    /// When that window, which didn't come in time, is looked for again.
    late: Option<Instant>,
    /// It was tried once more with a file.
    tried_file: bool,
    /// Since which number nothing has asked anything or taken the keyboard: a line with one of these
    /// numbers was written for the shell's prompt, whatever has come in front since.
    plain: Option<Sent>,
}

fn late(since: Instant) -> Duration {
    if cfg!(target_os = "macos") && since.elapsed() < LOGIN { LATE_AFTER_LOGIN } else { LATE }
}

impl Task {
    pub fn new(
        cx: Cx,
        news: mpsc::Receiver<News>,
        mail: mpsc::Receiver<Mail>,
        wake: Arc<Notify>,
        start: Start,
    ) -> Task {
        let mut shell = Front::Shell(Box::default());
        let now = Instant::now();
        let mut task_number = 1;
        let mut command = None;
        let mut marked = false;
        let mut copies = Vec::new();
        let mut prompted_at = 0;
        let mut resume = None;
        let mut kept = None;
        let mut left_over = None;
        let mut fed = false;
        // So that a move while no main process looked is still seen.
        let mut prompt_in = None;
        let mut left_full = false;
        let mut desk = Desk::default();
        let mut told = None;
        let mut waits = Waits::default();
        let hidden = cx.hub.live(&cx.session, |live| live.hidden).unwrap_or_default();
        if let Some(resumed) = start.resumed {
            let was = hold::Program { pid: resumed.program, started: resumed.started };
            let started = hold::started(was.pid).unwrap_or_default();
            kept = Some(was);
            if let Some(blob) = resumed.shell {
                shell.restore(&cx, &blob);
            }
            let reads = matches!(&shell, Front::Shell(shell) if shell.is_open());
            task_number = resumed.front;
            marked = resumed.marked;
            copies = resumed.copies;
            prompted_at = resumed.prompted_at;
            command = resumed.command.map(|(line, since)| Running {
                line,
                since: now
                    .checked_sub(Duration::from_millis(self::now().saturating_sub(since)))
                    .unwrap_or(now),
                // What `kr open` shows is the person's own doing.
                interactive: hidden || reads,
                // If its program still does, the next look sees it.
                read: false,
                front: resumed.front,
                began: since,
                sent: None,
            });
            resume = resumed.over;
            left_over = resumed.startup;
            fed = resumed.fed;
            if let Some(line) = resumed.starting {
                let text = format!(
                    "KalaReach restarted while it typed \"{line}\". If that command isn't \
                     running, start it again."
                );
                cx.put("start-unsure", What::Note { text, bad: false });
            }
            // An earlier version didn't say. It held what waited when somebody typed.
            desk.typed = resumed.typed.unwrap_or(u64::MAX);
            prompt_in = resumed.prompt_in.map(PathBuf::from);
            left_full = resumed.left_full;
            told = resumed.told.filter(|_| is(was, hold::Program { started, ..was }));
            resumed.carded.into_iter().for_each(|carded| waits.restore(carded));
        }
        shell.shown(&cx, &start.view);
        let startup = start.startup.or(left_over);
        let startup_at = startup.as_ref().map(|_| now + Duration::from_secs(5));
        let late = start.window_late.then(|| now + late(cx.hub.since));
        // With a program to start, what is sent may be for that. And another main process may have
        // seen one in front that nobody has seen leave.
        let begins = kept.is_none() && startup.is_none();
        Task {
            cx,
            news,
            unread: VecDeque::new(),
            half: Vec::new(),
            mail,
            wake,
            view: start.view,
            size: start.size,
            desk,
            group: 0,
            leader: hold::Program::default(),
            told,
            shell,
            over: None,
            program: None,
            kept,
            number: task_number,
            full_screen: false,
            command,
            marked,
            copies,
            closing: false,
            prompted_at,
            left_full,
            old: start.old,
            by_kr: start.by_kr,
            ends_when_left: start.ends_when_left,
            tty: String::new(),
            question: Question::default(),
            waits,
            resume,
            startup,
            startup_at,
            unnoted: 0,
            unedited: None,
            starting: None,
            waited: None,
            asks_first: None,
            keys_before: 0,
            fed,
            looked: false,
            our_lines: None,
            asks_to_look: None,
            due: None,
            begun: now,
            last_output: now,
            look: Some(now),
            prompt_in,
            shell_pid: 0,
            early: false,
            covered: false,
            // One that was there before has printed its prompt, and may print nothing more.
            settled: (kept.is_some() && !marked).then(|| now + PROMPT),
            overdue: (!marked).then(|| now + OVERDUE),
            recheck: None,
            tries: 0,
            arriving: None,
            starts_again: None,
            save: None,
            unsaved: None,
            asked_to_save: Vec::new(),
            save_soon: false,
            saved: None,
            leave: None,
            goes: hidden && kept.is_some_and(|kept| kept.pid == 0),
            takes_place_in: start.takes_place_in,
            window_wanted: start.window_late,
            late,
            tried_file: false,
            plain: begins.then(|| Sent { first: task_number, until: None, began: self::now() }),
        }
    }

    pub async fn run(mut self) {
        // An earlier version said neither which line it was offering nor whether somebody typed.
        let known = self.desk.typed != u64::MAX;
        let waited = match &self.shell {
            Front::Shell(shell) => shell.waited(&self.cx),
            _ => None,
        };
        // Without a command that can still run, the lines are held.
        self.waited = waited.clone().map(|_| String::new());
        if let Ok(info) = self.cx.hold.info().await {
            if known {
                self.waited = waited;
            }
            if self.ends_when_left && info.desk.window {
                self.recheck = Some(Instant::now() + WINDOW_DUE + Duration::from_millis(500));
            }
            if info.desk.typed > 0 {
                // What stands at the prompt may be theirs.
                self.shell.taken_over(false);
            }
            self.at_the_desk(info.desk);
            self.tty = info.tty;
            if let Front::Shell(shell) = &mut self.shell {
                // Its name is said from the first word on.
                shell.runs_in(info.shell);
                shell.started_as(&info.started_as);
            }
            // With the buttons that this shell has of its own.
            self.shell.shown(&self.cx, &self.view);
            // A question may have been open before this task came, whoever typed before that.
            self.question.over();
            self.question.soon();
            // As may another question, with nothing new printed.
            self.waits.printed(self.typed());
        }
        self.describe();
        // Nobody else knows what the session is to start with.
        if self.startup.is_some() {
            self.save().await;
        }
        loop {
            self.stopped();
            self.go_on_waiting();
            self.type_waiting().await;
            self.keep_lines().await;
            let (answers_by, types_at) = match &self.shell {
                Front::Shell(shell) => (shell.answers_by(), shell.types_at(&self.cx)),
                _ => (None, None),
            };
            let redraws = match &self.over {
                Some(Front::Plugin(plugin)) => plugin.due(),
                _ => None,
            };
            tokio::select! {
                news = next(&mut self.unread, &mut self.news) => match news {
                    Some(News::Output { offset, bytes }) => {
                        // An earlier main process has answered the queries before `old`.
                        let seen = self.old.saturating_sub(offset).min(bytes.len() as u64);
                        let (before, after) = bytes.split_at(seen as usize);
                        if !before.is_empty() {
                            self.output(offset, before).await;
                        }
                        if !after.is_empty() {
                            self.output(offset + seen, after).await;
                        }
                    }
                    Some(News::Size(size)) => self.resized(size),
                    Some(News::Desk(desk)) => self.at_the_desk(desk),
                    // What a phone typed by its keyboard.
                    Some(News::Typed(_)) => self.waits.overtaken(),
                    Some(News::Ended { meant }) => {
                        break self.cx.hub.ended(&self.cx.session, meant || self.closing);
                    }
                    // The holder is gone without a word, for example because the computer stops.
                    None => break self.cx.hub.lost(&self.cx.session),
                },
                mail = self.mail.recv() => match mail {
                    Some(mail) => self.mail(mail).await,
                    None => break,
                },
                () = self.wake.notified() => self.woken(),
                () = at(self.look) => {
                    self.look = None;
                    self.look_in_front().await;
                }
                () = at(redraws) => self.show_again(),
                () = at(self.settled) => {
                    self.settled = None;
                    self.look_in_front().await;
                    // A question that goes on by itself has no card yet, and its answer may be late.
                    if self.plain.is_some() {
                        self.start_file_asks().await;
                    }
                    self.unmarked();
                }
                () = at(self.overdue) => {
                    let asks = self.start_file_asks().await;
                    self.overdue = asks.then(|| Instant::now() + OVERDUE);
                    if !asks {
                        self.shell.overdue();
                        self.unmarked();
                    }
                }
                () = at(self.question.look) => self.look_for_question().await,
                // `type_waiting` looks at every turn.
                () = at(self.asks_to_look) => {}
                () = at(self.waits.look) => self.look_for_ask(false),
                () = self.waits.tapped() => self.answer_ask().await,
                () = at(self.recheck) => self.recheck().await,
                () = at(self.save) => {
                    self.save().await;
                }
                () = at(self.leave) => self.leave().await,
                () = at(self.late) => self.window_is_late(),
                () = at(self.startup_at) => self.start_program().await,
                // `type_waiting` goes on with it.
                () = at(answers_by) => {}
                () = at(types_at) => {}
            }
        }
    }

    /// Lines that waited when the last main process stopped go on waiting if the command before
    /// them still runs: no prompt came since, where one could have been typed.
    fn go_on_waiting(&mut self) {
        let Front::Shell(shell) = &mut self.shell else { return };
        let Some(command) = &self.waited else { return };
        let runs = shell.still_runs(command);
        // As soon as it is over: what is saved next says that another command runs.
        if !runs || self.view.offset() >= self.old {
            self.waited = None;
        }
        if runs {
            return;
        }
        shell.hold_waited(&self.cx);
        // A line that a phone sent before it knew of that is refused below.
        self.plain = None;
        // What a phone still has for the shell may count on such a line, as `rm` does on a `cd`. So
        // it is refused, and stays on the phone until the person has seen this.
        if self.resume.is_none() && self.over.is_none() {
            self.number += 1;
            if let Some(command) = &mut self.command {
                command.front = self.number;
                command.sent = None;
            }
            self.describe();
        }
    }

    fn front(&mut self) -> &mut Front {
        self.over.as_mut().unwrap_or(&mut self.shell)
    }

    /// A plugin gets the picture that it was still to get.
    fn show_again(&mut self) {
        if let Some(Front::Plugin(plugin)) = &mut self.over {
            plugin.look(&self.view, plugin::reads(&self.tty));
        }
    }

    /// A program that takes seconds to start is about to be typed here or was, and isn't in front
    /// yet.
    fn coming(&self) -> Option<Arc<Plugin>> {
        let due = self.due.as_ref().filter(|(_, until)| Instant::now() < *until);
        let due = due.map(|(plugin, _)| Arc::clone(plugin));
        due.or_else(|| slow(&self.reads().split(self.startup.as_deref()?)))
    }

    /// Waits for such a program to come to the front, if this line starts one.
    fn await_slow(&mut self, line: &Split) {
        if let Some(plugin) = slow(line) {
            self.due = Some((plugin, Instant::now() + SLOW_DUE));
        }
    }

    /// It is there, if this program in front is the one.
    fn has_come(&mut self, program: Option<&Program>) {
        let known = program.filter(|_| self.over.is_some()).and_then(apps::known);
        self.due.take_if(|(due, _)| known.is_some_and(|known| known.id == due.id));
    }

    /// What is in front has a module that says itself what it does and asks. An editor's module only
    /// shows it: what `git commit` prints after its editor is the output of a command.
    fn is_followed(&self) -> bool {
        matches!(&self.over, Some(Front::Plugin(plugin)) if plugin.speaks())
    }

    /// What is in front is an agent, and nothing but its screen says what it does and asks.
    fn unfollowed(&self) -> bool {
        self.over.as_ref().is_some_and(Front::unfollowed)
    }

    /// `kr open` is in front, or was when the last main process ended and nobody has looked since.
    fn shows_another(&self) -> bool {
        let kept =
            self.kept.and_then(|kept| system::process(kept.pid).filter(|now| now.id() == kept));
        let program = self.program.as_ref().or(kept.as_ref());
        program.is_some_and(|program| system::shows_another(&program.name, &program.args))
    }

    async fn output(&mut self, offset: u64, bytes: &[u8]) {
        let end = offset + bytes.len() as u64;
        if self.view.skip_to(offset)
            && let Some(command) = &mut self.waited
        {
            // Nobody knows what ended in what is missing.
            command.clear();
        }
        self.view.dark(self.cx.hub.dark());
        let marks = self.view.output(bytes);
        keep_half(&mut self.half, self.view.offset(), offset, bytes);
        self.left_full &= self.view.full_screen();
        self.question.printed(bytes);
        self.waits.printed(self.typed());
        // The shell needs the marks and the output also when a program is in front of it: the
        // command that started it may be all there is to show.
        let followed = self.over.is_some().then(|| self.is_followed());
        self.shell.under(self.is_followed() || self.unfollowed(), followed);
        let another = self.draws_another(false);
        if let Some(over) = &mut self.over {
            match another {
                true => over.shown(&self.cx, &self.view),
                false => over.output(&self.cx, &self.view, offset, bytes, &marks),
            }
        }
        if another {
            self.settle();
            self.describe();
            self.save().await;
        }
        self.shell.output(&self.cx, &self.view, offset, bytes, &marks);
        self.marks(&marks);
        // The shell reads again, so the program is gone and the next one can be started.
        if marks.iter().any(|marked| matches!(marked.mark, Mark::Ready { .. }))
            && let Some((cx, reopen)) = self.cx.take_reopen()
            && let Front::Shell(shell) = &mut self.shell
        {
            let (done, typed) = oneshot::channel();
            let file = reopen.file.as_deref();
            let line = shell.reopen(&cx, &reopen.command, file, done).await;
            self.arriving = line.map(|line| (line, reopen.parcel));
            self.starts_again = Some(typed);
        }
        if self.view.full_screen() || self.view.reads_lines() {
            self.opened();
        }
        let mut replies = self.view.replies();
        // Windows asks the terminal what it is when a session starts, takes the first answer
        // whenever it comes and types every later one at the prompt. Only a window answers that:
        // one that is slow to arrive still asks its terminal, and ours would say nothing of use.
        if cfg!(windows) {
            take_out(&mut replies, WHAT_WE_ARE);
        }
        if let Some(dark) = self.view.told().filter(|_| end > self.old) {
            self.asked_ground(dark).await;
        }
        if !self.desk.window && !replies.is_empty() && end > self.old {
            self.cx.answer(&replies);
        }
        let now = Instant::now();
        let after_pause = now.duration_since(self.last_output) > PAUSE;
        self.last_output = now;
        // A shell's first prompt, which has its first marks, may come a while after what is
        // printed before it.
        self.settled = Some(now + if self.marked { PAUSE } else { PROMPT });
        if after_pause {
            let at = self::now();
            self.cx.hub.update(&self.cx.session, |live| {
                if at.saturating_sub(live.info.active) > ACTIVE {
                    live.info.active = at;
                }
            });
        }
        if after_pause || !marks.is_empty() || self.view.full_screen() != self.full_screen {
            self.look.get_or_insert(now + LOOK);
        }
        if self.startup.is_some() && !self.marked && self.prompted_at == 0 {
            self.startup_at = Some(now + PROMPT);
        }
        self.changed();
    }

    /// A program asks whether its terminal is dark. A window's terminal answers that, or else we do
    /// right behind this. Who asks waits, and so is still in front, which the last look may be too
    /// old to know. Nobody waits for long: a holder that is busy costs only this note.
    async fn asked_ground(&mut self, dark: bool) {
        self.told = None;
        if let Ok(Ok(info)) = timeout(Duration::from_secs(1), self.cx.hold.info()).await {
            self.group = group(&info);
            // What a command runs in the shell's own group, as in `$(...)`, isn't the shell.
            if self.group != 0 || self.command.is_none() {
                self.told = Some((self.group, (!self.desk.window).then_some(dark)));
            }
        }
        self.look.get_or_insert(Instant::now() + LOOK);
        self.show_ground();
    }

    /// Whether the terminal that the program in front knows is dark: as it heard, which a window
    /// that opens later doesn't change, or else as the window at the desk is.
    fn show_ground(&self) {
        let heard = self.told.filter(|(group, _)| *group == self.group).and_then(|(_, dark)| dark);
        let dark = heard.or(self.desk.dark);
        self.cx.hub.update(&self.cx.session, |live| live.info.dark = dark);
    }

    /// The program that the command runs took the keyboard: it waits for the person, and so does
    /// the session.
    fn opened(&mut self) {
        let Some(command) = &mut self.command else { return };
        if std::mem::replace(&mut command.interactive, true) {
            return;
        }
        // It reads for itself, and what waits for the prompt was not written for it.
        self.shell.hold_waiting(&self.cx);
        self.shell.open(&self.cx);
        // Its own module says when it works.
        if !self.is_followed() {
            self.cx.hub.update(&self.cx.session, |live| {
                if matches!(live.state, SessionState::Working { .. }) {
                    live.state = SessionState::Idle;
                    live.line.clear();
                }
            });
        }
    }

    /// What the shell's marks say about the session.
    fn marks(&mut self, marks: &[Marked]) {
        for marked in marks {
            match &marked.mark {
                Mark::Started { line } => {
                    self.marked = true;
                    // Something else was run first, so that prompt is past.
                    self.cx.forget_reopen();
                    let whole = line.as_deref().unwrap_or_default();
                    let line = first_line(whole);
                    self.arriving.take_if(|(ours, _)| *ours != line);
                    let split = self.reads().split(whole);
                    let starts = split.programs();
                    let people = self.reads().shown(whole);
                    let since = now();
                    self.cx.hub.update(&self.cx.session, |live| {
                        live.state = SessionState::Working { since };
                        live.line = first_line(&people);
                        live.starts.clone_from(&starts);
                        if !ran::leaves(whole) {
                            live.ran = ran::shown(&people);
                        }
                        live.info.active = since;
                        if let Some(agent) = &mut live.agent {
                            agent.passed = agent.stopped;
                        }
                        live.restored = false;
                        live.untouched = false;
                    });
                    self.await_slow(&split);
                    // What was up before asked for something else. zsh marks a line twice whose
                    // spelling it asked about, and that question is this line's own.
                    if self.command.is_none() {
                        self.waits.command_over(&self.cx);
                    }
                    // Its program was seen before this mark was read, and has a number already.
                    let front = self.number - u64::from(self.early);
                    // One that is only read again may have begun long ago.
                    let began = if marked.at > self.old { since } else { 0 };
                    self.command = Some(Running {
                        line,
                        since: Instant::now(),
                        interactive: false,
                        read: self.early && self.over.is_some(),
                        front,
                        began,
                        sent: self.plain,
                    });
                    self.tries = 3;
                    self.asked_no_more();
                    self.explain_folders(&split, false);
                    self.covered = self.over.is_some() && !self.early;
                    // A retry that waits for the command before this one is too late for this one.
                    self.look = None;
                    self.describe();
                    if std::mem::take(&mut self.early) {
                        let program = self.program.clone();
                        self.has_come(program.as_ref());
                        self.settle();
                        // It was looked at before this mark was read, and what the shell shows of
                        // a command that starts has gone over its buttons and its screen.
                        if let Some(over) = &mut self.over {
                            over.shown(&self.cx, &self.view);
                        }
                    }
                }
                Mark::Ended { exit } => {
                    self.due = None;
                    // What nobody took goes with its line.
                    self.arriving = None;
                    self.asked_no_more();
                    self.early = false;
                    let asked = self.waits.command_over(&self.cx);
                    if let Some(command) = self.command.take() {
                        let read = command.read || self.shell.has_read(command.front);
                        let plain = !asked && !command.interactive && !read;
                        let long = command.since.elapsed() >= ANSWERING;
                        let before = command.sent.filter(Sent::counts);
                        let mut sent = before.unwrap_or(Sent {
                            first: command.front,
                            until: Some(Instant::now()),
                            began: command.began,
                        });
                        // Of one that was over before it was seen in front, no phone knew.
                        if long || self.number != command.front {
                            sent.until = Some(Instant::now() + ON_THE_WAY);
                        }
                        self.plain = plain.then_some(sent);
                        // A person may have been answering what it asked. An answer that comes
                        // late mustn't reach the shell, which would run it.
                        if asked || long {
                            self.number += 1;
                            self.describe();
                        }
                        // Ctrl-C is the person stopping it, which isn't it going wrong.
                        let stopped = *exit == Some(130);
                        let failed = !stopped && exit.is_some_and(|exit| exit != 0);
                        self.command_ended(&command, failed, stopped);
                        if failed {
                            self.explain_folders(&self.reads().split(&command.line), true);
                        }
                    }
                    // Its program is gone, and a phone that acts now has to mean the shell.
                    self.tries = 0;
                    self.look = Some(Instant::now());
                }
                Mark::Prompt => {
                    // One that is only read again, after a restart of the main process, was
                    // printed before what has been typed since.
                    if marked.at > self.old {
                        self.prompted_at = now();
                    }
                    self.command = None;
                    self.left_full = self.view.full_screen();
                    if self.shell_pid != 0 {
                        self.prompt_in = system::folder_of(self.shell_pid);
                    }
                    self.at_rest();
                    self.describe();
                }
                Mark::Ready { .. } => {
                    if !std::mem::replace(&mut self.marked, true) {
                        self.first_prompt(marked.at);
                    }
                    // A program that the first prompt itself runs was taken for work: no
                    // mark had said yet that this shell has any.
                    self.at_rest();
                    // From now on the phones know what is in front.
                    if let Some(sent) = &mut self.plain {
                        sent.until.get_or_insert_with(|| Instant::now() + ON_THE_WAY);
                    }
                    // A shell can lose what it prints when a signal comes at that moment, such as
                    // one for another size of the window. That may have been this prompt's mark.
                    self.describe();
                    if self.startup.is_some() {
                        // The line editor reads in a moment.
                        self.startup_at = Some(Instant::now() + Duration::from_millis(50));
                    }
                }
                // With `kr open` in front, the folder is the other session's. A shell with our lines
                // has its command's marks to tell that by.
                Mark::Folder(_) if !self.marked && self.shows_another() => {}
                Mark::Folder(folder) => {
                    self.cx
                        .hub
                        .update(&self.cx.session, |live| live.info.folder.clone_from(folder));
                }
                Mark::OutputOver
                | Mark::Aside
                | Mark::Wiped
                | Mark::GoesOn
                | Mark::Title(_)
                | Mark::Bell
                | Mark::FullScreen(_)
                | Mark::Gave(_) => {}
            }
        }
    }

    /// The shell is at its prompt.
    fn at_rest(&self) {
        self.cx.hub.update(&self.cx.session, |live| {
            if matches!(live.state, SessionState::Working { .. } | SessionState::Unknown) {
                live.state = SessionState::Idle;
            }
        });
    }

    /// A command in a session that `kr` started can wait for, or be refused by, a question that
    /// macOS puts to `kr`. Then the conversation says so.
    fn explain_folders(&self, line: &Split, failed: bool) {
        let Some(info) = self.by_kr.then(|| self.cx.info()).flatten() else { return };
        let (cx, words) = (self.cx.clone(), line.names());
        tokio::spawn(async move {
            if let Some(text) = system::why_no_folder(info.folder.as_ref(), words, failed).await {
                cx.put(format!("folder-{}", now()), What::Note { text, bad: false });
            }
        });
    }

    fn command_ended(&mut self, command: &Running, failed: bool, stopped: bool) {
        let quiet = command.interactive || self.view.full_screen();
        let long = command.since.elapsed() >= FINISHED;
        let line = || short(&self.reads().shown(&command.line));
        let line = match (quiet, failed, long) {
            (false, true, _) => format!("{} failed", line()),
            (false, false, true) if stopped => format!("{} stopped", line()),
            (false, false, true) => format!("{} finished", line()),
            _ => String::new(),
        };
        let at = now();
        self.cx.hub.update(&self.cx.session, |live| {
            // Who has it open on a phone sees it end, and whoever stopped it knows that it did.
            live.state = if long && !quiet && !stopped && live.lookers.is_empty() {
                SessionState::Finished { at, failed }
            } else {
                SessionState::Idle
            };
            live.line = line;
            live.info.active = at;
        });
    }

    async fn recheck(&mut self) {
        self.recheck = None;
        if let Ok(info) = self.cx.hold.info().await {
            self.at_the_desk(info.desk);
        }
    }

    fn resized(&mut self, size: TermSize) {
        self.size = size;
        self.view.size(size);
        self.cx.hub.update(&self.cx.session, |live| live.info.size = size);
        // Its program may print nothing about it.
        if let Some(Front::Plugin(plugin)) = &mut self.over {
            plugin.resized(&self.view);
        }
        self.changed();
    }

    /// How often somebody has typed by now, beside the cards and the messages.
    fn typed(&self) -> Keys {
        Keys { terminal: self.desk.keys, below: self.cx.typed_below() }
    }

    fn at_the_desk(&mut self, mut desk: Desk) {
        // A look and the news come by different ways: what an older one says doesn't undo that a
        // window has opened.
        if self.desk.opened == Some(true) {
            desk.opened = Some(true);
        }
        // Whoever closes a window has seen what finished in it. It isn't news, and it keeps no
        // session that has nothing running in it.
        let closed = self.desk.window && !desk.window;
        // Somebody at the desk answers what was asked. A phone's answer that is on its way must
        // not reach what reads after it.
        let typed = match desk.keys > self.desk.keys && self.desk.typed != u64::MAX {
            // Those count what phones type too. The time changes only with a key here, and may be an
            // earlier one if the clock went back.
            true => desk.typed != self.desk.typed,
            false => desk.typed > self.desk.typed,
        };
        // One that an earlier version holds doesn't count, so we do. Remove this once none of those
        // is open.
        if typed && desk.keys == 0 {
            desk.keys = self.desk.keys + 1;
        }
        // These only ever go up.
        desk.keys = desk.keys.max(self.desk.keys);
        desk.stops = desk.stops.max(self.desk.stops);
        // Who heard it from a window keeps to that after the window has closed.
        if desk.dark.is_none()
            && let Some((_, heard)) = &mut self.told
        {
            *heard = heard.or(self.desk.dark);
        }
        self.desk = desk;
        self.show_ground();
        if typed {
            self.typed_early();
            self.answered_here();
            self.shell.hold_waiting(&self.cx);
            self.shell.taken_over(false);
            self.waits.overtaken();
        }
        // A window that was asked for and came after the session had started is that window all
        // the same: closing it is closing a window.
        if desk.window && std::mem::take(&mut self.window_wanted) {
            self.ends_when_left = true;
            self.late = None;
        }
        self.cx.hub.plugins.desk(&self.cx.session, plugin::desk(&desk));
        self.cx.hub.update(&self.cx.session, |live| {
            live.info.window = desk.window;
            live.desk = desk;
            live.had_window |= desk.window;
            live.untouched &= desk.typed == 0;
            // Somebody has a restored session in front of them.
            live.restored &= !desk.window;
            if closed && !std::mem::take(&mut live.unseen) {
                live.closes();
            }
        });
        if desk.opened == Some(true)
            && let Some(folder) = self.takes_place_in.take()
        {
            let (hub, id) = (Arc::clone(&self.cx.hub), self.cx.session.clone());
            tokio::spawn(async move { attach::replace_restored(&hub, &id, &folder).await });
        }
        self.consider_leaving();
    }

    /// The window that was asked for still isn't there. Where it was to come from a folder, it is
    /// tried once more with a file. Later the conversation says that there is none; one that comes
    /// after all is still that window.
    fn window_is_late(&mut self) {
        let id = self.cx.session.clone();
        if !self.tried_file {
            self.tried_file = true;
            self.late = Some(Instant::now() + late(self.cx.hub.since));
            // Opening an app can take long, and the session goes on meanwhile.
            tokio::task::spawn_blocking(move || system::open_window_file(&id));
            return;
        }
        self.late = None;
        system::forget_window(&id);
        let text = "No window opened, so it runs without one.".to_owned();
        self.cx.put("no-window", What::Note { text, bad: false });
    }

    async fn look_for_question(&mut self) {
        self.question.look = None;
        let asker = self.asker().await;
        if self.question.see(asker, now(), self.cx.looked_at()) {
            self.tell_question();
        }
        if self.question.open().is_some() {
            self.plain = None;
        }
    }

    /// Who reads now without showing what is typed, the way a password is read.
    async fn asker(&self) -> Option<Asker> {
        if self.view.full_screen() {
            return None;
        }
        let takes = system::unshown(&self.tty)?;
        let info = self.cx.hold.info().await.ok()?;
        let front = if info.front == 0 { info.shell } else { info.front };
        // Key by key is also how a shell reads at its prompt, and much else.
        let asks =
            takes == system::Unshown::Lines || front != info.shell && system::password_asked(front);
        asks.then(|| Asker { front, prompt: password::prompt(&self.view) })
    }

    /// Whether a program asks for a secret in a terminal of its own, as `sudo psql -W` does, and a
    /// `sudo` on another computer. Only its words say so here, because this terminal shows nothing of
    /// what is typed all the time.
    fn asks_out_of_sight(&self) -> bool {
        let name = self.program.as_ref().map_or("", |program| &program.name);
        let row = usize::from(self.view.cursor().0);
        // Windows never says it, and before the first prompt the start file may ask.
        (plugins::terminal_of(name).is_some() || cfg!(windows) && !self.marked)
            && !self.view.full_screen()
            && self.view.text_rows().get(row).is_some_and(|row| asks_secret(row))
    }

    /// Somebody has typed an answer by another way than the password line.
    fn answered_here(&mut self) {
        let asked = self.question.open().is_some();
        self.question.answered();
        if asked {
            self.tell_question();
        }
    }

    fn asked_no_more(&mut self) {
        if self.question.open().is_some() {
            self.question.over();
            self.tell_question();
        }
    }

    /// Says where a message went that arrived at a password question: in the conversation, and on
    /// the screen, which may be all that an app shows.
    fn tell_unsent(&self) {
        let text = "Not sent: a password is asked for here. Type it in Terminal.";
        self.cx.say_on_screen(text);
        let note = What::Note { text: text.to_owned(), bad: true };
        self.cx.put(format!("unsent-{}", now()), note);
    }

    /// A password question began or ended: the session waits for the person, or goes on.
    fn tell_question(&mut self) {
        let open = self.question.open();
        if open.is_some() {
            // A password has a line of its own on a phone, in place of any card.
            self.look_for_ask(false);
        }
        self.shell.asks(&self.cx, open.is_some(), self.over.is_none());
        self.cx.hub.update(&self.cx.session, |live| live.password = open);
        self.changed();
    }

    /// Looks whether a program that runs has asked something and waits, and says so on a card.
    /// `answer`: what a phone pressed on the card goes in.
    fn look_for_ask(&mut self, answer: bool) {
        if self.kept.is_some() {
            // Nobody has looked yet which program is in front since this main process started.
            self.waits.look_again();
            return;
        }
        // Without marks, a program in front is all that we know of work going on. A module says
        // itself what its program asks, and the password line what is not to be shown.
        let unrun = self.shell.unrun().filter(|_| self.command.is_none() && self.over.is_none());
        let runs = match self.marked {
            true => self.command.is_some() || unrun.is_some(),
            // The start file may ask by itself, before the first prompt.
            false => self.program.is_some() || self.asks_first.is_some(),
        };
        let may = runs
            && (self.unfollowed() || !self.is_followed() && !self.view.full_screen())
            // What is asked there has its card from the session that asks it.
            && !self.shows_another()
            && self.question.open().is_none();
        let shell = self.own_shell();
        let (pid, name) = match &self.program {
            Some(program) => (program.pid, program.name.as_str()),
            None => (self.shell_pid, shell.kind()),
        };
        // The plugin of any other agent leaves its questions to this look.
        let lost = |over: &Front| matches!(over, Front::Plugin(plugin) if plugin.unfollowed());
        let back_only = self.over.as_ref().is_some_and(lost);
        let leader = self.leader;
        let front =
            may.then(|| waits::Front { pid, leader, name, tty: &self.tty, unrun, back_only });
        self.waits.look(&self.cx, &self.view, front, answer);
        // A card about a line that hasn't run asks nothing that a line could answer.
        if self.waits.up() && (self.command.is_some() || !self.marked) {
            self.plain = None;
        }
        // Stop on the card means Stop: what waits for the command's end doesn't run by itself.
        if self.waits.take_stopped() {
            self.shell.hold_waiting(&self.cx);
            // A shell may drop an unfinished line without a new prompt, which would say so.
            self.shell.taken_over(true);
            self.waits.overtaken();
        }
        self.shell.waits(&self.cx, self.waits.up(), self.over.is_none());
    }

    /// A phone pressed a key on the card, having read the screen as it was. With more printed
    /// since, that may be another question, or the shell's prompt.
    async fn answer_ask(&mut self) {
        match self.cx.hold.info().await {
            Ok(info) if info.next <= self.view.offset() => {
                self.look_for_ask(true);
                self.waits.typed();
                self.cx.hub.update(&self.cx.session, |live| live.untouched = false);
            }
            _ => self.waits.turn_away(),
        }
    }

    /// Types what a phone sent for a password question, into the program that asked and no other.
    async fn password(&mut self, prompt: u64, text: &str) -> Got {
        let ended = || no(Why::Gone, "This session has ended.");
        let Ok(info) = self.cx.hold.info().await else { return ended() };
        // The screen may be behind what the program has printed, and that may be another question.
        if info.next > self.view.offset() {
            return no(
                Why::NotNow,
                "Nothing was sent: something new was printed. Look, then send it again.",
            );
        }
        self.look_for_question().await;
        let Some(front) = self.question.asked_by(prompt) else {
            return no(Why::NotNow, "Nothing was sent: that password isn't asked for now.");
        };
        // It is one line. A key such as Ctrl+C in it would act on the program.
        if text.len() > LONGEST_PASSWORD || text.chars().any(|c| c.is_control() && c != '\t') {
            return no(Why::Unsupported, "That can't be typed as a password.");
        }
        let gone = || no(Why::NotNow, "Nothing was sent: the program that asked has ended.");
        let Some(asked) = system::member(front) else { return gone() };
        // Ctrl+U first: what was half typed at the desk is not part of it.
        let mut bytes = vec![0x15];
        bytes.extend_from_slice(text.as_bytes());
        bytes.push(b'\r');
        match self.cx.hold.type_unshown(asked, info.desk.stops, &bytes).await {
            Ok(hold::Typed::Read) => {}
            Ok(hold::Typed::Untouched) => {
                return no(Why::NotNow, "Nothing was sent: that password isn't asked for now.");
            }
            // It may have read it and ended at once, so this can't say that nothing was sent.
            Ok(hold::Typed::Gone | hold::Typed::Part) => {
                self.answered_here();
                return no(
                    Why::NotNow,
                    "It no longer asks. Look in Terminal to see whether it got the password.",
                );
            }
            // A session that an earlier version holds: it can't make sure that nothing else reads it.
            Ok(hold::Typed::Unsupported) => {
                return no(
                    Why::Unsupported,
                    "Nothing was sent: this session started before KalaReach was updated. Type \
                     the password at the computer.",
                );
            }
            Err(hold::Closed) => return ended(),
        }
        self.answered_here();
        self.cx.hub.update(&self.cx.session, |live| live.untouched = false);
        let note = What::Note { text: "Password sent".to_owned(), bad: false };
        self.cx.put(format!("password-{prompt}"), note);
        Got::Done
    }

    /// A phone has stopped what runs, which it does without asking here. Whoever does that doesn't
    /// mean what waits for the command's end to run. And what somebody types in a phone's Terminal
    /// goes in at once, beside what is typed from here.
    fn stopped(&mut self) {
        let taken = |live: &mut super::Live| {
            (std::mem::take(&mut live.phone_stopped), std::mem::take(&mut live.phone_keys))
        };
        let (stopped, keys) = self.cx.hub.live(&self.cx.session, taken).unwrap_or_default();
        if (stopped || keys)
            && let Some(Front::Screen(screen)) = &mut self.over
        {
            screen.stay();
        }
        self.fed |= keys;
        if keys {
            self.typed_early();
        }
        if stopped {
            self.hold_startup();
            self.shell.hold_waiting(&self.cx);
            self.shell.taken_over(true);
            self.waits.overtaken();
        }
        if keys && let Front::Shell(shell) = &mut self.shell {
            shell.typed_beside();
        }
    }

    /// Only the person sends now what this session was started for, if that still waits for the
    /// prompt. Says whether it did.
    fn hold_startup(&mut self) -> bool {
        let Front::Shell(shell) = &mut self.shell else { return false };
        let Some(line) = self.startup.take() else { return false };
        shell.hold_first(&self.cx, &line, Unstarted::TypedFirst);
        true
    }

    /// Something changed that was not in the output: an item, a state, who looks.
    fn woken(&mut self) {
        self.cx.hub.plugins.phones(&self.cx.session);
        // Somebody may have come to look, and the question may be over.
        if self.question.open().is_some() {
            self.question.soon();
        }
        let (dirty, soon) = self
            .cx
            .hub
            .live(&self.cx.session, |live| {
                (std::mem::take(&mut live.dirty), std::mem::take(&mut live.soon))
            })
            .unwrap_or_default();
        self.save_soon |= soon;
        if dirty {
            self.changed();
        }
        self.consider_leaving();
    }

    /// What belongs to the prompt is there, and nobody has had the time to put a copy of the shell
    /// beside it, unless it was printed before this task came and an earlier one had the session.
    fn first_prompt(&mut self, printed: u64) {
        let (shell, known) = self
            .cx
            .hub
            .live(&self.cx.session, |live| (live.shell, live.taken_over))
            .unwrap_or_default();
        if printed > self.old || !known {
            self.copies = system::copies(shell);
        }
    }

    fn changed(&mut self) {
        let now = Instant::now();
        let latest = *self.unsaved.get_or_insert(now) + UNSAVED;
        let after = |gap| self.saved.map_or(now, |saved| (saved + gap).max(now));
        self.save = Some(match self.save_soon || !self.asked_to_save.is_empty() {
            true => after(ASKED),
            false => (now + QUIET).min(latest).max(after(GAP)),
        });
    }

    fn consider_leaving(&mut self) {
        // Also the windows that were opened for a phone: closing one is closing a window.
        // And where the session stays, a `kr open` that nobody sees doesn't.
        let unwatched = (self.ends_when_left || self.shows_another())
            && !self.desk.window
            && self.cx.hub.lookers(&self.cx.session).is_empty();
        match unwatched {
            true => {
                let after = self.unwatched_for();
                self.leave.get_or_insert(Instant::now() + after);
            }
            false => {
                self.leave = None;
                self.stays();
            }
        }
    }

    /// How long nobody has looked at it by the time that it leaves.
    fn unwatched_for(&self) -> Duration {
        if self.desk.opened == Some(false) { UNOPENED } else { LEAVE }
    }

    /// It isn't about to go, so its row may come back.
    fn stays(&mut self) {
        if std::mem::take(&mut self.goes) {
            self.cx.hub.update(&self.cx.session, |live| live.hidden = false);
        }
    }

    /// The window has been closed for a while.
    async fn leave(&mut self) {
        self.leave = None;
        // What finished since the window was closed stays to be looked at, and so does a question.
        let unseen = self.cx.info().is_some_and(|info| {
            matches!(info.state, SessionState::Finished { .. } | SessionState::NeedsYou { .. })
        });
        let info = self.cx.hold.info().await;
        let shell = info.as_ref().ok().and_then(|info| system::program(info.shell));
        let empty = info.as_ref().is_ok_and(|info| info.alone);
        // With anything else in it, or a program that took the shell's place, it stays.
        let alone = shell.as_ref().filter(|shell| {
            plugins::is_shell(&shell.name)
                && (empty || system::only_copies(shell.pid, &self.copies))
        });
        // As the holder has it now: a window may have come, typed and gone since the task heard.
        let desk_typed = info.as_ref().map_or(self.desk.typed, |info| info.desk.typed);
        let watched = info.as_ref().is_ok_and(|info| info.desk.window)
            || !self.cx.hub.lookers(&self.cx.session).is_empty();
        if watched {
            self.stays();
            return;
        }
        // Nobody looks through it at the other session any more, which has a window for as long as
        // `kr open` runs. The shell behind it goes on, and then it is looked at like any other. No
        // row comes back for that moment.
        if self.shows_another()
            && info.is_ok()
            && let Some(viewer) = &self.program
        {
            if let Some(named) = viewer.args.get(2) {
                let closed = now().saturating_sub(self.unwatched_for().as_millis() as u64);
                self.cx.hub.unseen_since(named, closed);
            }
            if system::end(viewer) {
                self.goes = self.ends_when_left;
                self.leave = Some(Instant::now() + LEAVE_BEHIND);
                return;
            }
        }
        // Here only `kr open` was to end, and it has ended by itself.
        if !self.ends_when_left {
            return;
        }
        // In doubt it stays, and it is looked at again: what runs in it may end, and what is unseen
        // may be seen, without a word to us. A command need not have a program of its own, as
        // `read` and a loop of the shell's haven't: its marks say that it runs. A shell whose
        // marks don't say that is in doubt once somebody has typed since its last prompt, in a
        // window or on a phone. The marks of a shell that ran inside another are not its own.
        let says = self.marked
            && shell.as_ref().and_then(Shell::of).is_some_and(|it| it.marks() == Marks::Commands);
        let typed = desk_typed.max(self.cx.hub.phone_typed(&self.cx.session));
        // Where the screen of a shell without marks can tell, it says more than when something was
        // typed last: a terminal sends bytes of its own just after a prompt is drawn, and such a
        // shell shows each line of a script behind its prompt and then works or asks there. So it
        // rests only where nothing follows the prompt, and that isn't new.
        let at_work = match self.view.prompt_end {
            Some(_) => self.view.left_prompt() || now() < self.prompted_at + NEW_PROMPT,
            None => typed > self.prompted_at,
        };
        let busy = self.command.is_some() || (!says && at_work);
        let gone = match alone.filter(|_| !unseen && !busy) {
            None => false,
            Some(_) if empty => self.cx.hold.close().await.is_ok(),
            // A loop of the person's can look like a copy that belongs to the prompt, so none is
            // ended here. The prompt's own end by themselves once their shell has gone.
            Some(shell) => {
                system::end_shell(shell);
                self.closing = true;
                true
            }
        };
        if !gone {
            self.leave = Some(Instant::now() + LEAVE_AGAIN);
            self.stays();
        }
    }

    /// Something other than the shell's prompt reads, before the shell has printed a mark.
    fn start_file_runs(&self) -> bool {
        // tmux has prompts of its own. An update may be a script for a shell, and what bash starts
        // here is in its own group, where it isn't seen, but at their own prompts these shells edit
        // the line.
        let prompts = |name: &str| plugins::is_shell(name) || plugins::has_panes(name);
        self.program.as_ref().is_some_and(|program| !prompts(&program.name))
            || system::edits(&self.tty) == Some(false) && self.own_shell().facts().edits
    }

    /// Something was typed. Before the first prompt it may have answered the start file, or run a
    /// program in a shell that doesn't tell.
    fn typed_early(&mut self) {
        if !self.marked {
            self.plain = None;
        }
    }

    /// Whether a line with this number, which is over, was written for the prompt.
    async fn was_for_prompt(&self, by: &str, front: u64) -> bool {
        let sent = match &self.command {
            Some(line) => line.sent.filter(|_| front < line.front),
            None => self.plain,
        };
        match sent.filter(|sent| sent.counts() && (sent.first..=self.number).contains(&front)) {
            Some(sent) => self.no_other_typed(by, sent.began).await,
            None => false,
        }
    }

    /// Whether a line with this number was written for the command line that runs, and not for a
    /// program of it that has read something and is gone: what comes for that may be more of the
    /// same.
    async fn was_for_line(&self, by: &str, front: u64) -> bool {
        let Some(line) = &self.command else { return false };
        // A phone that hasn't seen the first program yet means whichever is in front.
        let gone = self.shell.has_read(line.front)
            && !(front == line.front && self.shell.has_read(self.number));
        front == self.number
            || (line.front..self.number).contains(&front)
                && !gone
                && self.no_other_typed(by, line.began).await
    }

    /// Whether nobody else than this phone has pressed a key since then, at the desk or on another
    /// phone. That may have ended a program that read. Whoever ends it means what comes next.
    async fn no_other_typed(&self, by: &str, since: u64) -> bool {
        !self.cx.hub.another_pressed(&self.cx.session, since, by)
            && self.cx.hold.info().await.is_ok_and(|info| info.desk.typed <= since)
    }

    /// The session has just begun, and the shell isn't at its first prompt yet. zsh gives each
    /// program of its start file the keyboard, which would read a line for the shell or have it
    /// thrown away.
    async fn begins(&mut self) -> bool {
        !self.marked
            && !self.fed
            && self.desk.typed == 0
            && self.startup.is_none()
            && self.command.is_none()
            && self.over.is_none()
            // What is in front may be what the desk has started since the holder's last news.
            && self.cx.hold.info().await.is_ok_and(|info| info.desk.typed == 0)
            && (self.start_file_asks().await
                || self.start_file_runs()
                // A question in a line editor looks as the prompt does, but our lines would have
                // told of that. In a full screen it is the prompt of a tmux.
                || !self.view.full_screen() && self.has_our_lines())
    }

    fn has_our_lines(&self) -> bool {
        matches!(&self.our_lines, Some((shell, true)) if *shell == self.own_shell())
    }

    /// zsh has to be asked where its start file is, which can take a moment.
    async fn look_for_our_lines(&mut self) -> bool {
        let shell = self.own_shell();
        if self.our_lines.as_ref().is_none_or(|(known, _)| *known != shell) {
            let asked = shell.clone();
            let found = system::aside(move || crate::start_files::has_lines(&asked)).await;
            self.our_lines = Some((shell.clone(), found == Some(true)));
        }
        // Windows can be set to run no start file, so the lines are there and say nothing.
        if cfg!(windows) && self.at_plain_prompt() {
            self.our_lines = Some((shell, false));
        }
        self.has_our_lines()
    }

    /// Whether a shell that has told of no prompt stands at the one that it draws by itself. On
    /// Windows that ends in the folder that it is in, as no question does.
    fn at_plain_prompt(&self) -> bool {
        let (row, column) = self.view.cursor();
        let (above, line) = self.view.cursor_line();
        let folder = self.prompt_in.as_ref().map(|folder| folder.to_string_lossy());
        !self.marked
            && self.last_output.elapsed() >= SEEN
            && column == self.view.row_end(row) + 1
            && folder.is_some_and(|folder| ends_in_folder(&(above + &line), &folder))
    }

    /// Whether the shell still runs its start file and that asks something, such as whether to
    /// update or for a passphrase. What is typed then is the answer.
    async fn start_file_asks(&mut self) -> bool {
        if self.asks_first.is_some() {
            self.keys_before = self.desk.keys;
        }
        if self.marked {
            self.asks_first = None;
            return false;
        }
        // What the question led to runs before the prompt: an update, an editor.
        let modes = system::modes(&self.tty);
        let runs = self.start_file_runs();
        if self.view.full_screen() {
            return self.asks_first.is_some() && runs;
        }
        let line = self.view.text_rows().into_iter().nth(self.view.cursor().0.into());
        let line = line.unwrap_or_default().trim_end().to_owned();
        // A shell's prompt ends in a ":" now and then, or has a "[dev/main]" in it.
        let edits = self.view.reads_lines() || modes.is_some_and(|now| !now.lines && !now.echo);
        let question = |asked: waits::Asked| {
            let names = |one: &str, all: &str| asked.typed.iter().any(|a| a == one || a == all);
            match edits {
                true => {
                    names("y", "yes") && names("n", "no") && line.ends_with([']', ')', '?', ':'])
                }
                false if line.ends_with('>') => false,
                false => !asked.unsure || modes.is_some_and(|now| now.lines),
            }
        };
        // Windows doesn't say how a password is read, and fish reads it in its line editor.
        let secret = (cfg!(windows) || edits) && asks_secret(&line);
        if self.asker().await.is_some()
            || secret
            || waits::asked_on(&self.view, &self.tty).is_some_and(question)
        {
            self.plain = None;
            if self.asks_first.replace(line).is_none() {
                self.waits.look = Some(Instant::now());
            }
            return true;
        }
        let Some(asked) = &self.asks_first else { return false };
        // An answer without its Enter yet stands behind the question. More than a word there is a
        // prompt.
        let answer = line.strip_prefix(asked.as_str()).filter(|_| !asked.is_empty());
        let answers = answer.is_some_and(|rest| rest.trim().chars().all(char::is_alphanumeric));
        if !answers && !runs {
            self.asks_first = None;
            // The card goes too.
            self.waits.look = Some(Instant::now());
            return false;
        }
        true
    }

    /// Types the program that this session was started for.
    async fn start_program(&mut self) {
        if self.start_file_asks().await {
            // An answer that prints nothing leads here again too.
            self.startup_at = Some(Instant::now() + PROMPT);
            return;
        }
        self.startup_at = None;
        if self.startup.is_none() {
            return;
        }
        let Some((program, reads)) = self.reads_first().await else {
            self.startup_at = Some(Instant::now() + if self.marked { LOOK } else { SEEN });
            if self.may_never_prompt()
                && let Some(line) = self.startup.take()
                && let Front::Shell(shell) = &mut self.shell
            {
                shell.hold_first(&self.cx, &line, Unstarted::NoPrompt);
                self.save().await;
            }
            return;
        };
        let Some(line) = self.startup.take() else { return };
        // A main process that takes over in this moment can't tell whether it went in. So it is kept
        // as on its way first, and is never typed twice.
        let was_fed = std::mem::replace(&mut self.fed, true);
        self.starting = Some(line.clone());
        let why = if self.save().await {
            self.await_slow(&self.reads().split(&line));
            let cx = Cx { to: Some(program), ..self.cx.for_nobody() };
            let since = Desk { keys: self.keys_before, ..self.desk };
            match cx.type_alone(&since, reads, format!("{line}\r").as_bytes()).await {
                Ok(hold::TypedIf::Refused { failed }) => match failed.as_str() {
                    // What somebody has typed may stand at the prompt, or run.
                    "keys" | "stops" | "half" => Some(Unstarted::TypedFirst),
                    _ => None,
                },
                // All of it was taken back.
                Ok(hold::TypedIf::Part { read: Some(0), .. }) => None,
                Ok(hold::TypedIf::Part { .. }) => Some(Unstarted::HalfRead),
                Ok(_) | Err(_) => {
                    self.starting = None;
                    self.save().await;
                    return;
                }
            }
        } else {
            // What was saved before still has it as to be typed, also after a crash.
            self.unnoted += 1;
            (self.unnoted >= NOTES).then_some(Unstarted::NotNoted)
        };
        (self.starting, self.due) = (None, None);
        match (why, &mut self.shell) {
            (Some(why), Front::Shell(shell)) => shell.hold_first(&self.cx, &line, why),
            // Nothing of it went in.
            _ => {
                (self.startup, self.fed) = (Some(line), was_fed);
                self.startup_at = Some(Instant::now() + NOTE_AGAIN);
            }
        }
        self.save().await;
    }

    /// Whom the line is for that a session starts with, and how that reads: the shell at its prompt,
    /// or what its start file ended in. None while something else reads.
    async fn reads_first(&mut self) -> Option<(hold::Program, Option<hold::Reads>)> {
        self.look_in_front().await;
        let edits = system::edits(&self.tty);
        // The marks may be those of a shell inside the session's, in which the start file has ended.
        let inner = |program: &&Program| !self.marked || plugins::is_shell(&program.name);
        let reader = match self.program.as_ref().filter(inner) {
            None => {
                let started = hold::started(self.shell_pid)?;
                hold::Program { pid: self.shell_pid, started }
            }
            // Such as another shell, tmux, or an ssh, which has the prompt of another computer.
            Some(program)
                if plugins::is_shell(&program.name)
                    || plugins::has_panes(&program.name)
                    || edits == Some(true) && !self.view.full_screen() =>
            {
                program.id()
            }
            Some(_) => return None,
        };
        if edits == Some(true) {
            self.unedited = None;
            return Some((reader, Some(hold::Reads::Keys)));
        }
        let since = *self.unedited.get_or_insert_with(Instant::now);
        let comes = !self.marked && self.look_for_our_lines().await;
        let ready = match edits {
            // Windows doesn't say who reads how, but our lines tell of the prompt.
            None => !comes,
            // A program that the start file runs in the shell's own group, or the line editor has yet
            // to begin. A shell that was told to do without one never has it.
            _ => !self.own_shell().facts().edits || !comes && since.elapsed() > UNEDITED,
        };
        ready.then_some((reader, None))
    }

    /// Windows doesn't say who reads, so what stands there before the first prompt may be a question.
    /// And a start file that hangs comes to no prompt.
    fn may_never_prompt(&self) -> bool {
        let stands = self.view.cursor().1 > 0 && self.last_output.elapsed() > UNEDITED;
        let begun = self.begun.elapsed();
        cfg!(windows) && !self.marked && (stands && begun > OVERDUE || begun > NO_PROMPT)
    }

    async fn look_in_front(&mut self) {
        let Ok(info) = self.cx.hold.info().await else { return };
        if let Front::Shell(shell) = &mut self.shell {
            shell.runs_in(info.shell);
        }
        self.shell_pid = info.shell;
        self.group = group(&info);
        let started = kr_hold::started(info.front).unwrap_or_default();
        self.leader = hold::Program { pid: info.front, started };
        self.show_ground();
        let program = match info.front {
            0 => None,
            shell if shell == info.shell => system::picking(shell),
            front => system::program(front).filter(|program| program.pid != info.shell),
        };
        let program = program.map(|program| self.started_by_line(program));
        if program.is_none() && self.command.is_none() {
            let at = system::folder_of(info.shell);
            // A shell without our lines never says where it is: that its process moved is all.
            if !self.marked
                && self.prompt_in.is_some()
                && at != self.prompt_in
                && let Some(folder) = &at
            {
                let folder = folder.to_string_lossy().into_owned();
                self.cx.hub.update(&self.cx.session, |live| live.info.folder = folder);
            }
            // A shell with our lines says when it is at its prompt. A look that comes later may
            // find it moved on already, by a command whose mark hasn't been read yet.
            if !self.marked || self.prompt_in.is_none() {
                self.prompt_in = at;
            }
        }
        // A command of a shell inside the session's shell leaves that shell the one to type into.
        let inner = program.as_ref().and_then(Shell::of);
        if (info.front == info.shell || inner.is_some())
            && self.shell.at_shell(inner)
            && self.over.is_none()
        {
            self.shell.shown(&self.cx, &self.view);
        }
        let full_screen = self.view.full_screen();
        let known = program.as_ref().and_then(apps::known).is_some();
        if !known && self.command.is_some() && self.tries > 0 {
            // The shell marks a command before its program has taken the terminal, and a wrapper
            // takes a moment to start what it wraps.
            self.tries -= 1;
            let wait = [2000, 500, 200][usize::from(self.tries)];
            self.look = Some(Instant::now() + Duration::from_millis(wait));
        }
        // Without marks only the line that was typed shows that something may start, and its program
        // can come after this look. The next one would be when a prompt is due.
        let soon = self.last_output + PAUSE;
        if program.is_none() && !self.marked && soon > Instant::now() {
            self.look.get_or_insert(soon);
        }
        // On Windows also a program that was started beside the prompt, which shares its console. It
        // may end without a word.
        if cfg!(windows) && self.marked && self.command.is_none() && program.is_some() {
            self.look = Some(Instant::now() + BESIDE);
        }
        // After a restart of the main process, what was in front may still be there. It keeps its
        // number, and what is known about it stays. If it has ended since, that is a change too.
        let now = program.as_ref().map(Program::id).unwrap_or_default();
        let kept = self.kept.take();
        let as_before = kept.is_some_and(|kept| is(kept, now));
        let same = program == self.program && kept.is_none_or(|kept| is(kept, now));
        // This main process may have seen no program yet, so only what the last one saw can tell.
        let moved = match kept {
            Some(kept) => !is(kept, now),
            None => !one_program(&self.program, &program),
        };
        if moved || kept.is_some_and(|kept| kept.pid == 0) {
            self.cx.agent_left();
        }
        // An agent may have ended while no main process was there, in front or suspended, and what
        // waited for it with it.
        if kept.is_some() {
            let left = self.cx.hub.live(&self.cx.session, |live| live.talk.left_behind());
            left.unwrap_or_default().iter().for_each(|id| self.cx.gives_back(id));
        }
        let covered = std::mem::take(&mut self.covered);
        let still_draws =
            !matches!(&self.over, Some(Front::Plugin(plugin)) if plugin.draws_no_more());
        if same && still_draws && (full_screen == self.full_screen || self.is_followed()) {
            self.full_screen = full_screen;
            if covered && let Some(over) = &mut self.over {
                over.shown(&self.cx, &self.view);
                self.reads_by_itself();
                self.settle();
            }
            return;
        }
        self.full_screen = full_screen;
        let drew = self.another_draws();
        self.question.soon();
        self.waits.printed(self.typed());
        let had = self.over.is_some();
        // What the last one left for the program that was started again. On a busy computer that is
        // seen in front before the shell's word that its line has started is read.
        let line = self.command.as_ref().map(|command| &command.line);
        let arrives = self.arriving.take_if(|(ours, _)| line.is_none_or(|line| line == ours));
        let (ours, parcel) = arrives.unzip();
        let plugins = &self.cx.hub.plugins;
        plugins.brings(&self.cx.session, parcel);
        // The same program may get a new module, as when it takes the whole screen.
        self.over = None;
        self.over = program
            .as_ref()
            .and_then(|program| for_program(&self.cx, program, full_screen, info.shell));
        // Nobody took it as long as nothing shows.
        if let (Some(ours), Some(parcel)) = (ours, plugins.brings(&self.cx.session, None)) {
            self.arriving = Some((ours, parcel));
        }
        if self.over.is_some() {
            self.plain = None;
        }
        self.reads_by_itself();
        let shown = self.over.as_ref().and(program.as_ref()).map_or(0, |program| program.pid);
        self.cx.screen_is_of(shown);
        self.has_come(program.as_ref());
        if !same {
            // A list that the line editor opens is in front before any command is. What the line
            // then runs is not the list's.
            self.early = self.marked
                && self.command.is_none()
                && program.is_some()
                && info.front != info.shell;
            self.program = program;
            if moved {
                self.number += 1;
            }
            if !as_before {
                // What the shell goes on with has a row, whoever closed the window.
                self.goes &= self.program.is_none();
                let (another, goes) = (self.shows_another(), self.goes);
                self.cx.hub.update(&self.cx.session, |live| {
                    live.hidden = another && live.lookers.is_empty() || goes && live.hidden;
                });
            }
            // The shell's palette stays while the shell runs a command, but not under a program that
            // brings its own: a phone would offer to start an agent in a session that shows it.
            if had || self.over.is_some() {
                self.cx.commands(Vec::new());
                self.cx.can_queue(false);
            }
        } else if drew {
            self.number += 1;
        }
        self.draws_another(as_before);
        if !as_before {
            self.settle();
        } else if self.shows_another() {
            // Its command came back without that: what `kr open` shows is the person's own doing.
            self.opened();
        }
        // What was started right after a `cd` runs where the shell is now, and the shell says so
        // only at its next prompt. A shell can move without its process, so only a move of the
        // process says anything.
        if !same
            && self.program.is_some()
            && let Some(folder) = system::folder_of(info.shell)
            && self.prompt_in.as_ref().is_some_and(|before| *before != folder)
        {
            let folder = folder.to_string_lossy().into_owned();
            self.cx.hub.update(&self.cx.session, |live| live.info.folder = folder);
        }
        self.describe();
        match &mut self.over {
            Some(over) => {
                let name = self.program.as_ref().map(|program| program.name.as_str());
                // Only the very program that it was kept for, not another one of the same name.
                if as_before
                    && self.resume.as_ref().is_some_and(|(before, _)| Some(before.as_str()) == name)
                    && let Some((_, blob)) = self.resume.take()
                {
                    over.restore(&self.cx, &blob);
                }
                over.shown(&self.cx, &self.view);
            }
            None if had => self.shell.shown(&self.cx, &self.view),
            None => {}
        }
        self.consider_leaving();
        self.changed();
        // A phone names the program it means by its number, so the number is kept at once.
        if (!same || drew) && !as_before {
            self.save().await;
        }
    }

    fn reads_by_itself(&mut self) {
        if self.over.is_some()
            && let Some(command) = &mut self.command
        {
            command.read = true;
        }
    }

    /// An editor on another computer, or under git, has this process to draw in.
    fn another_draws(&self) -> bool {
        matches!(&self.over, Some(Front::Plugin(plugin)) if plugin.draws_in_another())
    }

    /// Another program draws in the process in front, as an editor that a command opens, and gets its
    /// module. It also gets a number of its own: words that come late for the one mustn't reach the
    /// other, such as a shell on another computer, which would run them.
    fn draws_another(&mut self, as_before: bool) -> bool {
        let (Some(Front::Screen(screen)), Some(program)) = (&self.over, &self.program) else {
            return false;
        };
        let Some(module) = screen.drawn_by(&self.view) else { return false };
        self.full_screen = true;
        if !as_before {
            self.number += 1;
            let number = self.number;
            self.cx.hub.update(&self.cx.session, |live| live.info.front = number);
        }
        self.over = Some(Front::Plugin(self.cx.in_front(&module, program, self.shell_pid, true)));
        true
    }

    /// With its arguments, also where only the command that runs says them.
    fn started_by_line(&self, program: Program) -> Program {
        match &self.command {
            Some(command) => program.started_by(&command.line),
            None => program,
        }
    }

    /// The state after another program came in front. A module says more itself.
    fn settle(&mut self) {
        let program = self.program.clone().map(|program| self.started_by_line(program));
        let waits_for_person = self.is_followed()
            || self.shows_another()
            || program.is_some_and(|program| plugins::waits(&program))
            || (self.program.is_some() && self.full_screen);
        if waits_for_person {
            self.opened();
        }
        let marked = self.marked;
        let running = self.program.is_some();
        // The module of the program that was in front may have said something after the prompt came.
        let rests = !marked || self.command.is_none();
        self.cx.hub.update(&self.cx.session, |live| {
            let works = matches!(live.state, SessionState::Working { .. });
            let busy = works || matches!(live.state, SessionState::NeedsYou { .. });
            if waits_for_person {
                live.state = SessionState::Idle;
                live.line.clear();
            } else if !marked && running && !works {
                // Without marks, a program in front is all that we know about work being done.
                live.state = SessionState::Working { since: now() };
            } else if !running && (busy && rests || live.state == SessionState::Unknown) {
                live.state = SessionState::Idle;
            }
        });
    }

    /// A shell that has printed no mark shows its screen.
    fn unmarked(&mut self) {
        if !self.marked && self.over.is_none() {
            self.shell.unmarked(&self.cx, &self.view);
            // It goes by another name from here.
            self.describe();
        }
    }

    /// The name, the program and the front number, as the phones see them.
    fn describe(&mut self) {
        self.waits.restless = self.unfollowed();
        let known = self.program.as_ref().and_then(apps::known);
        let app = match (&self.program, &known) {
            (None, _) => Some("shell".to_owned()),
            (Some(_), app) => app.as_ref().map(|app| app.id.clone()),
        };
        let kind = match &known {
            // It knows whether its module still follows an agent.
            _ if let Some(Front::Plugin(plugin)) = &self.over => plugin.kind(),
            // Also one that never takes the whole screen, as some pagers don't: its module may
            // be up before the mark of the command that started it is read.
            _ if matches!(&self.over, Some(Front::Screen(screen)) if screen.shows()) => {
                SessionKind::Screen
            }
            Some(app) if app.program.agent => SessionKind::Agent,
            _ if self.view.full_screen() => SessionKind::Screen,
            // The shell's screen shows, as it does without marks and while a program reads lines.
            _ if self.over.is_none() && self.shell.shows_screen() => SessionKind::Screen,
            _ => SessionKind::Shell,
        };
        let title = match (known, &self.command, &self.program) {
            (Some(app), ..) => app.name.clone(),
            (None, Some(command), _) if !command.line.is_empty() => {
                row::title(&self.reads().shown(&command.line))
            }
            (None, _, Some(program)) => program.name.clone(),
            // The name of a shell says nothing to most people.
            _ => "Terminal".to_owned(),
        };
        let takes_files = match &self.over {
            Some(Front::Screen(screen)) => screen.takes_files(),
            Some(Front::Plugin(plugin)) => plugin.takes_files(),
            Some(Front::Shell(_)) | None => false,
        };
        self.cx.takes_files(takes_files);
        let (number, program) = (self.number, self.program.as_ref().map(|program| program.pid));
        self.cx.hub.update(&self.cx.session, |live| {
            live.info.app = app;
            live.info.title = title;
            live.info.front = number;
            live.program = program;
        });
        self.cx.kind(kind);
    }

    /// Writes down at once what became of a line, as a killed main process would lose one that
    /// waits, or have one that was typed wait again. Whoever said it hears of it then.
    async fn keep_lines(&mut self) {
        let Front::Shell(shell) = &mut self.shell else { return };
        let Some(said) = shell.unsaved() else { return };
        self.save().await;
        for done in said {
            let _ = done.send(Got::Done);
        }
    }

    /// Leaves what the next main process needs with the session. False if that didn't work, and then
    /// what was left before is still there.
    async fn save(&mut self) -> bool {
        self.save = None;
        self.save_soon = false;
        self.unsaved = None;
        self.saved = Some(Instant::now());
        let command = self.command.as_ref().map(|command| {
            let ago = command.since.elapsed().as_millis() as u64;
            (command.line.clone(), now().saturating_sub(ago))
        });
        let over = match (&self.over, &self.program) {
            (Some(over), Some(program)) => over.stash().map(|blob| (program.name.clone(), blob)),
            // Not looked yet: keep what was left for it.
            _ => self.resume.clone(),
        };
        let program = self.program.as_ref().map(Program::id).unwrap_or_default();
        let parts = stash::Parts {
            offset: self.view.offset(),
            size: self.view.dimensions(),
            front: self.number,
            program: program.pid,
            started: program.started,
            marked: self.marked,
            copies: self.copies.clone(),
            prompted_at: self.prompted_at,
            prompt_end: self.view.prompt_end.clone(),
            command,
            snapshot: self.view.snapshot(),
            shell: self.shell.stash(),
            over,
            startup: self.startup.clone(),
            fed: self.fed,
            starting: self.starting.clone(),
            typed: self.desk.typed,
            // A folder whose name isn't text can't be written down as it is.
            prompt_in: self.prompt_in.as_ref().map(|at| at.to_string_lossy().into_owned()),
            left_full: self.left_full,
            told: self.told,
            carded: self.waits.kept(),
            plugins: self.cx.hub.plugins.stash(&self.cx.session),
        };
        let (hub, session) = (&self.cx.hub, &self.cx.session);
        let taken = hub.live(session, |live| live.talk.taken()).unwrap_or_default();
        let kept = match hub.pack(session, parts) {
            Some(blob) => stash::keep(&self.cx.hold, blob).await,
            None => false,
        };
        if kept {
            hub.live(session, |live| live.talk.taken_kept(taken));
        }
        for asked in std::mem::take(&mut self.asked_to_save) {
            let _ = asked.send(kept);
        }
        kept
    }

    async fn mail(&mut self, mail: Mail) {
        let cx = self.cx.clone();
        // Whoever asked may be gone, and that is fine.
        match mail {
            Mail::Tried { id, told } => {
                // A Stop that ended the try has to find the line on its way.
                self.stopped();
                // Whether the program that was offered the line is still the one in front, and
                // whether it asks for a password by now, which the next line must not answer.
                self.look_in_front().await;
                if matches!(told, Told::Read { .. } | Told::Part | Told::Unsure) {
                    self.typed_early();
                }
                let now = self.reader(false);
                let secret = self.question.open().is_some()
                    || self.asker().await.is_some_and(|asker| asker.prompt.is_some());
                if let Front::Shell(shell) = &mut self.shell {
                    shell.tried(&cx, &id, told, now, secret);
                }
            }
            Mail::ToFront { by, front, times, act, done } => {
                self.act(&by, front, times, act, done).await;
            }
            Mail::Step { program } => {
                self.stopped();
                let front = self.program.as_ref().filter(|front| front.pid == program);
                if let Some(Front::Screen(screen)) = &mut self.over
                    && let Some(front) = front
                {
                    let mut cx = cx.clone();
                    cx.to = Some(front.id());
                    screen.look_at_cursor(&cx, &self.view).await;
                }
            }
            Mail::Plainly { program, wish, read, done } => {
                let mut cx = cx.clone();
                (cx.to, cx.read) = (Some(program), Some(read));
                match &mut self.over {
                    Some(Front::Plugin(plugin)) if plugin.program() == program => {
                        plugin.plainly(&cx, &self.view, wish, done).await;
                    }
                    _ => {
                        let text = "Nothing was done: that program isn't in front any more.";
                        let _ = done.send(no(Why::NotNow, text));
                    }
                }
            }
            Mail::Saves(kept) => {
                self.asked_to_save.push(kept);
                self.changed();
            }
            Mail::Shows { program } => {
                if let Some(Front::Plugin(plugin)) = &mut self.over
                    && plugin.program() == program
                {
                    if plugin.draws_no_more() {
                        self.look_in_front().await;
                        return;
                    }
                    plugin.shown(&cx, &self.view);
                    self.describe();
                }
            }
            Mail::Output { item, done } if matches!(self.over, Some(Front::Plugin(_))) => {
                // The shell's own commands stay readable while another program is in front.
                match (self.shell.full_output(&cx, &item).await, &self.over) {
                    (Got::No { .. }, Some(Front::Plugin(plugin))) => {
                        plugin.output_of(&cx, &item, done);
                    }
                    (got, _) => {
                        let _ = done.send(got);
                    }
                }
            }
            Mail::Output { item, done } => {
                // The shell's own commands stay readable while another program is in front.
                let got = match self.front().full_output(&cx, &item).await {
                    Got::No { .. } if self.over.is_some() => {
                        self.shell.full_output(&cx, &item).await
                    }
                    got => got,
                };
                let _ = done.send(got);
            }
            Mail::Snapshot(most, done) => {
                let size = self.view.dimensions();
                let _ = done.send((self.view.offset(), size, self.view.snapshot_within(most)));
            }
            // What is installed, or what a plugin says about it, changed.
            Mail::Apps => {
                // A plugin that has just arrived may be for what is in front already.
                let known = self.program.as_ref().and_then(apps::known);
                if self.over.is_none() && known.is_some() {
                    self.program = None;
                    self.look_in_front().await;
                }
                self.over.as_mut().unwrap_or(&mut self.shell).new_buttons(&cx, &self.view)
            }
            Mail::Hook(hook) => {
                // A hook can be faster than our look at the program in front.
                self.look_in_front().await;
                let Some(module) = module::follows(&hook.of) else { return };
                let front = match &self.over {
                    Some(Front::Plugin(plugin)) => Some(plugin.follower()),
                    _ => None,
                };
                plugin::arrives(&cx, &module, front, self.shell_pid, hook);
            }
            Mail::Aliases { shell, inner, aliases } => {
                self.shell.aliases(&self.cx, &shell, inner, aliases);
                if self.over.is_none() {
                    self.shell.shown(&cx, &self.view);
                }
                self.changed();
            }
            Mail::Close { done } => {
                let got = match self.cx.hold.close().await {
                    Ok(()) => Got::Done,
                    // It may have left before it could say so.
                    Err(hold::Closed) if !paths::session_socket(&self.cx.session).exists() => {
                        Got::Done
                    }
                    Err(hold::Closed) => {
                        no(Why::Other, "The session doesn't answer. Try again in a moment.")
                    }
                };
                let _ = done.send(got);
            }
            Mail::Save(done) => {
                // A line that is being offered to a program has no row yet, and would be lost.
                if let Front::Shell(shell) = &mut self.shell {
                    shell.show_offered(&cx);
                    shell.restarts();
                    shell.go_on(&self.cx, &self.view).await;
                }
                let _ = done.send(self.save().await);
            }
        }
    }

    async fn act(&mut self, by: &str, front: u64, times: Times, act: Act, done: Done) {
        // It waited here behind something slow, and the person was told that it didn't happen.
        if times.by.is_some_and(|by| by <= Instant::now()) {
            let _ = done.send(crate::link::too_late());
            return;
        }
        // It waited, here or on its way, while a phone stopped the program that it was for. Only
        // deleting a message types nothing.
        let stopped = |cx: &Cx| cx.stopped_since(times.read);
        let too_old = || no(Why::NotNow, "Stop was tapped before this was typed.");
        let deletes = matches!(&act, Act::Run { command, .. } if command == "held/delete");
        if !deletes && stopped(&self.cx) {
            let _ = done.send(too_old());
            return;
        }
        // A line that waits for the shell reaches no program now: it goes back to waiting.
        if let Act::Run { command, value: Some(id) } = &act
            && command == "held/send"
            && id.starts_with("line-")
        {
            let got = match self.cx.claim(id, SHELL_LINES) {
                Ok(_) => {
                    self.looked = true;
                    Got::Done
                }
                Err(why) => why,
            };
            self.save().await;
            let _ = done.send(got);
            return;
        }
        if let Act::Run { command, value: Some(id) } = &act
            && command == "held/delete"
            && matches!(&self.shell, Front::Shell(shell) if shell.offering() == Some(id))
        {
            let text = "It is being typed into the program right now. Try again in a moment.";
            let _ = done.send(no(Why::NotNow, text));
            return;
        }
        // Deleting a held message reaches no program, whatever is in front by now.
        if let Act::Run { command, value } = &act
            && command == "held/delete"
        {
            let got = match self.cx.delete_held(value.as_deref().unwrap_or_default()) {
                true => {
                    self.cx.hub.plugins.waits(&self.cx.session);
                    // A main process that is killed now would let it run.
                    self.save().await;
                    Got::Done
                }
                false => no(Why::NothingThere, "That message isn't waiting any more."),
            };
            let _ = done.send(got);
            return;
        }
        // The question's own number says whom it is for, more exactly than the program's does.
        if let Act::Password { prompt, text } = &act {
            let _ = done.send(self.password(*prompt, &text.0).await);
            return;
        }
        // Our look at the program in front may be a moment behind what the phone saw. What it means
        // for a program that has ended must not reach the shell behind it, and what it means for
        // the shell must not reach a program that has its own ways. A command that the shell's
        // line had already started is where it belongs.
        // Not looked since the main process started: what was in front may have ended since, and
        // the number that the phone has would still pass.
        if self.kept.is_some() {
            self.look_in_front().await;
        }
        let is_line = match &act {
            Act::Say { .. } => true,
            Act::Run { command, .. } => is_line(command),
            _ => false,
        };
        if !self.marked && is_line {
            self.look_for_our_lines().await;
        }
        let (number, program, over) = (self.number, self.program.clone(), self.over.is_some());
        let drew = self.another_draws();
        self.look_in_front().await;
        let gone = program.is_some() && !one_program(&program, &self.program)
            || drew != self.another_draws();
        // One that somebody at the desk has just started isn't what a phone's words for the prompt
        // are for. One that a phone's own words started is. A time that is still to come is from
        // before the clock went back.
        let desks = program.is_none()
            && self.program.is_some()
            && self.cx.hold.info().await.is_ok_and(|info| {
                let past = |time: u64| Some(time).filter(|time| *time <= now());
                let phone = past(self.cx.hub.phone_typed(&self.cx.session));
                past(info.desk.typed) > phone.or(Some(0))
            });
        let taken = desks || !over && self.over.is_some();
        // Stop is for the command line, not for one program of it: a loop brings another one in
        // front all the time, and Ctrl-C ends the line whichever of them it finds.
        let ctrl_c = act.stops();
        let stops_line = ctrl_c
            && self.over.is_none()
            && self
                .command
                .as_ref()
                .is_some_and(|line| (line.front..=self.number).contains(&front));
        // A line for the command that runs is for that command line, also when another of its
        // programs is in front by now: then it waits for the prompt, and no program gets it.
        let waits = |line: &Running| self.over.is_none() && !line.interactive && !line.read;
        let was_for_prompt = is_line && self.was_for_prompt(by, front).await;
        let for_line = matches!(act, Act::Say { .. })
            && self.command.as_ref().is_some_and(waits)
            && (was_for_prompt || self.was_for_line(by, front).await);
        let current = front == number && !gone && !taken;
        // Before the first prompt it may be the answer to what the start file asks: on a card, or
        // on the screen.
        let first = matches!(act, Act::Say { .. })
            && current
            && !self.marked
            && self.over.is_none()
            && self.command.is_none();
        let answers = first && self.waits.up();
        // Or behind lines that wait for the prompt, which it must not jump.
        let behind = matches!(act, Act::Say { .. })
            && !answers
            && self.over.is_none()
            && self.command.is_none()
            && matches!(&self.shell, Front::Shell(shell) if shell.waits_for_prompt(&self.cx));
        // What somebody at the desk has started is no moment for a button, as with any command.
        let on_the_way = is_line
            && !current
            && (matches!(act, Act::Say { .. }) || !taken)
            && self.over.is_none()
            && self.command.is_none()
            && was_for_prompt;
        // Or for the first prompt. A button's line is never an answer.
        let early = is_line && (current || was_for_prompt) && self.begins().await;
        if !stops_line && !for_line && !current && !on_the_way && !early {
            let mut why = "The program changed before this arrived, so nothing was done.";
            // Stop comes too late for its command, but it means what waits for that to end too.
            let waits =
                matches!(&self.shell, Front::Shell(shell) if shell.waits_for_prompt(&self.cx));
            if ctrl_c {
                // Also for what was sent before it and is only looked at after it.
                let read = Some(times.read);
                self.cx.hub.live(&self.cx.session, |live| live.stopped = live.stopped.max(read));
            }
            if ctrl_c && (self.hold_startup() || waits) {
                self.shell.hold_waiting(&self.cx);
                why = "That command had already ended. The lines that still waited are not sent. \
                       Tap Send under one to run it.";
            }
            let _ = done.send(no(Why::NotNow, why));
            return;
        }
        // Words for an agent that this session is starting and that nothing reads yet: typed now
        // they are lost in its start, or press Enter on one of its first screens.
        if matches!(act, Act::Say { .. })
            && let Some(slow) = self.coming()
        {
            let why = format!("{} is still starting. Send this again in a moment.", slow.name);
            let _ = done.send(no(Why::NotNow, &why));
            return;
        }
        // With a card up, words for the program may be meant for the question on it. With more
        // printed since, that one may be gone, and the shell behind it would run them.
        if !stops_line
            && self.waits.up()
            && self.cx.hold.info().await.is_ok_and(|info| info.next > self.view.offset())
        {
            let text = "Nothing was sent: something new was printed. Look, then send it again.";
            let _ = done.send(no(Why::NotNow, text));
            return;
        }
        // Said before anything counts as typed, so that the card of that line can still be used.
        if matches!(act, Act::Say { .. })
            && self.over.is_none()
            && self.command.is_none()
            && matches!(&self.shell, Front::Shell(shell) if shell.stuck())
        {
            let _ = done.send(no(Why::NotNow, STUCK));
            return;
        }
        // The same for the question of an agent. Words for the prompt don't reach it.
        if matches!(act, Act::Say { .. })
            && !early
            && let Some(Front::Screen(screen)) = &self.over
        {
            let mut now = Now {
                view: &mut self.view,
                half: &self.half,
                news: &mut self.news,
                unread: &mut self.unread,
            };
            if let Some(why) = screen.waits_for_yes(&mut now) {
                self.cx.say_on_screen(&why);
                let _ = done.send(no(Why::NotNow, &why));
                return;
            }
        }
        // A line while a question is up may answer it.
        let asked = self.waits.up();
        if matches!(act, Act::Say { .. } | Act::Run { .. } | Act::Press { .. }) {
            self.waits.overtaken();
            if let Some(Front::Screen(screen)) = &mut self.over {
                screen.stay();
            }
            let stops = ctrl_c.then_some(times.read);
            self.cx.hub.typed_on_a_phone(&self.cx.session, stops);
            if !is_line {
                self.cx.hub.pressed(&self.cx.session, by);
            }
            if matches!(act, Act::Press { .. }) {
                self.cx.types_below();
            }
        }
        self.stopped();
        // Words for the conversation are kept there, and these might be the password: an app from
        // before the password line sends it this way, and so does one that hasn't heard of the
        // question yet. It may not have been noticed here either, so the terminal is asked.
        // Stop types no words.
        if matches!(act, Act::Say { .. } | Act::Run { .. })
            && !ctrl_c
            && (self.question.open().is_some()
                || self.asks_out_of_sight()
                || self.asker().await.is_some_and(|asker| asker.prompt.is_some()))
        {
            // To a phone, a message that was refused stays with its words, to be sent again. These
            // words must not stay, so a message counts as arrived and a note says where it went.
            let got = match act {
                Act::Say { .. } => {
                    self.tell_unsent();
                    Got::Done
                }
                _ => no(Why::NotNow, "Not done: a password is asked for here."),
            };
            let _ = done.send(got);
            return;
        }
        self.cx.hub.update(&self.cx.session, |live| live.restored = false);
        // Only an agent takes a held message, and it may have quit since.
        if matches!(&act, Act::Run { command, .. } if command == "held/send")
            && !matches!(self.over, Some(Front::Plugin(_)))
        {
            let text = "The agent has quit. Start it again to send this.";
            let _ = done.send(no(Why::NothingThere, text));
            return;
        }
        // Again, after the looks above.
        if stopped(&self.cx) {
            let _ = done.send(too_old());
            return;
        }
        let mut cx = self.cx.clone();
        cx.read = Some(times.read);
        // A phone that has seen the command start and no program of it yet means the command
        // line, and whatever program that brings in front: its words are offered to it.
        let unseen = !taken && self.command.as_ref().is_some_and(|line| line.front == front);
        let now = match first {
            true => self.in_front(asked),
            false => self.reader(asked),
        };
        let sees = |now: &Reader| match first {
            // It gets the line if it reads now, and else the line waits: the card stays while what
            // an answer has started runs, and the next line is for the prompt.
            true => answers || self.shows_first(),
            // A question that the shell asks between two programs is one that the phone hasn't seen.
            false => current || unseen && !(now.shell && now.may_ask),
        };
        let reader = now.filter(sees);
        // Before the first prompt a line that answers nothing is for that prompt.
        let asked_now = !first && reader.is_none() && now.is_some_and(|now| now.may_ask);
        if (for_line || behind || on_the_way || early)
            && let Act::Say { text, files, .. } = &act
            && let Front::Shell(shell) = &mut self.shell
        {
            shell.say_later(&cx, reader, asked_now, text, files, done);
            return;
        }
        cx.to = self.program.as_ref().filter(|_| !stops_line).map(Program::id);
        // Lines that wait for a shell without our lines may start a program, and what is said to
        // that doesn't wait behind the rest of them.
        let reads = !self.marked && self.fed && self.start_file_runs();
        let (marked, covered) = (self.marked, self.program.is_some());
        if let Front::Shell(shell) = &mut self.shell {
            shell.later(match marked {
                // zsh gives also what draws its prompt the keyboard.
                true => on_the_way && covered,
                false => early || !answers && !reads && shell.waits_for_prompt(&cx),
            });
        }
        // An answer to a card starts nothing that a later line could be for.
        self.fed |= matches!(act, Act::Say { .. } | Act::Run { .. }) && !early && !asked;
        if !early {
            self.typed_early();
        }
        // A plugin keeps the words until its program takes them, and types them itself.
        let plugin = matches!(self.over, Some(Front::Plugin(_)));
        if matches!(act, Act::Say { .. }) && self.program.is_some() && !plugin {
            cx.types_below();
        }
        let module = self.over.as_mut().unwrap_or(&mut self.shell);
        let got = match act {
            // It answers itself, because the program may not be ready to take it yet.
            Act::Say { text, files, when } => {
                let mut now = Now {
                    view: &mut self.view,
                    half: &self.half,
                    news: &mut self.news,
                    unread: &mut self.unread,
                };
                return module.say(&cx, &text, &files, when, &mut now, done).await;
            }
            // As with `Say`, it answers itself: a picker takes a moment.
            Act::Run { command, value } => {
                return module.run(&cx, &command, value.as_deref(), done).await;
            }
            Act::MoveCursor { to } => match module {
                Front::Plugin(plugin) => return plugin.move_cursor(&cx, to, done),
                _ => module.move_cursor(&cx, &self.view, to).await,
            },
            Act::Scroll { rows } => match module {
                Front::Plugin(plugin) => return plugin.scroll(&cx, rows, done),
                _ => module.scroll(&cx, &self.view, rows).await,
            },
            Act::Press { keys } => match module {
                Front::Plugin(plugin) if plugin.takes(&keys) => {
                    return plugin.press(&cx, &keys, done);
                }
                // Another key could allow what its screen asks.
                Front::Plugin(plugin) if plugin.unfollowed() && !plugin.leaves(&keys) => {
                    plugin.not_followed()
                }
                _ => self.press(&cx, &keys).await,
            },
            Act::Password { .. } => return,
        };
        // Whoever asked may be gone, and that is fine.
        let _ = done.send(got);
    }

    /// The shell that a line typed now would be read by.
    fn reads(&self) -> Shell {
        match &self.shell {
            Front::Shell(shell) => shell.reads(),
            _ => Shell::login(),
        }
    }

    /// The session's own shell, which need not be the one that a login starts.
    fn own_shell(&self) -> Shell {
        let known = match &self.shell {
            Front::Shell(shell) => shell.own().cloned(),
            _ => None,
        };
        known.unwrap_or_else(Shell::login)
    }

    /// Something stands on the phones' screens before the shell's first prompt, for long enough that
    /// what a person sends may be the answer to it.
    fn shows_first(&self) -> bool {
        let Front::Shell(shell) = &self.shell else { return false };
        // Words that are followed by nothing are how a program asks. With none there, one that
        // reads all the same is what the start file has ended in, and a line editor of no program's is
        // the shell's own, whose prompt is on its way here.
        let own = || system::edits(&self.tty) == Some(true) && !self.start_file_runs();
        let ends_in = || shell.is_overdue() && !own();
        shell.shows_screen()
            && self.last_output.elapsed() >= SEEN
            && (self.view.cursor().1 > 0 || ends_in())
            // Without our lines it may be the prompt, where this must not jump what waits.
            && (self.start_file_runs() || self.has_our_lines())
    }

    /// The program of the command that runs, as one that a line can be offered to.
    fn reader(&self, asks: bool) -> Option<Reader> {
        self.command.as_ref().filter(|line| self.over.is_none() && !line.interactive)?;
        self.in_front(asks)
    }

    fn in_front(&self, asks: bool) -> Option<Reader> {
        let program = self.program.as_ref().map_or(self.shell_pid, |program| program.pid);
        let name = self.program.as_ref().map_or("", |program| program.name.as_str());
        // The card of a question may take some seconds.
        let question = waits::asked_on(&self.view, &self.tty);
        // On Windows nothing but its words says that a secret is asked for.
        let (row, column) = self.view.cursor();
        let on_row = |is: &dyn Fn(&str) -> bool| {
            self.view.text_rows().get(usize::from(row)).is_some_and(|row| is(row))
        };
        // So does a line editor before the shell's first prompt.
        let edits = !self.marked && system::edits(&self.tty) == Some(true);
        let secret = cfg!(windows) && on_row(&names_secret);
        let may_ask = asks || question.is_some() || edits || secret;
        let sure = asks || question.is_some_and(|asked| !asked.unsure);
        let blind = plugins::terminal_of(name) == Some(Where::Here)
            && !sure
            && !on_row(&|row| is_prompt(row, column.into()));
        let (front, shell) = (self.number, program == self.shell_pid);
        // A program that takes the keys one by one may look for them between two sleeps.
        let rests = !may_ask && system::line_mode(&self.tty) && system::front_rests(program);
        let reader = Reader { program, front, shell, asks, may_ask, answered: false, blind, rests };
        (program != 0).then_some(reader)
    }

    /// Types a line that waits, once the shell is at its prompt with nothing in front of it, and
    /// has said that nothing else stands there.
    async fn type_waiting(&mut self) {
        if let Front::Shell(shell) = &mut self.shell {
            shell.go_on(&self.cx, &self.view).await;
        }
        if let Some(Ok(Got::No { .. })) = self.starts_again.as_mut().map(|typed| typed.try_recv()) {
            // Nothing starts then, and whoever waits hears that.
            self.arriving = None;
        }
        let asks_to_look = self.asks_to_look.take();
        let waits = matches!(&self.shell, Front::Shell(shell) if shell.waits_for_prompt(&self.cx));
        let runs = self.command.is_some() || self.waited.is_some();
        if !waits || runs || self.question.open().is_some() {
            return;
        }
        // Of a start file that ends in tmux no prompt comes: the prompts are in there.
        let front = self.program.as_ref().map_or(self.shell_pid, |program| program.pid);
        let covered = self.view.full_screen() && !self.left_full;
        let panes = !self.marked && covered && system::has_panes(front);
        if !panes && (self.over.is_some() || covered) || !self.marked && self.start_file_runs() {
            return;
        }
        let overdue = matches!(&self.shell, Front::Shell(shell) if shell.is_overdue());
        let unready =
            !self.marked && !self.looked && (panes || overdue && self.look_for_our_lines().await);
        let secret = !self.marked && self.asks_out_of_sight();
        let Front::Shell(shell) = &mut self.shell else { return };
        if secret {
            return shell.look_first(&self.cx);
        }
        // A line that was sent before that is for the shell's prompt, and this may be anything: a
        // question that the start file asks in a line editor, or what runs in a tmux from before.
        if unready {
            // fish opens its editor before it says that this is its prompt.
            let now = Instant::now();
            // Windows can take longer to start a shell, and nothing stands there meanwhile.
            let starts = self.begun + NO_PROMPT;
            if cfg!(windows) && self.view.cursor().1 == 0 && starts > now {
                self.asks_to_look = Some(starts);
                return;
            }
            let printed = self.cx.hold.info().await.map_or(0, |info| info.next);
            match asks_to_look.map(|at| at.min(now + SEEN)) {
                Some(at) if at > now => self.asks_to_look = Some(at),
                Some(_) if printed <= self.view.offset() => shell.look_first(&self.cx),
                _ => self.asks_to_look = Some(now + SEEN),
            }
            return;
        }
        // At a prompt that the shell has told of, nothing but the shell reads it.
        if shell.type_waiting(&self.cx, panes).await && !shell.has_prompted() {
            self.fed = true;
            self.typed_early();
        }
    }

    async fn press(&mut self, cx: &Cx, keys: &[String]) -> Got {
        let mut bytes = Vec::new();
        for key in keys {
            match key_bytes(key, self.view.app_cursor()) {
                Some(key) => bytes.extend(key),
                None => return no(Why::Unsupported, "This key doesn't work here."),
            }
        }
        if bytes.contains(&b'\r') {
            self.answered_here();
        }
        type_in(cx, &bytes).await
    }
}

/// Whether a shell's prompt stands here, or a database's, which reads a line and no secret: the
/// cursor is one space behind its sign. A number with a percent sign says how far something has
/// come.
fn is_prompt(row: &str, cursor: usize) -> bool {
    let row = row.trim_end();
    let share =
        row.strip_suffix('%').is_some_and(|row| row.ends_with(|c: char| c.is_ascii_digit()));
    let behind = row.chars().count() + 1 == cursor;
    row.ends_with(['$', '#', '%', '>']) && behind && !share && !names_secret(row)
}

/// Whether this is what PowerShell and Command Prompt draw in this folder: "PS C:\\Users>".
fn ends_in_folder(line: &str, folder: &str) -> bool {
    let at = line.trim_end().strip_suffix('>').map(str::to_lowercase);
    at.is_some_and(|at| !folder.is_empty() && at.ends_with(&folder.to_lowercase()))
}

/// Who has the terminal, or zero for the shell.
fn group(info: &kr_hold::proto::Info) -> u32 {
    if info.front == info.shell { 0 } else { info.front }
}

/// Whether what the last main process left is about this program. An older version didn't say when
/// that had started.
fn is(kept: hold::Program, now: hold::Program) -> bool {
    kept.pid == now.pid && (kept.started == 0 || kept.started == now.started)
}

/// Whether two looks found one program, as a person sees it. A runtime that hands over to another
/// copy of itself keeps its number and its name and changes only where it runs from, a moment
/// after it starts. What a phone sends meanwhile is for the same program.
fn one_program(one: &Option<Program>, other: &Option<Program>) -> bool {
    let known = |program: &Option<Program>| program.as_ref().map(|it| (it.id(), it.name.clone()));
    known(one) == known(other)
}

fn first_line(command: &str) -> String {
    command.lines().next().unwrap_or_default().trim().to_owned()
}

/// The start of a command line, short enough for a list.
fn short(line: &str) -> String {
    match line.char_indices().nth(40) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line.to_owned(),
    }
}

async fn at(when: Option<Instant>) {
    match when {
        Some(when) => sleep_until(when).await,
        None => std::future::pending().await,
    }
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_millis() as u64)
}

/// Whether that was less than so long ago. A time that is still to come says that the clock went back,
/// and nothing about when it was.
pub fn within(time: Duration, at: u64) -> bool {
    now().checked_sub(at).is_some_and(|since| u128::from(since) < time.as_millis())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The two shells of Windows as they come, and what their start files may ask.
    #[test]
    fn a_shell_that_tells_of_no_prompt_is_known_by_its_folder() {
        for (line, folder) in [
            (r"PS C:\Users\Jörg Müller>", r"C:\Users\Jörg Müller"),
            (r"PS C:\>", r"C:\"),
            (r"c:\users\public>", r"C:\Users\Public"),
            (r"PS Microsoft.PowerShell.Core\FileSystem::\\nas\work>", r"\\nas\work"),
        ] {
            assert!(ends_in_folder(line, folder), "{line}");
        }
        for line in
            ["Name:", "Which one? [1-3] >", r"Copy to C:\Users\Public:", r"PS C:\Users>", ""]
        {
            assert!(!ends_in_folder(line, r"C:\Users\Public"), "{line}");
        }
    }

    /// Windows gives the number of a program that has ended to the next one at once.
    #[test]
    fn a_later_program_with_the_same_number_is_another() {
        let program = |started| {
            let (name, path) = ("claude".to_owned(), PathBuf::from("/x/claude"));
            Some(Program { pid: 7, started, name, path, args: Vec::new() })
        };
        assert!(one_program(&program(1), &program(1)));
        assert!(!one_program(&program(1), &program(2)));
        let at = |started| hold::Program { pid: 7, started };
        assert!(is(at(1), at(1)) && !is(at(1), at(2)));
        // From an older version.
        assert!(is(at(0), at(2)));
    }
}
