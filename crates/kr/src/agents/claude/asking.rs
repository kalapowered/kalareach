// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What Claude Code waits for. An ask belongs to the hook process that brought it. Whoever answers
//! first wins: a phone, somebody at the desk, or Claude Code going on without it.

use super::ask;
use super::follow::{Follow, Msg};
use crate::hub::{AskTicket, Cx, HookReply, Reply, now};
use kr_wire::{AskWhat, What};
use serde_json::Value;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, sleep};

/// A question of a subagent waits a moment for the desk, if somebody typed there this recently.
const AT_DESK: u64 = 120_000;
/// How long it waits for a key: as long as a push does for somebody who is there.
const LEAVES: Duration = Duration::from_secs(10);
const LOOK: Duration = Duration::from_millis(200);

/// An ask that waits.
pub struct Open {
    /// The tool call that it is about, if it is known.
    call: Option<String>,
    tool: String,
    input: Value,
    /// The subagent that asks, or nothing for Claude Code itself.
    agent: Option<String>,
    item: String,
    title: String,
    detail: String,
    /// Tells its task that it was decided without us, with what was decided if that is known.
    settle: Option<oneshot::Sender<Option<String>>>,
}

impl Open {
    fn settle(&mut self, how: Option<&str>) {
        if let Some(settle) = self.settle.take() {
            let _ = settle.send(how.map(str::to_owned));
        }
    }
}

impl Follow {
    pub(super) fn ask(&mut self, id: String, event: &Value, hook: HookReply) {
        // While a subagent in the background waits for us, the desk shows no dialog. Somebody who
        // may be there gets a moment to press a key.
        let desk = self.cx.desk();
        if event["agent_id"].is_string()
            && desk.window
            && now().saturating_sub(desk.typed) < AT_DESK
        {
            let (cx, me) = (self.cx.clone(), self.me.clone());
            tokio::spawn(unless_at_desk(cx, desk.typed, me, id, event.clone(), hook));
            return;
        }
        self.ask_phones(id, event, hook);
    }

    pub(super) fn ask_phones(&mut self, id: String, event: &Value, hook: HookReply) {
        let tool = event["tool_name"].as_str().unwrap_or_default().to_owned();
        let input = event["tool_input"].clone();
        let suggestions = event["permission_suggestions"].clone();
        let agent = event["agent_id"].as_str().map(str::to_owned);
        let call = self.call_of(&agent, &tool, &input);
        // In full, from where Claude Code is now: a `cd` moves it away from the session's folder.
        let mut files = ask::files(&tool, &input, event["cwd"].as_str().unwrap_or_default());
        let shown = ask::shown(&tool, &input, &mut files);
        let mut what = ask::what(&tool, &shown, &suggestions);
        if tool == "ExitPlanMode"
            && let AskWhat::Permission { detail, .. } = &mut what
        {
            *detail = format!("{}\n\n{detail}", ask::after_plan(&self.before_plan));
        }
        let (title, detail) = ask::headline(&what);
        // Claude Code can write the plan before this one into its transcript's line for the call.
        if tool == "ExitPlanMode"
            && let Some(call) = &call
            && let Some(plan) = input["plan"].as_str()
        {
            self.cx.put(call.clone(), What::Plan { text: plan.to_owned() });
        }
        // A question and its answer are one line of the conversation: the tool's own.
        let item = match &call {
            Some(call) if tool == "AskUserQuestion" => {
                self.reading.asked(call, &id);
                call.clone()
            }
            // Allowing a run is about that run's row, and a phone shows the two as one.
            Some(call) => format!("{call}/ask"),
            None => format!("ask:{id}"),
        };
        let line = What::Asked {
            ask: id.clone(),
            title: title.clone(),
            detail: detail.clone(),
            reply: None,
        };
        self.cx.put(item.clone(), line);
        let ticket = self.cx.ask_change(id.clone(), "Claude Code", what, &files);
        let (settle, settled) = oneshot::channel();
        let open = Open {
            call,
            tool: tool.clone(),
            input: input.clone(),
            agent,
            item,
            title,
            detail,
            settle: Some(settle),
        };
        self.asks.insert(id.clone(), open);
        let back = self.before_plan.clone();
        let asking = Asking { tool, input, suggestions, back };
        tokio::spawn(wait(ticket, hook, settled, asking, id, self.me.clone()));
        self.palette();
    }

    pub(super) fn ask_over(&mut self, ask: String, reply: Option<String>) {
        let Some(open) = self.asks.remove(&ask) else { return };
        let Open { call, item, title, detail, .. } = open;
        // That call was decided, so another one that is the same gets an ask of its own.
        self.calls.retain(|(.., running)| Some(running) != call.as_ref());
        let reply = Some(reply.unwrap_or_else(|| "Not answered".to_owned()));
        self.cx.put(item, What::Asked { ask, title, detail, reply });
        self.palette();
    }

    /// The tool call that a request for permission is about. Claude Code doesn't name it, so it is
    /// the oldest one with this name and input that still runs and that no ask has yet: two that are
    /// the same are asked about in the order that they were made.
    fn call_of(&self, agent: &Option<String>, tool: &str, input: &Value) -> Option<String> {
        let taken = |call: &str| self.asks.values().any(|open| open.call.as_deref() == Some(call));
        let mut calls = self.calls.iter();
        let found = calls.find(|(of, name, with, call)| {
            of == agent && name == tool && with == input && !taken(call)
        });
        match found {
            Some((.., call)) => Some(call.clone()),
            None if agent.is_none() => self.reading.open_call(tool, input, taken),
            None => None,
        }
    }

    /// A tool has run or failed, so what was asked about it is decided.
    pub(super) fn settle_call(
        &mut self,
        call: &str,
        agent: &Option<String>,
        tool: &str,
        input: &Value,
        how: &str,
    ) {
        self.calls.retain(|(.., running)| running != call);
        if let Some(open) = self.asks.values_mut().find(|open| open.call.as_deref() == Some(call)) {
            return open.settle(Some(how));
        }
        // An ask whose call isn't known is told by name and input, if they fit that one only.
        let mut same = self.asks.values_mut().filter(|open| {
            open.call.is_none() && open.agent == *agent && open.tool == tool && open.input == *input
        });
        if let (Some(open), None) = (same.next(), same.next()) {
            open.settle(Some(how));
        }
    }

    /// A tool that runs was allowed. The transcript says so before the tool is done.
    pub(super) fn settle_started(&mut self, calls: &[String]) {
        for open in self.asks.values_mut() {
            let runs = open.call.as_ref().is_some_and(|call| calls.contains(call));
            if runs && !matches!(open.tool.as_str(), "AskUserQuestion" | "ExitPlanMode") {
                open.settle(Some("Allowed"));
            }
        }
    }

    /// The asks of Claude Code itself, or of one subagent, are stale.
    pub(super) fn settle_of(&mut self, agent: &Option<String>) {
        // Its calls are over too, also the ones that never got a result because they were refused.
        self.calls.retain(|(of, ..)| of != agent);
        self.asks.values_mut().filter(|open| open.agent == *agent).for_each(|open| {
            open.settle(None);
        });
    }

    pub(super) fn settle_all(&mut self) {
        self.calls.clear();
        self.asks.values_mut().for_each(|open| open.settle(None));
    }

    /// Claude Code is gone, and nothing more comes from this follower.
    pub(super) fn close_asks(&mut self) {
        for (ask, mut open) in std::mem::take(&mut self.asks) {
            open.settle(None);
            let reply = Some("Claude Code was closed".to_owned());
            let Open { item, title, detail, .. } = open;
            self.cx.put(item, What::Asked { ask, title, detail, reply });
        }
    }
}

/// Gives the phones a subagent's question, unless a key is pressed at the desk first: then the
/// hook ends without a word, and Claude Code shows its dialog there.
async fn unless_at_desk(
    cx: Cx,
    typed: u64,
    me: mpsc::WeakUnboundedSender<Msg>,
    id: String,
    event: Value,
    mut hook: HookReply,
) {
    let end = Instant::now() + LEAVES;
    while Instant::now() < end {
        tokio::select! {
            () = sleep(LOOK) => {}
            () = hook.gone() => return,
        }
        if cx.desk().typed != typed {
            return;
        }
    }
    if let Some(me) = me.upgrade() {
        let _ = me.send(Msg::Ask { id, event, hook });
    }
}

/// What a waiting ask was about.
struct Asking {
    tool: String,
    input: Value,
    suggestions: Value,
    /// The permission mode before a plan.
    back: String,
}

/// Waits for whoever decides first: a phone, or somebody at the desk.
async fn wait(
    mut ticket: AskTicket,
    mut hook: HookReply,
    settled: oneshot::Receiver<Option<String>>,
    asking: Asking,
    id: String,
    me: mpsc::WeakUnboundedSender<Msg>,
) {
    enum End {
        Phone(Option<Reply>),
        HookGone,
        Settled(Option<String>),
    }
    let end = tokio::select! {
        biased;
        how = settled => End::Settled(how.ok().flatten()),
        reply = ticket.reply() => End::Phone(reply),
        () = hook.gone() => End::HookGone,
    };
    let reply = match end {
        End::Phone(Some(reply)) => {
            let Asking { tool, input, suggestions, back } = &asking;
            match ask::output(&reply.answer, tool, input, suggestions, back) {
                Some(output) => {
                    let words = ask::in_words(&reply.answer);
                    if hook.send(output).await {
                        reply.taken();
                        Some(words)
                    } else {
                        None
                    }
                }
                None => None,
            }
        }
        End::Phone(None) | End::Settled(None) => None,
        // Claude Code ends the hook when the person says no, or presses Esc.
        End::HookGone => {
            ticket.answered_here("Denied");
            Some("Denied at the computer".to_owned())
        }
        End::Settled(Some(how)) => {
            ticket.answered_here(how.clone());
            Some(how)
        }
    };
    if let Some(me) = me.upgrade() {
        let _ = me.send(Msg::AskOver { ask: id, reply });
    }
}
