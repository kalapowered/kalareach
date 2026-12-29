// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A phone without a screen, on the core that the apps use, for tests against a real `kr`. It keeps
//! what it knows in a folder, does one thing and prints what it sees, one JSON value a line.
//!
//! ```text
//! phone <folder> pair <code>
//! phone <folder> list
//! phone <folder> apps
//! phone <folder> start [--window] [--app <id>] [<folder to start in>]
//! phone <folder> commands <session>
//! phone <folder> run <session> <command> [<value>]
//! phone <folder> asks
//! phone <folder> answer <ask> allow|deny [<what to tell it>]
//! phone <folder> answer <ask> choose <choice>|write <text>
//! phone <folder> say <session> <text> [<seconds>]
//! phone <folder> type <session> <text> [<seconds>]
//! phone <folder> items <session>
//! phone <folder> close <session>
//! phone <folder> watch <seconds>
//! phone <folder> stay <seconds> machines|terminal <session>|items <session>|away
//! phone <folder> drill <counting session> <session to type in> <seconds>
//! phone <folder> follow <seconds>
//! phone <folder> send-code <address>
//! phone <folder> sign-in <address> <code>
//! phone <folder> sign-out | delete-account | account
//! phone <folder> add-computer <id> | add-phone <id> | wait
//! phone <folder> remove <id>
//! ```
//!
//! The last three but one show numbers: write the one to tap into `<folder>/pick`. `PHONE` in the
//! environment names the phone.

use kr_core::*;
use kr_wire::{Answer, AskWhat, Item, QuestionReply, ScreenText, Session, TermSize, When};
use serde_json::json;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// The keys, one file each.
struct Keys(PathBuf);

impl SecretStore for Keys {
    fn load(&self, name: String) -> Result<Option<Vec<u8>>, Unreadable> {
        match std::fs::read(self.0.join(name)) {
            Ok(value) => Ok(Some(value)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(_) => Err(Unreadable::Locked),
        }
    }
    fn save(&self, name: String, value: Vec<u8>) -> bool {
        std::fs::write(self.0.join(name), value).is_ok()
    }
    fn delete(&self, name: String) {
        let _ = std::fs::remove_file(self.0.join(name));
    }
}

#[derive(Default)]
struct Seen {
    cards: Mutex<Vec<MachineCard>>,
    drawn: Mutex<Vec<u8>>,
    /// Set while only the amount of what is drawn matters, not to keep it.
    counting: std::sync::atomic::AtomicBool,
    bytes: AtomicU64,
    items: Mutex<Vec<Item>>,
    unsent: Mutex<Vec<String>>,
}

impl MachinesListener for Seen {
    fn machines(&self, machines: Vec<MachineCard>) {
        *self.cards.lock().unwrap() = machines;
    }
    fn ask_over(&self, _machine: String, _ask: String, _over: kr_wire::AskOver) {}
}

impl ConversationListener for Seen {
    fn items(&self, items: Vec<Item>, fresh: bool, _older: bool) {
        let mut held = self.items.lock().unwrap();
        if fresh {
            held.clear();
        }
        for item in items {
            match held.iter_mut().find(|old| old.id == item.id) {
                Some(old) => *old = item,
                None => held.push(item),
            }
        }
        held.sort_by_key(|item| item.place);
    }
    fn sending(&self, sending: Vec<Sending>) {
        *self.unsent.lock().unwrap() = sending.into_iter().map(|s| format!("{s:?}")).collect();
    }
    fn session(&self, _session: Session) {}
    fn screen(&self, _screen: Option<ScreenText>) {}
    fn link(&self, _link: MachineLink) {}
    fn ended(&self) {}
}

impl TerminalScreen for Seen {
    fn clear(&self) {
        self.drawn.lock().unwrap().clear();
    }
    fn draw(&self, bytes: Vec<u8>) {
        self.bytes.fetch_add(bytes.len() as u64, Ordering::Relaxed);
        if !self.counting.load(Ordering::Relaxed) {
            self.drawn.lock().unwrap().extend(bytes);
        }
    }
    fn size(&self, _size: TermSize) {}
    fn link(&self, _link: MachineLink) {}
    fn problem(&self, text: String) {
        eprintln!("{text}");
    }
    fn ended(&self) {}
}

/// The text without the escape sequences that a shell puts around it.
fn plain(line: &str) -> String {
    let mut out = String::new();
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('[') => drop(chars.find(|c| ('@'..='~').contains(c))),
            // Ends with a bell, or with an escape and a backslash.
            Some(']') if chars.find(|c| *c == '\u{7}' || *c == '\u{1b}') == Some('\u{1b}') => {
                chars.next();
            }
            _ => {}
        }
    }
    out
}

/// A terminal as lines, each with when its end arrived.
#[derive(Default)]
struct Lines {
    part: Mutex<Vec<u8>>,
    lines: Mutex<Vec<(u64, String)>>,
}

impl TerminalScreen for Lines {
    fn clear(&self) {
        say(&json!({ "at": now(), "screen": "drawn afresh" }));
    }
    fn draw(&self, bytes: Vec<u8>) {
        let mut part = self.part.lock().unwrap();
        for byte in bytes {
            if byte != b'\n' {
                part.push(byte);
                continue;
            }
            let line = plain(&String::from_utf8_lossy(&part));
            let line = line.trim_end_matches('\r').rsplit('\r').next().unwrap_or_default();
            self.lines.lock().unwrap().push((now(), line.to_owned()));
            part.clear();
        }
    }
    fn size(&self, _size: TermSize) {}
    fn link(&self, _link: MachineLink) {}
    fn problem(&self, text: String) {
        say(&json!({ "at": now(), "problem": text }));
    }
    fn ended(&self) {}
}

impl Lines {
    /// The numbers on the lines that are a letter and a number, with when each arrived. Only what
    /// arrived after `from`: the screen as it first appears shows older lines too.
    fn numbers(&self, letter: char, from: u64) -> Vec<(u64, u64)> {
        let lines = self.lines.lock().unwrap();
        lines
            .iter()
            .filter(|(at, _)| *at > from)
            .filter_map(|(at, line)| Some((line.strip_prefix(letter)?.parse().ok()?, *at)))
            .collect()
    }
}

/// Watches a session that counts (`T0`, `T1` and so on) and types into another, to see what a break
/// in the connection costs: what arrived, when, and whether anything was lost or came twice.
async fn drill(
    core: &Arc<Core>,
    seen: &Arc<Seen>,
    machine: String,
    counting: String,
    typing: String,
    seconds: u64,
) {
    let size = TermSize { cols: 100, rows: 32 };
    let (ticks, keys) = (Arc::new(Lines::default()), Arc::new(Lines::default()));
    let watching = core.terminal(machine.clone(), counting, size, ticks.clone());
    let typist = core.terminal(machine, typing, size, keys.clone());
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let started = now();
    say(&json!({ "at": started, "drill": "started" }));
    let (mut typed, mut last) = (0, None);
    for step in 0..seconds * 10 {
        let link = seen.cards.lock().unwrap().first().map(|card| card.link.clone());
        let connected = link == Some(MachineLink::Connected);
        if last != Some(connected) {
            say(&json!({ "at": now(), "connected": connected }));
            last = Some(connected);
        }
        if step % 20 == 0 {
            typist.type_in(format!("echo K$(({typed}))\r").into_bytes());
            typed += 1;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // For what is still on its way.
    tokio::time::sleep(Duration::from_secs(5)).await;
    let ticks = ticks.numbers('T', started);
    let gaps: Vec<_> = ticks
        .windows(2)
        .filter(|pair| pair[1].1 - pair[0].1 > 1500)
        .map(|pair| json!({ "from": pair[0].1, "ms": pair[1].1 - pair[0].1 }))
        .collect();
    let missing: Vec<u64> = ticks
        .windows(2)
        .filter(|pair| pair[1].0 != pair[0].0 + 1)
        .map(|pair| pair[0].0 + 1)
        .collect();
    say(&json!({ "lines": ticks.len(), "gaps": gaps, "out of order or missing after": missing }));
    let came = keys.numbers('K', started);
    let times = |n: u64| came.iter().filter(|(number, _)| *number == n).count();
    say(&json!({
        "typed": typed,
        "arrived once": (0..typed).filter(|n| times(*n) == 1).count(),
        "never": (0..typed).filter(|n| times(*n) == 0).collect::<Vec<_>>(),
        "more than once": (0..typed)
            .filter(|n| times(*n) > 1)
            .map(|n| (n, came.iter().filter(|(number, _)| *number == n).map(|(_, at)| at - started).collect::<Vec<_>>()))
            .collect::<Vec<_>>(),
    }));
    watching.stop();
    typist.stop();
}

#[derive(Default)]
struct Account(Mutex<AccountCard>);

impl AccountListener for Account {
    fn account(&self, account: AccountCard) {
        *self.0.lock().unwrap() = account;
    }
}

/// The steps of one comparison, until it is over.
struct Steps(Mutex<Option<JoinStep>>);

impl JoinListener for Steps {
    fn step(&self, step: JoinStep) {
        match &step {
            JoinStep::Pick { numbers } => say(&json!({ "pick": numbers })),
            JoinStep::Done { name } => say(&json!({ "added": name })),
            JoinStep::Failed { text, .. } => say(&json!({ "failed": text })),
            other => say(&json!({ "step": format!("{other:?}") })),
        }
        *self.0.lock().unwrap() = Some(step);
    }
}

/// Taps what is written into `pick` and waits for the end.
async fn compare(joining: Arc<Joining>, steps: &Steps, pick: PathBuf) -> Result<(), String> {
    let _ = std::fs::remove_file(&pick);
    loop {
        if let Ok(number) = std::fs::read_to_string(&pick)
            && !number.trim().is_empty()
        {
            let _ = std::fs::remove_file(&pick);
            joining.pick(number.trim().to_owned());
        }
        match &*steps.0.lock().unwrap() {
            Some(JoinStep::Done { .. }) => return Ok(()),
            Some(JoinStep::Failed { text, .. }) => return Err(text.clone()),
            _ => {}
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn account_now(core: &Core, account: &Account) {
    let card = account.0.lock().unwrap().clone();
    let devices: Vec<_> = card
        .devices
        .iter()
        .map(|d| {
            json!({
                "id": d.id,
                "name": d.name,
                "computer": d.computer,
                "here": d.here,
                "newer": d.newer,
            })
        })
        .collect();
    let waiting: Vec<_> = card.waiting.iter().map(|w| [&w.phone, &w.computer]).collect();
    say(&json!({ "email": card.email, "devices": devices, "waiting": waiting }));
    for card in core.machines() {
        say(&json!({ "computer": card.machine.name, "link": format!("{:?}", card.link) }));
    }
}

impl PairListener for Seen {
    fn step(&self, step: PairStep) {
        say(&json!({ "pairing": format!("{step:?}") }));
    }
}

fn say(value: &serde_json::Value) {
    println!("{value}");
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_millis() as u64)
}

/// The machine, once it answers.
async fn connected(seen: &Seen) -> Result<MachineCard, String> {
    let started = Instant::now();
    loop {
        let card = seen.cards.lock().unwrap().first().cloned();
        match card {
            Some(card) if card.link == MachineLink::Connected => return Ok(card),
            Some(card) if card.link == MachineLink::Removed => return Err("removed".into()),
            _ => {}
        }
        if started.elapsed() > Duration::from_secs(20) {
            return Err("the machine doesn't answer".into());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn sessions(card: &MachineCard) {
    for session in &card.sessions {
        say(&told(session));
    }
}

/// What a phone's list of sessions has to go on.
fn told(session: &Session) -> serde_json::Value {
    json!({
        "session": session.id,
        "window": session.window,
        "title": session.title,
        "folder": session.folder,
        "state": format!("{:?}", session.state),
        "kind": format!("{:?}", session.kind),
        "app": session.app,
        "front": session.front,
        "line": session.line,
        "detail": session.detail,
    })
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args).await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(why) => {
            say(&json!({ "error": why }));
            std::process::ExitCode::FAILURE
        }
    }
}

async fn run(args: &[String]) -> Result<(), String> {
    let [folder, command, rest @ ..] = args else {
        return Err("phone <folder> <command> ...".into());
    };
    let folder = PathBuf::from(folder);
    std::fs::create_dir_all(folder.join("keys")).map_err(|e| e.to_string())?;
    let setup = CoreSetup {
        folder: folder.join("core").to_string_lossy().into_owned(),
        phone: std::env::var("PHONE").unwrap_or_else(|_| "Test phone".into()),
        system: "iOS 27.2".into(),
        version: "0.1.0 (1)".into(),
    };
    let core = Core::new(setup, Arc::new(Keys(folder.join("keys")))).map_err(|e| e.to_string())?;
    let seen = Arc::new(Seen::default());
    let _watch = core.watch_machines(seen.clone());
    core.active(true);
    let account = Arc::new(Account::default());
    let _account = core.watch_account(account.clone());
    let result = match command.as_str() {
        "send-code" | "sign-in" | "sign-out" | "delete-account" | "account" | "add-computer"
        | "add-phone" | "wait" | "remove" => signing(&core, &account, &folder, command, rest).await,
        _ => act(&core, &seen, command, rest).await,
    };
    // The connection says goodbye, and what was learned is written down.
    core.active(false);
    tokio::time::sleep(Duration::from_millis(500)).await;
    result
}

async fn signing(
    core: &Arc<Core>,
    account: &Account,
    folder: &std::path::Path,
    command: &str,
    rest: &[String],
) -> Result<(), String> {
    let trouble = |e: Trouble| e.to_string();
    let arg = |at: usize| rest.get(at).cloned().ok_or_else(|| "an argument is missing".to_owned());
    let steps = Arc::new(Steps(Mutex::new(None)));
    let pick = folder.join("pick");
    match command {
        "send-code" => core.send_code(arg(0)?).await.map_err(trouble)?,
        "sign-in" => {
            core.sign_in(arg(0)?, arg(1)?).await.map_err(trouble)?;
        }
        "sign-out" => core.sign_out().await.map_err(trouble)?,
        "delete-account" => core.delete_account().await.map_err(trouble)?,
        "account" => core.refresh_account().await.map_err(trouble)?,
        "remove" => {
            core.refresh_account().await.map_err(trouble)?;
            core.remove_device(arg(0)?).await.map_err(trouble)?;
            tokio::time::sleep(Duration::from_secs(8)).await;
        }
        "add-computer" => {
            core.refresh_account().await.map_err(trouble)?;
            compare(core.add_computer(arg(0)?, steps.clone()), &steps, pick).await?;
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
        "add-phone" => {
            core.refresh_account().await.map_err(trouble)?;
            compare(core.add_phone(arg(0)?, steps.clone()), &steps, pick).await?;
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
        _ => {
            compare(core.wait_to_be_added(steps.clone()), &steps, pick).await?;
            tokio::time::sleep(Duration::from_secs(8)).await;
        }
    }
    // What is told to the listeners comes on their own thread.
    tokio::time::sleep(Duration::from_millis(300)).await;
    account_now(core, account);
    Ok(())
}

async fn act(
    core: &Arc<Core>,
    seen: &Arc<Seen>,
    command: &str,
    rest: &[String],
) -> Result<(), String> {
    let trouble = |e: Trouble| e.to_string();
    let arg = |at: usize| rest.get(at).cloned().ok_or_else(|| "an argument is missing".to_owned());
    if command == "pair" {
        let machine = match core.pair(arg(0)?, seen.clone()).await {
            // The code is no good. Anything else is trouble of another kind.
            Err(Trouble::BadCode { text }) => {
                say(&json!({ "refused": text }));
                return Ok(());
            }
            paired => paired.map_err(trouble)?,
        };
        connected(seen).await?;
        say(&json!({ "paired": machine }));
        return Ok(());
    }
    let card = connected(seen).await?;
    let machine = card.machine.id.clone();
    match command {
        "list" => {
            say(&json!({
                "machine": card.machine.name,
                "version": card.machine.version,
                "windows": card.machine.can_show_windows,
            }));
            sessions(&card);
        }
        "start" => {
            let window = rest.first().is_some_and(|arg| arg == "--window");
            let mut rest = &rest[usize::from(window)..];
            let mut app = None;
            if rest.first().is_some_and(|arg| arg == "--app") {
                app = rest.get(1).cloned();
                rest = &rest[2.min(rest.len())..];
            }
            let folder = rest.first().cloned();
            let asked = Instant::now();
            let session = core.start(machine, app, folder, window).await.map_err(trouble)?;
            say(&json!({ "started": session, "ms": asked.elapsed().as_millis() as u64 }));
        }
        "apps" => {
            tokio::time::sleep(Duration::from_millis(1500)).await;
            for app in connected(seen).await?.apps {
                say(&serde_json::to_value(&app).map_err(|e| e.to_string())?);
            }
        }
        "commands" => {
            let session = arg(0)?;
            tokio::time::sleep(Duration::from_millis(1500)).await;
            let card = connected(seen).await?;
            let found = card.sessions.iter().find(|s| s.id == session).ok_or("no such session")?;
            for command in &found.commands {
                say(&serde_json::to_value(command).map_err(|e| e.to_string())?);
            }
        }
        "run" => {
            let (session, command) = (arg(0)?, arg(1)?);
            let front = card
                .sessions
                .iter()
                .find(|s| s.id == session)
                .map(|s| s.front)
                .ok_or("no such session")?;
            let value = rest.get(2).cloned();
            core.run(machine, session, front, command, value).await.map_err(trouble)?;
            say(&json!({ "ran": true }));
        }
        "answer" => {
            let ask = arg(0)?;
            let answer = match arg(1)?.as_str() {
                "allow" => Answer::Allow { always: None },
                "deny" => Answer::Deny { say: rest.get(2).cloned() },
                // To the first question of the ask, which is what most of them have.
                how @ ("choose" | "write") => {
                    tokio::time::sleep(Duration::from_millis(1500)).await;
                    let asks = connected(seen).await?.asks;
                    let found = asks.iter().find(|one| one.id == ask).ok_or("no such ask")?;
                    let AskWhat::Question { questions } = &found.what else {
                        return Err("that is no question".into());
                    };
                    let question = questions.first().ok_or("no question")?.id.clone();
                    let value = rest.get(2).cloned().ok_or("an argument is missing")?;
                    let (choices, text) = match how {
                        "choose" => (vec![value], None),
                        _ => (Vec::new(), Some(value)),
                    };
                    Answer::Replies { replies: vec![QuestionReply { question, choices, text }] }
                }
                other => return Err(format!("{other} is no answer")),
            };
            core.answer(machine, ask, answer).await.map_err(trouble)?;
            say(&json!({ "answered": true }));
        }
        "asks" => {
            tokio::time::sleep(Duration::from_millis(1500)).await;
            for ask in connected(seen).await?.asks {
                say(&serde_json::to_value(&ask).map_err(|e| e.to_string())?);
            }
        }
        // What the Stop button and the terminal's own keys send: a key, to what is in front now.
        "press" => {
            let session = arg(0)?;
            let front = connected(seen)
                .await?
                .sessions
                .iter()
                .find(|s| s.id == session)
                .map(|s| s.front)
                .ok_or("There is no such session.")?;
            core.press(machine, session, front, vec![arg(1)?]);
            tokio::time::sleep(Duration::from_millis(1500)).await;
            say(&json!({ "pressed": true }));
        }
        "web" => {
            // Holds a port of the computer open here, for something else on this computer to ask.
            let port = arg(0)?.parse().map_err(|_| "port")?;
            let app = core.open_web_app(machine, port).await.map_err(trouble)?;
            say(&json!({ "url": app.url(String::new()) }));
            tokio::time::sleep(Duration::from_secs(20)).await;
        }
        "close" => {
            core.close(machine, arg(0)?).await.map_err(trouble)?;
            say(&json!({ "closed": true }));
        }
        "remove" => {
            core.remove_machine(machine).await.map_err(trouble)?;
            // The machine is told on its own time.
            tokio::time::sleep(Duration::from_secs(3)).await;
            say(&json!({ "removed": true }));
        }
        "say" | "items" => {
            let session = arg(0)?;
            let watch = core.watch_conversation(machine.clone(), session.clone(), seen.clone());
            tokio::time::sleep(Duration::from_millis(1500)).await;
            if command == "say" {
                let front = connected(seen)
                    .await?
                    .sessions
                    .iter()
                    .find(|s| s.id == session)
                    .map(|s| s.front)
                    .ok_or("no such session")?;
                core.say(machine, session, front, arg(1)?, Vec::new(), When::Queue);
                let wait = rest.get(2).and_then(|s| s.parse().ok()).unwrap_or(5);
                tokio::time::sleep(Duration::from_secs(wait)).await;
            }
            for sending in seen.unsent.lock().unwrap().iter() {
                say(&json!({ "unsent": sending }));
            }
            let items = seen.items.lock().unwrap().clone();
            for item in items.iter().rev().take(6).rev() {
                say(&serde_json::to_value(&item.what).map_err(|e| e.to_string())?);
            }
            watch.stop();
        }
        "type" => {
            let screen =
                core.terminal(machine, arg(0)?, TermSize { cols: 100, rows: 32 }, seen.clone());
            tokio::time::sleep(Duration::from_millis(1500)).await;
            // What is there already isn't part of the answer.
            let before = seen.drawn.lock().unwrap().len();
            screen.type_in(format!("{}\r", arg(1)?).into_bytes());
            let wait = rest.get(2).and_then(|s| s.parse().ok()).unwrap_or(3);
            tokio::time::sleep(Duration::from_secs(wait)).await;
            let drawn = seen.drawn.lock().unwrap();
            let new = &drawn[before.min(drawn.len())..];
            say(&json!({ "terminal": String::from_utf8_lossy(new) }));
            screen.stop();
        }
        "stay" => {
            // The app left on one screen, for measuring what that costs.
            let seconds: u64 = arg(0)?.parse().map_err(|_| "seconds")?;
            let screen = arg(1)?;
            let session = rest.get(2).cloned();
            let session = || session.clone().ok_or_else(|| "which session?".to_owned());
            seen.counting.store(true, Ordering::Relaxed);
            let _screen = match screen.as_str() {
                "machines" => (None, None),
                "terminal" => {
                    let size = TermSize { cols: 100, rows: 32 };
                    (Some(core.terminal(machine, session()?, size, seen.clone())), None)
                }
                "items" => (None, Some(core.watch_conversation(machine, session()?, seen.clone()))),
                "away" => {
                    core.active(false);
                    (None, None)
                }
                _ => return Err(format!("there is no screen {screen}")),
            };
            say(&json!({ "at": now(), "staying": screen }));
            let until = Instant::now() + Duration::from_secs(seconds);
            let mut last = None;
            while Instant::now() < until {
                let link = seen.cards.lock().unwrap().first().map(|card| card.link.clone());
                let connected = link == Some(MachineLink::Connected);
                if last != Some(connected) {
                    say(&json!({ "at": now(), "connected": connected }));
                    last = Some(connected);
                }
                // Seldom, so that the measurement is of the core and not of this loop.
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
            say(&json!({
                "at": now(),
                "drawn": seen.bytes.load(Ordering::Relaxed),
                "items": seen.items.lock().unwrap().len(),
            }));
        }
        "drill" => {
            let seconds: u64 = arg(2)?.parse().map_err(|_| "seconds")?;
            drill(core, seen, machine, arg(0)?, arg(1)?, seconds).await;
        }
        "watch" => {
            // Every change of the connection, with its time.
            let seconds: u64 = arg(0)?.parse().map_err(|_| "seconds")?;
            let until = Instant::now() + Duration::from_secs(seconds);
            let mut last = None;
            while Instant::now() < until {
                let link = seen.cards.lock().unwrap().first().map(|card| card.link.clone());
                let connected = link == Some(MachineLink::Connected);
                if last != Some(connected) {
                    say(&json!({ "at": now(), "connected": connected }));
                    last = Some(connected);
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
        "follow" => {
            // Every change of what the list of sessions says, with its time.
            let seconds: u64 = arg(0)?.parse().map_err(|_| "seconds")?;
            let until = Instant::now() + Duration::from_secs(seconds);
            let mut last = std::collections::HashMap::new();
            while Instant::now() < until {
                let card = seen.cards.lock().unwrap().first().cloned();
                let sessions = card.map(|card| card.sessions).unwrap_or_default();
                let now = now() % 1_000_000;
                for session in &sessions {
                    let says = told(session).to_string();
                    if last.insert(session.id.clone(), says.clone()).as_ref() != Some(&says) {
                        println!("{now} {says}");
                    }
                }
                last.retain(|id, _| {
                    let here = sessions.iter().any(|session| session.id == *id);
                    if !here {
                        println!("{now} gone {id}");
                    }
                    here
                });
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
        _ => return Err(format!("there is no command {command}")),
    }
    Ok(())
}
