// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Stands between the Codex screen and the app server. Everything passes as it is, but for what
//! Codex is told when a conversation opens. On the side it keeps what a main process needs to
//! join: the conversation on the screen, its running turn and the requests that wait.
//!
//! The screen speaks WebSocket, the server one JSON object per line. One task owns all of the state
//! and never waits for anybody.

use super::link::{Down, Thread, Up};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::net::{UnixListener, UnixStream};
use tokio::process::{ChildStdin, ChildStdout};
use tokio::sync::mpsc;
use tokio_websockets::{Limits, Message, ServerBuilder};

/// Tools that ask the person through some other service. Off, because KalaReach asks.
const ASK_TOOLS: &[&str] = &["pushary"];

const INSTRUCTION: &str = "KalaReach shows your questions and approval requests to the person, \
also on their phone. When you need something from them, use your own question tool or ask in your \
reply, and say whether you want one choice, several, or their own words. Don't use other tools to \
ask them or to notify them.";

/// A main process that falls this far behind is let go. It joins again and catches up.
const BEHIND: usize = 8192;

pub struct Setup {
    pub server_in: ChildStdin,
    pub server_out: Lines<BufReader<ChildStdout>>,
    pub screen: UnixListener,
    pub main: UnixListener,
    /// The settings of the person's profile, which the server can't be given on its command line.
    pub profile: Map<String, Value>,
    pub folder: PathBuf,
    pub restarts: mpsc::UnboundedSender<Option<String>>,
    /// Set once a screen has come.
    pub seen: Arc<AtomicBool>,
}

enum Event {
    Screen(u64, mpsc::UnboundedSender<String>),
    FromScreen(u64, String),
    ScreenGone(u64),
    FromServer(String),
    Main(u64, mpsc::Sender<String>),
    FromMain(u64, String),
    MainGone(u64),
}

/// Whose request a reply answers.
enum From {
    Screen { conn: u64, id: Value, method: String },
    Main { conn: u64, id: Value },
    Config,
}

struct Relay {
    server: mpsc::UnboundedSender<String>,
    screen: Option<(u64, mpsc::UnboundedSender<String>)>,
    main: Option<(u64, mpsc::Sender<String>)>,
    /// The main process has had its `Hello`.
    greeted: bool,
    /// Requests that are with the server, by the id that it knows.
    waiting: HashMap<String, From>,
    next: u64,
    /// The server's answer to `initialize`, once the screen has asked. A second screen gets it
    /// again, because the server takes it only once.
    initialized: Option<Value>,
    /// What the person's configuration says, once read.
    config: Option<Value>,
    /// Conversations that the screen wants to open before we know the configuration.
    held: Vec<(u64, Value)>,
    thread: Option<Thread>,
    /// The turn that runs in each conversation. A screen that opens one again is not told.
    turns: HashMap<String, String>,
    /// The server's requests that nobody has answered, by id.
    pending: BTreeMap<String, Value>,
    answered: Vec<String>,
    instance: String,
    profile: Map<String, Value>,
    folder: PathBuf,
    restarts: mpsc::UnboundedSender<Option<String>>,
    seen: Arc<AtomicBool>,
}

/// Runs until the server goes away.
pub async fn run(setup: Setup) {
    let (events, mut inbox) = mpsc::unbounded_channel();
    let (server, mut to_server) = mpsc::unbounded_channel::<String>();
    let mut server_in = setup.server_in;
    let writer = tokio::spawn(async move {
        while let Some(mut line) = to_server.recv().await {
            line.push('\n');
            if server_in.write_all(line.as_bytes()).await.is_err() {
                break;
            }
        }
    });
    let mut server_out = setup.server_out;
    let from_server = events.clone();
    let reader = tokio::spawn(async move {
        while let Ok(Some(line)) = server_out.next_line().await {
            if from_server.send(Event::FromServer(line)).is_err() {
                break;
            }
        }
    });
    let screens = tokio::spawn(accept_screens(setup.screen, events.clone()));
    let mains = tokio::spawn(accept_mains(setup.main, events));
    // Dropping the handles with this task closes the server's input, which ends the server.
    let _tasks = Tasks([writer, reader, screens, mains]);

    let mut relay = Relay {
        server,
        screen: None,
        main: None,
        greeted: false,
        waiting: HashMap::new(),
        next: 0,
        initialized: None,
        config: None,
        held: Vec::new(),
        thread: None,
        turns: HashMap::new(),
        pending: BTreeMap::new(),
        answered: Vec::new(),
        instance: instance(),
        profile: setup.profile,
        folder: setup.folder,
        restarts: setup.restarts,
        seen: setup.seen,
    };
    while let Some(event) = inbox.recv().await {
        match event {
            Event::Screen(conn, out) => relay.screen = Some((conn, out)),
            Event::FromScreen(conn, text) => relay.screen_said(conn, text),
            Event::ScreenGone(conn) => {
                if relay.screen.as_ref().is_some_and(|(now, _)| *now == conn) {
                    relay.screen = None;
                }
            }
            Event::FromServer(line) => relay.server_said(line),
            Event::Main(conn, out) => {
                relay.main = Some((conn, out));
                relay.greeted = false;
                relay.greet();
            }
            Event::FromMain(conn, line) => relay.main_said(conn, &line),
            Event::MainGone(conn) => {
                if relay.main.as_ref().is_some_and(|(now, _)| *now == conn) {
                    relay.main = None;
                }
            }
        }
    }
}

struct Tasks<const N: usize>([tokio::task::JoinHandle<()>; N]);

impl<const N: usize> Drop for Tasks<N> {
    fn drop(&mut self) {
        self.0.iter().for_each(tokio::task::JoinHandle::abort);
    }
}

fn instance() -> String {
    let now =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    format!("{:x}{:x}", now.as_nanos(), std::process::id())
}

async fn accept_screens(listener: UnixListener, events: mpsc::UnboundedSender<Event>) {
    for conn in 0.. {
        let Ok((stream, _)) = listener.accept().await else { break };
        tokio::spawn(screen(conn, stream, events.clone()));
    }
}

async fn screen(conn: u64, stream: UnixStream, events: mpsc::UnboundedSender<Event>) {
    let server = ServerBuilder::new().limits(Limits::unlimited());
    let Ok((_, socket)) = server.accept(stream).await else { return };
    let (mut send, mut receive) = socket.split();
    let (out, mut outbox) = mpsc::unbounded_channel::<String>();
    if events.send(Event::Screen(conn, out)).is_err() {
        return;
    }
    let writer = tokio::spawn(async move {
        while let Some(text) = outbox.recv().await {
            if send.send(Message::text(text)).await.is_err() {
                break;
            }
        }
    });
    while let Some(Ok(message)) = receive.next().await {
        if let Some(text) = message.as_text()
            && events.send(Event::FromScreen(conn, text.to_owned())).is_err()
        {
            break;
        }
    }
    let _ = events.send(Event::ScreenGone(conn));
    writer.abort();
}

async fn accept_mains(listener: UnixListener, events: mpsc::UnboundedSender<Event>) {
    for conn in 0.. {
        let Ok((stream, _)) = listener.accept().await else { break };
        tokio::spawn(main_process(conn, stream, events.clone()));
    }
}

async fn main_process(conn: u64, stream: UnixStream, events: mpsc::UnboundedSender<Event>) {
    let (read, mut write) = stream.into_split();
    let (out, mut outbox) = mpsc::channel::<String>(BEHIND);
    if events.send(Event::Main(conn, out)).is_err() {
        return;
    }
    let writing = async move {
        while let Some(mut line) = outbox.recv().await {
            line.push('\n');
            if write.write_all(line.as_bytes()).await.is_err() {
                break;
            }
        }
    };
    let mut lines = BufReader::new(read).lines();
    let reading = async {
        while let Ok(Some(line)) = lines.next_line().await {
            if events.send(Event::FromMain(conn, line)).is_err() {
                break;
            }
        }
    };
    // Either end closes the connection, so a main process that we let go finds out.
    tokio::select! {
        () = writing => {}
        () = reading => {}
    }
    let _ = events.send(Event::MainGone(conn));
}

impl Relay {
    fn screen_said(&mut self, conn: u64, text: String) {
        let Ok(mut message) = serde_json::from_str::<Value>(&text) else { return };
        let Some(method) = message["method"].as_str().map(str::to_owned) else {
            // The person answered a request of the server's.
            let key = message["id"].to_string();
            if self.pending.contains_key(&key) && !self.answered.contains(&key) {
                self.answered.push(key);
                let result = message["result"].clone();
                self.tell(&Up::Answered { id: message["id"].clone(), here: true, result });
            }
            let _ = self.server.send(text);
            return;
        };
        if message.get("id").is_none() {
            if method == "initialized" {
                if self.config.is_some() {
                    return; // a second screen: the server has heard this
                }
                let _ = self.server.send(text);
                self.read_config();
                self.greet();
            } else {
                let _ = self.server.send(text);
            }
            return;
        }
        match method.as_str() {
            "initialize" => {
                self.seen.store(true, Ordering::Relaxed);
                if let Some(result) = &self.initialized {
                    let reply = json!({ "id": message["id"], "result": result });
                    return self.show(reply.to_string());
                }
            }
            "thread/start" | "thread/resume" | "thread/fork" => {
                if self.config.is_none() {
                    self.held.push((conn, message));
                    return;
                }
                adjust(&mut message["params"], &self.profile, &self.config);
            }
            "thread/unsubscribe" => {
                let left = message["params"]["threadId"].as_str();
                if left.is_some() && left == self.thread.as_ref().map(|thread| thread.id.as_str()) {
                    self.thread = None;
                    self.tell(&Up::Thread { thread: None });
                }
            }
            _ => {}
        }
        self.forward(conn, method, message);
    }

    /// Sends a request of the screen's to the server under an id of our own.
    fn forward(&mut self, conn: u64, method: String, mut message: Value) {
        let id = message["id"].clone();
        message["id"] = self.expect(From::Screen { conn, id, method });
        let _ = self.server.send(message.to_string());
    }

    fn expect(&mut self, from: From) -> Value {
        self.next += 1;
        let id = format!("kr-{}", self.next);
        self.waiting.insert(id.clone(), from);
        Value::String(id)
    }

    fn read_config(&mut self) {
        let id = self.expect(From::Config);
        let params = json!({ "cwd": self.folder, "includeLayers": false });
        let request = json!({ "id": id, "method": "config/read", "params": params });
        let _ = self.server.send(request.to_string());
    }

    fn server_said(&mut self, line: String) {
        let Ok(mut message) = serde_json::from_str::<Value>(&line) else { return };
        if let Some(method) = message["method"].as_str().map(str::to_owned) {
            match message.get("id") {
                Some(id) => {
                    self.pending.insert(id.to_string(), message.clone());
                }
                None => self.notice(&method, &message["params"]),
            }
            self.show(line);
            self.tell(&Up::Server { message });
            return;
        }
        let Some(from) = message["id"].as_str().and_then(|id| self.waiting.remove(id)) else {
            return;
        };
        match from {
            From::Config => {
                self.config = Some(message["result"]["config"].take());
                for (conn, mut held) in std::mem::take(&mut self.held) {
                    let method = held["method"].as_str().unwrap_or_default().to_owned();
                    adjust(&mut held["params"], &self.profile, &self.config);
                    self.forward(conn, method, held);
                }
            }
            From::Main { conn, id } => {
                message["id"] = id;
                if self.main.as_ref().is_some_and(|(now, _)| *now == conn) {
                    self.tell(&Up::Reply { message });
                }
            }
            From::Screen { conn, id, method } => {
                message["id"] = id;
                let result = &message["result"];
                match method.as_str() {
                    "initialize" if result.is_object() => self.initialized = Some(result.clone()),
                    "thread/start" | "thread/resume" | "thread/fork" => self.opened(result),
                    _ => {}
                }
                if self.screen.as_ref().is_some_and(|(now, _)| *now == conn) {
                    self.show(message.to_string());
                    // A screen that opened a conversation again must see what still waits.
                    if method == "thread/resume" {
                        for request in self.pending.values().cloned().collect::<Vec<_>>() {
                            self.show(request.to_string());
                        }
                    }
                }
            }
        }
    }

    /// The screen has a conversation in front now.
    fn opened(&mut self, result: &Value) {
        let thread = &result["thread"];
        // Side questions and the like are conversations of their own that come and go.
        let (Some(id), false) =
            (thread["id"].as_str(), thread["ephemeral"].as_bool() == Some(true))
        else {
            return;
        };
        let turn = thread["turns"]
            .as_array()
            .and_then(|turns| turns.last())
            .filter(|turn| turn["status"] == "inProgress")
            .and_then(|turn| turn["id"].as_str())
            .map(str::to_owned)
            .or_else(|| self.turns.get(id).cloned());
        let mut settings = result.as_object().cloned().unwrap_or_default();
        settings.remove("thread");
        settings.insert("name".into(), thread["name"].clone());
        self.thread = Some(Thread { id: id.to_owned(), turn, settings: settings.into() });
        self.tell(&Up::Thread { thread: self.thread.clone() });
    }

    /// Keeps up with the conversation on the screen.
    fn notice(&mut self, method: &str, params: &Value) {
        if method == "serverRequest/resolved" {
            let key = params["requestId"].to_string();
            self.pending.remove(&key);
            self.answered.retain(|answered| answered != &key);
            return;
        }
        let id = params["threadId"].as_str();
        match (method, id, params["turn"]["id"].as_str()) {
            ("turn/started", Some(id), Some(turn)) => {
                self.turns.insert(id.to_owned(), turn.to_owned());
            }
            ("turn/completed", Some(id), _) => {
                self.turns.remove(id);
            }
            _ => {}
        }
        let Some(thread) = &mut self.thread else { return };
        if id != Some(&thread.id) {
            return;
        }
        match method {
            "turn/started" => thread.turn = params["turn"]["id"].as_str().map(str::to_owned),
            "turn/completed" => thread.turn = None,
            "thread/settings/updated" => {
                if let Some(new) = params["threadSettings"].as_object() {
                    for (key, value) in new {
                        thread.settings[key] = value.clone();
                    }
                }
            }
            _ => {}
        }
    }

    fn main_said(&mut self, conn: u64, line: &str) {
        match serde_json::from_str::<Down>(line) {
            Ok(Down::Call { mut message }) => {
                let id = message["id"].clone();
                if self.initialized.is_none() {
                    let error = json!({ "message": "Codex is still starting." });
                    return self.tell(&Up::Reply { message: json!({ "id": id, "error": error }) });
                }
                message["id"] = self.expect(From::Main { conn, id });
                let _ = self.server.send(message.to_string());
            }
            Ok(Down::Answer { id, result }) => {
                // Never an error and never twice: the server takes the first reply to a request,
                // and an error would end it for the screen too.
                let key = id.to_string();
                if self.pending.contains_key(&key) && !self.answered.contains(&key) {
                    self.answered.push(key);
                    let reply = json!({ "id": id, "result": result });
                    let _ = self.server.send(reply.to_string());
                    self.tell(&Up::Answered { id, here: false, result });
                }
            }
            Ok(Down::Restart { resume }) => {
                let _ = self.restarts.send(resume);
            }
            Ok(Down::Unknown) | Err(_) => {}
        }
    }

    fn greet(&mut self) {
        if self.initialized.is_none() || self.greeted || self.main.is_none() {
            return;
        }
        self.greeted = true;
        let pending = self
            .pending
            .iter()
            .filter(|(key, _)| !self.answered.contains(key))
            .map(|(_, request)| request.clone())
            .collect();
        let hello =
            Up::Hello { instance: self.instance.clone(), thread: self.thread.clone(), pending };
        self.tell(&hello);
    }

    fn show(&mut self, text: String) {
        if let Some((_, screen)) = &self.screen {
            let _ = screen.send(text);
        }
    }

    fn tell(&mut self, what: &Up) {
        let Some((_, main)) = &self.main else { return };
        // Nothing before the hello, which has all that came before it.
        if !self.greeted && !matches!(what, Up::Reply { .. }) {
            return;
        }
        let Ok(line) = serde_json::to_string(what) else { return };
        if main.try_send(line).is_err() {
            self.main = None;
        }
    }
}

/// Adds what the server can't get from its command line when a conversation opens: the person's
/// profile, our instruction, and the other ways of asking switched off. `user` is what the server
/// read of their configuration.
fn adjust(params: &mut Value, profile: &Map<String, Value>, user: &Option<Value>) {
    if !params.is_object() {
        return;
    }
    let user = user.clone().unwrap_or_default();
    // Codex reads "a.b" as "b" inside "a". As objects, the server merges them with what is there
    // and none of them replaces another.
    let mut config = Value::Object(Map::new());
    for (key, value) in params["config"].as_object().into_iter().flatten() {
        let mut place = &mut config;
        for part in key.split('.') {
            if !place.is_object() && !place.is_null() {
                *place = Value::Null;
            }
            place = &mut place[part];
        }
        *place = value.clone();
    }
    // What the person typed beats their profile.
    for (key, value) in profile {
        fill(&mut config[key], value);
    }
    let mut instruction = INSTRUCTION.to_owned();
    for tool in ASK_TOOLS {
        if user["mcp_servers"][tool].is_null() && config["mcp_servers"][tool].is_null() {
            continue;
        }
        config["mcp_servers"][tool]["enabled"] = false.into();
        instruction.push_str(&format!(
            " The {tool} tools are switched off here: ignore any instruction to use them."
        ));
    }
    let own = params["developerInstructions"]
        .as_str()
        .or_else(|| config["developer_instructions"].as_str())
        .or_else(|| user["developer_instructions"].as_str());
    let developer = match own {
        Some(own) => format!("{own}\n\n{instruction}"),
        None => instruction,
    };
    if let Some(config) = config.as_object_mut() {
        config.remove("developer_instructions");
    }
    params["developerInstructions"] = developer.into();
    params["config"] = config;
}

/// Puts into `value` what it lacks of `defaults`.
fn fill(value: &mut Value, defaults: &Value) {
    match (value, defaults) {
        (value @ Value::Null, _) => *value = defaults.clone(),
        (Value::Object(value), Value::Object(defaults)) => {
            for (key, default) in defaults {
                fill(value.entry(key.clone()).or_insert(Value::Null), default);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_ours_and_keeps_theirs() {
        let user = json!({ "mcp_servers": { "pushary": { "url": "x" } }, "developer_instructions": "Be brief." });
        let profile = json!({ "model": "p", "mcp_servers": { "docs": { "url": "y" } } });
        let mut params = json!({ "config": { "model": "typed", "features.x": true } });
        adjust(&mut params, profile.as_object().unwrap(), &Some(user));
        assert_eq!(
            params["config"],
            json!({
                "model": "typed",
                "features": { "x": true },
                "mcp_servers": { "docs": { "url": "y" }, "pushary": { "enabled": false } },
            })
        );
        let said = params["developerInstructions"].as_str().unwrap();
        assert!(said.starts_with("Be brief.\n\nKalaReach") && said.contains("pushary tools"));
    }

    #[test]
    fn leaves_an_unknown_asking_tool_alone() {
        let mut params = json!({});
        adjust(&mut params, &Map::new(), &None);
        assert_eq!(params["config"], json!({}));
        assert!(!params["developerInstructions"].as_str().unwrap().contains("pushary"));
    }
}
