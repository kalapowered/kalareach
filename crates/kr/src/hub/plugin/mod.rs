// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Programs that a plugin follows. One instance of the plugin runs for each process of its
//! program: from when that comes to the front or its first hook arrives until it ends, also while it
//! is suspended or behind something else.
//!
//! - `host.rs`: what the instance runs in: how it begins and ends, and what it asks for.
//! - `wants.rs`: what is done with that.
//! - `front.rs`: the instance of the program that has the terminal.
//! - `people.rs`: what persons want from it.
//! - `prompt.rs`: a program that is left, to be started again with something.
//! - `ports.rs`: the web apps that it starts.
//! - `join.rs`: the way to the half of a plugin that runs in the terminal.
//! - `asking.rs`, `card.rs`, `hooks.rs`, `messages.rs`, `screen.rs`, `typing.rs`: one matter each.
//! - `talk.rs`: a plugin's words for what phones see, and the other way round.

mod asking;
mod card;
mod front;
mod hooks;
mod host;
mod join;
mod messages;
mod people;
mod ports;
mod prompt;
mod screen;
mod talk;
mod typing;
mod wants;

pub use front::InFront;
pub use hooks::arrives;
pub use prompt::{Parcel, Reopen};

use super::{Cx, stash};
use crate::change;
use crate::hold;
use crate::hub::terminal_card::{Keys, Known};
use crate::plugins::{Module, module};
use crate::system;
use kr_engine::{Instance, Readable, Settings};
use kr_plugin_api::{self as api, Event, Show};
use screen::Picture;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::runtime::Handle;
use tokio::sync::{Notify, OwnedMutexGuard, mpsc, watch};
use tokio::time::{Instant, sleep, timeout};

/// How often it is looked whether a process is still there: first after something else came to the
/// front, as a shell may show its prompt before the last program is quite gone, and in the long run.
const LOOK: Duration = Duration::from_millis(500);
const CALM: Duration = Duration::from_secs(4);
/// An instance has five seconds for what is left when its process has ended.
const LEFT: Duration = Duration::from_millis(5500);
/// An instance that holds more bytes than this starts anew when it can, but not more often than so.
const MUCH: usize = 32 * 1024 * 1024;
const RENEWS: Duration = Duration::from_secs(600);

/// One instance, as its session has it.
pub struct Follower {
    cx: Cx,
    /// Another one takes its place when it is given up.
    module: Mutex<Arc<Module>>,
    pub process: api::Process,
    /// Where it works, by the name that the session has for that.
    folder: String,
    /// The process is another program's, and this one draws in it.
    drawn: bool,
    /// The process of the session's own shell.
    shell: u32,
    runtime: Handle,
    /// Held from the look at whether the instance is in front until what follows from that is shown,
    /// so that nothing of it comes over what the next program shows. Taken before all others.
    showing: Mutex<()>,
    state: Mutex<State>,
    /// Whoever holds this may not ask for `state`: the instance's own thread tells its first news
    /// with `state` held, and needs this for it.
    instance: Mutex<Option<Instance>>,
    /// Where its program keeps its files, by the variables of the manifest, as a hook of it said. Not
    /// every system tells the variables of a process.
    config: Settings,
    reads: Readable,
    /// Held while a message that waits is changed, so that what the instance is told of them and
    /// what it did itself come in one order.
    messages: Mutex<()>,
    /// Held while an ask is taken out of `state` until the phones hear how it ended. Taken before
    /// `state`.
    unasking: Mutex<()>,
    /// Held while the instance is told of the phones, so that it hears last how it is.
    phoning: Mutex<()>,
    /// One writer at a time.
    keyboard: Arc<tokio::sync::Mutex<()>>,
    jobs: mpsc::UnboundedSender<typing::Job>,
    cards: watch::Sender<card::Wanted>,
    /// Its process may have ended.
    stirred: Notify,
}

#[derive(Default)]
struct State {
    /// The module is at work. Until it is, or once it has failed too often, the host does what can
    /// be done without it.
    runs: bool,
    /// It has ended by itself and isn't back.
    down: bool,
    /// It hears what it is told, now or once it is back.
    hears: bool,
    /// The number that phones mean it by, while it is in front.
    front: Option<u64>,
    /// It was in front at some time. One that never was changes nothing in the session.
    was_front: bool,
    /// The last of everything that it wants to be shown.
    show: Show,
    /// It is to say in a moment what is shown of the screen.
    quiet: bool,
    picture: Picture,
    /// The whole screen as phones see it, with the number of the picture that it is.
    drawn: Option<(u64, kr_wire::ScreenText)>,
    /// Its ports are looked at.
    watches: bool,
    /// Words that wait until the program can take them.
    early: Vec<u64>,
    /// What the instance before it left for it.
    parcel: Option<api::Parcel>,
    /// The wish that it leaves to the next instance, which may come only after its end.
    leaves: Option<u64>,
    hooks: HashMap<String, hooks::Waiting>,
    /// How many hooks have come.
    hooked: u64,
    /// Other processes whose hooks this instance takes, and when each started.
    also: HashMap<u32, u64>,
    /// Those whose hooks it has passed on, and when.
    strangers: HashMap<u32, Instant>,
    /// By the hook: why a phone's answer to its question didn't count. The question that takes its
    /// place says so.
    refused: HashMap<String, String>,
    asks: HashMap<String, asking::Asking>,
    people: HashMap<u64, people::Person>,
    /// The number of the last wish. No other instance has one of the same number.
    wished: u64,
    /// The last Stop: its number, and how much had been typed by hand then.
    stopped: Option<(u64, u64)>,
    /// The messages that are on their way to the program, and since when.
    sending: HashMap<String, Instant>,
    /// So often a message has begun to wait or was held.
    changes: u64,
    /// The holder has all of that up to this one.
    kept: u64,
    /// The instance has the keyboard.
    typing: Option<OwnedMutexGuard<()>>,
    /// The line to its stand-in that it still wants, by the number of its request. It has one at a
    /// time, and whoever makes it goes on only as long as this is there.
    joining: Option<(u64, Arc<()>)>,
    /// What it still wants of the keyboard, by the number of its request: typing, or the keyboard.
    wanted: HashMap<u64, u64>,
    /// How often it has asked for that.
    typed: u64,
    /// What it saved last, with the number that it gave it.
    saved: Option<(u32, Vec<u8>)>,
    /// The picture and the id of the card that is up.
    card: Option<Known>,
    desk: api::Desk,
    phones: api::Phones,
    /// When it last started anew only to give back memory.
    renewed: Option<Instant>,
}

impl State {
    /// This request wants something of the keyboard. Its number here is its own, because each life
    /// of a module counts its requests anew.
    fn wants(&mut self, request: u64) -> u64 {
        self.typed += 1;
        self.wanted.insert(request, self.typed);
        self.typed
    }
}

/// All instances, and what the last main process left for those that aren't there yet.
#[derive(Default)]
pub struct Plugins {
    all: Mutex<Vec<Arc<Follower>>>,
    left: Mutex<Vec<(String, stash::Left)>>,
    /// For the program that comes to the front of a session now.
    parcels: Mutex<HashMap<String, Parcel>>,
    /// The number of the last wish of anybody.
    wished: AtomicU64,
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
    pub fn restore(&self, session: &str, resumed: &mut stash::Resumed) {
        let mut left = std::mem::take(&mut resumed.plugins);
        // One from before this program had a plugin of code: its module knows that form by the 0.
        // Remove this once no such version is updated any more.
        if let Some((plugin, blob)) =
            resumed.over.take_if(|(name, _)| module::with_id(name).is_some())
            && !left.iter().any(|one| one.pid == resumed.program)
        {
            let (pid, started) = (resumed.program, 0);
            let config = BTreeMap::new();
            let (card, answers) = (None, None);
            let format = 0;
            left.push(stash::Left { plugin, pid, started, card, answers, format, config, blob });
        }
        lock(&self.left).extend(left.into_iter().map(|left| (session.to_owned(), left)));
    }

    fn take_left(
        &self,
        session: &str,
        plugin: &str,
        process: &api::Process,
    ) -> Option<stash::Left> {
        let mut all = lock(&self.left);
        let same = |(of, left): &(String, stash::Left)| {
            // A version from before plugins didn't say when the process started.
            let started = left.started == 0 || left.started == process.started;
            of == session && left.plugin == plugin && left.pid == process.pid && started
        };
        let at = all.iter().position(same)?;
        Some(all.swap_remove(at).1)
    }

    /// Somebody did something at the computer.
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
            let _in_order = lock(&follower.phoning);
            let phones = follower.phones();
            if std::mem::replace(&mut follower.state().phones, phones) != phones {
                follower.tell(Event::Phones(phones));
            }
        }
    }

    /// The plugins changed. A program whose module was given up gets the one that counts now.
    pub fn changed(&self) {
        let all = lock(&self.all).clone();
        for follower in all.into_iter().filter(|one| !one.state().hears) {
            if let Some(module) = module::instead_of(&follower.module()) {
                follower.goes_on_with(module);
            }
        }
    }

    /// Something else than the instances changed what waits.
    pub fn waits(&self, session: &str) {
        for follower in self.of(session) {
            follower.tell_waits();
        }
    }

    /// This one took up a message that the others could have had.
    fn waits_but(&self, session: &str, but: &Follower) {
        let others = self.of(session).into_iter().filter(|one| !std::ptr::eq(&**one, but));
        for other in others.filter(|other| other.module().id == but.module().id) {
            // Not from here, where the one that took it has its own messages locked.
            let runtime = other.runtime.clone();
            runtime.spawn(async move { other.tell_waits() });
        }
    }
}

impl Cx {
    /// The instance for this process, a new one if there is none. `front`: it has the terminal, and
    /// phones mean it by this number.
    fn follower(
        &self,
        module: &Arc<Module>,
        process: api::Process,
        front: Option<u64>,
        shell: u32,
        drawn: bool,
    ) -> Arc<Follower> {
        let plugins = &self.hub.plugins;
        let mut all = lock(&plugins.all);
        let same = |one: &&Arc<Follower>| {
            one.cx.session == self.session
                && one.module().id == module.id
                && (one.process.pid, one.process.started) == (process.pid, process.started)
        };
        if let Some(one) = all.iter().find(same) {
            return Arc::clone(one);
        }
        let left = plugins.take_left(&self.session, &module.id, &process);
        let (jobs, typed) = mpsc::unbounded_channel();
        let (cards, card) = watch::channel(card::Wanted::default());
        let config = left.as_ref().map(|left| left.config.clone()).unwrap_or_default();
        let state = State {
            front,
            was_front: front.is_some(),
            card: left.as_ref().and_then(|left| {
                let (seen, id) = left.card.clone()?;
                let (terminal, answered) = left.answers.unwrap_or((u64::MAX, false));
                let typed = Keys { terminal, below: 0 };
                Some(Known { seen, id, typed, answered, stands_since: u64::MAX })
            }),
            saved: left.map(|left| (left.format, left.blob)).filter(|(_, blob)| !blob.is_empty()),
            hears: true,
            desk: desk(&self.desk()),
            ..State::default()
        };
        let follower = Arc::new(Follower {
            cx: self.for_nobody(),
            module: Mutex::new(Arc::clone(module)),
            folder: works_in(&process, self.info().map(|info| info.folder)),
            process,
            drawn,
            shell,
            runtime: Handle::current(),
            showing: Mutex::default(),
            state: Mutex::new(state),
            instance: Mutex::default(),
            config: Arc::new(Mutex::new(config)),
            reads: Readable::default(),
            messages: Mutex::default(),
            phoning: Mutex::default(),
            unasking: Mutex::default(),
            keyboard: Arc::default(),
            jobs,
            cards,
            stirred: Notify::new(),
        });
        follower.state().phones = follower.phones();
        if front.is_some() {
            follower.gets_parcel();
        }
        all.push(Arc::clone(&follower));
        let instance = lock(&follower.instance);
        drop(all);
        follower.begins(instance);
        tokio::spawn(typing::type_all(Arc::downgrade(&follower), typed));
        tokio::spawn(card::show(Arc::downgrade(&follower), card));
        tokio::spawn(Arc::clone(&follower).watch());
        follower
    }
}

/// How the terminal reads now.
pub fn reads(tty: &str) -> Option<api::Reads> {
    system::reads(tty).map(|how| match how {
        hold::Reads::Lines => api::Reads::Lines,
        hold::Reads::Keys => api::Reads::Keys,
        hold::Reads::Unshown => api::Reads::Unshown,
    })
}

/// A process, as this plugin is told of it.
fn process(module: &Module, program: &system::Program) -> api::Process {
    let folder = system::folder_of(program.pid);
    api::Process {
        pid: program.pid,
        started: program.started,
        group: system::group(program.pid).unwrap_or(program.pid),
        name: program.name.clone(),
        path: program.path.to_string_lossy().into_owned(),
        args: program.args.clone(),
        folder: folder.map(|folder| folder.to_string_lossy().into_owned()),
        elsewhere: false,
        stand_in: join::stand_in(module, program).is_some(),
    }
}

/// Where this process works. That is the session's folder, unless a script went elsewhere first or
/// the shell did while the process was stopped.
fn works_in(process: &api::Process, session: Option<String>) -> String {
    let own = process.folder.as_ref();
    match (own, session) {
        (Some(own), Some(session)) if change::same_place(own, &session) => session,
        (own, session) => own.cloned().or(session).unwrap_or_default(),
    }
}

pub fn desk(desk: &kr_hold::Desk) -> api::Desk {
    let last = Some(desk.typed).filter(|typed| *typed != 0);
    api::Desk { window: desk.window, keys: desk.keys, last }
}

impl Follower {
    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    fn program(&self) -> hold::Program {
        hold::Program { pid: self.process.pid, started: self.process.started }
    }

    fn module(&self) -> Arc<Module> {
        Arc::clone(&lock(&self.module))
    }

    fn tell(&self, event: Event) {
        self.tell_with(event, &[]);
    }

    /// False if it is too long for the instance, which then hears nothing of it.
    fn tell_with(&self, event: Event, tail: &[u8]) -> bool {
        lock(&self.instance).as_ref().is_none_or(|instance| instance.tell(&event, tail))
    }

    fn phones(&self) -> api::Phones {
        api::Phones {
            look: self.cx.looked_at(),
            show_held: self.cx.shows_held(),
            none: self.cx.hub.no_phones(),
        }
    }

    fn stash(&self) -> Option<stash::Left> {
        let state = self.state();
        // It may have a card up and nothing to save yet.
        if state.saved.is_none() && state.card.is_none() {
            return None;
        }
        let (format, blob) = state.saved.clone().unwrap_or_default();
        Some(stash::Left {
            plugin: self.module().id.clone(),
            pid: self.process.pid,
            started: self.process.started,
            card: state.card.as_ref().map(|card| (card.seen, card.id.clone())),
            answers: state.card.as_ref().map(|card| (card.typed.terminal, card.answered)),
            format,
            config: lock(&self.config).clone(),
            blob,
        })
    }

    /// Whether its process still runs, and the session too.
    fn is_there(&self) -> bool {
        system::alive(self.process.pid)
            && kr_hold::started(self.process.pid).unwrap_or_default() == self.process.started
            && self.cx.info().is_some()
    }

    /// Ends the instance once its process has ended or the session is over.
    async fn watch(self: Arc<Self>) {
        let mut look = LOOK;
        while self.is_there() {
            self.gives_back();
            // What a phone can show changes with its app, which nobody tells. Nor is it told here that
            // one was paired or removed.
            self.cx.hub.plugins.phones(&self.cx.session);
            look = match timeout(look, self.stirred.notified()).await {
                Ok(()) => LOOK,
                Err(_) => (look * 2).min(CALM),
            };
        }
        lock(&self.cx.hub.plugins.all).retain(|one| !Arc::ptr_eq(one, &self));
        let instance = lock(&self.instance).take();
        if let Some(instance) = instance {
            instance.end();
            sleep(LEFT).await;
        }
        self.closes(true);
        // Most often its instance is through with them. Not one that failed for the last time just then,
        // where another module was to go on.
        self.holds_all();
    }

    /// Has it start anew when it holds much and nothing is under way: its memory never gets less by
    /// itself.
    fn gives_back(&self) {
        let quiet = {
            let state = self.state();
            let works = matches!(state.show.state, Some(api::talk::SessionState::Working { .. }));
            let open = state.hooks.len() + state.asks.len() + state.people.len();
            let types = state.typing.is_some() || !state.wanted.is_empty();
            let lately = state.renewed.is_some_and(|at| at.elapsed() < RENEWS);
            state.runs && !works && open + state.sending.len() == 0 && !types && !lately
        };
        let holds_much = || lock(&self.instance).as_ref().is_some_and(|it| it.memory() > MUCH);
        if quiet && holds_much() {
            self.state().renewed = Some(Instant::now());
            if let Some(instance) = &*lock(&self.instance) {
                instance.renew();
            }
        }
    }

    /// What a program waits for is the next instance's.
    fn leaves_open(&self) {
        let mut state = self.state();
        state.joining = None;
        state.hooks.values_mut().for_each(|hook| hook.heard = None);
        // Nobody is left who could let the keyboard go.
        state.typing = None;
        state.wanted.clear();
        drop(state);
        self.leaves_asks();
    }

    /// The instance has ended, and the next one is on its way. What a program waits for stays open.
    fn pauses(&self) {
        // What ends one instance after the other isn't given to a third. Its program goes on without
        // an answer, and asks at the computer.
        self.state().hooks.retain(|_, hook| !hook.has_ended_two());
        self.leaves_open();
        self.cards.send_modify(|wanted| wanted.card = None);
        self.nobody_answers(false);
    }

    /// Nobody answers any more what is open, so it is answered here. `over`: its process is gone.
    fn closes(&self, over: bool) {
        let mut state = self.state();
        state.runs = false;
        state.joining = None;
        state.typing = None;
        state.wanted.clear();
        let asks = std::mem::take(&mut state.asks);
        // Each hook prints nothing, so that its program asks at the computer.
        let hooks = std::mem::take(&mut state.hooks);
        drop(state);
        asking::are_over(asks.into_values());
        drop(hooks);
        self.cards.send_modify(|wanted| wanted.card = None);
        self.nobody_answers(over);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::super::tests::{machine, nano};
    use super::*;
    use crate::hold::Client;
    use crate::hub::{Hub, Queued, Who};
    use api::talk::{Ask, AskWhat};
    use kr_wire::{Answer, Got};
    use std::process::{Child, Command};

    /// A follower of a program that sleeps.
    fn follows(module: &Arc<Module>) -> (Cx, Child, Arc<Follower>) {
        let hub = Hub::new(machine());
        hub.typed_at_desk(nano(), 0);
        let cx = Cx::new(hub, "s".to_owned(), Client::without_holder());
        let program = Command::new("sleep").arg("60").spawn().expect("a program");
        let process = process(module, &system::process(program.id()).expect("it runs"));
        let follower = cx.follower(module, process, None, 0, false);
        (cx, program, follower)
    }

    /// A module from the list fails for the last time, and before the one in this `kr` can go on
    /// from there, the program ends.
    #[tokio::test]
    async fn what_waits_for_a_program_that_ended_between_two_modules_is_the_persons() {
        let module = module::silent();
        let (cx, mut program, follower) = follows(&module);
        let message = api::Message { send: "for later".to_owned(), ..api::Message::default() };
        let (of, shows) = (Some(follower.me()), Some(1));
        cx.queue("later", Queued { of, shows, ..talk::queued(message) });
        sleep(LOOK * 2).await;
        assert!(!cx.is_held("later"));

        program.kill().and_then(|()| program.wait()).expect("its end");
        follower.pauses();
        drop(lock(&follower.instance).take());
        follower.goes_on_with(module);
        let held = async {
            while !cx.is_held("later") {
                sleep(Duration::from_millis(50)).await;
            }
        };
        timeout(Duration::from_secs(10), held).await.expect("the message is held");
    }

    /// The phone is too late by less than a moment, again and again.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_phone_that_answers_with_the_desk_hears_that_the_desk_was_faster() {
        let (cx, mut program, follower) = follows(&module::silent());
        for round in 0..10_000 {
            let id = format!("ask-{round}");
            let what = AskWhat::Question { questions: Vec::new() };
            let ask =
                Ask { id: id.clone(), name: None, folder: None, what, files: None, hook: None };
            follower.ask(ask, round);
            let (hub, card) = (Arc::clone(&cx.hub), follower.phones_ask(&id));
            let phone = tokio::spawn(async move {
                let who = Who::Phone { id: "p".to_owned(), name: "Riley's iPhone".to_owned() };
                hub.answer(&who, &card, Answer::Deny { say: None }).await
            });
            // From before the phone's answer to after it.
            let after = Instant::now() + Duration::from_micros(round % 100);
            while Instant::now() < after {
                std::hint::spin_loop();
            }
            follower.unask(&id, api::Over::Here { reply: "No".to_owned() });
            let Got::No { failure } = phone.await.expect("an answer") else { panic!("{round}") };
            assert_eq!(
                failure.text, "Already answered by somebody at the computer: No.",
                "{round}"
            );
        }
        program.kill().and_then(|()| program.wait()).expect("its end");
    }
}
