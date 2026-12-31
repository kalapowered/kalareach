// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! When to push what to which phone. `note` writes the words, `seal` closes them for one phone and
//! `send` hands them to our server. A phone that looks at the session gets nothing.
//!
//! A screen of a program's own, such as its list of models, is often one that somebody opened to
//! read it. It waits until the desk has been left alone, and needs no push while a phone has it in
//! front of it.
//!
//! A turn that ended stays on the phones until somebody has seen the session, on any phone or at the
//! desk. One that ended on a question has a notification of its own: what the session says later
//! comes beside it, and only another question takes its place.

mod note;
mod seal;
mod send;
#[cfg(test)]
mod tests;

use crate::hub::{Hub, Now, Word, now, within};
use crate::link::Tell;
use crate::paths;
use kr_net::IntroError;
use kr_plugin_api::reply::Reply;
use kr_wire::push::{Note, NoteWhat};
use kr_wire::{Ask, AskWhat, Event, Session, SessionKind, SessionState};
pub use note::in_words;
use send::{Out, Sealed};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::broadcast::{self, error::RecvError};
use tokio::sync::{mpsc, oneshot};
use tokio::task::{AbortHandle, JoinSet};
use tokio::time::{Instant, sleep, sleep_until};

/// Somebody who typed at the machine within this long may answer there.
const AT_DESK: Duration = Duration::from_secs(30);
/// How long they get before the phones hear of it.
const DESK_WAIT: Duration = Duration::from_secs(10);
/// Somebody who typed at the machine within this long may well see a short turn end there.
const WATCHING: Duration = Duration::from_secs(120);
/// A screen of the program's own that came up this soon after a key at the desk was opened by the
/// person there.
const OPENED: Duration = Duration::from_secs(5);
/// An agent's turn that took longer than this is worth a push when it ends, even then.
const LONG_TURN: Duration = Duration::from_secs(30);
/// Of the words that an agent has for the person, at most one rings in this time: the last. The same
/// for its questions, which make no room for other words.
const BETWEEN: Duration = Duration::from_secs(10);
/// While an ask is open: who has stopped looking, or has only now given a pass.
const LOOK_AGAIN: Duration = Duration::from_secs(2);
/// A phone whose link dies without a word seems to look for up to half a minute.
const SURE: Duration = Duration::from_secs(35);
/// How many rung phones the record keeps.
const RANG: usize = 1000;
/// After a start, what asks a question connects again, and an agent's follower gets ten seconds for
/// each try. Until it has all had this long, a list of what waits may be missing some, and phones
/// would take those off their screens.
const BACK: Duration = Duration::from_secs(60);
/// A phone that had a session open connects again after a start. Until then it seems not to look, and
/// would ring for what the person has in front of them.
const PHONES_BACK: Duration = Duration::from_secs(10);
const FIRST_WAIT: Duration = Duration::from_secs(1);
const LONGEST_WAIT: Duration = Duration::from_secs(60);
const DAY: u64 = 24 * 60 * 60;

/// How a push goes out: whether it rings, how long Apple or Google keep it, and how long we keep
/// trying while our server can't be reached.
#[derive(Clone, Copy)]
struct Kind {
    /// No use any more once the agent has gone on.
    until_next: bool,
    loud: bool,
    ttl: u64,
    tries: Duration,
}

/// Tried for as long as the ask is open: the task is stopped when it ends.
const ASK: Kind =
    Kind { loud: true, ttl: DAY, tries: Duration::from_secs(30 * DAY), until_next: false };
const OVER: Kind = Kind { loud: false, tries: Duration::from_secs(120), ..ASK };
/// For a turn that somebody has seen. Nothing else says so to a phone that isn't looking.
const SEEN: Kind = Kind { tries: Duration::from_secs(DAY), ..OVER };
const WORD: Kind = Kind { tries: Duration::from_secs(600), ..ASK };
const FINISHED: Kind = Kind { until_next: true, ..WORD };
const PAIRED: Kind = Kind { ttl: 7 * DAY, tries: Duration::from_secs(3600), ..ASK };

/// Watches the hub and pushes to the phones that don't look.
pub async fn run(hub: Arc<Hub>) {
    // Without a link the words are let go of here.
    let (Some(words), Some(link)) = (hub.words(), hub.link().cloned()) else { return };
    let tells = link.tells();
    let record = Some(paths::root().join("pushed.json"));
    watch(Arc::new(Pusher::new(hub, send::Server::new(link), record)), tells, words).await;
}

async fn watch<O: Out>(
    pusher: Arc<Pusher<O>>,
    mut tells: broadcast::Receiver<Tell>,
    mut words: mpsc::UnboundedReceiver<Word>,
) {
    let mut seen = Seen::default();
    let (now, mut changes) = pusher.hub.watch();
    pusher.catch_up(&mut seen, now);
    let mut pairing = true;
    let mut left = true;
    loop {
        tokio::select! {
            () = sleep_until(pusher.lists_from), if left => {
                left = false;
                pusher.take_back();
            }
            event = changes.recv() => match event {
                Ok(event) => pusher.event(&mut seen, event),
                Err(RecvError::Lagged(_)) => {
                    let (now, again) = pusher.hub.watch();
                    changes = again;
                    pusher.catch_up(&mut seen, now);
                }
                Err(RecvError::Closed) => return,
            },
            Some(word) = words.recv() => pusher.word(&mut seen, word),
            told = tells.recv(), if pairing => match told {
                Ok(Tell::Paired { phone, name }) => {
                    tokio::spawn(pusher.clone().paired(phone, name));
                }
                Ok(Tell::CodeUsed) => pusher.code_used(),
                Ok(Tell::Removed { name }) => pusher.removed(name),
                Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => pairing = false,
            },
        }
    }
}

/// What the watcher remembers.
#[derive(Default)]
struct Seen {
    /// Asks that a task looks after. Dropping the sender tells it that the ask is over.
    open: HashMap<String, oneshot::Sender<()>>,
    /// Since when each session's turn runs.
    working: HashMap<String, u64>,
    /// Each session's last word, and its last question.
    words: HashMap<(String, bool), Telling>,
}

/// A word on its way to the phones.
struct Telling {
    rings: Instant,
    /// Set by whoever comes first: the task when it rings, or a newer word that takes its place.
    settled: Arc<AtomicBool>,
    /// Waits until it may ring, and then for our server.
    task: AbortHandle,
    /// The one before, which our server may not have yet. It goes once this one rings.
    before: Option<AbortHandle>,
}

/// When its last turn ended, if nothing came after it.
fn ended_at(session: &Session) -> Option<u64> {
    match session.state {
        SessionState::Finished { at, .. } => Some(at),
        _ => None,
    }
}

/// The notification of a turn that ended.
struct Turn {
    /// What it replaces on a phone is what has the same name.
    name: String,
    session: String,
    at: u64,
}

impl Turn {
    fn of(note: &Note) -> Turn {
        let how = if note.asks { "asks" } else { "finished" };
        let name = format!("{how}-{}", note.session);
        Turn { name, session: note.session.clone(), at: note.at }
    }

    fn asks(&self) -> bool {
        self.name.starts_with("asks-")
    }

    /// As the record of what rang has it.
    fn key(&self) -> String {
        format!("{}@{}", self.name, self.at)
    }

    /// None for an ask.
    fn kept(key: &str) -> Option<Turn> {
        let (name, at) = key.rsplit_once('@')?;
        let session = name.strip_prefix("asks-").or_else(|| name.strip_prefix("finished-"))?;
        Some(Turn { name: name.to_owned(), session: session.to_owned(), at: at.parse().ok()? })
    }
}

struct Pusher<O> {
    hub: Arc<Hub>,
    out: O,
    /// Which phone rang for which ask and may still show it. No phone rings twice for one.
    rang: Mutex<VecDeque<(String, String)>>,
    /// The file that keeps that over a restart.
    record: Option<PathBuf>,
    /// When the turn ended that each such notification is about, by its name.
    turns: Mutex<HashMap<String, u64>>,
    /// From when on pushes say what waits.
    lists_from: Instant,
    /// From when on a phone that doesn't look rings.
    rings_from: Instant,
}

/// What became of a push.
#[derive(Debug, PartialEq)]
enum Done {
    /// It is with Apple or Google, or it is no use any more.
    Yes,
    /// Not now: the phone looks at the session, or its pass is gone until it gives a new one.
    No,
}

impl<O: Out> Pusher<O> {
    fn new(hub: Arc<Hub>, out: O, record: Option<PathBuf>) -> Self {
        let bytes = record.as_ref().and_then(|file| std::fs::read(file).ok());
        let rang = bytes.and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default();
        let now = Instant::now();
        let (lists_from, rings_from) = (now + BACK, now + PHONES_BACK);
        let turns = Mutex::default();
        Self { hub, out, rang: Mutex::new(rang), record, turns, lists_from, rings_from }
    }

    fn event(self: &Arc<Self>, seen: &mut Seen, event: Event) {
        match event {
            Event::Ask { ask } => self.asked(seen, ask),
            Event::AskOver { ask, .. } => {
                seen.open.remove(&ask);
            }
            Event::Session { session } => self.changed(seen, session),
            Event::Ended { session } => {
                seen.working.remove(&session);
                seen.words.retain(|(of, _), _| *of != session);
            }
            _ => {}
        }
    }

    /// Takes in everything as it is now, at the start and after falling behind.
    fn catch_up(self: &Arc<Self>, seen: &mut Seen, now: Now) {
        seen.open.retain(|id, _| now.asks.iter().any(|ask| ask.id == *id));
        for ask in now.asks {
            self.asked(seen, ask);
        }
        for session in now.sessions {
            self.changed(seen, session);
        }
    }

    fn asked(self: &Arc<Self>, seen: &mut Seen, ask: Ask) {
        // Nobody has to hear of what they opened themselves. It may stand where a dialog stood.
        if ask.what.is_page() {
            seen.open.remove(&ask.id);
            return;
        }
        if seen.open.contains_key(&ask.id) {
            return;
        }
        let (open, over) = oneshot::channel();
        seen.open.insert(ask.id.clone(), open);
        tokio::spawn(self.clone().ask(ask, over));
    }

    fn rung(&self, ask: &str) -> HashSet<String> {
        let rang = self.rang.lock().unwrap_or_else(PoisonError::into_inner);
        rang.iter().filter(|(of, _)| of == ask).map(|(_, phone)| phone.clone()).collect()
    }

    /// Written only once our server has the push, so that one which never got out is tried again
    /// after a restart.
    fn remember(&self, ask: &str, phone: String) {
        let mut rang = self.rang.lock().unwrap_or_else(PoisonError::into_inner);
        rang.push_back((ask.to_owned(), phone));
        if rang.len() > RANG {
            rang.pop_front();
        }
        self.write(&rang);
    }

    /// Its notification is off that phone.
    fn forget(&self, ask: &str, phone: &str) {
        let mut rang = self.rang.lock().unwrap_or_else(PoisonError::into_inner);
        let before = rang.len();
        rang.retain(|(of, on)| of != ask || on != phone);
        if rang.len() != before {
            self.write(&rang);
        }
    }

    /// From now on this is what the notification of its name is about. False if it is about this turn
    /// already, or about a later one.
    fn begin(&self, turn: &Turn) -> bool {
        {
            let mut turns = self.turns();
            if turns.get(&turn.name).is_some_and(|at| *at >= turn.at) {
                return false;
            }
            turns.insert(turn.name.clone(), turn.at);
        }
        let mut rang = self.rang.lock().unwrap_or_else(PoisonError::into_inner);
        let before = rang.len();
        let earlier = |other: Turn| other.name == turn.name && other.at != turn.at;
        rang.retain(|(of, _)| !Turn::kept(of).is_some_and(earlier));
        if rang.len() != before {
            self.write(&rang);
        }
        true
    }

    fn is_last(&self, turn: &Turn) -> bool {
        self.turns().get(&turn.name) == Some(&turn.at)
    }

    fn turns(&self) -> MutexGuard<'_, HashMap<String, u64>> {
        self.turns.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self, rang: &VecDeque<(String, String)>) {
        let Some(file) = &self.record else { return };
        let json = serde_json::to_vec(rang).expect("strings always serialise");
        if let Err(error) = std::fs::write(file, json) {
            tracing::warn!("couldn't write {}: {error}", file.display());
        }
    }

    fn changed(self: &Arc<Self>, seen: &mut Seen, session: Session) {
        match session.state {
            SessionState::Working { since } => {
                seen.working.entry(session.id).or_insert(since);
            }
            SessionState::Finished { at, failed } => {
                let Some(since) = seen.working.remove(&session.id) else { return };
                let long = u128::from(at.saturating_sub(since)) > LONG_TURN.as_millis();
                let watched = !long && self.typed_within(&session.id, WATCHING);
                if !watched && session.kind == SessionKind::Agent {
                    tokio::spawn(self.clone().finished(session, at, failed));
                }
            }
            // A question in the middle of a turn doesn't end it.
            SessionState::NeedsYou { .. } => {}
            SessionState::Idle | SessionState::Unknown => {
                seen.working.remove(&session.id);
            }
        }
    }

    fn at_desk(&self, session: &str) -> bool {
        self.typed_within(session, AT_DESK)
    }

    fn typed_within(&self, session: &str, time: Duration) -> bool {
        self.hub.desk(session).is_some_and(|desk| within(time, desk.typed))
    }

    /// Whether it came up just after a key at the desk.
    fn came_of_a_key(&self, ask: &Ask) -> bool {
        self.hub.desk(&ask.session).is_some_and(|desk| {
            u128::from(ask.since.saturating_sub(desk.typed)) < OPENED.as_millis()
        })
    }

    /// The pairing ids of the phones that can be pushed to.
    fn phones(&self) -> Vec<String> {
        self.out.phones().into_iter().map(|phone| phone.phone).collect()
    }

    /// Tells the phones, and takes it off them again when the ask is over.
    async fn ask(self: Arc<Self>, ask: Ask, mut over: oneshot::Receiver<()>) {
        // The phones that have it, or are about to. After a restart some have it already.
        let mut told = self.rung(&ask.id);
        let screen = matches!(ask.what, AskWhat::InTerminal { .. });
        if told.is_empty() && screen && self.came_of_a_key(&ask) {
            // They have it in front of them. The phones hear of it once they have left it there.
            while self.typed_within(&ask.session, WATCHING) {
                tokio::select! {
                    () = sleep(LOOK_AGAIN) => {}
                    _ = &mut over => return,
                }
            }
        } else if told.is_empty() && self.at_desk(&ask.session) {
            tokio::select! {
                () = sleep(DESK_WAIT) => {}
                _ = &mut over => return,
            }
        }
        let shown = Arc::new(note::ask(&self.hub.machine(), &ask));
        let mut ringing = JoinSet::new();
        loop {
            let back = Instant::now() >= self.rings_from;
            let looking = self.hub.lookers(&ask.session);
            // One phone that has such a screen in front of it is enough: the person is there.
            let there = screen && !looking.is_empty();
            for phone in self.phones() {
                if back && !there && !looking.contains(&phone) && told.insert(phone.clone()) {
                    let push = self.clone().deliver(phone, shown.clone(), ask.id.clone(), ASK);
                    ringing.spawn(push);
                }
            }
            tokio::select! {
                _ = &mut over => break,
                () = sleep(LOOK_AGAIN) => {}
                Some(Ok((phone, done))) = ringing.join_next() => match done {
                    Done::Yes => self.remember(&ask.id, phone),
                    Done::No => {
                        told.remove(&phone);
                    }
                },
            }
        }
        ringing.shutdown().await;
        // The quiet push also takes the place of a loud one that Apple or Google still hold.
        let quiet = Arc::new(note::over(&shown, &ask.id));
        for phone in told {
            tokio::spawn(self.clone().off(phone, quiet.clone(), vec![ask.id.clone()]));
        }
    }

    /// What phones rang for before this start and nobody asks any more goes off their screens: it
    /// ended while no main process ran, or the version before this one called it something else. One
    /// push for a phone is enough, because it says all that still waits.
    fn take_back(self: &Arc<Self>) {
        let (at, open) = self.hub.open_asks();
        let mut over: HashMap<String, Vec<String>> = HashMap::new();
        let rang = self.rang.lock().unwrap_or_else(PoisonError::into_inner).clone();
        for (ask, phone) in rang {
            if let Some(turn) = Turn::kept(&ask) {
                self.begin_again(turn);
            } else if !open.contains(&ask) {
                over.entry(phone).or_default().push(ask);
            }
        }
        for (phone, asks) in over {
            let last = asks.last().expect("one at least");
            let quiet = Arc::new(note::gone(&self.hub.machine(), last, at));
            tokio::spawn(self.clone().off(phone, quiet, asks));
        }
    }

    /// Takes the notifications of these asks off a phone. `quiet` says that the last of them is over.
    async fn off(self: Arc<Self>, phone: String, quiet: Arc<Note>, asks: Vec<String>) {
        let last = asks.last().expect("one at least").clone();
        let (phone, done) = self.clone().deliver(phone, quiet, last, OVER).await;
        if done == Done::Yes {
            asks.iter().for_each(|ask| self.forget(ask, &phone));
        }
    }

    async fn finished(self: Arc<Self>, session: Session, at: u64, failed: bool) {
        // The next turn can begin of itself, and what this one asked waits all the same.
        let mut shown = self.ended(&session, at, failed);
        sleep_until(self.rings_from).await;
        if self.at_desk(&session.id) {
            sleep(DESK_WAIT).await;
        }
        // Its last words may have come only now.
        let last = self.hub.session(&session.id).filter(|now| ended_at(now) == Some(at));
        if let Some(last) = last {
            shown = self.ended(&last, at, failed);
        }
        self.rings(Arc::new(shown)).await;
    }

    /// Rings for the end of a turn, and takes that back once somebody has seen the session.
    async fn rings(self: Arc<Self>, shown: Arc<Note>) {
        if self.in_front(&shown.session).await || self.superseded(&shown, FINISHED) {
            return;
        }
        let phones = self.out.phones().into_iter().filter(|to| to.finished);
        let told: HashSet<_> = phones.map(|to| to.phone).collect();
        let turn = Turn::of(&shown);
        if told.is_empty() || !self.begin(&turn) {
            return;
        }
        let mut ringing = JoinSet::new();
        for phone in &told {
            let (phone, name) = (phone.clone(), turn.name.clone());
            ringing.spawn(self.clone().deliver(phone, shown.clone(), name, FINISHED));
        }
        self.until_seen(turn, told, ringing).await;
    }

    /// Whether a phone shows the session, and goes on to for long enough to be there for sure.
    async fn in_front(&self, session: &str) -> bool {
        let sure = Instant::now() + SURE;
        while !self.hub.lookers(session).is_empty() {
            if Instant::now() >= sure {
                return true;
            }
            sleep(LOOK_AGAIN).await;
        }
        false
    }

    fn ended(&self, session: &Session, at: u64, failed: bool) -> Note {
        let reply = self.hub.last_wrote(&session.id);
        let mut shown = note::finished(&self.hub.machine(), session, &reply, at, failed);
        // The phones can have that question already, as a word that nothing was written after.
        if shown.asks && session.line.trim() == Reply::read(&reply).closing() {
            shown.at = self.hub.asks_since(&session.id).unwrap_or(at);
        }
        shown
    }

    /// Takes the notification of a turn off the phones that have it, or are about to, once somebody
    /// has seen the session or it has ended.
    async fn until_seen(
        self: Arc<Self>,
        turn: Turn,
        mut told: HashSet<String>,
        mut ringing: JoinSet<(String, Done)>,
    ) {
        while !self.is_met(&turn) && !self.hub.has_ended(&turn.session) {
            if told.is_empty() || !self.is_last(&turn) {
                return;
            }
            tokio::select! {
                () = sleep(LOOK_AGAIN) => {}
                Some(Ok((phone, done))) = ringing.join_next() => match done {
                    Done::Yes if self.is_last(&turn) => self.remember(&turn.key(), phone),
                    Done::Yes => {}
                    Done::No => {
                        told.remove(&phone);
                    }
                },
            }
        }
        ringing.shutdown().await;
        if self.is_last(&turn) {
            self.take_off(&turn, told);
        }
    }

    fn is_met(&self, turn: &Turn) -> bool {
        self.hub.met_since(&turn.session, turn.at)
            || !turn.asks() && self.hub.closed_since(&turn.session, turn.at)
    }

    /// A phone that shows the session has done so itself.
    fn take_off(self: &Arc<Self>, turn: &Turn, told: HashSet<String>) {
        let looking = self.hub.lookers(&turn.session);
        let quiet = Arc::new(note::gone(&self.hub.machine(), &turn.name, turn.at));
        for phone in told {
            if looking.contains(&phone) {
                self.forget(&turn.key(), &phone);
                continue;
            }
            let (pusher, key, name) = (self.clone(), turn.key(), turn.name.clone());
            let off = self.clone().deliver(phone, quiet.clone(), name, SEEN);
            tokio::spawn(async move {
                let (phone, done) = off.await;
                if done == Done::Yes {
                    pusher.forget(&key, &phone);
                }
            });
        }
    }

    /// Looks after the notification of a turn that ended before this start.
    fn begin_again(self: &Arc<Self>, turn: Turn) {
        // One that ended since then is looked after already.
        if !self.begin(&turn) {
            return;
        }
        let told = self.rung(&turn.key());
        if self.hub.session(&turn.session).is_some() || self.hub.is_silent(&turn.session) {
            tokio::spawn(self.clone().until_seen(turn, told, JoinSet::new()));
        } else {
            self.take_off(&turn, told);
        }
    }

    /// The agent has something to say, whether it goes on or not.
    fn word(self: &Arc<Self>, seen: &mut Seen, word: Word) {
        let now = Instant::now();
        let mut rings = if self.at_desk(&word.session) { now + DESK_WAIT } else { now };
        rings = rings.max(self.rings_from);
        let mut before = None;
        let of = (word.session.clone(), Reply::read(&word.text).asks().is_some());
        if let Some(last) = seen.words.remove(&of) {
            let rang = last.settled.swap(true, Ordering::SeqCst);
            (rings, before) = match rang {
                true => (rings.max(last.rings + BETWEEN), Some(last.task)),
                // It still waits, and makes room for this one.
                false => (rings.max(last.rings), last.before),
            };
        }
        let settled = Arc::default();
        let tell = self.clone().tell(word, rings, Arc::clone(&settled), before.clone());
        let task = tokio::spawn(tell).abort_handle();
        seen.words.insert(of, Telling { rings, settled, task, before });
    }

    async fn tell(
        self: Arc<Self>,
        word: Word,
        rings: Instant,
        settled: Arc<AtomicBool>,
        before: Option<AbortHandle>,
    ) {
        let session = &word.session;
        // Whoever has it on the screen meanwhile has read it when it rings.
        let mut read = HashSet::new();
        loop {
            read.extend(self.hub.lookers(session));
            let now = Instant::now();
            if now >= rings || settled.load(Ordering::SeqCst) {
                break;
            }
            sleep_until(rings.min(now + LOOK_AGAIN)).await;
        }
        // Somebody typed there since, and has the words in front of them.
        if self.at_desk(session) && self.hub.desk(session).is_some_and(|desk| desk.typed > word.at)
        {
            return;
        }
        if settled.swap(true, Ordering::SeqCst) {
            return;
        }
        if let Some(before) = before {
            before.abort();
        }
        let folder = self.hub.session(session).map(|session| session.folder).unwrap_or_default();
        let shown = Arc::new(note::word(&self.hub.machine(), &word, &folder));
        if shown.asks {
            // It stays until somebody has seen it, whatever is said after it.
            tokio::spawn(self.clone().rings(shown));
            return;
        }
        // Dropped with this task.
        let mut out = JoinSet::new();
        for phone in self.phones().into_iter().filter(|phone| !read.contains(phone)) {
            // Each stays on the phone until it is read.
            let name = format!("word-{session}-{}", word.at);
            out.spawn(self.clone().deliver(phone, shown.clone(), name, WORD));
        }
        while out.join_next().await.is_some() {}
    }

    /// Tells the phones that were paired before about the new one.
    async fn paired(self: Arc<Self>, new: String, name: String) {
        let shown = Arc::new(note::paired(&self.hub.machine(), &new, &name, now()));
        for phone in self.phones().into_iter().filter(|phone| *phone != new) {
            let name = format!("paired-{new}");
            tokio::spawn(self.clone().deliver(phone, shown.clone(), name, PAIRED));
        }
    }

    /// Tells every paired phone, the one that used the code included.
    fn code_used(self: &Arc<Self>) {
        let at = now();
        let shown = Arc::new(note::code_used(&self.hub.machine(), at));
        for phone in self.phones() {
            let name = format!("code-{at}");
            tokio::spawn(self.clone().deliver(phone, shown.clone(), name, PAIRED));
        }
    }

    /// Tells the phones that are left that the account removed one.
    fn removed(self: &Arc<Self>, name: String) {
        let at = now();
        let shown = Arc::new(note::removed(&self.hub.machine(), &name, at));
        let id = format!("removed-{at}-{name}");
        for phone in self.phones() {
            let name = id.clone();
            tokio::spawn(self.clone().deliver(phone, shown.clone(), name, PAIRED));
        }
    }

    /// It is no use any more. Somebody has seen the finished session, or the agent went on: a question
    /// that it asked stays open then. Or what is to be taken away has made room for a later turn's.
    fn superseded(&self, note: &Note, kind: Kind) -> bool {
        let went_on = || {
            let now = self.hub.session(&note.session);
            !note.asks && now.is_some_and(|session| ended_at(&session) != Some(note.at))
        };
        match &note.what {
            NoteWhat::Finished => {
                self.hub.has_ended(&note.session)
                    || kind.until_next && (self.hub.met_since(&note.session, note.at) || went_on())
            }
            NoteWhat::Over { ask } => self.turns().get(ask).is_some_and(|at| *at != note.at),
            _ => false,
        }
    }

    /// Hands one note for one phone to our server, again and again if that fails. `name` is what
    /// the push replaces: a later one of the same name takes its place on the phone.
    async fn deliver(
        self: Arc<Self>,
        phone: String,
        note: Arc<Note>,
        name: String,
        kind: Kind,
    ) -> (String, Done) {
        let end = Instant::now() + kind.tries;
        let mut wait = FIRST_WAIT;
        // The log says once why a push didn't go out, however often it is tried.
        let mut said = false;
        loop {
            // Looked up each time: the phone may be removed, or have a new pass by now.
            let found = self.out.phones().into_iter().find(|other| other.phone == phone);
            let Some(to) = found else { return (phone, Done::No) };
            if note.what == NoteWhat::Finished && !to.finished {
                return (phone, Done::Yes);
            }
            if kind.loud && self.hub.lookers(&note.session).contains(&phone) {
                return (phone, Done::No);
            }
            if self.superseded(&note, kind) {
                return (phone, Done::Yes);
            }
            let mut out = Note::clone(&note);
            if !to.card {
                out.whole = None;
            }
            let (sent, open) = self.hub.open_asks();
            out.sent = sent;
            out.open = (Instant::now() >= self.lists_from).then_some(open);
            let Some(sealed) = seal::seal(&to.pass.key, &note::bytes(&out)) else {
                tracing::warn!("{} gave a key for notifications that is none", to.name);
                return (phone, Done::Yes);
            };
            // Any other name than an ask's would tell our server which session or phone it is.
            let id = match note.what {
                NoteWhat::Finished
                | NoteWhat::Paired { .. }
                | NoteWhat::CodeUsed
                | NoteWhat::Removed { .. } => kr_net::hidden_id(&to.pass.key, &name),
                _ => kr_net::ask_id(&to.pass.key, &name),
            };
            let push = Sealed { note: &sealed, id: &id, loud: kind.loud, ttl: kind.ttl };
            match self.out.push(&to.pass.pass, &push).await {
                Ok(()) => {
                    tracing::info!("a notification for {} went out", to.name);
                    return (phone, Done::Yes);
                }
                Err(IntroError::Refused(410)) => {
                    self.out.gone(&to);
                    return (phone, Done::No);
                }
                Err(error @ IntroError::Refused(400 | 403 | 413)) => {
                    tracing::warn!("a notification for {}: {error}", to.name);
                    return (phone, Done::Yes);
                }
                Err(error) if !said => {
                    said = true;
                    tracing::info!("a notification for {} waits to be sent: {error}", to.name);
                }
                Err(_) => {}
            }
            if Instant::now() >= end {
                return (phone, Done::Yes);
            }
            sleep(wait).await;
            wait = (wait * 2).min(LONGEST_WAIT);
        }
    }
}
