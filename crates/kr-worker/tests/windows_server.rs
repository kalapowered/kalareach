//! The application server a session starts on Windows, and how it is ended.
//!
//! The server here is the Codex stand-in, a real program speaking the pinned release's protocol,
//! started the way a session starts one: in a job of its own, inside the session's job, on private
//! pipes. The commands it starts run in jobs of their own, as the release's server runs them, so
//! each is a job nested under the server's. The ending is of the server's job: there is no request
//! to terminate on Windows, so a server that ignores the end of its input is ended by force when
//! the window is over. Build the stand-in before a package-scoped run
//! (`cargo build -p kr-codex-stand-in`); a run of the workspace builds it first.
//!
//! | Row | What is checked here |
//! | --- | --- |
//! | KR-REQ-07.60 | The server is started only as the record names it, with the presented environment less the two launch variables, in its job and the session's; it ends with its input and its commands with it; a dropped server leaves nothing; a session whose job has gone starts no server |
//! | KR-REQ-07.53 | Nothing is forced before the window is over |
//! | KR-REQ-07.66 | A server that ignores the end of its input is ended by force, and so is its command |
//! | KR-REQ-07.64 | A command's own job nests under the server's and the session's, and does not stop the launch or the ending |

#![cfg(windows)]

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use kr_ipc::identity::{ProcessState, process_state};
use kr_protocol::identity::ProcessStartIdentity;
use kr_protocol::scalars::Digest256;
use kr_worker::broker::server::{Emptiness, Ended, Owned, Server, ServerSpec};
use kr_worker::windows::job::{MemberReading, SessionJob, record};
use kr_worker::windows::launch::seams;
use sha2::{Digest as _, Sha256};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};

/// How long a wait for something to happen is given: the first start of a program that was just
/// built or copied can take the system most of a minute.
const LIVENESS: Duration = Duration::from_secs(180);

/// How long a wait for something that is prompt when the code is right is given.
const PROMPT: Duration = Duration::from_secs(30);

/// The five seconds an ending has before anything in it is forced.
const FIVE_SECONDS: Duration = Duration::from_secs(5);

/// A command that waits far longer than any case takes.
const PLAIN: &str = r#"["ping.exe", "-n", "120", "127.0.0.1"]"#;

/// The stand-in as a session would run it: a copy in a directory of its own, and what its digest
/// is. The directory is removed when the last case that holds the copy ends.
struct StandIn {
    directory: tempfile::TempDir,
    executable: PathBuf,
    digest: Digest256,
}

fn built_stand_in() -> PathBuf {
    let tests = std::env::current_exe().expect("this case's path");
    let built = tests
        .parent()
        .and_then(Path::parent)
        .expect("the directory the programs are built in")
        .join("codex-stand-in.exe");
    assert!(
        built.is_file(),
        "{} is not built; run `cargo build -p kr-codex-stand-in` first",
        built.display()
    );
    built
}

fn stand_in() -> Arc<StandIn> {
    static SHARED: Mutex<Weak<StandIn>> = Mutex::new(Weak::new());
    let mut shared = SHARED.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(copy) = shared.upgrade() {
        return copy;
    }
    let directory = tempfile::Builder::new()
        .prefix("kr-server-")
        .tempdir()
        .expect("a directory");
    let executable = directory.path().join("codex.exe");
    // Placed and started once where nothing is waited for: the first start of a program at a new
    // path is the one the system checks, and it can take most of a minute.
    let _ = kr_ipc::testing::place_and_start_once(&built_stand_in(), &executable, &["--version"]);
    let digest = Digest256::from_bytes(
        Sha256::digest(std::fs::read(&executable).expect("the copy is read")).into(),
    );
    let copy = Arc::new(StandIn {
        directory,
        executable,
        digest,
    });
    *shared = Arc::downgrade(&copy);
    copy
}

/// A session's job, recorded under a root shell's number that no process has.
struct Session {
    job: Arc<SessionJob>,
    root: u32,
}

fn session() -> Session {
    static NEXT: AtomicU32 = AtomicU32::new(0x7e00_0000);
    let job = Arc::new(SessionJob::create().expect("the session's job"));
    let root = NEXT.fetch_add(4, Ordering::SeqCst);
    record(root, &job);
    Session { job, root }
}

/// The environment a launch presents: what the stand-in is told, the two variables of the launch,
/// and what a program needs to find the system's own programs.
fn presented(variants: &str, command: &str) -> Vec<(OsString, OsString)> {
    let mut environment: Vec<(OsString, OsString)> = [
        ("STAND_IN", variants),
        ("STAND_IN_COMMAND", command),
        ("KR_REGISTRATION", "/not/for/the/server"),
        ("KR_CREDENTIAL", "not-for-the-server"),
    ]
    .into_iter()
    .map(|(name, value)| (OsString::from(name), OsString::from(value)))
    .collect();
    for name in ["PATH", "SystemRoot", "windir"] {
        environment.push((
            OsString::from(name),
            std::env::var_os(name).expect("a system variable"),
        ));
    }
    environment
}

fn arguments() -> [String; 3] {
    [
        "app-server".to_owned(),
        "--listen".to_owned(),
        "stdio://".to_owned(),
    ]
}

/// Held by every case while a start creates its process, and by the case that sets a hook on the
/// create alone, because the hook is process-wide.
static CREATES: tokio::sync::RwLock<()> = tokio::sync::RwLock::const_new(());

async fn start(stand_in: &StandIn, session: &Session, variants: &str, command: &str) -> Server {
    let environment = presented(variants, command);
    let _creating = CREATES.read().await;
    Server::start(
        &ServerSpec {
            executable: &stand_in.executable,
            digest: &stand_in.digest,
            arguments: &arguments(),
            directory: stand_in.directory.path(),
            presented: &environment,
        },
        session.root,
    )
    .await
    .expect("the server starts")
}

/// What the ending noted, as a session's record would.
#[derive(Default)]
struct Record {
    forced: Mutex<Vec<ProcessStartIdentity>>,
    unsignalled: Mutex<Vec<String>>,
}

impl Owned for Record {
    fn below(&self, _server: &ProcessStartIdentity) -> Vec<ProcessStartIdentity> {
        Vec::new()
    }

    fn left(&self, _process: &ProcessStartIdentity) -> bool {
        false
    }

    fn forced(&self, process: &ProcessStartIdentity) {
        self.forced
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(process.clone());
    }

    fn unsignalled(&self, process: &ProcessStartIdentity, why: &str) {
        self.unsignalled
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(format!("process {} was not ended: {why}", process.pid));
    }

    fn retired(&self, _root: &ProcessStartIdentity, _emptiness: Emptiness) {}
}

/// A session with the server up to the approval it asks for, which is when its command runs.
struct Conversation {
    lines: tokio::io::Lines<BufReader<kr_worker::broker::server::Output>>,
    input: kr_worker::broker::server::Input,
    approval: serde_json::Value,
}

async fn write(conversation: &mut Conversation, frame: &serde_json::Value) {
    conversation
        .input
        .write_all(format!("{frame}\n").as_bytes())
        .await
        .expect("the server reads");
}

async fn read(conversation: &mut Conversation) -> serde_json::Value {
    let line = tokio::time::timeout(LIVENESS, conversation.lines.next_line())
        .await
        .expect("the server writes")
        .expect("it is readable")
        .expect("it has not ended");
    serde_json::from_str(&line).expect("a frame")
}

async fn to_the_approval(server: &Server) -> Conversation {
    let (output, input) = server.take_pipes().expect("the pipes");
    let mut conversation = Conversation {
        lines: BufReader::new(output).lines(),
        input,
        approval: serde_json::Value::Null,
    };
    write(
        &mut conversation,
        &serde_json::json!({"id":"initialize","method":"initialize","params":{
            "clientInfo":{"name":"test","title":null,"version":"0"},
            "capabilities":{"experimentalApi":true,"requestAttestation":false,"optOutNotificationMethods":null}}}),
    )
    .await;
    assert_eq!(read(&mut conversation).await["id"], "initialize");
    assert_eq!(
        read(&mut conversation).await["method"],
        "remoteControl/status/changed"
    );
    write(
        &mut conversation,
        &serde_json::json!({"method":"initialized"}),
    )
    .await;
    write(
        &mut conversation,
        &serde_json::json!({"id":2,"method":"thread/start","params":{}}),
    )
    .await;
    assert!(read(&mut conversation).await["result"]["thread"]["id"].is_string());
    assert_eq!(read(&mut conversation).await["method"], "thread/started");
    write(
        &mut conversation,
        &serde_json::json!({"id":3,"method":"turn/start","params":{
            "threadId":"thread-1","input":[{"type":"text","text":"go","text_elements":[]}]}}),
    )
    .await;
    assert!(read(&mut conversation).await["result"]["turn"].is_object());
    assert_eq!(read(&mut conversation).await["method"], "turn/started");
    conversation.approval = read(&mut conversation).await;
    assert_eq!(
        conversation.approval["method"],
        "item/commandExecution/requestApproval"
    );
    conversation
}

/// The command the server started, as the system names it now: the process whose identifier the
/// server said on its error stream.
async fn command_of(server: &Server) -> ProcessStartIdentity {
    let started = Instant::now();
    loop {
        let said = server.error_tail().lines().find_map(|line| {
            line.strip_prefix("stand-in: started command ")
                .map(str::to_owned)
        });
        if let Some(pid) = said.and_then(|pid| pid.trim().parse::<u32>().ok())
            && let Ok(identity) = kr_ipc::identity::started_process_identity(pid)
        {
            return identity;
        }
        assert!(
            started.elapsed() < LIVENESS,
            "the server started no command"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn gone(process: &ProcessStartIdentity) -> bool {
    process_state(process) == ProcessState::Ended
}

/// Waits until the server's error stream has said `text`, and says whether it did. What the server
/// wrote is read by a task of its own, which is a moment behind.
async fn says(server: &Server, text: &str) -> bool {
    let started = Instant::now();
    while !server.error_tail().contains(text) {
        if started.elapsed() >= PROMPT {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    true
}

/// Watches `processes` from now on, and returns when each was first seen gone, in the order given.
fn watch_until_gone(processes: Vec<ProcessStartIdentity>) -> tokio::task::JoinHandle<Vec<Instant>> {
    tokio::spawn(async move {
        let mut seen: Vec<Option<Instant>> = vec![None; processes.len()];
        while seen.iter().any(Option::is_none) {
            for (process, at) in processes.iter().zip(seen.iter_mut()) {
                if at.is_none() && gone(process) {
                    *at = Some(Instant::now());
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        seen.into_iter().flatten().collect()
    })
}

/// A server ends with its input, and its command with it: nothing is forced or left.
#[tokio::test]
async fn kr_req_07_60_a_server_that_ends_with_its_input_leaves_nothing() {
    let stand_in = stand_in();
    let session = session();
    let server = start(&stand_in, &session, "", PLAIN).await;
    let _conversation = to_the_approval(&server).await;
    let command = command_of(&server).await;
    assert!(!gone(&command), "the command runs while the server does");
    let members = named(&[server.identity().clone(), command.clone()]);

    let record = Record::default();
    let retirement = server.retire(&record, Instant::now().into()).await;
    assert_eq!(retirement.ended, Ended::Input, "{retirement:?}");
    assert!(retirement.forced.is_empty(), "{:?}", retirement.forced);
    assert!(retirement.survivors.is_empty());
    assert_eq!(retirement.emptiness, Emptiness::Empty);
    // The ending waits on no handle of the command, so each is read until it reads ended.
    let lags = read_ended(&members, ENDS_BY).await;
    assert!(
        lags.iter().all(|lag| lag.state == ProcessState::Ended),
        "a member did not read ended within {ENDS_BY:?}: {lags:?}"
    );
}

/// A server that ignores the end of its input is ended by force when the five seconds are over, and
/// so is its command: both are noted as forced, and neither is gone before.
#[tokio::test]
async fn kr_req_07_66_a_server_that_ignores_its_input_is_forced_when_the_window_is_over() {
    let stand_in = stand_in();
    let session = session();
    let server = start(&stand_in, &session, "ignore-eof", PLAIN).await;
    let _conversation = to_the_approval(&server).await;
    let command = command_of(&server).await;
    let members = named(&[server.identity().clone(), command.clone()]);

    let record = Record::default();
    let begun = Instant::now();
    let watching = watch_until_gone(vec![server.identity().clone(), command.clone()]);
    let retirement = server.retire(&record, begun.into()).await;
    assert_eq!(retirement.ended, Ended::Force, "{retirement:?}");
    assert!(retirement.forced.contains(server.identity()));
    assert!(
        retirement.forced.contains(&command),
        "{:?}",
        retirement.forced
    );
    assert!(retirement.survivors.is_empty());
    assert_eq!(retirement.emptiness, Emptiness::Empty);
    assert_eq!(
        *record.forced.lock().expect("the list"),
        retirement.forced,
        "what the ending noted is what it reports"
    );
    // The ending waits on the server alone, so the command is read until it reads ended.
    let lags = read_ended(&members, ENDS_BY).await;
    assert!(
        lags.iter().all(|lag| lag.state == ProcessState::Ended),
        "a member did not read ended within {ENDS_BY:?}: {lags:?}"
    );
    // KR-REQ-07.53: both were there until the five seconds were over, and no longer.
    for (what, went) in ["the server", "its command"]
        .into_iter()
        .zip(watching.await.expect("the watch is joined"))
    {
        assert!(
            went.duration_since(begun) >= FIVE_SECONDS,
            "{what} was forced {:?} after the ending began",
            went.duration_since(begun)
        );
    }
}

/// Answers the approval the server asked for, on which a server that dies first exits with its
/// command running, and waits until the server is gone.
async fn dies_with_its_command_running(server: &Server, conversation: &mut Conversation) {
    let id = conversation.approval["id"].clone();
    write(
        conversation,
        &serde_json::json!({"id": id, "result": {"decision": "accept"}}),
    )
    .await;
    let started = Instant::now();
    while !gone(server.identity()) {
        assert!(started.elapsed() < LIVENESS, "the server died");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// What the server's job holds now, by identity and in a fixed order. A console program that is
/// started with no console of its own is given a console host, which the system starts as the
/// program's child, inside the job; it lives for as long as a program uses its console, so a server
/// that dies with its command running leaves that host with the command.
fn held_by(server: &Server) -> Vec<ProcessStartIdentity> {
    let job = server.job();
    let mut held: Vec<ProcessStartIdentity> = job
        .process_ids()
        .expect("the server's job is read")
        .into_iter()
        .filter_map(|pid| match job.member(pid) {
            MemberReading::Held(identity) => Some(identity),
            _ => None,
        })
        .collect();
    held.sort_by_key(|identity| identity.pid.get());
    held
}

/// How long a process the ending ended is given to read as ended. The system takes a process out of
/// its job's count while its last thread still ends, so the job can read empty a short time before
/// a member's process reads ended.
const ENDS_BY: Duration = Duration::from_secs(10);

/// The image name of a running process, as the system's task list names it.
fn image_name(pid: u64) -> String {
    std::process::Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
        .output()
        .ok()
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .and_then(|text| {
            text.split(',')
                .next()
                .map(|name| name.trim().trim_matches('"').to_owned())
        })
        .filter(|name| name.to_ascii_lowercase().ends_with(".exe"))
        .unwrap_or_else(|| "unnamed".to_owned())
}

/// The members of `held`, each with its image name, read while they run.
fn named(held: &[ProcessStartIdentity]) -> Vec<(String, ProcessStartIdentity)> {
    held.iter()
        .map(|identity| (image_name(identity.pid.get()), identity.clone()))
        .collect()
}

/// How a member read once the ending was over: its name, its process number, how long after the
/// first read it read as it did, and the state it last read.
#[derive(Debug)]
struct Lag {
    name: String,
    pid: u64,
    took: Duration,
    state: ProcessState,
}

/// Reads each of `members` every 20 ms until each reads ended or `bound` has passed (each is read
/// once at least), prints one line per member, and returns what each last read. A member that did
/// not read ended is the case's to fail on, by name.
async fn read_ended(members: &[(String, ProcessStartIdentity)], bound: Duration) -> Vec<Lag> {
    let started = Instant::now();
    let mut lags: Vec<Option<Lag>> = members.iter().map(|_| None).collect();
    loop {
        for ((name, identity), lag) in members.iter().zip(lags.iter_mut()) {
            if lag
                .as_ref()
                .is_some_and(|lag| lag.state == ProcessState::Ended)
            {
                continue;
            }
            *lag = Some(Lag {
                name: name.clone(),
                pid: identity.pid.get(),
                took: started.elapsed(),
                state: process_state(identity),
            });
        }
        let done = lags
            .iter()
            .flatten()
            .all(|lag| lag.state == ProcessState::Ended);
        if done || started.elapsed() >= bound {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let lags: Vec<Lag> = lags.into_iter().flatten().collect();
    for lag in &lags {
        eprintln!(
            "after the ending: {} (pid {}) read {:?} after {:?}",
            lag.name, lag.pid, lag.state, lag.took
        );
    }
    lags
}

/// What the ending forced, in the order `held_by` reads.
fn forced_in_order(
    retirement: &kr_worker::broker::server::Retirement,
) -> Vec<ProcessStartIdentity> {
    let mut forced = retirement.forced.clone();
    forced.sort_by_key(|identity| identity.pid.get());
    forced
}

/// A server that dies with its command running leaves a command no parent names, and the ending
/// ends it with the job that held it. The command is in no job of its own: a job of its own that
/// ends its processes when its last handle closes would end the command as the server dies, and
/// nothing would be left for the ending to end.
#[tokio::test]
async fn kr_req_07_60_a_command_that_outlives_a_server_that_died_is_ended_with_its_job() {
    let stand_in = stand_in();
    let session = session();
    let server = start(&stand_in, &session, "die-first,command-shares-group", PLAIN).await;
    let mut conversation = to_the_approval(&server).await;
    let command = command_of(&server).await;
    dies_with_its_command_running(&server, &mut conversation).await;
    assert!(!gone(&command), "the command outlived the server");
    let left = held_by(&server);
    assert!(left.contains(&command), "{left:?}");
    assert!(!left.contains(server.identity()), "{left:?}");
    let members = named(&left);

    let record = Record::default();
    let begun = Instant::now();
    let watching = watch_until_gone(vec![command.clone()]);
    let retirement = server.retire(&record, begun.into()).await;
    assert_eq!(retirement.ended, Ended::Already, "{retirement:?}");
    assert_eq!(forced_in_order(&retirement), left, "{retirement:?}");
    assert!(retirement.survivors.is_empty());
    assert_eq!(retirement.emptiness, Emptiness::Empty);
    let lags = read_ended(&members, ENDS_BY).await;
    assert!(
        lags.iter().all(|lag| lag.state == ProcessState::Ended),
        "a member did not read ended within {ENDS_BY:?}: {lags:?}"
    );
    // KR-REQ-07.53: it was waited for until the five seconds were over, and no longer.
    let went = watching.await.expect("the watch is joined")[0];
    assert!(
        went.duration_since(begun) >= FIVE_SECONDS,
        "the command was forced {:?} after the ending began",
        went.duration_since(begun)
    );
}

/// KR-REQ-07.64: the command's own job nests under the server's and the session's, which does not
/// stop the launch (the command started and says it is in a job of its own) or the ending. The
/// server dies and its command outlives it in a job of its own that does not end it when it closes,
/// so only the server's job, which holds the command as well, can end it, and the ending does.
#[tokio::test]
async fn kr_req_07_64_a_command_in_a_job_of_its_own_nests_under_the_servers_and_ends_with_it() {
    let stand_in = stand_in();
    let session = session();
    let server = start(&stand_in, &session, "die-first,job-stays-open", PLAIN).await;
    let mut conversation = to_the_approval(&server).await;
    let command = command_of(&server).await;
    let pid = u32::try_from(command.pid.get()).expect("a process number");
    assert!(
        says(&server, &format!("command {pid} runs in a job of its own")).await,
        "{}",
        server.error_tail()
    );
    // The command is in the server's job and in the session's, whatever job it made for itself.
    let held = server
        .job()
        .process_ids()
        .expect("the server's job is read");
    assert!(held.contains(&pid), "{held:?}");
    assert!(matches!(session.job.member(pid), MemberReading::Held(_)));
    dies_with_its_command_running(&server, &mut conversation).await;
    assert!(!gone(&command), "the command outlived the server");
    let left = held_by(&server);
    assert!(left.contains(&command), "{left:?}");
    assert!(!left.contains(server.identity()), "{left:?}");
    let members = named(&left);

    let retirement = server
        .retire(&Record::default(), Instant::now().into())
        .await;
    assert_eq!(retirement.ended, Ended::Already, "{retirement:?}");
    assert_eq!(forced_in_order(&retirement), left, "{retirement:?}");
    assert!(retirement.survivors.is_empty());
    assert_eq!(retirement.emptiness, Emptiness::Empty);
    let lags = read_ended(&members, ENDS_BY).await;
    assert!(
        lags.iter().all(|lag| lag.state == ProcessState::Ended),
        "a member did not read ended within {ENDS_BY:?}: {lags:?}"
    );
}

/// A server is started with the presented environment less the two variables of the launch and
/// nothing of the worker's own, in the directory asked, in its own job and the session's.
#[tokio::test]
async fn kr_req_07_60_a_server_is_started_as_a_session_runs_it() {
    let stand_in = stand_in();
    let session = session();
    let mut environment = presented("report-environment", PLAIN);
    environment.push((OsString::from("VISIBLE"), OsString::from("to-the-server")));
    // A name the launch presents in another case is the same variable.
    environment.push((OsString::from("=C:"), OsString::from(r"C:\")));
    let creating = CREATES.read().await;
    let server = Server::start(
        &ServerSpec {
            executable: &stand_in.executable,
            digest: &stand_in.digest,
            arguments: &arguments(),
            directory: stand_in.directory.path(),
            presented: &environment,
        },
        session.root,
    )
    .await
    .expect("the server starts");
    drop(creating);
    assert!(
        says(&server, "stand-in: environment reported").await,
        "{}",
        server.error_tail()
    );
    let said = server.error_tail();
    assert!(
        said.lines()
            .any(|line| line == "stand-in: variable VISIBLE=to-the-server"),
        "{said}"
    );
    assert!(
        said.lines()
            .any(|line| line == r"stand-in: variable =C:=C:\"),
        "the per-drive name was passed on as it was presented: {said}"
    );
    for withheld in ["KR_REGISTRATION", "KR_CREDENTIAL"] {
        assert!(
            !said.contains(&format!("variable {withheld}=")),
            "{withheld} reached the server: {said}"
        );
    }
    assert!(
        !said.contains("variable USERPROFILE="),
        "the worker's own environment reached the server: {said}"
    );
    let directory = said
        .lines()
        .find_map(|line| line.strip_prefix("stand-in: directory "))
        .expect("the stand-in said its directory");
    assert_eq!(
        std::fs::canonicalize(directory).expect("the directory"),
        std::fs::canonicalize(stand_in.directory.path()).expect("the directory asked"),
    );

    // The server is in its own job and in the session's.
    let pid = u32::try_from(server.identity().pid.get()).expect("a process number");
    assert!(server.job().process_ids().expect("its job").contains(&pid));
    assert!(matches!(session.job.member(pid), MemberReading::Held(_)));
    let retirement = server
        .retire(&Record::default(), Instant::now().into())
        .await;
    assert!(retirement.survivors.is_empty());
}

/// A program is started only when it is the executable the record names, named by an absolute
/// path, with an environment whose names are names.
#[tokio::test]
async fn kr_req_07_60_a_server_is_started_only_as_the_record_names_it() {
    let stand_in = stand_in();
    let session = session();
    let directory = stand_in.directory.path();
    let environment = presented("", PLAIN);
    let wrong = Digest256::from_bytes([1; 32]);
    let refused = Server::start(
        &ServerSpec {
            executable: &stand_in.executable,
            digest: &wrong,
            arguments: &arguments(),
            directory,
            presented: &environment,
        },
        session.root,
    )
    .await
    .expect_err("an executable the record does not name is not started");
    assert!(refused.contains("signed record"), "{refused}");

    let relative = Server::start(
        &ServerSpec {
            executable: Path::new("codex.exe"),
            digest: &stand_in.digest,
            arguments: &arguments(),
            directory,
            presented: &environment,
        },
        session.root,
    )
    .await
    .expect_err("a relative path names two files and is not started");
    assert!(relative.contains("absolute"), "{relative}");

    // A name with an equals sign in it would set another variable than the one it spells, and one
    // variable named twice in two cases is not one the system reads back as it was given.
    for (name, why) in [
        ("KR_CREDENTIAL=forged", "a name that holds an ="),
        ("stand_in", "a name that repeats another in another case"),
    ] {
        let mut forged = presented("", PLAIN);
        forged.push((OsString::from(name), OsString::from("value")));
        let refused = Server::start(
            &ServerSpec {
                executable: &stand_in.executable,
                digest: &stand_in.digest,
                arguments: &arguments(),
                directory,
                presented: &forged,
            },
            session.root,
        )
        .await
        .expect_err(why);
        assert!(refused.contains("environment"), "{why}: {refused}");
    }
}

/// A server started from another file than the one the record names is refused: another program
/// is given the digest of the stand-in, and no server starts from it.
#[tokio::test]
async fn kr_req_07_60_a_server_started_from_another_file_is_refused() {
    let stand_in = stand_in();
    let session = session();
    let other = Path::new(&std::env::var_os("SystemRoot").expect("a system directory"))
        .join("System32")
        .join("ping.exe");
    let environment = presented("", PLAIN);
    let refused = Server::start(
        &ServerSpec {
            executable: &other,
            digest: &stand_in.digest,
            arguments: &arguments(),
            directory: stand_in.directory.path(),
            presented: &environment,
        },
        session.root,
    )
    .await
    .expect_err("another file is not started under the stand-in's digest");
    assert!(refused.contains("signed record"), "{refused}");
}

/// A session whose job has gone starts no server: the start fails by name before any process is
/// made, rather than start one the session does not hold.
#[tokio::test]
async fn kr_req_07_60_a_full_start_without_a_session_job_fails_by_name() {
    let stand_in = stand_in();
    let gone = session();
    let root = gone.root;
    drop(gone);
    let environment = presented("", PLAIN);
    let refused = Server::start(
        &ServerSpec {
            executable: &stand_in.executable,
            digest: &stand_in.digest,
            arguments: &arguments(),
            directory: stand_in.directory.path(),
            presented: &environment,
        },
        root,
    )
    .await
    .expect_err("a session that has no job starts no server");
    assert!(refused.contains("session's job has gone"), "{refused}");
}

/// A server that is dropped without being retired is ended, and so is its command: nothing a holder
/// of its pipes does keeps either. This is what a server that could not be recorded comes to.
#[tokio::test]
async fn kr_req_07_60_a_server_that_is_dropped_is_ended_with_its_command() {
    let stand_in = stand_in();
    let session = session();
    let server = start(&stand_in, &session, "ignore-eof", PLAIN).await;
    let identity = server.identity().clone();
    // Another holder of the pipes, which the guard must not wait for.
    let conversation = to_the_approval(&server).await;
    let command = command_of(&server).await;
    assert!(!gone(&identity));
    drop(server);
    let started = Instant::now();
    while !(gone(&identity) && gone(&command)) {
        assert!(
            started.elapsed() < PROMPT,
            "the server or its command outlived its guard"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    drop(conversation);
}

/// A start that is given up while its process is being created keeps the program's file held
/// until the process exists and is ended: the future that awaits the start is dropped at the
/// moment the pipes are being made, and while the creation is paused nothing can delete, rename or
/// write the file, so no other program can take its place before the process is created from it.
/// Then the creation goes on, the session's job counts the process it created, and the process
/// ends, so that nothing runs from the file and it can be removed. The stand-in does not leave when
/// its input closes, so it is the start that ends it.
#[tokio::test]
async fn kr_req_07_60_a_start_dropped_during_the_create_keeps_its_file_and_leaves_no_process() {
    /// Clears the hook when the case ends, however it ends.
    struct ClearsTheHook;
    impl Drop for ClearsTheHook {
        fn drop(&mut self) {
            seams::after_server_create(None);
        }
    }
    let _alone = CREATES.write().await;
    let _clears = ClearsTheHook;
    let session = session();
    let own = tempfile::Builder::new()
        .prefix("kr-given-up-")
        .tempdir()
        .expect("a directory");
    let executable = own.path().join("codex.exe");
    let _ = kr_ipc::testing::place_and_start_once(&built_stand_in(), &executable, &["--version"]);
    let digest = Digest256::from_bytes(
        Sha256::digest(std::fs::read(&executable).expect("the copy is read")).into(),
    );

    // Told from the blocking thread the start's create runs on, and awaited here: this test's
    // runtime has one thread, so a wait that blocks it would stop the start it waits for. The
    // create makes three pipes and the hook runs at each: closing the sending end lets every one
    // of them go on at once.
    let (reached, mut wait_reached) = tokio::sync::mpsc::unbounded_channel::<()>();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let released = Mutex::new(released);
    seams::after_server_create(Some(Box::new(move |_name: &str| {
        let _ = reached.send(());
        let _ = released
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .recv_timeout(LIVENESS);
    })));
    let root = session.root;
    let (path, directory) = (executable.clone(), own.path().to_path_buf());
    let starting = tokio::spawn(async move {
        // The stand-in goes on when its input ends and writes nothing, so that what ends the
        // process the start was given up on is the start's own end of it, not the stand-in leaving
        // when the start's end of its input is closed.
        let environment = presented("ignore-eof", PLAIN);
        Server::start(
            &ServerSpec {
                executable: &path,
                digest: &digest,
                arguments: &arguments(),
                directory: &directory,
                presented: &environment,
            },
            root,
        )
        .await
        .map(|_| ())
    });
    assert!(
        matches!(
            tokio::time::timeout(LIVENESS, wait_reached.recv()).await,
            Ok(Some(()))
        ),
        "the start reached the pipe's creation"
    );
    starting.abort();
    let _ = starting.await;

    // The creation is paused and no process exists yet. The start is given up, and the file it
    // holds is still held: it cannot be removed, renamed or written, which is all that taking its
    // place needs.
    assert_eq!(
        session.job.total_processes().expect("the job is read"),
        0,
        "no process was created before the creation went on"
    );
    assert!(
        std::fs::remove_file(&executable).is_err(),
        "the file was removable while the start that was given up held it"
    );
    assert!(
        std::fs::rename(&executable, own.path().join("moved.exe")).is_err(),
        "the file was renamable while the start that was given up held it"
    );
    assert!(
        std::fs::OpenOptions::new()
            .write(true)
            .open(&executable)
            .is_err(),
        "the file was writable while the start that was given up held it"
    );

    // The creation goes on: the process is created from the file, which the job counts however
    // briefly it runs, and the start's own cleanup ends it.
    drop(release);
    let created = Instant::now();
    while session.job.total_processes().expect("the job is read") == 0 {
        assert!(
            created.elapsed() < PROMPT,
            "the creation that went on made no process"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    while !session
        .job
        .process_ids()
        .expect("the job is read")
        .is_empty()
    {
        assert!(
            created.elapsed() < PROMPT,
            "the process the start was given up on is still running"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // Nothing runs from the file, so it can be removed once the closure that held it has ended.
    let released = Instant::now();
    while std::fs::remove_file(&executable).is_err() {
        assert!(
            released.elapsed() < PROMPT,
            "the file is still held after the start was given up"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Neither the server's job nor the session's sets a restriction on the user interface: the
/// desktop and the clipboard are what a command makes of them, which a sandbox that makes a private
/// desktop of its own needs.
#[tokio::test]
async fn kr_req_07_60_the_server_job_and_the_session_job_set_no_ui_restriction() {
    let stand_in = stand_in();
    let session = session();
    let server = start(&stand_in, &session, "", PLAIN).await;
    assert_eq!(server.job().ui_restrictions().expect("the server's job"), 0);
    assert_eq!(session.job.ui_restrictions().expect("the session's job"), 0);
    let retirement = server
        .retire(&Record::default(), Instant::now().into())
        .await;
    assert_eq!(retirement.emptiness, Emptiness::Empty);
}
