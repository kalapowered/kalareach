// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a person does from a phone: says something, or taps a button.

use super::link::{Down, Thread};
use super::shared::Shared;
use super::{items, palette, sandbox};
use crate::agents::{no, with_files};
use crate::hub::{Cx, Queued};
use kr_wire::{Got, When, Why};
use serde_json::{Value, json};
use tokio::time::Instant;

const STARTING: &str = "Codex isn't ready yet. Look at the terminal.";

pub fn conversation(shared: &Shared) -> Result<Thread, Got> {
    // One lock for both: the lock isn't one that can be taken twice.
    let state = shared.state();
    let thread = state.thread.clone().filter(|_| !state.switching());
    thread.ok_or_else(|| no(Why::NotNow, STARTING))
}

fn got(result: Result<Value, String>) -> Got {
    match result {
        Ok(_) => Got::Done,
        Err(why) => no(Why::Other, &why),
    }
}

/// Text goes to Codex as if it were typed. While it works it waits in the queue, or interrupts.
pub async fn say(cx: &Cx, shared: &Shared, text: &str, files: &[String], when: When) -> Got {
    let text = text.trim_end();
    if let Some(command) = slash(text) {
        // What is picked from a list is picked with its button.
        let button = match command {
            "new" | "compact" | "review" | "init" | "quit" => {
                return run(cx, shared, &format!("codex/{command}"), None).await;
            }
            "exit" => return run(cx, shared, "codex/quit", None).await,
            "stop" => return run(cx, shared, "codex/stop-background", None).await,
            "model" => "Model",
            "permissions" => "Permissions",
            "resume" => "Resume",
            "plan" => "Plan mode",
            _ => {
                let text = "Use the buttons for that, or type it in the terminal.";
                return no(Why::Unsupported, text);
            }
        };
        return no(Why::Unsupported, &format!("Use the {button} button for that."));
    }
    let thread = match conversation(shared) {
        Ok(thread) => thread,
        // The words stay in the phone's bar, with this line to say why.
        Err(_) if shared.state().asking => {
            let why = "Codex asks something first. Answer its card, then send this.";
            return no(Why::NotNow, why);
        }
        Err(not_yet) => return not_yet,
    };
    let (input, shown) = input(text, files);
    if input.is_empty() {
        return no(Why::Other, "There is nothing to say.");
    }
    let files = shown.iter().map(|path| items::file(path)).collect();
    let message = Queued {
        conversation: thread.id.clone(),
        text: text.to_owned(),
        files,
        send: input.into(),
        ..Queued::default()
    };
    send_new(cx, shared, thread, &message, when).await
}

/// Sends something new. If it didn't get there, nothing is kept of it.
async fn send_new(cx: &Cx, shared: &Shared, thread: Thread, message: &Queued, when: When) -> Got {
    let id = shared.message_id();
    let sent = send(cx, shared, id.clone(), thread, message, when).await;
    if sent.is_err() {
        cx.forget(&id);
    }
    got(sent.map(|()| Value::Null))
}

/// Starts a turn with this, or queues it behind the one that runs, or interrupts that one.
/// `id` is what Codex calls the message.
pub async fn send(
    cx: &Cx,
    shared: &Shared,
    id: String,
    thread: Thread,
    message: &Queued,
    when: When,
) -> Result<(), String> {
    let params = json!({
        "threadId": thread.id,
        "clientUserMessageId": id,
        "input": message.send,
    });
    if thread.turn.is_some() && when == When::Queue {
        // Before Codex has it, as Codex may take it up before it replies.
        cx.queue(&id, message.clone());
        shared.call("thread/queue/add", params).await?;
        if !shared.has_taken(&id) {
            cx.put(id, message.row(true, false));
        }
        return Ok(());
    }
    if let Some(turn) = thread.turn {
        let interrupt = json!({ "threadId": thread.id, "turnId": turn });
        shared.state().replacing = Some(turn);
        // It may have finished in the meantime, and then there is nothing to interrupt.
        if shared.call("turn/interrupt", interrupt).await.is_err() {
            shared.state().replacing = None;
        }
    }
    shared.call("turn/start", params).await.map(|_| ())
}

/// The words and pictures for Codex, and the pictures' paths. A phone names each file in brackets
/// where it belongs. Any other file than a picture goes in as its path there, as when it is dragged
/// into the terminal.
fn input(text: &str, files: &[String]) -> (Vec<Value>, Vec<String>) {
    let (pictures, others): (Vec<String>, Vec<String>) =
        files.iter().cloned().partition(|path| items::file(path).mime.starts_with("image/"));
    let written = with_files(text, &others, |path| Some(path.to_owned()));
    let mut words = written.unwrap_or_default();
    for path in others {
        if !words.contains(&path) {
            if !words.is_empty() {
                words.push('\n');
            }
            words.push_str(&path);
        }
    }
    let pictured = pictures.iter().map(|path| json!({ "type": "localImage", "path": path }));
    let mut input: Vec<Value> = pictured.collect();
    if !words.is_empty() {
        input.insert(0, json!({ "type": "text", "text": words }));
    }
    (input, pictures)
}

/// The command in "/compact" or "/review the last change", but not in a path like "/tmp/a".
fn slash(text: &str) -> Option<&str> {
    let word = text.strip_prefix('/')?.split_whitespace().next()?;
    word.chars().all(|c| c.is_ascii_lowercase() || c == '-').then_some(word)
}

/// What the Init button asks, in place of Codex's own long words for `/init`.
const INIT: &str = "Create the file AGENTS.md in this folder, a short guide for contributors to \
this project: how it is laid out, how to build, run and test it, its code style, and how commits \
are made. Write down what you can see, however little. If AGENTS.md is there already, leave it as \
it is and say so.";

/// A button of the palette.
pub async fn run(cx: &Cx, shared: &Shared, command: &str, value: Option<&str>) -> Got {
    // Also before there is a conversation, as at the trust question.
    if command == "codex/quit" {
        if !shared.state().quits {
            return no(Why::Unsupported, "Quit Codex at the computer.");
        }
        let told = tell_the_terminal(shared, Down::Quit).await;
        // Codex itself doesn't say so, as it does when `/quit` ends it at the desk.
        if matches!(told, Got::Done) {
            cx.nothing_to_open();
        }
        return told;
    }
    let thread = match conversation(shared) {
        Ok(thread) => thread,
        Err(not_yet) => return not_yet,
    };
    let Some(command) = command.strip_prefix("codex/") else {
        return no(Why::Unsupported, "Codex has no button like that.");
    };
    let id = thread.id.clone();
    let busy = || no(Why::NotNow, "Codex is working. Stop it first.");
    match command {
        "stop" => match thread.turn {
            Some(turn) => {
                let params = json!({ "threadId": id, "turnId": turn });
                got(shared.call("turn/interrupt", params).await)
            }
            None => Got::Done,
        },
        "new" | "resume" | "compact" | "review" | "init" if thread.turn.is_some() => busy(),
        "init" => {
            let message = Queued {
                conversation: id,
                text: INIT.to_owned(),
                files: Vec::new(),
                send: json!([{ "type": "text", "text": INIT }]),
                ..Queued::default()
            };
            send_new(cx, shared, thread, &message, When::Queue).await
        }
        "new" => restart(shared, None).await,
        "resume" => match value {
            Some(other) => restart(shared, Some(other.to_owned())).await,
            None => no(Why::Other, "Pick a conversation."),
        },
        "compact" => got(shared.call("thread/compact/start", json!({ "threadId": id })).await),
        "sandbox" => {
            let missing = shared.state().sandbox;
            match missing {
                Some(missing) if value == Some(sandbox::SET_UP) => {
                    got(sandbox::set_up(shared, missing).await.map(|()| json!(null)))
                }
                _ => Got::Done,
            }
        }
        "stop-background" => {
            let params = json!({ "threadId": id });
            got(shared.call("thread/backgroundTerminals/clean", params).await)
        }
        "review" => {
            let target = json!({ "type": "uncommittedChanges" });
            let params = json!({ "threadId": id, "target": target });
            got(shared.call("review/start", params).await)
        }
        _ => {
            if let Some(skill) = command.strip_prefix("skill/") {
                return use_skill(cx, shared, &thread, skill, value.unwrap_or_default()).await;
            }
            let change = value.and_then(|value| palette::change(command, value, &thread.settings));
            let Some(mut params) = change else {
                return no(Why::Unsupported, "Codex has no button like that.");
            };
            params["threadId"] = id.into();
            got(shared.call("thread/settings/update", params).await)
        }
    }
}

/// Codex's screen can only change conversation by starting again.
async fn restart(shared: &Shared, resume: Option<String>) -> Got {
    {
        let mut state = shared.state();
        // What is said from now on is for the conversation that comes.
        let left = state.thread.as_ref().map(|thread| thread.id.clone());
        state.switching = left.map(|left| (Instant::now(), left));
    }
    tell_the_terminal(shared, Down::Restart { resume }).await
}

/// Hands `kr codex` something to do with the screen.
async fn tell_the_terminal(shared: &Shared, down: Down) -> Got {
    let out = shared.state().out.clone();
    match out {
        Some(out) if out.send(down).await.is_ok() => Got::Done,
        _ => no(Why::Gone, "Codex isn't reachable right now."),
    }
}

async fn use_skill(cx: &Cx, shared: &Shared, thread: &Thread, name: &str, text: &str) -> Got {
    let path = {
        let state = shared.state();
        let skill = state.skills.iter().find(|skill| skill["name"] == name);
        skill.and_then(|skill| skill["path"].as_str().map(str::to_owned))
    };
    let Some(path) = path else {
        return no(Why::NothingThere, "That skill isn't there any more.");
    };
    let mut input = vec![json!({ "type": "skill", "name": name, "path": path })];
    if !text.trim().is_empty() {
        input.push(json!({ "type": "text", "text": text }));
    }
    let message = Queued {
        conversation: thread.id.clone(),
        text: format!("${name} {text}"),
        files: Vec::new(),
        send: input.into(),
        ..Queued::default()
    };
    send_new(cx, shared, thread.clone(), &message, When::Queue).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_a_command_from_a_path() {
        assert_eq!(slash("/compact"), Some("compact"));
        assert_eq!(slash("/review now"), Some("review"));
        assert_eq!(slash("/tmp/a is broken"), None);
        assert_eq!(slash("a /new"), None);
    }

    #[test]
    fn attaches_pictures_and_names_other_files() {
        let (input, pictures) = input("look", &["/x/a.png".into(), "/x/b.log".into()]);
        assert_eq!(input[0], json!({ "type": "text", "text": "look\n/x/b.log" }));
        assert_eq!(input[1], json!({ "type": "localImage", "path": "/x/a.png" }));
        assert_eq!(pictures, ["/x/a.png"]);
        let (named, _) = super::input("read [b.log] now", &["/x/b.log".into()]);
        assert_eq!(named[0], json!({ "type": "text", "text": "read /x/b.log now" }));
    }
}
