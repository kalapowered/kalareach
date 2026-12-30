// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! One life of a plugin, from a start to its end: the requests that it has open and its streams.
//! What takes long is done by tasks beside it, and their answers are messages again.

use crate::api::{self, Error, Event, Http, On, Reply, Request, Want};
use crate::code::{Code, Left, Machine};
use crate::files::{self, Failed, May, failed};
use crate::grows::Grows;
use crate::http;
use crate::instance::{Host, Keeper};
use crate::mail::{Asked, Given, Shared, Wish};
use crate::processes;
use crate::streams::{Source, Stream};
use crate::{Limits, Wrong};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::task::{AbortHandle, spawn_blocking};
use tokio::time::{sleep, timeout, timeout_at};

/// A disk that doesn't answer in this time is one that went away.
const DISK: Duration = Duration::from_secs(10);
/// Looks at the disk, and requests over HTTP, that a plugin has at the same time.
const AT_ONCE: usize = 16;
const MANY: &str = "too many streams are open";
pub const TWICE: &str = "it used a number twice";
/// An answer can have this much on top of its bytes: a list, headers, the places of lines.
const BESIDE: usize = 256 * 1024;

pub struct Life {
    pub machine: Machine,
    /// So that an answer for an earlier one is told apart.
    number: u32,
    open: HashMap<u64, Open>,
    streams: HashMap<u64, Arc<Stream>>,
    /// The number of the next stream.
    next: u64,
    /// What people wait for.
    pub wishes: HashSet<Wish>,
    room: Room,
    looks: Arc<Semaphore>,
    asks: Arc<Semaphore>,
}

/// The number of a request, what it is and the bytes behind it.
pub fn asked(message: &[u8]) -> Result<(u64, Want, &[u8]), Wrong> {
    #[derive(serde::Deserialize)]
    struct Number {
        id: u64,
    }
    // Its number first: a newer plugin may want something that we can't read.
    let Some((Number { id }, tail)) = api::unpack::<Number>(message) else {
        return Err(Wrong::Broke("it sent something that is no request".into()));
    };
    let want = api::unpack::<Request>(message).map_or(Want::Unknown, |(asked, _)| asked.want);
    Ok((id, want, tail))
}

/// A request without an answer yet.
struct Open {
    what: What,
    /// The bytes that came with it.
    bytes: usize,
    /// It was given up, and its bytes are still here.
    unwanted: bool,
}

enum What {
    /// It can be given up.
    Task(AbortHandle),
    /// The same, and it opens a stream.
    Opens(AbortHandle),
    /// The same, and it starts a program, as long as this is here.
    Runs {
        task: AbortHandle,
        _waits: Arc<()>,
    },
    /// The same, and nobody else waits for it.
    Sleep(AbortHandle),
    Next(Takes, AbortHandle),
    /// On its way whatever happens.
    Sent,
    Host,
}

/// What it wants to take from a stream.
#[derive(Clone, Copy)]
struct Takes {
    of: u64,
    most: usize,
    lines: bool,
    /// What there is, also if that is nothing.
    now: bool,
}

/// The next message for the plugin, and the room that it takes.
pub struct Next {
    pub message: Vec<u8>,
    pub event: bool,
    pub room: Option<OwnedSemaphorePermit>,
}

impl Next {
    pub fn pack(event: &Event, tail: &[u8]) -> Result<Next, Wrong> {
        let message = api::pack(event, tail).map_err(|why| Wrong::Broke(why.to_string()))?;
        Ok(Next { message, event: false, room: None })
    }
}

impl Drop for Life {
    fn drop(&mut self) {
        self.open.drain().for_each(|(_, open)| open.what.give_up());
    }
}

impl What {
    fn give_up(&self) {
        match self {
            What::Task(task)
            | What::Opens(task)
            | What::Runs { task, .. }
            | What::Sleep(task)
            | What::Next(_, task) => task.abort(),
            What::Sent | What::Host => {}
        }
    }
}

impl Life {
    pub fn new(code: &Code, limits: &Limits, number: u32) -> Result<Life, Wrong> {
        Ok(Life {
            machine: Machine::new(code, limits)?,
            number,
            open: HashMap::new(),
            streams: HashMap::new(),
            next: 1,
            wishes: HashSet::new(),
            room: Room::new(limits.waiting.max(limits.message())),
            looks: Arc::new(Semaphore::new(AT_ONCE)),
            asks: Arc::new(Semaphore::new(AT_ONCE)),
        })
    }

    /// Nobody waits for it, and it waits for nothing but time and streams.
    pub fn at_rest(&mut self, host: &dyn Host) -> bool {
        let rests = |open: &Open| matches!(open.what, What::Sleep(_) | What::Next(..));
        // It may never say what came of one that is over.
        self.wishes.retain(|wish| host.lasts(&wish.on()));
        self.wishes.is_empty() && self.open.values().all(rests)
    }

    /// It has asked for so much that few more events would end it.
    pub fn is_busy(&self, limits: &Limits) -> bool {
        self.open.len() >= limits.open.div_ceil(2) || self.bytes() >= limits.waiting.div_ceil(2)
    }

    /// The bytes that came with what is open.
    fn bytes(&self) -> usize {
        self.open.values().map(|open| open.bytes).sum()
    }

    /// It waits for nothing at all.
    pub fn is_through(&self) -> bool {
        self.wishes.is_empty() && self.open.is_empty()
    }

    /// Does what the plugin asked for in one call, and slows it down if it does too much.
    pub fn after(&mut self, keeper: &mut Keeper, left: Result<Left, Wrong>) -> Result<(), Wrong> {
        keeper.log(self.machine.lines());
        let left = left?;
        for message in left.sent {
            self.ask(keeper, &message)?;
        }
        keeper.post.shared.memory.store(self.machine.memory(), Relaxed);
        if keeper.pay(left.work) { Ok(()) } else { Err(Wrong::Stopped) }
    }

    /// The message for an answer. None if nobody wants it any more.
    pub fn answer(
        &mut self,
        keeper: &mut Keeper,
        id: u64,
        given: Given,
    ) -> Result<Option<Next>, Wrong> {
        let Some(open) = self.open.get(&id) else { return Ok(None) };
        if open.unwanted {
            self.open.remove(&id);
            return Ok(None);
        }
        let (reply, tail, room) = match given {
            Given::Reply(reply, tail, room) => (reply, tail, room),
            // One of the host's: ours were counted before they were opened.
            Given::Stream(..)
                if matches!(open.what, What::Host) && self.streams() >= keeper.limits.streams =>
            {
                (Reply::Failed { error: Error::NotAllowed, words: MANY.into() }, Vec::new(), None)
            }
            Given::Stream(stream, status) => {
                let number = self.next;
                self.next += 1;
                stream.longest(keeper.limits.message());
                self.streams.insert(number, stream);
                (Reply::Stream { stream: number, status }, Vec::new(), None)
            }
            Given::Ready(stream) => {
                let What::Next(takes, _) = open.what else { return Ok(None) };
                let Some(stream) = stream.upgrade() else { return Ok(None) };
                match stream.take(takes.most, takes.lines) {
                    Ok((piece, bytes)) => (Reply::Piece(piece), bytes, None),
                    Err((error, words)) => (Reply::Failed { error, words }, Vec::new(), None),
                }
            }
        };
        self.open.remove(&id);
        let long = tail.len() > keeper.limits.message();
        let next = Next::pack(&Event::Reply { to: id, reply }, &tail)?;
        if long || next.message.len() > keeper.limits.message() + BESIDE {
            let words = "the answer is too long".to_owned();
            let reply = Reply::Failed { error: Error::TooLarge, words };
            return Next::pack(&Event::Reply { to: id, reply }, &[]).map(Some);
        }
        Ok(Some(Next { room, ..next }))
    }

    fn ask(&mut self, keeper: &mut Keeper, message: &[u8]) -> Result<(), Wrong> {
        let (id, want, tail) = asked(message)?;
        if let Want::Cancel { id } = want {
            match self.open.get_mut(&id) {
                // They wait to be sent, whoever wants to hear of it.
                Some(Open { what: What::Sent, bytes: 1.., unwanted }) => *unwanted = true,
                Some(_) => {
                    let open = self.open.remove(&id);
                    open.iter().for_each(|open| open.what.give_up());
                    if let Some(Open { what: What::Host, .. }) = open {
                        keeper.host.cancelled(id);
                    }
                }
                None => {}
            }
            return Ok(());
        }
        if self.open.contains_key(&id) {
            return Err(Wrong::Broke(TWICE.into()));
        }
        let flood = self.bytes() + tail.len() > keeper.limits.waiting;
        if flood || self.open.len() >= keeper.limits.open {
            return Err(Wrong::Flood);
        }
        let bytes = tail.len();
        let what = self.begin(keeper, id, want, tail.to_vec());
        self.open.insert(id, Open { what, bytes, unwanted: false });
        Ok(())
    }

    fn begin(&mut self, keeper: &mut Keeper, id: u64, want: Want, tail: Vec<u8>) -> What {
        let may = keeper.may.clone();
        let asked = Asked::by(keeper.post.clone(), self.number, id);
        match want {
            Want::Sleep { ms } => {
                // Not `asked`: when `kr` itself ends this task is dropped, and a plugin that hears
                // "Gone" then asks for the next sleep at once, until the end.
                asked.forget();
                let (post, life) = (keeper.post.clone(), self.number);
                let done = async move {
                    sleep(Duration::from_millis(u64::from(ms))).await;
                    Asked::by(post, life, id).done();
                };
                What::Sleep(keeper.runtime.spawn(done).abort_handle())
            }
            Want::Next { of, most, lines, now } => match self.streams.get(&of).cloned() {
                Some(_) if most == 0 => {
                    asked.failed(Error::NotAllowed, "it asks for nothing");
                    What::Sent
                }
                Some(_) if self.takes_from(of) => {
                    asked.failed(Error::NotAllowed, "it already waits for this stream");
                    What::Sent
                }
                Some(stream) => {
                    asked.forget();
                    let most = (most as usize).min(keeper.limits.message());
                    self.next(keeper, id, &stream, Takes { of, most, lines, now })
                }
                None => {
                    asked.failed(Error::Gone, "the stream is closed");
                    What::Sent
                }
            },
            Want::Tell { to, on } => {
                match self.streams.get(&to) {
                    Some(stream) => stream.tell(tail, asked, self.lasts(keeper, on)),
                    None => asked.failed(Error::Gone, "the stream is closed"),
                }
                What::Sent
            }
            Want::Close { of } => {
                self.streams.remove(&of);
                for (&other, open) in &mut self.open {
                    if matches!(&open.what, What::Next(takes, _) if takes.of == of) {
                        open.what.give_up();
                        open.what = What::Sent;
                        let next = Asked::by(keeper.post.clone(), self.number, other);
                        next.failed(Error::Gone, "the stream is closed");
                    }
                }
                asked.done();
                What::Sent
            }
            Want::Read { path, from, most } => {
                let (all, limit) = (self.room.clone(), keeper.limits.message() as u64);
                let shared = keeper.post.shared.clone();
                What::Task(self.look(keeper, asked, async move |turn| {
                    let most = u64::from(most).min(limit);
                    let length = move || {
                        let path = may.read(&path)?;
                        let length = files::length(&path, from, most);
                        Ok((path, length))
                    };
                    let (path, length) = disk(&shared, turn.clone(), length).await?;
                    let room = all.take(length).await?;
                    // What it has grown by since comes the next time.
                    let read = move || files::read(&path, from, length).map_err(|why| failed(&why));
                    let (bytes, reply) = disk(&shared, turn, read).await?;
                    Ok(Given::Reply(reply, bytes, Some(room)))
                }))
            }
            Want::LineBefore { path, at, lines } => self.quick_look(keeper, asked, move || {
                let until = Instant::now() + DISK;
                let at = files::line_before(&may.read(&path)?, at, lines, until);
                Ok(Reply::Place { at: at.map_err(|why| failed(&why))? })
            }),
            Want::Look { path } => self.quick_look(keeper, asked, move || {
                files::look(&may.read(&path)?).map_err(|why| failed(&why))
            }),
            Want::List { path } => self.quick_look(keeper, asked, move || {
                files::list(&may.read(&path)?, may.elsewhere).map_err(|why| failed(&why))
            }),
            Want::Follow { .. } | Want::Run(_) | Want::HttpStream(_)
                if self.streams() >= keeper.limits.streams =>
            {
                asked.failed(Error::NotAllowed, MANY);
                What::Sent
            }
            Want::Follow { path, from, every, cut } => {
                let shared = keeper.post.shared.clone();
                What::Opens(self.look(keeper, asked, async move |turn| {
                    let path = disk(&shared, turn, move || may.read(&path)).await?;
                    let source = Source::Grows(Grows::new(path, from, every, cut));
                    Ok(Given::Stream(Arc::new(Stream::of(source, None)), 0))
                }))
            }
            // Here and now, so that two of them are written in their order.
            Want::Write { name } => {
                match files::write(&may.own, &name, &tail) {
                    Ok(()) => asked.done(),
                    Err((error, words)) => asked.failed(error, words),
                }
                What::Sent
            }
            Want::Remove { name } => {
                match files::remove(&may.own, &name) {
                    Ok(()) => asked.done(),
                    Err((error, words)) => asked.failed(error, words),
                }
                What::Sent
            }
            Want::Run(run) => {
                let (shared, all) = (keeper.post.shared.clone(), self.room.clone());
                // A look at the disk can end long after nobody waits for it any more. One of these
                // goes when the plugin gives it up, and the other when its time is over.
                let waits = Arc::new(());
                let ours = waits.clone();
                let task = self.look(keeper, asked, async move |turn| {
                    let still = Arc::downgrade(&ours);
                    let still = move || still.strong_count() == 2;
                    // The program can take its time to read it.
                    let room = all.take(tail.len() as u64).await?;
                    let start = move || processes::start(&may, &run, (tail, room), still);
                    let stream = disk(&shared, turn, start).await?;
                    drop(ours);
                    Ok(Given::Stream(Arc::new(stream), 0))
                });
                What::Runs { task, _waits: waits }
            }
            Want::Http(http) => {
                let (all, most) = (self.room.clone(), keeper.limits.message());
                let shared = keeper.post.shared.clone();
                let lasts = self.lasts(keeper, http.on.clone());
                What::Task(self.http(keeper, asked, http::within(&http), async move |until| {
                    let cut = http.cut;
                    let answer = local(&may, &shared, (http, tail), lasts, until).await?;
                    let (status, headers) = (answer.status().as_u16(), http::headers(&answer));
                    let (body, room) = http::body(answer, until, cut, most, &all).await?;
                    Ok(Given::Reply(Reply::Http { status, headers }, body, Some(room)))
                }))
            }
            Want::HttpStream(http) => {
                let shared = keeper.post.shared.clone();
                let lasts = self.lasts(keeper, http.on.clone());
                What::Opens(self.http(keeper, asked, http::within(&http), async move |until| {
                    let cut = http.cut;
                    let answer = local(&may, &shared, (http, tail), lasts, until).await?;
                    let status = answer.status().as_u16();
                    let stream = Stream::of(Source::Http(answer, cut), None);
                    Ok(Given::Stream(Arc::new(stream), status))
                }))
            }
            Want::Unknown => {
                asked.failed(Error::NotAllowed, "kr doesn't know this request");
                What::Sent
            }
            other => {
                match &other {
                    Want::Did { person, .. } => drop(self.wishes.remove(&Wish::Person(*person))),
                    Want::Answered { ask, of, .. } => {
                        self.wishes.remove(&Wish::Answer(ask.clone(), *of));
                    }
                    _ => {}
                }
                keeper.host.want(asked, other, tail);
                What::Host
            }
        }
    }

    /// Whether it waits for something from this stream.
    fn takes_from(&self, stream: u64) -> bool {
        let is = |open: &Open| matches!(&open.what, What::Next(takes, _) if takes.of == stream);
        self.open.values().any(is)
    }

    /// Streams that are open or about to be.
    fn streams(&self) -> usize {
        let opens = |open: &&Open| matches!(open.what, What::Opens(_) | What::Runs { .. });
        self.streams.len() + self.open.values().filter(opens).count()
    }

    /// Whether what something is for still goes on. What an earlier life left behind doesn't: the
    /// next one may send the same again.
    fn lasts(&self, keeper: &Keeper, on: On) -> Lasts {
        let (host, shared, life) = (keeper.host.clone(), keeper.post.shared.clone(), self.number);
        Box::new(move || shared.is_life(life) && (on == On::Nobody || host.lasts(&on)))
    }

    fn next(&self, keeper: &Keeper, id: u64, stream: &Arc<Stream>, takes: Takes) -> What {
        let (stream, post, life) = (stream.clone(), keeper.post.clone(), self.number);
        let ready = async move {
            stream.ready(takes.most, takes.lines, takes.now).await;
            post.answer(life, id, Given::Ready(Arc::downgrade(&stream)));
        };
        What::Next(takes, keeper.runtime.spawn(ready).abort_handle())
    }

    /// One look at the disk.
    fn quick_look(
        &self,
        keeper: &Keeper,
        asked: Asked,
        look: impl FnOnce() -> Result<Reply, Failed> + Send + 'static,
    ) -> What {
        let shared = keeper.post.shared.clone();
        What::Task(self.look(keeper, asked, async move |turn| {
            let reply = disk(&shared, turn, look).await?;
            Ok(Given::Reply(reply, Vec::new(), None))
        }))
    }

    fn look<Looks: Future<Output = Result<Given, Failed>> + Send + 'static>(
        &self,
        keeper: &Keeper,
        asked: Asked,
        look: impl FnOnce(Turn) -> Looks + Send + 'static,
    ) -> AbortHandle {
        limited(keeper, asked, &self.looks, (DISK, Error::TimedOut), look)
    }

    /// The time counts from when it has its turn.
    fn http<Asks: Future<Output = Result<Given, Failed>> + Send + 'static>(
        &self,
        keeper: &Keeper,
        asked: Asked,
        within: Duration,
        http: impl FnOnce(tokio::time::Instant) -> Asks + Send + 'static,
    ) -> AbortHandle {
        limited(keeper, asked, &self.asks, (within, Error::NotSent), async move |turn| {
            let answer = http(tokio::time::Instant::now() + within).await;
            drop(turn);
            answer
        })
    }
}

/// One of the places for those that go on at the same time.
type Turn = Arc<OwnedSemaphorePermit>;

/// Only some at the same time, in the order in which they were asked for. One that waits longer than
/// this for its turn fails so.
fn limited<Works: Future<Output = Result<Given, Failed>> + Send + 'static>(
    keeper: &Keeper,
    mut asked: Asked,
    turns: &Arc<Semaphore>,
    (most, error): (Duration, Error),
    work: impl FnOnce(Turn) -> Works + Send + 'static,
) -> AbortHandle {
    let until = tokio::time::Instant::now() + most;
    let mut turn = Box::pin(turns.clone().acquire_owned());
    // It stands in line from here on, whenever its task begins.
    let first = turn.as_mut().poll(&mut Context::from_waker(Waker::noop()));
    let task = async move {
        let turn = match first {
            Poll::Ready(turn) => Ok(turn),
            Poll::Pending => timeout_at(until, turn).await,
        };
        let Ok(Ok(turn)) = turn else {
            return asked.failed(error, "those before it take too long");
        };
        match work(Arc::new(turn)).await {
            Ok(given) => asked.give(given),
            Err((error, words)) => asked.failed(error, words),
        }
    };
    keeper.runtime.spawn(task).abort_handle()
}

/// Room for what was read and that the plugin doesn't have yet.
#[derive(Clone)]
pub struct Room {
    /// In KiB.
    all: Arc<Semaphore>,
    /// For the one body that grows large.
    pub large: Arc<Semaphore>,
}

impl Room {
    fn new(bytes: usize) -> Room {
        let all = Semaphore::new(Room::kib(bytes as u64) as usize);
        Room { all: Arc::new(all), large: Arc::new(Semaphore::new(1)) }
    }

    fn kib(bytes: u64) -> u32 {
        u32::try_from((bytes >> 10) + 1).unwrap_or(u32::MAX)
    }

    /// Waits until there is room for so many bytes. It is free again when this is dropped.
    pub async fn take(&self, bytes: u64) -> Result<OwnedSemaphorePermit, Failed> {
        let room = self.all.clone().acquire_many_owned(Room::kib(bytes));
        match timeout(DISK, room).await {
            Ok(Ok(room)) => Ok(room),
            _ => Err((Error::TimedOut, "too much waits to be taken".into())),
        }
    }
}

/// Says whether what this is for still goes on.
pub type Lasts = Box<dyn Fn() -> bool + Send + Sync>;

async fn local(
    may: &May,
    shared: &Arc<Shared>,
    http: (Http, Vec<u8>),
    lasts: Lasts,
    until: tokio::time::Instant,
) -> Result<reqwest::Response, Failed> {
    match &may.http {
        Some(local) => local.send(shared, http, lasts, until).await,
        None => Err((Error::NotAllowed, "it may use no HTTP".into())),
    }
}

/// A look at the disk, on a thread that may hang. It keeps its turn for as long as that takes, so
/// that a disk that has gone away holds only a few threads.
async fn disk<T: Send + 'static>(
    shared: &Arc<Shared>,
    turn: Turn,
    look: impl FnOnce() -> Result<T, Failed> + Send + 'static,
) -> Result<T, Failed> {
    let shared = shared.clone();
    let look = move || {
        let _turn = turn;
        let began = Instant::now();
        let done = look();
        shared.counts(began);
        done
    };
    match timeout(DISK, spawn_blocking(look)).await {
        Ok(Ok(done)) => done,
        Ok(Err(_)) => Err((Error::Failed, "it couldn't be done".into())),
        Err(_) => Err((Error::TimedOut, "the disk doesn't answer".into())),
    }
}
