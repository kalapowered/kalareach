// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The control stream: a welcome with everything as it is, then what changes, and the phone's
//! requests with their replies.
//!
//! One task reads requests, one writes, one passes on changes and one types, so that a phone that
//! reads slowly or a request that takes long holds up nothing but itself.

use super::Link;
use super::phones::Caller;
use super::stream::failure;
use crate::hub::{Hub, Looking, Now, Times, Who, size, split_asks, split_buttons};
use crate::plugins::apps;
use kr_net::iroh::endpoint::{Connection, SendStream};
use kr_net::{Frames, closed_with, send};
use kr_wire::{Call, Event, Got, Hello, Item, Removal, Request, Session, What, Why, closed};
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, broadcast, mpsc};
use tokio::task::JoinSet;
use tokio::time::{Instant, sleep, timeout};

/// The oldest app that this `kr` still understands.
const OLDEST_WIRE: u32 = 1;
/// A phone's keys are far shorter.
const MAX_KEY: usize = 200;
/// Requests of one phone that are under way at once, not counting what is typed.
const AT_ONCE: usize = 16;
/// Requests of one phone that wait or are under way. A phone has a few: one that sends more is told
/// so, and the reading goes on.
const WAITING: usize = 256;
/// How long a phone that takes itself off has to hear so.
const LAST_WORD: Duration = Duration::from_secs(3);

enum Out {
    Event(Event),
    /// The reply to a phone that removed itself. The connection ends after it.
    Last(Event),
}

enum Command {
    Follow { id: u64, session: String, epoch: String, after: u64 },
    Unfollow { id: u64, session: String },
}

pub async fn run(
    link: Link,
    caller: Caller,
    connection: Connection,
    hello: Hello,
    to: SendStream,
    mut from: Frames,
) {
    if hello.wire < OLDEST_WIRE {
        connection.close(closed::APP_TOO_OLD.into(), b"");
        return;
    }
    link.inner.phones.greet(&caller, &hello);
    // What is installed is looked at again while a phone is there to see it.
    apps::look_again();
    let _ = to.set_priority(2);
    let (out, queue) = mpsc::channel(64);
    link.inner.hub.all_asked_again().await;
    let (now, changes) = link.inner.hub.watch();
    // The welcome is queued before anything else can be, so it is first.
    let removals = link.inner.phones.removals();
    let (welcome, rest) = welcome(&caller, now, removals);
    if out.send(Out::Event(welcome)).await.is_err() {
        return;
    }
    tokio::spawn(write(connection.clone(), to, queue));
    let (follows, commands) = mpsc::channel(16);
    let grows = hello.wire >= kr_wire::MORE;
    let phone = Phone { caller: caller.clone(), connection: connection.clone(), grows };
    tokio::spawn(feed(link.clone(), phone, out.clone(), rest, changes, commands));
    // Nothing may hold up the reading: a request's time counts from when it is read.
    let (typing, typed) = mpsc::unbounded_channel();
    tokio::spawn(in_order(link.clone(), caller.clone(), out.clone(), typed));
    let others = Arc::new(Semaphore::new(AT_ONCE));
    let seats = Arc::new(Semaphore::new(WAITING));

    while let Ok(Some(request)) = from.next::<Request>().await {
        if !link.inner.phones.allows(&caller) {
            break;
        }
        let Request { id, key, within, call } = request;
        let read = Instant::now();
        let by = within.map(|ms| read + Duration::from_millis(ms.into()));
        let times = Times { read, by };
        if key.as_ref().is_some_and(|key| key.len() > MAX_KEY) {
            let failure = failure(Why::Unsupported, "That request can't be read.");
            let _ = out.send(reply(id, Got::No { failure })).await;
            continue;
        }
        let passed = match call {
            Call::Follow { session, epoch, after } => {
                follows.send(Command::Follow { id, session, epoch, after }).await.is_ok()
            }
            Call::Unfollow { session } => {
                follows.send(Command::Unfollow { id, session }).await.is_ok()
            }
            Call::Leave { pairing } | Call::RemovePhone { phone: pairing }
                if pairing == caller.pairing =>
            {
                leave(&link, &caller, &connection, &out, id).await;
                false
            }
            call => {
                let Ok(seat) = seats.clone().try_acquire_owned() else {
                    let failure = failure(
                        Why::NotNow,
                        "The computer is busy. Try again in a \
                        moment.",
                    );
                    let _ = out.send(reply(id, Got::No { failure })).await;
                    continue;
                };
                if matches!(
                    call,
                    Call::Say { .. }
                        | Call::Run { .. }
                        | Call::Press { .. }
                        | Call::Password { .. }
                        | Call::MoveCursor { .. }
                        | Call::Scroll { .. }
                ) {
                    let first = |key: &String| link.inner.once.read(&caller.key, key);
                    let times = Times { read: key.as_ref().map_or(read, first), by };
                    typing.send((id, key, times, call, seat)).is_ok()
                } else {
                    let (link, caller, out) = (link.clone(), caller.clone(), out.clone());
                    let (others, connection) = (others.clone(), connection.clone());
                    tokio::spawn(async move {
                        let _seat = seat;
                        // Right after a start the question may not be back yet. Nothing has begun
                        // while this waits: a phone that hangs up allows nothing later.
                        if let Call::Answer { ask, .. } = &call {
                            tokio::select! {
                                biased;
                                _ = connection.closed() => return,
                                () = link.inner.hub.asked_again(ask) => {}
                            }
                        }
                        let Ok(_permit) = others.acquire_owned().await else { return };
                        // It may have been taken off while this waited.
                        if !link.inner.phones.allows(&caller) {
                            return;
                        }
                        let got = done(&link, &caller, key, times, call).await;
                        let _ = out.send(reply(id, got)).await;
                    });
                    true
                }
            }
        };
        if !passed {
            break;
        }
    }
}

fn reply(id: u64, got: Got) -> Out {
    Out::Event(Event::Reply { id, got })
}

/// Everything as it is, and the buttons and asks that don't fit into the same frame. They go right
/// after it.
fn welcome(caller: &Caller, now: Now, removals: Vec<Removal>) -> (Event, Vec<Event>) {
    let Now { machine, sessions, mut asks, apps } = now;
    let pairing = caller.pairing.clone();
    let (wire, none) = (kr_wire::WIRE, Vec::new());
    let mut welcome =
        Event::Welcome { wire, pairing, machine, sessions, asks: none, apps, removals };
    let all = size(&welcome);
    let mut later = Vec::new();
    if let Event::Welcome { sessions, .. } = &mut welcome {
        let split = split_buttons(sessions.iter_mut(), all);
        later.extend(split.into_iter().map(|session| Event::Session { session }));
    }
    let rest = split_asks(&mut asks, &welcome);
    later.extend(rest.into_iter().map(|ask| Event::Ask { ask }));
    if let Event::Welcome { asks: first, .. } = &mut welcome {
        *first = asks;
    }
    (welcome, later)
}

async fn write(connection: Connection, mut to: SendStream, mut queue: mpsc::Receiver<Out>) {
    while let Some(out) = queue.recv().await {
        let (event, last) = match out {
            Out::Event(event) => (event, false),
            Out::Last(event) => (event, true),
        };
        if send(&mut to, &event).await.is_err() {
            return;
        }
        if last {
            // Closing drops what hasn't arrived, so the reply gets a moment first.
            let _ = to.finish();
            let _ = timeout(Duration::from_secs(2), to.stopped()).await;
            connection.close(closed::NOT_PAIRED.into(), b"");
            return;
        }
    }
}

/// Takes the phone off the list at once, answers, and closes.
async fn leave(
    link: &Link,
    caller: &Caller,
    connection: &Connection,
    out: &mpsc::Sender<Out>,
    id: u64,
) {
    let removed = link.inner.phones.leaves(&caller.pairing);
    // Closed in any case: a phone that doesn't read would hold the reply up, and stay.
    let leaving = connection.clone();
    tokio::spawn(async move {
        sleep(LAST_WORD).await;
        leaving.close(closed::NOT_PAIRED.into(), b"");
    });
    let got = match removed {
        Some((_, connections)) => {
            for other in connections {
                if other.stable_id() != connection.stable_id() {
                    other.close(closed::NOT_PAIRED.into(), b"");
                }
            }
            Got::Done
        }
        // Gone already, or it couldn't be written down and the connection is closed.
        None => Got::No { failure: failure(Why::Other, "That didn't work. Try again.") },
    };
    let _ = out.send(Out::Last(Event::Reply { id, got })).await;
}

/// A typed request: its number, its key, when it came in and by when it may be begun, what it is,
/// and its place among those that wait.
type Typed = (u64, Option<String>, Times, Call, OwnedSemaphorePermit);

/// What is typed happens in the order that the phone sent it. Only a Stop doesn't wait for what is
/// under way: a program that reads nothing, or an agent that is busy, holds that up for seconds.
async fn in_order(
    link: Link,
    caller: Caller,
    out: mpsc::Sender<Out>,
    mut typed: mpsc::UnboundedReceiver<Typed>,
) {
    let mut waiting = VecDeque::new();
    let mut typing = JoinSet::new();
    let mut open = true;
    loop {
        let begin = |(id, key, times, call, seat): Typed| {
            let (link, caller, out) = (link.clone(), caller.clone(), out.clone());
            async move {
                let _seat = seat;
                // It may have been taken off while this waited.
                if link.inner.phones.allows(&caller) {
                    let got = done(&link, &caller, key, times, call).await;
                    // A phone that hung up still gets the rest typed.
                    let _ = out.send(reply(id, got)).await;
                }
            }
        };
        if typing.is_empty() {
            match waiting.pop_front() {
                Some(next) => drop(typing.spawn(begin(next))),
                None if open => {}
                None => return,
            }
        }
        tokio::select! {
            Some(_) = typing.join_next() => {}
            next = typed.recv(), if open => match next {
                Some(next) if link.inner.hub.stops(&next.3) => drop(typing.spawn(begin(next))),
                Some(next) => waiting.push_back(next),
                None => open = false,
            }
        }
    }
}

/// Does a call, once for its key. It goes on when the phone hangs up.
async fn done(link: &Link, caller: &Caller, key: Option<String>, times: Times, call: Call) -> Got {
    let who =
        Who::Phone { id: caller.pairing.clone(), name: link.inner.phones.name(&caller.pairing) };
    let hub = link.inner.hub.clone();
    // Reading again does no harm, and replies with a conversation in them are big.
    let changes = !matches!(
        call,
        Call::Older { .. }
            | Call::Output { .. }
            | Call::Folders { .. }
            | Call::Phones
            | Call::Ping
            | Call::Unknown
    );
    match key.filter(|_| changes) {
        Some(key) => {
            let work = {
                let key = key.clone();
                async move { hub.call(&who, call, Some(&key), times).await }
            };
            link.inner.once.run(&caller.key, &key, times.by, work).await
        }
        None => hub.call(&who, call, None, times).await,
    }
}

/// A session on a phone's screen, for as long as this is alive.
pub(super) struct OnScreen {
    looking: Looking,
    connection: Connection,
}

impl OnScreen {
    pub(super) fn new(hub: &Arc<Hub>, session: &str, phone: &str, on: &Connection) -> OnScreen {
        OnScreen { looking: hub.looking(session, phone), connection: on.clone() }
    }
}

impl Drop for OnScreen {
    fn drop(&mut self) {
        // A phone that goes to another session is still there, and one that is left says goodbye.
        self.looking.to_the_end = match self.connection.close_reason() {
            Some(reason) => closed_with(&reason).is_some(),
            None => true,
        };
    }
}

/// The phone at the other end.
struct Phone {
    caller: Caller,
    connection: Connection,
    /// It can take a text piece by piece.
    grows: bool,
}

impl Phone {
    fn shows(&self, hub: &Arc<Hub>, session: &str) -> OnScreen {
        OnScreen::new(hub, session, &self.caller.pairing, &self.connection)
    }
}

/// A conversation that the phone follows.
struct Followed {
    /// None while the session doesn't answer yet.
    looking: Option<OnScreen>,
    has: Has,
}

/// The phone looks at the session from now on. Also what it doesn't have yet.
fn follow(hub: &Arc<Hub>, phone: &Phone, session: &str, has: Has) -> (Followed, Vec<Event>) {
    let looking = hub.session(session).is_some().then(|| phone.shows(hub, session));
    // Followed first, then read: what changes in between comes twice, which does no harm, and never
    // not at all.
    let items = hub.items(session, &has.epoch, has.rev);
    let screen = hub.screen(session);
    let screen = screen.map(|screen| Event::Screen { session: session.to_owned(), screen });
    (Followed { looking, has }, items.into_iter().chain(screen).collect())
}

/// How far the phone has a conversation.
#[derive(Default)]
struct Has {
    epoch: String,
    rev: u64,
    /// What an agent is writing, as the phone has it.
    writing: Option<Item>,
}

impl Has {
    /// What of a change goes to the phone. `grows`: it can take a text piece by piece.
    fn next(&mut self, event: Event, grows: bool) -> Option<Event> {
        let Event::Items { session, epoch, fresh, items, .. } = &event else { return Some(event) };
        let newest = items.iter().map(|item| item.rev).max();
        if *fresh || self.epoch != *epoch {
            self.writing = None;
            self.epoch.clone_from(epoch);
            self.rev = newest.unwrap_or(0);
        } else if newest.is_some_and(|rev| rev <= self.rev) {
            // From before it was followed, which brought this and what came after it.
            return None;
        } else {
            self.rev = self.rev.max(newest.unwrap_or(0));
        }
        let had = self.writing.take_if(|had| items.iter().any(|item| item.id == had.id));
        let writes = |item: &&Item| matches!(item.what, What::Wrote { writing: true, .. });
        let Some(item) = items.last().filter(|_| grows).filter(writes) else { return Some(event) };
        self.writing = Some(item.clone());
        if let (Some(had), [_]) = (had, items.as_slice())
            && let Some((after, text)) = more(&had, item)
        {
            let (session, epoch) = (session.clone(), epoch.clone());
            return Some(Event::More {
                session,
                epoch,
                item: item.id.clone(),
                rev: item.rev,
                after,
                text,
            });
        }
        Some(event)
    }
}

/// Where nothing but that is new in an item: what was written since, and the length of the text
/// that it goes behind. The time of each piece doesn't count: the finished text brings its own.
fn more(had: &Item, item: &Item) -> Option<(u64, String)> {
    let (What::Wrote { text: before, .. }, What::Wrote { text, .. }) = (&had.what, &item.what)
    else {
        return None;
    };
    let mut rest = had.clone();
    (rest.rev, rest.at, rest.what) = (item.rev, item.at, item.what.clone());
    let text = text.strip_prefix(before.as_str()).filter(|_| rest == *item)?;
    Some((before.len() as u64, text.to_owned()))
}

async fn feed(
    link: Link,
    phone: Phone,
    out: mpsc::Sender<Out>,
    mut events: Vec<Event>,
    mut changes: broadcast::Receiver<Event>,
    mut commands: mpsc::Receiver<Command>,
) {
    let hub = link.inner.hub.clone();
    let mut followed: HashMap<String, Followed> = HashMap::new();
    loop {
        for event in events {
            let held = match &event {
                Event::Items { session, .. } => followed.get_mut(session),
                _ => None,
            };
            let event = match held {
                Some(held) => held.has.next(event, phone.grows),
                None => Some(event),
            };
            let Some(event) = event else { continue };
            if out.send(Out::Event(event)).await.is_err() {
                return;
            }
        }
        events = tokio::select! {
            command = commands.recv() => match command {
                None => return,
                Some(Command::Unfollow { id, session }) => {
                    followed.remove(&session);
                    vec![Event::Reply { id, got: Got::Done }]
                }
                Some(Command::Follow { id, session, epoch, after }) => {
                    // Asked first: it may answer at this moment.
                    let silent = hub.is_silent(&session);
                    if !silent && hub.session(&session).is_none() {
                        let failure = failure(Why::Gone, "This session has ended.");
                        vec![Event::Reply { id, got: Got::No { failure } }]
                    } else {
                        let has = Has { epoch, rev: after, writing: None };
                        let (follows, now) = follow(&hub, &phone, &session, has);
                        followed.insert(session, follows);
                        [vec![Event::Reply { id, got: Got::Done }], now].concat()
                    }
                }
            },
            change = changes.recv() => match change {
                // It answers only now, and this phone looks at it. One that was hidden by a `kr open`
                // in it is said to have ended, but not to a phone that has opened it.
                Ok(Event::Session { session: Session { id, .. } } | Event::Ended { session: id })
                    if followed.get(&id).is_some_and(|held| held.looking.is_none())
                        && hub.session(&id).is_some() =>
                {
                    let held = followed.remove(&id);
                    let has = held.map(|held| held.has).unwrap_or_default();
                    let (follows, now) = follow(&hub, &phone, &id, has);
                    let session = hub.session(&id).map(|session| Event::Session { session });
                    followed.insert(id, follows);
                    session.into_iter().chain(now).collect()
                }
                Ok(event) => {
                    let wanted = match &event {
                        Event::Items { session, .. } | Event::Screen { session, .. } => {
                            followed.contains_key(session)
                        }
                        // From when `kr open` ran in it, and since then this phone has opened it.
                        Event::Ended { session }
                            if followed.contains_key(session)
                                && hub.session(session).is_some() =>
                        {
                            false
                        }
                        Event::Ended { session } => {
                            followed.remove(session);
                            true
                        }
                        _ => true,
                    };
                    if wanted { vec![event] } else { Vec::new() }
                }
                // Too many changes for this phone to keep up: everything again, and what is new in
                // the conversations that it follows.
                Err(RecvError::Lagged(_)) => {
                    // That a session answers now may be among them.
                    for (session, held) in &mut followed {
                        if held.looking.is_none() && hub.session(session).is_some() {
                            held.looking = Some(phone.shows(&hub, session));
                        }
                    }
                    let (now, again) = hub.watch();
                    changes = again;
                    let removals = link.inner.phones.removals();
                    let (welcome, rest) = welcome(&phone.caller, now, removals);
                    let mut events = vec![welcome];
                    events.extend(rest);
                    for (session, Followed { has, .. }) in &followed {
                        events.extend(hub.items(session, &has.epoch, has.rev));
                        let screen = hub.screen(session);
                        let session = session.clone();
                        events.extend(screen.map(|screen| Event::Screen { session, screen }));
                    }
                    events
                }
                Err(RecvError::Closed) => return,
            },
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kr_wire::{MAX_FRAME, frame};
    use serde_json::json;

    #[test]
    fn only_what_was_written_since_goes_to_the_phone() {
        let item = |text: &str, rev| {
            let what = What::Wrote { text: text.to_owned(), writing: true };
            Item { id: "a".into(), rev, place: 7, at: 1000 + rev, what, from: None }
        };
        let had = item("Två", 1);
        assert_eq!(more(&had, &item("Två and three", 2)), Some((4, " and three".to_owned())));
        assert_eq!(more(&had, &item("One and two", 2)), None, "it reads differently");
        let elsewhere = Item { from: Some("/w".into()), ..item("Två, see [it](it)", 2) };
        assert_eq!(more(&had, &elsewhere), None, "more than the text is new");
    }

    /// A phone follows a text that is being written, while changes from before that still wait.
    #[test]
    fn a_change_that_the_phone_has_already_is_left_out() {
        let change = |text: &str, rev, fresh| {
            let what = What::Wrote { text: text.to_owned(), writing: true };
            let item = Item { id: "a".into(), rev, place: 7, at: 1000, what, from: None };
            let (session, epoch) = ("s".into(), "e".into());
            Event::Items { session, epoch, fresh, older: false, items: vec![item] }
        };
        let mut has = Has { epoch: "e".into(), rev: 90, writing: None };
        // It has more than there is, as after a crash: it starts again.
        assert_eq!(has.next(change("One, two", 5, true), true), Some(change("One, two", 5, true)));
        assert_eq!(has.next(change("One", 4, false), true), None);
        let more = has.next(change("One, two, three", 6, false), true);
        assert!(matches!(more, Some(Event::More { after: 8, rev: 6, .. })), "{more:?}");
        assert_eq!(has.rev, 6);
    }

    #[test]
    fn buttons_that_are_too_much_for_one_frame_come_right_after_it() {
        let button = |number: u32| {
            let does = json!({ "is": "run" });
            json!({ "id": number.to_string(), "name": "x".repeat(900), "does": does })
        };
        let buttons: Vec<_> = (0..250).map(button).collect();
        let session = |number: u32| -> Session {
            serde_json::from_value(json!({
                "id": number.to_string(), "title": "Claude Code", "folder": "/w",
                "state": { "is": "idle" }, "kind": "agent", "size": { "cols": 80, "rows": 24 },
                "started": 0, "active": 0, "commands": buttons,
            }))
            .unwrap()
        };
        let machine = json!({
            "id": "m", "name": "Studio", "os": "linux", "system": "Linux", "version": "0.1.0",
            "home": "/home/riley",
        });
        let machine = serde_json::from_value(machine).unwrap();
        let sessions: Vec<Session> = (0..60).map(session).collect();
        let now = Now { machine, sessions: sessions.clone(), asks: Vec::new(), apps: Vec::new() };
        let caller = Caller { conn: 1, pairing: "p".into(), key: "k".into() };

        let (welcome, later) = welcome(&caller, now, Vec::new());
        assert!(frame(&welcome).len() <= MAX_FRAME);
        let Event::Welcome { sessions: mut has, .. } = welcome else { panic!("{later:?}") };
        assert!((1..40).contains(&later.len()), "{} came later", later.len());
        for event in later {
            let Event::Session { session } = event else { panic!("{event:?}") };
            let place = has.iter().position(|one| one.id == session.id).expect("it is known");
            has[place] = session;
        }
        assert!(has == sessions);
    }
}
