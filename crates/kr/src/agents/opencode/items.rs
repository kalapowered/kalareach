// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! OpenCode's messages and tools as items of a conversation.

use crate::link::file_ref;
use kr_wire::{FileRef, RunState, What};
use serde_json::Value;
use std::path::Path;

/// The most of a diff that goes with an item or an ask.
const DIFF: usize = 16 * 1024;
/// The end of an output that goes with an item.
const LINES: usize = 40;
const BYTES: usize = 8 * 1024;

/// One thing to put into the conversation.
pub struct Shown {
    pub id: String,
    pub what: What,
    /// All of an output that the item only has the end of.
    pub whole: Option<String>,
}

impl Shown {
    fn new(id: &str, what: What) -> Shown {
        Shown { id: id.to_owned(), what, whole: None }
    }
}

/// A tool call, as far as it is.
pub struct Tool<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub input: &'a Value,
    /// "running", "completed" or "error".
    pub status: &'a str,
    pub content: &'a Value,
    pub metadata: &'a Value,
    pub error: &'a Value,
}

/// A path as a phone can open it.
fn file(path: &str, folder: &str) -> FileRef {
    file_ref(&Path::new(folder).join(path).to_string_lossy())
}

fn name_of(path: &str) -> &str {
    path.rsplit(['/', '\\']).find(|part| !part.is_empty()).unwrap_or(path)
}

/// The first line, at most this long.
pub fn line(text: &str, most: usize) -> String {
    let first = text.lines().next().unwrap_or_default();
    match first.char_indices().nth(most) {
        Some((end, _)) => format!("{}…", &first[..end]),
        None => first.to_owned(),
    }
}

/// The last lines of an output, and whether something is left out.
fn end_of(output: &str) -> (String, bool) {
    let output = output.trim_end();
    let mut start = output.len().saturating_sub(BYTES);
    while !output.is_char_boundary(start) {
        start += 1;
    }
    if let Some((at, _)) = output[start..].rmatch_indices('\n').nth(LINES - 1) {
        start += at + 1;
    }
    (output[start..].to_owned(), start > 0)
}

/// The words of a tool's result.
pub fn words(content: &Value) -> String {
    let blocks = content.as_array().into_iter().flatten();
    blocks.filter_map(|block| block["text"].as_str()).collect::<Vec<_>>().join("\n")
}

/// What a running tool does, as one line about the whole session.
pub fn doing(name: &str, input: &Value) -> String {
    let field = |key: &str| input[key].as_str().unwrap_or_default();
    match name {
        "shell" => format!("Running {}", line(field("command"), 80)),
        "read" => format!("Reading {}", name_of(field("path"))),
        "write" | "edit" | "patch" | "apply_patch" => "Editing files".into(),
        "glob" | "grep" => "Searching the files".into(),
        "webfetch" | "websearch" => "Searching the web".into(),
        "question" => "Asking you".into(),
        "subagent" | "task" => "Working with a helper".into(),
        _ => "Working".into(),
    }
}

/// What a tool does, as one line, and a second line about it.
fn title(tool: &Tool) -> (String, String) {
    let field = |key: &str| tool.input[key].as_str().unwrap_or_default();
    let path = || match field("path") {
        "" => field("filePath"),
        path => path,
    };
    let with = |verb: &str, what: &str| (format!("{verb} {}", line(what, 100)), String::new());
    match tool.name {
        // What the agent says a command is for reads better than the command, which is then the
        // second line, as for Claude Code.
        "shell" => match line(field("description"), 120) {
            said if !said.is_empty() => (said, field("command").chars().take(2000).collect()),
            _ => (line(field("command"), 120), String::new()),
        },
        "read" => (format!("Read {}", name_of(path())), path().to_owned()),
        "write" => (format!("Write {}", name_of(path())), path().to_owned()),
        "edit" => (format!("Edit {}", name_of(path())), path().to_owned()),
        "patch" | "apply_patch" => ("Edit files".into(), String::new()),
        "glob" => with("Look for", field("pattern")),
        "grep" => with("Search for", field("pattern")),
        "webfetch" => with("Open", field("url")),
        "websearch" => with("Search the web for", field("query")),
        "subagent" | "task" => with("Helper:", field("description")),
        "skill" => with("Use the skill", field("name")),
        // Its own little programs, which call the tools of connected servers and the browser.
        "execute" => {
            let calls = tool.metadata["toolCalls"].as_array().into_iter().flatten();
            let mut used: Vec<&str> = calls.filter_map(|call| call["tool"].as_str()).collect();
            used.dedup();
            match used.as_slice() {
                [] | ["search"] => ("Look for tools".into(), String::new()),
                used => (format!("Use {}", line(&used.join(", "), 100)), String::new()),
            }
        }
        name => (name.to_owned(), String::new()),
    }
}

/// The items for a tool call. A question has none: it is shown as the question that it asks.
pub fn tool(tool: &Tool, folder: &str, took: Option<u64>) -> Vec<Shown> {
    if tool.name == "question" {
        return Vec::new();
    }
    if tool.status == "completed" {
        let edited = edited(tool, folder);
        if !edited.is_empty() {
            return edited;
        }
    }
    let (title, detail) = title(tool);
    let exit = tool.metadata["exit"].as_i64().and_then(|exit| i32::try_from(exit).ok());
    // Since OpenCode 2.7, a command that was stopped says so only in its words.
    let stopped = [words(tool.content), tool.error["message"].as_str().unwrap_or_default().into()]
        .iter()
        .any(|said| said.contains("Command interrupted by the user"));
    let state = match tool.status {
        _ if stopped => RunState::Stopped,
        "completed" if exit.is_some_and(|exit| exit != 0) => RunState::Failed,
        "completed" => RunState::Good,
        "error" if tool.error["type"] == "aborted" => RunState::Stopped,
        "error" => RunState::Failed,
        _ => RunState::Running,
    };
    let mut said = match tool.status {
        "error" => tool.error["message"].as_str().unwrap_or_default().to_owned(),
        _ => words(tool.content),
    };
    // OpenCode tells the model how a command ended. The item says it in its own way.
    if let Some(at) = said.rfind("Command exited with code ") {
        said.truncate(at);
    }
    if said.trim() == "(no output)" {
        said.clear();
    }
    // What a tool only read or found is the model's business, not news.
    let quiet = matches!(tool.name, "read" | "glob" | "grep" | "webfetch" | "websearch" | "skill");
    if quiet && tool.status != "error" {
        said.clear();
    }
    let (output, more) = end_of(&said);
    let what = What::Ran { title, detail, state, output, more, exit, took, folder: None };
    vec![Shown { id: tool.id.to_owned(), whole: more.then_some(said), what }]
}

/// The files that a finished tool changed.
fn edited(tool: &Tool, folder: &str) -> Vec<Shown> {
    let changed = |path: &str, created, added, removed, diff: &str| {
        let diff = cut(diff, DIFF);
        What::Edited { file: file(path, folder), created, added, removed, diff }
    };
    if tool.name == "write" {
        let path = tool.input["path"].as_str().or_else(|| tool.input["filePath"].as_str());
        let (Some(path), Some(content)) = (path, tool.input["content"].as_str()) else {
            return Vec::new();
        };
        let created = words(tool.content).starts_with("Created");
        let added = u32::try_from(content.lines().count()).unwrap_or(u32::MAX);
        let diff = added_lines(content);
        return vec![Shown::new(tool.id, changed(path, created, added, 0, &diff))];
    }
    let files = tool.metadata["files"].as_array().into_iter().flatten();
    files
        .enumerate()
        .filter_map(|(number, one)| {
            let path = one["file"].as_str()?;
            let count = |key: &str| u32::try_from(one[key].as_u64().unwrap_or(0)).unwrap_or(0);
            let patch = one["patch"].as_str().unwrap_or_default();
            // From the first change on: the lines before it only name the file again.
            let patch = patch.find("\n@@").map_or(patch, |at| &patch[at + 1..]);
            let id = match number {
                0 => tool.id.to_owned(),
                number => format!("{}:{number}", tool.id),
            };
            let created = one["status"] == "added";
            Some(Shown::new(
                &id,
                changed(path, created, count("additions"), count("deletions"), patch),
            ))
        })
        .collect()
}

fn added_lines(content: &str) -> String {
    let mut diff = format!("@@ -0,0 +1,{} @@\n", content.lines().count());
    for one in content.lines() {
        if diff.len() > DIFF {
            break;
        }
        diff.push('+');
        diff.push_str(one);
        diff.push('\n');
    }
    diff
}

fn cut(text: &str, most: usize) -> String {
    let mut end = text.len().min(most);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

/// The files of a message of the person's.
pub fn files(message: &Value) -> Vec<FileRef> {
    let files = message["files"].as_array().into_iter().flatten();
    files
        .filter_map(|one| {
            let uri = one["source"]["uri"].as_str().or_else(|| one["uri"].as_str());
            let path = uri.and_then(|uri| reqwest::Url::parse(uri).ok()?.to_file_path().ok());
            match path {
                Some(path) => Some(file_ref(&path.to_string_lossy())),
                None => {
                    let name = one["name"].as_str()?.to_owned();
                    let mime = one["mime"].as_str().unwrap_or_default().to_owned();
                    Some(FileRef { path: String::new(), name, size: 0, mime })
                }
            }
        })
        .collect()
}

/// The items of one message from the server's history, in their order.
pub fn message(message: &Value, folder: &str) -> Vec<Shown> {
    let Some(id) = message["id"].as_str() else { return Vec::new() };
    let text = message["text"].as_str().unwrap_or_default();
    match message["type"].as_str().unwrap_or_default() {
        "user" => {
            let what = What::Said {
                text: text.to_owned(),
                files: files(message),
                queued: false,
                held: false,
            };
            vec![Shown::new(id, what)]
        }
        "shell" => {
            let command = message["command"].as_str().unwrap_or_default();
            let said = message["output"]["output"].as_str().unwrap_or_default();
            let (output, more) = end_of(said);
            let exit = message["exit"].as_i64().and_then(|exit| i32::try_from(exit).ok());
            let state = match message["status"].as_str() {
                Some("running") => RunState::Running,
                Some("exited") if exit.unwrap_or(0) == 0 => RunState::Good,
                Some("killed") => RunState::Stopped,
                _ => RunState::Failed,
            };
            let title = line(command, 120);
            let detail = String::new();
            let what =
                What::Ran { title, detail, state, output, more, exit, took: None, folder: None };
            vec![Shown { id: id.to_owned(), whole: more.then(|| said.to_owned()), what }]
        }
        "assistant" => assistant(id, message, folder),
        "compaction" if message["status"] == "completed" => vec![summarised(id)],
        _ => Vec::new(),
    }
}

pub fn summarised(id: &str) -> Shown {
    let text = "OpenCode summarised the conversation.".to_owned();
    Shown::new(id, What::Note { text, bad: false })
}

/// The id of the nth piece of text or of thinking of a message, as the live events count them.
pub fn part(message: &str, kind: char, number: u64) -> String {
    format!("{message}:{kind}{number}")
}

/// The id of a tool call's row. A model's server may give the same call id again in a later
/// message, and a row with the id of an older one would take its place.
pub fn call_row(message: &str, call: &str) -> String {
    format!("{message}:{call}")
}

/// The id that such a row has in this conversation. Up to 0.1.1283 it was the call's own id, and
/// such a row stays what it is through an update. This can go once nobody updates from there.
pub fn standing(row: String, has: impl Fn(&str) -> bool) -> String {
    match row.split_once(':') {
        Some((_, call)) if !has(&row) && has(call) => call.to_owned(),
        _ => row,
    }
}

fn assistant(id: &str, message: &Value, folder: &str) -> Vec<Shown> {
    let (mut texts, mut thoughts) = (0, 0);
    let mut all = Vec::new();
    for content in message["content"].as_array().into_iter().flatten() {
        let text = content["text"].as_str().unwrap_or_default();
        match content["type"].as_str().unwrap_or_default() {
            "text" => {
                if !text.trim().is_empty() {
                    let what = What::Wrote { text: text.to_owned(), writing: false };
                    all.push(Shown::new(&part(id, 't', texts), what));
                }
                texts += 1;
            }
            "reasoning" => {
                if !text.trim().is_empty() {
                    let what = What::Thought { text: text.to_owned() };
                    all.push(Shown::new(&part(id, 'r', thoughts), what));
                }
                thoughts += 1;
            }
            "tool" => {
                let state = &content["state"];
                let row = call_row(id, content["id"].as_str().unwrap_or_default());
                let call = Tool {
                    id: &row,
                    name: content["name"].as_str().unwrap_or_default(),
                    input: &state["input"],
                    status: state["status"].as_str().unwrap_or_default(),
                    content: &state["content"],
                    metadata: &state["metadata"],
                    error: &state["error"],
                };
                let took = content["time"]["completed"]
                    .as_u64()
                    .zip(content["time"]["ran"].as_u64())
                    .map(|(done, ran)| done.saturating_sub(ran));
                all.extend(tool(&call, folder, took));
            }
            _ => {}
        }
    }
    if let Some(error) = message["error"]["message"].as_str()
        && message["error"]["type"] != "aborted"
    {
        let what = What::Note { text: error.to_owned(), bad: true };
        all.push(Shown::new(&format!("{id}:error"), what));
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The shapes that OpenCode 2.0.11 gave for a command, an edit and a reply.
    #[test]
    fn reads_a_message_of_the_agents() {
        let patch =
            "Index: hello.txt\n===\n--- hello.txt\n+++ hello.txt\n@@ -1,1 +1,1 @@\n-hello\n+hi\n";
        let message = json!({ "id": "msg_1", "type": "assistant", "content": [
            { "type": "reasoning", "text": "Think." },
            { "type": "tool", "id": "call_1", "name": "shell", "time": { "ran": 10, "completed": 40 },
              "state": { "status": "completed", "input": { "command": "false" },
                "content": [{ "type": "text", "text": "oh no\n" }, { "type": "text", "text": "Command exited with code 1." }],
                "metadata": { "exit": 1 } } },
            { "type": "tool", "id": "call_2", "name": "edit",
              "state": { "status": "completed", "input": { "path": "hello.txt" },
                "metadata": { "files": [{ "file": "hello.txt", "patch": patch, "status": "modified", "additions": 1, "deletions": 1 }] } } },
            { "type": "text", "text": "Done." },
        ] });
        let shown = super::message(&message, "/work");
        let ids: Vec<&str> = shown.iter().map(|shown| shown.id.as_str()).collect();
        assert_eq!(ids, ["msg_1:r0", "msg_1:call_1", "msg_1:call_2", "msg_1:t0"]);
        // One that an older `kr` put there under the call's id is still that row, and a file of it
        // too.
        let there = |id: &str| ["call_1", "call_1:1", "msg_1:t0"].contains(&id);
        let standing = |id: &str| super::standing(id.to_owned(), there);
        let ids = ["msg_1:call_1", "msg_1:call_1:1", "msg_1:call_2", "msg_1:t0"].map(standing);
        assert_eq!(ids, ["call_1", "call_1:1", "msg_1:call_2", "msg_1:t0"]);
        let What::Ran { title, state, output, exit, took, .. } = &shown[1].what else {
            panic!("{:?}", shown[1].what)
        };
        assert_eq!((title.as_str(), *state, output.as_str()), ("false", RunState::Failed, "oh no"));
        assert_eq!((*exit, *took), (Some(1), Some(30)));
        let What::Edited { file, added, removed, diff, .. } = &shown[2].what else {
            panic!("{:?}", shown[2].what)
        };
        assert_eq!((*added, *removed), (1, 1));
        assert_eq!(Path::new(&file.path), Path::new("/work").join("hello.txt"));
        assert_eq!(diff, "@@ -1,1 +1,1 @@\n-hello\n+hi\n");
    }

    #[test]
    fn keeps_the_end_of_a_long_output() {
        let output: String = (1..=100).map(|line| format!("{line}\n")).collect();
        let (kept, more) = end_of(&output);
        assert!(more);
        assert_eq!(kept.lines().count(), LINES);
        assert!(kept.ends_with("100"));
        assert_eq!(end_of("a\nb\n"), ("a\nb".into(), false));
    }
}
