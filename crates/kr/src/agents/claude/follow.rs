// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The task that follows one Claude Code: its hooks, its transcript and what it waits for.

use super::text::{end_of, short};
use super::transcript::{Entry, Reading};
use super::{ask, say, tools};
use crate::agents::no;
use crate::hub::{AskTicket, Cx, Hook, HookReply, Reply, now};
use kr_wire::{Does, Got, PaletteCommand, SessionState, What, When, Why};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{MissedTickBehavior, interval};

/// How often it looks for new lines in the transcript.
const LOOK: Duration = Duration::from_millis(150);
/// How much of the end of a long transcript is read when it is opened.
const TAIL: u64 = 4 * 1024 * 1024;
/// How many items of an earlier conversation are shown.
const HISTORY: usize = 400;
/// The most of one run's output that a phone gets.
const OUTPUT: usize = 512 * 1024;
/// A question of a subagent isn't held back if somebody typed at the desk this recently.
const AT_DESK: u64 = 120_000;

pub enum Msg {
    Hook(Hook),
    Say {
        text: String,
        files: Vec<String>,
        when: When,
        done: oneshot::Sender<Got>,
    },
    Run {
        command: String,
        done: oneshot::Sender<Got>,
    },
    Output {
        item: String,
        done: oneshot::Sender<Got>,
    },
    /// Goes on where the follower of an earlier main process was.
    Restore(Vec<u8>),
    Shown,
    /// An ask is over, with what it came to if that is known.
    AskOver {
        ask: String,
        reply: Option<String>,
    },
}

/// What a follower of a later main process needs.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Kept {
    transcript: Option<PathBuf>,
    /// Everything in the transcript before this has its items.
    read: u64,
    /// When a message was last submitted.
    submitted: u64,
}

/// An ask that waits.
struct Open {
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

pub struct Follow {
    cx: Cx,
    me: mpsc::WeakUnboundedSender<Msg>,
    kept: Arc<Mutex<Kept>>,
    path: Option<PathBuf>,
    read: u64,
    reading: Reading,
    /// Where the whole output of a run is in the transcript.
    outputs: BTreeMap<String, u64>,
    /// Tool calls of hooks, for the ones that aren't in this transcript: subagent, name, input, id.
    calls: Vec<(Option<String>, String, Value, String)>,
    open: BTreeMap<String, Open>,
    /// A hook has arrived, so this Claude Code is connected.
    connected: bool,
    working: Option<u64>,
    submitted: u64,
}

impl Follow {
    pub fn new(cx: Cx, me: mpsc::WeakUnboundedSender<Msg>, kept: Arc<Mutex<Kept>>) -> Follow {
        Follow {
            cx,
            me,
            kept,
            path: None,
            read: 0,
            reading: Reading::default(),
            outputs: BTreeMap::new(),
            calls: Vec::new(),
            open: BTreeMap::new(),
            connected: false,
            working: None,
            submitted: 0,
        }
    }

    pub async fn run(mut self, mut mail: mpsc::UnboundedReceiver<Msg>) {
        let mut look = interval(LOOK);
        look.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                message = mail.recv() => match message {
                    Some(message) => self.message(message).await,
                    None => break,
                },
                _ = look.tick() => self.follow(),
            }
        }
    }

    async fn message(&mut self, message: Msg) {
        match message {
            Msg::Hook(hook) => self.hook(hook),
            Msg::Say { text, files, when, done } => {
                let _ = done.send(self.say(&text, &files, when).await);
            }
            Msg::Run { command, done } => {
                let _ = done.send(self.command(&command).await);
            }
            Msg::Output { item, done } => {
                let _ = done.send(self.output(&item));
            }
            Msg::Restore(blob) => self.restore(&blob),
            Msg::Shown => self.palette(),
            Msg::AskOver { ask, reply } => {
                if let Some(open) = self.open.remove(&ask) {
                    let reply = Some(reply.unwrap_or_else(|| "Not answered".to_owned()));
                    let Open { item, title, detail, .. } = open;
                    self.cx.put(item, What::Asked { ask, title, detail, reply });
                }
            }
        }
    }

    fn hook(&mut self, hook: Hook) {
        let Hook { id, event, reply, .. } = hook;
        let name = event["hook_event_name"].as_str().unwrap_or_default();
        let agent = event["agent_id"].as_str().map(str::to_owned);
        if !self.connected {
            self.connected = true;
            self.palette();
        }
        if agent.is_none()
            && let Some(path) = event["transcript_path"].as_str()
        {
            self.open_transcript(Path::new(path), event["source"].as_str());
        }
        // What the transcript says up to now comes before what this hook says.
        self.follow();
        let tool = event["tool_name"].as_str().unwrap_or_default();
        match name {
            "SessionStart" => {
                if event["source"] != "compact" {
                    self.rest(SessionState::Idle);
                }
            }
            // Also for a message that waits its turn, so an open ask stays.
            "UserPromptSubmit" => {
                self.submitted = now();
                self.work();
            }
            "PreToolUse" => {
                let call = event["tool_use_id"].as_str().unwrap_or_default().to_owned();
                let input = event["tool_input"].clone();
                // A subagent may go on in the background after Claude Code has finished.
                if agent.is_none() {
                    self.work();
                }
                self.calls.push((agent, tool.to_owned(), input, call));
                if self.calls.len() > 64 {
                    self.calls.remove(0);
                }
                if self.working.is_some() && !tools::hidden(tool) {
                    self.cx.line(tools::title(tool, &event["tool_input"]).0);
                }
            }
            "PostToolUse" | "PostToolUseFailure" => {
                let how = match tool {
                    "AskUserQuestion" => tools::answers(&event["tool_response"]),
                    "ExitPlanMode" => "Approved".to_owned(),
                    _ => "Allowed".to_owned(),
                };
                let call = event["tool_use_id"].as_str().unwrap_or_default();
                self.settle_call(call, tool, &event["tool_input"], &how);
            }
            "PermissionRequest" => self.ask(id, &event, reply),
            "Stop" => {
                self.settle_of(&None, None);
                self.rest(SessionState::Finished { at: now(), failed: false });
            }
            "StopFailure" => {
                self.settle_of(&None, None);
                self.rest(SessionState::Finished { at: now(), failed: true });
                let message = event["last_assistant_message"].as_str().unwrap_or_default();
                self.cx.line(short(message, 120));
            }
            "SubagentStop" => self.settle_of(&agent, None),
            "Interrupt" => {
                self.settle_of(&None, None);
                self.rest(SessionState::Idle);
            }
            "SessionEnd" => {
                self.settle_all();
                self.rest(SessionState::Idle);
            }
            _ => {}
        }
        self.keep();
    }

    fn work(&mut self) {
        if self.working.is_none() {
            let since = now();
            self.working = Some(since);
            self.cx.state(SessionState::Working { since });
            self.cx.line("");
            self.cx.can_queue(true);
            self.palette();
        }
    }

    fn rest(&mut self, state: SessionState) {
        self.working = None;
        self.cx.state(state);
        self.cx.line("");
        self.cx.can_queue(false);
        self.palette();
    }

    fn palette(&self) {
        let button = |id: &str, name: &str, hint: &str, order: u32| PaletteCommand {
            id: id.to_owned(),
            name: name.to_owned(),
            hint: hint.to_owned(),
            icon: String::new(),
            does: Does::Run,
            order,
        };
        if !self.connected {
            return;
        }
        self.cx.commands(match self.working {
            Some(_) => vec![button("claude/stop", "Stop", "Esc", 0)],
            None => vec![
                button("claude/new", "New conversation", "/clear", 0),
                button("claude/compact", "Summarise", "/compact", 1),
            ],
        });
    }

    async fn say(&mut self, text: &str, files: &[String], when: When) -> Got {
        let desk = self.cx.desk();
        let draft = desk.window && desk.typed > self.submitted;
        let now_too = when == When::Now && self.working.is_some();
        match say::message(&self.cx, text, files, draft, now_too).await {
            Ok(()) => {
                self.submitted = now();
                Got::Done
            }
            Err(_) => no(Why::Gone, "This session has ended."),
        }
    }

    async fn command(&mut self, command: &str) -> Got {
        let typed = match command {
            "claude/stop" => {
                return match self.cx.type_in(b"\x1b").await {
                    Ok(()) => Got::Done,
                    Err(_) => no(Why::Gone, "This session has ended."),
                };
            }
            "claude/new" => "/clear",
            "claude/compact" => "/compact",
            _ => return no(Why::Unsupported, "This version of kr can't do that yet."),
        };
        self.say(typed, &[], When::Queue).await
    }

    /// Follows the transcript that the hooks name now.
    fn open_transcript(&mut self, path: &Path, source: Option<&str>) {
        if self.path.as_deref() == Some(path) {
            return;
        }
        if self.path.is_some() {
            let text = match source {
                Some("clear") => "New conversation.",
                _ => "Another conversation, from here on.",
            };
            let what = What::Note { text: text.to_owned(), bad: false };
            self.cx.put(format!("switch:{}", now()), what);
        }
        self.load(path.to_owned(), 0);
    }

    /// Reads a transcript from the start of its end. Lines before `shown` have their items already.
    fn load(&mut self, path: PathBuf, shown: u64) {
        self.reading = Reading::default();
        self.outputs.clear();
        let length = std::fs::metadata(&path).map_or(0, |file| file.len());
        let start = length.saturating_sub(TAIL);
        let (lines, end) = lines(&path, start);
        let mut entries: Vec<Entry> = Vec::new();
        let mut places: BTreeMap<String, usize> = BTreeMap::new();
        // A read that starts in the middle starts with a piece of a line.
        for (place, line) in lines.into_iter().skip(usize::from(start > 0)) {
            for entry in self.reading.line(place, &line) {
                if place < shown {
                    if let Some(output) = entry.output_at {
                        self.outputs.insert(entry.id, output);
                    }
                } else if let Some(&at) = places.get(&entry.id) {
                    entries[at] = entry;
                } else {
                    places.insert(entry.id.clone(), entries.len());
                    entries.push(entry);
                }
            }
        }
        let old = entries.len().saturating_sub(HISTORY);
        for entry in entries.into_iter().skip(old) {
            self.put(entry);
        }
        self.reading.started.clear();
        self.path = Some(path);
        self.read = end;
        self.keep();
    }

    /// The new lines of the transcript.
    fn follow(&mut self) {
        let Some(path) = &self.path else { return };
        let (lines, end) = lines(path, self.read);
        if end == self.read {
            return;
        }
        for (place, line) in lines {
            for entry in self.reading.line(place, &line) {
                self.put(entry);
            }
        }
        self.read = end;
        // A tool that runs was allowed, so nobody waits for an answer about it any more.
        for call in std::mem::take(&mut self.reading.started) {
            for open in self.open.values_mut() {
                if open.call.as_deref() == Some(call.as_str())
                    && !matches!(open.tool.as_str(), "AskUserQuestion" | "ExitPlanMode")
                    && let Some(settle) = open.settle.take()
                {
                    let _ = settle.send(Some("Allowed".to_owned()));
                }
            }
        }
        self.keep();
    }

    fn put(&mut self, entry: Entry) {
        if let Some(place) = entry.output_at {
            self.outputs.insert(entry.id.clone(), place);
        }
        let at = if entry.at == 0 { now() } else { entry.at };
        self.cx.put_at(entry.id, entry.what, at);
    }

    fn keep(&self) {
        let kept =
            Kept { transcript: self.path.clone(), read: self.read, submitted: self.submitted };
        *self.kept.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = kept;
    }

    fn restore(&mut self, blob: &[u8]) {
        let Ok(kept) = serde_json::from_slice::<Kept>(blob) else { return };
        self.connected = kept.transcript.is_some();
        self.submitted = kept.submitted;
        if let Some(path) = kept.transcript {
            self.load(path, kept.read);
        }
    }

    fn ask(&mut self, id: String, event: &Value, hook: HookReply) {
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
        let (asked, headline) = (id.clone(), (title.clone(), detail.clone()));
        let what_said =
            What::Asked { ask: asked, title: headline.0, detail: headline.1, reply: None };
        self.cx.put(item.clone(), what_said);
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
        self.open.insert(id.clone(), open);
        let asking = Asking { tool, input, suggestions };
        tokio::spawn(wait(ticket, hook, settled, asking, id, self.me.clone()));
    }

    fn settle_call(&mut self, call: &str, tool: &str, input: &Value, how: &str) {
        for open in self.open.values_mut() {
            let same =
                open.call.as_deref() == Some(call) || (open.tool == tool && open.input == *input);
            if same && let Some(settle) = open.settle.take() {
                let _ = settle.send(Some(how.to_owned()));
            }
        }
    }

    /// The asks of Claude Code itself, or of one subagent, are stale.
    fn settle_of(&mut self, agent: &Option<String>, how: Option<&str>) {
        for open in self.open.values_mut() {
            if open.agent == *agent
                && let Some(settle) = open.settle.take()
            {
                let _ = settle.send(how.map(str::to_owned));
            }
        }
    }

    fn settle_all(&mut self) {
        for open in self.open.values_mut() {
            if let Some(settle) = open.settle.take() {
                let _ = settle.send(None);
            }
        }
    }

    /// The whole output of a run, from the transcript.
    fn output(&self, item: &str) -> Got {
        let found = self.path.as_deref().zip(self.outputs.get(item)).and_then(|(path, &place)| {
            let (lines, _) = lines(path, place);
            let record: Value = serde_json::from_str(&lines.first()?.1).ok()?;
            let blocks = record["message"]["content"].as_array()?;
            let result = blocks.iter().find(|block| block["tool_use_id"] == item)?;
            Some(end_of(&tools::result_text(&result["content"]), OUTPUT).0)
        });
        match found {
            Some(text) => Got::Text { text },
            None => no(Why::Gone, "That output isn't there any more."),
        }
    }
}

/// The whole lines after `from`, each with its place, and where the next one will be.
fn lines(path: &Path, from: u64) -> (Vec<(u64, String)>, u64) {
    let nothing = (Vec::new(), from);
    let Ok(mut file) = File::open(path) else { return nothing };
    let Ok(length) = file.metadata().map(|file| file.len()) else { return nothing };
    // A shorter file was written anew.
    let from = if length < from { 0 } else { from };
    if length == from || file.seek(SeekFrom::Start(from)).is_err() {
        return (Vec::new(), from);
    }
    let mut bytes = Vec::new();
    if file.take(2 * TAIL).read_to_end(&mut bytes).is_err() {
        return nothing;
    }
    let mut lines = Vec::new();
    let mut place = from;
    for line in bytes.split_inclusive(|byte| *byte == b'\n') {
        if !line.ends_with(b"\n") {
            break;
        }
        lines.push((place, String::from_utf8_lossy(line).into_owned()));
        place += line.len() as u64;
    }
    (lines, place)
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
        reply = ticket.reply() => End::Phone(reply),
        () = hook.gone() => End::HookGone,
        how = settled => End::Settled(how.ok().flatten()),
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
