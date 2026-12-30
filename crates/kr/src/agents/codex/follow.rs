// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Follows one `kr codex`: what its server says becomes the conversation, the state, the asks and
//! the palette of the session.

use super::held;
use super::link::{Down, Thread, Up};
use super::palette::{self, Catalog};
use super::sandbox::{self, Missing};
use super::shared::{Seen, Shared};
use super::waiting::{self, Answered, For, Waiting};
use super::{asks, items, menus};
use crate::agents::claude::links::{self, Links};
use crate::agents::looks::Looks;
use crate::agents::made;
use crate::agents::terminal_card::TerminalCard;
use crate::hub::{Cx, now, older_elsewhere};
use crate::system;
use crate::term::key_bytes;
use kr_wire::{AskWhat, SessionState, TodoEntry, TodoState, What};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio::time::{Instant, sleep, sleep_until, timeout, timeout_at};

/// How often text that is being written reaches the phones.
const FLUSH: Duration = Duration::from_millis(150);
/// How many items of an earlier conversation are shown: as far as a phone can scroll back.
const HISTORY: usize = 1000;
/// How long the reading of them may take. What has come by then is shown.
const READING: Duration = Duration::from_secs(10);
/// The most items that the server gives at once.
const PAGE: usize = 100;
/// The most web apps that one terminal is watched for.
const LINKS: usize = 32;
/// The most of a command's output that is kept.
const OUTPUT: usize = 256 * 1024;
const PLAN: &str = "plan";

/// What the module's own tasks bring back.
enum News {
    History {
        thread: String,
        items: Vec<Value>,
        made: Vec<MadeBack>,
        /// There are older ones, which weren't read.
        more: bool,
    },
    Sandbox {
        thread: String,
        missing: Option<Missing>,
    },
    Catalog(Catalog),
    Link {
        port: u16,
        url: String,
        up: bool,
    },
    /// What listened before a command, and what listens now.
    PortsBefore(BTreeSet<u16>),
    Ports(BTreeSet<u16>),
}

/// What one turn has written, run and shown, as far as its files go.
#[derive(Default)]
struct Files {
    /// When it was seen to begin, in milliseconds, or 0 where it wasn't.
    since: u64,
    reply: String,
    named: Vec<made::Named>,
    /// When each item began that isn't over, by its id.
    began: HashMap<String, u64>,
    shown: Vec<PathBuf>,
}

struct Follow {
    cx: Cx,
    shared: Arc<Shared>,
    instance: String,
    /// The conversation that is shown.
    thread: Option<String>,
    /// Another conversation was shown before, so the next one starts with a note.
    switched: bool,
    /// A review runs. Its reviewer works in a turn of its own inside the conversation's.
    reviewing: bool,
    note: bool,
    folder: String,
    since: Option<u64>,
    /// When the turn before was over: what was written by then is not this turn's.
    over: SystemTime,
    ended: SessionState,
    state: Option<SessionState>,
    /// What Codex said last, for the line of a finished turn.
    words: String,
    /// What each turn under way has written, run and shown, for the files that it makes. By the
    /// turn, because the end of one may come after the next one has begun.
    turns: BTreeMap<String, Files>,
    /// The plan that the turn made, if it made one.
    plan: Option<String>,
    limits: Value,
    /// The card about the sandbox on Windows was shown.
    sandbox_asked: bool,
    /// Items that are still going on.
    going: HashMap<String, Value>,
    dirty: HashSet<String>,
    flush: Option<Instant>,
    /// Requests that only the screen at the desk can answer, by their ids, and what each asks.
    desk: BTreeMap<String, String>,
    card: TerminalCard,
    /// "Skip" was lit on the offer to update, and it was said that Codex updates itself.
    skip_lit: bool,
    said_updating: bool,
    /// The server's messages that wait until the history is in.
    loading: Option<Vec<Value>>,
    catalog: Catalog,
    /// The addresses that Codex or its commands named, by port.
    links: HashMap<u16, String>,
    /// The group of `kr codex`, under which everything that Codex runs is.
    group: u32,
    ports: Links,
    /// The asks that are open, by what they are for.
    asks: HashMap<String, mpsc::UnboundedSender<Answered>>,
    /// Questions asked in passing that the turn before left open.
    left_open: Vec<String>,
    waiting: JoinSet<String>,
    tasks: JoinSet<()>,
    news: mpsc::UnboundedSender<News>,
}

pub async fn follow(cx: Cx, group: u32, shared: Arc<Shared>) {
    let (news, mut inbox) = mpsc::unbounded_channel();
    let mut follow = Follow {
        cx,
        shared,
        instance: String::new(),
        thread: None,
        switched: false,
        reviewing: false,
        note: false,
        folder: String::new(),
        since: None,
        over: UNIX_EPOCH,
        ended: SessionState::Idle,
        state: None,
        words: String::new(),
        turns: BTreeMap::new(),
        plan: None,
        limits: Value::Null,
        sandbox_asked: false,
        going: HashMap::new(),
        dirty: HashSet::new(),
        flush: None,
        desk: BTreeMap::new(),
        card: TerminalCard::default(),
        skip_lit: false,
        said_updating: false,
        loading: None,
        catalog: Catalog::default(),
        links: HashMap::new(),
        group,
        ports: Links::default(),
        asks: HashMap::new(),
        left_open: Vec::new(),
        waiting: JoinSet::new(),
        tasks: JoinSet::new(),
        news,
    };
    // `kr codex` makes its socket before it starts anything, so this is short unless it is gone.
    while let Some((read, mut write)) = connect(group).await {
        let (out, mut outbox) = mpsc::channel::<Down>(64);
        follow.shared.state().out = Some(out);
        let writer = async move {
            while let Some(down) = outbox.recv().await {
                let Ok(mut line) = serde_json::to_string(&down) else { continue };
                line.push('\n');
                if write.write_all(line.as_bytes()).await.is_err() {
                    break;
                }
            }
        };
        let mut writing = JoinSet::new();
        writing.spawn(writer);
        let mut lines = BufReader::new(read).lines();
        let mut looks = Looks::new();
        loop {
            tokio::select! {
                line = lines.next_line() => match line {
                    Ok(Some(line)) => follow.up(&line),
                    _ => break,
                },
                Some(news) = inbox.recv() => follow.news(news),
                () = at(follow.flush) => follow.flush(),
                () = follow.shared.stirred.notified() => {}
                () = follow.card.tapped() => looks.next = Instant::now(),
                () = sleep_until(looks.next) => {
                    follow.look_for_a_menu();
                    if follow.ports.due() {
                        follow.look_at_ports(News::Ports);
                    }
                    looks.taken(follow.card.coming() || follow.ports.watching());
                    continue;
                }
                Some(Ok(key)) = follow.waiting.join_next() => {
                    if follow.asks.get(&key).is_some_and(mpsc::UnboundedSender::is_closed) {
                        follow.asks.remove(&key);
                    }
                }
                Some(_) = follow.tasks.join_next() => {}
            }
            looks.soon();
        }
        follow.shared.disconnected();
        follow.card.withdraw();
        follow.desk.clear();
        follow.loading = None;
    }
    // Where plain Codex runs, `kr codex` can stay as the program in front, as it does on Windows.
    follow.cx.unconnected(group).await;
}

async fn at(when: Option<Instant>) {
    match when {
        Some(when) => sleep_until(when).await,
        None => std::future::pending().await,
    }
}

async fn connect(
    group: u32,
) -> Option<(impl tokio::io::AsyncRead + Unpin, impl tokio::io::AsyncWrite + Unpin + Send + 'static)>
{
    let socket = super::link::socket(group);
    let trying = async {
        loop {
            if let Some(stream) = super::open(&socket).await {
                return stream;
            }
            sleep(Duration::from_millis(100)).await;
        }
    };
    timeout(Duration::from_secs(10), trying).await.ok()
}

impl Follow {
    fn up(&mut self, line: &str) {
        match serde_json::from_str::<Up>(line) {
            Ok(Up::Hello { instance, thread, pending, quits }) => {
                self.instance = instance;
                self.shared.state().quits = quits;
                // Asks that ended while we were away have no request here any more.
                let ids: HashSet<String> =
                    pending.iter().map(|request| request["id"].to_string()).collect();
                self.asks.retain(|key, _| {
                    ids.contains(key) || key.starts_with("q:") || key == PLAN || key == sandbox::ID
                });
                self.desk.retain(|key, _| ids.contains(key));
                self.open(thread, true);
                for request in pending {
                    self.later(request);
                }
                self.publish();
            }
            Ok(Up::Thread { thread }) => self.open(thread, false),
            Ok(Up::Server { message }) => self.later(message),
            Ok(Up::Answered { id, here, result }) => {
                if let Some(ask) = self.asks.remove(&id.to_string()) {
                    let _ = ask.send(Answered { here, result });
                }
            }
            Ok(Up::Reply { message }) => self.shared.replied(message),
            Ok(Up::Unknown) | Err(_) => {}
        }
    }

    fn later(&mut self, message: Value) {
        match &mut self.loading {
            Some(held) => held.push(message),
            None => self.server(message),
        }
    }

    /// Another conversation is on the screen, or the same one after we were away.
    fn open(&mut self, thread: Option<Thread>, again: bool) {
        let Some(thread) = thread else {
            self.let_go_of_the_history();
            if self.thread.take().is_some() {
                self.switched = true;
            }
            self.shared.state().thread = None;
            self.cx.nothing_to_open();
            self.since = None;
            self.ended = SessionState::Idle;
            self.publish();
            return;
        };
        let new = self.thread.as_deref() != Some(&thread.id);
        if new {
            // Until something was said in it. Codex keeps no other.
            self.cx.nothing_to_open();
            self.let_go_of_the_history();
            if self.thread.is_some() {
                self.switched = true;
            }
            self.note = self.switched;
            self.reviewing = false;
            self.desk.clear();
            self.going.clear();
            self.dirty.clear();
            self.words.clear();
            self.turns.clear();
            self.ended = SessionState::Idle;
            self.plan = None;
            // What was asked in passing was asked there, and an answer would be said here.
            self.asks.retain(|key, _| key != PLAN && !key.starts_with("q:"));
            // Asked again for the conversation that comes, if nobody has answered.
            if self.asks.remove(sandbox::ID).is_some() {
                self.sandbox_asked = false;
            }
        }
        let folder = thread.settings["cwd"].as_str().map(str::to_owned);
        self.folder = folder.or_else(|| self.cx.info().map(|info| info.folder)).unwrap_or_default();
        self.since = thread.turn.as_ref().map(|_| self.since.unwrap_or_else(now));
        let id = thread.id.clone();
        self.thread = Some(id.clone());
        {
            let mut state = self.shared.state();
            if state.switching.as_ref().is_some_and(|(_, left)| *left != thread.id) {
                state.switching = None;
            }
            state.thread = Some(thread);
            state.opened += 1;
        }
        if new || again {
            self.loading = Some(Vec::new());
            self.load_history(id);
            self.load_catalog();
            self.look_at_sandbox();
        }
        self.publish();
    }

    /// So that a phone can open the conversation again after a restart of the computer.
    fn goes_on(&self) {
        let plain = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'-';
        if let Some(thread) = self.thread.as_deref().filter(|id| id.bytes().all(plain)) {
            self.cx.goes_on("codex", "Codex", &format!("resume {thread}"));
        }
    }

    /// The history that was being read isn't wanted. What the server asked in the meantime is.
    fn let_go_of_the_history(&mut self) {
        for message in self.loading.take().into_iter().flatten() {
            let resolved = message["method"] == "serverRequest/resolved";
            if message.get("id").is_some() || resolved {
                self.server(message);
            }
        }
    }

    fn load_history(&mut self, thread: String) {
        let (shared, news, folder) = (self.shared.clone(), self.news.clone(), self.folder.clone());
        // The turn that goes on gives its files when it is over.
        let going = self.shared.state().thread.as_ref().and_then(|thread| thread.turn.clone());
        self.tasks.spawn(async move {
            // A conversation that nothing was said in yet has no history to give.
            let (listed, more) = history(&shared, &thread).await;
            let turns = turns_of(&listed, &folder, going.as_deref());
            // A disk on a server may not answer, and macOS may ask the person first.
            let looked = system::aside(move || last_named(turns));
            let made = timeout(Duration::from_secs(5), looked).await.ok().flatten();
            let items = listed.into_iter().map(|listed| listed.item).collect();
            let made = made.unwrap_or_default();
            let _ = news.send(News::History { thread, items, made, more });
        });
    }

    fn look_at_sandbox(&mut self) {
        let (shared, news, folder) = (self.shared.clone(), self.news.clone(), self.folder.clone());
        let Some(thread) = self.shared.state().thread.clone() else { return };
        self.tasks.spawn(async move {
            let missing = sandbox::missing(&shared, &thread.settings, &folder).await;
            let _ = news.send(News::Sandbox { thread: thread.id, missing });
        });
    }

    /// Codex says how its sandbox's setup went.
    fn sandbox_set_up(&mut self, params: &Value) {
        if !std::mem::take(&mut self.shared.state().setting_up) {
            return;
        }
        if params["success"] != true {
            let why = params["error"].as_str().unwrap_or("unknown error");
            let text = format!("Codex's sandbox wasn't set up: {why}");
            self.cx.put(self.shared.message_id(), What::Note { text, bad: true });
            return;
        }
        self.shared.state().sandbox = None;
        self.asks.remove(sandbox::ID);
        // The conversation that runs keeps what it has, permissions too: the person chose them.
        let text = "Codex's sandbox is set up. New conversations use it.".to_owned();
        self.cx.put(self.shared.message_id(), What::Note { text, bad: false });
        self.publish();
    }

    fn load_catalog(&mut self) {
        let (shared, news, folder) = (self.shared.clone(), self.news.clone(), self.folder.clone());
        self.tasks.spawn(async move {
            let data = |result: Result<Value, String>| match result {
                Ok(mut result) => result["data"].as_array_mut().map(std::mem::take),
                Err(_) => None,
            };
            let models = data(shared.call("model/list", json!({})).await).unwrap_or_default();
            let skills = data(shared.call("skills/list", json!({ "cwds": [folder] })).await);
            let skills = skills
                .into_iter()
                .flatten()
                .filter_map(|mut entry| entry["skills"].as_array_mut().map(std::mem::take))
                .flatten()
                .filter(|skill| skill["enabled"] != false)
                .filter(|skill| skill["scope"] == "user" || skill["scope"] == "repo")
                // A signed-in account brings plugins of Codex's own with dozens of skills, which
                // would bury the person's own buttons.
                .filter(|skill| skill["pluginId"].is_null())
                .collect();
            // As the screen's own list: not those of another account.
            let params = json!({ "cwd": folder, "limit": 20, "currentAccountOnly": true });
            let threads = data(shared.call("thread/list", params).await).unwrap_or_default();
            let _ = news.send(News::Catalog(Catalog { models, skills, threads }));
        });
    }

    fn news(&mut self, news: News) {
        match news {
            News::Sandbox { thread, missing } => {
                if self.thread.as_deref() != Some(&thread) {
                    return;
                }
                self.shared.state().sandbox = missing;
                // One card for one Codex, however many conversations.
                if let Some(missing) = missing
                    && !std::mem::replace(&mut self.sandbox_asked, true)
                    && let Some(what) = sandbox::card(missing)
                {
                    let wanted = For::Sandbox { missing };
                    let number = format!("sandbox-{}", now());
                    self.wait(sandbox::ID.into(), number, None, what, wanted);
                }
                self.publish();
            }
            News::History { thread, items, made, more } => {
                if self.thread.as_deref() != Some(&thread) {
                    return;
                }
                if !items.is_empty() {
                    self.goes_on();
                }
                if std::mem::take(&mut self.note) {
                    let name = self
                        .shared
                        .state()
                        .thread
                        .as_ref()
                        .and_then(|thread| thread.settings["name"].as_str().map(str::to_owned));
                    let text = match (items.is_empty(), name) {
                        (true, _) => "New conversation".to_owned(),
                        (false, Some(name)) => format!("Resumed: {name}"),
                        (false, None) => "Resumed an earlier conversation".to_owned(),
                    };
                    // Not a count: a later Codex in this session would write over the note.
                    self.cx.put(self.shared.message_id(), What::Note { text, bad: false });
                }
                // The files of turns that the conversation doesn't hold yet. Those it holds keep
                // the ones that were listed when they happened.
                let held: Vec<bool> = items.iter().map(|item| self.holds(item)).collect();
                // The conversation may be there already, or its newest part: from before a restart
                // or an update. What is older than that and isn't there would be added after the
                // newest, so it stays out.
                let newest = newest_held(&items, &held);
                if more && newest.is_none() {
                    self.cx.put(format!("older:{thread}"), older_elsewhere());
                }
                let older = |at: usize| newest.is_some_and(|newest| at < newest);
                let mut made: Vec<MadeBack> = made
                    .into_iter()
                    .filter(|made| !older(made.items.end - 1))
                    .filter(|made| !held[made.items.clone()].contains(&true))
                    .collect();
                made.reverse();
                for (at, item) in items.iter().enumerate() {
                    if held[at] || !older(at) {
                        let done = item["status"] != "inProgress";
                        self.show(item, done);
                        if !done {
                            self.keep_going(item.clone());
                        }
                    } else {
                        // What is left out may begin or end a review.
                        self.reviews(item);
                    }
                    // Below the last item of their turn, as when it happened.
                    while let Some(made) = made.pop_if(|made| made.items.end == at + 1) {
                        for (number, path) in made.files.iter().enumerate() {
                            let file = items::file(&path.to_string_lossy());
                            let id = format!("made-{}-{number}", made.turn);
                            self.cx.put(id, What::File { file });
                        }
                    }
                }
                for message in self.loading.take().into_iter().flatten() {
                    self.server(message);
                }
                self.publish();
            }
            News::Catalog(catalog) => {
                self.shared.state().skills.clone_from(&catalog.skills);
                self.catalog = catalog;
                self.publish();
            }
            News::Link { port, url, up } => {
                let what = What::Link { url, port, title: String::new(), up };
                self.cx.put(format!("link:{port}"), what);
            }
            News::PortsBefore(ports) => {
                self.ports.before(ports);
                // The command may stay running for as long as what it started.
                self.ports.command_ran();
            }
            News::Ports(ports) => {
                for (id, mut what) in self.ports.found(&ports) {
                    // What a command printed may say more than the port.
                    if let What::Link { url, port, .. } = &mut what
                        && let Some(known) = self.links.get(port)
                    {
                        url.clone_from(known);
                    }
                    self.cx.put(id, what);
                }
            }
        }
    }

    fn server(&mut self, mut message: Value) {
        let method = message["method"].as_str().unwrap_or_default().to_owned();
        if let Some(id) = message.get("id").cloned() {
            self.request(id, &method, &message["params"]);
            return;
        }
        let params = message["params"].take();
        match method.as_str() {
            "serverRequest/resolved" => {
                let key = params["requestId"].to_string();
                self.desk.remove(&key);
                self.asks.remove(&key);
                return;
            }
            "windowsSandbox/setupCompleted" => {
                self.sandbox_set_up(&params);
                return;
            }
            "account/rateLimits/updated" => {
                self.limits = params["rateLimits"].clone();
                return;
            }
            _ => {}
        }
        // Helpers and Codex's own side conversations have threads of their own.
        if params["threadId"].as_str() != self.thread.as_deref() {
            return;
        }
        match method.as_str() {
            "turn/started" if !self.reviewing => self.started(&params["turn"]["id"]),
            "turn/completed" => {
                let replaced = {
                    let mut state = self.shared.state();
                    let same = state.replacing.as_deref() == params["turn"]["id"].as_str();
                    if same {
                        state.replacing = None;
                    }
                    same
                };
                self.close_words();
                if params["turn"]["status"] == "interrupted" && !replaced {
                    let id =
                        format!("stopped-{}", params["turn"]["id"].as_str().unwrap_or_default());
                    self.cx.put(id, What::Note { text: "Stopped.".to_owned(), bad: false });
                    self.stopped();
                }
                self.offer_files(&params["turn"]);
                // The end of a turn may come after the next one has started.
                let now = self.shared.state().thread.as_ref().and_then(|t| t.turn.clone());
                if now.is_none_or(|now| params["turn"]["id"] == now.as_str()) {
                    self.reviewing = false;
                    self.finished(&params["turn"]);
                }
            }
            "item/started" => {
                let item = &params["item"];
                // A review's turn is announced by its first item only.
                if item["type"] == "enteredReviewMode" {
                    self.started(&params["turnId"]);
                }
                self.doing(item);
                if item["type"] == "commandExecution" && self.ports.command_starts() {
                    self.look_at_ports(News::PortsBefore);
                }
                self.show(item, false);
                if let (Some(_), Some(id)) = (self.since, item["id"].as_str()) {
                    let turn = params["turnId"].as_str().unwrap_or_default().to_owned();
                    let began = params["startedAtMs"].as_u64().unwrap_or_else(now);
                    self.turns.entry(turn).or_default().began.insert(id.to_owned(), began);
                }
                self.keep_going(item.clone());
            }
            "item/completed" => {
                let item = &params["item"];
                if let Some(id) = item["id"].as_str() {
                    self.going.remove(id);
                    self.dirty.remove(id);
                }
                self.show(item, true);
                self.completed(item);
                if self.since.is_none() {
                    // The last of those that ran on takes their button with it.
                    self.publish();
                } else {
                    let turn = params["turnId"].as_str().unwrap_or_default().to_owned();
                    let files = self.turns.entry(turn).or_default();
                    let began = item["id"].as_str().and_then(|id| files.began.remove(id));
                    files.note(item, &self.folder, began);
                }
            }
            "item/agentMessage/delta" | "item/plan/delta" => self.grow(&params, "text"),
            "item/commandExecution/outputDelta" => self.grow(&params, "aggregatedOutput"),
            "turn/plan/updated" => self.plan(&params),
            "thread/settings/updated" => {
                if let (Some(thread), Some(new)) =
                    (&mut self.shared.state().thread, params["threadSettings"].as_object())
                {
                    for (key, value) in new {
                        thread.settings[key] = value.clone();
                    }
                }
                self.publish();
            }
            "error" if params["willRetry"] == true => {
                self.cx.line("Trying again");
            }
            _ => {}
        }
    }

    fn started(&mut self, turn: &Value) {
        self.since = Some(now());
        self.ended = SessionState::Idle;
        self.words.clear();
        if let Some(turn) = turn.as_str() {
            self.turns.entry(turn.to_owned()).or_default().since = now();
        }
        self.plan = None;
        if let Some(thread) = &mut self.shared.state().thread {
            thread.turn = turn.as_str().map(str::to_owned);
        }
        self.cx.line("Thinking");
        self.publish();
    }

    /// Lists the ports of what Codex started, away from this task, and sends them back as `news`
    /// says. The group is that of `kr codex`, and the app server is below it.
    fn look_at_ports(&self, news: fn(BTreeSet<u16>) -> News) {
        let (send, group) = (self.news.clone(), self.group);
        tokio::task::spawn_blocking(move || {
            let _ = send.send(news(links::listening(group)));
        });
    }

    fn keep_going(&mut self, item: Value) {
        if let Some(id) = item["id"].as_str() {
            self.going.insert(id.to_owned(), item);
        }
    }

    /// One line about what it is doing now.
    fn doing(&self, item: &Value) {
        let line = match item["type"].as_str().unwrap_or_default() {
            "commandExecution" => {
                let line = item["command"].as_str().unwrap_or_default();
                format!("Running {}", items::headline(&items::unwrapped(line)).0)
            }
            "fileChange" => "Editing files".into(),
            "agentMessage" => "Writing".into(),
            "reasoning" => "Thinking".into(),
            "webSearch" => "Searching the web".into(),
            "mcpToolCall" => format!("Using {}", item["server"].as_str().unwrap_or_default()),
            "contextCompaction" => "Summarising the conversation".into(),
            _ => return,
        };
        self.cx.line(line);
    }

    /// Whether the conversation has this item of Codex's.
    fn holds(&self, item: &Value) -> bool {
        match item["clientId"].as_str().filter(|id| id.starts_with("kr-")) {
            Some(ours) => self.cx.has(ours),
            None => {
                let shown = items::shown(item, true, &self.folder);
                shown.iter().any(|(id, _)| self.cx.has(id))
            }
        }
    }

    fn reviews(&mut self, item: &Value) {
        match item["type"].as_str() {
            Some("enteredReviewMode") => self.reviewing = true,
            Some("exitedReviewMode") => self.reviewing = false,
            _ => {}
        }
    }

    fn show(&mut self, item: &Value, done: bool) {
        self.reviews(item);
        // What the reviewer was told to do, which the person didn't say.
        if self.reviewing && item["type"] == "userMessage" {
            return;
        }
        // A message of ours keeps the id that it had while it waited in the queue.
        let ours = item["clientId"].as_str().filter(|id| id.starts_with("kr-"));
        if let Some(id) = ours {
            self.shared.took(id);
            // Its row keeps what the person wrote: Codex gives a queued picture back as bytes,
            // without its name.
            if item["type"] == "userMessage" && self.cx.took(id) {
                return;
            }
        }
        for (id, what) in items::shown(item, done, &self.folder) {
            let id = ours.map_or(id, str::to_owned);
            if let What::Ran { more: true, .. } = what
                && let Some(output) = item["aggregatedOutput"].as_str()
            {
                self.shared.keep_output(&id, output.to_owned());
            }
            self.cx.put(id, what);
        }
    }

    /// Words that a turn was cut off in the middle of never end by themselves, and would look as
    /// if they were still being written. A command that runs on is another matter.
    fn close_words(&mut self) {
        let words = |item: &&Value| matches!(item["type"].as_str(), Some("agentMessage" | "plan"));
        let cut: Vec<Value> = self.going.values().filter(words).cloned().collect();
        for item in cut {
            if let Some(id) = item["id"].as_str() {
                self.going.remove(id);
                self.dirty.remove(id);
            }
            self.show(&item, true);
        }
    }

    fn completed(&mut self, item: &Value) {
        match item["type"].as_str().unwrap_or_default() {
            "agentMessage" => {
                let text = item["text"].as_str().unwrap_or_default();
                self.words = text.lines().next().unwrap_or_default().to_owned();
                self.links(text);
                if item["delivery"] == "async" {
                    self.passing(item);
                }
            }
            "commandExecution" => {
                self.ports.command_ran();
                self.links(item["aggregatedOutput"].as_str().unwrap_or_default());
            }
            "userMessage" => {
                self.goes_on();
                self.answered_in_passing(item);
                self.plan_answered(item);
            }
            "plan" => self.plan = item["text"].as_str().map(str::to_owned),
            _ => {}
        }
    }

    fn grow(&mut self, params: &Value, key: &str) {
        let (Some(id), Some(delta)) = (params["itemId"].as_str(), params["delta"].as_str()) else {
            return;
        };
        let Some(item) = self.going.get_mut(id) else { return };
        let mut text = match item[key].take() {
            Value::String(text) => text,
            _ => String::new(),
        };
        text.push_str(delta);
        if text.len() > OUTPUT {
            let mut from = text.len() - OUTPUT / 2;
            while !text.is_char_boundary(from) {
                from += 1;
            }
            text.drain(..from);
        }
        item[key] = text.into();
        self.dirty.insert(id.to_owned());
        self.flush.get_or_insert_with(|| Instant::now() + FLUSH);
    }

    fn flush(&mut self) {
        self.flush = None;
        for id in std::mem::take(&mut self.dirty) {
            if let Some(item) = self.going.get(&id).cloned() {
                self.show(&item, false);
                // A dev server prints its address and keeps running.
                if let Some(output) = item["aggregatedOutput"].as_str() {
                    self.links(output);
                }
            }
        }
    }

    fn links(&mut self, text: &str) {
        for (port, url) in items::links(text) {
            if self.links.len() >= LINKS || self.links.contains_key(&port) {
                continue;
            }
            self.links.insert(port, url.clone());
            let news = self.news.clone();
            self.tasks.spawn(async move {
                let listens = tokio::net::TcpStream::connect(("127.0.0.1", port));
                let up = matches!(timeout(Duration::from_millis(500), listens).await, Ok(Ok(_)));
                let _ = news.send(News::Link { port, url, up });
            });
        }
    }

    fn plan(&mut self, params: &Value) {
        let entries = params["plan"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|step| {
                let state = match step["status"].as_str()? {
                    "completed" => TodoState::Done,
                    "inProgress" => TodoState::Doing,
                    _ => TodoState::Open,
                };
                Some(TodoEntry { text: step["step"].as_str()?.to_owned(), state })
            })
            .collect();
        let id = format!("todo-{}", params["turnId"].as_str().unwrap_or_default());
        self.cx.put(id, What::Todo { entries });
    }

    /// Puts the files that a turn made into the conversation, now that it is over.
    fn offer_files(&mut self, turn: &Value) {
        let (Some(id), Some(thread)) = (turn["id"].as_str(), self.thread.clone()) else { return };
        let mut files = self.turns.remove(id).unwrap_or_default();
        // One that began before this main process did: the server knows what was done in it.
        let whole = files.since > 0;
        if !whole {
            files.since = turn["startedAt"].as_u64().map_or_else(now, |seconds| seconds * 1000);
        }
        // However soon this turn began after the one before.
        let since = (UNIX_EPOCH + Duration::from_millis(files.since)).max(self.over + made::COARSE);
        self.over = SystemTime::now();
        let (cx, shared, id) = (self.cx.clone(), self.shared.clone(), id.to_owned());
        let folder = self.folder.clone();
        self.tasks.spawn(async move {
            if !whole {
                let items = timeout(Duration::from_secs(10), items_of(&shared, &thread, &id)).await;
                files = Files::of(&items.unwrap_or_default(), &folder);
            }
            let Files { reply, named, shown, .. } = files;
            made::show(&cx, &id, made::Turn { folder: folder.into(), since, reply, named, shown });
        });
    }

    /// A turn was stopped, and nothing was said in its place: what waits is held back.
    fn stopped(&mut self) {
        // An app from before shows a held message as one that waits, with no way to send it.
        if !self.cx.shows_held() {
            return;
        }
        if let Some(thread) = self.thread.clone() {
            let ids = self.cx.queued(&thread);
            tokio::spawn(held::hold(self.cx.clone(), self.shared.clone(), thread, ids));
        }
    }

    fn finished(&mut self, turn: &Value) {
        self.since = None;
        if let Some(thread) = &mut self.shared.state().thread {
            thread.turn = None;
        }
        self.flush();
        // A command that still runs goes on in the background, as at the desk: what it prints
        // still reaches the phones, and they can stop it.
        self.going
            .retain(|_, item| item["type"] == "commandExecution" && item["status"] == "inProgress");
        self.desk.clear();
        // A question asked in passing stays on the phone after its turn: an answer only has to start
        // the next one, and a phone may not have been looked at yet. One more turn, and it goes.
        for key in std::mem::take(&mut self.left_open) {
            self.asks.remove(&key);
        }
        if turn["status"] == "completed" {
            let passing = self.asks.keys().filter(|key| key.starts_with("q:"));
            self.left_open = passing.cloned().collect();
        } else {
            self.asks.retain(|key, _| !key.starts_with("q:"));
        }
        match turn["status"].as_str().unwrap_or_default() {
            "interrupted" => {
                self.ended = SessionState::Idle;
                self.cx.line("Stopped");
            }
            "failed" => {
                self.ended = SessionState::Finished { at: now(), failed: true };
                let error = &turn["error"];
                let mut text = error["message"].as_str().unwrap_or("Codex stopped.").to_owned();
                if error["codexErrorInfo"] == "usageLimitExceeded"
                    && let Some(back) = back_in(&self.limits, now() / 1000)
                {
                    text = format!("Codex reached its usage limit. It is back in {back}.");
                }
                self.cx.line(text.clone());
                let id = format!("failed-{}", turn["id"].as_str().unwrap_or_default());
                self.cx.put(id, What::Note { text, bad: true });
            }
            _ => {
                self.ended = SessionState::Finished { at: now(), failed: false };
                self.cx.line(self.words.clone());
                self.ask_about_the_plan();
            }
        }
        self.load_catalog();
        self.publish();
    }

    /// Codex's screen asks this by itself after a plan, with nothing from the server.
    fn ask_about_the_plan(&mut self) {
        let planning = self
            .shared
            .state()
            .thread
            .as_ref()
            .is_some_and(|thread| thread.settings["collaborationMode"]["mode"] == "plan");
        let Some(plan) = self.plan.take().filter(|_| planning) else { return };
        let what = AskWhat::Permission {
            title: "Implement this plan".into(),
            // Whole: the hub cuts what is too long to show, and then takes "Allow" away.
            detail: plan,
            why: None,
            diff: None,
            always: Vec::new(),
        };
        self.wait(PLAN.into(), format!("{PLAN}-{}", now()), None, what, For::Plan);
    }

    /// Somebody went on after a plan, at the desk or with words from a phone.
    fn plan_answered(&mut self, item: &Value) {
        let Some(ask) = self.asks.remove(PLAN) else { return };
        if item["content"][0]["text"] == waiting::IMPLEMENT {
            let _ = ask.send(Answered { here: true, result: json!({ "decision": "accept" }) });
        }
    }

    fn request(&mut self, id: Value, method: &str, params: &Value) {
        let key = id.to_string();
        if self.asks.contains_key(&key) {
            return;
        }
        let item = params["itemId"].as_str().and_then(|item| self.going.get(item));
        // The folder that the ask is shown under. Any other one is named in the ask.
        let folder = self.cx.info().map(|info| info.folder).unwrap_or_default();
        let Some((what, kind)) = asks::ask(method, params, item, &folder) else { return };
        // The screen shows it, and the card shows the screen with its keys.
        if let AskWhat::InTerminal { text, .. } = what {
            self.desk.insert(key, text);
            return;
        }
        let number = id.as_str().map_or_else(|| key.clone(), str::to_owned);
        let thread = params["threadId"].as_str().map(str::to_owned);
        let row = waiting::row(method, params);
        self.wait(key, number, row, what, For::Request { id, kind, thread });
    }

    /// Questions that Codex asks while it goes on working.
    fn passing(&mut self, item: &Value) {
        let Some(id) = item["id"].as_str() else { return };
        for (number, title, what) in waiting::passing(item) {
            let question = asks::passing_id(id, number);
            let wanted = For::Passing { item: id.to_owned(), number, title };
            self.wait(format!("q:{question}"), format!("{id}-{number}"), None, what, wanted);
        }
    }

    /// Questions that the person answered at the desk, or with words from a phone.
    fn answered_in_passing(&mut self, item: &Value) {
        let Some(text) = item["content"][0]["text"].as_str() else { return };
        let words = items::shown(item, true, &self.folder).into_iter().next();
        let words = match words {
            Some((_, What::Said { text, .. })) => text,
            _ => return,
        };
        for question in asks::answered_ids(text) {
            if let Some(ask) = self.asks.remove(&format!("q:{question}")) {
                let result = json!({ "answers": { "0": { "answers": [words] } } });
                let _ = ask.send(Answered { here: true, result });
            }
        }
    }

    /// Puts a menu of Codex's on the phone, if no ask of ours says what it waits for.
    fn look_for_a_menu(&mut self) {
        // Neither a question asked in passing nor the card about the sandbox stops anything, so
        // they don't say what Codex waits for.
        if self.asks.keys().any(|key| !key.starts_with("q:") && key != sandbox::ID) {
            self.card.withdraw();
            return;
        }
        let seen = self.shared.state().seen.clone();
        self.update_offer(&seen);
        let asked = self.desk.values().next().map(String::as_str);
        let waits = asked.or_else(|| {
            let free = seen.cursor_shown || self.since.is_some();
            if free { None } else { menus::name(&seen.rows) }
        });
        let keys_to = (seen.app_cursor, self.group);
        menus::show(&mut self.card, &self.cx, &seen.rows, keys_to, waits);
        self.shared.state().asking = self.card.up() || self.card.coming();
    }

    /// An update is for a person to pick. Where nobody has typed at the desk, as after "Start
    /// Codex" on a phone, "Skip" is lit, so that an Enter that nobody meant skips it: moving the
    /// mark picks nothing. Once it is picked, the conversation says what goes on.
    fn update_offer(&mut self, seen: &Seen) {
        if !seen.cursor_shown
            && menus::offers_to_update(&seen.rows)
            && self.cx.desk().typed == 0
            && !std::mem::replace(&mut self.skip_lit, true)
            && let Some(down) = key_bytes("down", seen.app_cursor)
        {
            let (cx, group) = (self.cx.clone(), self.group);
            tokio::spawn(async move {
                if let Err(why) = cx.type_to(group, &down).await {
                    tracing::warn!("codex update offer: {why}");
                }
            });
        }
        if menus::updating(&seen.rows) && !std::mem::replace(&mut self.said_updating, true) {
            let text = "Codex is updating itself. The terminal shows how it goes. Start Codex \
                        again when it says it is done.";
            let what = What::Note { text: text.to_owned(), bad: false };
            self.cx.put(self.shared.message_id(), what);
            // No conversation comes of this one: the phones are given its screen, which shows the
            // update, instead of waiting for Codex to start.
            let (cx, group) = (self.cx.clone(), self.group);
            tokio::spawn(async move { cx.unconnected(group).await });
        }
    }

    fn wait(
        &mut self,
        key: String,
        number: String,
        row: Option<String>,
        what: AskWhat,
        wanted: For,
    ) {
        let (title, detail) = match &what {
            AskWhat::Permission { title, detail, .. } => (title.clone(), detail.clone()),
            // A question's line in the conversation is the question, with the answer under it.
            AskWhat::Question { questions } => (
                questions.first().map(|question| question.text.clone()).unwrap_or_default(),
                String::new(),
            ),
            AskWhat::InTerminal { text, .. } => (text.clone(), String::new()),
            AskWhat::Unknown => return,
        };
        let (send, answered) = mpsc::unbounded_channel();
        let ask = format!("codex-{}-{number}", self.instance);
        let waiting = Waiting {
            cx: self.cx.clone(),
            shared: self.shared.clone(),
            item: row.unwrap_or_else(|| ask.clone()),
            ask,
            title,
            detail,
            wanted,
        };
        self.asks.insert(key.clone(), send);
        self.waiting.spawn(async move {
            waiting.run(what, answered).await;
            key
        });
    }

    /// The state, whether "queue" makes sense, and the buttons.
    fn publish(&mut self) {
        // The hub lays "needs you" over this while an ask of ours is open.
        let state = self.since.map_or(self.ended, |since| SessionState::Working { since });
        // Only changes, so that "seen" on a phone is not taken back.
        if self.state != Some(state) {
            self.state = Some(state);
            self.cx.state(state);
        }
        let working = self.since.is_some();
        self.cx.can_queue(working);
        let left_running = self.going.values().any(|item| item["type"] == "commandExecution");
        let state = self.shared.state();
        let commands = state.thread.as_ref().map(|thread| {
            let (settings, id) = (&thread.settings, &thread.id);
            let of =
                palette::Of { working, left_running, sandbox: state.sandbox, quits: state.quits };
            palette::commands(&self.catalog, settings, id, now(), of)
        });
        drop(state);
        self.cx.commands(commands.unwrap_or_default());
    }
}

impl Files {
    /// The files of a turn that is read back.
    fn of(items: &[Listed], folder: &str) -> Self {
        let mut files = Files::default();
        items.iter().for_each(|listed| files.note(&listed.item, folder, listed.began));
        files
    }

    /// `began`: when the item did. Without that, a file that it made can't be told from one that it
    /// read, so what it names doesn't count.
    fn note(&mut self, item: &Value, folder: &str, began: Option<u64>) {
        let began = began.map(|at| UNIX_EPOCH + Duration::from_millis(at));
        match item["type"].as_str().unwrap_or_default() {
            "agentMessage" => {
                self.reply.push_str(item["text"].as_str().unwrap_or_default());
                self.reply.push('\n');
            }
            // One that failed shows nothing, so a command may still make the file.
            "fileChange" if item["status"] == "completed" => {
                for change in item["changes"].as_array().into_iter().flatten() {
                    let Some(path) = change["path"].as_str().map(PathBuf::from) else { continue };
                    if let (Some(text), Some(began)) = (change["diff"].as_str(), began) {
                        let kind = change["kind"]["type"].as_str().unwrap_or_default();
                        let text = made::added(&items::diff(kind, text));
                        self.named.extend(made::in_text(&path, &text, Path::new(folder), began));
                    }
                    self.shown.push(path);
                }
            }
            "commandExecution" => {
                let folder = Path::new(item["cwd"].as_str().unwrap_or(folder));
                if let (Some(command), Some(began)) = (item["command"].as_str(), began) {
                    let command = items::unwrapped(command);
                    self.named.extend(made::in_command(&command, folder, began, &self.shown));
                }
            }
            "imageView" => self.shown.extend(item["path"].as_str().map(PathBuf::from)),
            "imageGeneration" => self.shown.extend(item["savedPath"].as_str().map(PathBuf::from)),
            _ => {}
        }
    }
}

/// What was done in one turn, oldest first.
async fn items_of(shared: &Shared, thread: &str, turn: &str) -> Vec<Listed> {
    let params = json!({ "threadId": thread, "turnId": turn, "limit": PAGE });
    let listed = shared.call("thread/items/list", params).await;
    let mut listed = listed.unwrap_or_default();
    let page = listed["data"].as_array_mut().into_iter().flatten();
    page.map(Listed::of).collect()
}

/// An item of a conversation that is read back.
struct Listed {
    turn: String,
    /// When it began and when it was over, in milliseconds, where the server says.
    at: Option<u64>,
    till: Option<u64>,
    /// When the item itself began. An older conversation keeps only the times of its turns.
    began: Option<u64>,
    item: Value,
}

impl Listed {
    fn of(entry: &mut Value) -> Self {
        Listed {
            turn: entry["turnId"].as_str().unwrap_or_default().to_owned(),
            at: entry["startedAtMs"].as_u64(),
            till: entry["completedAtMs"].as_u64(),
            began: entry["startedAtMs"].as_u64(),
            item: entry["item"].take(),
        }
    }
}

/// The last items of a conversation, oldest first, and whether there are more before them.
async fn history(shared: &Shared, thread: &str) -> (Vec<Listed>, bool) {
    let until = Instant::now() + READING;
    let mut items = Vec::new();
    let mut cursor = Value::Null;
    while items.len() < HISTORY {
        let params = json!({
            "threadId": thread,
            "limit": PAGE,
            "sortDirection": "desc",
            "cursor": cursor,
        });
        let listed = timeout_at(until, shared.call("thread/items/list", params)).await;
        let Ok(Ok(mut listed)) = listed else { break };
        let page = listed["data"].as_array_mut().into_iter().flatten();
        items.extend(page.map(Listed::of));
        cursor = listed["nextCursor"].take();
        if cursor.is_null() {
            break;
        }
    }
    let mut more = !cursor.is_null();
    items.reverse();
    if items.is_empty() {
        // An older conversation keeps its items another way. Asked for that way, a newer one
        // makes Codex warn the person, so which kind this is comes first.
        let read = shared.call("thread/read", json!({ "threadId": thread }));
        let kind = timeout_at(until, read).await;
        if !matches!(kind, Ok(Ok(read)) if read["thread"]["historyMode"] != "paginated") {
            return (items, false);
        }
        let params = json!({ "threadId": thread, "includeTurns": true });
        if let Ok(Ok(mut read)) = timeout_at(until, shared.call("thread/read", params)).await {
            let turns = read["thread"]["turns"].as_array_mut().map(std::mem::take);
            let mut turns = turns.unwrap_or_default();
            // Kept turn by turn, the reviewer's own comes before the review that it is part of.
            for next in 1..turns.len() {
                if turns[next]["items"][0]["type"] == "enteredReviewMode"
                    && let Some(own) = turns[next - 1]["items"].as_array_mut()
                {
                    own.retain(|item| item["type"] != "userMessage");
                }
            }
            for turn in &mut turns {
                let id = turn["id"].as_str().unwrap_or_default().to_owned();
                let at = turn["startedAt"].as_u64().map(|seconds| seconds * 1000);
                let till = turn["completedAt"].as_u64().map(|seconds| seconds * 1000);
                let list = turn["items"].as_array_mut().into_iter().flat_map(std::mem::take);
                items.extend(list.map(|item| Listed {
                    turn: id.clone(),
                    at,
                    till,
                    began: None,
                    item,
                }));
            }
            more = items.len() > HISTORY;
            items.drain(..items.len().saturating_sub(HISTORY));
        }
    }
    (items, more)
}

/// The files that one turn of a conversation read back made.
struct MadeBack {
    turn: String,
    /// Where its items are among those of the conversation.
    items: Range<usize>,
    files: Vec<PathBuf>,
}

/// A turn that is over, and what it did that can have made a file.
struct Back {
    made: MadeBack,
    did: made::Turn,
    until: SystemTime,
}

/// The turns of what was read back, oldest first.
fn turns_of(listed: &[Listed], folder: &str, going: Option<&str>) -> Vec<Back> {
    let mut turns = Vec::new();
    let mut end = 0;
    for run in listed.chunk_by(|one, next| one.turn == next.turn) {
        let items = end..end + run.len();
        end = items.end;
        // Without its times, a file of the turn can't be told from any other.
        let since = run.iter().filter_map(|listed| listed.at).min();
        let until = run.iter().filter_map(|listed| listed.till.or(listed.at)).max();
        let (turn, Some(since), Some(until)) = (&run[0].turn, since, until) else { continue };
        if Some(turn.as_str()) == going {
            continue;
        }
        let Files { reply, named, shown, .. } = Files::of(run, folder);
        let time = |millis| UNIX_EPOCH + Duration::from_millis(millis);
        let since = time(since);
        let did = made::Turn { folder: folder.into(), since, reply, named, shown };
        let made = MadeBack { turn: turn.clone(), items, files: Vec::new() };
        turns.push(Back { made, did, until: time(until) });
    }
    turns
}

/// Looks for the files that each turn names, and lists each at the last turn that names it.
fn last_named(turns: Vec<Back>) -> Vec<MadeBack> {
    let mut seen = HashSet::new();
    let mut found = Vec::new();
    for Back { mut made, did, until } in turns.into_iter().rev() {
        made.files = made::named_in(&did, until);
        made.files.retain(|file| seen.insert(file.clone()));
        if !made.files.is_empty() {
            found.push(made);
        }
    }
    found.reverse();
    found
}

/// How long until a used-up limit starts again, in words.
fn back_in(limits: &Value, now: u64) -> Option<String> {
    let used_up = ["primary", "secondary"]
        .iter()
        .map(|window| &limits[*window])
        .filter(|window| window["usedPercent"].as_f64().is_some_and(|used| used >= 100.0));
    let resets = used_up.filter_map(|window| window["resetsAt"].as_u64()).max()?;
    let minutes = resets.checked_sub(now)?.div_ceil(60);
    Some(match minutes {
        0..60 => format!("{minutes} minutes"),
        60..1440 => format!("{} h {} min", minutes / 60, minutes % 60),
        _ => format!("{} days", minutes.div_ceil(1440)),
    })
}

/// The last item of a history that is in the conversation already, of those that the person didn't
/// say. A message of theirs is in it from when it was queued, which can be before replies that it
/// was taken after: those must not count as older than it.
fn newest_held(items: &[Value], held: &[bool]) -> Option<usize> {
    items.iter().zip(held).rposition(|(item, held)| *held && item["type"] != "userMessage")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_queued_message_taken_while_kr_was_away_hides_no_reply() {
        let item = |kind: &str| json!({ "type": kind });
        // A reply that the phone has, the one that came while kr was away, and the message that
        // waited: the phone has had it since it was queued.
        let items = [item("agentMessage"), item("agentMessage"), item("userMessage")];
        assert_eq!(newest_held(&items, &[true, false, true]), Some(0));
    }

    #[test]
    fn a_turn_names_what_its_commands_and_scripts_make() {
        let item = |item: Value| {
            let at = Some(1000);
            Listed { turn: "t".into(), at, till: None, began: at, item }
        };
        let change = |kind: &str, diff: &str| {
            let change = json!({ "path": "/w/plot.py", "kind": { "type": kind }, "diff": diff });
            json!({ "type": "fileChange", "status": "completed", "changes": [change] })
        };
        let items = [
            item(change("add", "savefig('chart.png')\n")),
            item(change("update", "@@ -1 +1 @@\n-savefig('chart.png')\n+savefig('bars.png')\n")),
            item(change("delete", "savefig('gone.png')\n")),
            // As Codex writes it where the script has both kinds of quotes.
            item(json!({ "type": "commandExecution", "cwd": "/w/out",
                         "command": "/bin/zsh -lc \"cat > p.py <<'PY'\nsave(\\\"a.pdf\\\")\nPY\npython3 ../plot.py\"" })),
        ];
        let files = Files::of(&items, "/w");
        let at = UNIX_EPOCH + Duration::from_secs(1);
        let mut named = made::in_text(Path::new("/w/plot.py"), "chart.png", Path::new("/w"), at);
        named.extend(made::in_text(Path::new("/w/plot.py"), "bars.png", Path::new("/w"), at));
        named.extend(made::in_command(
            "python3 plot.py a.pdf",
            Path::new("/w/out"),
            at,
            &["/w/plot.py".into()],
        ));
        // In quotes a name is found once more.
        let mut found = files.named;
        found.dedup();
        assert_eq!(found, named);
    }

    #[test]
    fn says_when_a_limit_is_over() {
        let limits = json!({
            "primary": { "usedPercent": 100, "resetsAt": 8000 },
            "secondary": { "usedPercent": 40, "resetsAt": 900_000 },
        });
        assert_eq!(back_in(&limits, 200).as_deref(), Some("2 h 10 min"));
        assert_eq!(back_in(&json!({}), 200), None);
    }
}
