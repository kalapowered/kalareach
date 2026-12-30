// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Claude Code's transcript, one JSON record a line, as items of a conversation.

use super::text::{end_of, millis, short};
use super::tools;
use crate::agents::shell::links::plain;
use crate::link::file_ref;
use kr_wire::{FileRef, RunState, TodoEntry, TodoState, What};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};

/// The end of a run's output that goes with its item. The rest is asked for.
const OUTPUT: usize = 4 * 1024;
/// So many calls with a result are remembered, and of so many what they were.
const ENDED: usize = 1000;
const COMPARED: usize = 64;

pub struct Entry {
    pub id: String,
    pub at: u64,
    pub what: What,
    /// The place in the transcript of the line that has the whole output of a run.
    pub output_at: Option<u64>,
    /// The words and files of a message of a phone's, as the phone sent them.
    pub phone: Option<(String, Vec<String>)>,
}

/// A message from a phone that was typed and that Claude Code hasn't written down yet.
#[derive(Clone, Serialize, Deserialize)]
pub struct Typed {
    pub serial: u64,
    /// The row that it goes back to, for a message that a stop had held.
    pub id: Option<String>,
    /// The words as they were typed.
    pub words: String,
    pub files: Vec<String>,
    pub at: u64,
    /// A command that Claude Code took. It may write that down under another name, or not at all.
    #[serde(default)]
    pub taken: bool,
}

impl Typed {
    /// Whether a record with these words is this message.
    fn written(&self, text: &str, at: u64) -> bool {
        // An older record with the same words is another message, in a conversation that is read
        // again.
        if at + 2000 < self.at {
            return false;
        }
        if self.files.is_empty() {
            return text == self.words;
        }
        // A file that isn't a picture stands in the words as its path.
        let plain = text.replace('\\', "");
        let names = |file: &String| Path::new(file).file_name()?.to_str().map(str::to_owned);
        let named = || self.files.iter().filter_map(names).any(|name| plain.contains(&name));
        // A picture sent with no words leaves none.
        text.ends_with(&self.words) && (!self.words.is_empty() || text.is_empty() || named())
    }
}

/// Printed words as the terminal shows them, cut to what a phone takes.
fn readable(text: &str) -> String {
    let text = plain(text).replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&");
    text[..text.floor_char_boundary(PRINTED)].trim().to_owned()
}

fn with_output(title: String, text: String) -> What {
    let mut what = tools::ran(title, String::new(), RunState::Good);
    if let What::Ran { output, .. } = &mut what {
        *output = text;
    }
    what
}

struct Call {
    name: String,
    input: Value,
    at: u64,
}

/// The note of a turn that the person stopped.
pub const STOPPED: &str = "Stopped.";

/// What Claude Code writes under the person's name for itself.
const ITS_OWN: [&str; 4] =
    ["<local-command-stdout>", "<local-command-caveat>", "<system-reminder>", "<agent-message "];

/// How a round of Stop hooks ended.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Round {
    /// The turn is over.
    Over,
    /// One of them sent Claude on.
    SentOn,
}

#[derive(Default)]
pub struct Reading {
    /// Where Claude Code writes its plans. A plan shows as one, not as a change to a file.
    pub plans: PathBuf,
    /// Tool calls that have no result yet.
    open: BTreeMap<String, Call>,
    /// Calls whose work goes on after their result: a subagent, or a command in the background.
    background: BTreeMap<String, Call>,
    /// The ask that stands for a question or a plan, by tool call.
    asks: BTreeMap<String, String>,
    todo: Vec<(String, TodoEntry)>,
    todo_id: String,
    /// Messages that wait until Claude takes them: item id and text.
    queued: Vec<(String, String)>,
    /// Those of them that carry a picture, by item id.
    pictured: BTreeSet<String>,
    /// When this Claude Code started, if it did while we listened: what the transcript says was
    /// queued before went with the one before it.
    pub began: u64,
    /// Those that have left the queue. Their own records follow, and are the same items.
    dequeued: Vec<(String, String)>,
    /// Those that went back to the box, one record each: after a stop, or by Up at the desk.
    pub popped: Vec<String>,
    /// What phones have typed that isn't written down yet.
    pub typed: Vec<Typed>,
    /// The items of messages that phones sent.
    pub ours: BTreeSet<String>,
    /// For a held message that was sent: its row, by the item that its record would be.
    pub rows: BTreeMap<String, String>,
    /// A turn has begun, and nothing says yet that it is over. One that was stopped before its
    /// answer has no end.
    pub turn: bool,
    /// No person asked for the newest turn: work in the background has ended, or another agent
    /// said something.
    pub news: bool,
    /// How many turns nobody asked for.
    pub unasked: usize,
    /// The person has said something in this conversation.
    pub talked: bool,
    /// Claude has given its answer. Hooks may still run before the turn is over.
    pub answered: bool,
    /// A Stop hook has sent Claude on, as `/goal` does: the end that is written next is none.
    sent_back: bool,
    /// What the line that was just read says of the Stop hooks that ran.
    pub round: Option<Round>,
    /// When the person's last message was written.
    pub asked_at: u64,
    /// The last message of the person, which an attached picture's record comes after.
    last: Option<(String, String, Vec<FileRef>)>,
    /// Tool calls that have begun to run, because somebody or a rule said yes.
    pub started: Vec<String>,
    /// How many messages and commands of the person's, and news for Claude, it has.
    pub said: usize,
    /// Those that have a result, the newest first, and of the last ones also what they were.
    ended: VecDeque<(String, Option<(String, Value)>)>,
    /// The command of Claude Code's own that was typed last.
    command: String,
    /// The shell line of the person's whose output hasn't come: its item, time and words.
    bang: Option<(String, u64, String)>,
}

impl Reading {
    /// The items that the line at this place makes or changes.
    pub fn line(&mut self, place: u64, line: &str) -> Vec<Entry> {
        let mut out = Vec::new();
        self.round = None;
        let Ok(record) = serde_json::from_str::<Value>(line) else { return out };
        if record["isSidechain"] == true {
            return out;
        }
        let at = record["timestamp"].as_str().and_then(millis).unwrap_or(0);
        let id = record["uuid"].as_str().unwrap_or_default();
        match record["type"].as_str() {
            Some("user") if record["isMeta"] == true => self.attached(&record, at, &mut out),
            Some("user") if record["isCompactSummary"] != true => {
                self.user(&record, place, id, at, &mut out);
            }
            Some("assistant") => {
                // An error of the service ends it.
                self.turn = record["isApiErrorMessage"] != true;
                self.sent_back = false;
                self.answered = record["message"]["stop_reason"] == "end_turn";
                self.assistant(&record, id, at, &mut out);
            }
            Some("api-request") => (self.turn, self.answered) = (true, false),
            Some("system") if record["subtype"] == "stop_hook_summary" => {
                // A hook that says to stop wins over one that says to go on. That a hook failed,
                // which the summary also says, sends Claude nowhere.
                if std::mem::take(&mut self.sent_back) && record["preventedContinuation"] != true {
                    self.round = Some(Round::SentOn);
                } else {
                    self.turn = false;
                    self.round = Some(Round::Over);
                }
            }
            Some("system") if record["subtype"] == "turn_duration" => {
                self.turn = false;
                self.sent_back = false;
                self.round = Some(Round::Over);
            }
            Some("system") if record["subtype"] == "compact_boundary" => {
                let text = "Older messages were summarised to make room.".to_owned();
                out.push(entry(id, at, What::Note { text, bad: false }));
            }
            Some("system") if record["subtype"] == "local_command" => {
                let content = record["content"].as_str().unwrap_or_default();
                match between(content, "<command-name>", "</command-name>") {
                    Some(name) => name.clone_into(&mut self.command),
                    None => self.printed(content, id, at, &mut out),
                }
            }
            // Such as "Unknown command", which only the terminal would show, or that Claude Code
            // goes on by itself once a limit is over.
            Some("system") if record["subtype"] == "informational" => {
                if let Some(text) = record["content"].as_str()
                    && (record["level"] == "warning" || text.starts_with("Usage limit"))
                {
                    out.push(entry(id, at, What::Note { text: plain(text), bad: false }));
                }
            }
            Some("queue-operation") => self.queue(&record, at, &mut out),
            Some("attachment") if record["attachment"]["type"] == "queued_command" => {
                if let Some(text) = record["attachment"]["prompt"].as_str() {
                    self.delivered(text.trim(), at, &mut out);
                }
            }
            Some("call-started") => {
                if let Some(call) = record["toolUseId"].as_str() {
                    self.started.push(call.to_owned());
                    // Written when a tool that was asked about begins to run: the wait before it
                    // was the person's, not the step's.
                    if let Some(open) = self.open.get_mut(call) {
                        open.at = open.at.max(at);
                    }
                }
            }
            _ => {}
        }
        out
    }

    /// A call without a result that has this name and input, and that isn't `taken`.
    pub fn open_call(
        &self,
        name: &str,
        input: &Value,
        taken: impl Fn(&str) -> bool,
    ) -> Option<String> {
        let mut open = self.open.iter();
        let found = open.find(|(id, call)| call.name == name && call.input == *input && !taken(id));
        found.map(|(id, _)| id.clone())
    }

    pub fn has_ended(&self, call: &str) -> bool {
        self.ended.iter().any(|(id, _)| id == call)
    }

    /// The last call with this name and input that has a result, unless another one has none.
    pub fn ended_call(&self, name: &str, input: &Value) -> Option<String> {
        if self.open_call(name, input, |_| false).is_some() {
            return None;
        }
        let same = |(_, what): &&(String, Option<(String, Value)>)| {
            what.as_ref().is_some_and(|(of, with)| of == name && with == input)
        };
        self.ended.iter().find(same).map(|(id, _)| id.clone())
    }

    /// The tool of a call without a result.
    pub fn tool_of(&self, call: &str) -> Option<&str> {
        self.open.get(call).map(|call| call.name.as_str())
    }

    /// The question of this tool call is asked under this id.
    pub fn asked(&mut self, call: &str, ask: &str) {
        self.asks.insert(call.to_owned(), ask.to_owned());
    }

    fn user(&mut self, record: &Value, place: u64, id: &str, at: u64, out: &mut Vec<Entry>) {
        let content = &record["message"]["content"];
        if let Some(text) = content.as_str() {
            return self.said(text, id, at, out);
        }
        let mut texts = Vec::new();
        for block in content.as_array().into_iter().flatten() {
            match block["type"].as_str() {
                Some("tool_result") => self.result(record, block, place, at, out),
                Some("text") => texts.push(block["text"].as_str().unwrap_or_default()),
                _ => {}
            }
        }
        if !texts.is_empty() {
            self.said(&texts.join("\n"), id, at, out);
        }
    }

    fn said(&mut self, text: &str, id: &str, at: u64, out: &mut Vec<Entry>) {
        self.said += 1;
        let text = text.trim();
        if text.starts_with("<task-notification>") {
            self.begins_unasked();
            return self.background_ended(text, at, out);
        }
        if text.starts_with("<local-command-stdout>") {
            return self.printed(text, id, at, out);
        }
        if text.starts_with("<bash-stdout>") {
            return self.shell_printed(text, out);
        }
        if text.starts_with("<agent-message ") {
            self.begins_unasked();
        }
        if text.is_empty() || ITS_OWN.iter().any(|own| text.starts_with(own)) {
            return;
        }
        // A command is the same message as its words, which may have waited or been held.
        let command = between(text, "<command-name>", "</command-name>").map(|name| {
            name.clone_into(&mut self.command);
            let args = between(text, "<command-args>", "</command-args>").unwrap_or_default();
            format!("{name} {args}").trim_end().to_owned()
        });
        if let Some(line) = between(text, "<bash-input>", "</bash-input>") {
            let title = format!("! {line}");
            self.bang = Some((id.to_owned(), at, title.clone()));
            return out.push(entry(id, at, tools::ran(title, String::new(), RunState::Good)));
        }
        if text.starts_with("[Request interrupted") {
            self.turn = false;
            let what = What::Note { text: STOPPED.to_owned(), bad: false };
            return out.push(entry(id, at, what));
        }
        // Many a command of Claude Code's own begins no turn.
        if command.is_none() {
            self.begins();
        }
        let text = command.unwrap_or_else(|| as_written(text));
        // Of two with the same words, the one that has left the queue.
        let waited = self.dequeued.iter().position(|(_, waiting)| *waiting == text);
        if waited.is_none() && self.queued.iter().any(|(_, waiting)| *waiting == text) {
            return self.delivered(&text, at, out);
        }
        let waited = waited.map(|at| self.dequeued.remove(at).0);
        let again = self.phone(&text, at).and_then(|typed| typed.id);
        if let Some(id) = &again {
            self.ours.insert(id.clone());
        }
        let id = self.row(waited.unwrap_or_else(|| id.to_owned()), again);
        self.asked_at = at;
        self.last = Some((id.clone(), text.clone(), Vec::new()));
        out.push(said(&id, at, text, false));
    }

    fn begins(&mut self) {
        self.turn = true;
        self.answered = false;
        self.news = false;
    }

    fn begins_unasked(&mut self) {
        self.begins();
        self.news = true;
        self.unasked += 1;
    }

    /// Whether work goes on in the background.
    pub fn is_in_background(&self) -> bool {
        !self.background.is_empty()
    }

    /// The message of a phone's that a record with these words is.
    fn phone(&mut self, text: &str, at: u64) -> Option<Typed> {
        let found = self.typed.iter().position(|typed| typed.written(text, at))?;
        Some(self.typed.remove(found))
    }

    /// The row of the message that this item is: `again` for one that was held and sent just now.
    fn row(&mut self, item: String, again: Option<String>) -> String {
        if let Some(row) = again {
            self.rows.insert(item, row.clone());
            return row;
        }
        self.rows.get(&item).cloned().unwrap_or(item)
    }

    /// Of the messages that wait, those that phones sent.
    pub fn ours_waiting(&self) -> BTreeSet<String> {
        self.waiting_rows().filter(|id| self.is_ours(id)).map(str::to_owned).collect()
    }

    /// Whether this item is a message that a phone sent.
    pub fn is_ours(&self, id: &str) -> bool {
        self.ours.contains(id)
    }

    /// The words of the messages that wait in Claude Code's queue, oldest first.
    pub fn waiting(&self) -> Vec<String> {
        self.queued.iter().map(|(_, text)| text.clone()).collect()
    }

    /// The rows of what waits.
    pub fn waiting_rows(&self) -> impl Iterator<Item = &str> {
        self.queued.iter().map(|(id, _)| id.as_str())
    }

    /// Whether this message carries a picture.
    pub fn is_pictured(&self, id: &str) -> bool {
        self.pictured.contains(id)
    }

    /// Nothing waits any more, whatever the transcript says. Gives the rows of what did, and
    /// their words.
    pub fn forget_waiting(&mut self, since: u64) -> Vec<(String, String)> {
        self.began = since;
        self.dequeued.clear();
        std::mem::take(&mut self.queued)
    }

    /// What a command of Claude Code's own printed under the prompt, such as /context: a phone
    /// reads it here, as the person at the desk reads it there.
    fn printed(&self, content: &str, id: &str, at: u64, out: &mut Vec<Entry>) {
        /// What says that nothing happened, or what a note or a button says already.
        const QUIET: [&str; 8] = [
            "dismissed",
            "ancelled",
            "(no content)",
            "No changes",
            "Kept model as",
            "Set model to",
            "Set effort level to",
            "Compacted",
        ];
        let Some(text) = between(content, "<local-command-stdout>", "</local-command-stdout>")
        else {
            return;
        };
        let text = readable(text);
        let one = !text.contains('\n');
        if text.is_empty() || one && QUIET.iter().any(|quiet| text.contains(quiet)) {
            return;
        }
        let what = if one {
            What::Note { text, bad: false }
        } else {
            with_output(self.command.clone(), text)
        };
        out.push(entry(id, at, what));
    }

    /// What a shell line of the person's printed, which goes under that line.
    fn shell_printed(&mut self, content: &str, out: &mut Vec<Entry>) {
        let Some((id, at, title)) = self.bang.take() else { return };
        let stdout = between(content, "<bash-stdout>", "</bash-stdout>").unwrap_or_default();
        let stderr = between(content, "<bash-stderr>", "</bash-stderr>").unwrap_or_default();
        let text = readable(&[stdout, stderr].join("\n"));
        if !text.is_empty() {
            out.push(entry(&id, at, with_output(title, text)));
        }
    }

    /// Claude Code names the file of an attached picture in a record of its own.
    fn attached(&mut self, record: &Value, at: u64, out: &mut Vec<Entry>) {
        let content = &record["message"]["content"];
        let words = content.as_str().or_else(|| content[0]["text"].as_str());
        if words.is_some_and(|words| words.starts_with("Stop hook feedback:")) {
            self.sent_back = true;
        }
        let Some((id, text, files)) = &mut self.last else { return };
        let blocks = record["message"]["content"].as_array().into_iter().flatten();
        let mut found = false;
        for block in blocks.filter_map(|block| block["text"].as_str()) {
            let path = block.strip_prefix("[Image: source: ").and_then(|it| it.strip_suffix(']'));
            if let Some(path) = path {
                files.push(file_ref(path));
                found = true;
            }
        }
        if found {
            let what =
                What::Said { text: text.clone(), files: files.clone(), queued: false, held: false };
            out.push(entry(id, at, what));
        }
    }

    fn assistant(&mut self, record: &Value, id: &str, at: u64, out: &mut Vec<Entry>) {
        let blocks = record["message"]["content"].as_array();
        for (number, block) in blocks.into_iter().flatten().enumerate() {
            let id = if number == 0 { id.to_owned() } else { format!("{id}/{number}") };
            match block["type"].as_str() {
                Some("text") => {
                    let text = block["text"].as_str().unwrap_or_default().trim().to_owned();
                    if record["isApiErrorMessage"] == true {
                        out.push(entry(&id, at, What::Note { text, bad: true }));
                    } else if !text.is_empty() && text != "No response requested." {
                        out.push(entry(&id, at, What::Wrote { text, writing: false }));
                    }
                }
                Some("thinking") => {
                    let text = block["thinking"].as_str().unwrap_or_default().trim().to_owned();
                    if !text.is_empty() {
                        out.push(entry(&id, at, What::Thought { text }));
                    }
                }
                Some("tool_use") => self.call(block, at, out),
                _ => {}
            }
        }
    }

    fn call(&mut self, block: &Value, at: u64, out: &mut Vec<Entry>) {
        let id = block["id"].as_str().unwrap_or_default();
        let name = block["name"].as_str().unwrap_or_default();
        let input = &block["input"];
        self.open.insert(id.to_owned(), Call { name: name.to_owned(), input: input.clone(), at });
        match name {
            "TodoWrite" => {
                let todos = input["todos"].as_array().into_iter().flatten().enumerate();
                self.todo = todos
                    .map(|(number, todo)| {
                        let text = todo["content"].as_str().unwrap_or_default().to_owned();
                        let entry = TodoEntry { text, state: todo_state(&todo["status"]) };
                        (number.to_string(), entry)
                    })
                    .collect();
                if self.todo_id.is_empty() {
                    id.clone_into(&mut self.todo_id);
                }
                self.put_todo(at, out);
            }
            "TaskUpdate" => {
                let task = input["taskId"].as_str().unwrap_or_default();
                if input["status"] == "deleted" {
                    self.todo.retain(|(id, _)| id != task);
                } else if let Some((_, entry)) = self.todo.iter_mut().find(|(id, _)| id == task)
                    && !input["status"].is_null()
                {
                    entry.state = todo_state(&input["status"]);
                }
                self.put_todo(at, out);
            }
            "AskUserQuestion" => out.push(entry(id, at, self.question(id, input, None))),
            "ExitPlanMode" => {
                let text = input["plan"].as_str().unwrap_or_default().to_owned();
                out.push(entry(id, at, What::Plan { text }));
            }
            _ if tools::hidden(name) || self.writes_a_plan(input) => {}
            _ => {
                let (title, detail) = tools::title(name, input);
                out.push(entry(id, at, tools::ran(title, detail, RunState::Running)));
            }
        }
    }

    fn result(&mut self, record: &Value, block: &Value, place: u64, at: u64, out: &mut Vec<Entry>) {
        let id = block["tool_use_id"].as_str().unwrap_or_default();
        let call = self.open.remove(id);
        let what = call.as_ref().map(|call| (call.name.clone(), call.input.clone()));
        self.ended.push_front((id.to_owned(), what));
        if let Some((_, what)) = self.ended.get_mut(COMPARED) {
            *what = None;
        }
        self.ended.truncate(ENDED);
        let Some(call) = call else { return };
        let tool = &record["toolUseResult"];
        let failed = block["is_error"] == true;
        let text = tools::result_text(&block["content"]);
        // What Claude Code tells the model about a run that was stopped or not allowed.
        let boilerplate = text.starts_with("The user doesn't want to proceed")
            || text.starts_with("[Request interrupted");
        let stopped = failed && (boilerplate || record["toolDenialKind"].is_string());
        match call.name.as_str() {
            "TaskCreate" if !failed => {
                let task = tool["task"]["id"].as_str().unwrap_or_default().to_owned();
                let subject = call.input["subject"].as_str().unwrap_or_default().to_owned();
                if self.todo.iter().all(|(_, entry)| entry.state == TodoState::Done) {
                    // The last list is finished, so this begins a new one.
                    self.todo.clear();
                    id.clone_into(&mut self.todo_id);
                }
                self.todo.push((task, TodoEntry { text: subject, state: TodoState::Open }));
                self.put_todo(at, out);
            }
            "AskUserQuestion" => {
                let answers = tools::answers(tool);
                let reply = if answers.is_empty() { "Not answered".to_owned() } else { answers };
                out.push(entry(id, at, self.question(id, &call.input, Some(reply))));
            }
            // The plan that was approved, which the call's own line may not have.
            "ExitPlanMode" => {
                if let Some(text) = tool["plan"].as_str().filter(|text| !text.is_empty()) {
                    out.push(entry(id, at, What::Plan { text: text.to_owned() }));
                }
            }
            "TodoWrite" | "TaskUpdate" => {}
            name if tools::hidden(name) || self.writes_a_plan(&call.input) => {}
            name => {
                if !failed && let Some(edited) = tools::edited(name, tool) {
                    return out.push(entry(id, at, edited));
                }
                // What such a result says is meant for Claude Code. The end comes later.
                if !failed
                    && (tool["status"] == "async_launched" || tool["backgroundTaskId"].is_string())
                {
                    let (title, detail) = tools::title(name, &call.input);
                    let detail = match detail.as_str() {
                        "" => "Runs in the background".to_owned(),
                        command => format!("Runs in the background: {command}"),
                    };
                    out.push(entry(id, at, tools::ran(title, detail, RunState::Running)));
                    self.background.insert(id.to_owned(), call);
                    return;
                }
                let state = match (stopped, failed) {
                    (true, _) => RunState::Stopped,
                    (false, true) => RunState::Failed,
                    (false, false) => RunState::Good,
                };
                let (title, detail) = tools::title(name, &call.input);
                let (output, more) = match (stopped, boilerplate) {
                    (true, true) => (String::new(), false),
                    _ => end_of(text.strip_prefix("Error: ").unwrap_or(&text), OUTPUT),
                };
                let exit = text.strip_prefix("Exit code ").and_then(|rest| {
                    rest.split_once('\n').map_or(rest, |(code, _)| code).trim().parse().ok()
                });
                let what = What::Ran {
                    title,
                    detail,
                    state,
                    output,
                    more,
                    exit,
                    took: Some(at.saturating_sub(call.at)),
                    folder: None,
                    icon: String::new(),
                };
                out.push(Entry { output_at: more.then_some(place), ..entry(id, at, what) });
            }
        }
    }

    /// What goes on in the background, and what phones have sent, outlast their conversation.
    pub fn carry(&mut self, before: Reading) {
        self.background = before.background;
        self.typed = before.typed;
        self.ours = before.ours;
        self.rows = before.rows;
        self.began = before.began;
    }

    /// Claude Code is gone, and its background work with it.
    pub fn stop_background(&mut self, at: u64) -> Vec<Entry> {
        let stopped = std::mem::take(&mut self.background).into_iter();
        stopped
            .map(|(id, call)| {
                let (title, detail) = tools::title(&call.name, &call.input);
                entry(&id, at, tools::ran(title, detail, RunState::Stopped))
            })
            .collect()
    }

    /// Claude Code's word that work in the background ended: its row says so.
    fn background_ended(&mut self, text: &str, at: u64, out: &mut Vec<Entry>) {
        let state = match between(text, "<status>", "</status>") {
            Some("completed") => RunState::Good,
            Some("failed") => RunState::Failed,
            Some("killed" | "stopped") => RunState::Stopped,
            _ => return,
        };
        let Some(id) = between(text, "<tool-use-id>", "</tool-use-id>") else { return };
        let Some(call) = self.background.remove(id) else { return };
        let (title, detail) = tools::title(&call.name, &call.input);
        let mut what = tools::ran(title, detail, state);
        if let What::Ran { exit, took, .. } = &mut what {
            let summary = between(text, "<summary>", "</summary>").unwrap_or_default();
            let code =
                summary.rsplit_once("(exit code ").and_then(|(_, rest)| rest.split_once(')'));
            *exit = code.and_then(|(code, _)| code.parse().ok());
            *took = Some(at.saturating_sub(call.at));
        }
        out.push(entry(id, at, what));
    }

    fn writes_a_plan(&self, input: &Value) -> bool {
        let file = input["file_path"].as_str().map(Path::new);
        !self.plans.as_os_str().is_empty() && file.is_some_and(|file| file.starts_with(&self.plans))
    }

    fn question(&self, call: &str, input: &Value, reply: Option<String>) -> What {
        let first = input["questions"][0]["question"].as_str().unwrap_or_default();
        What::Asked {
            ask: self.asks.get(call).cloned().unwrap_or_default(),
            title: short(first, 120),
            detail: String::new(),
            reply,
        }
    }

    fn put_todo(&self, at: u64, out: &mut Vec<Entry>) {
        if self.todo.is_empty() {
            return;
        }
        let entries = self.todo.iter().map(|(_, entry)| entry.clone()).collect();
        out.push(entry(&format!("todo:{}", self.todo_id), at, What::Todo { entries }));
    }

    /// Messages that the person sent while Claude worked.
    fn queue(&mut self, record: &Value, at: u64, out: &mut Vec<Entry>) {
        let text = record["content"].as_str().unwrap_or_default().trim();
        // Claude Code queues what it tells itself too.
        let own = text.starts_with("<task-notification>")
            || ITS_OWN.iter().any(|own| text.starts_with(own));
        match record["operation"].as_str() {
            Some("enqueue") if !text.is_empty() && !own && at >= self.began => {
                let pictured = text.contains("[Image #");
                let text = as_written(text);
                let time = record["timestamp"].as_str().unwrap_or_default();
                let typed = self.phone(&text, at);
                let again = typed.as_ref().and_then(|typed| typed.id.clone());
                let id = self.row(format!("queued:{time}"), again);
                if typed.is_some() {
                    self.ours.insert(id.clone());
                }
                let phone = typed.map(|typed| (typed.words, typed.files));
                out.push(Entry { phone, ..said(&id, at, text.clone(), true) });
                if pictured {
                    self.pictured.insert(id.clone());
                }
                self.queued.push((id, text));
            }
            Some(operation @ ("dequeue" | "remove")) => {
                let Some(which) = self.leaves(text) else { return };
                let (id, text) = self.queued.remove(which);
                if operation == "dequeue" {
                    self.dequeued.push((id.clone(), text.clone()));
                }
                out.push(said(&id, at, text, false));
            }
            Some("popAll") => {
                let Some(which) = self.leaves(text) else { return };
                self.popped.push(self.queued.remove(which).0);
            }
            _ => {}
        }
    }

    /// Which message leaves the queue. A record without words means the oldest. One that names
    /// what isn't here is about something that Claude Code told itself.
    fn leaves(&self, named: &str) -> Option<usize> {
        if named.is_empty() {
            return (!self.queued.is_empty()).then_some(0);
        }
        let named = as_written(named);
        self.queued.iter().position(|(_, waiting)| *waiting == named)
    }

    fn delivered(&mut self, text: &str, at: u64, out: &mut Vec<Entry>) {
        if text.starts_with("<task-notification>") {
            return self.background_ended(text, at, out);
        }
        let which = self.queued.iter().position(|(_, waiting)| waiting == text);
        if let Some(which) = which {
            let (id, text) = self.queued.remove(which);
            out.push(said(&id, at, text, false));
        }
    }
}

fn entry(id: &str, at: u64, what: What) -> Entry {
    Entry { id: id.to_owned(), at, what, output_at: None, phone: None }
}

fn said(id: &str, at: u64, text: String, queued: bool) -> Entry {
    entry(id, at, What::Said { text, files: Vec::new(), queued, held: false })
}

fn todo_state(status: &Value) -> TodoState {
    match status.as_str() {
        Some("in_progress") => TodoState::Doing,
        Some("completed") => TodoState::Done,
        _ => TodoState::Open,
    }
}

fn between<'a>(text: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let after = &text[text.find(open)? + open.len()..];
    Some(&after[..after.find(close)?])
}

/// A message without what Claude Code put into it: the tags around a long paste and the marks
/// of attached pictures.
fn as_written(text: &str) -> String {
    let lines = text.lines().filter(|line| {
        !line.starts_with("<pasted_content ") && !line.starts_with("</pasted_content")
    });
    let mut text = lines.collect::<Vec<_>>().join("\n");
    let mut from = 0;
    while let Some(start) = text[from..].find("[Image #").map(|found| from + found) {
        let number = &text[start + "[Image #".len()..];
        let digits = number.bytes().take_while(u8::is_ascii_digit).count();
        if digits > 0 && number[digits..].starts_with(']') {
            let mut end = start + "[Image #".len() + digits + 1;
            end += usize::from(text[end..].starts_with(' '));
            text.replace_range(start..end, "");
            from = start;
        } else {
            from = start + 1;
        }
    }
    text.trim().to_owned()
}

/// The most of what a command printed that a phone gets.
const PRINTED: usize = 8000;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The records of Claude Code 2.1.358 for commands of its own.
    #[test]
    fn what_a_command_printed_is_in_the_conversation() {
        let at = "2026-12-29T18:45:00.000Z";
        let printed = |uuid: &str, content: &str| {
            json!({ "type": "system", "subtype": "local_command", "content": content,
                    "uuid": uuid, "timestamp": at })
            .to_string()
        };
        let out = "<local-command-stdout>";
        let end = "</local-command-stdout>";
        let records = [
            printed("a", "<command-name>/context</command-name>"),
            printed("b", &format!("{out} \u{1b}[1mContext usage\u{1b}[22m\n21.8k tokens{end}")),
            printed("c", &format!("{out}Settings dialog dismissed{end}")),
            printed("d", &format!("{out}Usage: /btw &lt;your question&gt;{end}")),
            json!({ "type": "system", "subtype": "informational", "level": "notice",
                    "content": "Usage limit reached · set to continue automatically at 9:30pm",
                    "uuid": "e", "timestamp": at })
            .to_string(),
        ];
        let mut reading = Reading::default();
        let entries: Vec<Entry> =
            records.iter().flat_map(|record| reading.line(0, record)).collect();
        assert_eq!(entries.len(), 3);
        assert!(matches!(&entries[2].what, What::Note { text, .. }
            if text.ends_with("at 9:30pm")));
        assert!(matches!(&entries[0].what, What::Ran { title, output, .. }
            if title == "/context" && output == "Context usage\n21.8k tokens"));
        assert!(matches!(&entries[1].what, What::Note { text, .. }
            if text == "Usage: /btw <your question>"));
    }

    /// The records of Claude Code 2.1.358 for a message that waited for the end of the answer.
    #[test]
    fn a_shell_line_of_the_person_has_what_it_printed_under_it() {
        let at = "2026-12-29T19:52:00.000Z";
        let record = |uuid: &str, content: &str| {
            json!({ "type": "user", "uuid": uuid, "timestamp": at,
                    "message": { "role": "user", "content": content } })
            .to_string()
        };
        let mut reading = Reading::default();
        let entries: Vec<Entry> = [
            record("a", "<bash-input>echo <a>; false</bash-input>"),
            record("b", "<bash-stdout>\u{1b}[31mred\u{1b}[0m &lt;a&gt;</bash-stdout><bash-stderr>no</bash-stderr>"),
        ]
        .iter()
        .flat_map(|line| reading.line(0, line))
        .collect();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].id, entries[1].id, "one row");
        assert!(matches!(&entries[1].what, What::Ran { title, output, .. }
            if title == "! echo <a>; false" && output == "red <a>\nno"));
    }

    /// The records of Claude Code 2.1.358 for a subagent that runs in the background.
    #[test]
    fn background_work_runs_until_its_end_is_told() {
        let records = [
            json!({ "type": "assistant", "uuid": "a", "message": { "content": [{ "type": "tool_use",
                "id": "t1", "name": "Agent", "input": { "description": "Count lines" } }] } }),
            json!({ "type": "user", "uuid": "b",
                "toolUseResult": { "status": "async_launched", "isAsync": true },
                "message": { "content": [{ "type": "tool_result", "tool_use_id": "t1",
                    "content": "Async agent launched successfully. (internal)" }] } }),
            json!({ "type": "user", "uuid": "c", "message": { "content":
                "<task-notification>\n<tool-use-id>t1</tool-use-id>\n<status>completed</status>" } }),
        ];
        let mut reading = Reading::default();
        let entries: Vec<Entry> =
            records.iter().flat_map(|record| reading.line(0, &record.to_string())).collect();
        let states: Vec<_> = entries
            .iter()
            .map(|entry| match &entry.what {
                What::Ran { state, output, .. } => (entry.id.as_str(), *state, output.as_str()),
                other => panic!("{other:?}"),
            })
            .collect();
        use RunState::{Good, Running, Stopped};
        assert_eq!(states, [("t1", Running, ""), ("t1", Running, ""), ("t1", Good, "")]);
        // Claude Code that goes takes with it what has not ended.
        reading.line(0, &records[0].to_string());
        reading.line(0, &records[1].to_string());
        let left = reading.stop_background(0);
        assert!(matches!(&left[..], [Entry { what: What::Ran { state: Stopped, .. }, .. }]));
    }

    #[test]
    fn a_stop_hook_that_sends_claude_on_leaves_the_turn_open() {
        let mut reading = Reading::default();
        let mut open = |record: Value| {
            reading.line(0, &record.to_string());
            (reading.turn, reading.round)
        };
        let asked = json!({"type": "user", "message": {"content": "Do it"}});
        let feedback = json!({"type": "user", "isMeta": true, "message":
            {"content": "Stop hook feedback:\nnot yet"}});
        let summary = |refused: bool| {
            json!({"type": "system", "subtype": "stop_hook_summary",
                "preventedContinuation": refused, "hookErrors": []})
        };
        // As `/goal` writes it, round after round.
        assert_eq!(open(asked.clone()), (true, None));
        assert_eq!(open(feedback.clone()), (true, None));
        assert_eq!(open(summary(false)), (true, Some(Round::SentOn)));
        let answer = json!({"type": "assistant", "message": {"content": []}});
        assert_eq!(open(answer), (true, None));
        assert_eq!(open(summary(false)), (false, Some(Round::Over)));
        // Another hook says to stop, which wins.
        assert_eq!(open(asked.clone()), (true, None));
        assert_eq!(open(feedback), (true, None));
        assert_eq!(open(summary(true)), (false, Some(Round::Over)));
        // A hook that only fails sends Claude nowhere.
        assert_eq!(open(asked), (true, None));
        let failed = json!({"type": "system", "subtype": "stop_hook_summary",
            "hookErrors": ["Failed with non-blocking status code"]});
        assert_eq!(open(failed), (false, Some(Round::Over)));
    }

    #[test]
    fn a_turn_is_open_until_something_says_that_it_is_over() {
        let user = |text: &str| json!({"type": "user", "message": {"content": text}});
        let mut reading = Reading::default();
        let mut open = |record: Value| {
            reading.line(0, &record.to_string());
            reading.turn
        };
        assert!(!open(user("<command-name>/model</command-name>")));
        assert!(open(user("Do it")));
        assert!(!open(user("[Request interrupted by user]")));
        // A command of the person's own, once Claude reads it.
        assert!(!open(user("<command-name>/hello</command-name>")));
        assert!(open(json!({"type": "api-request"})));
        assert!(open(json!({"type": "assistant", "message": {"content": []}})));
        assert!(!open(json!({"type": "system", "subtype": "stop_hook_summary"})));
        assert!(!open(json!({"type": "system", "subtype": "turn_duration"})));
        assert!(open(user("<task-notification>done</task-notification>")));
        assert!(!open(json!({"type": "assistant", "isApiErrorMessage": true,
                             "message": {"content": []}})));
        assert!(open(user("<agent-message from=\"a\">Done</agent-message>")));
        // Nobody asked for that one, and somebody for the next.
        assert!(reading.news);
        reading.line(0, &user("Go on").to_string());
        assert!(reading.turn && !reading.news);
    }

    #[test]
    fn a_queued_message_is_one_item() {
        let at = "2026-12-29T13:53:54.417Z";
        let text = "Also say the word banana";
        let records = [
            json!({"type": "queue-operation", "operation": "enqueue", "content": text, "timestamp": at}),
            json!({"type": "queue-operation", "operation": "dequeue", "timestamp": at}),
            json!({"type": "user", "uuid": "u1", "promptSource": "queued", "message": {"content": text}}),
        ];
        let mut reading = Reading::default();
        let entries: Vec<Entry> =
            records.iter().flat_map(|record| reading.line(0, &record.to_string())).collect();
        assert_eq!(entries.len(), 3);
        assert!(entries.iter().all(|entry| entry.id == entries[0].id), "one id for all of them");
        assert!(matches!(&entries[2].what, What::Said { queued: false, .. }));
        let two = ["six", "seven"];
        let mut records = Vec::new();
        for (text, at) in two.iter().zip([at, "2026-12-29T13:53:55.000Z"]) {
            records.push(json!({"type": "queue-operation", "operation": "enqueue",
                                "content": text, "timestamp": at}));
        }
        let left = json!({"type": "queue-operation", "operation": "dequeue"});
        records.extend([left.clone(), left]);
        for text in two {
            records.push(json!({"type": "user", "uuid": text, "message": {"content": text}}));
        }
        let mut reading = Reading::default();
        let mut ids: Vec<String> = records
            .iter()
            .flat_map(|record| reading.line(0, &record.to_string()))
            .map(|entry| entry.id)
            .collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), 2, "{ids:?}");
    }

    /// Claude Code queues what it tells itself too, and a person may say the same twice.
    #[test]
    fn what_leaves_the_queue_is_what_was_named() {
        let mut reading = Reading::default();
        let mut queue = |operation: &str, text: &str, second: u8| {
            let at = format!("2026-12-30T07:00:0{second}.000Z");
            let record = json!({"type": "queue-operation", "operation": operation,
                                "content": text, "timestamp": at});
            let entries = reading.line(0, &record.to_string());
            (entries.into_iter().map(|entry| entry.id).collect::<Vec<_>>(), reading.waiting().len())
        };
        let (first, second) =
            ("queued:2026-12-30T07:00:01.000Z", "queued:2026-12-30T07:00:02.000Z");
        assert_eq!(queue("enqueue", "go on", 1), (vec![first.to_owned()], 1));
        assert_eq!(queue("enqueue", "go on", 2), (vec![second.to_owned()], 2));
        for own in ["<agent-message from=\"a\">go on</agent-message>", "<task-notification>x"] {
            assert_eq!(queue("enqueue", own, 3), (vec![], 2));
            assert_eq!(queue("remove", own, 4), (vec![], 2));
        }
        assert_eq!(queue("dequeue", "", 5), (vec![first.to_owned()], 1));
        let user = json!({"type": "user", "uuid": "u", "message": {"content": "go on"}});
        assert_eq!(reading.line(0, &user.to_string())[0].id, first);
        assert_eq!(reading.waiting().len(), 1);
    }

    /// A message of a phone's is known when it is written down, and one with the same words
    /// later, or from before, is another.
    #[test]
    fn what_a_phone_typed_is_known_once() {
        let at = "2026-12-29T23:42:42.000Z";
        let time = millis(at).unwrap();
        let user = |uuid: &str, text: &str| {
            json!({"type": "user", "uuid": uuid, "timestamp": at, "message": {"content": text}})
                .to_string()
        };
        let operation = |operation: &str, text: &str| {
            json!({"type": "queue-operation", "operation": operation, "content": text,
                   "timestamp": at})
            .to_string()
        };
        let typed = |id: Option<&str>, words: &str, files: &[&str], at| Typed {
            serial: 0,
            id: id.map(str::to_owned),
            words: words.to_owned(),
            files: files.iter().map(|file| (*file).to_owned()).collect(),
            at,
            taken: false,
        };
        let mut reading = Reading::default();
        // One that was written before it was typed is not it.
        reading.typed.push(typed(Some("queued:held"), "go on", &[], time + 60_000));
        assert_eq!(reading.line(0, &user("old", "go on"))[0].id, "old");
        reading.typed[0].at = time;
        assert_eq!(reading.line(0, &user("new", "go on"))[0].id, "queued:held");
        assert!(reading.is_ours("queued:held") && reading.typed.is_empty());
        assert_eq!(reading.line(0, &user("later", "go on"))[0].id, "later");
        // Also when the transcript is read again, by the next main process too.
        let mut again = Reading { rows: reading.rows.clone(), ..Reading::default() };
        assert_eq!(again.line(0, &user("new", "go on"))[0].id, "queued:held");

        // Its files go with it into the queue, also where one stands in the words as its path.
        reading.typed.push(typed(None, "review", &["/tmp/a/notes.txt"], time));
        let waits = reading.line(0, &operation("enqueue", "/tmp/a/notes.txt review")).remove(0);
        let phone = ("review".to_owned(), vec!["/tmp/a/notes.txt".to_owned()]);
        assert_eq!(waits.phone, Some(phone));
        // What goes back to the box leaves the queue without a word of where it went.
        assert!(reading.line(0, &operation("popAll", "/tmp/a/notes.txt review")).is_empty());
        assert_eq!(std::mem::take(&mut reading.popped), [waits.id]);
        assert!(reading.waiting().is_empty());

        // Words that start like a tag are the person's, unless Claude Code writes them itself.
        assert_eq!(reading.line(0, &operation("enqueue", "<div> is broken")).len(), 1);
        assert!(reading.line(0, &operation("enqueue", "<task-notification>x")).is_empty());

        // A picture with no words is known too, and its row says that it carries one.
        let mut reading = Reading::default();
        reading.typed.push(typed(None, "", &["/tmp/a/red.png"], time));
        let waits = reading.line(0, &operation("enqueue", "[Image #1]")).remove(0);
        assert_eq!(waits.phone, Some((String::new(), vec!["/tmp/a/red.png".to_owned()])));
        assert_eq!(reading.waiting_rows().collect::<Vec<_>>(), [&waits.id]);
        assert!(reading.is_pictured(&waits.id));

        // What is taken from the queue is the oldest, never a later picture that had no words.
        let mut reading = Reading::default();
        for words in ["words first", "[Image #2]"] {
            reading.line(0, &operation("enqueue", words));
        }
        reading.line(0, r#"{"type":"queue-operation","operation":"dequeue"}"#);
        assert_eq!(reading.waiting(), [""]);

        // A command is the row of the message that it was, held or waiting.
        let command =
            "<command-message>hello</command-message>\n<command-name>/hello</command-name>";
        reading.typed.push(typed(Some("queued:command"), "/hello", &[], time));
        assert_eq!(reading.line(0, &user("run", command))[0].id, "queued:command");
        reading.line(0, &operation("enqueue", "/hello"));
        let taken = reading.line(0, &operation("dequeue", ""));
        assert_eq!(reading.line(0, &user("run2", command))[0].id, taken[0].id);

        // What waited for a Claude Code that is gone doesn't wait for the next one, also when the
        // transcript is read again.
        let mut reading = Reading::default();
        let old = reading.line(0, &operation("enqueue", "old")).remove(0);
        let forgotten = reading.forget_waiting(time + 1);
        assert_eq!(forgotten.iter().map(|(id, _)| id).collect::<Vec<_>>(), [&old.id]);
        assert!(reading.line(0, &operation("enqueue", "old")).is_empty());
        assert!(reading.waiting().is_empty());
    }
}
