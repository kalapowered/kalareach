//! The real Codex server's unelevated sandbox inside the jobs a session gives it.
//!
//! The server here is the vendor's own `codex.exe app-server`, release 0.155.1, started the way a
//! session starts one (`Server::start`, in a job of its own inside the session's job, on private
//! pipes) and told `[windows] sandbox = "unelevated"`. A command the server runs under that
//! sandbox must be held by both jobs, carry a restricted token (which a command run with no
//! sandbox does not), and end with the server's retirement while the session's own processes live.
//!
//! The program is never run unless the host names it: the case is ignored by default and takes
//! the full path of the release asset from `KR_CODEX_EXE`, which it runs where it stands, and the
//! name of the outbound block rule for that program from `KR_CODEX_FIREWALL_RULE`; the SHA-256 the
//! asset must have is pinned below. It runs in a private home with no sign-in and no model turn
//! (see `support`); each connection that reaches the case's recorder is listed, and the case does
//! not claim that nothing else was attempted.
//!
//! | Row | What is checked here |
//! | --- | --- |
//! | KR-REQ-07.64 | The sandbox command and its descendant are in the server's job and the session's, by the jobs' own lists and by the system's own answer; the server's retirement reads empty and ends them while the session's processes run |

#![cfg(windows)]
#![expect(
    unsafe_code,
    reason = "reading a process's token and its job membership have no safe form"
)]

mod support;

use std::collections::HashMap;
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use kr_ipc::identity::{ProcessState, process_state, started_process_identity};
use kr_protocol::identity::ProcessStartIdentity;
use kr_worker::broker::server::{Emptiness, Ended, Owned, Server, ServerSpec};
use kr_worker::windows::job::{AgentJob, MemberReading, SessionJob, record};
use kr_worker::windows::launch::{Child, Environment, Spec, Stdio, start};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use windows_sys::Win32::Security::{IsTokenRestricted, TOKEN_QUERY};
use windows_sys::Win32::System::JobObjects::IsProcessInJob;
use windows_sys::Win32::System::Threading::{
    OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};

/// The SHA-256 of the release asset `codex-x86_64-pc-windows-msvc.exe` of release 0.155.1, as the
/// release's own page lists it.
const ASSET_SHA256: &str = "eba0f32c976667cb9298efafd98513e823eeda7b576a03ec658bb8be8d336316";

/// How long the case runs from the server's start to the end of its retirement.
const CASE_BOUND: Duration = Duration::from_secs(60);

/// How long a process the ending ended is given to read as ended.
const ENDS_BY: Duration = Duration::from_secs(10);

/// How long the probe is given.
const PROBE_BOUND: Duration = Duration::from_secs(25);

/// The pointer the package's probe reads the sandbox's word at, and the word the release prints
/// for the unelevated sandbox (its pinned fixture's).
const MODE_POINTER: &str = "/checks/sandbox.helpers/details/sandbox backend";
const UNELEVATED_WORD: &str = "<redacted>";

/// What the ending noted, as a session's record would.
#[derive(Default)]
struct Noted {
    forced: Mutex<Vec<ProcessStartIdentity>>,
}

impl Owned for Noted {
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
        eprintln!("process {} was not ended: {why}", process.pid);
    }

    fn retired(&self, _root: &ProcessStartIdentity, _emptiness: Emptiness) {}
}

/// A session whose root shell and a separate shell are real processes in its job, the second in a
/// job of its own that the server's job does not hold.
struct Session {
    job: Arc<SessionJob>,
    _agents: [AgentJob; 2],
    _shells: [Child; 2],
    root: u32,
    separate: u32,
}

fn shell(job: &SessionJob, agent: &AgentJob, environment: &Environment) -> Child {
    let system = std::env::var_os("SystemRoot").expect("a system variable");
    let program = Path::new(&system).join("System32").join("cmd.exe");
    let arguments = ["/d", "/c", "ping.exe", "-n", "120", "127.0.0.1"].map(str::to_owned);
    start(&Spec {
        program: &program,
        arguments: &arguments,
        directory: Path::new(&system),
        environment,
        session: Some(job),
        agent,
        stdin: Stdio::Null,
        stdout: Stdio::Null,
        stderr: Stdio::Null,
    })
    .expect("a shell of the session starts")
}

fn session(environment: &Environment) -> Session {
    let job = Arc::new(SessionJob::create().expect("the session's job"));
    let agents = [
        AgentJob::create().expect("a job"),
        AgentJob::create().expect("a job"),
    ];
    let shells = [
        shell(&job, &agents[0], environment),
        shell(&job, &agents[1], environment),
    ];
    let (root, separate) = (shells[0].id(), shells[1].id());
    record(root, &job);
    Session {
        job,
        _agents: agents,
        _shells: shells,
        root,
        separate,
    }
}

fn running(pid: u32) -> bool {
    started_process_identity(pid)
        .is_ok_and(|identity| process_state(&identity) != ProcessState::Ended)
}

/// The image name of each running process, as the system's task list names it.
fn images() -> HashMap<u32, String> {
    let output = std::process::Command::new("tasklist")
        .args(["/NH", "/FO", "CSV"])
        .output()
        .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
        .unwrap_or_default();
    output
        .lines()
        .filter_map(|line| {
            let mut fields = line.split("\",\"");
            let name = fields.next()?.trim_matches('"').to_ascii_lowercase();
            let pid = fields.next()?.parse().ok()?;
            Some((pid, name))
        })
        .collect()
}

fn open(pid: u32) -> OwnedHandle {
    // SAFETY: the rights and the identifier are values; the call returns a handle this case owns,
    // or null.
    let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    assert!(
        !raw.is_null(),
        "process {pid} is not readable: {}",
        std::io::Error::last_os_error()
    );
    // SAFETY: the call reported a handle this case owns and nothing else holds.
    unsafe { OwnedHandle::from_raw_handle(raw.cast()) }
}

/// Whether the process's token carries restricting identifiers: a fact only a sandbox that made
/// the token gives.
fn restricted(process: &OwnedHandle) -> bool {
    let mut token = std::ptr::null_mut();
    // SAFETY: the process handle is open for the call and `token` is a place for one handle.
    let opened =
        unsafe { OpenProcessToken(process.as_raw_handle().cast(), TOKEN_QUERY, &mut token) };
    assert!(
        opened != 0,
        "the process's token is not readable: {}",
        std::io::Error::last_os_error()
    );
    // SAFETY: the call reported a handle this case owns and nothing else holds.
    let token = unsafe { OwnedHandle::from_raw_handle(token.cast()) };
    // SAFETY: the token handle is open for the call.
    unsafe { IsTokenRestricted(token.as_raw_handle().cast()) != 0 }
}

/// The system's own answer, asked by this case, to whether the process is in any job.
fn in_a_job(process: &OwnedHandle) -> bool {
    let mut result = 0_i32;
    // SAFETY: the process handle is open for the call; no job names any job the process is in.
    let asked = unsafe {
        IsProcessInJob(
            process.as_raw_handle().cast(),
            std::ptr::null_mut(),
            &mut result,
        )
    };
    assert!(asked != 0, "the system would not say");
    result != 0
}

struct Frames {
    lines: tokio::io::Lines<BufReader<kr_worker::broker::server::Output>>,
    input: kr_worker::broker::server::Input,
}

impl Frames {
    async fn write(&mut self, frame: &serde_json::Value) {
        self.input
            .write_all(format!("{frame}\n").as_bytes())
            .await
            .expect("the server reads");
    }

    async fn read(&mut self) -> serde_json::Value {
        let line = self
            .lines
            .next_line()
            .await
            .expect("it is readable")
            .expect("it has not ended");
        serde_json::from_str(&line).expect("a frame")
    }

    /// Reads until the response to `id`, noting what else arrived.
    async fn until_response(&mut self, id: &str, noted: &support::Evidence) -> serde_json::Value {
        loop {
            let frame = self.read().await;
            if frame["id"] == id && frame.get("method").is_none() {
                return frame;
            }
            noted.note(format!(
                "server frame: {}",
                frame["method"].as_str().unwrap_or("(response)")
            ));
        }
    }
}

fn arguments() -> [String; 3] {
    [
        "app-server".to_owned(),
        "--listen".to_owned(),
        "stdio://".to_owned(),
    ]
}

/// A command that outlives the case and has a descendant: a shell that runs a waiting program.
fn waiting_command() -> serde_json::Value {
    serde_json::json!(["cmd.exe", "/d", "/c", "ping.exe", "-n", "60", "127.0.0.1"])
}

/// The real server's sandbox command and its descendant are in both jobs, restricted, and end with
/// the server's retirement, which reads empty, while the session's own processes live.
#[tokio::test]
#[ignore = "runs the vendor's release program: needs KR_CODEX_EXE and KR_CODEX_FIREWALL_RULE"]
async fn kr_req_07_64_n1_the_real_servers_unelevated_command_is_in_both_jobs_and_ends_with_it() {
    let asset =
        PathBuf::from(std::env::var_os("KR_CODEX_EXE").expect("KR_CODEX_EXE names the asset"));
    let rule =
        std::env::var("KR_CODEX_FIREWALL_RULE").expect("KR_CODEX_FIREWALL_RULE names the rule");
    let isolation = support::Isolation::prepare(&asset, ASSET_SHA256, &rule);
    let evidence = Arc::clone(&isolation.evidence);
    let environment = isolation.environment();

    // The probe's word, before any server: the unelevated one, which is neither of the others.
    let (code, printed) = isolation
        .run(&["doctor", "--json"], PROBE_BOUND)
        .expect("the probe runs");
    let report: serde_json::Value =
        serde_json::from_slice(&printed).expect("the probe prints JSON");
    let word = report
        .pointer(MODE_POINTER)
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
    evidence.note(format!("probe exit {code:?}; sandbox word {word:?}"));
    evidence.note(
        "the probe tries GitHub and the model providers; the recorder's list at the end shows \
         which attempts reached it, and the firewall rule denies the rest",
    );
    assert_eq!(
        word.as_deref(),
        Some(UNELEVATED_WORD),
        "the probe's word is not the unelevated one"
    );

    let shells = Environment::from_pairs(&environment).expect("an environment");
    let session = session(&shells);
    let spec_environment = environment.clone();
    isolation.gate("before-sandbox");

    let outcome = futures_util::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(
        tokio::time::timeout(CASE_BOUND, async {
        let server = Server::start(
            &ServerSpec {
                executable: &isolation.executable,
                digest: &isolation.digest,
                arguments: &arguments(),
                directory: &isolation.work,
                presented: &spec_environment,
            },
            session.root,
        )
        .await
        .expect("the server starts");
        let (output, input) = server.take_pipes().expect("the pipes");
        let mut frames = Frames {
            lines: BufReader::new(output).lines(),
            input,
        };
        frames
            .write(&serde_json::json!({"id":"initialize","method":"initialize","params":{
                "clientInfo":{"name":"test","title":null,"version":"0"},
                "capabilities":{"experimentalApi":false,"requestAttestation":false}}}))
            .await;
        let initialized = frames.until_response("initialize", &evidence).await;
        assert!(initialized["result"].is_object(), "{initialized}");
        frames.write(&serde_json::json!({"method":"initialized"})).await;
        frames
            .write(&serde_json::json!({"id":"exec","method":"command/exec","params":{
                "command": waiting_command(),
                "timeoutMs": 55_000,
                "sandboxPolicy": {
                    "type": "workspaceWrite",
                    "writableRoots": [isolation.extra],
                    "networkAccess": false,
                    "excludeTmpdirEnvVar": true,
                    "excludeSlashTmp": true
                }}}))
            .await;

        // The sandbox command and its descendant: a shell and the program it waits on, which the
        // server's job lists once the sandbox has started them.
        let started = Instant::now();
        let (command, descendant) = loop {
            let names = images();
            let held = server.job().process_ids().expect("the server's job is read");
            let named = |wanted: &str| {
                held.iter()
                    .copied()
                    .find(|pid| *pid != u32::try_from(server.identity().pid.get()).unwrap_or(0) && names.get(pid).is_some_and(|name| name == wanted))
            };
            if let (Some(command), Some(descendant)) = (named("cmd.exe"), named("ping.exe")) {
                break (command, descendant);
            }
            assert!(
                started.elapsed() < Duration::from_secs(40),
                "the sandbox started no command; the server said: {}",
                server.error_tail()
            );
            tokio::time::sleep(Duration::from_millis(250)).await;
        };
        evidence.note(format!(
            "sandbox command {command}, descendant {descendant}, after {:?}",
            started.elapsed()
        ));

        let held_by_server = server.job().process_ids().expect("the server's job is read");
        let held_by_session = session.job.process_ids().expect("the session's job is read");
        let mut members = Vec::new();
        for pid in [command, descendant] {
            let process = open(pid);
            assert!(held_by_server.contains(&pid), "{pid} not in the server's job {held_by_server:?}");
            assert!(held_by_session.contains(&pid), "{pid} not in the session's job {held_by_session:?}");
            assert!(matches!(server.job().member(pid), MemberReading::Held(_)));
            assert!(session.job.holds(&process).expect("the system answers"), "{pid}");
            assert!(in_a_job(&process), "{pid}");
            assert!(restricted(&process), "{pid} carries no restricting identifiers: no sandbox made its token");
            members.push(started_process_identity(pid).expect("its identity"));
        }
        let server_process = open(u32::try_from(server.identity().pid.get()).expect("a number"));
        assert!(!restricted(&server_process), "the server's own token is not restricted");
        evidence.note("both jobs list and hold the command and its descendant; both tokens restricted; the server's is not");
        evidence.note(
            "breakaway: the release's CREATE_BREAKAWAY_FROM_JOB is used only by its daemon, \
             which `app-server --listen stdio://` does not start; the command was created through \
             a job list inside both jobs, which neither lets a process leave",
        );

        let noted = Noted::default();
        let retirement = server.retire(&noted, Instant::now().into()).await;
        evidence.note(format!(
            "retirement: ended {:?}, forced {:?}, survivors {:?}, emptiness {:?}",
            retirement.ended, retirement.forced, retirement.survivors, retirement.emptiness
        ));
        assert_eq!(retirement.emptiness, Emptiness::Empty, "{retirement:?}");
        assert!(retirement.survivors.is_empty(), "{retirement:?}");
        assert!(matches!(retirement.ended, Ended::Input | Ended::Force | Ended::Already));
        let waited = Instant::now();
        while members.iter().any(|member| process_state(member) != ProcessState::Ended) {
            assert!(waited.elapsed() < ENDS_BY, "a member did not read ended within {ENDS_BY:?}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(running(session.root), "the session's root shell ended with the server");
        assert!(running(session.separate), "the session's separate shell ended with the server");
        evidence.note("the server's command and descendant are gone; the root shell and the separate shell run");
        server.error_tail()
    }),
    ))
    .await;

    // The session's own processes end with its job, whatever the case came to.
    drop(session);
    let connections = isolation.finish();
    eprintln!("evidence recorder list: {connections:?}");
    match outcome {
        Ok(Ok(tail)) => eprintln!("evidence server error tail: {tail}"),
        Ok(Err(_)) => panic!("the case did not finish within {CASE_BOUND:?}"),
        Err(panic) => std::panic::resume_unwind(panic),
    }
}

/// The word the case would read from a report that holds none is none, so a report with another
/// shape cannot pass for the unelevated word.
#[test]
fn kr_req_07_64_n1_a_report_without_the_pointer_reads_no_word() {
    let report = serde_json::json!({"checks": {"sandbox.helpers": {"details": {"other": "x"}}}});
    assert!(report.pointer(MODE_POINTER).is_none());
}
