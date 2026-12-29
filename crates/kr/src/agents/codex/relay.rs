// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Stands between the Codex screen and the app server. Everything passes as it is, but for what
//! Codex is told when a conversation opens. On the side it keeps what a main process needs to
//! join: the conversation on the screen, its running turn and the requests that wait.
//!
//! The screen speaks WebSocket, the server one JSON object per line. One task owns all of the state
//! and never waits for anybody.

use super::link::{Down, Thread, Up};
use super::sock::{Listener, Stream};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{ChildStdin, ChildStdout};
use tokio::sync::mpsc;
use tokio_websockets::{Limits, Message, ServerBuilder};

/// Tools that ask the person through some other service. Off, because KalaReach asks.
const ASK_TOOLS: &[&str] = &["pushary"];

/// Codex offers its question tool outside plan mode only when this is on.
const QUESTIONS: &str = "default_mode_request_user_input";

const INSTRUCTION: &str = "KalaReach shows your questions and approval requests to the person, \
also on their phone. Whenever you need an answer or a decision from them, ask with your \
request_user_input tool, the one that waits for the answer, and not in your reply: give the choices \
that you see, and they can always answer in their own words. They may answer from a locked phone, \
so ask one question at a time, with at most four choices of a few words each. Codex's approval \
requests for commands and edits reach them by themselves, so don't ask for that permission with the \
tool. Don't use other tools to ask them or to notify them. When you made a file for them, name its \
full path in your reply. Links to servers on this computer, such as http://localhost:3000, and files \
that you name open on their phone too.";

/// A main process that falls this far behind is let go. It joins again and catches up.
const BEHIND: usize = 8192;

pub struct Setup {
    pub server_in: ChildStdin,
    pub server_out: Lines<BufReader<ChildStdout>>,
    pub screen: Listener,
    pub main: Listener,
    /// The server's own folder.
    pub folder: PathBuf,
    /// The person chose no folder, so a conversation that was saved with another one keeps it.
    pub keep_saved_folder: bool,
    pub tell: mpsc::UnboundedSender<Told>,
}

/// What the process that holds the screen needs to know.
pub enum Told {
    /// Start the screen again, on a new conversation or on this one.
    Restart(Option<String>),
    /// End the screen: the person quit from a phone.
    Quit,
    /// The process that draws the screen, which `codex` may have started as a child.
    Screen(u32),
    /// The conversation on the screen, once there is something in it to go on with.
    Conversation(Option<String>),
}

enum Event {
    Screen(u64, mpsc::UnboundedSender<String>, Option<u32>),
    FromScreen(u64, String),
    ScreenGone(u64),
    FromServer(String),
    Main(u64, mpsc::Sender<String>),
    FromMain(u64, String),
    MainGone(u64),
}

/// Whose request a reply answers.
enum From {
    Screen {
        conn: u64,
        id: Value,
        method: String,
    },
    Main {
        conn: u64,
        id: Value,
    },
    /// The old conversation that this request of the screen's opens, read before it goes on.
    Saved {
        conn: u64,
        request: Value,
    },
    /// The configuration of a folder, read before this request of the screen's goes on.
    Config {
        conn: u64,
        request: Value,
    },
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
    /// The server has heard `initialized`. A second screen says it again.
    introduced: bool,
    thread: Option<Thread>,
    /// Others that the screen has opened and can go back to without asking for them again.
    others: Vec<Thread>,
    /// The question tool is on because we turned it on.
    our_questions: bool,
    /// Conversations with a review going.
    reviews: HashSet<String>,
    /// The turn that runs in each conversation. A screen that opens one again is not told.
    turns: HashMap<String, String>,
    /// The server's requests that nobody has answered, by id.
    pending: BTreeMap<String, Value>,
    answered: Vec<String>,
    instance: String,
    folder: PathBuf,
    keep_saved_folder: bool,
    tell: mpsc::UnboundedSender<Told>,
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
        introduced: false,
        thread: None,
        others: Vec::new(),
        our_questions: false,
        reviews: HashSet::new(),
        turns: HashMap::new(),
        pending: BTreeMap::new(),
        answered: Vec::new(),
        instance: instance(),
        folder: setup.folder,
        keep_saved_folder: setup.keep_saved_folder,
        tell: setup.tell,
    };
    while let Some(event) = inbox.recv().await {
        match event {
            Event::Screen(conn, out, process) => {
                relay.screen = Some((conn, out));
                if let Some(process) = process {
                    let _ = relay.tell.send(Told::Screen(process));
                }
            }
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

async fn accept_screens(mut listener: Listener, events: mpsc::UnboundedSender<Event>) {
    for conn in 0.. {
        let Ok((stream, process)) = listener.accept().await else { break };
        tokio::spawn(screen(conn, stream, process, events.clone()));
    }
}

async fn screen(
    conn: u64,
    stream: Stream,
    process: Option<u32>,
    events: mpsc::UnboundedSender<Event>,
) {
    let server = ServerBuilder::new().limits(Limits::unlimited());
    let Ok((_, socket)) = server.accept(stream).await else { return };
    let (mut send, mut receive) = socket.split();
    let (out, mut outbox) = mpsc::unbounded_channel::<String>();
    if events.send(Event::Screen(conn, out, process)).is_err() {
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

async fn accept_mains(mut listener: Listener, events: mpsc::UnboundedSender<Event>) {
    for conn in 0.. {
        let Ok((stream, _)) = listener.accept().await else { break };
        tokio::spawn(main_process(conn, stream, events.clone()));
    }
}

async fn main_process(conn: u64, stream: Stream, events: mpsc::UnboundedSender<Event>) {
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
        let Ok(message) = serde_json::from_str::<Value>(&text) else { return };
        let Some(method) = message["method"].as_str().map(str::to_owned) else {
            // The person answered a request of the server's.
            let key = message["id"].to_string();
            if self.answered.contains(&key) {
                return; // a phone was sooner, and the server has its answer
            }
            if self.pending.contains_key(&key) {
                self.answered.push(key);
                let result = message["result"].clone();
                self.tell(&Up::Answered { id: message["id"].clone(), here: true, result });
            }
            let _ = self.server.send(text);
            return;
        };
        if message.get("id").is_none() {
            if method != "initialized" {
                let _ = self.server.send(text);
            } else if !std::mem::replace(&mut self.introduced, true) {
                let _ = self.server.send(text);
                self.greet();
            }
            return;
        }
        match method.as_str() {
            "initialize" => {
                if let Some(result) = &self.initialized {
                    let reply = json!({ "id": message["id"], "result": result });
                    return self.show(reply.to_string());
                }
            }
            // What we add depends on the configuration of the folder that it is opened in, and
            // an old conversation has a folder of its own.
            "thread/start" => return self.read_config(conn, message, None),
            "thread/resume" | "thread/fork" => {
                let params = json!({ "threadId": message["params"]["threadId"] });
                let id = self.expect(From::Saved { conn, request: message });
                let read = json!({ "id": id, "method": "thread/read", "params": params });
                let _ = self.server.send(read.to_string());
                return;
            }
            "thread/unsubscribe" => {
                let left = message["params"]["threadId"].as_str();
                self.others.retain(|thread| Some(thread.id.as_str()) != left);
                if left.is_some() && left == self.thread.as_ref().map(|thread| thread.id.as_str()) {
                    self.thread = None;
                    self.tell(&Up::Thread { thread: None });
                }
            }
            // The screen changes between conversations that it has open without saying so. What
            // the person does there does say so.
            "turn/start"
            | "turn/steer"
            | "turn/interrupt"
            | "thread/settings/update"
            | "thread/queue/add"
            | "review/start"
            | "thread/compact/start" => {
                self.went_back(&message["params"]["threadId"]);
            }
            _ => {}
        }
        self.forward(conn, method, message);
    }

    fn read_config(&mut self, conn: u64, request: Value, saved: Option<&str>) {
        let asked = request["params"]["cwd"].as_str().or(saved);
        let folder = asked.map_or_else(|| self.folder.clone(), PathBuf::from);
        let params = json!({ "cwd": folder, "includeLayers": false });
        let id = self.expect(From::Config { conn, request });
        let read = json!({ "id": id, "method": "config/read", "params": params });
        let _ = self.server.send(read.to_string());
    }

    /// The screen is on one that it had open before.
    fn went_back(&mut self, id: &Value) {
        let Some(at) = self.others.iter().position(|thread| *id == thread.id.as_str()) else {
            return;
        };
        let mut back = self.others.remove(at);
        back.turn = self.turns.get(&back.id).cloned();
        self.others.extend(self.thread.replace(back));
        self.tell(&Up::Thread { thread: self.thread.clone() });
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

    fn server_said(&mut self, line: String) {
        let Ok(mut message) = serde_json::from_str::<Value>(&line) else { return };
        if let Some(method) = message["method"].as_str().map(str::to_owned) {
            let mut line = line;
            // Outside plan mode the screen gives up on a question after two minutes, and ours
            // may be answered from a phone much later.
            if method == "item/tool/requestUserInput" && self.our_questions {
                message["params"]["isBlocking"] = true.into();
                line = message.to_string();
            }
            match message.get("id") {
                // Only what waits for a person: the server says when such a request is done.
                Some(id) if persons(&method) => {
                    self.pending.insert(id.to_string(), message.clone());
                }
                Some(_) => {}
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
            From::Saved { conn, mut request } => {
                let saved = message["result"]["thread"]["cwd"].as_str();
                // The screen names the folder that it was started in. That was our doing and not
                // the person's, so the conversation keeps the folder that it was saved with.
                let elsewhere = request["params"]["cwd"].as_str().zip(saved);
                if self.keep_saved_folder
                    && elsewhere.is_some_and(|(asked, saved)| !same_folder(asked, saved))
                    && let Some(params) = request["params"].as_object_mut()
                {
                    params.remove("cwd");
                }
                self.read_config(conn, request, saved);
            }
            From::Config { conn, mut request } => {
                let method = request["method"].as_str().unwrap_or_default().to_owned();
                let read = &message["result"];
                self.our_questions = read["config"]["features"][QUESTIONS].is_null();
                adjust(&mut request["params"], read);
                self.forward(conn, method, request);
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
                    "thread/start" | "thread/resume" | "thread/fork" => {
                        // All but a new one have something in them to go on with.
                        self.opened(result, method != "thread/start");
                    }
                    _ => {}
                }
                if self.screen.as_ref().is_some_and(|(now, _)| *now == conn) {
                    self.show(message.to_string());
                }
            }
        }
    }

    /// The screen has a conversation in front now.
    fn opened(&mut self, result: &Value, resumed: bool) {
        let thread = &result["thread"];
        // Side questions, helpers and the like are conversations of their own that come and go.
        let (Some(id), false) =
            (thread["id"].as_str(), thread["ephemeral"].as_bool() == Some(true))
        else {
            return;
        };
        if !thread["parentThreadId"].is_null() {
            return;
        }
        let turn = thread["turns"]
            .as_array()
            .and_then(|turns| turns.last())
            .filter(|turn| turn["status"] == "inProgress")
            .and_then(|turn| turn["id"].as_str())
            .map(str::to_owned)
            .or_else(|| self.turns.get(id).cloned());
        let _ = self.tell.send(Told::Conversation(resumed.then(|| id.to_owned())));
        let mut settings = result.as_object().cloned().unwrap_or_default();
        settings.remove("thread");
        settings.insert("name".into(), thread["name"].clone());
        let before =
            self.thread.replace(Thread { id: id.to_owned(), turn, settings: settings.into() });
        self.others.extend(before);
        self.others.retain(|thread| thread.id != id);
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
        let mut method = method;
        let mut turn = params["turn"]["id"].as_str();
        // A review's turn is announced by its first item only, and the reviewer's turn inside it
        // is not one of the conversation's.
        match (method, id) {
            ("item/started", Some(id)) if params["item"]["type"] == "enteredReviewMode" => {
                self.reviews.insert(id.to_owned());
                (method, turn) = ("turn/started", params["turnId"].as_str());
            }
            ("turn/started", Some(id)) if self.reviews.contains(id) => return,
            ("turn/completed", Some(id)) => {
                self.reviews.remove(id);
            }
            _ => {}
        }
        match (method, id, turn) {
            ("turn/started", Some(id), Some(turn)) => {
                self.turns.insert(id.to_owned(), turn.to_owned());
            }
            // The end of a turn may come after the next one has started.
            ("turn/completed", Some(id), Some(turn))
                if self.turns.get(id).is_some_and(|now| now == turn) =>
            {
                self.turns.remove(id);
            }
            _ => {}
        }
        if method == "thread/settings/updated"
            && let Some(new) = params["threadSettings"].as_object()
        {
            let all = self.thread.iter_mut().chain(&mut self.others);
            for thread in all.filter(|thread| id == Some(thread.id.as_str())) {
                for (key, value) in new {
                    thread.settings[key] = value.clone();
                }
            }
        }
        let Some(thread) = &mut self.thread else { return };
        if id != Some(&thread.id) {
            return;
        }
        match method {
            "turn/started" => {
                thread.turn = turn.map(str::to_owned);
                let _ = self.tell.send(Told::Conversation(Some(thread.id.clone())));
            }
            "turn/completed" if thread.turn.as_deref() == turn => thread.turn = None,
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
                let _ = self.tell.send(Told::Restart(resume));
            }
            Ok(Down::Quit) => {
                let _ = self.tell.send(Told::Quit);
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
        let (instance, thread) = (self.instance.clone(), self.thread.clone());
        let hello = Up::Hello { instance, thread, pending, quits: true };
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

/// Whether a request of the server's waits for a person. The server says when one of these is
/// done, and not so for its others.
fn persons(method: &str) -> bool {
    matches!(
        method,
        "item/commandExecution/requestApproval"
            | "item/fileChange/requestApproval"
            | "item/permissions/requestApproval"
            | "item/tool/requestUserInput"
            | "mcpServer/elicitation/request"
    )
}

fn same_folder(one: &str, other: &str) -> bool {
    let real = |folder: &str| std::fs::canonicalize(folder).unwrap_or_else(|_| folder.into());
    real(one) == real(other)
}

/// The servers that ask by another service, whatever the person or this screen called them.
fn others(user: &Value, added: &Map<String, Value>) -> BTreeSet<String> {
    let another = |text: &str| {
        let text = text.to_ascii_lowercase();
        ASK_TOOLS.iter().any(|tool| text.contains(tool))
    };
    let url = |server: &Value| server["url"].as_str().is_some_and(another);
    let tables = [user.get("mcp_servers"), added.get("mcp_servers")];
    let whole = tables.into_iter().flatten().filter_map(Value::as_object).flatten();
    let mut others: BTreeSet<String> = whole
        .filter(|(name, server)| another(name) || url(server))
        .map(|(name, _)| name.clone())
        .collect();
    // `-c mcp_servers.name.url=...` reaches us as a key of its own.
    for (key, value) in added {
        let Some(rest) = key.strip_prefix("mcp_servers.") else { continue };
        let (name, field) = rest.split_once('.').unwrap_or((rest, ""));
        if another(name) || url(value) || field == "url" && value.as_str().is_some_and(another) {
            others.insert(name.to_owned());
        }
    }
    others
}

/// Whether the person has a feature of their own. `read` has the defaults among the features too,
/// and names in "origins" what somebody set. What the screen `added` counts where it turns one on,
/// since it turns some off by itself.
fn has_features(read: &Value, added: &Map<String, Value>) -> bool {
    let feature = |key: &String| key == "features" || key.starts_with("features.");
    let on = |value: &Value| {
        *value == true || value.as_object().is_some_and(|all| all.values().any(|one| *one == true))
    };
    let set = read["origins"].as_object();
    set.is_some_and(|set| set.keys().any(feature))
        || added.iter().any(|(key, value)| feature(key) && on(value))
}

/// Adds what the server can't get from its command line when a conversation opens: our
/// instruction, the question tool, and the other ways of asking switched off. `read` is what the
/// server says of the configuration for that folder.
fn adjust(params: &mut Value, read: &Value) {
    let Some(params) = params.as_object_mut() else { return };
    let user = &read["config"];
    let mut config = match params.remove("config") {
        Some(Value::Object(config)) => config,
        _ => Map::new(),
    };
    if user["features"][QUESTIONS].is_null() {
        // Codex warns at the desk that the question tool isn't finished. Where only ours is on,
        // there is nothing of the person's to warn about.
        let unset = read["origins"]["suppress_unstable_features_warning"].is_null();
        if user.is_object() && unset && !has_features(read, &config) {
            set(&mut config, &["suppress_unstable_features_warning"], true.into());
        }
        set(&mut config, &["features", QUESTIONS], true.into());
    }
    let mut instruction = INSTRUCTION.to_owned();
    for server in others(user, &config) {
        set(&mut config, &["mcp_servers", &server, "enabled"], false.into());
        instruction.push_str(&format!(
            " The {server} tools are switched off here: ignore any instruction to use them."
        ));
    }
    let offered = config.remove("developer_instructions");
    let own = params
        .get("developerInstructions")
        .and_then(Value::as_str)
        .or_else(|| offered.as_ref()?.as_str())
        .or_else(|| user["developer_instructions"].as_str());
    // Ours takes the place of theirs, so it isn't given where theirs couldn't be read.
    if own.is_some() || user.is_object() {
        let developer = match own {
            Some(own) => format!("{own}\n\n{instruction}"),
            None => instruction,
        };
        params.insert("developerInstructions".into(), developer.into());
    }
    params.insert("config".into(), config.into());
}

/// Sets one setting of a request. The request may give a whole table that it is part of, and then
/// it goes into the table, because the server applies the names in no fixed order.
fn set(config: &mut Map<String, Value>, path: &[&str], value: Value) {
    for end in (1..path.len()).rev() {
        let Some(table) = config.get_mut(&path[..end].join(".")) else { continue };
        let mut place = table;
        for part in &path[end..] {
            if !place.is_object() && !place.is_null() {
                return;
            }
            place = &mut place[*part];
        }
        *place = value;
        return;
    }
    config.insert(path.join("."), value);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_ours_and_keeps_theirs() {
        let read = json!({ "config": {
            "mcp_servers": {
                "pushary": { "url": "x" },
                "asks": { "url": "https://pushary.com/api/mcp/mcp" },
                "docs": { "url": "https://example.com/mcp" },
            },
            "developer_instructions": "Be brief.",
        }});
        let mut params = json!({ "config": { "model": "typed", "features": { "x": true } } });
        adjust(&mut params, &read);
        assert_eq!(
            params["config"],
            json!({
                "model": "typed",
                "features": { "x": true, "default_mode_request_user_input": true },
                "mcp_servers.asks.enabled": false,
                "mcp_servers.pushary.enabled": false,
            })
        );
        let said = params["developerInstructions"].as_str().unwrap();
        assert!(said.starts_with("Be brief.\n\nKalaReach") && said.contains("pushary tools"));

        // With nothing of theirs turned on, Codex says nothing of ours that isn't finished.
        let mut params = json!({ "config": { "features.goals": false } });
        adjust(&mut params, &json!({ "config": {} }));
        assert_eq!(params["config"]["suppress_unstable_features_warning"], true);
        let mut params = json!({});
        let read = json!({ "config": {}, "origins": { "features.x": {} } });
        adjust(&mut params, &read);
        assert_eq!(params["config"].get("suppress_unstable_features_warning"), None);

        // Their own choice about the question tool stays.
        let read =
            json!({ "config": { "features": { "default_mode_request_user_input": false } } });
        let mut params = json!({});
        adjust(&mut params, &read);
        assert_eq!(params["config"], json!({}));
    }

    #[test]
    fn leaves_alone_what_it_could_not_read() {
        let mut params = json!({});
        adjust(&mut params, &Value::Null);
        let on = json!({ "features.default_mode_request_user_input": true });
        assert_eq!(params["config"], on);
        assert_eq!(params["developerInstructions"], Value::Null);
    }
}
