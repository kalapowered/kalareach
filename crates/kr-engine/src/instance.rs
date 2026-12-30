// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! One plugin that runs. It has a thread of its own, which hands it one message at a time and then
//! does what it asked for. When it goes wrong, all that it has open is closed, the host is told,
//! and it starts again with what the host then says.

use crate::api::{self, Event, Start, Want};
use crate::files::May;
use crate::life::{Life, Next};
use crate::mail::{Asked, Mail, Post, Shared};
use crate::wasm::Code;
use crate::{Level, Limits, Wrong};
use std::io;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, Thread};
use std::time::{Duration, Instant};
use tokio::runtime::Handle;

/// A new version that goes wrong in this time gives way to the one before it.
const PROVEN: Duration = Duration::from_secs(60);
/// What a plugin has after the end of its process, for the last lines of a file.
const LAST: Duration = Duration::from_secs(5);

/// Where a plugin runs: it answers what needs a session, a phone or the terminal. All of this is
/// called on the plugin's own thread, one after the other.
pub trait Host: Send + Sync + 'static {
    /// Its first message, asked for before every start, and what was saved. What it is told from
    /// now on comes after it. `fresh`: the last one didn't get through its first message, so what
    /// was saved may be the cause and stays out.
    fn start(&self, fresh: bool) -> (Start, Vec<u8>);
    /// It asks for something that isn't a file, a program or a stream.
    fn want(&self, asked: Asked, want: Want, tail: Vec<u8>);
    /// It doesn't want the answer to this any more.
    fn cancelled(&self, id: u64);
    fn log(&self, level: Level, line: String);
    /// It has ended, and all that it had open is closed.
    fn down(&self, down: Down);
}

/// How an instance ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Down {
    /// It went wrong. What it was told and didn't get to is forgotten.
    ///
    /// None and `again`: the host wanted a new one, see [`Instance::renew`]. That gets what this
    /// one didn't get to, and nobody waits for anything from this one. None and not `again`: its
    /// process had ended.
    pub why: Option<Wrong>,
    /// It starts again soon. Otherwise it went wrong too often and stays down.
    pub again: bool,
    /// The new version went wrong at once, and the one before it is back.
    pub back: bool,
}

/// A plugin that runs. It ends when this is dropped.
pub struct Instance {
    post: Post,
    thread: Thread,
    /// It ends by itself, see [`Instance::end`].
    ends: bool,
}

impl Instance {
    /// Starts it, on a thread of its own.
    pub fn new(
        name: &str,
        code: Arc<Code>,
        limits: Limits,
        may: May,
        runtime: Handle,
        host: impl Host,
    ) -> io::Result<Instance> {
        let (sender, mail) = mpsc::channel();
        let post = Post { mail: sender, shared: Arc::new(Shared::new(limits.waiting)) };
        let keeper = Keeper {
            code,
            newer: None,
            before: None,
            may: Arc::new(may),
            runtime,
            host: Box::new(host),
            mail,
            post: post.clone(),
            last: None,
            lines: (Instant::now(), 0),
            credit: Credit { left: limits.steady as i64, seen: Instant::now() },
            limits,
        };
        let thread = thread::Builder::new().name(format!("plugin {name}"));
        let thread = thread.stack_size(1 << 20).spawn(move || keeper.run())?;
        Ok(Instance { post, thread: thread.thread().clone(), ends: false })
    }

    /// Tells it something, and never waits. A screen takes the place of one that it hasn't seen.
    pub fn tell(&self, event: &Event, tail: &[u8]) {
        self.post.tell(event, tail);
    }

    /// Starts it again as soon as nobody waits for anything from it: with a newer version, or with
    /// the same one to give back memory, which never gets less by itself.
    pub fn renew(&self, code: Arc<Code>) {
        let _ = self.post.mail.send(Mail::Renew(code));
    }

    /// Bytes of memory that it holds.
    pub fn memory(&self) -> usize {
        self.post.shared.memory.load(Relaxed)
    }

    /// Its process has ended: it hears [`Event::Ended`], and has five more seconds for what is
    /// left.
    pub fn end(mut self) {
        self.tell(&Event::Ended, &[]);
        let _ = self.post.mail.send(Mail::End);
        self.ends = true;
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        if !self.ends {
            self.post.shared.stop.store(true, Relaxed);
            let _ = self.post.mail.send(Mail::Stop);
            self.thread.unpark();
        }
    }
}

/// The thread: one life of the plugin after the other.
pub(crate) struct Keeper {
    code: Arc<Code>,
    /// It takes the place of the other one as soon as it can.
    newer: Option<Arc<Code>>,
    /// The version before this one, until this one has proven itself.
    before: Option<Arc<Code>>,
    pub limits: Limits,
    pub may: Arc<May>,
    pub runtime: Handle,
    pub host: Box<dyn Host>,
    pub mail: Receiver<Mail>,
    pub post: Post,
    /// Its process has ended, and it has until then.
    last: Option<Instant>,
    /// Lines in the log since then.
    lines: (Instant, usize),
    credit: Credit,
}

enum Finish {
    /// Its process has ended, or nobody wants it any more.
    Over,
    Renew,
}

impl Keeper {
    fn run(mut self) {
        let (mut fails, mut wait, mut fresh, mut renewed) = (0, Duration::ZERO, false, false);
        for number in 1.. {
            if !self.pause(wait) || !renewed && !self.forget() {
                break;
            }
            if let Some(newer) = self.newer.take() {
                let new = !Arc::ptr_eq(&newer, &self.code);
                let before = std::mem::replace(&mut self.code, newer);
                self.before = new.then_some(before);
            }
            let (start, saved) = self.host.start(fresh);
            let Ok(start) = api::pack(&start, &saved) else { return };
            let began = Instant::now();
            let mut started = false;
            let finish = self.live(number, &start, &mut started);
            self.post.shared.memory.store(0, Relaxed);
            renewed = matches!(finish, Ok(Finish::Renew));
            let behind = self.post.shared.behind.load(Relaxed);
            let why = match finish {
                Ok(Finish::Over) => break,
                Ok(Finish::Renew) => {
                    (wait, fresh) = (Duration::ZERO, false);
                    self.host.down(Down { why: None, again: true, back: false });
                    continue;
                }
                // The same flag ends its work in both cases.
                Err(Wrong::Stopped) if behind => Wrong::Behind,
                Err(Wrong::Stopped) => break,
                // It was nearly through.
                Err(_) if self.last.is_some() => break,
                Err(why) => why,
            };
            let ran = began.elapsed();
            let back = self.before.take().filter(|_| ran < PROVEN);
            let gives_way = back.is_some();
            if gives_way || ran > self.limits.well {
                fails = 0;
            }
            if let Some(before) = back {
                self.code = before;
            }
            let again = self.limits.again.get(fails).copied();
            fails += 1;
            (wait, fresh) = (again.unwrap_or_default(), !started);
            self.host.down(Down { why: Some(why), again: again.is_some(), back: gives_way });
            if again.is_none() {
                return;
            }
        }
        if self.last.is_some() {
            self.host.down(Down { why: None, again: false, back: false });
        }
    }

    /// Forgets what came before a start: the first message has it all. False: it is to stop.
    fn forget(&mut self) -> bool {
        while let Ok(mail) = self.mail.try_recv() {
            match mail {
                Mail::Event { message, .. } => self.post.shared.took(&message),
                Mail::Screen(number) => drop(self.post.shared.screen(number)),
                Mail::Renew(code) => self.newer = Some(code),
                Mail::Answer { .. } => {}
                Mail::End => self.last = Some(Instant::now()),
                Mail::Stop => return false,
            }
        }
        if self.last.is_some() {
            return false;
        }
        if self.post.shared.behind.swap(false, Relaxed) {
            // A stop that came meanwhile is in the mail too.
            self.post.shared.stop.store(false, Relaxed);
        }
        true
    }

    /// Does nothing for a while. False: it is to stop.
    fn pause(&self, time: Duration) -> bool {
        let until = Instant::now() + time;
        while !self.post.shared.stop.load(Relaxed) || self.post.shared.behind.load(Relaxed) {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return true;
            }
            thread::park_timeout(left);
        }
        false
    }

    fn live(&mut self, number: u32, start: &[u8], started: &mut bool) -> Result<Finish, Wrong> {
        let mut life = Life::new(&self.code, &self.limits, number)?;
        let left = life.machine.start(start, &self.post.shared.stop);
        life.after(self, left)?;
        *started = true;
        loop {
            if self.newer.is_some() && self.last.is_none() && life.at_rest() {
                return Ok(Finish::Renew);
            }
            if self.last.is_some() && life.is_through() {
                return Ok(Finish::Over);
            }
            let wait = self.last.map(|until| until.saturating_duration_since(Instant::now()));
            let mail = match wait {
                Some(wait) => self.mail.recv_timeout(wait).ok(),
                None => self.mail.recv().ok(),
            };
            let Some(mail) = mail else { return Ok(Finish::Over) };
            let next = match mail {
                Mail::Event { message, wish } => {
                    life.wishes.extend(wish);
                    Next { message, event: true, room: None }
                }
                Mail::Screen(number) => match self.post.shared.screen(number) {
                    Some(screen) => Next::pack(&Event::Screen(screen), &[])?,
                    None => continue,
                },
                Mail::Answer { life: of, id, given } if of == number => {
                    match life.answer(self, id, given)? {
                        Some(next) => next,
                        None => continue,
                    }
                }
                Mail::Answer { .. } => continue,
                Mail::Renew(code) => {
                    self.newer = Some(code);
                    continue;
                }
                Mail::End => {
                    self.last = Some(Instant::now() + LAST);
                    continue;
                }
                Mail::Stop => return Ok(Finish::Over),
            };
            let left = life.machine.handle(&next.message, &self.post.shared.stop);
            let after = life.after(self, left);
            // It is counted as waiting until the plugin is through with it.
            if next.event {
                self.post.shared.took(&next.message);
            }
            drop(next.room);
            after?;
        }
    }

    pub fn log(&mut self, lines: Vec<(Level, String)>) {
        for (level, line) in lines {
            if self.lines.0.elapsed() > Duration::from_secs(60) {
                self.lines = (Instant::now(), 0);
            }
            self.lines.1 += 1;
            if self.lines.1 <= self.limits.lines {
                self.host.log(level, line);
            } else if self.lines.1 == self.limits.lines + 1 {
                self.host.log(Level::Warn, "it writes too much, and the rest is left out".into());
            }
        }
    }

    /// Counts work, and rests after it if there was too much. False: it is to stop.
    pub fn pay(&mut self, work: u64) -> bool {
        // What others do for it counts too: a nanosecond is about an instruction.
        let work = work.saturating_add(self.post.shared.cost.swap(0, Relaxed));
        let rest = self.credit.spend(work, self.limits.steady);
        self.pause(rest)
    }
}

/// How much more it may do before it is slowed down.
struct Credit {
    left: i64,
    seen: Instant,
}

impl Credit {
    /// Counts work, and says how long to rest after it.
    fn spend(&mut self, work: u64, steady: u64) -> Duration {
        let since = self.seen.elapsed().as_secs_f64().min(3600.0);
        self.seen = Instant::now();
        // Ten seconds of it can be saved up, so only one that never rests feels this.
        let most = steady.saturating_mul(10) as i64;
        let earned = (since * steady as f64) as i64;
        self.left = self.left.saturating_add(earned).min(most).saturating_sub(work as i64);
        let owes = self.left.min(0).unsigned_abs();
        Duration::from_secs_f64((owes as f64 / steady.max(1) as f64).min(1.0))
    }
}
