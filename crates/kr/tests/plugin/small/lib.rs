// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A plugin that does a little of everything, for the program `small.py`. It follows the book that
//! the program writes, types where that takes words, and puts its questions on the phone.

use kr_plugin::api::stand_in::Act;
use kr_plugin::api::talk::{Answer, Ask, AskWhat, Kind, Said, SessionState, What, Why};
use kr_plugin::api::{Did, Message, On, Only, Role, Type, Typed, Wish, call};
use kr_plugin::fs::{Batch, Follow};
use kr_plugin::sync::mpsc;
use kr_plugin::time::{Duration, now, timeout};
use kr_plugin::{Cx, Done, Event, Hook, Started, no, path, select, spawn};
use serde_json::Value;

kr_plugin::plugin!(manifest: "small.toml", start: start, call: call);

/// Where the program writes what was said, in the home folder.
const BOOK: &str = ".small/book.jsonl";

async fn start(started: Started) {
    let Started { cx, mut events, start, .. } = started;
    if let Role::StandIn(_) = start.role {
        let _ = kr_plugin::stand_in::act(Act::Plain, &[]).await;
        return;
    }
    let (lines, mut heard) = mpsc::unbounded_channel();
    let book = path::here().join(&start.host.home, BOOK);
    let reader = spawn(follow(book, lines));
    loop {
        select! {
            batch = heard.recv() => match batch {
                Some(batch) => read(&cx, &batch),
                None => return,
            },
            event = events.next() => match event {
                Some(Event::Person { id, wish, done, .. }) => person(&cx, id, wish, done),
                Some(Event::Hook(hook)) => drop(spawn(ask(cx.clone(), hook))),
                Some(Event::Ended) | None => break,
                Some(_) => {}
            },
        }
    }
    // Its last lines may come after it.
    while let Ok(Some(batch)) = timeout(Duration::from_secs(1), heard.recv()).await {
        read(&cx, &batch);
    }
    reader.abort();
}

async fn follow(book: String, lines: mpsc::UnboundedSender<Batch>) {
    let Ok(mut book) = Follow::new(book).open().await else { return };
    while let Ok(Some(batch)) = book.next().await {
        if lines.send(batch).is_err() {
            return;
        }
    }
}

fn read(cx: &Cx, batch: &Batch) {
    for (_, line) in batch.lines() {
        let line: Value = serde_json::from_slice(line).unwrap_or_default();
        let (Some(id), Some(text)) = (line["id"].as_str(), line["text"].as_str()) else { continue };
        let text = text.to_owned();
        if line["by"] == "small" {
            cx.put(id, What::Wrote { text, writing: false });
            cx.state(SessionState::Finished { at: now(), failed: false });
        } else if !cx.took(id) {
            cx.put(id, What::Said(Said { text, files: Vec::new() }));
        }
    }
}

fn person(cx: &Cx, id: u64, wish: Wish, done: Done) {
    match wish {
        Wish::Say { text, .. } if text == "break" => panic!("as the test wants it"),
        Wish::Say { text, .. } => drop(spawn(say(cx.clone(), id, text, done))),
        Wish::Stop => {
            let cx = cx.clone();
            spawn(async move {
                // If that is too late, the host has pressed Esc already.
                if cx.on_it(id).await {
                    let (on, only) = (On::Person { person: id }, cx.screen().only([0]));
                    cx.type_if(b"\x1b", Type { on, only, ..Type::default() }).await;
                }
                let _ = done.send(Did::Done);
            });
        }
        // The host knows best what to do without us.
        _ => drop(done.send(Did::Plain)),
    }
}

/// Types the words where the prompt is, and nowhere else.
async fn say(cx: Cx, person: u64, text: String, done: Done) {
    let item = format!("said-{person}");
    let said = Said { text: text.clone(), files: Vec::new() };
    let message = Message { conversation: "one".to_owned(), said, send: String::new() };
    cx.queue(&item, message);
    if !shows(&cx, ">", 10).await {
        cx.hold(&item);
        let _ = done.send(no(Why::NotNow, "Small is busy."));
        return;
    }
    let on = On::Message { item: item.clone() };
    let how = Type { on: on.clone(), words: true, only: row(">".to_owned()), ..Type::default() };
    if let Typed::No { .. } = cx.type_if(text.as_bytes(), how).await {
        cx.hold(&item);
        let _ = done.send(no(Why::NotNow, "Small didn't take that."));
        return;
    }
    // An Enter has a look of its own: it sends these words and nothing else.
    let line = format!("> {text}");
    let there = shows(&cx, &line, 2).await;
    let how = Type { on, only: row(line), ..Type::default() };
    let did = if there && cx.type_if(b"\r", how).await == Typed::Read {
        cx.took(&item);
        cx.state(SessionState::Working { since: now() });
        Did::Done
    } else {
        Did::Unsure { text: "Look at Small: that may still be in its box.".to_owned() }
    };
    let _ = done.send(did);
}

/// Waits until the first row reads like this.
async fn shows(cx: &Cx, line: &str, seconds: u64) -> bool {
    let mut screens = cx.screens();
    let is = async { screens.wait_for(|screen| screen.row(0) == line).await.is_ok() };
    timeout(Duration::from_secs(seconds), is).await.unwrap_or(false)
}

fn row(first: String) -> Only {
    Only { rows: [(0, first)].into(), ..Only::default() }
}

/// "May I?"
async fn ask(cx: Cx, hook: Hook) {
    let detail = hook.json()["command"].as_str().unwrap_or_default().to_owned();
    let what = AskWhat::Permission {
        kind: Kind::Command,
        title: "Run a command".to_owned(),
        detail,
        why: None,
        diff: None,
        always: Vec::new(),
        partly: false,
    };
    let mut reply = hook.reply;
    let id = hook.about.id.clone();
    let ask = Ask { id, name: None, folder: None, what, files: None, hook: Some(hook.about.id) };
    let mut ticket = cx.ask(ask);
    select! {
        answer = ticket.reply() => {
            let Some(answer) = answer else { return };
            let yes = matches!(answer.answer, Answer::Allow { .. });
            let printed = reply.send(serde_json::json!({ "allow": yes })).await;
            answer.printed(printed, "Small has gone on without an answer.");
        }
        () = reply.gone() => ticket.answered_here("Answered at the computer"),
    }
}

fn call(call: call::Call) -> call::Answer {
    match call {
        call::Call::Opens { words } => call::Answer::Yes { yes: words.is_empty() },
        _ => call::Answer::Unknown,
    }
}
