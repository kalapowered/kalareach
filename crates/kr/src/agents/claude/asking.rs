// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What Claude Code waits for. An ask belongs to the hook process that brought it. Whoever answers
//! first wins: a phone, somebody at the desk, or Claude Code going on without it.

use super::ask;
use super::follow::{Follow, Msg};
use crate::hub::{AskTicket, HookReply, Reply, now};
use kr_wire::What;
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};

/// A question of a subagent isn't held back if somebody typed at the desk this recently.
const AT_DESK: u64 = 120_000;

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
        let tool = event["tool_name"].as_str().unwrap_or_default().to_owned();
        let input = event["tool_input"].clone();
        let suggestions = event["permission_suggestions"].clone();
        let agent = event["agent_id"].as_str().map(str::to_owned);
        // While a subagent in the background waits for us, the desk shows no dialog. Somebody who
        // is there gets it at once.
        let desk = self.cx.desk();
        if agent.is_some() && desk.window && now().saturating_sub(desk.typed) < AT_DESK {
            return;
        }
        let call = match &agent {
            None => self.reading.open_call(&tool, &input),
            Some(_) => None,
        };
        let call = call.or_else(|| {
            let mut calls = self.calls.iter().rev();
            let found =
                calls.find(|(of, name, with, _)| *of == agent && *name == tool && *with == input);
            found.map(|(.., call)| call.clone())
        });
        let what = ask::what(&tool, &input, &suggestions);
        let (title, detail) = ask::headline(&what);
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
        let ticket = self.cx.ask(id.clone(), "Claude Code", what);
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
        let asking = Asking { tool, input, suggestions };
        tokio::spawn(wait(ticket, hook, settled, asking, id, self.me.clone()));
        self.palette();
    }

    pub(super) fn ask_over(&mut self, ask: String, reply: Option<String>) {
        let Some(open) = self.asks.remove(&ask) else { return };
        let Open { item, title, detail, .. } = open;
        let reply = Some(reply.unwrap_or_else(|| "Not answered".to_owned()));
        self.cx.put(item, What::Asked { ask, title, detail, reply });
        self.palette();
    }

    /// A tool has run or failed, so what was asked about it is decided.
    pub(super) fn settle_call(&mut self, call: &str, tool: &str, input: &Value, how: &str) {
        for open in self.asks.values_mut() {
            if open.call.as_deref() == Some(call) || (open.tool == tool && open.input == *input) {
                open.settle(Some(how));
            }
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
        self.asks.values_mut().filter(|open| open.agent == *agent).for_each(|open| {
            open.settle(None);
        });
    }

    pub(super) fn settle_all(&mut self) {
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

/// What a waiting ask was about.
struct Asking {
    tool: String,
    input: Value,
    suggestions: Value,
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
            let Asking { tool, input, suggestions } = &asking;
            match ask::output(&reply.answer, tool, input, suggestions) {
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
