// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The hooks of a program. Each comes from a process, which says whose it is: the instance for that
//! process gets it. One from a process without this terminal may still be about the program in front,
//! as when a conversation goes on in a service in the background, so the instance there gets it first.

use super::front::in_another_terminal;
use super::wants::yes;
use super::{Follower, State, lock, people, process};
use crate::hub::Cx;
use crate::hub::session::{Hook, HookReply, now};
use crate::plugins::{Module, module};
use crate::system;
use kr_engine::Asked;
use kr_plugin_api::{self as api, Error, Event, On, Taken};
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::time::{Instant, sleep};

/// How long the instance has to say how an ask ended whose hook is gone, and that a hook wasn't for
/// it.
const LAST_WORD: Duration = Duration::from_secs(1);
/// An instance that fails so soon after a hook may have failed over it. One that never comes to an
/// end with it takes a while to be ended.
const ITS_FAULT: Duration = Duration::from_secs(20);
/// An instance that has passed on a process's hooks is asked again after this: the program in front
/// may show by then what that process does.
const AGAIN: Duration = Duration::from_secs(2);
/// An instance that has a hook for so long and asks nobody because of it has lost it. Reading a long
/// conversation first takes a slow computer a part of this.
const LOST: Duration = Duration::from_secs(60);

/// A hook that the instance has.
pub struct Waiting {
    /// Later ones have higher numbers.
    number: u64,
    told: api::Hook,
    event: Value,
    /// The way to its process, if that waits for an answer.
    order: Option<oneshot::Sender<Order>>,
    /// When the instance that there is now was told.
    pub heard: Option<Instant>,
    /// So many instances in a row have failed soon after that.
    ended: u8,
}

impl Waiting {
    /// Its process waits, and nothing was printed for it.
    pub fn is_open(&self) -> bool {
        self.order.is_some()
    }

    /// The instance that there was has failed. Whether that was the second one that this hook may
    /// have ended: one that a person has yet to answer can wait while something else goes wrong.
    pub fn has_ended_two(&mut self) -> bool {
        let soon = self.heard.is_some_and(|heard| heard.elapsed() < ITS_FAULT);
        self.ended = if soon && self.is_open() { self.ended + 1 } else { 0 };
        self.ended > 1
    }
}

enum Order {
    /// These words, for the answer to this ask as this request asked it.
    Print(Value, (String, u64), Asked),
    /// It prints nothing and ends.
    Let(Asked),
    /// Another instance answers it.
    Give(oneshot::Sender<HookReply>),
}

/// What a `kr hook` from before plugins says of itself, which it put into the event.
// Remove this once none of those waits any more: they do for a day at most.
fn before(module: &Module, id: &str, event: &Value) -> api::Hook {
    let text = |name: &str| event[name].as_str().map(str::to_owned);
    let rules = module.manifest.hooks.as_ref();
    let name = rules.and_then(|rules| text(&rules.name)).unwrap_or_default();
    let config = rules.and_then(|rules| rules.env.first()).cloned().zip(text("kr_config"));
    api::Hook {
        id: id.to_owned(),
        waits: rules.is_none_or(|rules| rules.wait.contains(&name)),
        name,
        pid: text("kr_pid").and_then(|pid| pid.parse().ok()).unwrap_or_default(),
        env: config.into_iter().collect(),
        since: event["kr_asked"].as_u64().unwrap_or_else(now),
    }
}

/// Gives a hook of this plugin's to the instance that it is for. `shell` is the session's own, by
/// which it is told whether a process has another terminal.
pub fn arrives(
    cx: &Cx,
    module: &Arc<Module>,
    front: Option<&Arc<Follower>>,
    shell: u32,
    hook: Hook,
) {
    // One without an instance can answer only for its own process, and that is that nobody does.
    let hears = |one: &Arc<Follower>| one.state().hears;
    let front = front.filter(|front| front.module().id == module.id && hears(front));
    let Hook { id, event, about, reply, .. } = hook;
    let mut told = about.unwrap_or_else(|| before(module, &id, &event));
    // One that waits: dropping this lets the program go on without us. The others have their word
    // back by it, and only at the end, when the plugin has the hook: what the program does and writes
    // from then on comes after it.
    let (reply, _word) = match told.waits {
        true => (Some(reply), None),
        false => (None, Some(reply)),
    };
    if told.pid == 0 {
        if let Some(front) = front {
            told.pid = front.process.pid;
            front.hook(told, event, reply);
        }
        return;
    }
    let mut all = cx.hub.plugins.of(&cx.session);
    all.retain(|one| one.module().id == module.id);
    // One that says goodbye may be gone by now.
    let (pid, started) = (told.pid, kr_hold::started(told.pid));
    let is_it = |of: u32, since: u64| of == pid && started.is_none_or(|started| started == since);
    let own = all.iter().find(|one| is_it(one.process.pid, one.process.started));
    // What settles a question comes to where that is asked.
    let asks = all.iter().find(|one| hears(one) && one.state().asks_for(pid));
    let whose = asks
        .or(own.filter(|own| !own.process.elsewhere))
        .or(front.filter(|front| !front.state().has_passed_on(pid)))
        .or_else(|| {
            let also = |one: &State| one.also.get(&pid).is_some_and(|since| is_it(pid, *since));
            all.iter().find(|one| hears(one) && also(&one.state()))
        })
        .or(own);
    match whose {
        Some(one) => {
            if one.process.pid != pid {
                one.state().also.insert(pid, started.unwrap_or_default());
            }
            one.hook(told, event, reply);
        }
        None => to_its_own(cx, module, shell, vec![(told, event, reply)]),
    }
}

/// Starts an instance for the process that these hooks are of.
fn to_its_own(
    cx: &Cx,
    module: &Arc<Module>,
    shell: u32,
    hooks: Vec<(api::Hook, Value, Option<HookReply>)>,
) {
    let Some(pid) = hooks.first().map(|(told, ..)| told.pid) else { return };
    let Some(program) = system::process(pid) else { return };
    let mut process = process(module, &program);
    process.elsewhere = in_another_terminal(pid, shell);
    let follower = cx.follower(module, process, None, shell, false);
    for (told, event, reply) in hooks {
        follower.hook(told, event, reply);
    }
}

impl State {
    /// Whether a hook of this process waits here for an answer.
    fn asks_for(&self, pid: u32) -> bool {
        self.hooks.values().any(|hook| hook.told.pid == pid && hook.is_open())
    }

    fn has_passed_on(&self, pid: u32) -> bool {
        self.strangers.get(&pid).is_some_and(|since| since.elapsed() < AGAIN)
    }
}

impl Follower {
    fn hook(self: &Arc<Self>, told: api::Hook, event: Value, reply: Option<HookReply>) {
        self.learns(&told);
        let id = told.id.clone();
        let (order, orders) = oneshot::channel();
        let order = reply.is_some().then_some(order);
        {
            // For as long as it takes to tell it, so that an instance that is about to start doesn't
            // hear it twice.
            let mut state = self.state();
            if !state.hears {
                // Nobody will ever answer it, and dropping the reply lets its program go on.
                return;
            }
            state.hooked += 1;
            let waiting = Waiting {
                number: state.hooked,
                told: told.clone(),
                event: event.clone(),
                order,
                heard: state.runs.then(Instant::now),
                ended: 0,
            };
            state.hooks.insert(id.clone(), waiting);
            // An instance that is about to start is told of all that wait by then.
            if (state.runs || reply.is_none())
                && !self.tell_with(Event::Hook(told), event.to_string().as_bytes())
            {
                // It is too long for the instance, so its program goes on without us.
                state.hooks.remove(&id);
            }
        }
        let follower = Arc::clone(self);
        self.runtime.spawn(async move {
            match reply {
                Some(reply) => follower.waits_for(id, reply, orders).await,
                // Only for as long as it can still be passed on.
                None => {
                    sleep(LAST_WORD).await;
                    follower.state().hooks.remove(&id);
                }
            }
        });
    }

    /// A hook runs with the variables of its program, so it knows where that keeps its files. The
    /// instance may read there what its manifest names, and nothing else.
    fn learns(&self, told: &api::Hook) {
        // Another module comes before all of this or after it.
        let module = lock(&self.module);
        let allow = &module.manifest.allow;
        let mut named = told.env.clone();
        named.retain(|name, folder| allow.config.contains_key(name) && !folder.is_empty());
        self.reads.add(module::readable(allow, &named));
        lock(&self.config).extend(named);
    }

    /// Tells a new instance of the hooks that still wait.
    pub(super) fn tells_hooks(&self) {
        let mut state = self.state();
        let mut hooks: Vec<&mut Waiting> = state.hooks.values_mut().collect();
        hooks.retain(|hook| hook.order.is_some() && hook.heard.is_none());
        hooks.sort_by_key(|hook| hook.number);
        let mut too_long = Vec::new();
        for hook in hooks {
            hook.heard = Some(Instant::now());
            let told = Event::Hook(hook.told.clone());
            if !self.tell_with(told, hook.event.to_string().as_bytes()) {
                too_long.push(hook.told.id.clone());
            }
        }
        state.hooks.retain(|id, _| !too_long.contains(id));
    }

    async fn waits_for(
        self: Arc<Self>,
        id: String,
        mut reply: HookReply,
        orders: oneshot::Receiver<Order>,
    ) {
        let order = tokio::select! {
            biased;
            order = orders => order.ok(),
            () = reply.gone() => None,
            () = self.has_lost(&id) => {
                tracing::warn!("{} never asked what the hook {id} waits for", self.module().id);
                None
            }
        };
        let mut answer = None;
        let printed = match order {
            Some(Order::Print(value, of, asked)) => {
                let printed = reply.print(value).await;
                // The program has it, whatever becomes of the instance now.
                if printed == Some(true) {
                    self.answered_as(&of, Taken::Taken);
                }
                answer = Some(of);
                match printed {
                    Some(printed) => yes(asked, printed),
                    None => asked.failed(Error::Unsure, "it is gone, and may have printed that"),
                }
                printed
            }
            Some(Order::Let(asked)) => {
                drop(reply);
                yes(asked, true);
                Some(false)
            }
            Some(Order::Give(to)) => {
                // If nobody is there to take it, the program goes on without us.
                let _ = to.send(reply);
                return;
            }
            None => Some(false),
        };
        self.state().hooks.remove(&id);
        self.tell(Event::HookOver { hook: id.clone(), printed });
        sleep(LAST_WORD).await;
        // It may have been printed, and the instance hasn't said what it makes of that.
        if let (Some(answer), None) = (answer, printed) {
            self.answered_as(&answer, Taken::Unsure);
        }
        self.asks_without(&id);
    }

    /// Ends once the instance has had this hook for long and asks nobody because of it, so that the
    /// program doesn't wait for a day.
    async fn has_lost(&self, hook: &str) {
        let mut silent = Duration::ZERO;
        while silent < LOST {
            sleep(LAST_WORD).await;
            let state = self.state();
            let heard = state.hooks.get(hook).is_some_and(|waiting| waiting.heard.is_some());
            // An answer that it has made nothing of counts no more by then.
            let waits = |at: Instant| at.elapsed() < people::TO_A_QUESTION;
            let mut asks = state.asks.values().filter(|open| open.is_for(hook) && open.is_asked());
            let asks = asks.any(|open| open.answered_at().is_none_or(waits));
            silent = if heard && !asks { silent + LAST_WORD } else { Duration::ZERO };
        }
    }

    /// Prints this as the hook's answer, or lets it end without one. Words only for the answer that
    /// they are for: another one can have come for this hook since, or the question has changed.
    pub(super) fn print(&self, hook: &str, on: &On, tail: &[u8], asked: Asked) {
        let is_for = |ask: &str| self.state().asks.get(ask).is_some_and(|open| open.is_for(hook));
        let words = match (tail, on) {
            ([], _) => None,
            (tail, On::Answer { ask, of }) if is_for(ask) => {
                if !self.lasts(on) {
                    return asked.failed(Error::NotSent, "nobody waits for that any more");
                }
                match serde_json::from_slice(tail) {
                    Ok(value) => Some((value, (ask.clone(), *of))),
                    Err(error) => return asked.failed(Error::Failed, error.to_string()),
                }
            }
            // What needs nobody stands in the manifest.
            _ => return asked.failed(Error::NotAllowed, "that answers no question of this hook"),
        };
        let waiting = self.state().hooks.get_mut(hook).and_then(|waiting| waiting.order.take());
        let Some(waiting) = waiting else { return yes(asked, false) };
        let order = match words {
            Some((value, answer)) => Order::Print(value, answer, asked),
            None => Order::Let(asked),
        };
        // It is gone by now, and dropping the order says so.
        let _ = waiting.send(order);
    }

    /// This hook is another process's, and so are all others that came from there: another instance
    /// that takes that one's gets them, or its own. Those of our own process are nobody else's, so
    /// that goes on without us.
    pub(super) fn pass_on(self: &Arc<Self>, hook: &str, asked: Asked) {
        let mut hooks: Vec<Waiting> = {
            let mut state = self.state();
            let Some(pid) = state.hooks.get(hook).map(|hook| hook.told.pid) else {
                drop(state);
                return asked.failed(Error::Gone, "the hook is gone");
            };
            state.also.remove(&pid);
            let same = |_: &String, hook: &mut Waiting| hook.told.pid == pid;
            state.hooks.extract_if(same).map(|(_, hook)| hook).collect()
        };
        asked.done();
        // What the last instance asked for it is over here.
        hooks.iter().for_each(|hook| self.asks_without(&hook.told.id));
        if hooks.first().is_some_and(|hook| hook.told.pid == self.process.pid) {
            return;
        }
        hooks.sort_by_key(|hook| hook.number);
        let follower = Arc::clone(self);
        self.runtime.spawn(async move {
            let mut all = Vec::new();
            for Waiting { told, event, order, .. } in hooks {
                let reply = match order {
                    None => None,
                    Some(order) => {
                        let (give, given) = oneshot::channel();
                        let _ = order.send(Order::Give(give));
                        let Ok(reply) = given.await else { continue };
                        Some(reply)
                    }
                };
                all.push((told, event, reply));
            }
            let Some(pid) = all.first().map(|(told, ..)| told.pid) else { return };
            let module = follower.module();
            let mut others = follower.cx.hub.plugins.of(&follower.cx.session);
            // Not back to this one: it may have been given a new hook of that process since.
            others.retain(|one| {
                let ours = Arc::ptr_eq(one, &follower);
                !ours && one.module().id == module.id && one.state().hears
            });
            let started = kr_hold::started(pid);
            let also = |one: &State| {
                let since = one.also.get(&pid);
                since.is_some_and(|since| started.is_none_or(|started| started == *since))
            };
            let takes = others.iter().find(|one| also(&one.state()));
            // Its process may have ended by now, as after a goodbye.
            match takes.or_else(|| others.iter().find(|one| one.process.pid == pid)) {
                Some(one) => {
                    all.into_iter().for_each(|(told, event, reply)| one.hook(told, event, reply));
                }
                None => to_its_own(&follower.cx, &module, follower.shell, all),
            }
            // Only now, so that what comes meanwhile doesn't get there before these.
            let mut state = follower.state();
            state.strangers.retain(|_, since| since.elapsed() < AGAIN);
            state.strangers.insert(pid, Instant::now());
        });
    }
}
