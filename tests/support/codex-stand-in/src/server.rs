//! The application server: `codex app-server --listen stdio://`.
//!
//! One JSON document per line on standard input and output. It answers the requests a terminal
//! starts a session with, in the order the pinned release requires them, runs one turn that starts
//! the configured command and asks for one approval, and finishes the turn when the approval is
//! answered.

use std::collections::{BTreeMap, BTreeSet};
use std::process::Stdio;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::process::{Child, Command};
#[cfg(unix)]
use tokio::signal::unix::{Signal, SignalKind, signal};

use crate::contract::{Contract, Frame, RELEASE, Side};
use crate::variants::{SPEAK_VARIABLE, Variants, padded};

/// The identifier of the approval the server asks for.
const APPROVAL: &str = "approval-1";

/// The identifier of the second approval, under `two-approvals`.
const SECOND_APPROVAL: &str = "approval-2";

/// The program's argument that makes it lead a session of its own and run a command in it.
#[cfg(unix)]
pub const EXEC_IN_NEW_SESSION: &str = "--exec-in-new-session";

/// Where a connection is in the handshake.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// Nothing has been said.
    Fresh,
    /// `initialize` was answered and `initialized` has not come.
    Initializing,
    /// The session is open.
    Ready,
}

/// The words that run `command` in the system's shell: `/bin/sh -c` on Unix, `cmd.exe /d /c` on
/// Windows, where `/d` leaves out the shell's start-up commands.
fn shell(command: String) -> Vec<String> {
    let (program, switches): (&str, &[&str]) = if cfg!(windows) {
        ("cmd.exe", &["/d", "/c"])
    } else {
        ("/bin/sh", &["-c"])
    };
    std::iter::once(program)
        .chain(switches.iter().copied())
        .map(str::to_owned)
        .chain([command])
        .collect()
}

/// A command the server started, and what ends everything it started: the process group it leads
/// on Unix, the job it runs in on Windows.
struct Started {
    child: Child,
    /// Whether the command leads a process group of its own.
    #[cfg(unix)]
    leads_group: bool,
    /// The job the command runs in, where it has one of its own.
    #[cfg(windows)]
    job: Option<crate::job::Job>,
}

impl Started {
    /// Starts `words` with nothing on its standard streams. A command that leads a group runs in a
    /// session of its own: the program runs itself in one, which the command then leads, and a
    /// session leader leads a process group too.
    #[cfg(unix)]
    fn start(words: &[String], leads_group: bool) -> std::io::Result<Self> {
        let mut command = if leads_group {
            let mut command = Command::new(std::env::current_exe().expect("this program's path"));
            command.arg(EXEC_IN_NEW_SESSION).args(words);
            command
        } else {
            let mut command = Command::new(&words[0]);
            command.args(&words[1..]);
            command
        };
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        Ok(Self {
            child: command.spawn()?,
            leads_group,
        })
    }

    /// Ends the command, and then what it started where it leads a group. A command that has not
    /// yet made its session has no group to end, and ending it first is what leaves nothing for
    /// it to start.
    #[cfg(unix)]
    fn end(&mut self) {
        let leader = self.child.id().and_then(|pid| i32::try_from(pid).ok());
        let _ = self.child.start_kill();
        if self.leads_group
            && let Some(group) = leader.and_then(rustix::process::Pid::from_raw)
        {
            let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
        }
    }

    /// Starts `words` with nothing on its standard streams. A command that leads a group is
    /// created suspended and joins a job of its own before it runs, as the pinned release's server
    /// starts one. Where the job cannot be made or the command cannot join it, the command runs
    /// outside a job of its own, and the reason is said on the error stream.
    #[cfg(windows)]
    fn start(words: &[String], leads_group: bool, job_stays_open: bool) -> std::io::Result<Self> {
        use crate::job::{CREATE_SUSPENDED, Job, resume};

        let mut command = Command::new(&words[0]);
        command
            .args(&words[1..])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if leads_group {
            command.creation_flags(CREATE_SUSPENDED);
        }
        let mut child = command.spawn()?;
        let mut job = None;
        if leads_group {
            let Some(process) = child.raw_handle() else {
                let _ = child.start_kill();
                return Err(std::io::Error::other("the command has no handle"));
            };
            match Job::create(job_stays_open) {
                Ok(made) => match made.assign(process) {
                    Ok(()) => job = Some(made),
                    Err(error) => {
                        eprintln!("stand-in: the command is outside a job of its own: {error}");
                    }
                },
                Err(error) => eprintln!("stand-in: no job was made: {error}"),
            }
            if let Err(error) = resume(process) {
                let _ = child.start_kill();
                return Err(error);
            }
        }
        Ok(Self { child, job })
    }

    /// Ends the command, and every process in its job where it has one.
    #[cfg(windows)]
    fn end(&mut self) {
        let _ = self.child.start_kill();
        if let Some(job) = &self.job {
            job.terminate();
        }
    }
}

/// The turn that is running, and the approval it waits on.
struct Running {
    thread: String,
    turn: String,
    approval: Option<String>,
    /// The command the turn's input asked to run and the approval asks about: it runs once when the
    /// approval is accepted, and the turn completes when it ends. A turn with none completes with
    /// the approval's answer.
    command: Option<String>,
}

struct Server {
    contract: Contract,
    variants: Variants,
    out: tokio::io::Stdout,
    phase: Phase,
    /// The thread the server started, once it has.
    thread: Option<String>,
    /// The terminal's requests the server has not answered, by identifier.
    received: BTreeMap<String, String>,
    /// The server's own requests the terminal has not answered, by identifier.
    sent: BTreeMap<String, String>,
    commands: Vec<Started>,
    /// The place in `commands` of the command whose end completes the running turn.
    awaited: Option<usize>,
    /// Whether the second approval has been asked, under `two-approvals`.
    second_asked: bool,
    /// The threads the server has made, and whether its one client is subscribed to each.
    threads: BTreeMap<String, bool>,
    /// The names saved conversations are resumed by, and the thread each stands for.
    names: BTreeMap<String, String>,
    /// How many threads and how many turns the server has made, for the identifiers it gives them.
    threads_made: u32,
    turns_made: u32,
    /// The threads and turns the terminal started for its own purposes (the title of a
    /// conversation), which are numbered apart from the conversation's own, and the threads among
    /// those the server keeps no record of.
    hidden_made: u32,
    hidden_turns: u32,
    ephemeral: BTreeSet<String>,
    /// The turn that is running, until it completes.
    running: Option<Running>,
    /// The approvals the server cleared itself, whose late answers it takes and ignores.
    cleared: BTreeSet<String>,
}

fn thread(id: &str) -> Value {
    marked_thread(id, false, None)
}

/// A thread as the server describes it, with the two members that say what it is for: whether it
/// is kept, and the source the request that started it named.
fn marked_thread(id: &str, ephemeral: bool, source: Option<&str>) -> Value {
    json!({
        "cliVersion": RELEASE,
        "createdAt": 0,
        "cwd": "/",
        "ephemeral": ephemeral,
        "threadSource": source,
        "id": id,
        "modelProvider": "stand-in",
        "preview": "",
        "projectId": null,
        "sessionId": "session-1",
        "source": "appServer",
        "status": { "type": "idle" },
        "turns": [],
        "updatedAt": 0
    })
}

fn turn(id: &str, status: &str) -> Value {
    json!({ "id": id, "items": [], "status": status })
}

/// What a request that opens a thread answers with.
fn opened(thread: Value) -> Value {
    json!({
        "approvalPolicy": "on-request",
        "approvalsReviewer": "user",
        "cwd": "/",
        "model": "stand-in",
        "modelProvider": "stand-in",
        "sandbox": { "type": "dangerFullAccess" },
        "thread": thread
    })
}

impl Server {
    /// Writes one frame, after checking that the pinned release could have written it.
    async fn send(&mut self, frame: Value) {
        match self.contract.check(Side::Server, &frame, &self.received) {
            Ok(Frame::Response { id, .. } | Frame::Failure { id, .. }) => {
                self.received.remove(&id);
            }
            Ok(_) => {}
            Err(why) => {
                eprintln!(
                    "stand-in: the server would write a frame the pinned release does not: {why}: \
                     {frame}"
                );
                std::process::exit(3);
            }
        }
        let mut line = frame.to_string();
        line.push('\n');
        if self.out.write_all(line.as_bytes()).await.is_err() || self.out.flush().await.is_err() {
            self.finish().await;
        }
    }

    /// Writes one notification once the file `STAND_IN_SPEAK` names exists, and leaves a file
    /// beside it that says whether the write went; a write that fails ends the server's commands,
    /// as every write that fails does.
    async fn speak(&mut self, release: &std::path::Path) {
        let frame = json!({
            "method": "remoteControl/status/changed",
            "params": {
                "status": "disabled",
                // More than a pipe holds, so the write goes only if the other end is read.
                "serverName": "x".repeat(300_000),
                "installationId": "00000000-0000-4000-8000-000000000000",
                "environmentId": null
            }
        });
        let mut line = frame.to_string();
        line.push('\n');
        let wrote =
            self.out.write_all(line.as_bytes()).await.is_ok() && self.out.flush().await.is_ok();
        // Written whole, then renamed into place, so that whoever sees the file reads all of it.
        let mut marker = release.as_os_str().to_owned();
        marker.push(".spoke");
        let mut part = marker.clone();
        part.push(".part");
        let _ = std::fs::write(&part, if wrote { "wrote" } else { "failed" });
        let _ = std::fs::rename(&part, marker);
        if !wrote {
            self.finish().await;
        }
    }

    /// Answers a request with an error.
    async fn refuse(&mut self, id: &Value, code: i64, message: &str) {
        self.send(json!({ "id": id, "error": { "code": code, "message": message } }))
            .await;
    }

    /// Ends the server's commands, each with what it started, and exits, as the pinned release
    /// does when it is told to.
    ///
    /// The command itself goes first and its group after it. A command that has not yet made its
    /// session has no group to end, and ending it first is what leaves nothing for it to start.
    async fn finish(&mut self) -> ! {
        // Said first, where a test that wants to know the server ended its commands itself, and
        // was not killed before it could, reads it. A reader that has gone does not stop the
        // server before it ends them.
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr(), "stand-in: ending its commands");
        for started in &mut self.commands {
            started.end();
        }
        for started in &mut self.commands {
            let _ = started.child.wait().await;
        }
        std::process::exit(0);
    }

    fn start_command(&mut self) {
        if let Some(words) = Variants::command() {
            self.run_command(&words);
        }
    }

    /// Starts `words` as a command of the server's, and returns its place in `commands` where it
    /// started.
    fn run_command(&mut self, words: &[String]) -> Option<usize> {
        let leads_group = !self.variants.command_shares_group;
        #[cfg(unix)]
        let started = Started::start(words, leads_group);
        #[cfg(windows)]
        let started = Started::start(words, leads_group, self.variants.job_stays_open);
        match started {
            Ok(started) => {
                // Said on the error stream, where a test that wants the command's identifier
                // reads it.
                let pid = started.child.id().unwrap_or_default();
                eprintln!("stand-in: started command {pid}");
                // Said after it, where a test that wants to know whether the command is in a job
                // of its own reads it: it is outside one where the job could not be made or joined.
                #[cfg(windows)]
                eprintln!(
                    "stand-in: command {pid} runs {} a job of its own",
                    if started.job.is_some() {
                        "in"
                    } else {
                        "outside"
                    }
                );
                self.commands.push(started);
                Some(self.commands.len() - 1)
            }
            Err(error) => {
                eprintln!("stand-in: the command could not start: {error}");
                None
            }
        }
    }

    /// Waits for the command whose end completes the running turn, for ever where there is none.
    async fn awaited_command_ends(&mut self) {
        match self.awaited {
            Some(place) => {
                let _ = self.commands[place].child.wait().await;
            }
            None => std::future::pending::<()>().await,
        }
    }

    /// The awaited command has ended: the turn it was run for completes.
    async fn finishes_the_turn_of_the_awaited_command(&mut self) {
        self.awaited = None;
        if let Some(running) = self.running.take() {
            self.send(json!({
                "method": "turn/completed",
                "params": { "threadId": running.thread, "turn": turn(&running.turn, "completed") }
            }))
            .await;
        }
    }

    /// Whether the agent's folder (`CODEX_HOME`) holds the record of `thread`, below
    /// `sessions/<year>/<month>/<day>`: a conversation an earlier server saved, which this one
    /// resumes as the pinned release resumes one from its files.
    fn recorded(thread: &str) -> bool {
        let Some(home) = std::env::var_os(crate::variants::CONFIG_VARIABLE) else {
            return false;
        };
        if thread.is_empty() || thread.contains('/') {
            return false;
        }
        let file = format!("rollout-{thread}.jsonl");
        let list = |directory: &std::path::Path| {
            std::fs::read_dir(directory)
                .into_iter()
                .flatten()
                .flatten()
                .map(|entry| entry.path())
                .collect::<Vec<_>>()
        };
        list(&std::path::Path::new(&home).join("sessions"))
            .iter()
            .flat_map(|year| list(year))
            .flat_map(|month| list(&month))
            .any(|day| day.join(&file).is_file())
    }

    /// Takes a frame the terminal wrote that the pinned release would not have written.
    async fn violation(&mut self, why: &str, frame: &Value) {
        eprintln!(
            "stand-in: the terminal wrote a frame the pinned release does not: {why}: {frame}"
        );
        // A request with an identifier the protocol has is answered, as a server answers a request
        // it cannot read. Anything else is a fault the terminal side cannot be told about.
        let answerable = match frame.get("id") {
            Some(id @ Value::String(_)) => Some(id.clone()),
            Some(id @ Value::Number(number)) if number.is_i64() => Some(id.clone()),
            _ => None,
        };
        match (answerable, frame.get("method")) {
            (Some(id), Some(_)) => {
                self.received.insert(id.to_string(), "invalid".to_owned());
                self.refuse(&id, -32602, &format!("invalid frame: {why}"))
                    .await;
            }
            _ => std::process::exit(3),
        }
    }

    /// Appends one line about a frame the terminal wrote to the file `STAND_IN_RECEIVED` names,
    /// where a test that wants to know what reached the server reads it.
    fn note_received(what: &str) {
        use std::io::Write as _;
        let Some(path) = std::env::var_os(crate::variants::RECEIVED_VARIABLE) else {
            return;
        };
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = writeln!(file, "{what}");
        }
    }

    async fn handle(&mut self, frame: Value) {
        let checked = match self.contract.check(Side::Terminal, &frame, &self.sent) {
            Ok(checked) => checked,
            Err(why) => return self.violation(&why, &frame).await,
        };
        match &checked {
            Frame::Request { id, method } => {
                Self::note_received(&format!("request {id} {method}"));
                // What the request carried, for a case that wants to know it was written whole.
                Self::note_received(&format!("params {method} {}", frame["params"]));
            }
            Frame::Response { id, .. } | Frame::Failure { id, .. } => {
                Self::note_received(&format!("response {id}"));
            }
            Frame::Notification { method } => {
                Self::note_received(&format!("notification {method}"))
            }
        }
        match checked {
            Frame::Request { id, method } => {
                self.received.insert(id.clone(), method.clone());
                let id_value: Value = serde_json::from_str(&id).expect("an identifier");
                self.request(&id_value, &method, &frame).await;
            }
            Frame::Notification { method } => {
                // The only notification a terminal writes, and only once, after `initialize`.
                if method == "initialized" && self.phase == Phase::Initializing {
                    self.phase = Phase::Ready;
                } else {
                    eprintln!("stand-in: {method} came when the pinned release does not take it");
                    std::process::exit(3);
                }
            }
            Frame::Response { id, method } | Frame::Failure { id, method } => {
                self.sent.remove(&id);
                // An approval the server cleared itself is answered late by a terminal that had
                // not read that yet: the answer is taken and means nothing.
                if self.cleared.remove(&id) {
                    return;
                }
                if method == "item/commandExecution/requestApproval" {
                    // The server dies with its command running, once the approval is answered.
                    if self.variants.die_first {
                        std::process::exit(0);
                    }
                    // It says the request was answered, to every client it has, the one that
                    // answered it included.
                    let request: Value = serde_json::from_str(&id).expect("an identifier");
                    let (thread_id, turn_id) = self.running.as_ref().map_or_else(
                        || ("thread-1".to_owned(), "turn-1".to_owned()),
                        |running| (running.thread.clone(), running.turn.clone()),
                    );
                    self.send(json!({
                        "method": "serverRequest/resolved",
                        "params": { "threadId": thread_id, "requestId": request }
                    }))
                    .await;
                    // The command the turn asked to run runs once where the answer allows it, and
                    // the turn stays open until the command ends. Any other answer ends the turn
                    // with the command not run.
                    let asked = self
                        .running
                        .as_ref()
                        .and_then(|running| running.command.clone());
                    if let Some(command) = asked
                        && matches!(
                            frame["result"]["decision"].as_str(),
                            Some("accept" | "acceptForSession")
                        )
                        && let Some(place) = self.run_command(&shell(command))
                    {
                        self.awaited = Some(place);
                        if let Some(running) = &mut self.running {
                            running.approval = None;
                            running.command = None;
                        }
                        return;
                    }
                    if self.variants.two_approvals && !self.second_asked {
                        self.second_asked = true;
                        self.sent.insert(
                            json!(SECOND_APPROVAL).to_string(),
                            "item/commandExecution/requestApproval".to_owned(),
                        );
                        self.send(json!({
                            "id": SECOND_APPROVAL,
                            "method": "item/commandExecution/requestApproval",
                            "params": {
                                "itemId": "item-2",
                                "startedAtMs": 0,
                                "threadId": thread_id,
                                "turnId": turn_id
                            }
                        }))
                        .await;
                        return;
                    }
                    self.running = None;
                    self.send(json!({
                        "method": "turn/completed",
                        "params": { "threadId": thread_id, "turn": turn(&turn_id, "completed") }
                    }))
                    .await;
                }
            }
        }
    }

    async fn request(&mut self, id: &Value, method: &str, frame: &Value) {
        if method == "initialize" {
            if self.phase != Phase::Fresh {
                return self.refuse(id, -32600, "Already initialized").await;
            }
            self.phase = Phase::Initializing;
            self.send(json!({ "id": id, "result": {
                "userAgent": format!("codex-stand-in/{RELEASE}"),
                "codexHome": "/stand-in",
                "platformFamily": if cfg!(windows) { "windows" } else { "unix" },
                "platformOs": std::env::consts::OS
            }}))
            .await;
            self.send(json!({
                "method": "remoteControl/status/changed",
                "params": {
                    "status": "disabled",
                    "serverName": "stand-in",
                    "installationId": "00000000-0000-4000-8000-000000000000",
                    "environmentId": null
                },
                "emittedAtMs": 0
            }))
            .await;
            return;
        }
        if self.phase != Phase::Ready {
            return self.refuse(id, -32600, "Not initialized").await;
        }
        match method {
            "account/read" => {
                self.send(json!({ "id": id, "result": {
                    "account": null, "requiresOpenaiAuth": true
                }}))
                .await;
            }
            "config/read" => {
                self.send(json!({ "id": id, "result": { "config": {}, "origins": {} } }))
                    .await;
            }
            "thread/start" => {
                // A thread the terminal starts for its own purposes says so in the request, and
                // the server says so in its answer; nothing is kept of it.
                let params = &frame["params"];
                let ephemeral = params["ephemeral"].as_bool().unwrap_or(false);
                let source = params["threadSource"].as_str().map(str::to_owned);
                let made = if ephemeral {
                    self.hidden_made += 1;
                    format!("title-thread-{}", self.hidden_made)
                } else {
                    self.threads_made += 1;
                    format!("thread-{}", self.threads_made)
                };
                self.threads.insert(made.clone(), true);
                if ephemeral {
                    self.ephemeral.insert(made.clone());
                } else {
                    self.thread = Some(made.clone());
                }
                let started = marked_thread(&made, ephemeral, source.as_deref());
                self.send(json!({ "id": id, "result": opened(started.clone()) }))
                    .await;
                self.send(json!({
                    "method": "thread/started",
                    "params": { "thread": started }
                }))
                .await;
            }
            "thread/resume" => {
                let wanted = frame["params"]["threadId"].as_str().unwrap_or_default();
                // A saved conversation is resumed by its identifier or by the name it was given.
                let wanted = self.names.get(wanted).map_or(wanted, String::as_str);
                if !self.threads.contains_key(wanted) && !Self::recorded(wanted) {
                    return self.refuse(id, -32600, "thread not found").await;
                }
                let wanted = wanted.to_owned();
                self.threads.insert(wanted.clone(), true);
                self.thread = Some(wanted.clone());
                self.send(json!({ "id": id, "result": opened(thread(&wanted)) }))
                    .await;
            }
            "thread/fork" => {
                let from = frame["params"]["threadId"].as_str().unwrap_or_default();
                if !self.threads.contains_key(from) {
                    return self.refuse(id, -32600, "thread not found").await;
                }
                let source = frame["params"]["threadSource"].as_str().map(str::to_owned);
                self.threads_made += 1;
                let made = format!("thread-{}", self.threads_made);
                self.threads.insert(made.clone(), true);
                self.thread = Some(made.clone());
                let forked = marked_thread(&made, false, source.as_deref());
                self.send(json!({ "id": id, "result": opened(forked.clone()) }))
                    .await;
                self.send(json!({
                    "method": "thread/started",
                    "params": { "thread": forked }
                }))
                .await;
            }
            "thread/unsubscribe" => {
                let wanted = frame["params"]["threadId"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                let status = match self.threads.get_mut(&wanted) {
                    None => "notLoaded",
                    Some(false) => "notSubscribed",
                    Some(subscribed) => {
                        *subscribed = false;
                        "unsubscribed"
                    }
                };
                self.send(json!({ "id": id, "result": { "status": status } }))
                    .await;
                // The last subscriber left, so the server unloads the thread and says so.
                if status == "unsubscribed" {
                    self.send(json!({
                        "method": "thread/closed",
                        "params": { "threadId": wanted }
                    }))
                    .await;
                }
            }
            "turn/steer" => self.steer(id, frame).await,
            "turn/interrupt" => self.interrupt(id, frame).await,
            "turn/start" => self.turn(id, frame).await,
            other => {
                self.refuse(id, -32601, &format!("the stand-in does not serve {other}"))
                    .await;
            }
        }
    }

    /// Steers the turn that is running, which the request has to name.
    async fn steer(&mut self, id: &Value, frame: &Value) {
        let params = &frame["params"];
        match &self.running {
            Some(running)
                if params["threadId"].as_str() == Some(running.thread.as_str())
                    && params["expectedTurnId"].as_str() == Some(running.turn.as_str()) =>
            {
                let turn_id = running.turn.clone();
                self.send(json!({ "id": id, "result": { "turnId": turn_id } }))
                    .await;
            }
            _ => {
                self.refuse(
                    id,
                    -32600,
                    "the expected turn is not the one that is running",
                )
                .await;
            }
        }
    }

    /// Stops the turn that is running, which the request has to name: the approval it waits on is
    /// cleared, and the turn completes as interrupted.
    async fn interrupt(&mut self, id: &Value, frame: &Value) {
        let params = &frame["params"];
        let matches = self.running.as_ref().is_some_and(|running| {
            params["threadId"].as_str() == Some(running.thread.as_str())
                && params["turnId"].as_str() == Some(running.turn.as_str())
        });
        if !matches {
            return self.refuse(id, -32600, "no such turn is running").await;
        }
        let running = self.running.take().expect("a running turn");
        self.send(json!({ "id": id, "result": {} })).await;
        if let Some(approval) = running.approval {
            // Still outstanding with the terminal, which may answer it late.
            let request: Value = serde_json::from_str(&approval).expect("an identifier");
            self.cleared.insert(approval);
            self.send(json!({
                "method": "serverRequest/resolved",
                "params": { "threadId": running.thread, "requestId": request }
            }))
            .await;
        }
        self.send(json!({
            "method": "turn/completed",
            "params": { "threadId": running.thread, "turn": turn(&running.turn, "interrupted") }
        }))
        .await;
    }

    /// Under `write-the-record`, writes the agent's record of the turn `turn_id` of `thread_id`,
    /// started by `request`: below `sessions/<year>/<month>/<day>` in the directory `CODEX_HOME`
    /// names, a line that marks the turn's start and a line that holds its prompt, in the file of
    /// the thread. Nothing is written for a turn whose input holds no text, or where `CODEX_HOME`
    /// is not set, or where it does not name a directory inside the run ([`crate::record`]).
    fn writes_the_record(request: &Value, thread_id: &str, turn_id: &str) {
        let Some(home) = std::env::var_os(crate::variants::CONFIG_VARIABLE) else {
            return;
        };
        let prompt = crate::variants::prompt_of(request);
        if prompt.trim().is_empty() {
            return;
        }
        let seconds = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs());
        let (year, month, day) = crate::variants::civil_date(seconds);
        let below = [
            "sessions".to_owned(),
            format!("{year:04}"),
            format!("{month:02}"),
            format!("{day:02}"),
        ];
        let lines = format!(
            "{}\n{}\n",
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":turn_id}}),
            json!({"type":"response_item","payload":{
                "type":"message","role":"user","content":[{"type":"input_text","text":prompt}]}}),
        );
        let written = crate::record::appends(
            &home,
            std::env::var_os(crate::record::TEMPORARY_VARIABLE).as_deref(),
            &below.iter().map(String::as_str).collect::<Vec<_>>(),
            &format!("rollout-{thread_id}.jsonl"),
            lines.as_bytes(),
        );
        if let Err(error) = written {
            eprintln!("stand-in: the record of {turn_id} could not be written: {error}");
        }
    }

    /// Under `answer-the-sum`, writes the sum a turn's input asks for as the agent's message of
    /// that turn, worked out from the input; says nothing for an input that asks none.
    async fn answers_the_sum(&mut self, request: &Value, thread_id: &str, turn_id: &str) {
        if !self.variants.answer_the_sum {
            return;
        }
        if let Some(sum) = crate::variants::sum_asked(request) {
            self.send(json!({
                "method": "item/agentMessage/delta",
                "params": {
                    "threadId": thread_id,
                    "turnId": turn_id,
                    "itemId": "item-1",
                    "delta": sum
                }
            }))
            .await;
        }
    }

    /// Starts the turn `turn_id` of `thread_id`, which asked to run `command`, and asks for the
    /// approval of that command. The command runs, once, when the approval allows it.
    async fn asks_to_run(&mut self, id: &Value, thread_id: &str, turn_id: &str, command: String) {
        let approval = format!("approval-{}", self.turns_made);
        let request = json!({
            "id": approval,
            "method": "item/commandExecution/requestApproval",
            "params": {
                "itemId": format!("item-{}", self.turns_made),
                "startedAtMs": 0,
                "threadId": thread_id,
                "turnId": turn_id,
                "command": command,
                "cwd": std::env::current_dir().unwrap_or_default().display().to_string()
            }
        });
        let asked = request["id"].to_string();
        self.running = Some(Running {
            thread: thread_id.to_owned(),
            turn: turn_id.to_owned(),
            approval: Some(asked.clone()),
            command: Some(command),
        });
        self.sent
            .insert(asked, "item/commandExecution/requestApproval".to_owned());
        self.send(json!({ "id": id, "result": { "turn": turn(turn_id, "inProgress") }}))
            .await;
        self.send(json!({
            "method": "turn/started",
            "params": { "threadId": thread_id, "turn": turn(turn_id, "inProgress") }
        }))
        .await;
        self.user_message(thread_id, turn_id).await;
        self.send(request).await;
    }

    /// Starts the turn `turn_id` of `thread_id`, which asked to run `command`, where the pinned
    /// release asks no question: the command runs at once, in the system's shell, and the turn
    /// ends when it does.
    #[cfg(unix)]
    async fn runs_without_asking(
        &mut self,
        id: &Value,
        thread_id: &str,
        turn_id: &str,
        command: String,
    ) {
        self.send(json!({ "id": id, "result": { "turn": turn(turn_id, "inProgress") }}))
            .await;
        self.send(json!({
            "method": "turn/started",
            "params": { "threadId": thread_id, "turn": turn(turn_id, "inProgress") }
        }))
        .await;
        self.user_message(thread_id, turn_id).await;
        self.running = Some(Running {
            thread: thread_id.to_owned(),
            turn: turn_id.to_owned(),
            approval: None,
            command: None,
        });
        match self.run_command(&shell(command)) {
            Some(place) => self.awaited = Some(place),
            None => self.finishes_the_turn_of_the_awaited_command().await,
        }
    }

    /// Says that the turn's input was taken as the next message of the thread, as the server does
    /// when a turn starts, under `write-the-record`.
    async fn user_message(&mut self, thread_id: &str, turn_id: &str) {
        // Only an agent that keeps a record of its turns, as the pinned one does, writes them.
        if !self.variants.write_the_record {
            return;
        }
        let item = json!({ "type": "userMessage", "id": format!("user-{turn_id}"), "content": [] });
        self.send(json!({
            "method": "item/started",
            "params": { "item": item, "startedAtMs": 0, "threadId": thread_id, "turnId": turn_id }
        }))
        .await;
        self.send(json!({
            "method": "item/completed",
            "params": { "item": item, "completedAtMs": 0, "threadId": thread_id, "turnId": turn_id }
        }))
        .await;
    }

    /// Runs the one turn of a thread the terminal started for its own purposes, to its end.
    async fn title_turn(&mut self, id: &Value, thread_id: &str) {
        self.hidden_turns += 1;
        let turn_id = format!("title-turn-{}", self.hidden_turns);
        self.send(json!({ "id": id, "result": { "turn": turn(&turn_id, "inProgress") }}))
            .await;
        self.send(json!({
            "method": "turn/started",
            "params": { "threadId": thread_id, "turn": turn(&turn_id, "inProgress") }
        }))
        .await;
        self.user_message(thread_id, &turn_id).await;
        self.send(json!({
            "method": "turn/completed",
            "params": { "threadId": thread_id, "turn": turn(&turn_id, "completed") }
        }))
        .await;
    }

    async fn turn(&mut self, id: &Value, frame: &Value) {
        let thread_id = frame["params"]["threadId"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        if !self.threads.contains_key(&thread_id) {
            return self.refuse(id, -32600, "thread not found").await;
        }
        // A turn on a thread the terminal started for its own purposes runs to its end at once,
        // and is no turn of the conversation: it is not counted, recorded or asked about.
        if self.ephemeral.contains(&thread_id) {
            return self.title_turn(id, &thread_id).await;
        }
        if self.variants.die_on_second_turn && self.turns_made >= 1 {
            std::process::exit(0);
        }
        self.turns_made += 1;
        let turn_id = format!("turn-{}", self.turns_made);
        if self.variants.write_the_record {
            Self::writes_the_record(frame, &thread_id, &turn_id);
        }
        // A turn whose input asks to run a command asks for that command's approval. On Unix it
        // asks only where the pinned release asks, and runs the command with no question where
        // the release does not.
        if let Some(command) = crate::variants::command_asked(frame) {
            #[cfg(unix)]
            {
                if !crate::variants::asks_first(&command) {
                    self.runs_without_asking(id, &thread_id, &turn_id, command)
                        .await;
                    return;
                }
            }
            self.asks_to_run(id, &thread_id, &turn_id, command).await;
            return;
        }
        // A turn after the first is one somebody else started, and it runs to its end at once: it
        // asks for nothing and starts nothing.
        if self.turns_made > 1 {
            self.send(json!({ "id": id, "result": { "turn": turn(&turn_id, "inProgress") }}))
                .await;
            self.send(json!({
                "method": "turn/started",
                "params": { "threadId": thread_id, "turn": turn(&turn_id, "inProgress") }
            }))
            .await;
            self.user_message(&thread_id, &turn_id).await;
            self.answers_the_sum(frame, &thread_id, &turn_id).await;
            self.send(json!({
                "method": "turn/completed",
                "params": { "threadId": thread_id, "turn": turn(&turn_id, "completed") }
            }))
            .await;
            return;
        }
        eprintln!("stand-in: turn started");
        self.start_command();
        if self.variants.no_turn_answer {
            // The terminal's request is read and nothing is ever answered.
            return;
        }
        let approval = json!({
            "id": if self.variants.colliding_ids { json!(crate::variants::TURN) } else { json!(APPROVAL) },
            "method": "item/commandExecution/requestApproval",
            "params": {
                "itemId": "item-1",
                "startedAtMs": 0,
                "threadId": thread_id,
                "turnId": turn_id
            }
        });
        let asked = approval["id"].to_string();
        self.running = Some(Running {
            thread: thread_id.clone(),
            turn: turn_id.clone(),
            approval: Some(asked.clone()),
            command: None,
        });
        let answer = json!({ "id": id, "result": { "turn": turn(&turn_id, "inProgress") }});
        let started = json!({
            "method": "turn/started",
            "params": { "threadId": thread_id, "turn": turn(&turn_id, "inProgress") }
        });
        self.sent
            .insert(asked, "item/commandExecution/requestApproval".to_owned());
        // The request for the approval goes before the answer to the terminal's own request when
        // the two share an identifier, so that both are outstanding at once.
        if self.variants.colliding_ids {
            self.send(approval).await;
            self.send(answer).await;
            self.send(started).await;
        } else {
            self.send(answer).await;
            self.send(started).await;
            self.user_message(&thread_id, &turn_id).await;
            self.send(approval).await;
        }
        if self.variants.colliding_ids {
            self.user_message(&thread_id, &turn_id).await;
        }
        self.answers_the_sum(frame, &thread_id, &turn_id).await;
        if let Some(size) = Variants::pad() {
            let text = padded(size, |text| {
                json!({
                    "method": "item/agentMessage/delta",
                    "params": {
                        "threadId": "thread-1",
                        "turnId": "turn-1",
                        "itemId": "item-1",
                        "delta": text
                    }
                })
                .to_string()
            });
            self.send(json!({
                "method": "item/agentMessage/delta",
                "params": {
                    "threadId": "thread-1",
                    "turnId": "turn-1",
                    "itemId": "item-1",
                    "delta": text
                }
            }))
            .await;
        }
    }
}

/// What tells the server to terminate: the signal of that name on Unix. Windows has no request
/// to terminate that a program can receive, only an end by force, so the server there is never
/// asked and waits for it for ever.
#[cfg(unix)]
struct Terminate(Signal);

#[cfg(windows)]
struct Terminate;

impl Terminate {
    /// Installs the handler for the request.
    #[cfg(unix)]
    fn install() -> Self {
        Self(signal(SignalKind::terminate()).expect("a handler for terminate"))
    }

    /// There is no handler to install.
    #[cfg(windows)]
    fn install() -> Self {
        Self
    }
}

/// Waits for the next request to terminate, for ever when there is none to wait for.
async fn terminated(terminate: &mut Terminate) {
    #[cfg(unix)]
    terminate.0.recv().await;
    #[cfg(windows)]
    {
        let _ = terminate;
        std::future::pending::<()>().await;
    }
}

/// Runs the server until its input ends, or for ever when it is told to ignore that.
///
/// The handler for terminate is installed before anything else is done, so that a program that
/// takes a while to start is not one a signal can kill before it is ready for it.
pub async fn run(variants: Variants) -> ! {
    let mut terminate = Terminate::install();
    Server::note_received("server started");
    let contract = Contract::pinned();
    if variants.report_environment {
        eprintln!(
            "stand-in: directory {}",
            std::env::current_dir().unwrap_or_default().display()
        );
        for (name, value) in std::env::vars_os() {
            eprintln!(
                "stand-in: variable {}={}",
                name.to_string_lossy(),
                value.to_string_lossy()
            );
        }
        eprintln!("stand-in: environment reported");
    }
    if variants.flood_stderr {
        tokio::task::spawn_blocking(|| {
            // Numbered, so that what is kept of it can be told from what came first.
            let mut written = 0_usize;
            let mut number = 0_u32;
            while written < 16 << 20 {
                let line = format!("stand-in noise {number} {}\n", "x".repeat(900));
                eprint!("{line}");
                written += line.len();
                number += 1;
            }
        });
    }
    let ignore_term = variants.ignore_term;
    let mut server = Server {
        contract,
        variants,
        out: tokio::io::stdout(),
        phase: Phase::Fresh,
        thread: None,
        received: BTreeMap::new(),
        sent: BTreeMap::new(),
        commands: Vec::new(),
        awaited: None,
        second_asked: false,
        threads: saved()
            .into_iter()
            .map(|(_, thread)| (thread, false))
            .collect(),
        names: saved()
            .into_iter()
            .filter(|(name, thread)| name != thread)
            .collect(),
        threads_made: 0,
        turns_made: 0,
        hidden_made: 0,
        hidden_turns: 0,
        ephemeral: BTreeSet::new(),
        running: None,
        cleared: BTreeSet::new(),
    };
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let speak = server
        .variants
        .write_when_released
        .then(|| std::env::var_os(SPEAK_VARIABLE).map(std::path::PathBuf::from))
        .flatten();
    let mut spoken = false;
    loop {
        tokio::select! {
            () = tokio::time::sleep(std::time::Duration::from_millis(20)), if !spoken && speak.is_some() => {
                if let Some(release) = speak.as_ref().filter(|release| release.exists()) {
                    spoken = true;
                    server.speak(release).await;
                }
            }
            () = terminated(&mut terminate) => {
                if !ignore_term {
                    server.finish().await;
                }
                if server.variants.spawn_late {
                    server.start_command();
                }
            }
            () = server.awaited_command_ends() => server.finishes_the_turn_of_the_awaited_command().await,
            line = lines.next_line() => match line {
                Ok(Some(line)) if line.trim().is_empty() => {}
                Ok(Some(line)) => match serde_json::from_str::<Value>(&line) {
                    Ok(frame) => server.handle(frame).await,
                    Err(error) => {
                        eprintln!("stand-in: a line that is not JSON: {error}");
                        std::process::exit(3);
                    }
                },
                Ok(None) | Err(_) => {
                    if server.variants.ignore_eof {
                        // The input has ended and the server goes on, still answering a terminate.
                        if server.variants.spawn_late {
                            server.start_command();
                        }
                        loop {
                            terminated(&mut terminate).await;
                            if !ignore_term {
                                server.finish().await;
                            }
                            if server.variants.spawn_late {
                                server.start_command();
                            }
                        }
                    }
                    server.finish().await;
                }
            }
        }
    }
}

/// Runs `words` in a session of its own, which it leads, in place of this program.
#[cfg(unix)]
pub fn exec_in_new_session(words: &[String]) -> ! {
    use std::os::unix::process::CommandExt as _;
    let _ = rustix::process::setsid();
    let error = std::process::Command::new(&words[0])
        .args(&words[1..])
        .exec();
    eprintln!("stand-in: {} could not run: {error}", words[0]);
    std::process::exit(127);
}

/// The saved conversations the server holds when it starts, each as the word a terminal resumes it
/// by and the thread it stands for: `id` is its own name, and `name=id` is a name given to it.
fn saved() -> Vec<(String, String)> {
    std::env::var(crate::variants::SAVED_VARIABLE)
        .unwrap_or_default()
        .split(',')
        .filter(|saved| !saved.is_empty())
        .map(|saved| match saved.split_once('=') {
            Some((name, thread)) => (name.to_owned(), thread.to_owned()),
            None => (saved.to_owned(), saved.to_owned()),
        })
        .collect()
}
