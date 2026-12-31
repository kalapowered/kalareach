// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A plugin that does a little of everything, for the program `small.py`. It follows the book that
//! the program writes, types where that takes words, and puts its questions on the phone.

use kr_plugin::api::stand_in::Act;
use kr_plugin::api::talk::{
    Answer, Ask, AskWhat, Choice, DetailIs, Does, Edit, Files, PaletteCommand, Question, Said,
    SessionState, What, Why,
};
use kr_plugin::api::{
    AtPrompt, Card, Did, Message, On, Only, Reads, Role, Run, Shown, Type, Typed, Wish, call,
};
use kr_plugin::fs::{Batch, Follow};
use kr_plugin::sync::mpsc;
use kr_plugin::time::{Duration, now, sleep, sleep_until, timeout};
use kr_plugin::{Cx, Done, Event, Hook, Parcel, Started, no, page, path, process, select, spawn};
use serde_json::Value;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

kr_plugin::plugin!(manifest: "small.toml", start: start, call: call);

/// Where the program writes what was said, in its folder.
const BOOK: &str = "book.jsonl";

/// The phone gets the first row of the screen instead of messages.
static ROWS: AtomicBool = AtomicBool::new(false);

/// It notes its conversation once the program has ended.
static LATE: AtomicBool = AtomicBool::new(false);
/// It says some time after that that there is nothing to open again.
static NOTHING: AtomicBool = AtomicBool::new(false);

async fn start(started: Started) {
    let Started { cx, mut events, start, saved, parcel } = started;
    if let Some(parcel) = parcel {
        spawn(arrives(cx.clone(), parcel));
    }
    if let Role::StandIn(_) = start.role {
        let _ = kr_plugin::stand_in::act(Act::Plain, &[]).await;
        return;
    }
    let before = saved.first().copied().unwrap_or_default();
    let text = format!("Small's plugin has started {before} times before.");
    // A row of its own for each start, also for one that knows nothing of the others.
    let rows = (0..).map(|row| format!("start-{}-{row}", cx.process().pid));
    if let Some(row) = rows.into_iter().find(|row| !cx.has(row)) {
        cx.put(row, What::Note { text, bad: false });
    }
    let asks = saved.get(1) == Some(&1);
    cx.save(1, &[before + 1, asks.into()]);
    if asks {
        spawn(milk(cx.clone(), before, true));
    }
    let (lines, mut heard) = mpsc::unbounded_channel();
    let Some(folder) = start.host.config.get("SMALL_HOME") else { return };
    let book = path::here().join(folder, BOOK);
    let reader = spawn(follow(book, lines));
    dialog(&cx);
    spawn(starts(cx.clone()));
    loop {
        select! {
            batch = heard.recv() => match batch {
                Some(batch) => read(&cx, &batch),
                None => return,
            },
            event = events.next() => match event {
                Some(Event::Person { wish: Wish::Say { text, .. }, done, .. })
                    if text == "milk" || text == "milk once" =>
                {
                    // Nobody asks the second one again.
                    let again = text == "milk";
                    cx.save(1, &[before + 1, again.into()]);
                    spawn(milk(cx.clone(), before, again));
                    done.send(Did::Done);
                }
                Some(Event::Person { id, by, wish: Wish::Run { button, .. }, done })
                    if button == "again" =>
                {
                    let cx = cx.clone();
                    spawn(async move {
                        // So the shell has its prompt back a moment before the person gives up.
                        sleep_until(by - Duration::from_millis(400)).await;
                        open(cx, id, "late.txt".to_owned(), done).await;
                    });
                }
                Some(Event::Person { id, wish, done, .. }) => person(&cx, id, wish, done),
                Some(Event::Hook(hook)) => drop(spawn(ask(cx.clone(), hook, before))),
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
    if LATE.load(Relaxed) {
        cx.goes_on("Small", &["again"]);
        cx.put("noted", What::Wrote { text: "noted it late".to_owned(), writing: false });
    }
    if NOTHING.load(Relaxed) {
        sleep(Duration::from_secs(3)).await;
        cx.nothing_to_open();
        cx.put("noted", What::Wrote { text: "noted nothing late".to_owned(), writing: false });
    }
}

/// Words for it wait until it has drawn something.
async fn starts(cx: Cx) {
    if cx.screens().wait_for(|screen| !screen.row(0).is_empty()).await.is_ok() {
        cx.ready(true);
    }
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
        if line["by"] == "work" {
            cx.state(SessionState::Working { since: now() });
        } else if line["by"] == "news" {
            cx.notify(id, text, None);
        } else if line["by"] == "reply" {
            cx.put(id, What::Wrote { text: text.clone(), writing: false });
            cx.notify_only(text, now());
        } else if line["by"] == "small" {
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
        Wish::Say { text, .. } if text == "note late" => {
            LATE.store(true, Relaxed);
            done.send(Did::Done);
        }
        Wish::Say { text, .. } if text == "note nothing late" => {
            NOTHING.store(true, Relaxed);
            done.send(Did::Done);
        }
        Wish::Say { text, .. } if text == "note now" => {
            cx.goes_on("Small", &["again"]);
            done.send(Did::Done);
        }
        Wish::Say { text, .. } if text == "eat" => {
            // It is given back to the module, but never by the module to the computer.
            drop(std::hint::black_box(vec![1_u8; 40 << 20]));
            done.send(Did::Done);
        }
        Wish::Say { text, .. } if text == "join" => {
            done.send(Did::Done);
            let cx = cx.clone();
            spawn(async move {
                let line = timeout(Duration::from_secs(1), process::join()).await;
                let text = if line.is_err() { "gave it up" } else { "had an answer" }.to_owned();
                cx.put("join", What::Wrote { text, writing: false });
            });
        }
        Wish::Say { text, .. } if text == "version" => {
            done.send(Did::Done);
            let cx = cx.clone();
            spawn(async move {
                let args = vec!["--version".to_owned()];
                let run = Run { args, folder: cx.folder(), within: 10_000, ..Run::default() };
                let said = process::output(run, &[]).await.map(|said| said.bytes);
                let said = String::from_utf8_lossy(&said.unwrap_or_default()).trim().to_owned();
                cx.put("version", What::Wrote { text: format!("version: {said}"), writing: false });
            });
        }
        Wish::Say { text, .. } if text == "secret" => {
            let cx = cx.clone();
            spawn(async move {
                let on = On::Person { person: id };
                let how = Type { on: on.clone(), only: row(">".to_owned()), ..Type::default() };
                cx.type_if(b"secret\r", how).await;
                shows(&cx, "Password:", 5).await;
                // As a later interface would have a way that this `kr` doesn't know.
                let only = Only { reads: Some(Reads::Unknown), ..row("Password:".to_owned()) };
                let typed = cx.type_if(b"tea\r", Type { on, only, ..Type::default() }).await;
                let text = format!("the password: {typed:?}");
                cx.put("secret", What::Wrote { text, writing: false });
                done.send(Did::Done);
            });
        }
        Wish::Say { text, .. } if text == "rows" => {
            ROWS.store(true, Relaxed);
            done.send(Did::Done);
            let (cx, mut screens) = (cx.clone(), cx.screens());
            // The rows of a picture count only until the next one.
            spawn(async move {
                while ROWS.load(Relaxed) {
                    let picture = screens.borrow_and_update().picture();
                    let (title, status) = (String::new(), String::new());
                    let (first, last, margin) = (0, 0, 0);
                    let (cursor, wraps) = (false, false);
                    let rows =
                        Shown::Rows { picture, first, last, margin, cursor, wraps, title, status };
                    cx.shows(rows);
                    if screens.changed().await.is_err() {
                        return;
                    }
                }
            });
        }
        // As the commands of a project can be.
        Wish::Say { text, .. } if text == "many buttons" => {
            let long = || "ü".repeat(1500);
            let button = |number| PaletteCommand {
                id: format!("many-{number}"),
                name: format!("Number {number}"),
                hint: long(),
                icon: String::new(),
                does: Does::Run,
                order: number,
            };
            let choice = |id: usize| Choice { id: id.to_string(), name: long(), detail: long() };
            let does = Does::Pick { choices: (0..500).map(choice).collect(), now: None };
            let pick = PaletteCommand { does, ..button(0) };
            // A press would send this back.
            let unknown = PaletteCommand { id: long(), ..button(0) };
            let quit = PaletteCommand { icon: "exit".to_owned(), ..button(3000) };
            let all = [unknown, pick].into_iter().chain((1..3000).map(button)).chain([quit]);
            cx.commands(all.collect());
            done.send(Did::Done);
        }
        Wish::Say { text, .. } if text == "messages" => {
            ROWS.store(false, Relaxed);
            cx.shows(Shown::Messages);
            done.send(Did::Done);
        }
        Wish::Say { text, .. } if text == "open late" => {
            // The person has had an answer, so nothing may start for them.
            done.send(Did::Done);
            let cx = cx.clone();
            spawn(async move {
                let with = AtPrompt { file: None, parcel: String::new(), person: id };
                let started = cx.at_prompt(with).await;
                cx.stays();
                cx.put("late", What::Wrote { text: format!("late: {started}"), writing: false });
            });
        }
        Wish::Say { text, .. } if text == "grab" => {
            let cx = cx.clone();
            spawn(async move {
                shows(&cx, "* busy", 10).await;
                // The program reads this only after a while, and the keyboard is taken until then.
                let (on, only) = (On::Person { person: id }, row("* busy".to_owned()));
                let how = Type { on, only, ..Type::default() };
                let typing = spawn({
                    let cx = cx.clone();
                    async move { cx.type_if(b"x", how).await }
                });
                sleep(Duration::from_millis(300)).await;
                let waits = cx.keyboard(Duration::from_secs(10));
                assert!(timeout(Duration::from_millis(100), waits).await.is_err());
                let typed = typing.await;
                done.send(match typed {
                    Ok(Typed::Read) => Did::Done,
                    typed => no(Why::Other, format!("{typed:?}")),
                });
            });
        }
        Wish::Say { text, .. } if text.starts_with("late ") => {
            let cx = cx.clone();
            spawn(async move {
                sleep(Duration::from_secs(1)).await;
                waits(&cx, id, text, done);
            });
        }
        Wish::Say { text, .. } => match text.strip_prefix("open ") {
            Some(rest) => drop(spawn(open(cx.clone(), id, rest.to_owned(), done))),
            None => waits(cx, id, text, done),
        },
        Wish::SendHeld { item, message } => {
            spawn(say(cx.clone(), item, message.said.text, done));
        }
        // It says nothing for so long that the host presses the key.
        Wish::Stop if cx.screen().row(0) == "Nap" => {
            spawn(async move {
                sleep(Duration::from_secs(1)).await;
                done.send(Did::Plain);
            });
        }
        Wish::Run { button, .. } if button == "ask" => {
            let cx = cx.clone();
            spawn(async move {
                let mut ticket = cx.ask(question("wake", "Wake it?", ["yes", "no"]));
                if let Some(answer) = ticket.reply().await
                    && nudges(&cx, answer.on()).await
                {
                    answer.taken();
                }
            });
            done.send(Did::Done);
        }
        Wish::Run { button, .. } if button.starts_with("many-") => {
            cx.put("pressed", What::Wrote { text: format!("pressed {button}"), writing: false });
            done.send(Did::Done);
        }
        Wish::Run { .. } => {
            let cx = cx.clone();
            spawn(async move {
                done.send(match nudges(&cx, On::Person { person: id }).await {
                    true => Did::Done,
                    false => Did::Unsure { text: "Look at Small: it may still nap.".to_owned() },
                });
            });
        }
        Wish::Stop => {
            let cx = cx.clone();
            spawn(async move {
                // If that is too late, the host has pressed Esc already.
                if !cx.on_it(id).await {
                    return;
                }
                let (on, only) = (On::Person { person: id }, cx.screen().only([0]));
                let typed = cx.type_if(b"\x1b", Type { on, only, ..Type::default() }).await;
                done.send(match typed {
                    Typed::Read => Did::Done,
                    // Its screen has changed. Esc stops it all the same.
                    Typed::No { .. } => Did::Plain,
                    _ => Did::Unsure { text: "Look at Small: it may go on.".to_owned() },
                });
            });
        }
        // The host knows best what to do without us.
        _ => done.send(Did::Plain),
    }
}

fn waits(cx: &Cx, id: u64, text: String, done: Done) {
    let item = format!("said-{id}");
    let said = Said { text: text.clone(), files: Vec::new() };
    let conversation = "one".to_owned();
    cx.queue(&item, Message { conversation, said, send: String::new() });
    spawn(say(cx.clone(), item, text, done));
}

/// Leaves the program, so that the shell starts it again with this file. The next instance says the
/// rest of the words, and answers the person.
async fn open(cx: Cx, person: u64, words: String, done: Done) {
    let (file, rest) = words.split_once(' ').unwrap_or((&words, ""));
    shows(&cx, ">", 10).await;
    let with = AtPrompt { file: Some(file.to_owned()), parcel: rest.to_owned(), person };
    if !cx.at_prompt(with).await {
        done.send(no(Why::Unsupported, "Small can't be started again here."));
        return;
    }
    let on = On::Person { person };
    cx.type_if(b"\x04", Type { on, only: row(">".to_owned()), ..Type::default() }).await;
}

/// Says what the last instance left to be said.
async fn arrives(cx: Cx, Parcel { text: words, id: person, done }: Parcel) {
    if shows(&cx, ">", 10).await {
        let on = On::Person { person };
        let line = format!("{words}\r");
        let how = Type { on, only: row(">".to_owned()), ..Type::default() };
        if cx.type_if(line.as_bytes(), how).await == Typed::Read {
            done.send(Did::Done);
        }
    }
}

/// Its own dialog, which asks for arrow keys. The phone offers the kinds of tea.
fn dialog(cx: &Cx) {
    let mut screens = cx.screens();
    let cx = cx.clone();
    spawn(async move {
        loop {
            let screen = Arc::clone(&screens.borrow_and_update());
            let asked = screen.row(0).to_owned();
            let card = matches!(&*asked, "Which tea?" | "Which cup?").then(|| Card {
                picture: screen.picture(),
                rows: vec![0, 1, 2],
                says: vec![asked.clone(), "1 black".to_owned(), "2 green".to_owned()],
                text: asked,
                keys: ["1", "2", "down"].map(str::to_owned).to_vec(),
                types: [
                    ("1".to_owned(), vec!["enter".to_owned()]),
                    ("2".to_owned(), vec!["down".to_owned(), "enter".to_owned()]),
                ]
                .into(),
                only_back: false,
                page: None,
            });
            // Its pages, which wait for nothing.
            let page = screen.row(0).strip_suffix(" page").map(|name| {
                let lines = ["3 of 5", "1 of 9", "", "buy credits: b"].map(str::to_owned).to_vec();
                let mut card = page::card(screen.picture(), name, vec![0, 1, 2], lines, &["right"]);
                // `kr` offers no such key on a page, and always one that closes it.
                card.keys = ["right", "enter"].map(str::to_owned).to_vec();
                card
            });
            cx.card(page.or(card));
            if screens.changed().await.is_err() {
                return;
            }
        }
    });
}

/// Types the words where the prompt is, and nowhere else.
async fn say(cx: Cx, item: String, text: String, done: Done) {
    if !shows(&cx, ">", 10).await {
        cx.hold(&item);
        done.send(no(Why::NotNow, "Small is busy."));
        return;
    }
    let on = On::Message { item: item.clone() };
    let unless = vec!["Really?".to_owned()];
    let only = row(">".to_owned());
    let how = Type { on: on.clone(), words: true, only, unless, ..Type::default() };
    if let Typed::No { .. } = cx.type_if(text.as_bytes(), how).await {
        cx.hold(&item);
        done.send(no(Why::NotNow, "Small didn't take that."));
        return;
    }
    // An Enter has a look of its own: it sends these words and nothing else.
    let line = format!("> {text}");
    let there = shows(&cx, &line, 10).await;
    let how = Type { on, only: row(line), ..Type::default() };
    let did = if there && cx.type_if(b"\r", how).await == Typed::Read {
        cx.took(&item);
        cx.state(SessionState::Working { since: now() });
        Did::Done
    } else {
        Did::Unsure { text: "Look at Small: that may still be in its box.".to_owned() }
    };
    done.send(did);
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

fn question(id: &str, text: &str, choices: [&str; 2]) -> Ask {
    let choice = |id: &str| Choice { id: id.into(), name: id.into(), detail: String::new() };
    let question = Question {
        id: id.into(),
        text: text.into(),
        choices: choices.map(choice).into(),
        many: false,
        free: false,
        secret: false,
    };
    let what = AskWhat::Question { questions: vec![question] };
    Ask { id: id.into(), name: None, folder: None, what, files: None, hook: None }
}

/// A key for a program that may not read for a while.
async fn nudges(cx: &Cx, on: On) -> bool {
    let only = row("Nap".to_owned());
    cx.type_if(b"x", Type { on, only, ..Type::default() }).await == Typed::Read
}

/// A question of the plugin's own, which no hook waits for. The first instance fails when it has the
/// answer, and nobody knows what it did with it.
async fn milk(cx: Cx, before: u8, again: bool) {
    let mut ticket = cx.ask(question("milk", "Which milk?", ["oat", "cow"]));
    let Some(answer) = ticket.reply().await else { return };
    assert!(before > 0 && again, "as the test wants it");
    cx.save(1, &[before + 1, 0]);
    let Answer::Replies { replies } = &answer.answer else { return };
    let text = format!("The milk is {}.", replies[0].choices[0]);
    cx.put("milk", What::Note { text, bad: false });
    answer.taken();
}

/// The command `fail 1` ends the second instance once it has the answer, and `print 1` once the hook
/// has printed it.
fn fails(event: &Value, when: &str, before: u8) {
    let life = event["command"].as_str().and_then(|command| command.strip_prefix(when));
    assert!(life != Some(&before.to_string()), "as the test wants it");
}

/// "May I?"
async fn ask(cx: Cx, hook: Hook, before: u8) {
    let event = hook.json();
    assert!(event["command"] != "poison", "as the test wants it");
    if event["command"] == "lose" {
        // It never comes back to this one.
        return std::future::pending().await;
    }
    if event["command"] == "later" && before > 0 {
        // As one that reads a long conversation first, on a busy computer.
        sleep(Duration::from_secs(12)).await;
    }
    if event["command"] == "not mine" {
        return hook.pass_on();
    }
    if event["command"] == "alone" {
        // A phone could answer for as long as one is paired.
        let _ = cx.phones().wait_for(|phones| phones.none).await;
        return;
    }
    let field = |key: &str| event[key].as_str().unwrap_or_default().to_owned();
    let (title, detail, files) = match event["path"].as_str() {
        None => ("Run a command", field("command"), None),
        // It says what goes in words of its own.
        Some(path) if event["whole"] == true => {
            let (paths, whole) = (vec![path.to_owned()], Some("recipe".to_owned()));
            ("Write a file", path.to_owned(), Some(Files { paths, whole, ..Files::default() }))
        }
        Some(path) => {
            let (old, new) = (field("old"), field("new"));
            let edit = Edit { path: path.to_owned(), old, new, every_place: false };
            let files = Files { edits: vec![edit], ..Files::default() };
            ("Edit a file", path.to_owned(), Some(files))
        }
    };
    let what = AskWhat::Permission {
        title: title.to_owned(),
        detail,
        detail_is: if files.is_some() { DetailIs::Paths } else { DetailIs::Command },
        why: None,
        diff: None,
        always: Vec::new(),
        partly: false,
    };
    let mut reply = hook.reply;
    let id = hook.about.id.clone();
    let ask = Ask { id, name: None, folder: None, what, files, hook: Some(hook.about.id) };
    let mut ticket = cx.ask(ask);
    select! {
        answer = ticket.reply() => {
            let Some(answer) = answer else { return };
            fails(&event, "fail ", before);
            if event["command"] == "wait" {
                sleep(Duration::from_secs(16)).await;
            }
            let yes = matches!(answer.answer, Answer::Allow { .. });
            let printed = reply.send(&answer, serde_json::json!({ "allow": yes })).await;
            fails(&event, "print ", before);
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
