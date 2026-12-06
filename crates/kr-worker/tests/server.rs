//! The application server a session starts, and how it is ended.
//!
//! The server here is the Codex stand-in, a real program speaking the pinned release's protocol,
//! started the way a session starts one. The ownership record is the real one, so what the ladder
//! ends is what a session would have recorded. Build the stand-in before a package-scoped run
//! (`cargo build -p kr-codex-stand-in`); a run of the workspace builds it first.

#![cfg(unix)]

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use kr_ipc::identity::{ProcessState, current_process_start_identity, process_state};
use kr_protocol::identity::ProcessStartIdentity;
use kr_protocol::scalars::Digest256;
use kr_worker::broker::server::{Emptiness, Ended, MAX_ERROR_BYTES, Owned, Server, ServerSpec};
use kr_worker::ownership::{OwnedProcesses, OwnershipBoundary};
use kr_worker::testing::{HELPER_ROOM, Rooms};
use sha2::{Digest as _, Sha256};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};

/// How long a wait for something to happen is given: the first start of a program that was just
/// built or copied can take the system most of a minute.
const LIVENESS: Duration = Duration::from_secs(180);

/// A shell command that ignores terminate and starts a process of its own, which inherits that.
const STUBBORN: &str = r#"["/bin/sh", "-c", "trap '' TERM; sleep 120 & wait"]"#;
const PLAIN: &str = r#"["/bin/sh", "-c", "sleep 120 & wait"]"#;

/// The stand-in as a session would run it: a copy on the internal disk, and what its digest is.
/// The directory is removed when the last test that holds the copy ends.
struct StandIn {
    directory: tempfile::TempDir,
    executable: PathBuf,
    digest: Digest256,
}

fn stand_in() -> Arc<StandIn> {
    static SHARED: Mutex<Weak<StandIn>> = Mutex::new(Weak::new());
    let mut shared = SHARED.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(copy) = shared.upgrade() {
        return copy;
    }
    let tests = std::env::current_exe().expect("this test's path");
    let built = tests
        .parent()
        .and_then(Path::parent)
        .expect("the directory the programs are built in")
        .join("codex-stand-in");
    assert!(
        built.is_file(),
        "{} is not built; run `cargo build -p kr-codex-stand-in` first",
        built.display()
    );
    let directory = tempfile::Builder::new()
        .prefix("kr-server-")
        .tempdir()
        .expect("a directory");
    let executable = directory.path().join("codex");
    // Placed and started once where nothing is waited for: the first start of a program at a new
    // path is the one the system checks, and it can take most of a minute.
    let _ = kr_ipc::testing::place_and_start_once(&built, &executable, &["--version"]);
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

/// The deadline a start that nothing holds up is given.
fn deadline() -> tokio::time::Instant {
    tokio::time::Instant::now() + LIVENESS
}

/// The worker's count of unfinished jobs, for one start.
fn rooms() -> Rooms {
    Rooms::new(HELPER_ROOM)
}

/// The starts of processes in this file take turns. The start lock's busy count is the whole test
/// program's, so a case that reads it must see no start of another case, and a case that creates
/// a process holds this for its start (a case that reads the count, or that holds a creation at a
/// seam, for its whole body). Other test programs are other processes and count apart.
static START_TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn presented(variants: &str, command: &str) -> Vec<(OsString, OsString)> {
    [
        ("STAND_IN", variants),
        ("STAND_IN_COMMAND", command),
        ("KR_REGISTRATION", "/not/for/the/server"),
        ("KR_CREDENTIAL", "not-for-the-server"),
    ]
    .into_iter()
    .map(|(name, value)| (OsString::from(name), OsString::from(value)))
    .collect()
}

async fn start(stand_in: &StandIn, variants: &str, command: &str) -> Server {
    let environment = presented(variants, command);
    let _turn = START_TURN.lock().await;
    Server::start(
        &ServerSpec {
            executable: &stand_in.executable,
            digest: &stand_in.digest,
            arguments: &[
                "app-server".to_owned(),
                "--listen".to_owned(),
                "stdio://".to_owned(),
            ],
            directory: stand_in.directory.path(),
            presented: &environment,
        },
        deadline(),
        &rooms(),
    )
    .await
    .expect("the server starts")
}

/// The session's record of what runs below a server, and what the ladder noted as forced.
struct Record {
    owned: Mutex<OwnedProcesses>,
    forced: Mutex<Vec<ProcessStartIdentity>>,
    /// Every process the record has named below the server, whenever it was asked.
    named: Mutex<Vec<ProcessStartIdentity>>,
    /// Each retirement the record was told of, with what it found.
    retired: Mutex<Vec<(ProcessStartIdentity, Emptiness)>>,
}

impl Record {
    fn of(server: &Server) -> Self {
        let mut owned = OwnedProcesses::establish(
            OwnershipBoundary::TerminalGroup {
                group: u32::MAX - 1,
                terminal: None,
            },
            current_process_start_identity().expect("this process"),
        );
        owned.add_backend(server.identity().clone(), false, None);
        Self {
            owned: Mutex::new(owned),
            forced: Mutex::new(Vec::new()),
            named: Mutex::new(Vec::new()),
            retired: Mutex::new(Vec::new()),
        }
    }
}

impl Owned for Record {
    fn below(&self, server: &ProcessStartIdentity) -> Vec<ProcessStartIdentity> {
        let mut owned = self.owned.lock().expect("the record");
        owned.observe();
        let below = owned.below_backend(server);
        let mut named = self.named.lock().expect("the list");
        for process in &below {
            if !named.contains(process) {
                named.push(process.clone());
            }
        }
        below
    }

    fn left(&self, process: &ProcessStartIdentity) -> bool {
        self.owned.lock().expect("the record").read_left(process)
    }

    fn forced(&self, process: &ProcessStartIdentity) {
        self.owned.lock().expect("the record").note_forced(process);
        self.forced.lock().expect("the list").push(process.clone());
    }

    fn unsignalled(&self, process: &ProcessStartIdentity, why: &str) {
        self.owned
            .lock()
            .expect("the record")
            .note_unestablished(format!("process {} was not signalled: {why}", process.pid));
    }

    fn retired(&self, root: &ProcessStartIdentity, emptiness: Emptiness) {
        self.owned
            .lock()
            .expect("the record")
            .retire_backend(root, emptiness);
        self.retired
            .lock()
            .expect("the list")
            .push((root.clone(), emptiness));
    }
}

/// A session with the server up to the approval it asks for, which is when its command runs.
struct Session {
    lines: tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    input: kr_worker::broker::server::Input,
    approval: serde_json::Value,
}

async fn write(session: &mut Session, frame: &serde_json::Value) {
    session
        .input
        .write_all(format!("{frame}\n").as_bytes())
        .await
        .expect("the server reads");
}

async fn read(session: &mut Session) -> serde_json::Value {
    let line = tokio::time::timeout(LIVENESS, session.lines.next_line())
        .await
        .expect("the server writes")
        .expect("it is readable")
        .expect("it has not ended");
    serde_json::from_str(&line).expect("a frame")
}

async fn to_the_approval(server: &Server) -> Session {
    let (output, input) = server.take_pipes().expect("the pipes");
    let mut session = Session {
        lines: BufReader::new(output).lines(),
        input,
        approval: serde_json::Value::Null,
    };
    write(
        &mut session,
        &serde_json::json!({"id":"initialize","method":"initialize","params":{
            "clientInfo":{"name":"test","title":null,"version":"0"},
            "capabilities":{"experimentalApi":true,"requestAttestation":false,"optOutNotificationMethods":null}}}),
    )
    .await;
    assert_eq!(read(&mut session).await["id"], "initialize");
    assert_eq!(
        read(&mut session).await["method"],
        "remoteControl/status/changed"
    );
    write(&mut session, &serde_json::json!({"method":"initialized"})).await;
    write(
        &mut session,
        &serde_json::json!({"id":2,"method":"thread/start","params":{}}),
    )
    .await;
    assert!(read(&mut session).await["result"]["thread"]["id"].is_string());
    assert_eq!(read(&mut session).await["method"], "thread/started");
    write(
        &mut session,
        &serde_json::json!({"id":3,"method":"turn/start","params":{
            "threadId":"thread-1","input":[{"type":"text","text":"go","text_elements":[]}]}}),
    )
    .await;
    assert!(read(&mut session).await["result"]["turn"].is_object());
    assert_eq!(read(&mut session).await["method"], "turn/started");
    session.approval = read(&mut session).await;
    assert_eq!(
        session.approval["method"],
        "item/commandExecution/requestApproval"
    );
    session
}

/// The command the server started, as the record has it: the process whose identifier the server
/// said, read below the server.
async fn command_of(server: &Server, record: &Record) -> ProcessStartIdentity {
    let started = Instant::now();
    loop {
        let said = server.error_tail().lines().find_map(|line| {
            line.strip_prefix("stand-in: started command ")
                .map(str::to_owned)
        });
        if let Some(pid) = said.and_then(|pid| pid.trim().parse::<u64>().ok())
            && let Some(command) = record
                .below(server.identity())
                .into_iter()
                .find(|process| process.pid.get() == pid)
        {
            return command;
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

/// How long a wait for something that is prompt when the code is right is given.
const PROMPT: Duration = Duration::from_secs(30);

/// Waits until the process is gone, and says whether it went.
async fn goes(process: &ProcessStartIdentity) -> bool {
    let started = Instant::now();
    while !gone(process) {
        if started.elapsed() >= PROMPT {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    true
}

/// Waits until the command has started a process of its own, which a shell does once it has set
/// up what it ignores: from then on a request to terminate finds the command as it will be.
async fn set_up(server: &Server, record: &Record) {
    let started = Instant::now();
    while record.below(server.identity()).len() < 2 {
        assert!(
            started.elapsed() < LIVENESS,
            "the command started no process of its own"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Watches `processes` from now on, and returns when each was first seen gone, in the order given.
/// A process is seen no earlier than it went, so a time read from here is never before its end.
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

/// The five seconds section 7 gives an ending before anything in it is forced.
const FIVE_SECONDS: Duration = Duration::from_secs(5);

/// Waits until the server's error stream has said `text`, and says whether it did. What the server
/// wrote before it ended is read by a task of its own, which is a moment behind.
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

/// A server ends with its input, and its command with it: nothing is forced or left.
#[tokio::test]
async fn kr_req_07_60_a_server_that_ends_with_its_input_leaves_nothing() {
    let stand_in = stand_in();
    let server = start(&stand_in, "", PLAIN).await;
    let record = Record::of(&server);
    let _session = to_the_approval(&server).await;
    let command = command_of(&server, &record).await;
    assert!(!gone(&command), "the command runs while the server does");

    let retirement = server.retire(&record, Instant::now().into()).await;
    assert_eq!(retirement.ended, Ended::Input);
    assert!(retirement.forced.is_empty(), "{:?}", retirement.forced);
    assert!(retirement.survivors.is_empty());
    assert_eq!(retirement.emptiness, Emptiness::Empty);
    assert!(gone(server.identity()) && gone(&command));
    // The record was told, once, and no longer holds the server as a root to read.
    assert_eq!(
        *record.retired.lock().expect("the list"),
        vec![(server.identity().clone(), Emptiness::Empty)]
    );
    assert!(
        !record
            .owned
            .lock()
            .expect("the record")
            .is_backend(server.identity())
    );
}

/// A server that ignores the end of its input is asked to terminate, and ends its command itself.
#[tokio::test]
async fn kr_req_07_60_a_server_that_ignores_its_input_ends_when_asked_to_terminate() {
    let stand_in = stand_in();
    let server = start(&stand_in, "ignore-eof", PLAIN).await;
    let record = Record::of(&server);
    let _session = to_the_approval(&server).await;
    let command = command_of(&server, &record).await;

    let retirement = server.retire(&record, Instant::now().into()).await;
    assert_eq!(retirement.ended, Ended::Terminate);
    assert!(retirement.forced.is_empty(), "{:?}", retirement.forced);
    assert!(gone(server.identity()) && gone(&command));
    // The server ended its command itself, which it does only when it is asked to terminate and
    // not hung up on: a hang-up kills it at once, and the ladder's sweep ends the command instead.
    assert!(
        says(&server, "stand-in: ending its commands").await,
        "{}",
        server.error_tail()
    );
}

/// A server that ignores both is ended by force, and so is the command it leaves behind, which
/// ignores a terminate too: both are noted as forced.
#[tokio::test]
async fn kr_req_07_66_a_server_and_a_command_that_ignore_a_terminate_are_ended_by_force() {
    let stand_in = stand_in();
    let server = start(&stand_in, "ignore-eof,ignore-term", STUBBORN).await;
    let record = Record::of(&server);
    let _session = to_the_approval(&server).await;
    let command = command_of(&server, &record).await;
    set_up(&server, &record).await;

    let begun = Instant::now();
    let watching = watch_until_gone(vec![server.identity().clone(), command.clone()]);
    let retirement = server.retire(&record, begun.into()).await;
    assert_eq!(retirement.ended, Ended::Force);
    assert!(retirement.forced.contains(server.identity()));
    assert!(
        retirement.forced.contains(&command),
        "{:?}",
        retirement.forced
    );
    assert!(retirement.survivors.is_empty());
    assert_eq!(retirement.emptiness, Emptiness::Empty);
    assert!(gone(server.identity()) && gone(&command));
    assert_eq!(*record.forced.lock().expect("the list"), retirement.forced);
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

/// A command that ends when it is asked to terminate ends within the five seconds, whether or not
/// its server does: it is asked while the server still ignores everything, and is not forced; the
/// server is.
#[tokio::test]
async fn kr_req_07_53_a_command_that_ends_when_asked_is_not_forced_with_a_server_that_will_not() {
    let stand_in = stand_in();
    let server = start(&stand_in, "ignore-eof,ignore-term", PLAIN).await;
    let record = Record::of(&server);
    let _session = to_the_approval(&server).await;
    let command = command_of(&server, &record).await;

    let begun = Instant::now();
    let watching = watch_until_gone(vec![command.clone(), server.identity().clone()]);
    let retirement = server.retire(&record, begun.into()).await;
    assert_eq!(retirement.ended, Ended::Force);
    assert_eq!(retirement.forced, vec![server.identity().clone()]);
    assert!(retirement.survivors.is_empty());
    let went = watching.await.expect("the watch is joined");
    assert!(
        went[0].duration_since(begun) < FIVE_SECONDS,
        "the command was still there when the five seconds were over"
    );
    assert!(
        went[1].duration_since(begun) >= FIVE_SECONDS,
        "the server was forced {:?} after the ending began",
        went[1].duration_since(begun)
    );
}

/// A server that dies with its command running leaves a command no parent names, and the ladder
/// ends it from what the session recorded while the server ran.
#[tokio::test]
async fn kr_req_07_60_a_command_that_outlives_a_server_that_died_is_ended_by_what_was_recorded() {
    let stand_in = stand_in();
    let server = start(&stand_in, "die-first", STUBBORN).await;
    let record = Record::of(&server);
    let mut session = to_the_approval(&server).await;
    let command = command_of(&server, &record).await;
    set_up(&server, &record).await;
    // The approval is answered and the server dies.
    let id = session.approval["id"].clone();
    write(
        &mut session,
        &serde_json::json!({"id": id, "result": {"decision": "accept"}}),
    )
    .await;
    let started = Instant::now();
    while !gone(server.identity()) {
        assert!(started.elapsed() < LIVENESS, "the server died");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!gone(&command), "the command outlived the server");

    let begun = Instant::now();
    let watching = watch_until_gone(vec![command.clone()]);
    let retirement = server.retire(&record, begun.into()).await;
    assert_eq!(retirement.ended, Ended::Already);
    assert!(
        retirement.forced.contains(&command),
        "{:?}",
        retirement.forced
    );
    assert!(retirement.survivors.is_empty());
    assert!(gone(&command));
    // KR-REQ-07.53: it was asked to terminate when the ending began, ignored it, and was there
    // until the five seconds were over.
    let went = watching.await.expect("the watch is joined")[0];
    assert!(
        went.duration_since(begun) >= FIVE_SECONDS,
        "the command was forced {:?} after the ending began",
        went.duration_since(begun)
    );
}

/// A program of the test's own, idle until it is ended, with its identity and a thread that collects
/// it when it ends, so that it does not wait to be collected.
struct Idler {
    identity: ProcessStartIdentity,
}

fn idler() -> Idler {
    idling(std::process::Command::new("/bin/sleep").arg("120"))
}

/// The same, for a program that ignores a request to terminate: a shell that sets that up and then
/// becomes `sleep`, which keeps what was ignored.
fn stubborn_idler() -> Idler {
    let idler =
        idling(std::process::Command::new("/bin/sh").args(["-c", "trap '' TERM; exec sleep 120"]));
    // The shell has set up what it ignores once it has become `sleep`.
    let started = Instant::now();
    loop {
        let named = std::process::Command::new("/bin/ps")
            .args(["-o", "comm=", "-p", &idler.identity.pid.get().to_string()])
            .output()
            .expect("ps runs");
        if String::from_utf8_lossy(&named.stdout)
            .trim()
            .ends_with("sleep")
        {
            return idler;
        }
        assert!(
            !gone(&idler.identity),
            "the program ended before it set up what it ignores"
        );
        assert!(
            started.elapsed() < LIVENESS,
            "the program set up what it ignores"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn idling(command: &mut std::process::Command) -> Idler {
    let mut child = command.spawn().expect("the program starts");
    let identity =
        kr_ipc::identity::started_process_identity(child.id()).expect("the kernel names it");
    std::thread::spawn(move || child.wait());
    Idler { identity }
}

/// The session's record, as it is when a command starts another process while the others are
/// ending. `first` is shown while the server runs. The first reading after the server has ended
/// ends `first` itself, before it returns, and shows neither `first` nor `late`; every reading after
/// that shows `late`. So the order is placed by the server's end and by the readings, and no
/// program races with a reading.
struct LateRecord {
    inner: Record,
    server: ProcessStartIdentity,
    first: ProcessStartIdentity,
    late: ProcessStartIdentity,
    first_ended: std::sync::atomic::AtomicBool,
}

impl LateRecord {
    fn of(server: &Server, record: Record, first: &Idler, late: &Idler) -> Self {
        Self {
            inner: record,
            server: server.identity().clone(),
            first: first.identity.clone(),
            late: late.identity.clone(),
            first_ended: std::sync::atomic::AtomicBool::new(false),
        }
    }
}

impl Owned for LateRecord {
    fn below(&self, server: &ProcessStartIdentity) -> Vec<ProcessStartIdentity> {
        use std::sync::atomic::Ordering::SeqCst;

        let mut below = self.inner.below(server);
        if self.first_ended.load(SeqCst) {
            below.push(self.late.clone());
        } else if gone(&self.server) {
            // The reading that finds the server ended is the one `first` ends at.
            let _ = kr_ipc::identity::stop_process(&self.first, kr_ipc::identity::Stop::Kill);
            while !gone(&self.first) {
                std::thread::sleep(Duration::from_millis(5));
            }
            self.first_ended.store(true, SeqCst);
        } else {
            below.push(self.first.clone());
        }
        below
    }

    fn left(&self, process: &ProcessStartIdentity) -> bool {
        self.inner.left(process)
    }

    fn forced(&self, process: &ProcessStartIdentity) {
        self.inner.forced(process);
    }

    fn unsignalled(&self, process: &ProcessStartIdentity, why: &str) {
        self.inner.unsignalled(process, why);
    }

    fn retired(&self, root: &ProcessStartIdentity, emptiness: Emptiness) {
        self.inner.retired(root, emptiness);
    }
}

/// A process the session records only after the ones it already knew have ended is asked to
/// terminate and given the rest of the window, and is not forced. The record here is the real one
/// with two programs of the test's own added, because the moment a command's child is first shown
/// cannot be placed against the ending's readings by any real process.
#[tokio::test]
async fn kr_req_07_53_a_process_recorded_while_the_others_are_ending_is_asked_before_it_is_forced()
{
    let stand_in = stand_in();
    let server = start(&stand_in, "ignore-eof", PLAIN).await;
    let (first, late) = (idler(), idler());
    let record = LateRecord::of(&server, Record::of(&server), &first, &late);

    let retirement = server.retire(&record, Instant::now().into()).await;
    assert_eq!(retirement.ended, Ended::Terminate);
    assert!(
        retirement.forced.is_empty(),
        "nothing was forced: {:?}",
        retirement.forced
    );
    assert!(retirement.survivors.is_empty());
    assert!(
        gone(&first.identity) && gone(&late.identity),
        "both ended when asked"
    );
}

/// A process shown only after the others have ended, which ignores the request to terminate, is
/// forced when the window is over and not before: whenever a reading first shows a process, force
/// waits for the five seconds.
#[tokio::test]
async fn kr_req_07_53_a_process_shown_late_that_ignores_the_request_is_forced_when_the_window_is_over()
 {
    let stand_in = stand_in();
    let server = start(&stand_in, "ignore-eof", PLAIN).await;
    let (first, late) = (idler(), stubborn_idler());
    let record = LateRecord::of(&server, Record::of(&server), &first, &late);

    let begun = Instant::now();
    let watching = watch_until_gone(vec![late.identity.clone()]);
    let retirement = server.retire(&record, begun.into()).await;
    assert_eq!(retirement.forced, vec![late.identity.clone()]);
    assert!(retirement.survivors.is_empty());
    let went = watching.await.expect("the watch is joined")[0];
    assert!(
        went.duration_since(begun) >= FIVE_SECONDS,
        "the process was forced {:?} after the ending began",
        went.duration_since(begun)
    );
}

/// The session's record, as it is when a command of a server has started a control daemon that
/// moved to a scope of its own: the record shows the daemon below the server, and says that it has
/// left the session.
struct Departed {
    inner: Record,
    daemons: Vec<ProcessStartIdentity>,
}

impl Owned for Departed {
    fn below(&self, server: &ProcessStartIdentity) -> Vec<ProcessStartIdentity> {
        let mut below = self.inner.below(server);
        below.extend(self.daemons.iter().cloned());
        below
    }

    fn left(&self, process: &ProcessStartIdentity) -> bool {
        self.daemons.contains(process)
    }

    fn forced(&self, process: &ProcessStartIdentity) {
        self.inner.forced(process);
    }

    fn unsignalled(&self, process: &ProcessStartIdentity, why: &str) {
        self.inner.unsignalled(process, why);
    }

    fn retired(&self, root: &ProcessStartIdentity, emptiness: Emptiness) {
        self.inner.retired(root, emptiness);
    }
}

/// A process the session reads as having left for a control daemon's own scope is not the
/// session's: the ending does not ask it to terminate (one that ends when asked is still running
/// after), does not force it (one that ignores the request is still running after), and does not
/// report it as one that is still running, though a reading returned it.
#[tokio::test]
async fn kr_req_07_60_a_process_that_left_the_session_is_neither_asked_nor_forced() {
    let stand_in = stand_in();
    let server = start(&stand_in, "ignore-eof", PLAIN).await;
    let (cooperative, stubborn) = (idler(), stubborn_idler());
    let record = Departed {
        inner: Record::of(&server),
        daemons: vec![cooperative.identity.clone(), stubborn.identity.clone()],
    };

    let retirement = server.retire(&record, Instant::now().into()).await;
    let still_running = !gone(&cooperative.identity) && !gone(&stubborn.identity);
    for daemon in [&cooperative, &stubborn] {
        let _ = kr_ipc::identity::stop_process(&daemon.identity, kr_ipc::identity::Stop::Kill);
    }
    assert_eq!(retirement.ended, Ended::Terminate);
    assert!(
        retirement.forced.is_empty(),
        "nothing was forced: {:?}",
        retirement.forced
    );
    assert!(
        retirement.survivors.is_empty(),
        "it is not the session's to report: {:?}",
        retirement.survivors
    );
    assert!(
        still_running,
        "neither was asked or forced: both were left running"
    );
}

/// The session's record, as it is when a process the ending is waiting to force leaves the
/// session for a control daemon's own scope during the wait: it shows `late` as `LateRecord` does,
/// and says that `late` is the session's until the ending has asked about it `until` times (in the
/// round of force that first shows it: once to ask it, once to count it as running, and once
/// before the force), and has left from then on.
struct LeavesInTheWait {
    inner: LateRecord,
    late: ProcessStartIdentity,
    asked: std::sync::atomic::AtomicUsize,
    until: usize,
}

impl Owned for LeavesInTheWait {
    fn below(&self, server: &ProcessStartIdentity) -> Vec<ProcessStartIdentity> {
        self.inner.below(server)
    }

    fn left(&self, process: &ProcessStartIdentity) -> bool {
        use std::sync::atomic::Ordering::SeqCst;

        if *process == self.late {
            self.asked.fetch_add(1, SeqCst) + 1 >= self.until
        } else {
            self.inner.left(process)
        }
    }

    fn forced(&self, process: &ProcessStartIdentity) {
        self.inner.forced(process);
    }

    fn unsignalled(&self, process: &ProcessStartIdentity, why: &str) {
        self.inner.unsignalled(process, why);
    }

    fn retired(&self, root: &ProcessStartIdentity, emptiness: Emptiness) {
        self.inner.retired(root, emptiness);
    }
}

/// A process that the session reads as having left while the ending waits for the window to be
/// over, after the ending asked it and counted it as running, is not forced when the window is
/// over, and is not reported: the reading that showed it was older than the one that read it
/// leaving. The record shows the program first in the round of force, so the ending asks about it
/// three times in that round (asking, counting, and before the force), and it leaves at the third.
#[tokio::test]
async fn kr_req_07_60_a_process_that_leaves_while_the_ending_waits_is_not_forced() {
    let stand_in = stand_in();
    let server = start(&stand_in, "ignore-eof", PLAIN).await;
    let (first, late) = (idler(), stubborn_idler());
    let record = LeavesInTheWait {
        late: late.identity.clone(),
        inner: LateRecord::of(&server, Record::of(&server), &first, &late),
        asked: std::sync::atomic::AtomicUsize::new(0),
        until: 3,
    };

    let begun = Instant::now();
    let retirement = server.retire(&record, begun.into()).await;
    let ended_at = begun.elapsed();
    let still_running = !gone(&late.identity);
    let _ = kr_ipc::identity::stop_process(&late.identity, kr_ipc::identity::Stop::Kill);
    assert!(
        retirement.forced.is_empty(),
        "a process that left was forced: {:?}",
        retirement.forced
    );
    assert!(
        retirement.survivors.is_empty(),
        "it is not the session's to report: {:?}",
        retirement.survivors
    );
    assert!(still_running, "it was left running, not ended");
    assert!(
        ended_at >= FIVE_SECONDS,
        "the ending waited for the window to be over: {ended_at:?}"
    );
    assert!(
        record.asked.load(std::sync::atomic::Ordering::SeqCst) >= 3,
        "the process was asked about three times, the third after the wait"
    );
}

/// A server that writes without end to its error stream is not stopped by it, and only the last of
/// what it wrote is kept.
#[tokio::test]
async fn kr_req_07_60_a_server_that_floods_its_error_stream_goes_on_and_only_its_last_part_is_kept()
{
    let stand_in = stand_in();
    let server = start(&stand_in, "flood-stderr", PLAIN).await;
    let record = Record::of(&server);
    let _session = to_the_approval(&server).await;
    // The lines are numbered. The first is gone once more than the bound has been written after
    // it, and what is left is the end of what was written.
    let started = Instant::now();
    loop {
        let tail = server.error_tail();
        if !tail.contains("stand-in noise 0 ") && tail.len() >= MAX_ERROR_BYTES - 4096 {
            assert!(tail.len() <= MAX_ERROR_BYTES + 4, "{} bytes", tail.len());
            let numbers: Vec<u32> = tail
                .lines()
                .filter_map(|line| line.strip_prefix("stand-in noise "))
                .filter_map(|rest| rest.split(' ').next()?.parse().ok())
                .collect();
            assert!(
                numbers.windows(2).all(|pair| pair[1] == pair[0] + 1),
                "what is kept is the end of the stream without a gap: {numbers:?}"
            );
            assert!(numbers[0] > 0, "{numbers:?}");
            break;
        }
        assert!(started.elapsed() < LIVENESS, "the tail never rolled over");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let retirement = server.retire(&record, Instant::now().into()).await;
    assert!(retirement.survivors.is_empty());
}

/// A program is started only when it is the executable the record names, named by an absolute
/// path, with an environment whose names are names.
#[tokio::test]
async fn kr_req_07_60_a_server_is_started_only_as_the_record_names_it() {
    let stand_in = stand_in();
    let directory = stand_in.directory.path();
    let environment = presented("", PLAIN);
    let arguments = [
        "app-server".to_owned(),
        "--listen".to_owned(),
        "stdio://".to_owned(),
    ];
    let wrong = Digest256::from_bytes([1; 32]);
    let refused = Server::start(
        &ServerSpec {
            executable: &stand_in.executable,
            digest: &wrong,
            arguments: &arguments,
            directory,
            presented: &environment,
        },
        deadline(),
        &rooms(),
    )
    .await
    .expect_err("an executable the record does not name is not started");
    assert!(refused.contains("signed record"), "{refused}");

    let relative = Server::start(
        &ServerSpec {
            executable: Path::new("codex"),
            digest: &stand_in.digest,
            arguments: &arguments,
            directory,
            presented: &environment,
        },
        deadline(),
        &rooms(),
    )
    .await
    .expect_err("a relative path names two files and is not started");
    assert!(relative.contains("absolute"), "{relative}");

    // A name with an equals sign in it would set another variable than the one it spells.
    let mut forged = presented("", PLAIN);
    forged.push((
        OsString::from("KR_CREDENTIAL=forged"),
        OsString::from("value"),
    ));
    let forged = Server::start(
        &ServerSpec {
            executable: &stand_in.executable,
            digest: &stand_in.digest,
            arguments: &arguments,
            directory,
            presented: &forged,
        },
        deadline(),
        &rooms(),
    )
    .await
    .expect_err("an environment with a name that is not one is not started");
    assert!(forged.contains("environment"), "{forged}");
}

/// A server is started in a group of its own, in the directory asked, with the presented
/// environment less the two variables of the launch and nothing of the worker's own.
#[tokio::test]
async fn kr_req_07_60_a_server_is_started_as_a_session_runs_it() {
    let stand_in = stand_in();
    let mut environment = presented("report-environment", PLAIN);
    environment.push((OsString::from("VISIBLE"), OsString::from("to-the-server")));
    let arguments = [
        "app-server".to_owned(),
        "--listen".to_owned(),
        "stdio://".to_owned(),
    ];
    let turn = START_TURN.lock().await;
    let server = Server::start(
        &ServerSpec {
            executable: &stand_in.executable,
            digest: &stand_in.digest,
            arguments: &arguments,
            directory: stand_in.directory.path(),
            presented: &environment,
        },
        deadline(),
        &rooms(),
    )
    .await
    .expect("the server starts");
    drop(turn);
    // The stand-in says its directory and each variable it was given, and then that it is done.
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
    for withheld in ["KR_REGISTRATION", "KR_CREDENTIAL"] {
        assert!(
            !said.contains(&format!("variable {withheld}=")),
            "{withheld} reached the server: {said}"
        );
    }
    assert!(
        !said.contains("variable HOME="),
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

    // The server leads a group of its own.
    let pid = server.identity().pid.get().to_string();
    let group = std::process::Command::new("/bin/ps")
        .args(["-o", "pgid=", "-p", &pid])
        .output()
        .expect("ps runs");
    assert_eq!(String::from_utf8_lossy(&group.stdout).trim(), pid);
    let record = Record::of(&server);
    let retirement = server.retire(&record, Instant::now().into()).await;
    assert!(retirement.survivors.is_empty());
}

/// A server that is dropped without being retired is ended: nothing a holder of its pipes does
/// keeps it.
#[tokio::test]
async fn kr_req_07_60_a_server_that_is_dropped_is_ended() {
    let stand_in = stand_in();
    let server = start(&stand_in, "ignore-eof,ignore-term", PLAIN).await;
    let identity = server.identity().clone();
    // Another holder of the pipes, which the guard must not wait for.
    let pipes = server.take_pipes();
    assert!(!gone(&identity));
    drop(server);
    let ended = goes(&identity).await;
    // Whatever the guard did, nothing is left running by this test.
    let _ = kr_ipc::identity::stop_process(&identity, kr_ipc::identity::Stop::Kill);
    drop(pipes);
    assert!(ended, "the server outlived its guard");
}

/// A server that starts a command whenever it is told to end, and does not end, leaves commands
/// that appeared after the first look at the record: each is recorded by a look just before the
/// server is ended, and ended with it.
#[tokio::test]
async fn kr_req_07_60_a_command_started_while_the_server_is_being_ended_is_ended_too() {
    let stand_in = stand_in();
    let server = start(&stand_in, "ignore-eof,ignore-term,spawn-late", PLAIN).await;
    let record = Record::of(&server);
    let _session = to_the_approval(&server).await;
    let _first = command_of(&server, &record).await;

    let retirement = server.retire(&record, Instant::now().into()).await;
    assert_eq!(retirement.ended, Ended::Force);
    assert!(retirement.survivors.is_empty(), "{retirement:?}");
    // The command of the turn, one for the end of the input and one for the terminate: each was
    // recorded, and each is gone.
    let started: Vec<u64> = server
        .error_tail()
        .lines()
        .filter_map(|line| line.strip_prefix("stand-in: started command "))
        .filter_map(|pid| pid.trim().parse().ok())
        .collect();
    assert_eq!(started.len(), 3, "{}", server.error_tail());
    let named = record.named.lock().expect("the list").clone();
    for pid in started {
        let recorded = named
            .iter()
            .find(|process| process.pid.get() == pid)
            .unwrap_or_else(|| panic!("command {pid} was never recorded: {named:?}"));
        assert!(gone(recorded), "command {pid} is still running");
    }
}

/// A write that waits on a server that reads nothing is not left waiting when the input is closed.
#[tokio::test]
async fn kr_req_07_60_a_write_that_waits_on_the_servers_input_ends_when_the_input_is_closed() {
    use tokio::io::AsyncWriteExt as _;

    // A server that never reads its input: the pipe fills and a write waits.
    let sleep = Path::new("/bin/sleep");
    let digest = Digest256::from_bytes(Sha256::digest(std::fs::read(sleep).expect("sleep")).into());
    let environment = presented("", PLAIN);
    let turn = START_TURN.lock().await;
    let server = Server::start(
        &ServerSpec {
            executable: sleep,
            digest: &digest,
            arguments: &["300".to_owned()],
            directory: Path::new("/"),
            presented: &environment,
        },
        deadline(),
        &rooms(),
    )
    .await
    .expect("sleep starts");
    drop(turn);
    let (_output, input) = server.take_pipes().expect("the pipes");
    let mut writer = input.clone();
    let mut closer = input;
    let (parked, waiting) = tokio::sync::oneshot::channel();
    let writing = tokio::spawn(async move {
        use std::pin::Pin;
        use std::task::Poll;
        use tokio::io::AsyncWrite as _;
        let block = vec![b'x'; 1 << 20];
        let mut sent = 0;
        let mut parked = Some(parked);
        // Written until the pipe is full, and then it is said that the write waits.
        std::future::poll_fn(|cx| {
            loop {
                match Pin::new(&mut writer).poll_write(cx, &block[sent..]) {
                    Poll::Ready(Ok(count)) => {
                        sent += count;
                        if sent == block.len() {
                            return Poll::Ready(Ok(()));
                        }
                    }
                    Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
                    Poll::Pending => {
                        if let Some(parked) = parked.take() {
                            let _ = parked.send(());
                        }
                        return Poll::Pending;
                    }
                }
            }
        })
        .await
    });
    tokio::time::timeout(PROMPT, waiting)
        .await
        .expect("the write reached a full pipe")
        .expect("the write said so");
    // The close is another holder's.
    closer.shutdown().await.expect("the input closes");
    let ended = tokio::time::timeout(PROMPT, writing)
        .await
        .expect("the waiting write was woken")
        .expect("the task ends");
    assert!(ended.is_err(), "the write failed as the input was closed");
}

/// The creation of a server's process, and who owns a process that arrives after its caller has
/// left.
///
/// The program is the system shell, which writes its number to a file and then becomes `sleep` for
/// a minute: it ends by itself in a minute, or when what started it ends it. A start that is let
/// through the lock and the identity read in time leaves the program running unless the creation
/// ends it, so a program that is gone within the bound is gone by the creation's own act.
mod late_child {
    use std::ffi::OsString;
    use std::future::Future;
    use std::path::{Path, PathBuf};
    use std::pin::Pin;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::task::{Context, Wake, Waker};
    use std::time::Duration;

    use kr_ipc::identity::{ProcessState, process_state, started_process_identity};
    use kr_protocol::scalars::Digest256;
    use kr_worker::broker::server::{Server, ServerSpec};
    use kr_worker::testing::{
        CreationSeams, HELPER_ROOM, PAUSE_MAX, Pause, Releasing, Rooms, install_creation_seams,
        start_lock_busy,
    };
    use sha2::{Digest as _, Sha256};

    /// How long a case waits for something that has to happen before it says it did not.
    const BOUND: Duration = Duration::from_secs(30);

    /// How long a late child is given to be gone: the creation's own bound for ending it, with
    /// some room for the process table.
    const GONE_WITHIN: Duration = Duration::from_secs(8);

    /// The program: writes its number to the file the environment names, and then waits a minute.
    const PROGRAM: &str = "echo $$ > \"$KR_PID_FILE\"; exec /bin/sleep 60";

    /// Waits until `condition` holds, and says by `what` that it did not within `bound`.
    async fn until(mut condition: impl FnMut() -> bool, bound: Duration, what: &str) {
        let end = std::time::Instant::now() + bound;
        while !condition() {
            assert!(
                std::time::Instant::now() < end,
                "{what}: not so after {bound:?}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// The program's file, its digest and a folder for what it writes.
    struct Program {
        directory: tempfile::TempDir,
        executable: PathBuf,
        digest: Digest256,
    }

    impl Program {
        fn new() -> Self {
            let executable = std::fs::canonicalize("/bin/sh").expect("the shell's path");
            let digest = Digest256::from_bytes(
                Sha256::digest(std::fs::read(&executable).expect("the shell is read")).into(),
            );
            Self {
                directory: tempfile::tempdir().expect("a directory"),
                executable,
                digest,
            }
        }

        fn pid_file(&self, name: &str) -> PathBuf {
            self.directory.path().join(name)
        }

        /// Starts the program, which writes its number to `pid_file`.
        fn start(
            &self,
            pid_file: &Path,
            deadline: tokio::time::Instant,
            rooms: Rooms,
        ) -> impl Future<Output = Result<Server, String>> + use<> {
            let executable = self.executable.clone();
            let digest = self.digest;
            let directory = self.directory.path().to_path_buf();
            let environment = vec![(
                OsString::from("KR_PID_FILE"),
                pid_file.as_os_str().to_owned(),
            )];
            async move {
                Server::start(
                    &ServerSpec {
                        executable: &executable,
                        digest: &digest,
                        arguments: &["-c".to_owned(), PROGRAM.to_owned()],
                        directory: &directory,
                        presented: &environment,
                    },
                    deadline,
                    &rooms,
                )
                .await
            }
        }
    }

    /// The number the program wrote, once it has.
    fn written(pid_file: &Path) -> Option<u32> {
        std::fs::read_to_string(pid_file)
            .ok()
            .and_then(|text| text.trim().parse().ok())
    }

    /// Says that the program that wrote `pid_file` ran: its number is there.
    async fn ran(pid_file: &Path, what: &str) {
        until(
            || written(pid_file).is_some(),
            BOUND,
            &format!("{what}: the program was started"),
        )
        .await;
    }

    /// Whether the program that wrote `pid_file` is gone within [`GONE_WITHIN`]. The case that
    /// asks says it in its own words when it is not.
    async fn is_gone(pid_file: &Path) -> bool {
        let pid = written(pid_file).expect("the number");
        // A question the system does not answer is not an end.
        let Ok(identity) = started_process_identity(pid) else {
            return false;
        };
        let end = std::time::Instant::now() + GONE_WITHIN;
        while process_state(&identity) != ProcessState::Ended {
            if std::time::Instant::now() >= end {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        true
    }

    /// Whether the program that wrote `pid_file` is gone now: asked once, with no wait. A process
    /// that has ended gives an identity that reads as ended, and a question the system does not
    /// answer is not an end.
    fn is_gone_now(pid_file: &Path) -> bool {
        let Some(pid) = written(pid_file) else {
            return false;
        };
        match started_process_identity(pid) {
            Ok(identity) => process_state(&identity) == ProcessState::Ended,
            Err(_) => false,
        }
    }

    /// A waker that says whether it was woken.
    #[derive(Default)]
    struct Woken(AtomicBool);

    impl Wake for Woken {
        fn wake(self: Arc<Self>) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    /// The creation is held at both of its seams, and the program is alive between them.
    struct Held {
        before_spawn: Arc<Pause>,
        before_identity: Arc<Pause>,
        _let_go: (Releasing, Releasing),
        _seams: kr_worker::testing::CreationSeamsInstalled,
    }

    impl Held {
        fn install(program: &Program) -> Self {
            let before_spawn = Pause::new();
            let before_identity = Pause::new();
            let seams = install_creation_seams(
                &program.executable,
                CreationSeams {
                    before_spawn: Some(Arc::clone(&before_spawn)),
                    before_identity: Some(Arc::clone(&before_identity)),
                },
            );
            Self {
                _let_go: (before_spawn.releasing(), before_identity.releasing()),
                before_spawn,
                before_identity,
                _seams: seams,
            }
        }
    }

    /// A start that nothing holds up reaches the phase before the cases': its program runs, and is
    /// gone once the start has answered and been let go, whichever it answered.
    ///
    /// The answer is kept until the program has written its number: a server that is dropped ends
    /// its program, and a shell that is ended at once writes its number in only some runs.
    async fn a_start_nothing_holds_up(program: &Program, rooms: &Rooms) {
        let good = program.pid_file("good.pid");
        let answer = program
            .start(&good, tokio::time::Instant::now() + BOUND, rooms.clone())
            .await;
        until(
            || written(&good).is_some(),
            BOUND,
            "a start that nothing holds up: the program was started",
        )
        .await;
        drop(answer);
        assert!(
            is_gone(&good).await,
            "a start that nothing holds up: the program was not ended once the start was let go"
        );
    }

    /// KR-REQ-11.26: a start whose caller leaves at its deadline while the creation is held answers
    /// at that deadline, and the process the creation makes late is ended by its handle and
    /// collected.
    ///
    /// Red until the creation is a job of a helper that owns what it makes late: a creation that
    /// runs in its caller's own future holds the caller with it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn kr_req_11_26_a_child_made_after_its_callers_deadline_is_ended_by_the_creation() {
        let _turn = super::START_TURN.lock().await;
        let program = Program::new();
        let rooms = Rooms::new(HELPER_ROOM);
        a_start_nothing_holds_up(&program, &rooms).await;

        let held = Held::install(&program);
        let late = program.pid_file("late.pid");
        let begun = std::time::Instant::now();
        let answer = program
            .start(
                &late,
                tokio::time::Instant::now() + Duration::from_millis(300),
                rooms.clone(),
            )
            .await;
        assert!(
            begun.elapsed() < PAUSE_MAX / 2,
            "a start whose creation was held was held with it past its caller's deadline"
        );
        assert!(
            answer.is_err(),
            "a start whose creation was held past the caller's deadline answered a server"
        );
        assert!(held.before_spawn.arrived(), "the creation was never held");
        assert!(
            written(&late).is_none(),
            "the program ran while its creation was held"
        );
        // The creation, let go, makes its program, which runs while the creation is held again
        // before it reads the identity.
        held.before_spawn.release();
        until(
            || written(&late).is_some(),
            BOUND,
            "the creation, let go, made its program",
        )
        .await;
        held.before_identity.release();
        // The room goes back only after the thread has ended and dropped what the job made, so
        // once it is back the child is asked about once, with no wait.
        until(
            || rooms.free() == HELPER_ROOM,
            BOUND,
            "the creation, let go, finished with the program it made",
        )
        .await;
        assert!(
            is_gone_now(&late),
            "a child made after its caller's deadline was not ended by the creation that made it"
        );
    }

    /// KR-REQ-11.26: a start that an outer timeout drops while the creation is held is dropped at
    /// that timeout, and the process the creation makes late is ended by its handle and collected.
    ///
    /// Red until the creation is a job of a helper that owns what it makes late: a creation that
    /// runs in its caller's own future holds the caller with it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn kr_req_11_26_a_child_made_after_its_caller_was_dropped_is_ended_by_the_creation() {
        let _turn = super::START_TURN.lock().await;
        let program = Program::new();
        let rooms = Rooms::new(HELPER_ROOM);
        a_start_nothing_holds_up(&program, &rooms).await;

        let held = Held::install(&program);
        let dropped = program.pid_file("dropped.pid");
        let begun = std::time::Instant::now();
        let outer = tokio::time::timeout(
            Duration::from_millis(300),
            program.start(&dropped, tokio::time::Instant::now() + BOUND, rooms.clone()),
        )
        .await;
        assert!(
            begun.elapsed() < PAUSE_MAX / 2,
            "a start whose creation was held was held with it past its outer timeout"
        );
        assert!(
            outer.is_err(),
            "a start whose creation was held finished before its outer timeout"
        );
        assert!(held.before_spawn.arrived(), "the creation was never held");
        held.before_spawn.release();
        until(
            || written(&dropped).is_some(),
            BOUND,
            "the creation, let go, made its program",
        )
        .await;
        held.before_identity.release();
        until(
            || rooms.free() == HELPER_ROOM,
            BOUND,
            "the creation, let go, finished with the program it made",
        )
        .await;
        assert!(
            is_gone_now(&dropped),
            "a child made after its caller was dropped was not ended by the creation that made it"
        );
    }

    /// KR-REQ-11.26: the start lock is let go as soon as the process exists, so a second start goes
    /// on while the first one's identity is being read; and a first start whose caller is dropped
    /// after the creation published it and before the caller took it has its process ended.
    ///
    /// It passes while the creation runs in its caller's own future, because that future's drop
    /// ends the server it holds; it guards the path that the cure must not break.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn kr_req_11_26_a_second_start_goes_on_while_an_identity_is_read_and_a_published_child_nobody_took_is_ended()
     {
        let _turn = super::START_TURN.lock().await;
        let program = Program::new();
        let rooms = Rooms::new(HELPER_ROOM);
        let held = Pause::new();
        let _let_go = held.releasing();
        let _seams = install_creation_seams(
            &program.executable,
            CreationSeams {
                before_spawn: None,
                before_identity: Some(Arc::clone(&held)),
            },
        );
        let first = program.pid_file("first.pid");
        let woken = Arc::new(Woken::default());
        let waker = Waker::from(Arc::clone(&woken));
        let mut context = Context::from_waker(&waker);
        let mut start: Pin<Box<dyn Future<Output = Result<Server, String>>>> =
            Box::pin(program.start(&first, tokio::time::Instant::now() + BOUND, rooms.clone()));
        // The start is polled until its creation is held, as a caller that is woken would. What
        // woke it before the creation was held is not the publication, so each poll clears the mark.
        until(
            || {
                woken.0.store(false, Ordering::SeqCst);
                assert!(
                    start.as_mut().poll(&mut context).is_pending(),
                    "a start whose creation is held answered"
                );
                held.arrived()
            },
            BOUND,
            "the first creation reached its identity read",
        )
        .await;

        // The lock was let go when the process was created: a second start goes through its own
        // creation while the first one's identity read is held.
        let second = program.pid_file("second.pid");
        let busy_before = start_lock_busy();
        let second_start = tokio::spawn(program.start(
            &second,
            tokio::time::Instant::now() + BOUND,
            rooms.clone(),
        ));
        until(
            || written(&second).is_some() || start_lock_busy() != busy_before,
            BOUND,
            "the second start was neither seen creating its process nor seen waiting for the lock",
        )
        .await;
        assert_eq!(
            start_lock_busy(),
            busy_before,
            "the second start waited for the start lock while the first one's identity was read"
        );
        assert!(
            written(&second).is_some(),
            "the second start did not create its process while the first one's identity was read"
        );

        // The first creation publishes its process, and its caller is dropped before it takes it.
        held.release();
        until(
            || woken.0.load(Ordering::SeqCst),
            BOUND,
            "the first creation published its process",
        )
        .await;
        drop(start);
        ran(&first, "a published child that nobody took").await;
        until(
            || rooms.free() == HELPER_ROOM,
            BOUND,
            "the creation and the second start finished with their programs",
        )
        .await;
        assert!(
            is_gone_now(&first),
            "a published child that nobody took was not ended"
        );
        let _ = second_start.await;
    }
}
