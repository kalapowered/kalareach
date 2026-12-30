// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What Claude Code waits for. An ask belongs to the hook process that brought it. Whoever answers
//! first wins: a phone, somebody at the desk, or Claude Code going on without it.
//!
//! A person only ever allows what they saw. So the id that the phones know says what is shown as
//! well as which hook asks: a question that reads differently is another question.

use super::behind::PLACE;
use super::follow::{Follow, Msg};
use super::plugin;
use super::text::short;
use super::{Screen, ask};
use crate::change;
use crate::hub::{AskTicket, Cx, HookReply, Reply, now};
use data_encoding::HEXLOWER;
use kr_wire::{Answer, Ask, AskWhat, What};
use serde_json::Value;
use std::collections::BTreeMap;
use std::time::{Duration, SystemTime};
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep};

/// A question of a subagent waits a moment for the desk, if somebody typed there this recently.
const AT_DESK: u64 = 120_000;
/// How long it waits for a key: as long as a push does for somebody who is there.
const LEAVES: Duration = Duration::from_secs(10);
const LOOK: Duration = Duration::from_millis(200);
/// How long the desk's dialog for a question may take to be drawn. Well before what waits on the
/// screen for a key gets a card of its own.
const DRAWN: Duration = Duration::from_millis(700);
const SOON: Duration = Duration::from_millis(30);
/// A question that has waited this many milliseconds is about a call that is written down.
const AGAIN: u64 = 2000;
/// A hook of the person's own may allow it while the dialog is up. A phone that rang for that would
/// have nothing to ask, so a question comes there this much later.
const ALLOWS: Duration = Duration::from_millis(400);
/// The most of a reason that a card shows.
const REASON: usize = 2000;

/// An ask that waits.
pub struct Open {
    /// The hook that asks.
    from: String,
    /// The tool call that it is about, if it is known.
    call: Option<String>,
    tool: String,
    input: Value,
    /// The subagent that asks, or nothing for Claude Code itself.
    agent: Option<String>,
    item: String,
    title: String,
    detail: String,
    /// Whether the desk's dialog said why Claude Code asks, or that there is no reason.
    read: bool,
    /// Tells its task what became of it. Gone once it was decided.
    news: Option<mpsc::UnboundedSender<News>>,
}

enum News {
    /// It was decided without us, with what was decided if that is known.
    Over(Option<String>),
    /// The desk says why Claude Code asks, which the card doesn't have.
    Why(String),
}

impl Open {
    fn settle(&mut self, how: Option<&str>) {
        if let Some(news) = self.news.take() {
            let _ = news.send(News::Over(how.map(str::to_owned)));
        }
    }
}

impl Follow {
    pub(super) fn ask(&mut self, from: String, event: &Value, hook: HookReply) {
        // Before anything waits: the call may be over by the time that the card is made.
        let mut event = event.clone();
        let agent = event["agent_id"].as_str().map(str::to_owned);
        let tool = event["tool_name"].as_str().unwrap_or_default();
        let input = &event["tool_input"];
        let known = self.asking.get(&from).cloned().or_else(|| self.call_of(&agent, tool, input));
        // One that asks again after a restart of the main process may be about a call that has
        // ended. A new one is about a call that may not be written down yet.
        let again = has_asked_for(&event, AGAIN) && agent.is_none();
        let ended = || self.reading.ended_call(tool, input).filter(|_| again);
        if let Some(call) = known.or_else(ended) {
            self.asking.insert(from.clone(), call.clone());
            event[CALL] = call.into();
        }
        let event = &event;
        // While a subagent in the background waits for us, the desk shows no dialog. Somebody who
        // may be there gets a moment to press a key.
        let desk = self.cx.desk();
        if event["agent_id"].is_string()
            // The keys may be for another pane.
            && self.behind.is_none()
            && desk.window
            && now().saturating_sub(desk.typed) < AT_DESK
        {
            let (cx, me) = (self.cx.clone(), self.me.clone());
            tokio::spawn(unless_at_desk(cx, desk.typed, me, from, event.clone(), hook));
            return;
        }
        // For a subagent in the background there is no dialog.
        if event["agent_id"].is_string() || !ask::has_reason(event) {
            self.ask_phones(from, event, hook);
            return;
        }
        // The dialog of one with a terminal of its own isn't on this screen.
        let screen = self.behind.is_none().then(|| self.screen.clone());
        let me = self.me.clone();
        tokio::spawn(with_reason(screen, me, from, event.clone(), hook));
    }

    /// The desk shows one question at a time, so why it asks the others comes to light later.
    pub(super) fn look_for_reasons(&mut self) {
        let unread = |open: &Open| !open.read && open.agent.is_none();
        if self.behind.is_some() || !self.asks.values().any(unread) {
            return;
        }
        let rows = self.screen.rows();
        for open in self.asks.values_mut().filter(|open| unread(open)) {
            let Some(why) = ask::reason(&rows, &open.tool, &open.input) else { continue };
            open.read = true;
            if let Some(news) = open.news.as_ref().filter(|_| !why.is_empty()) {
                let _ = news.send(News::Why(why));
            }
        }
    }

    /// `from` is the hook's own id: it stays while the hook asks again after a restart.
    pub(super) fn ask_phones(&mut self, from: String, event: &Value, hook: HookReply) {
        let call = event[CALL].as_str().map(str::to_owned);
        // A hook of the person's own allowed it, or somebody at the desk was quick. Dropping the
        // hook leaves it at that.
        let over = |call: &&String| self.decided.contains(call) || self.reading.has_ended(call);
        let card = card(&self.cx, &from, event, &self.before_plan);
        if let Some(call) = call.as_ref().filter(over) {
            self.asking.remove(&from);
            // It was asked before a restart of the main process, and its row still waits.
            let item = format!("{call}/ask");
            if self.cx.has(&item) {
                let (title, detail) = ask::headline(&card.what);
                let reply = Some("Answered at the computer".to_owned());
                self.cx.put(item, What::Asked { ask: card.id, title, detail, reply });
            }
            return;
        }
        self.put_card(call, card, from, event, hook);
    }

    /// The question reads differently than the one that was allowed: it takes its place.
    pub(super) fn ask_again(
        &mut self,
        old: &str,
        card: Ask,
        from: String,
        event: &Value,
        hook: HookReply,
    ) {
        match self.asks.get(old) {
            // Claude Code is gone.
            None => {}
            // Decided at the computer while the files were being read.
            Some(open) if open.news.is_none() => {
                self.ask_over(old.to_owned(), Some("Answered at the computer".to_owned()));
            }
            // Not `ask_over`: the call and its row go on to the new card.
            Some(_) => {
                let call = self.asks.remove(old).and_then(|open| open.call);
                self.put_card(call, card, from, event, hook);
            }
        }
    }

    fn put_card(
        &mut self,
        call: Option<String>,
        card: Ask,
        from: String,
        event: &Value,
        hook: HookReply,
    ) {
        let tool = event["tool_name"].as_str().unwrap_or_default().to_owned();
        let input = event["tool_input"].clone();
        let agent = event["agent_id"].as_str().map(str::to_owned);
        let id = card.id.clone();
        let (title, detail) = ask::headline(&card.what);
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
            // By the hook: the same row, however often its card is made.
            None => format!("ask:{from}"),
        };
        let line = What::Asked {
            ask: id.clone(),
            title: title.clone(),
            detail: detail.clone(),
            reply: None,
        };
        self.cx.put(item.clone(), line);
        let ticket = self.cx.put_ask(card);
        let (news, heard) = mpsc::unbounded_channel();
        let read = !ask::has_reason(event) || event[WHY].is_string();
        let news = Some(news);
        self.asking.remove(&from);
        let hook_id = from.clone();
        let open =
            Open { from: hook_id, call, tool, input, agent, item, title, detail, read, news };
        self.asks.insert(id.clone(), open);
        let (cx, back) = (self.cx.clone(), self.before_plan.clone());
        let asking = Asking { cx, from, event: event.clone(), back };
        tokio::spawn(wait(ticket, hook, heard, asking, id, self.me.clone()));
        self.palette();
        self.keep();
    }

    /// The calls that are asked about, by hook, for the next main process.
    pub(super) fn asked_calls(&self) -> BTreeMap<String, String> {
        let open = self.asks.values();
        let open = open.filter_map(|open| Some((open.from.clone(), open.call.clone()?)));
        let asking = self.asking.clone().into_iter();
        asking.filter(|(_, call)| !self.reading.has_ended(call)).chain(open).collect()
    }

    pub(super) fn ask_over(&mut self, ask: String, reply: Option<String>) {
        let Some(open) = self.asks.remove(&ask) else { return };
        let Open { call, item, title, detail, .. } = open;
        // That call was decided, so another one that is the same gets an ask of its own.
        self.calls.retain(|(.., running)| Some(running) != call.as_ref());
        let reply = Some(reply.unwrap_or_else(|| "Not answered".to_owned()));
        self.cx.put(item, What::Asked { ask, title, detail, reply });
        self.palette();
        self.keep();
    }

    /// The tool call that a request for permission is about. Claude Code doesn't name it, so it is
    /// the oldest one with this name and input that isn't decided and that no ask has yet: two that
    /// are the same are asked about in the order that they were made. A hook of the person's own may
    /// change the input after the call was made, so else it is the only one of this name. One that
    /// was decided before its question came here is found last.
    fn call_of(&self, agent: &Option<String>, tool: &str, input: &Value) -> Option<String> {
        let asked = |call: &str| {
            self.asks.values().any(|open| open.call.as_deref() == Some(call))
                || self.asking.values().any(|asking| asking == call)
        };
        let taken = |call: &str| asked(call) || self.decided.iter().any(|over| over == call);
        let named = || {
            let calls = self.calls.iter();
            calls.filter(|(of, name, _, call)| of == agent && name == tool && !taken(call))
        };
        if let Some((.., call)) = named().find(|(_, _, with, _)| with == input) {
            return Some(call.clone());
        }
        if agent.is_none()
            && let Some(call) = self.reading.open_call(tool, input, taken)
        {
            return Some(call);
        }
        let mut named = named();
        match (named.next(), named.next()) {
            (Some((.., call)), None) => Some(call.clone()),
            (Some(_), Some(_)) => None,
            (None, _) => {
                let mut calls = self.calls.iter().rev();
                let same = |(of, name, with, _): &&(Option<String>, String, Value, String)| {
                    of == agent && name == tool && with == input
                };
                let known = calls.find(same).map(|(.., call)| call.clone());
                // Of two that are the same, the other may be the one that waits.
                let runs = || {
                    let call = self.reading.open_call(tool, input, asked)?;
                    let other = self.reading.open_call(tool, input, |other| other == call);
                    other.is_none().then_some(call)
                };
                known.filter(|call| !asked(call)).or_else(|| runs().filter(|_| agent.is_none()))
            }
        }
    }

    /// What is asked about this call from now on comes too late.
    pub(super) fn decided(&mut self, call: &str) {
        if self.decided.iter().any(|over| over == call) {
            return;
        }
        self.decided.push_back(call.to_owned());
        if self.decided.len() > 64 {
            self.decided.pop_front();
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
        self.decided(call);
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
        // These two run while the person is asked.
        let asks = |tool: &str| matches!(tool, "AskUserQuestion" | "ExitPlanMode");
        for call in calls {
            let known = self.calls.iter().find(|(.., id)| id == call);
            let tool = known.map(|(_, tool, ..)| tool.as_str());
            if !tool.or_else(|| self.reading.tool_of(call)).is_some_and(asks) {
                self.decided(call);
            }
        }
        for open in self.asks.values_mut() {
            let runs = open.call.as_ref().is_some_and(|call| calls.contains(call));
            if runs && !asks(&open.tool) {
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

/// Where an event has the tool call that it is about, as far as that is known.
const CALL: &str = "kr_call";
/// Where an event has what the desk's dialog says about why Claude Code asks.
const WHY: &str = "kr_why";

/// Gives the phones a question once the desk's dialog for it has been read.
async fn with_reason(
    screen: Option<Screen>,
    me: mpsc::WeakUnboundedSender<Msg>,
    id: String,
    mut event: Value,
    mut hook: HookReply,
) {
    let began = Instant::now();
    let tool = event["tool_name"].as_str().unwrap_or_default().to_owned();
    let read = |event: &Value| screen.is_none() || event[WHY].is_string();
    while began.elapsed() < if read(&event) { ALLOWS } else { DRAWN } {
        if let Some(screen) = &screen
            && let Some(why) = ask::reason(&screen.rows(), &tool, &event["tool_input"])
        {
            event[WHY] = why.into();
        }
        tokio::select! {
            () = sleep(SOON) => {}
            () = hook.gone() => return,
        }
    }
    if let Some(me) = me.upgrade() {
        let _ = me.send(Msg::Ask { id, event, hook });
    }
}

const CHANGED: &str = "The file changed. Look again.";
const MORE: &str = "There is more to read now. Look again.";

/// What a phone is shown of a request for permission now, under an id that says so. `back` is the
/// permission mode before a plan.
fn card(cx: &Cx, from: &str, event: &Value, back: &str) -> Ask {
    let tool = event["tool_name"].as_str().unwrap_or_default();
    let input = &event["tool_input"];
    // In full, from where Claude Code is now: a `cd` moves it away from the session's folder.
    let suggestions = &event["permission_suggestions"];
    let mut files = ask::files(tool, input, event["cwd"].as_str().unwrap_or_default());
    // A folder that Claude Code offers to work in can be a link too.
    let folders = ask::offered_folders(suggestions).into_iter();
    files.names.extend(folders.map(|folder| (folder.clone(), folder)));
    let shown = ask::shown(tool, input, &mut files);
    let mut what = ask::what(tool, &shown, suggestions);
    // A `cd` moves where a command runs, and nothing in the command says so.
    let session = cx.info().map(|info| info.folder);
    if matches!(tool, "Bash" | "PowerShell")
        && let Some(at) = event["cwd"].as_str().filter(|at| session.as_deref() != Some(*at))
        && let AskWhat::Permission { detail, .. } = &mut what
    {
        detail.push_str(&format!("\nin {at}"));
    }
    if tool == "ExitPlanMode"
        && let AskWhat::Permission { detail, .. } = &mut what
    {
        *detail = format!("{}\n\n{detail}", ask::after_plan(back));
    }
    // With the call itself, because a phone allows only what has been seen of that in full.
    if let AskWhat::Permission { detail, .. } = &mut what
        && let Some(why) = ask::why(event, event[WHY].as_str())
    {
        *detail = format!("{detail}\n\n{}", short(&why, REASON)).trim_start().to_owned();
    }
    let name = match event[PLACE].as_str() {
        Some(place) if !place.is_empty() => format!("Claude Code in {place}"),
        _ => "Claude Code".to_owned(),
    };
    let mut card = cx.change_ask(&name, what, &files);
    if event[PLACE].is_string() {
        // Neither the program in front nor its folder: this one has a terminal of its own.
        "claude".clone_into(&mut card.app);
        event["cwd"].as_str().unwrap_or_default().clone_into(&mut card.folder);
    }
    // A file that is written whole may be another one by now, or one that wasn't there when the
    // card came, and Claude Code writes over that too. The card can't show it, so its number does.
    let stands = files.paths.first().filter(|_| tool == "Write").map(|path| change::stands(path));
    card.id = shown_id(from, &card, stands);
    card
}

/// 32 hex digits, so that it goes into a push as it is (see `kr_net::ask_id`).
fn shown_id(from: &str, card: &Ask, stands: Option<Option<(u64, SystemTime)>>) -> String {
    let all = (from, &card.what, card.partly_shown, card.see_first, &card.changed);
    let mut bytes = serde_json::to_vec(&all).expect("wire types always serialise");
    if let Some(stands) = stands {
        bytes.extend(format!("{stands:?}").as_bytes());
    }
    let digest = ring::digest::digest(&ring::digest::SHA256, &bytes);
    HEXLOWER.encode(&digest.as_ref()[..16])
}

/// What a waiting ask was about.
struct Asking {
    cx: Cx,
    from: String,
    event: Value,
    /// The permission mode before a plan.
    back: String,
}

fn waited_out(event: &Value) -> bool {
    // A little early: Claude Code counts from before the hook has started to run.
    has_asked_for(event, u64::from(plugin::PERSON).saturating_sub(5) * 1000)
}

/// Whether the hook has asked for this many milliseconds.
fn has_asked_for(event: &Value, limit: u64) -> bool {
    event["kr_asked"].as_u64().is_some_and(|asked| now().saturating_sub(asked) >= limit)
}

enum End {
    Phone(Option<Reply>),
    /// Claude Code has the phone's answer, in these words.
    Taken(String),
    HookGone,
    Over(Option<String>),
    Why(String),
}

impl From<Option<News>> for End {
    fn from(news: Option<News>) -> End {
        match news {
            Some(News::Why(why)) => End::Why(why),
            Some(News::Over(how)) => End::Over(how),
            None => End::Over(None),
        }
    }
}

/// Waits for whoever decides first: a phone, or somebody at the desk.
async fn wait(
    mut ticket: AskTicket,
    mut hook: HookReply,
    mut heard: mpsc::UnboundedReceiver<News>,
    asking: Asking,
    id: String,
    me: mpsc::WeakUnboundedSender<Msg>,
) {
    let Asking { cx, from, event, back } = asking;
    // The question reads differently now, so it is another one. It says so itself where a phone had
    // answered: the old one is gone before what became of that answer is read. It stands where the
    // size of the change does, which every view shows.
    let again = |mut event: Value, hook: HookReply, why: Option<String>, say: &str| {
        if let Some(why) = why {
            event[WHY] = why.into();
        }
        let mut card = card(&cx, &from, &event, &back);
        card.changed = format!("{say} {}", card.changed).trim().to_owned();
        if let Some(me) = me.upgrade() {
            let (old, card, from) = (id.clone(), Box::new(card), from.clone());
            let _ = me.send(Msg::AskAgain { old, card, from, event, hook });
        }
    };
    // A phone's answer comes first: what else has come by then is looked at with it, below.
    let end = tokio::select! {
        biased;
        reply = ticket.reply() => End::Phone(reply),
        news = heard.recv() => news.into(),
        () = hook.gone() => End::HookGone,
    };
    // The phone that was too late hears of it only once it is written down who was faster.
    let mut late = None;
    let end = match end {
        End::Phone(Some(reply)) => {
            // A yes is for what was on the screen: a file may have changed under it since.
            let yes = matches!(reply.answer, Answer::Allow { .. } | Answer::Replies { .. });
            let changed = yes && card(&cx, &from, &event, &back).id != id;
            // Reading the files takes a moment, in which the desk may have decided.
            let news = tokio::select! {
                biased;
                news = heard.recv() => Some(news.into()),
                () = hook.gone() => Some(End::HookGone),
                () = std::future::ready(()) => None,
            };
            let tool = event["tool_name"].as_str().unwrap_or_default();
            let (input, suggestions) = (&event["tool_input"], &event["permission_suggestions"]);
            match news {
                Some(end @ (End::Over(_) | End::HookGone)) => {
                    late = Some(reply);
                    end
                }
                Some(End::Why(why)) if yes => {
                    reply.refused(MORE);
                    return again(event, hook, Some(why), MORE);
                }
                _ if changed => {
                    reply.refused(CHANGED);
                    return again(event, hook, None, CHANGED);
                }
                _ => match ask::output(&reply.answer, tool, input, suggestions, &back) {
                    Some(output) => {
                        let words = ask::in_words(&reply.answer);
                        if hook.send(output).await {
                            reply.taken();
                            End::Taken(words)
                        } else {
                            late = Some(reply);
                            match heard.try_recv() {
                                // Too late by a moment: it was the desk.
                                Ok(News::Over(how)) => End::Over(how),
                                _ => End::HookGone,
                            }
                        }
                    }
                    None => End::Phone(None),
                },
            }
        }
        End::Why(why) => return again(event, hook, Some(why), ""),
        end => end,
    };
    let reply = match end {
        End::Taken(words) => Some(words),
        End::Phone(_) | End::Over(None) | End::Why(_) => None,
        // Claude Code also ends a hook that has waited as long as it may. Its dialog is still open
        // then, and nobody has decided.
        End::HookGone if waited_out(&event) => None,
        // Claude Code ends the hook when the person says no, or presses Esc.
        End::HookGone => {
            ticket.answered_here("Denied");
            Some("Denied at the computer".to_owned())
        }
        End::Over(Some(how)) => {
            ticket.answered_here(how.clone());
            Some(how)
        }
    };
    drop(late);
    if let Some(me) = me.upgrade() {
        let _ = me.send(Msg::AskOver { ask: id, reply });
    }
}
