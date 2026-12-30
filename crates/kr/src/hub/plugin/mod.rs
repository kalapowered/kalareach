// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Programs that a plugin follows. One instance of the plugin runs for each process of its
//! program: from when that comes to the front or its first hook arrives until it ends, also while it
//! is suspended or behind something else. This is the host's side of an instance: it says what
//! happens, and does what the instance asks for (`wants.rs`).
//!
//! What runs the instance is behind [`Instance`], so nothing here knows whether that is a module or
//! code of ours.

mod asked;
mod asking;
mod card;
mod hooks;
mod screen;
mod talk;
mod typing;
mod wants;

pub use asked::Asked;
pub use hooks::arrives;
pub use talk::{file_ref, message, queued};

use super::{Cx, Done, stash};
use crate::agents::{self, no};
use crate::system;
use crate::term::View;
use kr_plugin_api::{
    self as api, Did, Event, Message, Program, Role, Show, Stands, Start, Waits, Want, Wish,
};
use kr_wire::{Got, SessionState, Why};
use screen::Picture;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::runtime::Handle;
use tokio::sync::{Notify, OwnedMutexGuard, mpsc, watch};
use tokio::time::{Instant, sleep, timeout};

/// How often it is looked whether a process that isn't in front is still there.
const LOOK: Duration = Duration::from_millis(500);
/// How long an instance may take for what is left when its process has ended.
const LEFT: Duration = Duration::from_secs(5);
/// How long it may take over what a person wants, before nobody knows what became of it.
const ANSWER: Duration = Duration::from_secs(40);
/// How long it may take to say that it is at a Stop, before the host presses the key.
const AT_IT: Duration = Duration::from_millis(300);
/// The shortest time between two pictures of the screen, and the one when nobody looks.
const PICTURE: Duration = Duration::from_millis(30);
const UNSEEN: Duration = Duration::from_millis(250);

/// A plugin that is code.
pub struct Plugin {
    pub id: &'static str,
    /// "Claude Code"
    pub name: &'static str,
    /// The keys that it takes itself. The others are typed.
    pub takes: &'static [&'static str],
    /// The key that is its program's own Stop. Empty: none is.
    pub stop: &'static str,
    /// It gets the screen as often as it changes, also while nobody looks.
    // For the modules from before plugins. It goes with the last of them.
    pub restless: bool,
    pub start: fn(&Arc<Follower>) -> Box<dyn Instance>,
}

/// What runs a plugin for one process. Dropping it ends it at once.
pub trait Instance: Send + Sync {
    /// Never waits.
    fn tell(&self, event: Event, tail: Vec<u8>);
    /// Its process has ended: it hears that, and does what is left.
    fn end(self: Box<Self>);
}

/// One instance, as the host has it.
pub struct Follower {
    pub(super) cx: Cx,
    pub plugin: &'static Plugin,
    pub process: api::Process,
    runtime: Handle,
    state: Mutex<State>,
    instance: Mutex<Option<Box<dyn Instance>>>,
    /// Held while a message that waits is changed, so that what the instance is told of them and
    /// what it did itself come in one order.
    waiting: Mutex<()>,
    /// One writer at a time.
    keyboard: Arc<tokio::sync::Mutex<()>>,
    jobs: mpsc::UnboundedSender<typing::Job>,
    cards: watch::Sender<card::Wanted>,
    /// A new picture of the screen is there.
    seen: Notify,
    /// Its process may have ended.
    stirred: Notify,
}

#[derive(Default)]
struct State {
    /// The number that phones mean it by, while it is in front.
    front: Option<u64>,
    /// It was in front at some time. One that never was changes nothing in the session.
    was_front: bool,
    /// The last of everything that it wants to be shown.
    show: Show,
    picture: Picture,
    hooks: HashMap<String, hooks::Waiting>,
    /// Other processes whose hooks this instance takes.
    also: HashSet<u32>,
    /// By the hook: why a phone's answer to its question didn't count. The question that takes its
    /// place says so.
    refused: HashMap<String, String>,
    asks: HashMap<String, asking::Asking>,
    people: HashMap<u64, Person>,
    /// The number of the last wish.
    wished: u64,
    /// The instance has the keyboard.
    typing: Option<OwnedMutexGuard<()>>,
    /// What it saved last, with the number that it gave it.
    saved: Option<(u32, Vec<u8>)>,
    /// The picture and the id of the card that is up.
    card: Option<(u64, String)>,
    desk: api::Desk,
    phones: api::Phones,
}

/// Somebody who waits to hear what became of what they wanted.
struct Person {
    done: Done,
    /// When the request came in: a Stop after that forbids it.
    read: Instant,
    /// "Send" on this message, which was held.
    sends: Option<String>,
    /// Without the words, where it has any.
    wish: Wish,
    /// It is a Stop, and the instance is at it.
    has: bool,
}

/// All instances, and what the last main process left for those that aren't there yet.
#[derive(Default)]
pub struct Plugins {
    all: Mutex<Vec<Arc<Follower>>>,
    left: Mutex<Vec<(String, stash::Left)>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Plugins {
    fn of(&self, session: &str) -> Vec<Arc<Follower>> {
        lock(&self.all).iter().filter(|one| one.cx.session == session).cloned().collect()
    }

    /// What a session's instances leave for the next main process, with what an earlier one left
    /// for a process that wasn't heard of since.
    pub fn stash(&self, session: &str) -> Vec<stash::Left> {
        let mut left: Vec<stash::Left> =
            self.of(session).iter().filter_map(|follower| follower.stash()).collect();
        let before = lock(&self.left);
        left.extend(before.iter().filter(|(of, _)| of == session).map(|(_, left)| left.clone()));
        left
    }

    /// What the last main process left, for when these processes are heard of again.
    pub fn restore(&self, session: &str, left: Vec<stash::Left>) {
        lock(&self.left).extend(left.into_iter().map(|left| (session.to_owned(), left)));
    }

    fn take_left(&self, session: &str, plugin: &str, process: &api::Process) -> Option<stash::Left> {
        let mut all = lock(&self.left);
        let same = |(of, left): &(String, stash::Left)| {
            // A version from before plugins didn't say when the process started.
            let started = left.started == 0 || left.started == process.started;
            of == session && left.plugin == plugin && left.pid == process.pid && started
        };
        let at = all.iter().position(same)?;
        Some(all.swap_remove(at).1)
    }

    /// The person at the computer did something.
    pub fn desk(&self, session: &str, desk: api::Desk) {
        for follower in self.of(session) {
            if std::mem::replace(&mut follower.state().desk, desk) != desk {
                follower.tell(Event::Desk(desk));
            }
        }
    }

    /// Somebody came to look, or left, or another phone was paired.
    pub fn phones(&self, session: &str) {
        for follower in self.of(session) {
            let phones = follower.phones();
            if std::mem::replace(&mut follower.state().phones, phones) != phones {
                follower.tell(Event::Phones(phones));
            }
        }
    }

    /// Something else than the instances changed what waits.
    pub fn waits(&self, cx: &Cx) {
        for follower in self.of(&cx.session) {
            follower.tell_waits();
        }
    }
}

impl Cx {
    /// The instance for this process, a new one if there is none.
    fn follower(
        &self,
        plugin: &'static Plugin,
        process: api::Process,
        front: Option<u64>,
    ) -> Arc<Follower> {
        let plugins = &self.hub.plugins;
        let mut all = lock(&plugins.all);
        let same = |one: &&Arc<Follower>| {
            one.cx.session == self.session
                && one.plugin.id == plugin.id
                && (one.process.pid, one.process.started) == (process.pid, process.started)
        };
        if let Some(one) = all.iter().find(same) {
            return Arc::clone(one);
        }
        let left = plugins.take_left(&self.session, plugin.id, &process);
        let (jobs, typed) = mpsc::unbounded_channel();
        let (cards, card) = watch::channel(card::Wanted::default());
        let state = State {
            front,
            was_front: front.is_some(),
            card: left.as_ref().and_then(|left| left.card.clone()),
            saved: left.map(|left| (left.format, left.blob)),
            desk: desk(self),
            ..State::default()
        };
        let follower = Arc::new(Follower {
            cx: self.for_nobody(),
            plugin,
            process,
            runtime: Handle::current(),
            state: Mutex::new(state),
            instance: Mutex::default(),
            waiting: Mutex::default(),
            keyboard: Arc::default(),
            jobs,
            cards,
            stirred: Notify::new(),
        });
        follower.state().phones = follower.phones();
        all.push(Arc::clone(&follower));
        // Whoever has news for it waits until it is there.
        let mut instance = lock(&follower.instance);
        drop(all);
        *instance = Some((plugin.start)(&follower));
        drop(instance);
        tokio::spawn(typing::type_all(Arc::downgrade(&follower), typed));
        tokio::spawn(card::show(Arc::downgrade(&follower), card));
        tokio::spawn(Arc::clone(&follower).watch());
        follower
    }

    /// The instance for the program that is in front now.
    pub fn in_front(&self, plugin: &'static Plugin, program: &system::Program) -> InFront {
        let front = self.info().map(|info| info.front).unwrap_or_default();
        let follower = self.follower(plugin, process(program), Some(front));
        InFront { follower, sent: None, due: None }
    }
}

/// A process, as a plugin is told of it.
fn process(program: &system::Program) -> api::Process {
    let folder = system::folder_of(program.pid);
    api::Process {
        pid: program.pid,
        started: system::started(program.pid).unwrap_or_default(),
        group: system::group(program.pid).unwrap_or(program.pid),
        name: program.name.clone(),
        path: program.path.to_string_lossy().into_owned(),
        args: program.args.clone(),
        folder: folder.map(|folder| folder.to_string_lossy().into_owned()),
        elsewhere: false,
        stand_in: false,
    }
}

fn desk(cx: &Cx) -> api::Desk {
    let desk = cx.desk();
    // When it was is another number each time, which is all that is asked of a count.
    let last = Some(desk.typed).filter(|typed| *typed != 0);
    api::Desk { window: desk.window, keys: desk.typed, last }
}

impl Follower {
    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    /// What it does for a session by other ways than its messages.
    // For the modules from before plugins. It goes with the last of them.
    pub fn cx(&self) -> &Cx {
        &self.cx
    }

    fn tell(&self, event: Event) {
        self.tell_with(event, Vec::new());
    }

    fn tell_with(&self, event: Event, tail: Vec<u8>) {
        if let Some(instance) = &*lock(&self.instance) {
            instance.tell(event, tail);
        }
    }

    fn phones(&self) -> api::Phones {
        api::Phones { look: self.cx.looked_at(), show_held: self.cx.shows_held() }
    }

    fn tell_waits(&self) {
        let _order = lock(&self.waiting);
        self.tell(Event::Waits { waits: self.waits() });
    }

    fn waits(&self) -> Vec<Waits> {
        let waits = self.cx.hub.live(&self.cx.session, |live| live.talk.waiting());
        let waits = waits.unwrap_or_default().into_iter();
        let one = |(item, held, queued): (String, bool, super::Queued)| {
            let stands = match (held, queued.sent) {
                (true, _) => Stands::Held,
                (false, true) => Stands::Sent,
                (false, false) => Stands::Waits,
            };
            Waits { item, stands, message: message(queued) }
        };
        waits.map(one).collect()
    }

    /// The first message of an instance, and what the last one saved.
    pub fn start(&self) -> (Start, Vec<u8>) {
        let info = self.cx.info();
        let state = self.state();
        let saved = state.saved.clone();
        let (saved, blob) = saved.map_or((None, Vec::new()), |(format, blob)| (Some(format), blob));
        let program = Program {
            session: self.cx.session.clone(),
            process: self.process.clone(),
            folder: info.map(|info| info.folder).unwrap_or_default(),
            front: state.front,
            typed: None,
            saved,
            known: self
                .cx
                .hub
                .live(&self.cx.session, |live| live.talk.ids())
                .unwrap_or_default(),
            waits: self.waits(),
            drawn: false,
            away: false,
            parcel: None,
        };
        let host = api::Host {
            os: match std::env::consts::OS {
                "macos" => api::Os::Mac,
                "windows" => api::Os::Windows,
                _ => api::Os::Linux,
            },
            version: kr_hold::VERSION.to_owned(),
            root: text(&crate::paths::root()),
            program: std::env::current_exe().map(|path| text(&path)).unwrap_or_default(),
            home: text(&crate::paths::home()),
            uploads: text(&crate::link::files_folder()),
            off: false,
        };
        (Start { host, role: Role::Program(program), can: Vec::new() }, blob)
    }

    /// What the session said that the program did, when an earlier main process followed it.
    // For the modules from before plugins, which don't save it. It goes with the last of them.
    pub fn state_before(&self) -> Option<SessionState> {
        let state = self.cx.hub.live(&self.cx.session, |live| live.taken_over.then_some(live.state));
        state.flatten()
    }

    fn stash(&self) -> Option<stash::Left> {
        let state = self.state();
        let (format, blob) = state.saved.clone()?;
        Some(stash::Left {
            plugin: self.plugin.id.to_owned(),
            pid: self.process.pid,
            started: self.process.started,
            card: state.card.clone(),
            format,
            blob,
        })
    }

    /// Ends the instance once its process has ended or the session is over.
    async fn watch(self: Arc<Self>) {
        loop {
            let there = system::alive(self.process.pid)
                && system::started(self.process.pid).is_none_or(|at| at == self.process.started)
                && self.cx.info().is_some();
            if !there {
                break;
            }
            // What a phone can show changes with its app, which nobody tells.
            self.cx.hub.plugins.phones(&self.cx.session);
            let _ = timeout(LOOK, self.stirred.notified()).await;
        }
        lock(&self.cx.hub.plugins.all).retain(|one| !Arc::ptr_eq(one, &self));
        if let Some(instance) = lock(&self.instance).take() {
            instance.end();
        }
        sleep(LEFT).await;
        let mut state = self.state();
        let people = std::mem::take(&mut state.people);
        let asks = std::mem::take(&mut state.asks);
        state.hooks.clear();
        drop(state);
        drop(asks);
        for person in people.into_values() {
            let text = format!("{} isn't there any more.", self.plugin.name);
            let _ = person.done.send(no(Why::Gone, &text));
        }
    }

    /// Another program has the terminal.
    fn behind(&self) {
        if self.state().front.take().is_some() {
            self.tell(Event::Behind);
        }
        self.cards.send_modify(|wanted| wanted.card = None);
        self.stirred.notify_one();
    }

    /// Tells it what a person wants. The answer is [`Want::Did`].
    pub fn wish(self: &Arc<Self>, wish: Wish, read: Instant, done: Done) {
        let stops = matches!(wish, Wish::Stop);
        let (sends, kept) = match &wish {
            Wish::SendHeld { item, .. } => (Some(item.clone()), Wish::Unknown),
            Wish::Say { now, .. } => {
                (None, Wish::Say { text: String::new(), files: Vec::new(), now: *now })
            }
            wish => (None, wish.clone()),
        };
        let id = {
            let mut state = self.state();
            state.wished += 1;
            let id = state.wished;
            state.people.insert(id, Person { done, read, sends, wish: kept, has: false });
            id
        };
        self.tell(Event::Person { id, wish });
        let follower = Arc::clone(self);
        self.runtime.spawn(async move {
            if stops && !follower.plugin.stop.is_empty() {
                sleep(AT_IT).await;
                let has = follower.state().people.get(&id).is_none_or(|person| person.has);
                if !has {
                    let got = typing::press(&follower, follower.plugin.stop).await;
                    follower.answer(id, got);
                }
            }
            sleep(ANSWER).await;
            let text = format!("{} didn't answer. Look at the terminal.", follower.plugin.name);
            follower.answer(id, no(Why::Other, &text));
        });
    }

    /// Does what the plugin left to the host: with the keys of its program and nothing else.
    async fn plainly(self: &Arc<Self>, id: u64) -> Got {
        let wish = self.state().people.get(&id).map(|person| person.wish.clone());
        match wish {
            Some(Wish::Stop) if self.plugin.stop.is_empty() => agents::not_now(),
            Some(Wish::Stop) => typing::press(self, self.plugin.stop).await,
            Some(Wish::Keys { keys }) => {
                for key in keys {
                    let got = typing::press(self, &key).await;
                    if got != Got::Done {
                        return got;
                    }
                }
                Got::Done
            }
            _ => agents::not_now(),
        }
    }

    /// What became of what a person wanted. Only the first word counts.
    fn answer(&self, id: u64, got: Got) {
        let Some(person) = self.state().people.remove(&id) else { return };
        if let Got::No { failure } = &got
            && matches!(person.wish, Wish::Say { .. })
        {
            // An app that says nothing about a refused message still shows the screen.
            self.cx.say_on_screen(&failure.text);
        }
        // Whoever asked may be gone, and that is fine.
        let _ = person.done.send(got);
    }

    /// "Send" on a held message is this one's from now on.
    pub fn send_held(self: &Arc<Self>, item: &str, read: Instant, done: Done) {
        let session = &self.cx.session;
        let order = lock(&self.waiting);
        let claimed = self.cx.hub.talk(session, |talk| match talk.claim_any(session, item) {
            Ok((message, event)) => (Ok(message), Some(event)),
            Err(why) => (Err(why), None),
        });
        match claimed {
            Some(Ok(queued)) => {
                drop(order);
                let (item, message) = (item.to_owned(), message(queued));
                self.wish(Wish::SendHeld { item, message }, read, done);
            }
            _ => {
                let text = "That message isn't waiting any more.";
                let _ = done.send(no(Why::NothingThere, text));
            }
        }
    }

    /// Shows what the instance wants to be shown, while it is in front.
    fn show(&self, show: &Show) {
        let cx = &self.cx;
        if let Some(state) = show.state {
            cx.state(talk::state(state));
        }
        if let Some(line) = &show.line {
            cx.line(line.clone());
        }
        if let Some(commands) = &show.commands {
            cx.commands(talk::commands(self.plugin.id, commands));
        }
        if let Some(can_queue) = show.can_queue {
            cx.can_queue(can_queue);
        }
        if let Some(takes) = show.takes_files {
            cx.takes_files(takes);
        }
        if matches!(show.screen, Some(api::Shown::Plain)) {
            let (cx, pid) = (cx.clone(), self.process.pid);
            self.runtime.spawn(async move { cx.unconnected(pid).await });
        }
    }
}

/// The instance for the program in front. Dropping it says that the program isn't there any more.
pub struct InFront {
    follower: Arc<Follower>,
    /// When it last saw the screen, and when it is to see it next.
    sent: Option<Instant>,
    due: Option<Instant>,
}

impl Drop for InFront {
    fn drop(&mut self) {
        self.follower.behind();
    }
}

impl InFront {
    pub fn follower(&self) -> &Arc<Follower> {
        &self.follower
    }

    /// Its program is in front now, or what the instance shows has to be said again.
    pub fn shown(&mut self, view: &View) {
        let follower = &self.follower;
        let number = follower.cx.info().map(|info| info.front).unwrap_or_default();
        let (news, show) = {
            let mut state = follower.state();
            let news = state.front != Some(number);
            state.was_front = true;
            state.front = Some(number);
            if news {
                state.picture.anew();
            }
            (news, state.show.clone())
        };
        if news {
            follower.tell(Event::Front { number });
        }
        self.look(view);
        self.follower.show(&show);
    }

    /// Something was printed.
    pub fn output(&mut self, view: &View) {
        let every = match self.follower.plugin.restless || self.follower.is_watched() {
            true => PICTURE,
            false => UNSEEN,
        };
        let now = Instant::now();
        match self.sent.map(|sent| sent + every) {
            Some(next) if next > now => self.due = Some(next),
            _ => self.look(view),
        }
    }

    /// When it is to look at the screen once more.
    pub fn due(&self) -> Option<Instant> {
        self.due
    }

    pub fn look(&mut self, view: &View) {
        (self.sent, self.due) = (Some(Instant::now()), None);
        let news = self.follower.state().picture.of(view, None);
        self.follower.cards.send_if_modified(|wanted| {
            wanted.looks += 1;
            wanted.card.is_some()
        });
        if let Some(screen) = news {
            self.follower.tell(Event::Screen(screen));
        }
    }

    pub fn wish(&self, wish: Wish, read: Instant, done: Done) {
        self.follower.wish(wish, read, done);
    }

    /// A button of the palette, by its whole id.
    pub fn run(&self, command: &str, value: Option<&str>, read: Instant, done: Done) {
        if command == "held/send" {
            return self.follower.send_held(value.unwrap_or_default(), read, done);
        }
        let button = command.strip_prefix(self.follower.plugin.id);
        let Some(button) = button.and_then(|rest| rest.strip_prefix('/')) else {
            let _ = done.send(agents::not_now());
            return;
        };
        let wish = match button {
            "stop" => {
                self.follower.stops(read);
                Wish::Stop
            }
            button => Wish::Run { button: button.to_owned(), value: value.map(str::to_owned) },
        };
        self.wish(wish, read, done);
    }

    /// Whether it takes this key itself.
    pub fn takes(&self, keys: &[String]) -> bool {
        matches!(keys, [key] if self.follower.plugin.takes.contains(&key.as_str()))
    }
}

impl Follower {
    /// Somebody looks at the session, or the instance types.
    fn is_watched(&self) -> bool {
        let state = self.state();
        state.phones.look || state.typing.is_some()
    }

    /// A Stop: what was asked for before it isn't typed any more, and what waits and isn't with the
    /// program yet doesn't go out by itself.
    fn stops(&self, read: Instant) {
        let session = &self.cx.session;
        self.cx.hub.live(session, |live| live.stopped = live.stopped.max(Some(read)));
        // An app from before shows a held message as one that waits, with no way to send it.
        if !self.cx.shows_held() {
            return;
        }
        let waits = self.waits();
        let waits: Vec<_> = waits.iter().filter(|waits| waits.stands == Stands::Waits).collect();
        if !waits.is_empty() {
            let order = lock(&self.waiting);
            waits.iter().for_each(|waits| self.cx.hold(&waits.item));
            drop(order);
            self.tell_waits();
        }
    }

    /// Keeps what it wants to be shown for when it is in front again. True if it is now.
    fn note(&self, show: Show) -> bool {
        let mut state = self.state();
        let last = &mut state.show;
        let Show { state: does, line, commands, can_queue, takes_files, screen, ready } = show;
        // Whoever comes back to it has seen by then what had finished.
        let does = does.map(|does| match does {
            api::talk::SessionState::Finished { .. } => api::talk::SessionState::Idle,
            does => does,
        });
        last.state = does.or(last.state);
        last.line = line.or(last.line.take());
        last.commands = commands.or(last.commands.take());
        last.can_queue = can_queue.or(last.can_queue);
        last.takes_files = takes_files.or(last.takes_files);
        last.screen = screen.or(last.screen.take());
        last.ready = ready.or(last.ready);
        state.front.is_some()
    }

    fn saves(&self, format: u32, blob: Vec<u8>) {
        self.state().saved = Some((format, blob));
        self.cx.hub.live(&self.cx.session, |live| {
            live.dirty = true;
            live.wake.notify_one();
        });
    }
}

fn text(path: &std::path::Path) -> String {
    path.to_string_lossy().into_owned()
}
