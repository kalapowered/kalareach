// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The hooks of a program. Each comes from a process, which says whose it is: the instance for that
//! process gets it. One that no instance follows may still be about the program in front, as when a
//! conversation goes on in a service in the background, so the instance there gets it first.

use super::{Asked, Follower, Plugin, process};
use crate::hub::session::{Hook, HookReply, now};
use crate::hub::Cx;
use crate::system;
use kr_plugin_api::{self as api, Error, Event};
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::time::sleep;

/// How long the instance has to say how an ask ended whose hook is gone.
const LAST_WORD: Duration = Duration::from_secs(1);

/// The way to a hook that waits.
pub struct Waiting {
    pid: u32,
    order: oneshot::Sender<Order>,
}

enum Order {
    Print(Value, Asked),
    /// It prints nothing and ends.
    Let(Asked),
    PassOn,
}

/// Which process this hook is of. An older `kr hook` doesn't say.
fn of(hook: &Hook) -> Option<u32> {
    hook.event["kr_pid"].as_str()?.parse().ok()
}

/// Gives a hook of this plugin's to the instance that it is for. `shell` is the session's own, by
/// which it is told whether a process has another terminal.
pub fn arrives(
    cx: &Cx,
    plugin: &'static Plugin,
    front: Option<&Arc<Follower>>,
    shell: u32,
    hook: Hook,
) {
    let front = front.filter(|front| front.plugin.id == plugin.id);
    let Some(pid) = of(&hook) else {
        // Dropping it lets the program go on without us.
        if let Some(front) = front {
            front.hook(front.process.pid, shell, hook);
        }
        return;
    };
    let all = cx.hub.plugins.of(&cx.session);
    let whose = all.iter().find(|one| {
        one.plugin.id == plugin.id && (one.process.pid == pid || one.state().also.contains(&pid))
    });
    match whose.or(front) {
        Some(one) => {
            if one.process.pid != pid {
                one.state().also.insert(pid);
            }
            one.hook(pid, shell, hook);
        }
        None => to_its_own(cx, plugin, pid, shell, hook),
    }
}

/// Starts an instance for the process that this hook is of.
fn to_its_own(cx: &Cx, plugin: &'static Plugin, pid: u32, shell: u32, hook: Hook) {
    let Some(program) = system::process(pid) else { return };
    let mut process = process(&program);
    process.elsewhere = shell != 0 && !system::same_terminal(pid, shell);
    cx.follower(plugin, process, None).hook(pid, shell, hook);
}

impl Follower {
    fn hook(self: &Arc<Self>, pid: u32, shell: u32, hook: Hook) {
        let Hook { id, event, reply } = hook;
        let (order, orders) = oneshot::channel();
        self.state().hooks.insert(id.clone(), Waiting { pid, order });
        let told = api::Hook {
            id: id.clone(),
            name: event["hook_event_name"].as_str().unwrap_or_default().to_owned(),
            pid,
            env: Default::default(),
            since: event["kr_asked"].as_u64().unwrap_or_else(now),
            waits: true,
        };
        self.tell_with(Event::Hook(told), event.to_string().into_bytes());
        let follower = Arc::clone(self);
        self.runtime.spawn(follower.waits_for(id, event, reply, orders, (pid, shell)));
    }

    async fn waits_for(
        self: Arc<Self>,
        id: String,
        event: Value,
        mut reply: HookReply,
        orders: oneshot::Receiver<Order>,
        (pid, shell): (u32, u32),
    ) {
        let order = tokio::select! {
            biased;
            order = orders => order.ok(),
            () = reply.gone() => None,
        };
        let printed = match order {
            Some(Order::Print(value, asked)) => {
                let printed = reply.send(value).await;
                asked.yes(printed);
                printed
            }
            Some(Order::Let(asked)) => {
                drop(reply);
                asked.yes(true);
                true
            }
            Some(Order::PassOn) => {
                let hook = Hook { id, event, reply };
                return to_its_own(&self.cx, self.plugin, pid, shell, hook);
            }
            None => false,
        };
        self.state().hooks.remove(&id);
        self.tell(Event::HookOver { hook: id.clone(), printed });
        sleep(LAST_WORD).await;
        self.asks_without(&id);
    }

    /// Prints this as the hook's answer, or lets it end without one.
    pub(super) fn print(&self, hook: &str, tail: &[u8], asked: Asked) {
        let value = match tail {
            [] => None,
            tail => match serde_json::from_slice(tail) {
                Ok(value) => Some(value),
                Err(error) => return asked.failed(Error::Failed, error.to_string()),
            },
        };
        let Some(waiting) = self.state().hooks.remove(hook) else { return asked.yes(false) };
        let order = match value {
            Some(value) => Order::Print(value, asked),
            None => Order::Let(asked),
        };
        // It is gone by now, and dropping the order says so.
        let _ = waiting.order.send(order);
    }

    pub(super) fn pass_on(&self, hook: &str, asked: Asked) {
        let mut state = self.state();
        let Some(waiting) = state.hooks.remove(hook) else {
            drop(state);
            return asked.failed(Error::Gone, "the hook is gone");
        };
        state.also.remove(&waiting.pid);
        drop(state);
        let _ = waiting.order.send(Order::PassOn);
        asked.done();
    }
}
