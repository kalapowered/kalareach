// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The control stream: a welcome with everything as it is, then what changes, and the phone's
//! requests with their replies.
//!
//! One task reads requests, one writes, one passes on changes and one types, so that a phone that
//! reads slowly or a request that takes long holds up nothing but itself.

use super::Link;
use super::phones::Caller;
use super::stream::failure;
use crate::hub::{Looking, Now, Times, Who};
use kr_net::iroh::endpoint::{Connection, SendStream};
use kr_net::{Frames, send};
use kr_wire::{Call, Event, Got, Hello, Removal, Request, Why, closed};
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
    crate::agents::apps::look_again();
    let _ = to.set_priority(2);
    let (out, queue) = mpsc::channel(64);
    let (now, changes) = link.inner.hub.watch();
    // The welcome is queued before anything else can be, so it is first.
    let removals = link.inner.phones.removals();
    if out.send(Out::Event(welcome(&caller, now, removals))).await.is_err() {
        return;
    }
    tokio::spawn(write(connection.clone(), to, queue));
    let (follows, commands) = mpsc::channel(16);
    tokio::spawn(feed(link.clone(), caller.clone(), out.clone(), changes, commands));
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
                    let failure = failure(Why::NotNow, "Too much is waiting on the computer.");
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
                    let others = others.clone();
                    tokio::spawn(async move {
                        let _seat = seat;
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

fn welcome(caller: &Caller, now: Now, removals: Vec<Removal>) -> Event {
    let Now { machine, sessions, asks, apps } = now;
    let pairing = caller.pairing.clone();
    Event::Welcome { wire: kr_wire::WIRE, pairing, machine, sessions, asks, apps, removals }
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

/// What is typed happens in the order that the phone sent it. Only Ctrl-C doesn't wait for what is
/// being typed: a program that reads nothing holds that up for seconds.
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
                Some(next) if stops(&next.3) => drop(typing.spawn(begin(next))),
                Some(next) => waiting.push_back(next),
                None => open = false,
            }
        }
    }
}

fn stops(call: &Call) -> bool {
    match call {
        Call::Press { keys, .. } => keys == &["ctrl+c"],
        Call::Run { command, .. } => command == "shell/stop" || command == "screen/stop",
        _ => false,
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

/// A conversation that the phone follows, and how far it has it.
struct Followed {
    _looking: Looking,
    epoch: String,
    rev: u64,
}

async fn feed(
    link: Link,
    caller: Caller,
    out: mpsc::Sender<Out>,
    mut changes: broadcast::Receiver<Event>,
    mut commands: mpsc::Receiver<Command>,
) {
    let hub = link.inner.hub.clone();
    let mut followed: HashMap<String, Followed> = HashMap::new();
    loop {
        let events = tokio::select! {
            command = commands.recv() => match command {
                None => return,
                Some(Command::Unfollow { id, session }) => {
                    followed.remove(&session);
                    vec![Event::Reply { id, got: Got::Done }]
                }
                Some(Command::Follow { id, session, epoch, after }) => {
                    if hub.session(&session).is_none() {
                        let failure = failure(Why::Gone, "This session has ended.");
                        vec![Event::Reply { id, got: Got::No { failure } }]
                    } else {
                        let looking = hub.looking(&session, &caller.pairing);
                        // Followed first, then read: what changes in between comes twice, which
                        // does no harm, and never not at all.
                        let items = hub.items(&session, &epoch, after);
                        let screen = hub.screen(&session);
                        let entry = Followed { _looking: looking, epoch, rev: after };
                        followed.insert(session.clone(), entry);
                        let screen = screen.map(|screen| Event::Screen { session, screen });
                        let reply = Event::Reply { id, got: Got::Done };
                        [Some(reply), items, screen].into_iter().flatten().collect()
                    }
                }
            },
            change = changes.recv() => match change {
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
                    let (now, again) = hub.watch();
                    changes = again;
                    let removals = link.inner.phones.removals();
                    let mut events = vec![welcome(&caller, now, removals)];
                    for (session, held) in &followed {
                        events.extend(hub.items(session, &held.epoch, held.rev));
                        let screen = hub.screen(session);
                        let session = session.clone();
                        events.extend(screen.map(|screen| Event::Screen { session, screen }));
                    }
                    events
                }
                Err(RecvError::Closed) => return,
            },
        };
        for event in events {
            if let Event::Items { session, epoch, items, .. } = &event
                && let Some(held) = followed.get_mut(session)
            {
                let newest = items.iter().map(|item| item.rev).max();
                if held.epoch != *epoch {
                    held.epoch.clone_from(epoch);
                    held.rev = newest.unwrap_or(0);
                } else {
                    held.rev = held.rev.max(newest.unwrap_or(0));
                }
            }
            if out.send(Out::Event(event)).await.is_err() {
                return;
            }
        }
    }
}
