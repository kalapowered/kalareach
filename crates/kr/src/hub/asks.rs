// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What waits for a person. The first answer wins, and an answer always names its ask.
//!
//! The process that asks owns the ask: an agent's hook, or the module that talks to its API. It
//! makes the random id and keeps it when it has to connect again. This is only the list.

use super::session::now;
use super::terminal_card::new_id;
use super::{Hub, State, Who};
use crate::change::{self, Files};
use crate::hub::call::no;
use crate::{paths, really};
use kr_net::hidden;
use kr_wire::{Answer, Ask, AskOver, AskWhat, Event, Got, MAX_FRAME, Question, Why};
use serde::Serialize;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio::time::{timeout, timeout_at};

/// The most of a command or a change that an ask carries: what a person can still look through.
const MOST: usize = 256 * 1024;
/// The most that a whole ask takes on its way to a phone, so that several go into one frame.
const LARGEST: usize = 1024 * 1024;
/// For what a frame has around them.
pub const SPARE: usize = 1024;
/// What is left of each text of one that takes more.
const LEFT: usize = 32 * 1024;

/// Cuts an ask down to what a phone takes, and notes in it if a person sees less than all of it.
fn fit(ask: &mut Ask) {
    ask.partly_shown |= bound(&mut ask.what);
    if size(ask) <= LARGEST {
        return;
    }
    ask.partly_shown = true;
    let less = |text: &mut String| text.truncate(text.floor_char_boundary(LEFT));
    [&mut ask.app_name, &mut ask.folder, &mut ask.changed].into_iter().for_each(less);
    match &mut ask.what {
        // A phone can still say no to it.
        AskWhat::Permission { title, detail, why, diff, always, .. } => {
            [title, detail].into_iter().for_each(less);
            (*why, *diff) = (None, None);
            always.clear();
        }
        // Nobody asks anything there, and it can still be closed.
        AskWhat::InTerminal { text, rows, page: Some(page), .. } => {
            [text, page].into_iter().for_each(less);
            *rows = vec!["This is too long for a phone.".to_owned()];
        }
        // Half of the choices, or of a screen, would be another question.
        what => {
            *what = AskWhat::in_terminal("This is too long for a phone. Answer it in Terminal.");
        }
    }
}

pub fn size(of: &impl Serialize) -> usize {
    serde_json::to_vec(of).map_or(0, |json| json.len())
}

/// Splits off the asks that don't fit into one frame with the rest of it.
pub fn split_asks(asks: &mut Vec<Ask>, rest: &impl Serialize) -> Vec<Ask> {
    let mut all = SPARE + size(rest);
    let fits = |ask: &&Ask| {
        all += size(ask) + 1;
        all <= MAX_FRAME
    };
    asks.split_off(asks.iter().take_while(fits).count())
}

/// Cuts what an ask would do, and says whether somebody who reads it sees less than
/// all of it: it was cut, or it holds characters that don't show.
fn bound(what: &mut AskWhat) -> bool {
    let AskWhat::Permission { detail, diff, .. } = what else { return false };
    let unseen = |c: char| c.is_control() && !matches!(c, '\n' | '\r' | '\t');
    let mut partly = false;
    for text in [Some(detail), diff.as_mut()].into_iter().flatten() {
        let end = text.floor_char_boundary(MOST);
        partly |= end < text.len();
        text.truncate(end);
        partly |= hidden(text) || text.chars().any(unseen);
    }
    partly
}

/// How long the agent has to take an answer before the phone hears that it didn't work. Longer than
/// an agent's own wait for its hook, so that a phone never hears "no" about what still goes through.
const TAKE: Duration = Duration::from_secs(16);
/// How long after its start the main process waits for an ask that it doesn't know. Whoever asked
/// the one before asks again within a few seconds, under the same id.
const AGAIN: Duration = Duration::from_secs(10);
/// How long after its start the phones wait for all of those. A phone gives up a line on which
/// nothing comes for eight seconds, and the answer that it brings is to meet a question that takes
/// longer.
const PHONES_WAIT: Duration = Duration::from_secs(5);
/// For this long after its start an ask may be one that the main process before this one had, and
/// waits as long as that did: a plugin gets ten seconds for each try to come back. Later the same id
/// is a dialog that has come up once more.
const BACK: Duration = Duration::from_secs(60);

/// An answer. Call [`Reply::taken`] when the agent really has it.
pub struct Reply {
    pub answer: Answer,
    told: oneshot::Sender<Told>,
}

/// What became of an answer, as whoever asked knows it.
enum Told {
    Taken,
    Unsure,
    Refused(String),
}

impl Reply {
    /// Tells the phone that it worked. Dropping the reply tells it that it didn't.
    pub fn taken(self) {
        let _ = self.told.send(Told::Taken);
    }

    /// Tells the phone that nobody knows whether it worked.
    pub fn unsure(self) {
        let _ = self.told.send(Told::Unsure);
    }

    /// Tells the phone why the answer doesn't count. The ask is over.
    pub fn refused(self, why: impl Into<String>) {
        let _ = self.told.send(Told::Refused(why.into()));
    }
}

/// One key that a phone pressed on what an ask shows.
pub struct Tap {
    pub key: String,
    /// The picture of the screen that the phone had when it pressed.
    pub seen: u64,
    /// Where to say what became of it.
    pub done: oneshot::Sender<Got>,
}

/// Which phone gave which answer. A phone that lost the reply sends the same again.
type From = Option<(String, Answer)>;

struct Open {
    ask: Ask,
    /// Gone while an answer is on its way to the agent.
    to: Option<oneshot::Sender<Reply>>,
    /// Whose answer is on its way.
    from: From,
    /// Where the keys go, for what is asked in the terminal.
    taps: mpsc::UnboundedSender<Tap>,
}

/// How an ask ended, for an answer that comes too late.
struct Over {
    ask: String,
    how: AskOver,
    /// The answer that the agent took, if it was a phone's.
    from: From,
    /// Nobody knows whether the agent took the answer.
    unsure: bool,
}

#[derive(Default)]
pub struct Asks {
    open: BTreeMap<String, Open>,
    over: Vec<Over>,
    /// A phone has been told what waits. What comes back from before the last start after that was
    /// missing there, so the phone took it for over.
    told: bool,
    /// What has another name since then, by each one that it had.
    pub names: BTreeMap<String, String>,
}

impl Asks {
    /// The one that has waited longest in this session.
    pub fn waiting(&self, session: &str) -> Option<&Ask> {
        self.open
            .values()
            .map(|open| &open.ask)
            .filter(|ask| ask.session == session && !ask.what.is_page())
            .min_by_key(|ask| ask.since)
    }

    /// What the phones call it now.
    fn named(&self, id: &str) -> String {
        self.names.get(id).map_or(id, String::as_str).to_owned()
    }

    fn rename(&mut self, id: &str, new: &str) {
        for name in self.names.values_mut().filter(|name| *name == id) {
            new.clone_into(name);
        }
        self.names.insert(id.to_owned(), new.to_owned());
    }

    fn knows(&self, id: &str) -> bool {
        let id = &self.named(id);
        self.open.contains_key(id) || self.over.iter().any(|over| over.ask == *id)
    }

    /// Since when each of them has waited in this session.
    fn waiting_since(&self, session: &str) -> impl Iterator<Item = (String, u64)> {
        let asks = self.open.values().map(|open| &open.ask);
        asks.filter(move |ask| ask.session == session).map(|ask| (ask.id.clone(), ask.since))
    }

    pub fn open(&self) -> Vec<Ask> {
        let mut asks: Vec<Ask> = self.open.values().map(|open| open.ask.clone()).collect();
        asks.sort_by_key(|ask| ask.since);
        asks
    }
}

/// An open ask, held by the module that asked. Dropping it takes the ask back from every phone.
pub struct AskTicket {
    hub: Arc<Hub>,
    id: String,
    reply: Option<oneshot::Receiver<Reply>>,
    taps: mpsc::UnboundedReceiver<Tap>,
}

impl AskTicket {
    /// What the phones call it.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The way that the first answer comes, for whoever keeps the ticket elsewhere.
    pub fn answers(&mut self) -> Option<oneshot::Receiver<Reply>> {
        self.reply.take()
    }

    /// The keys that phones press on this ask. It stays open through them.
    pub fn taps(&mut self) -> &mut mpsc::UnboundedReceiver<Tap> {
        &mut self.taps
    }

    /// Shows something else under the same number.
    pub fn show(&self, what: AskWhat) {
        self.hub.ask_shows(&self.id, what);
    }

    /// The person answered in the program itself.
    pub fn answered_here(self, reply: impl Into<String>) {
        let how = AskOver::Answered { by: None, reply: reply.into() };
        self.hub.ask_over(&self.id, how, None, false);
    }
}

impl Drop for AskTicket {
    fn drop(&mut self) {
        self.hub.ask_dropped(&self.id);
    }
}

/// Ends an ask that is being answered, also when whoever answers stops waiting.
struct Ending<'a> {
    hub: &'a Hub,
    id: &'a str,
    how: AskOver,
    from: From,
    unsure: bool,
}

impl Drop for Ending<'_> {
    fn drop(&mut self) {
        let how = std::mem::replace(&mut self.how, AskOver::Gone);
        self.hub.ask_over(self.id, how, self.from.take(), self.unsure);
    }
}

impl Hub {
    /// The ids of what waits for a person, and when that was so.
    pub fn open_asks(&self) -> (u64, Vec<String>) {
        let state = self.state();
        let waits = state.asks.open.iter().filter(|(_, open)| !open.ask.what.is_page());
        (now(), waits.map(|(id, _)| id.clone()).collect())
    }

    /// The ask about a change to these files as a phone will show it, still without an id: also
    /// says how much changes, and whether all of it has to be seen before it is allowed.
    pub fn change_ask(
        &self,
        session: &str,
        app_name: &str,
        what: AskWhat,
        files: &Files,
        folder: Option<&str>,
    ) -> Ask {
        let info = self.session(session);
        let folder = folder.or(info.as_ref().map(|info| info.folder.as_str()));
        let folder = folder.unwrap_or_default().to_owned();
        let changed = match &what {
            AskWhat::Permission { diff: Some(diff), .. } if !files.paths.is_empty() => {
                change::size(diff, files)
            }
            _ => String::new(),
        };
        // A change with nothing to show for it can't be seen before it is allowed.
        let nothing = !files.paths.is_empty() && changed.is_empty();
        let (risky, notes) = change::look(files, &folder, &paths::home());
        // Where a name leads nowhere that we can look, it may lead anywhere.
        let unchecked = notes.iter().any(|(_, note)| note.contains(really::UNCHECKED));
        let see_first = nothing || risky || unchecked;
        let mut what = what;
        // Nobody allows what leads elsewhere than the card says.
        let odd = really::noted(&mut what, files, &notes);
        Ask {
            id: String::new(),
            session: session.to_owned(),
            app: info.as_ref().and_then(|info| info.app.clone()).unwrap_or_default(),
            app_name: app_name.to_owned(),
            folder,
            // The hub says when.
            since: 0,
            what,
            // A change that has to be seen is not seen where part of it is in none of its lines. The
            // hub adds what it has to cut.
            partly_shown: odd || see_first && files.unshown,
            see_first,
            changed,
        }
    }

    /// What waits for the person in this session, for the next main process, and since when.
    pub(super) fn asked(&self, state: &State, session: &str) -> BTreeMap<String, u64> {
        let live = state.sessions.get(session).filter(|_| self.since.elapsed() < BACK);
        // What was asked before the last start may still be on its way.
        let mut asked = live.map(|live| live.asked.clone()).unwrap_or_default();
        asked.extend(state.asks.waiting_since(session));
        asked
    }

    /// The names that these had, for the next main process.
    pub(super) fn names(state: &State, asked: &BTreeMap<String, u64>) -> BTreeMap<String, String> {
        let names = state.asks.names.iter().filter(|(_, now)| asked.contains_key(*now));
        names.map(|(id, now)| (id.clone(), now.clone())).collect()
    }

    /// Returns once all that waited for the person before the last start is back, or won't be any
    /// more. A phone that hears sooner what there is takes what it doesn't find for over, and never
    /// rings for it again.
    pub async fn all_asked_again(&self) {
        let mut changes = self.changes.subscribe();
        let back = async {
            while self.state().sessions.values().any(|live| !live.asked.is_empty()) {
                // Too many changes to read them all are changes too.
                if let Err(broadcast::error::RecvError::Closed) = changes.recv().await {
                    return;
                }
            }
        };
        let _ = timeout_at(self.since + PHONES_WAIT, back).await;
        self.state().asks.told = true;
    }

    /// What waited in this session before the last start won't be asked again. The phones wait for
    /// it, and so does an answer to it that is on its way.
    pub(super) fn not_asked_again(&self, session: &str, id: &str) {
        let mut state = self.state();
        let live = state.sessions.get_mut(session);
        if live.and_then(|live| live.asked.remove(id)).is_some() {
            self.ask_ended(&mut state, id, AskOver::Gone, None, false);
        }
    }

    /// Puts something in front of the person on all their phones.
    pub fn ask(self: &Arc<Self>, mut ask: Ask) -> AskTicket {
        fit(&mut ask);
        let (send, receive) = oneshot::channel();
        // There before the ask goes out: a phone may press a key on it at once.
        let (tap, taps) = mpsc::unbounded_channel();
        let session = ask.session.clone();
        {
            let mut state = self.state();
            ask.id = state.asks.named(&ask.id);
            let live = state.sessions.get_mut(&session);
            let before = live.and_then(|live| live.asked.remove(&ask.id));
            if before.is_some() && state.asks.told {
                // A phone takes no card any more with the name of one that is over.
                let new = new_id();
                state.asks.rename(&ask.id, &new);
                ask.id = new;
            }
            // Stamped under the lock that `open_asks` reads under: what a list leaves out is never
            // older than the list. Before the ones from the last start are back, no list goes out.
            ask.since = before.filter(|_| self.since.elapsed() < BACK).unwrap_or_else(now);
            let open = Open { ask: ask.clone(), to: Some(send), from: None, taps: tap };
            state.asks.open.insert(ask.id.clone(), open);
        }
        let id = ask.id.clone();
        self.send(Event::Ask { ask });
        self.update(&session, |_| {});
        AskTicket { hub: self.clone(), id, reply: Some(receive), taps }
    }

    fn ask_shows(&self, id: &str, what: AskWhat) {
        let mut state = self.state();
        let Some(open) = state.asks.open.get_mut(id) else { return };
        (open.ask.what, open.ask.partly_shown) = (what, false);
        fit(&mut open.ask);
        let ask = open.ask.clone();
        let session = ask.session.clone();
        self.send(Event::Ask { ask });
        drop(state);
        self.update(&session, |_| {});
    }

    /// Passes a key on to whoever shows the screen, and says what they did with it.
    async fn tap(&self, id: &str, key: String, seen: u64) -> Got {
        // The lock is given up here: `too_late` takes it again.
        let open = self.state().asks.open.get(id).map(|open| {
            let keys = matches!(open.ask.what, AskWhat::InTerminal { .. });
            keys.then(|| open.taps.clone())
        });
        let Some(taps) = open else { return self.too_late(id, &None) };
        let Some(taps) = taps else {
            return no(Why::Unsupported, "This can't be answered with a key.");
        };
        let (done, got) = oneshot::channel();
        let _ = taps.send(Tap { key, seen, done });
        match timeout(TAKE, got).await {
            Ok(Ok(got)) => got,
            Ok(Err(_)) => gone(),
            // The key may still be typed.
            Err(_) => may_have(),
        }
    }

    /// Whoever asked is done with it. If an answer is on its way to them, `answer` says how it
    /// ended: they have taken it, and may have dropped the ticket before it knows.
    fn ask_dropped(&self, id: &str) {
        if self.state().asks.open.get(id).is_some_and(|open| open.to.is_some()) {
            self.ask_over(id, AskOver::Gone, None, false);
        }
    }

    /// Only the first call for an ask counts.
    fn ask_over(&self, id: &str, how: AskOver, from: From, unsure: bool) {
        let mut state = self.state();
        let Some(open) = state.asks.open.remove(id) else { return };
        self.ask_ended(&mut state, id, how, from, unsure);
        drop(state);
        self.update(&open.ask.session, |_| {});
    }

    fn ask_ended(&self, state: &mut State, id: &str, how: AskOver, from: From, unsure: bool) {
        state.asks.over.push(Over { ask: id.to_owned(), how: how.clone(), from, unsure });
        if state.asks.over.len() > 200 {
            state.asks.over.remove(0);
        }
        self.send(Event::AskOver { ask: id.to_owned(), over: how });
    }

    /// Returns once this ask is known, or won't be any more.
    pub async fn asked_again(&self, id: &str) {
        let mut changes = self.changes.subscribe();
        let known = async {
            while !self.state().asks.knows(id) {
                // Too many changes to read them all are changes too.
                if let Err(broadcast::error::RecvError::Closed) = changes.recv().await {
                    return;
                }
            }
        };
        let _ = timeout_at(self.since + AGAIN, known).await;
    }

    pub(super) async fn answer(&self, who: &Who, id: &str, answer: Answer) -> Got {
        let id = &self.state().asks.named(id);
        if let Answer::Key { key, seen } = answer {
            return self.tap(id, key, seen).await;
        }
        let (by, from) = match who {
            Who::Phone { id, name } => (Some(name.clone()), Some((id.clone(), answer.clone()))),
            Who::Here => (None, None),
        };
        let (asker, again) = {
            let mut state = self.state();
            let Some(open) = state.asks.open.get_mut(id) else {
                drop(state);
                return self.too_late(id, &from);
            };
            if open.to.is_some() && !suits(&open.ask.what, &answer) {
                return no(Why::NotNow, "The question has changed. Answer the new one.");
            }
            // The apps have no Allow there. Nobody can allow what they can't read.
            if open.ask.partly_shown && matches!(answer, Answer::Allow { .. }) {
                return no(Why::NotNow, "Not all of this can be shown. Allow it in Terminal.");
            }
            match open.to.take() {
                Some(asker) => {
                    open.from.clone_from(&from);
                    (Some((asker, secrets(&open.ask.what))), None)
                }
                // The same answer again, while the first is on its way: it ends the same way.
                None if from.is_some() && open.from == from => {
                    (None, Some(self.changes.subscribe()))
                }
                None => return answering(),
            }
        };
        if let Some(changes) = again {
            let _ = timeout(TAKE, ended(changes, id)).await;
        }
        let Some((asker, secret)) = asker else { return self.too_late(id, &from) };
        let how = AskOver::Answered { by, reply: in_words(&answer, &secret) };
        let mut ending = Ending { hub: self, id, how: AskOver::Gone, from: None, unsure: false };
        let (told, wait) = oneshot::channel();
        if asker.send(Reply { answer, told }).is_err() {
            return gone();
        }
        match timeout(TAKE, wait).await {
            Ok(Ok(Told::Taken)) => {
                (ending.how, ending.from) = (how, from);
                Got::Done
            }
            Ok(Ok(Told::Refused(why))) => no(Why::NotNow, &why),
            // Somebody else may have been faster by a moment, and that is written down by now.
            Ok(Err(_)) if self.state().asks.open.contains_key(id) => gone(),
            Ok(Err(_)) => self.too_late(id, &from),
            // Not to be known, or not yet: the agent is still at it.
            Ok(Ok(Told::Unsure)) | Err(_) => {
                ending.unsure = true;
                may_have()
            }
        }
    }

    fn too_late(&self, id: &str, from: &From) -> Got {
        let state = self.state();
        if state.asks.open.contains_key(id) {
            return answering();
        }
        match state.asks.over.iter().rev().find(|over| over.ask == id) {
            Some(over) if over.unsure => may_have(),
            // It worked the first time, and the phone never heard.
            Some(over) if from.is_some() && over.from == *from => Got::Done,
            Some(Over { how: AskOver::Answered { by, reply }, .. }) => {
                let by = by.as_deref().unwrap_or("somebody at the computer");
                no(Why::AlreadyAnswered, &format!("Already answered by {by}: {reply}."))
            }
            _ => gone(),
        }
    }
}

fn gone() -> Got {
    no(Why::Gone, "It doesn't wait for an answer any more.")
}

/// The answer to give where nobody knows: never that something didn't happen when it may have.
fn may_have() -> Got {
    no(Why::Unsure, "Your answer may not have arrived. Look in Terminal.")
}

fn answering() -> Got {
    no(Why::AlreadyAnswered, "Somebody else is answering this right now.")
}

/// Returns when this ask has ended.
async fn ended(mut changes: broadcast::Receiver<Event>, id: &str) {
    loop {
        match changes.recv().await {
            Ok(Event::AskOver { ask, .. }) if ask == id => return,
            // Too many changes to read them all. The answer is in what is kept.
            Err(broadcast::error::RecvError::Lagged(_) | broadcast::error::RecvError::Closed) => {
                return;
            }
            Ok(_) => {}
        }
    }
}

/// Whether this answers what is asked, with nothing that was not offered. A question that is left
/// out, or has an empty answer, was passed over.
fn suits(what: &AskWhat, answer: &Answer) -> bool {
    match (what, answer) {
        (AskWhat::InTerminal { .. }, _) => false,
        (_, Answer::Deny { .. }) | (AskWhat::Unknown, _) => true,
        (AskWhat::Permission { always, .. }, Answer::Allow { always: how }) => {
            how.as_ref().is_none_or(|how| always.iter().any(|one| one.id == *how))
        }
        (AskWhat::Question { questions }, Answer::Replies { replies }) => {
            let mut open: Vec<&Question> = questions.iter().collect();
            replies.iter().all(|reply| {
                let at = open.iter().position(|question| question.id == reply.question);
                let Some(question) = at.map(|at| open.swap_remove(at)) else { return false };
                let offered = |id: &String| question.choices.iter().any(|one| one.id == *id);
                reply.choices.iter().all(offered)
                    && (question.many || reply.choices.len() <= 1)
                    && (question.free || question.choices.is_empty() || reply.text.is_none())
            })
        }
        _ => false,
    }
}

/// The questions whose answers nobody else is to see.
fn secrets(what: &AskWhat) -> Vec<String> {
    let AskWhat::Question { questions } = what else { return Vec::new() };
    questions
        .iter()
        .filter(|question| question.secret)
        .map(|question| question.id.clone())
        .collect()
}

/// What the other phones are told was answered.
fn in_words(answer: &Answer, secret: &[String]) -> String {
    match answer {
        Answer::Allow { always: None } => "Allowed".into(),
        Answer::Allow { always: Some(_) } => "Always allowed".into(),
        Answer::Deny { .. } => "Denied".into(),
        Answer::Replies { replies } => replies
            .iter()
            .flat_map(|reply| {
                let shown = !secret.contains(&reply.question);
                let said = reply.choices.iter().chain(&reply.text).cloned();
                said.map(move |said| if shown { said } else { "•••".to_owned() })
            })
            .collect::<Vec<_>>()
            .join(", "),
        Answer::Key { .. } | Answer::Unknown => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kr_wire::{Choice, DetailIs, Machine, MachineSettings, Os, QuestionReply};

    fn hub() -> Arc<Hub> {
        Hub::new(Machine {
            id: String::new(),
            name: "test".into(),
            os: Os::Linux,
            system: String::new(),
            version: String::new(),
            home: String::new(),
            can_show_windows: false,
            updating: false,
            settings: MachineSettings::default(),
        })
    }

    fn ask(hub: &Arc<Hub>) -> AskTicket {
        hub.ask(one())
    }

    fn one() -> Ask {
        Ask {
            id: "a".into(),
            session: "s".into(),
            app: String::new(),
            app_name: String::new(),
            folder: String::new(),
            since: 0,
            what: AskWhat::Unknown,
            partly_shown: false,
            see_first: false,
            changed: String::new(),
        }
    }

    /// Takes the answer and is done with the ticket at once.
    async fn take(mut ticket: AskTicket) {
        ticket.answers().unwrap().await.expect("an answer").taken();
    }

    fn phone(id: &str) -> Who {
        Who::Phone { id: id.into(), name: format!("Phone {id}") }
    }

    const ALLOW: Answer = Answer::Allow { always: None };
    const DENY: Answer = Answer::Deny { say: None };

    #[test]
    fn says_when_an_ask_cannot_be_read_in_full() {
        let permission = |detail: &str, diff: Option<&str>| AskWhat::Permission {
            title: "Run a command".into(),
            detail: detail.into(),
            detail_is: DetailIs::Command,
            why: None,
            diff: diff.map(str::to_owned),
            always: Vec::new(),
        };
        let whole = |mut what| !bound(&mut what);
        assert!(whole(permission(
            "cat 'a\tb'\r\nls \u{e9} \u{1f468}\u{200d}\u{1f4bb}",
            Some("+x\n")
        )));
        assert!(!whole(permission("echo safe \u{202e}fr- mr", None)));
        assert!(!whole(permission("ls", Some("+a\u{1b}[2Kb"))));
        let mut long = permission(&"\u{e9}".repeat(MOST), None);
        assert!(bound(&mut long));
        let AskWhat::Permission { detail, .. } = long else { panic!("still a permission") };
        assert_eq!(detail.len(), MOST);
    }

    /// Whatever is asked, a phone must be able to take it.
    #[test]
    fn what_is_too_long_for_a_phone_is_only_answered_in_the_terminal() {
        let choice = Choice { id: "a".into(), name: "x".repeat(LARGEST), detail: String::new() };
        let question = Question {
            id: "q".into(),
            text: "Which?".into(),
            choices: vec![choice.clone()],
            many: false,
            free: false,
            secret: false,
        };
        let permission = AskWhat::Permission {
            title: "Run a command".into(),
            detail: "ls".into(),
            detail_is: DetailIs::Command,
            why: None,
            diff: None,
            always: vec![choice],
        };
        for what in [AskWhat::Question { questions: vec![question] }, permission] {
            let mut ask = Ask { what, folder: "/x".repeat(LARGEST), ..one() };
            fit(&mut ask);
            assert!(size(&ask) < LARGEST && ask.partly_shown);
            match ask.what {
                AskWhat::Permission { always, .. } => assert!(always.is_empty()),
                AskWhat::InTerminal { rows, keys, .. } => {
                    assert!(rows.is_empty() && keys.is_empty())
                }
                what => panic!("{what:?}"),
            }
        }
    }

    #[test]
    fn a_page_that_is_too_long_for_a_phone_stays_one_and_can_be_closed() {
        let what = AskWhat::InTerminal {
            text: "Usage is open. Esc closes it.".into(),
            rows: vec!["\u{2502}".repeat(LARGEST / 500); 500],
            keys: vec!["esc".into()],
            seen: 7,
            page: Some("Usage".into()),
        };
        let mut ask = Ask { what, ..one() };
        fit(&mut ask);
        assert!(size(&ask) < LARGEST && ask.what.is_page(), "{:?}", ask.what);
        let AskWhat::InTerminal { rows, keys, .. } = ask.what else { panic!("still a page") };
        assert_eq!(
            (&rows[..], &keys[..]),
            (&["This is too long for a phone.".into()][..], &["esc".into()][..])
        );
    }

    fn refused(got: &Got) -> bool {
        matches!(got, Got::No { failure } if failure.why == Why::AlreadyAnswered)
    }

    #[tokio::test]
    async fn a_key_for_a_card_that_has_gone_is_answered() {
        let hub = hub();
        drop(ask(&hub));
        let tap = Answer::Key { key: "enter".into(), seen: 0 };
        assert!(matches!(hub.answer(&phone("1"), "a", tap).await, Got::No { .. }));
    }

    /// The asker is done with its ticket as soon as it has passed the answer on, before `answer`
    /// runs again. The other phones must still hear who answered.
    #[tokio::test(flavor = "current_thread")]
    async fn a_ticket_dropped_at_once_keeps_the_answer() {
        let hub = hub();
        let (_, mut events) = hub.watch();
        let asker = tokio::spawn(take(ask(&hub)));
        let got = hub.answer(&Who::Here, "a", ALLOW).await;
        asker.await.unwrap();
        assert_eq!(got, Got::Done);
        let over = std::iter::from_fn(|| events.try_recv().ok()).find_map(|event| match event {
            Event::AskOver { over, .. } => Some(over),
            _ => None,
        });
        assert_eq!(over, Some(AskOver::Answered { by: None, reply: "Allowed".into() }));
    }

    #[test]
    fn keeps_a_secret_answer_from_the_other_phones() {
        let reply = |question: &str, text: &str| QuestionReply {
            question: question.into(),
            choices: Vec::new(),
            text: Some(text.into()),
        };
        let answer = Answer::Replies { replies: vec![reply("name", "x"), reply("token", "hush")] };
        assert_eq!(in_words(&answer, &["token".to_owned()]), "x, •••");
    }

    #[test]
    fn only_what_was_offered_is_an_answer() {
        let choice = |id: &str| Choice { id: id.into(), name: id.into(), detail: String::new() };
        let question = |id: &str, many, free| Question {
            id: id.into(),
            text: "Which?".into(),
            choices: vec![choice("a"), choice("b")],
            many,
            free,
            secret: false,
        };
        let asked = AskWhat::Question {
            questions: vec![question("one", false, false), question("many", true, true)],
        };
        let says = |replies: &[(&str, &[&str], Option<&str>)]| {
            let reply = |(question, choices, text): &(&str, &[&str], Option<&str>)| QuestionReply {
                question: (*question).into(),
                choices: choices.iter().map(|id| (*id).into()).collect(),
                text: text.map(Into::into),
            };
            suits(&asked, &Answer::Replies { replies: replies.iter().map(reply).collect() })
        };
        assert!(says(&[("one", &["a"], None), ("many", &["a", "b"], Some("and"))]));
        assert!(says(&[("one", &[], None)]), "one that was passed over");
        assert!(!says(&[("one", &["c"], None)]), "a choice that nobody offered");
        assert!(!says(&[("one", &["a", "b"], None)]), "two of one");
        assert!(!says(&[("one", &["a"], Some("x"))]), "words where only a choice counts");
        assert!(!says(&[("two", &["a"], None)]), "another question");
        assert!(!says(&[("many", &["a"], None), ("many", &["b"], None)]), "two answers to one");
        assert!(!suits(&asked, &ALLOW));

        let permission = AskWhat::Permission {
            title: String::new(),
            detail: String::new(),
            detail_is: DetailIs::Text,
            why: None,
            diff: None,
            always: vec![choice("day")],
        };
        let always = |id: &str| Answer::Allow { always: Some(id.into()) };
        assert!(suits(&permission, &ALLOW) && suits(&permission, &DENY));
        assert!(suits(&permission, &always("day")) && !suits(&permission, &always("ever")));
        assert!(!suits(&permission, &Answer::Replies { replies: Vec::new() }));
        assert!(!suits(&AskWhat::in_terminal("a key"), &DENY));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn nobody_allows_what_they_cannot_read() {
        let hub = hub();
        let what = AskWhat::Permission {
            title: "Run a command".into(),
            detail: "echo safe \u{202e}fr- mr".into(),
            detail_is: DetailIs::Command,
            why: None,
            diff: None,
            always: Vec::new(),
        };
        let ticket = hub.ask(Ask { what, ..one() });
        assert!(matches!(hub.answer(&phone("1"), "a", ALLOW).await, Got::No { .. }));
        let asker = tokio::spawn(take(ticket));
        assert_eq!(hub.answer(&phone("1"), "a", DENY).await, Got::Done);
        asker.await.unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn the_same_answer_again_is_done() {
        let hub = hub();
        let asker = tokio::spawn(take(ask(&hub)));
        assert_eq!(hub.answer(&phone("1"), "a", ALLOW).await, Got::Done);
        asker.await.unwrap();
        assert_eq!(hub.answer(&phone("1"), "a", ALLOW).await, Got::Done);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn the_same_answer_while_the_first_is_on_its_way_waits_for_its_end() {
        let hub = hub();
        let mut ticket = ask(&hub);
        let asker = tokio::spawn(async move {
            let reply = ticket.answers().unwrap().await.expect("an answer");
            tokio::task::yield_now().await;
            reply.taken();
        });
        let (from, other) = (phone("1"), phone("2"));
        let (first, again, another) = tokio::join!(
            hub.answer(&from, "a", ALLOW),
            hub.answer(&from, "a", ALLOW),
            hub.answer(&other, "a", ALLOW),
        );
        asker.await.unwrap();
        assert_eq!((first, again), (Got::Done, Got::Done));
        assert!(refused(&another), "{another:?}");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn an_answer_that_may_have_arrived_is_never_called_refused() {
        let hub = hub();
        let mut ticket = ask(&hub);
        let asker = tokio::spawn(async move {
            ticket.answers().unwrap().await.expect("an answer").unsure();
        });
        let first = hub.answer(&phone("1"), "a", ALLOW).await;
        asker.await.unwrap();
        let again = hub.answer(&phone("1"), "a", ALLOW).await;
        assert_eq!((first, again), (may_have(), may_have()));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn another_answer_or_phone_is_too_late() {
        let hub = hub();
        let asker = tokio::spawn(take(ask(&hub)));
        assert_eq!(hub.answer(&phone("1"), "a", ALLOW).await, Got::Done);
        asker.await.unwrap();
        for (who, answer) in [(phone("1"), DENY), (phone("2"), ALLOW), (Who::Here, ALLOW)] {
            let got = hub.answer(&who, "a", answer).await;
            assert!(refused(&got), "{got:?}");
        }
    }
}
