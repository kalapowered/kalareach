// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! One plugin that runs. It has a thread of its own, which hands it one message at a time and then
//! does what it asked for. When it goes wrong, all that it has open is closed, the host is told,
//! and it starts again with what the host then says.

use crate::api::{self, Event, On, Start, Want};
use crate::code::Code;
use crate::files::May;
use crate::life::{Life, Next};
use crate::mail::{Asked, Mail, Post, Shared};
use crate::{Level, Limits, Wrong};
use std::collections::VecDeque;
use std::io;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, Thread};
use std::time::{Duration, Instant};
use tokio::runtime::Handle;

/// What a plugin has after the end of its process, for the last lines of a file.
const LAST: Duration = Duration::from_secs(5);
/// How long it then waits for an answer, with much open, before it hears of something else.
const LAST_ANSWER: Duration = Duration::from_secs(1);
/// How often it looks whether what people wait for is over, once it is to start again.
const LOOKS: Duration = Duration::from_secs(2);

/// One that is linked in needs more of it than a module.
const STACK: usize = 4 << 20;

/// Where a plugin runs: it answers what needs a session, a phone or the terminal. All of this but
/// [`Host::lasts`] is called on the plugin's own thread, one after the other.
pub trait Host: Send + Sync + 'static {
    /// Its first message, asked for before every start, and what was saved. What it is told from
    /// now on comes after it. `fresh`: the last one didn't get through its first message, or it was
    /// the third in a row that failed. What was saved may be the cause, so it stays out.
    fn start(&self, fresh: bool) -> (Start, Vec<u8>);
    /// It asks for something that isn't a file, a program or a stream.
    fn want(&self, asked: Asked, want: Want, tail: Vec<u8>);
    /// It doesn't want the answer to this any more.
    fn cancelled(&self, id: u64);
    /// Whether what a request over HTTP or a line in a stream is for still goes on: it is asked in
    /// the moment in which that would be sent, on another thread. It may not wait for anything.
    fn lasts(&self, on: &On) -> bool;
    fn log(&self, level: Level, line: String);
    /// It has ended, and all that it had open is closed.
    fn down(&self, down: Down);
}

/// How an instance ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Down {
    /// It went wrong. What it was told before this and didn't get to is forgotten, but for the end
    /// of its process.
    ///
    /// None and `again`: the host wanted a new one, see [`Instance::renew`]. That gets what this
    /// one was told in its last moment, and nobody waited for anything from this one. None and not
    /// `again`: its process had ended.
    pub why: Option<Wrong>,
    /// It starts again soon. Otherwise it went wrong too often and stays down.
    pub again: bool,
}

/// A plugin that runs. It ends when this is dropped.
pub struct Instance {
    post: Post,
    thread: Thread,
    /// It ends by itself, see [`Instance::end`].
    ends: bool,
}

impl Instance {
    /// Starts it, on a thread of its own. Fails if it only answers questions, or no thread can be
    /// had.
    pub fn new(
        name: &str,
        code: Arc<Code>,
        limits: Limits,
        may: May,
        runtime: Handle,
        host: impl Host,
    ) -> io::Result<Instance> {
        if code.only_answers() {
            return Err(io::Error::other("this plugin only answers questions"));
        }
        if [limits.memory, limits.open, limits.waiting, limits.streams, limits.lines].contains(&0) {
            return Err(io::Error::other("a limit is 0"));
        }
        let (sender, mail) = mpsc::channel();
        let shared = Shared::new(limits.waiting, limits.message());
        let post = Post { mail: sender, shared: Arc::new(shared) };
        let keeper = Keeper {
            code,
            renew: false,
            may: Arc::new(may),
            runtime,
            host: Arc::new(host),
            mail,
            post: post.clone(),
            late: VecDeque::new(),
            heard: None,
            last: None,
            lines: (Instant::now(), 0),
            credit: Credit::new(limits.steady),
            limits,
        };
        let thread = thread::Builder::new().name(format!("plugin {name}"));
        let thread = thread.stack_size(STACK).spawn(move || keeper.run())?;
        Ok(Instance { post, thread: thread.thread().clone(), ends: false })
    }

    /// Tells it something, and never waits. A screen takes the place of one that it hasn't seen.
    /// False: it is more than a plugin can take in one piece, a quarter of its memory, and it
    /// hears nothing of it. A screen that is as long is left out.
    pub fn tell(&self, event: &Event, tail: &[u8]) -> bool {
        self.post.tell(event, tail)
    }

    /// Starts it again as soon as nobody waits for anything from it. That is the only way to get
    /// back memory, which never gets less by itself.
    pub fn renew(&self) {
        let _ = self.post.mail.send(Mail::Renew);
    }

    /// Whether it can be told much more. Who tells it all that a program says looks here first, and
    /// lets the program wait, because one that falls behind is ended.
    pub fn keeps_up(&self) -> bool {
        self.post.shared.has_room()
    }

    /// Bytes of memory that it holds.
    pub fn memory(&self) -> usize {
        self.post.shared.memory.load(Relaxed)
    }

    /// Its process has ended: it hears [`Event::Ended`], and has five more seconds for what is
    /// left.
    pub fn end(mut self) {
        // First, so that no new one takes its place between the two.
        self.post.shared.ends.store(true, Relaxed);
        let _ = self.post.mail.send(Mail::End);
        self.thread.unpark();
        self.ends = true;
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        if !self.ends {
            self.post.shared.gone.store(true, Relaxed);
            let _ = self.post.mail.send(Mail::Stop);
            self.thread.unpark();
        }
    }
}

/// The thread: one life of the plugin after the other.
pub(crate) struct Keeper {
    code: Arc<Code>,
    /// It is to start again as soon as it can.
    renew: bool,
    pub limits: Limits,
    pub may: Arc<May>,
    pub runtime: Handle,
    pub host: Arc<dyn Host>,
    pub mail: Receiver<Mail>,
    /// What stood before an answer that it had to hear first.
    late: VecDeque<Mail>,
    /// It has much open. The time of its last answer, or since when that is so.
    heard: Option<Instant>,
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
        let (mut fails, mut wait, mut fresh) = (0, Duration::ZERO, false);
        for number in 1.. {
            if !self.pause(wait) {
                break;
            }
            self.renew = false;
            let began = Instant::now();
            // Too much can come also in a pause.
            let finish = if self.post.shared.behind.load(Relaxed) {
                Err(Wrong::Behind)
            } else {
                let (start, saved) = self.host.start(fresh);
                let Ok(start) = api::pack(&start, &saved) else { return };
                let mut started = false;
                let finish = self.live(number, &start, &mut started);
                fresh = !started;
                finish
            };
            self.post.shared.lives(0);
            self.post.shared.memory.store(0, Relaxed);
            if began.elapsed() > self.limits.well {
                fails = 0;
            }
            let behind = self.post.shared.behind.load(Relaxed);
            let why = match finish {
                Ok(Finish::Over) => break,
                Ok(Finish::Renew) => {
                    wait = Duration::ZERO;
                    self.host.down(Down { why: None, again: true });
                    continue;
                }
                // The same flag ends its work in both cases.
                Err(Wrong::Stopped) if behind => Wrong::Behind,
                Err(Wrong::Stopped) => break,
                Err(why) => why,
            };
            // What the host tells it after this is for the next life.
            if !self.forget() {
                break;
            }
            // It has heard of the end, so another life would find nothing to do. That says nothing
            // about how often it goes wrong either.
            if self.last.is_some() {
                self.host.log(Level::Error, format!("after the end of its process, {why}"));
                break;
            }
            let again = self.limits.again.get(fails).copied();
            fails += 1;
            // What was saved may be what breaks it, also after a good start. Not sooner: it may say that
            // an answer was on its way to the program, which nobody else knows.
            fresh |= fails > 2;
            wait = again.unwrap_or_default();
            self.host.down(Down { why: Some(why), again: again.is_some() });
            if again.is_none() {
                return;
            }
        }
        if self.last.is_some() {
            self.host.down(Down { why: None, again: false });
        }
    }

    /// Forgets what it was told and didn't get to, but for the end of its process: the next life
    /// comes for that. False: it is to stop.
    fn forget(&mut self) -> bool {
        let late = std::mem::take(&mut self.late);
        let mut ends = false;
        for mail in late.into_iter().chain(self.mail.try_iter()) {
            match mail {
                Mail::Event { message, .. } => self.post.shared.took(&message),
                Mail::Screen(number) => drop(self.post.shared.screen(number)),
                Mail::Renew | Mail::Answer { .. } => {}
                Mail::End => ends = true,
                Mail::Stop => return false,
            }
        }
        self.post.shared.behind.store(false, Relaxed);
        if ends {
            self.last = None;
            let _ = self.post.mail.send(Mail::End);
        }
        true
    }

    /// Does nothing for a while, unless its process has ended. False: it is to stop.
    fn pause(&self, time: Duration) -> bool {
        let until = Instant::now() + time;
        let shared = &self.post.shared;
        while !shared.gone.load(Relaxed) {
            if shared.ends.load(Relaxed) {
                return true;
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return true;
            }
            thread::park_timeout(left);
        }
        false
    }

    fn live(&mut self, number: u32, start: &[u8], started: &mut bool) -> Result<Finish, Wrong> {
        let shared = self.post.shared.clone();
        let stops = || shared.stops();
        shared.lives(number);
        self.heard = None;
        let mut life = Life::new(&self.code, &self.limits, number)?;
        let left = life.machine.start(start, &stops);
        life.after(self, left)?;
        *started = true;
        loop {
            // Not once its process has ended: this one knows what is left to read. Nor while there is
            // something that it was told: the host tells the next one of all that is open.
            let may = !shared.ends.load(Relaxed) && shared.is_heard();
            if self.renew && may && life.at_rest(&*self.host) {
                return Ok(Finish::Renew);
            }
            let through = life.is_through() && self.late.is_empty();
            if self.last.is_some_and(|until| through || Instant::now() >= until) {
                return Ok(Finish::Over);
            }
            let Some(mail) = self.next(life.is_busy(&self.limits))? else {
                return Ok(Finish::Over);
            };
            let next = match mail {
                Mail::Event { message, wish } => {
                    life.wishes.extend(wish);
                    Next { message, event: true, room: None }
                }
                Mail::Screen(number) => {
                    let Some(screen) = shared.screen(number) else { continue };
                    let screen = Next::pack(&Event::Screen(screen), &[])?;
                    if screen.message.len() > self.limits.message() {
                        continue;
                    }
                    screen
                }
                Mail::Answer { life: of, id, given } if of == number => {
                    match life.answer(self, id, given)? {
                        Some(next) => next,
                        None => continue,
                    }
                }
                Mail::Answer { .. } => continue,
                Mail::Renew => {
                    self.renew = true;
                    continue;
                }
                Mail::End => {
                    self.last.get_or_insert_with(|| Instant::now() + LAST);
                    Next::pack(&Event::Ended, &[])?
                }
                Mail::Stop => return Ok(Finish::Over),
            };
            let left = life.machine.handle(&next.message, &stops);
            let after = life.after(self, left);
            // It is counted as waiting until the plugin is through with it.
            if next.event {
                shared.took(&next.message);
            }
            drop(next.room);
            after?;
        }
    }

    /// The next thing for it. None: its time is over. All comes in its order, unless it is busy:
    /// each event can make it ask for more, so then the answers go first.
    fn next(&mut self, busy: bool) -> Result<Option<Mail>, Wrong> {
        self.heard = busy.then(|| self.heard.unwrap_or_else(Instant::now));
        loop {
            if self.post.shared.stops() {
                return Err(Wrong::Stopped);
            }
            let Some(heard) = self.heard else { break };
            let most = match self.last {
                Some(_) => self.limits.answer.min(LAST_ANSWER),
                None => self.limits.answer,
            };
            let until = heard + most;
            match self.mail.recv_timeout(until.saturating_duration_since(Instant::now())) {
                Ok(mail @ Mail::Answer { .. }) => {
                    self.heard = Some(Instant::now());
                    return Ok(Some(mail));
                }
                Ok(mail) => {
                    if matches!(mail, Mail::End) {
                        self.last = Some(Instant::now() + LAST);
                    }
                    self.late.push_back(mail);
                }
                // Nobody answers, so its limit has to end this.
                Err(_) => break,
            }
        }
        if let Some(mail) = self.late.pop_front() {
            return Ok(Some(mail));
        }
        Ok(match self.last {
            Some(until) => {
                let left = until.saturating_duration_since(Instant::now());
                self.mail.recv_timeout(left).ok()
            }
            // What people waited for can be over without a word.
            None if self.renew => Some(self.mail.recv_timeout(LOOKS).unwrap_or(Mail::Renew)),
            None => self.mail.recv().ok(),
        })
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
    /// All that can be saved up is there at the start: a person waits for the conversation then.
    fn new(steady: u64) -> Credit {
        Credit { left: Credit::most(steady), seen: Instant::now() }
    }

    /// Ten seconds of it, so only one that never rests feels this.
    fn most(steady: u64) -> i64 {
        steady.saturating_mul(10) as i64
    }

    /// Counts work, and says how long to rest after it.
    fn spend(&mut self, work: u64, steady: u64) -> Duration {
        let since = self.seen.elapsed().as_secs_f64().min(3600.0);
        self.seen = Instant::now();
        let earned = (since * steady as f64) as i64;
        self.left =
            self.left.saturating_add(earned).min(Credit::most(steady)).saturating_sub(work as i64);
        let owes = self.left.min(0).unsigned_abs();
        Duration::from_secs_f64((owes as f64 / steady.max(1) as f64).min(3600.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whoever_does_too_much_rests_until_it_is_paid() {
        let mut credit = Credit::new(1000);
        // What was saved up, and 5 seconds more.
        let rest = credit.spend(15_000, 1000);
        assert!((4.5..=5.0).contains(&rest.as_secs_f64()), "{rest:?}");
        // Without the rest it still owes that.
        assert!((4.0..=5.0).contains(&credit.spend(0, 1000).as_secs_f64()));
        // However much it is.
        assert!(credit.spend(200_000, 1000) > Duration::from_secs(200));
    }
}
