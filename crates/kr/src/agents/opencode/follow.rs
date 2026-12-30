// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Follows one `kr opencode`: what its server says becomes the conversation, the state, the asks
//! and the palette of the session.

use super::api::Api;
use super::held;
use super::items::{self, Shown, Tool};
use super::link::{Down, Up};
use super::palette::{self, Catalog, Now};
use super::shared::Shared;
use super::turns::Turns;
use crate::agents::codex::sock::{self, Stream};
use crate::agents::looks::Looks;
use crate::agents::made;
use crate::agents::shell::links::Links;
use crate::agents::terminal_card::TerminalCard;
use crate::hub::{Cx, now, older_elsewhere};
use kr_wire::What;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, ReadHalf, WriteHalf};
use tokio::sync::mpsc;
use tokio::task::{AbortHandle, JoinSet};
use tokio::time::{Instant, sleep, sleep_until};

/// How often text that is being written reaches the phones.
const FLUSH: Duration = Duration::from_millis(150);
/// How often the output of a running command is read.
const OUTPUT_EVERY: Duration = Duration::from_millis(700);
/// The most of a running command's output that is kept.
const OUTPUT: usize = 256 * 1024;
/// The server loads what there is to pick from over a few events. This long after the first of
/// them, it is read once.
const SOON: Duration = Duration::from_millis(300);
/// How many of a conversation's messages are read, from the end. The server gives no more at once.
const LATEST: usize = 200;

/// What the module's own tasks bring back.
enum News {
    /// The event stream is open, or open again: what happened before it is read from the server.
    Open,
    Event(Value),
    /// About the conversation that came to the screen.
    Session(Value),
    History {
        load: u32,
        session: String,
        /// The messages and what waits in the queue, if they could be read.
        read: Option<(Vec<Value>, Vec<Value>)>,
    },
    Output {
        call: String,
        output: String,
    },
    Catalog(Catalog),
}

/// A tool call that goes on.
struct Call {
    /// The id of its row.
    row: String,
    name: String,
    input: Value,
    metadata: Value,
    started: Option<Instant>,
    /// When it had its input and began to run, by the clock.
    began: SystemTime,
    /// Reads its output while it runs.
    watch: Option<AbortHandle>,
}

impl Drop for Call {
    fn drop(&mut self) {
        if let Some(watch) = self.watch.take() {
            watch.abort();
        }
    }
}

struct Follow {
    cx: Cx,
    shared: Arc<Shared>,
    api: Option<Api>,
    /// `kr opencode` gave up, and there is nothing more to follow here.
    plain: bool,
    /// The conversation on the screen, or the one that is about to be.
    wanted: Option<String>,
    /// Another conversation was shown before, so the next one starts with a note.
    switched: u32,
    note: bool,
    title: String,
    /// Where the conversation on the screen works.
    directory: String,
    turns: Turns,
    /// What the agent said last, for the line of a finished turn.
    words: String,
    /// The text of the messages that are being written, by item id.
    texts: HashMap<String, String>,
    /// The thinking of those messages, by item id. Some models' servers end it only after the
    /// answer, and its row belongs above that.
    thoughts: HashMap<String, String>,
    dirty: HashSet<String>,
    flush: Option<Instant>,
    calls: HashMap<String, Call>,
    /// What the turn on the screen has done so far, for the files that it made.
    making: Option<made::Turn>,
    /// Whatever in the terminal waits for a key and no ask of ours says.
    card: TerminalCard,
    /// What the person said that waits in OpenCode's queue.
    queued: HashMap<String, What>,
    /// Events of the conversation that wait until its history is in.
    loading: Option<Vec<Value>>,
    /// Counts the reads of a history, so that only the last one counts.
    loads: u32,
    catalog: Catalog,
    /// When to read the catalog again.
    stale: Option<Instant>,
    links: Links,
    /// The task that reads the event stream.
    listening: Option<AbortHandle>,
    tasks: JoinSet<()>,
    news: mpsc::UnboundedSender<News>,
}

/// Runs until `kr opencode` is gone. `show` names a conversation that this module put on the
/// screen itself.
pub async fn follow(
    cx: Cx,
    group: u32,
    shared: Arc<Shared>,
    mut show: mpsc::UnboundedReceiver<String>,
) {
    let (news, mut inbox) = mpsc::unbounded_channel();
    let mut follow = Follow {
        turns: Turns::new(cx.clone(), shared.clone()),
        cx,
        shared,
        api: None,
        plain: false,
        wanted: None,
        switched: 0,
        note: false,
        title: String::new(),
        directory: String::new(),
        words: String::new(),
        texts: HashMap::new(),
        thoughts: HashMap::new(),
        dirty: HashSet::new(),
        flush: None,
        calls: HashMap::new(),
        making: None,
        card: TerminalCard::default(),
        queued: HashMap::new(),
        loading: None,
        loads: 0,
        catalog: Catalog::default(),
        stale: None,
        links: Links::default(),
        listening: None,
        tasks: JoinSet::new(),
        news,
    };
    // `kr opencode` makes its socket before it starts anything, so this is short unless it is gone.
    while let Some((read, mut write)) = connect(group).await {
        let (out, mut outbox) = mpsc::channel::<Down>(16);
        follow.shared.state().out = Some(out);
        let mut writing = JoinSet::new();
        writing.spawn(async move {
            while let Some(down) = outbox.recv().await {
                let Ok(mut line) = serde_json::to_string(&down) else { continue };
                line.push('\n');
                if write.write_all(line.as_bytes()).await.is_err() {
                    break;
                }
            }
        });
        let mut lines = BufReader::new(read).lines();
        let mut looks = Looks::new();
        loop {
            tokio::select! {
                line = lines.next_line() => match line {
                    Ok(Some(line)) => {
                        follow.up(&line);
                        if follow.plain {
                            break;
                        }
                    }
                    _ => break,
                },
                Some(news) = inbox.recv() => follow.news(news),
                Some(session) = show.recv() => follow.screen(session),
                () = at(follow.flush) => follow.flush(),
                () = at(follow.stale) => follow.load_catalog(),
                () = follow.turns.next() => follow.publish(),
                () = follow.shared.stirred.notified() => {}
                () = follow.card.tapped() => looks.next = Instant::now(),
                () = sleep_until(looks.next) => {
                    follow.look_for_a_dialog(group);
                    looks.taken(follow.card.coming());
                    continue;
                }
                Some(_) = follow.tasks.join_next() => {}
            }
            looks.soon();
        }
        follow.disconnected();
        follow.card.withdraw();
        if follow.plain {
            break;
        }
    }
    // Where plain OpenCode runs, `kr opencode` can stay as the program in front, as on Windows.
    follow.cx.unconnected(group).await;
}

async fn at(when: Option<Instant>) {
    match when {
        Some(when) => sleep_until(when).await,
        None => std::future::pending().await,
    }
}

async fn connect(group: u32) -> Option<(ReadHalf<Stream>, WriteHalf<Stream>)> {
    let socket = super::link::socket(group);
    let trying = async {
        loop {
            if let Ok(stream) = sock::connect(&socket).await {
                return tokio::io::split(stream);
            }
            sleep(Duration::from_millis(100)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(10), trying).await.ok()
}

/// Reads the server's events for as long as anybody wants them.
async fn listen(api: Api, news: mpsc::UnboundedSender<News>) {
    loop {
        if let Some(mut events) = api.events().await {
            if news.send(News::Open).is_err() {
                return;
            }
            while let Some(event) = events.next().await {
                if news.send(News::Event(event)).is_err() {
                    return;
                }
            }
        }
        sleep(Duration::from_secs(1)).await;
    }
}

impl Follow {
    fn up(&mut self, line: &str) {
        match serde_json::from_str::<Up>(line) {
            Ok(Up::Hello { instance, url, password, folder, quits }) => {
                self.shared.state().quits = quits;
                let Some(api) = Api::new(&url, password, folder) else { return };
                self.turns.instance = instance;
                self.api = Some(api.clone());
                self.shared.state().api = Some(api.clone());
                if let Some(old) = self.listening.take() {
                    old.abort();
                }
                self.listening = Some(self.tasks.spawn(listen(api, self.news.clone())));
            }
            Ok(Up::Screen { session }) => self.screen(session),
            Ok(Up::Starting) => self.starting(),
            Ok(Up::Ready) => self.started(),
            Ok(Up::Plain { other }) => self.gave_up(other),
            Ok(Up::Left) => self.cx.nothing_to_open(),
            Ok(Up::Unknown) | Err(_) => {}
        }
    }

    /// The server takes its time: the phone says so, with a button that stops it.
    fn starting(&mut self) {
        self.shared.state().starting = true;
        self.cx.line("OpenCode is starting");
        self.cx.commands(palette::starting());
        self.note_start("OpenCode is starting.");
    }

    fn note_start(&mut self, words: &str) {
        let what = What::Note { text: words.to_owned(), bad: false };
        self.cx.put(format!("start-{}", self.turns.instance), what);
    }

    /// A start that was said to take its time is over.
    fn started(&mut self) {
        if std::mem::take(&mut self.shared.state().starting) {
            self.cx.line("");
            self.publish();
            self.note_start("OpenCode took a while to start.");
        }
    }

    /// Our part gave up, and plain OpenCode runs in its place.
    fn gave_up(&mut self, other: Option<String>) {
        self.plain = true;
        self.shared.state().starting = false;
        self.cx.line("");
        self.cx.commands(Vec::new());
        let again = "OpenCode runs without KalaReach's view this time. Starting it again may help.";
        self.note_start(other.as_deref().unwrap_or(again));
    }

    fn disconnected(&mut self) {
        if std::mem::take(&mut self.shared.state().starting) {
            self.cx.line("");
            self.cx.commands(Vec::new());
            self.note_start("OpenCode was stopped before it started.");
        }
        let mut state = self.shared.state();
        state.api = None;
        state.out = None;
    }

    /// Puts on the phone whatever stands where the message box should, while nothing goes on: a
    /// sign-in, a list to pick from, a notice.
    fn look_for_a_dialog(&mut self, group: u32) {
        if self.turns.asking() {
            self.card.withdraw();
            return;
        }
        let (seen, working) = {
            let state = self.shared.state();
            let working = state.session.as_ref().is_some_and(|shown| state.busy.contains(shown));
            (state.seen.clone(), working)
        };
        // Its offer of a subscription, once the free messages are used up, waits for nothing: the
        // conversation says why it stopped.
        let offer = seen
            .rows
            .iter()
            .any(|row| row.contains("Free limit reached ") && row.trim_end().ends_with(" esc"));
        let waits = seen.full_screen && !working && !offer && !seen.takes_a_message();
        let waits = waits.then_some("");
        self.card.look(&self.cx, &seen.rows, (seen.app_cursor, group), "OpenCode", waits, false);
    }

    /// Another conversation came to the screen. It takes over once we know what it is.
    fn screen(&mut self, session: String) {
        self.wanted = Some(session.clone());
        let shown = {
            let mut state = self.shared.state();
            let shown = state.session.as_deref() == Some(session.as_str());
            state.next = (!shown).then(|| session.clone());
            shown
        };
        if shown {
            return;
        }
        let Some(api) = self.api.clone() else { return };
        let news = self.news.clone();
        self.tasks.spawn(async move {
            for wait in [0, 1, 5] {
                sleep(Duration::from_secs(wait)).await;
                if let Ok(info) = api.get(&format!("/api/session/{session}")).await {
                    let _ = news.send(News::Session(info));
                    return;
                }
            }
        });
    }

    fn news(&mut self, news: News) {
        match news {
            News::Open => self.open(),
            News::Event(event) => self.event(event),
            News::Session(info) => self.session(&info),
            News::History { load, session, read } => {
                if load == self.loads {
                    match read {
                        Some((messages, inbox)) => self.history(&session, messages, inbox),
                        // What is known stays, and goes on from the events.
                        None => {
                            self.replay(&session);
                            self.publish();
                        }
                    }
                }
            }
            News::Output { call, output } => self.output(&call, &output),
            News::Catalog(catalog) => {
                {
                    let mut state = self.shared.state();
                    state.commands = catalog.commands.clone();
                    state.skills = catalog.skills.clone();
                }
                self.catalog = catalog;
                self.publish();
            }
        }
    }

    /// The events start again here, so what they would have told us is read once.
    fn open(&mut self) {
        self.started();
        if let Some(api) = self.api.clone() {
            self.turns.reload(api);
        }
        // A look at another conversation that failed is tried again.
        if let Some(wanted) = self.wanted.clone() {
            self.screen(wanted);
        }
        self.load();
        self.load_catalog();
    }

    /// The conversation that was asked about, unless it is a helper's, which stays in its parent's.
    fn session(&mut self, info: &Value) {
        let Some(id) = info["id"].as_str() else { return };
        if self.wanted.as_deref() != Some(id) {
            return;
        }
        let before = {
            let mut state = self.shared.state();
            if state.next.as_deref() == Some(id) {
                state.next = None;
            }
            if info["parentID"].is_string() {
                return;
            }
            state.agent = info["agent"].as_str().unwrap_or("build").to_owned();
            state.model = model_of(&info["model"]);
            state.session.replace(id.to_owned())
        };
        if before.as_deref() == Some(id) {
            return;
        }
        if before.is_some() {
            self.switched += 1;
        }
        self.note = self.switched > 0;
        self.title = info["title"].as_str().unwrap_or_default().to_owned();
        self.directory = info["location"]["directory"].as_str().unwrap_or_default().to_owned();
        self.texts.clear();
        self.thoughts.clear();
        self.dirty.clear();
        self.calls.clear();
        self.making = None;
        self.queued.clear();
        self.words.clear();
        self.turns.shown();
        self.load();
        self.load_catalog();
        self.publish();
    }

    /// Reads the conversation on the screen. Its events wait until that is done.
    fn load(&mut self) {
        let session = self.shared.state().session.clone();
        let (Some(api), Some(session)) = (self.api.clone(), session) else { return };
        // A stop that waits for what is read is not lost with a read that is started over.
        let mut before = self.loading.take().unwrap_or_default();
        before.retain(|event| event["type"] == "session.execution.interrupted");
        self.loading = Some(before);
        self.loads += 1;
        let load = self.loads;
        let news = self.news.clone();
        self.tasks.spawn(async move {
            let path = format!("/api/session/{session}");
            let (of_messages, of_inbox) = (format!("{path}/message"), format!("{path}/inbox"));
            let limit = LATEST.to_string();
            let newest = [("limit", limit.as_str()), ("order", "desc")];
            let mut read = None;
            for wait in [0, 1, 5] {
                sleep(Duration::from_secs(wait)).await;
                let answers =
                    tokio::join!(api.search(&of_messages, &newest), api.search(&of_inbox, &[]));
                if let (Ok(messages), Ok(inbox)) = answers {
                    read = Some((messages, inbox));
                    break;
                }
            }
            let _ = news.send(News::History { load, session, read });
        });
    }

    fn history(&mut self, session: &str, messages: Vec<Value>, inbox: Vec<Value>) {
        if self.shared.state().session.as_deref() != Some(session) {
            return;
        }
        let folder = self.folder();
        if std::mem::take(&mut self.note) {
            let text = match messages.is_empty() {
                true => "New conversation".to_owned(),
                false => format!("Resumed: {}", self.title),
            };
            let what = What::Note { text, bad: false };
            self.cx.put(format!("switch-{}-{session}", self.switched), what);
        }
        // What is still being written is in what was read. Anything else has ended.
        self.texts.clear();
        self.thoughts.clear();
        self.dirty.clear();
        let mut running_calls = HashSet::new();
        let mut listed = Vec::new();
        // The server gives the newest first.
        for message in messages.iter().rev() {
            let at = message["time"]["created"].as_u64().unwrap_or_else(now);
            let running = message["type"] == "assistant" && message["time"]["completed"].is_null();
            if running {
                self.going_on(message, &mut running_calls);
            }
            listed.extend(items::message(message, &folder).into_iter().map(|mut shown| {
                shown.id = items::standing(shown.id, |id| self.cx.has(id));
                (shown, at)
            }));
        }
        // The conversation may be there already, or its newest part: from before a restart or an
        // update. What is older than that and isn't there would be added after the newest, so it
        // stays out.
        let held: Vec<bool> = listed.iter().map(|(shown, _)| self.cx.has(&shown.id)).collect();
        let newest = newest_held(&listed, &held);
        if messages.len() >= LATEST && newest.is_none() {
            self.cx.put(format!("older:{session}"), older_elsewhere());
        }
        for (number, (shown, at)) in listed.into_iter().enumerate() {
            if let What::Wrote { text, .. } = &shown.what {
                self.words = items::line(text, 120);
            }
            // What a phone wrote says what the phone wrote, not what OpenCode made of it.
            if matches!(shown.what, What::Said { .. }) && self.cx.took(&shown.id) {
                continue;
            }
            if held[number] || newest.is_none_or(|newest| number > newest) {
                self.put_at(shown, at);
            }
        }
        self.calls.retain(|call, _| running_calls.contains(call));
        // A new one can't be opened again before something is said in it.
        let talk = |message: &Value| matches!(message["type"].as_str(), Some("user" | "assistant"));
        match messages.iter().any(talk) {
            true => self.goes_on(),
            false => self.cx.nothing_to_open(),
        }
        let working = self.shared.state().busy.contains(session) || !running_calls.is_empty();
        if working && self.making.is_none() {
            self.making = self.made_so_far(&messages);
        }
        for waiting in inbox.iter().filter(|waiting| waiting["type"] == "user") {
            if let Some(id) = waiting["id"].as_str() {
                self.said(id, &waiting["payload"], waiting["delivery"] == "queue");
            }
        }
        self.replay(session);
        self.publish();
    }

    /// So that a phone can open the conversation again after a restart of the computer.
    fn goes_on(&self) {
        let plain = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_');
        let session = self.shared.state().session.clone();
        if let Some(session) = session.filter(|id| id.bytes().all(plain)) {
            self.cx.goes_on("opencode", "OpenCode", &format!("--session {session}"));
        }
    }

    /// Takes the events that waited for the history.
    fn replay(&mut self, session: &str) {
        for event in self.loading.take().unwrap_or_default() {
            match event["type"].as_str() {
                // What it says about working was taken when it came.
                Some(kind) if kind.starts_with("session.execution.") => {
                    let of = event["data"]["sessionID"].as_str().unwrap_or_default();
                    if kind == "session.execution.interrupted" {
                        self.stopped(of);
                    }
                    if of == session {
                        self.turn(kind, session);
                    }
                }
                _ => self.event(event),
            }
        }
    }

    /// Keeps what the live events of an unfinished message will add to.
    fn going_on(&mut self, message: &Value, running: &mut HashSet<String>) {
        let Some(message_id) = message["id"].as_str() else { return };
        let (mut texts, mut thoughts) = (0, 0);
        for content in message["content"].as_array().into_iter().flatten() {
            let text = || content["text"].as_str().unwrap_or_default().to_owned();
            match content["type"].as_str() {
                Some("text") => {
                    self.texts.insert(items::part(message_id, 't', texts), text());
                    texts += 1;
                }
                Some("reasoning") => {
                    self.thoughts.insert(items::part(message_id, 'r', thoughts), text());
                    thoughts += 1;
                }
                // "streaming" while the model still writes what the call gets.
                Some("tool")
                    if matches!(
                        content["state"]["status"].as_str(),
                        Some("running" | "streaming")
                    ) =>
                {
                    let Some(id) = content["id"].as_str() else { continue };
                    running.insert(id.to_owned());
                    // One that we know keeps its start and what reads its output.
                    let call = self.calls.entry(id.to_owned()).or_insert_with(|| Call {
                        row: items::standing(items::call_row(message_id, id), |id| self.cx.has(id)),
                        name: content["name"].as_str().unwrap_or_default().to_owned(),
                        input: Value::Null,
                        metadata: Value::Null,
                        started: None,
                        began: began(content),
                        watch: None,
                    });
                    if content["state"]["status"] == "running" {
                        call.input = content["state"]["input"].clone();
                        call.metadata = content["state"]["metadata"].clone();
                    }
                }
                _ => {}
            }
        }
    }

    fn folder(&self) -> String {
        match self.directory.as_str() {
            "" => self.api.as_ref().map(|api| api.folder().to_owned()).unwrap_or_default(),
            directory => directory.to_owned(),
        }
    }

    fn put(&mut self, shown: Shown) {
        self.put_at(shown, now());
    }

    fn put_at(&mut self, shown: Shown, at: u64) {
        if let Some(whole) = shown.whole {
            self.shared.keep_output(&shown.id, whole);
        }
        self.cx.put_at(shown.id, shown.what, at);
    }

    /// A turn was stopped. Unless something is said in its place, what waits is held back.
    fn stopped(&mut self, session: &str) {
        if self.shared.state().replacing.remove(session) {
            return;
        }
        // An app from before shows a held message as one that waits, with no way to send it.
        if !self.cx.shows_held() {
            return;
        }
        let ids = self.cx.queued(session);
        if let Some(api) = self.api.clone().filter(|_| !ids.is_empty()) {
            let (cx, shared) = (self.cx.clone(), self.shared.clone());
            self.tasks.spawn(held::hold(cx, api, shared, session.to_owned(), ids));
        }
    }

    /// Something that the person said, which may still wait.
    fn said(&mut self, id: &str, payload: &Value, queued: bool) {
        let text = payload["text"].as_str().unwrap_or_default().to_owned();
        let what = What::Said { text, files: items::files(payload), queued, held: false };
        if queued {
            self.queued.insert(id.to_owned(), what.clone());
        }
        self.cx.put(id, what);
        self.goes_on();
    }

    fn event(&mut self, event: Value) {
        let kind = event["type"].as_str().unwrap_or_default();
        let data = &event["data"];
        let listed = ["command", "model", "agent", "skill", "session"];
        let changed = |what: &&str| kind.strip_prefix(*what).is_some_and(|end| end == ".updated");
        let conversations = [
            "session.renamed",
            "session.created",
            "session.deleted",
            "session.archived",
            "session.unarchived",
        ];
        if listed.iter().any(changed) || conversations.contains(&kind) {
            self.stale.get_or_insert_with(|| Instant::now() + SOON);
        }
        let session = data["sessionID"].as_str().unwrap_or_default();
        let shown = self.shared.state().session.as_deref() == Some(session);
        match kind {
            // While the history is read, what waits isn't all known: the stop is taken with the
            // replay, after what was said before it.
            "session.execution.interrupted" => {
                if !(shown && self.loading.is_some()) {
                    self.stopped(session);
                }
            }
            // A stop that "Interrupt and send" asked for is over with the turn, however it ended.
            _ if kind.starts_with("session.execution.") => {
                self.shared.state().replacing.remove(session);
            }
            _ => {}
        }
        if self.turns.event(kind, data) {
            if shown && kind.starts_with("session.execution.") {
                match &mut self.loading {
                    Some(held) => held.push(event),
                    None => self.turn(kind, session),
                }
            }
            self.publish();
            return;
        }
        if !shown {
            return;
        }
        if let Some(held) = &mut self.loading {
            held.push(event);
            return;
        }
        let message = data["assistantMessageID"].as_str().unwrap_or_default();
        let ordinal = data["ordinal"].as_u64().unwrap_or_default();
        let text = data["text"].as_str().unwrap_or_default();
        match kind {
            // Says which model and agent a turn uses, also when nobody picked them.
            "session.step.started" => {
                let model = model_of(&data["model"]);
                if let Some(agent) = data["agent"].as_str() {
                    let mut state = self.shared.state();
                    state.agent = agent.to_owned();
                    state.model = model;
                }
                self.publish();
            }
            "session.inbox.enqueued" if data["item"]["type"] == "user" => {
                let id = data["inboxID"].as_str().unwrap_or_default();
                let item = &data["item"];
                self.said(id, &item["payload"], item["delivery"] == "queue");
            }
            "session.inbox.delivered" => {
                let id = data["inboxID"].as_str().unwrap_or_default();
                self.shared.state().taking.remove(id);
                let waited = self.queued.remove(id);
                // A phone's message is shown as the phone wrote it.
                if !self.cx.took(id)
                    && let Some(What::Said { text, files, .. }) = waited
                {
                    self.cx.put(id, What::Said { text, files, queued: false, held: false });
                }
            }
            "session.inbox.cancelled" => {
                let id = data["inboxID"].as_str().unwrap_or_default();
                let waited = self.queued.remove(id).is_some();
                if self.shared.state().taking.contains_key(id) {
                    held::confirmed(&self.cx, &self.shared, id);
                    self.shared.state().taking.remove(id);
                } else if waited {
                    let text = "A queued message was taken back.".to_owned();
                    self.cx.put(id, What::Note { text, bad: false });
                }
            }
            "session.text.started" => {
                self.show_thoughts();
                self.texts.insert(items::part(message, 't', ordinal), String::new());
                self.cx.line("Writing");
            }
            "session.text.delta" => {
                let id = items::part(message, 't', ordinal);
                let delta = data["delta"].as_str().unwrap_or_default();
                self.texts.entry(id.clone()).or_default().push_str(delta);
                self.dirty.insert(id);
                self.flush.get_or_insert_with(|| Instant::now() + FLUSH);
            }
            "session.text.ended" => {
                let id = items::part(message, 't', ordinal);
                self.texts.remove(&id);
                self.dirty.remove(&id);
                if !text.trim().is_empty() {
                    self.words = items::line(text.trim(), 120);
                    if let Some(turn) = &mut self.making {
                        turn.reply.push_str(text);
                        turn.reply.push('\n');
                    }
                    self.links.look(&self.cx, text);
                    self.cx.put(id, What::Wrote { text: text.to_owned(), writing: false });
                }
            }
            "session.reasoning.delta" => {
                let id = items::part(message, 'r', ordinal);
                let delta = data["delta"].as_str().unwrap_or_default();
                self.thoughts.entry(id).or_default().push_str(delta);
            }
            "session.reasoning.ended" => {
                let id = items::part(message, 'r', ordinal);
                self.thoughts.remove(&id);
                if !text.trim().is_empty() {
                    self.cx.put(id, What::Thought { text: text.to_owned() });
                }
            }
            "session.tool.input.started" => {
                self.show_thoughts();
                let id = data["id"].as_str().unwrap_or_default();
                let name = data["name"].as_str().unwrap_or_default().to_owned();
                let call = Call {
                    row: items::call_row(message, id),
                    name,
                    input: Value::Null,
                    metadata: Value::Null,
                    started: Some(Instant::now()),
                    began: SystemTime::now(),
                    watch: None,
                };
                self.calls.insert(id.to_owned(), call);
            }
            "session.tool.called" | "session.tool.progress" => self.running(kind, data),
            "session.tool.success" => self.ended(data, "completed"),
            "session.tool.failed" => self.ended(data, "error"),
            "session.step.failed" if data["error"]["type"] != "aborted" => {
                let text = data["error"]["message"].as_str().unwrap_or("Something went wrong.");
                let what = What::Note { text: text.to_owned(), bad: true };
                self.cx.put(format!("{message}:error"), what);
            }
            "session.compaction.ended" | "session.shell.ended" => self.load(),
            "session.model.selected" => {
                self.shared.state().model = model_of(&data["model"]);
                self.publish();
            }
            "session.agent.selected" => {
                if let Some(agent) = data["agent"].as_str() {
                    self.shared.state().agent = agent.to_owned();
                    self.publish();
                }
            }
            "session.renamed" => {
                self.title = data["title"].as_str().unwrap_or_default().to_owned();
            }
            _ => {}
        }
    }

    /// A turn of the conversation on the screen starts or ends.
    fn turn(&mut self, kind: &str, session: &str) {
        if kind == "session.execution.started" {
            self.words.clear();
            self.making = Some(self.making_since(SystemTime::now()));
        } else {
            self.finish_texts();
            self.turns.line(kind, &self.words);
            if let Some(turn) = self.making.take() {
                made::show(&self.cx, &format!("{session}-{}", now()), turn);
            }
        }
    }

    /// Nothing done yet in a turn that started then.
    fn making_since(&self, since: SystemTime) -> made::Turn {
        made::Turn {
            folder: self.folder().into(),
            since,
            reply: String::new(),
            named: Vec::new(),
            shown: Vec::new(),
        }
    }

    /// What a turn that goes on had done before we looked, for the files that it made.
    fn made_so_far(&self, newest_first: &[Value]) -> Option<made::Turn> {
        let start = newest_first.iter().position(|message| message["type"] == "user")?;
        let since = newest_first[start]["time"]["created"].as_u64()?;
        let mut turn = self.making_since(UNIX_EPOCH + Duration::from_millis(since));
        for message in newest_first[..start].iter().rev() {
            for content in message["content"].as_array().into_iter().flatten() {
                let state = &content["state"];
                match content["type"].as_str() {
                    Some("text") => {
                        turn.reply.push_str(content["text"].as_str().unwrap_or_default());
                        turn.reply.push('\n');
                    }
                    Some("tool") if state["status"] == "completed" => {
                        let name = content["name"].as_str().unwrap_or_default();
                        let (input, metadata) = (&state["input"], &state["metadata"]);
                        name_files(&mut turn, name, input, metadata, began(content));
                    }
                    _ => {}
                }
            }
        }
        Some(turn)
    }

    fn flush(&mut self) {
        self.flush = None;
        for id in self.dirty.drain() {
            if let Some(text) = self.texts.get(&id) {
                self.cx.put(id, What::Wrote { text: text.clone(), writing: true });
            }
        }
    }

    /// The thinking so far, before what follows it gets a row.
    fn show_thoughts(&self) {
        for (id, text) in &self.thoughts {
            if !text.trim().is_empty() {
                self.cx.put(id.clone(), What::Thought { text: text.clone() });
            }
        }
    }

    /// Text that was cut off stays as far as it came.
    fn finish_texts(&mut self) {
        self.flush = None;
        self.dirty.clear();
        self.thoughts.clear();
        for (id, text) in self.texts.drain() {
            if !text.trim().is_empty() {
                self.cx.put(id, What::Wrote { text, writing: false });
            }
        }
    }

    /// Puts a call as it stands.
    fn show(&mut self, id: &str, status: &str, content: &Value, error: &Value) {
        let folder = self.folder();
        let Some(call) = self.calls.get(id) else { return };
        let tool = Tool {
            id: &call.row,
            name: &call.name,
            input: &call.input,
            status,
            content,
            metadata: &call.metadata,
            error,
        };
        let took = call.started.map(|at| at.elapsed().as_millis() as u64);
        for shown in items::tool(&tool, &folder, took) {
            self.put(shown);
        }
    }

    /// The call has its input, or says more about where it is.
    fn running(&mut self, kind: &str, data: &Value) {
        let id = data["id"].as_str().unwrap_or_default();
        let Some(call) = self.calls.get_mut(id) else { return };
        if kind == "session.tool.called" {
            call.input = data["input"].clone();
            call.began = SystemTime::now();
            self.cx.line(items::doing(&call.name, &call.input));
        } else {
            call.metadata = data["metadata"].clone();
        }
        let shell = data["metadata"]["shellID"].as_str().map(str::to_owned);
        let folder = self.folder();
        let Some(call) = self.calls.get_mut(id) else { return };
        let api = self.api.as_ref().map(|api| api.in_folder(&folder));
        if let (Some(shell), Some(api), None) = (shell, api, &call.watch) {
            let (news, call_id) = (self.news.clone(), id.to_owned());
            call.watch = Some(self.tasks.spawn(watch(api, shell, call_id, news)));
        }
        self.show(id, "running", &Value::Null, &Value::Null);
    }

    /// More output from a command that runs.
    fn output(&mut self, id: &str, output: &str) {
        self.links.look(&self.cx, output);
        let content = json!([{ "type": "text", "text": output }]);
        self.show(id, "running", &content, &Value::Null);
    }

    fn ended(&mut self, data: &Value, status: &str) {
        let id = data["id"].as_str().unwrap_or_default();
        let Some(call) = self.calls.get_mut(id) else { return };
        if !data["metadata"].is_null() {
            call.metadata = data["metadata"].clone();
        }
        // A command that was turned down ran nothing. One that was stopped had output.
        if (status == "completed" || call.watch.is_some())
            && let Some(turn) = &mut self.making
        {
            name_files(turn, &call.name, &call.input, &call.metadata, call.began);
        }
        self.links.look(&self.cx, &items::words(&data["content"]));
        self.show(id, status, &data["content"], &data["error"]);
        self.calls.remove(id);
    }

    fn load_catalog(&mut self) {
        self.stale = None;
        let Some(api) = self.api.clone() else { return };
        let news = self.news.clone();
        self.tasks.spawn(async move {
            let folder = api.folder().to_owned();
            let sessions = [
                ("limit", "20"),
                ("order", "desc"),
                ("parentID", "null"),
                ("directory", folder.as_str()),
            ];
            let (models, agents, commands, skills, sessions) = tokio::join!(
                api.list("/api/model"),
                api.list("/api/agent"),
                api.list("/api/command"),
                api.list("/api/skill"),
                api.search("/api/session", &sessions),
            );
            let catalog = Catalog {
                models: models.unwrap_or_default(),
                agents: agents.unwrap_or_default(),
                commands: commands.unwrap_or_default(),
                skills: skills.unwrap_or_default(),
                sessions: sessions.unwrap_or_default(),
            };
            let _ = news.send(News::Catalog(catalog));
        });
    }

    /// Sends the palette and whether words can wait in a queue.
    fn publish(&mut self) {
        // While it starts, what starting() put there stays.
        if self.shared.state().starting {
            return;
        }
        // Stop and the queue are about the conversation on the screen, not one in another tab.
        let (session, agent, model, working, quits) = {
            let state = self.shared.state();
            let working = state.session.as_ref().is_some_and(|shown| state.busy.contains(shown));
            let (agent, model) = (state.agent.clone(), state.model.clone());
            (state.session.clone(), agent, model, working, state.quits)
        };
        self.cx.can_queue(working);
        let now = Now {
            session: session.as_deref(),
            agent: &agent,
            model: model.as_ref(),
            working,
            time: now(),
            quits,
        };
        self.cx.commands(palette::commands(&self.catalog, &now));
    }
}

/// Provider and model of a `Model.Ref`.
fn model_of(model: &Value) -> Option<(String, String)> {
    let (provider, id) = (model["providerID"].as_str()?, model["id"].as_str()?);
    Some((provider.to_owned(), id.to_owned()))
}

/// Reads what a running command has printed, as it prints it.
async fn watch(api: Api, shell: String, call: String, news: mpsc::UnboundedSender<News>) {
    let (mut output, mut cursor) = (String::new(), 0);
    loop {
        sleep(OUTPUT_EVERY).await;
        let path = format!("/api/shell/{shell}/output?cursor={cursor}");
        let Ok(more) = api.get_here(&path).await else { return };
        let text = more["output"].as_str().unwrap_or_default();
        cursor = more["cursor"].as_u64().unwrap_or(cursor);
        if text.is_empty() {
            continue;
        }
        output.push_str(text);
        if output.len() > OUTPUT {
            let mut cut = output.len() - OUTPUT;
            while !output.is_char_boundary(cut) {
                cut += 1;
            }
            output.drain(..cut);
        }
        let call = call.clone();
        if news.send(News::Output { call, output: output.clone() }).is_err() {
            return;
        }
    }
}

/// The last item of a history that is in the conversation already, of those that the person didn't
/// say. A message of theirs is in it from when it was queued, which can be before replies that it
/// was taken after: those must not count as older than it.
fn newest_held(listed: &[(Shown, u64)], held: &[bool]) -> Option<usize> {
    let ours = |((shown, _), held): (&(Shown, u64), &bool)| {
        *held && !matches!(shown.what, What::Said { .. })
    };
    listed.iter().zip(held).rposition(ours)
}

/// When a call of a conversation that is read began.
fn began(content: &Value) -> SystemTime {
    let time = &content["time"];
    let at = time["ran"].as_u64().or_else(|| time["created"].as_u64()).unwrap_or_else(now);
    UNIX_EPOCH + Duration::from_millis(at)
}

/// A command, or a script that was written, may make the files that it names. What was written
/// shows already.
fn name_files(turn: &mut made::Turn, tool: &str, input: &Value, metadata: &Value, at: SystemTime) {
    let text = |key: &str| input[key].as_str();
    match tool {
        "shell" => {
            let folder = turn.folder.join(text("workdir").unwrap_or_default());
            let command = text("command").unwrap_or_default();
            turn.named.extend(made::in_command(command, &folder, at, &turn.shown));
        }
        "write" => {
            let path = Path::new(text("path").or_else(|| text("filePath")).unwrap_or_default());
            let content = text("content").unwrap_or_default();
            turn.named.extend(made::in_text(path, content, &turn.folder, at));
            turn.shown.push(turn.folder.join(path));
        }
        _ => {
            for file in metadata["files"].as_array().into_iter().flatten() {
                let path = Path::new(file["file"].as_str().unwrap_or_default());
                let added = made::added(file["patch"].as_str().unwrap_or_default());
                turn.named.extend(made::in_text(path, &added, &turn.folder, at));
                turn.shown.push(turn.folder.join(path));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_queued_message_taken_while_kr_was_away_hides_no_reply() {
        // A reply that the phone has, the one that came while kr was away, and the message that
        // waited: the phone has had it since it was queued.
        let messages = [
            json!({"id": "msg_1", "type": "assistant", "content": [{"type": "text", "text": "A"}]}),
            json!({"id": "msg_2", "type": "assistant", "content": [{"type": "text", "text": "B"}]}),
            json!({"id": "msg_3", "type": "user", "text": "queued"}),
        ];
        let listed: Vec<(Shown, u64)> = messages
            .iter()
            .flat_map(|message| items::message(message, "/w"))
            .map(|shown| (shown, 0))
            .collect();
        assert_eq!(listed.len(), 3);
        assert_eq!(newest_held(&listed, &[true, false, true]), Some(0));
    }

    /// The shapes that OpenCode 2 gives for its tools.
    #[test]
    fn a_turn_names_what_its_commands_and_scripts_make() {
        let (since, at) = (UNIX_EPOCH, UNIX_EPOCH + Duration::from_secs(1));
        let mut turn = made::Turn {
            folder: "/w".into(),
            since,
            reply: String::new(),
            named: Vec::new(),
            shown: Vec::new(),
        };
        let write = json!({ "path": "/w/plot.py", "content": "savefig('chart.png')" });
        name_files(&mut turn, "write", &write, &Value::Null, at);
        let patch =
            "--- plot.py\n+++ plot.py\n@@ -1 +1 @@\n-savefig('chart.png')\n+savefig('bars.png')";
        let files = json!({ "files": [{ "file": "/w/plot.py", "patch": patch }] });
        name_files(&mut turn, "edit", &Value::Null, &files, at);
        let shell = json!({ "command": "python3 ../plot.py a.pdf", "workdir": "out" });
        name_files(&mut turn, "shell", &shell, &Value::Null, at);
        let mut named = made::in_text(Path::new("/w/plot.py"), "chart.png", Path::new("/w"), at);
        named.extend(made::in_text(Path::new("/w/plot.py"), "bars.png", Path::new("/w"), at));
        named.extend(made::in_command(
            "python3 plot.py a.pdf",
            Path::new("/w/out"),
            at,
            &["/w/plot.py".into()],
        ));
        // In quotes a name is found once more.
        turn.named.dedup();
        assert_eq!(turn.named, named);
        assert_eq!(began(&json!({ "time": { "ran": 1000, "completed": 2000 } })), at);
    }
}
