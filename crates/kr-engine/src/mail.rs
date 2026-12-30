// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The way into a plugin that runs: what it is told, and the answers to what it asked for. Nobody
//! who sends something here ever waits.

use crate::api::{self, Error, Event, On, Reply, Screen};
use crate::streams::Stream;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};
use tokio::sync::OwnedSemaphorePermit;

/// So many messages that wait mean that it doesn't keep up.
const MESSAGES: usize = 10_000;
/// Something that is done for it counts as this much work at most.
const COUNTS: Duration = Duration::from_millis(200);

#[derive(Clone)]
pub struct Post {
    pub mail: Sender<Mail>,
    pub shared: Arc<Shared>,
}

/// What both sides of the box look at.
#[derive(Default)]
pub struct Shared {
    /// Nobody wants it any more. That stays so.
    pub gone: AtomicBool,
    /// It doesn't keep up, so this life of it ends.
    pub behind: AtomicBool,
    /// Its process has ended.
    pub ends: AtomicBool,
    /// The number of the life that runs, or 0. Nobody hears an answer for another one, and what
    /// comes with it, such as a program, ends at once.
    life: Mutex<u32>,
    /// Events that wait for it, their bytes, and how many it may have.
    messages: AtomicUsize,
    bytes: AtomicUsize,
    most: usize,
    /// The bytes that one of them may have.
    longest: usize,
    /// The newest screen that it hasn't seen, and its number.
    screen: Mutex<(u64, Option<Screen>)>,
    /// What its memory has grown to.
    pub memory: AtomicUsize,
    /// What others did for it since the last time, in nanoseconds.
    pub cost: AtomicU64,
}

pub enum Mail {
    Event {
        message: Vec<u8>,
        wish: Option<Wish>,
    },
    /// A screen with this number was there. Only the newest is of use.
    Screen(u64),
    Answer {
        life: u32,
        id: u64,
        given: Given,
    },
    Renew,
    /// After the last event.
    End,
    Stop,
}

/// Something that somebody waits for the plugin to do.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Wish {
    Person(u64),
    /// To an ask, as this request has asked it.
    Answer(String, u64),
}

impl Wish {
    pub fn on(&self) -> On {
        match self {
            Wish::Person(person) => On::Person { person: *person },
            Wish::Answer(ask, of) => On::Answer { ask: ask.clone(), of: *of },
        }
    }
}

/// An answer.
pub enum Given {
    /// The room that it takes is free again once the plugin has it.
    Reply(Reply, Vec<u8>, Option<OwnedSemaphorePermit>),
    Stream(Arc<Stream>, u16),
    /// There is something to take from this stream.
    Ready(Weak<Stream>),
}

impl Post {
    pub fn answer(&self, life: u32, id: u64, given: Given) {
        // Held until it is in the box: whoever ends that life then finds it there.
        let runs = self.shared.life();
        if *runs == life {
            let _ = self.mail.send(Mail::Answer { life, id, given });
        }
    }

    /// Tells it something, and notes when too much waits. False: it is too long.
    pub fn tell(&self, event: &Event, tail: &[u8]) -> bool {
        if let Event::Screen(screen) = event {
            let _ = self.mail.send(Mail::Screen(self.shared.newer(screen)));
            return true;
        }
        if tail.len() > self.shared.longest {
            return false;
        }
        let Ok(message) = api::pack(event, tail) else { return false };
        if message.len() > self.shared.longest {
            return false;
        }
        // It is about to end, and forgets all that it was told before that.
        if self.shared.behind.load(Relaxed) {
            return true;
        }
        let wish = match event {
            Event::Person { id, .. } => Some(Wish::Person(*id)),
            Event::Answer { ask, of, .. } => Some(Wish::Answer(ask.clone(), *of)),
            _ => None,
        };
        let shared = &self.shared;
        let messages = shared.messages.fetch_add(1, Relaxed) + 1;
        let bytes = shared.bytes.fetch_add(message.len(), Relaxed) + message.len();
        if messages > MESSAGES || bytes > shared.most {
            shared.behind.store(true, Relaxed);
        }
        let _ = self.mail.send(Mail::Event { message, wish });
        true
    }
}

impl Shared {
    /// For so many bytes of events that wait, and in one of them.
    pub fn new(most: usize, longest: usize) -> Shared {
        Shared { most: most.max(longest), longest, ..Shared::default() }
    }

    /// Whether it is to stop in the middle of its work.
    pub fn stops(&self) -> bool {
        self.gone.load(Relaxed) || self.behind.load(Relaxed)
    }

    fn life(&self) -> MutexGuard<'_, u32> {
        self.life.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// From here on only what is for this life counts.
    pub fn lives(&self, number: u32) {
        *self.life() = number;
    }

    pub fn is_life(&self, number: u32) -> bool {
        *self.life() == number
    }

    /// What somebody did for it since then counts as its work.
    pub fn counts(&self, began: Instant) {
        self.cost.fetch_add(began.elapsed().min(COUNTS).as_nanos() as u64, Relaxed);
    }

    /// Whether it has heard all that it was told.
    pub fn is_heard(&self) -> bool {
        self.messages.load(Relaxed) == 0
    }

    /// Whether far less waits than would end it.
    pub fn has_room(&self) -> bool {
        self.messages.load(Relaxed) < MESSAGES / 4 && self.bytes.load(Relaxed) < self.most / 4
    }

    pub fn took(&self, message: &[u8]) {
        self.messages.fetch_sub(1, Relaxed);
        self.bytes.fetch_sub(message.len(), Relaxed);
    }

    /// Puts a screen in the place of the one that waits, with the rows that only that one had.
    fn newer(&self, screen: &Screen) -> u64 {
        let mut screen = screen.clone();
        let mut newest = self.screen.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(old) = newest.1.take()
            && (old.cols, old.lines) == (screen.cols, screen.lines)
        {
            for (at, row) in old.rows {
                screen.rows.entry(at).or_insert(row);
            }
        }
        *newest = (newest.0 + 1, Some(screen));
        newest.0
    }

    /// The screen with this number, unless a newer one waits.
    pub fn screen(&self, number: u64) -> Option<Screen> {
        let mut newest = self.screen.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if newest.0 == number { newest.1.take() } else { None }
    }
}

/// A request that somebody has to answer. If it is dropped, the plugin hears that it failed. An
/// answer that comes after the plugin was started again goes nowhere: the new one uses the same
/// numbers.
pub struct Asked {
    id: u64,
    to: Option<Box<dyn FnOnce(Given) + Send>>,
}

impl Asked {
    /// For a host that runs something else in the place of a module. It gets no streams.
    pub fn new(id: u64, answer: impl FnOnce(Reply, Vec<u8>) + Send + 'static) -> Asked {
        let to = move |given| match given {
            Given::Reply(reply, tail, _) => answer(reply, tail),
            Given::Stream(..) | Given::Ready(_) => {
                let words = "it takes no streams".to_owned();
                answer(Reply::Failed { error: Error::NotAllowed, words }, Vec::new());
            }
        };
        Asked { id, to: Some(Box::new(to)) }
    }

    pub(crate) fn by(post: Post, life: u32, id: u64) -> Asked {
        Asked { id, to: Some(Box::new(move |given| post.answer(life, id, given))) }
    }

    /// The plugin's own number for it, see [`crate::Host::cancelled`].
    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn done(self) {
        self.reply(Reply::Done, Vec::new());
    }

    pub fn reply(mut self, reply: Reply, tail: Vec<u8>) {
        self.give(Given::Reply(reply, tail, None));
    }

    pub fn failed(self, error: Error, words: impl Into<String>) {
        self.reply(Reply::Failed { error, words: words.into() }, Vec::new());
    }

    /// Gives it a stream, which it reads and closes like its own.
    pub fn stream(mut self, stream: Stream) {
        self.give(Given::Stream(Arc::new(stream), 0));
    }

    /// It is answered in another way.
    pub(crate) fn forget(mut self) {
        self.to = None;
    }

    pub(crate) fn give(&mut self, given: Given) {
        if let Some(to) = self.to.take() {
            to(given);
        }
    }
}

impl Drop for Asked {
    fn drop(&mut self) {
        let words = "nobody answered".to_owned();
        self.give(Given::Reply(Reply::Failed { error: Error::Gone, words }, Vec::new(), None));
    }
}
