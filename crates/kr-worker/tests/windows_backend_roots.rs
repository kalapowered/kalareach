//! A server the worker starts for a session is a root of the session's record on Windows, and the
//! record holds its job.
//!
//! The server here is the Codex stand-in started the way a session starts one. The record is the
//! one a worker keeps: the processes below the server are read from the server's own job, a root
//! whose process has ended stays recorded until its retirement is, and the job is let go of only
//! when the retirement found it empty. The processes below the server are programs the case
//! creates in the server's job; a case ends only what it made. Build the stand-in before a
//! package-scoped run (`cargo build -p kr-codex-stand-in`).
//!
//! | Row | What is checked here |
//! | --- | --- |
//! | KR-REQ-07.64 | The record reads the server's own job, keeps a root that ended with something running below it, reads a job it was given after the job is let go, and notes nothing for a clean retirement |
//! | KR-REQ-07.60 | A retirement that could not tell, or left something running, keeps the registry's hold through the server's destruction |

#![cfg(windows)]

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use kr_ipc::identity::{
    ProcessState, Stop, ended_process_identity, process_state, started_process_identity,
    stop_process,
};
use kr_protocol::identity::ProcessStartIdentity;
use kr_protocol::scalars::Digest256;
use kr_worker::broker::server::{Emptiness, Ended, Owned, Server, ServerSpec};
use kr_worker::ownership::{MAX_RECORDED_PROCESSES, OwnedProcesses, OwnershipBoundary};
use kr_worker::windows::job::{AgentJob, MemberReading, SessionJob, agent_job, record};
use kr_worker::windows::launch::{Environment, Spec, Stdio, start};
use sha2::{Digest as _, Sha256};

const LIVENESS: Duration = Duration::from_secs(180);

/// A command that waits far longer than any case takes.
const PLAIN: &str = r#"["ping.exe", "-n", "120", "127.0.0.1"]"#;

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
    let built = std::env::current_exe()
        .expect("this case's path")
        .parent()
        .and_then(Path::parent)
        .expect("the directory the programs are built in")
        .join("codex-stand-in.exe");
    assert!(built.is_file(), "{} is not built", built.display());
    let directory = tempfile::Builder::new()
        .prefix("kr-roots-")
        .tempdir()
        .expect("a directory");
    let executable = directory.path().join("codex.exe");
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

/// A session's job, recorded under a root shell's number that no process has.
struct Session {
    job: Arc<SessionJob>,
    root: u32,
}

fn session() -> Session {
    static NEXT: AtomicU32 = AtomicU32::new(0x7f00_0000);
    let job = Arc::new(SessionJob::create().expect("the session's job"));
    let root = NEXT.fetch_add(4, Ordering::SeqCst);
    record(root, &job);
    Session { job, root }
}

fn presented() -> Vec<(OsString, OsString)> {
    let mut environment: Vec<(OsString, OsString)> =
        [("STAND_IN", ""), ("STAND_IN_COMMAND", PLAIN)]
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

async fn start_server(stand_in: &StandIn, session: &Session) -> Server {
    let arguments = [
        "app-server".to_owned(),
        "--listen".to_owned(),
        "stdio://".to_owned(),
    ];
    Server::start(
        &ServerSpec {
            executable: &stand_in.executable,
            digest: &stand_in.digest,
            arguments: &arguments,
            directory: stand_in.directory.path(),
            presented: &presented(),
        },
        session.root,
    )
    .await
    .expect("the server starts")
}

/// The session's record of what runs below a server, as the broker's session wires it.
struct Wired {
    owned: Mutex<OwnedProcesses>,
    retired: Mutex<Vec<(ProcessStartIdentity, Emptiness)>>,
}

impl Wired {
    /// Records `server` as the session does, inside the session's job or not.
    fn of(session: &Session, server: &Server, within_boundary: bool) -> Arc<Self> {
        let mut owned = OwnedProcesses::establish(
            OwnershipBoundary::JobObject { root: session.root },
            // The session's root shell has ended: what the closure reads is the server's.
            ended_process_identity(session.root),
        );
        owned.add_backend(
            server.identity().clone(),
            within_boundary,
            Some(Arc::clone(server.job())),
        );
        Arc::new(Self {
            owned: Mutex::new(owned),
            retired: Mutex::new(Vec::new()),
        })
    }

    fn owned(&self) -> std::sync::MutexGuard<'_, OwnedProcesses> {
        self.owned.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Owned for Wired {
    fn below(&self, server: &ProcessStartIdentity) -> Vec<ProcessStartIdentity> {
        let mut owned = self.owned();
        owned.observe();
        owned.below_backend(server)
    }

    fn left(&self, process: &ProcessStartIdentity) -> bool {
        self.owned().read_left(process)
    }

    fn forced(&self, process: &ProcessStartIdentity) {
        self.owned().note_forced(process);
    }

    fn unsignalled(&self, process: &ProcessStartIdentity, why: &str) {
        self.owned()
            .note_unestablished(format!("process {} was not ended: {why}", process.pid));
    }

    fn retired(&self, root: &ProcessStartIdentity, emptiness: Emptiness) {
        self.owned().retire_backend(root, emptiness);
        self.retired
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((root.clone(), emptiness));
    }
}

/// A program the case creates in `job` (and in the session's job when one is given), which waits
/// far longer than any case takes; only the case's own job ends it.
fn waiting_in(job: &AgentJob, session: Option<&Session>) -> ProcessStartIdentity {
    let system = std::env::var_os("SystemRoot").expect("a system variable");
    let program = Path::new(&system).join("System32").join("ping.exe");
    let environment = Environment::from_pairs(&presented()).expect("an environment");
    let arguments = ["-n", "120", "127.0.0.1"].map(str::to_owned);
    let child = start(&Spec {
        program: &program,
        arguments: &arguments,
        directory: Path::new(&system),
        environment: &environment,
        session: session.map(|session| &*session.job),
        agent: job,
        stdin: Stdio::Null,
        stdout: Stdio::Null,
        stderr: Stdio::Null,
    })
    .expect("the program starts");
    // The child's handles close here; the job holds the process.
    started_process_identity(child.id()).expect("its identity")
}

fn running(identity: &ProcessStartIdentity) -> bool {
    !matches!(process_state(identity), ProcessState::Ended)
}

fn eventually(what: &str, mut condition: impl FnMut() -> bool) {
    let started = Instant::now();
    while !condition() {
        assert!(started.elapsed() < LIVENESS, "{what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn end_root(server: &Server) {
    let _ = stop_process(server.identity(), Stop::Kill);
    eventually("the server's process ended", || !running(server.identity()));
}

/// Numbers that no process has, for the rows that fill the record.
const FILLERS: u32 = 0x7e00_0000;

/// A server whose process ended while a program it started still runs stays a recorded root when
/// the record is full and trimmed, the program stays recorded below it and is read from the job,
/// and the server's retirement ends the program.
#[tokio::test]
async fn kr_req_07_64_an_exited_server_root_with_a_running_grandchild_survives_record_pressure() {
    let (stand_in, session) = (stand_in(), session());
    let server = start_server(&stand_in, &session).await;
    let wired = Wired::of(&session, &server, true);
    let below = waiting_in(server.job(), Some(&session));
    wired.owned().observe();
    assert_eq!(
        wired.owned().below_backend(server.identity()),
        vec![below.clone()]
    );
    end_root(&server);

    // The record holds more rows than its bound: each is a server whose process has ended and
    // whose retirement is recorded. All are added before any is retired, so that the adding of one
    // does not trim the others away: a server stays until its retirement is recorded.
    {
        let mut owned = wired.owned();
        let fillers: Vec<_> = (0..u32::try_from(MAX_RECORDED_PROCESSES).expect("a count"))
            .map(|number| ended_process_identity(FILLERS + 4 * number))
            .collect();
        for filler in &fillers {
            owned.add_backend(filler.clone(), true, None);
        }
        for filler in &fillers {
            owned.retire_backend(filler, Emptiness::Empty);
        }
    }
    // A program the full record has no room for is started in the server's job: observing it
    // trims the record, which drops the fillers and keeps the exited server and what runs below it.
    let late = waiting_in(server.job(), Some(&session));
    wired.owned().observe();
    {
        let owned = wired.owned();
        assert!(
            owned.is_backend(server.identity()),
            "the exited server was forgotten when the record was trimmed"
        );
        let held = owned.below_backend(server.identity());
        assert!(held.contains(&below), "{held:?}");
        assert!(
            held.contains(&late),
            "the trim made room for the program: {held:?}"
        );
        assert!(
            owned.unestablished().is_empty(),
            "{:?}",
            owned.unestablished()
        );
    }

    let retirement = server.retire(&*wired, tokio::time::Instant::now()).await;
    assert_eq!(retirement.emptiness, Emptiness::Empty);
    for program in [&below, &late] {
        assert!(
            retirement.forced.contains(program),
            "{:?}",
            retirement.forced
        );
    }
    eventually("the programs below the server ended", || {
        !running(&below) && !running(&late)
    });
    assert!(!wired.owned().is_backend(server.identity()));
}

/// A server whose process ended, with the record having read it ended, is retired while a copy
/// of the record that read a program below it is out, and the program survives: the record keeps
/// the server's row through a trim that fills it, for as long as the program runs, and drops the
/// row with the program at the first trim after the program ends. The reads are made in this order
/// because the record is trimmed on each: the fillers are added while the program runs and the
/// program ends before any later read, so the next trim is the one that finds nothing below the
/// server. The program that fills the next read is in the session's job and not the server's,
/// since the retirement lets the record read no job of the server.
#[tokio::test]
async fn kr_req_07_64_a_server_retired_while_a_copy_is_out_keeps_its_row_for_what_runs_below_it() {
    let (stand_in, session) = (stand_in(), session());
    let server = start_server(&stand_in, &session).await;
    let wired = Wired::of(&session, &server, true);
    let identity = server.identity().clone();
    let job = Arc::clone(server.job());
    let in_the_record = |process: &ProcessStartIdentity| {
        wired
            .owned()
            .terminated()
            .iter()
            .any(|recorded| recorded.identity == *process)
    };

    // The server's process ends and the record reads it, so its entry for the walk goes. A copy
    // reads a program below it; the server is retired and the program survives; the copy is put
    // back.
    end_root(&server);
    wired.owned().observe();
    let mut copy = wired.owned().begin_observation();
    let below = waiting_in(&job, Some(&session));
    copy.read();
    job.refuse_to_end(true);
    let retirement = server.retire(&*wired, tokio::time::Instant::now()).await;
    assert_eq!(retirement.emptiness, Emptiness::Nonempty);
    wired.owned().finish_observation(copy);
    assert!(!wired.owned().is_backend(&identity));
    assert!(
        running(&below),
        "nothing ended the program the retirement could not"
    );

    // The record holds more rows than its bound, all added while the program runs, so that each
    // trim finds the server with a program running below it. The fillers are retired after.
    {
        let mut owned = wired.owned();
        let fillers: Vec<_> = (0..u32::try_from(MAX_RECORDED_PROCESSES).expect("a count"))
            .map(|number| ended_process_identity(FILLERS + 4 * number))
            .collect();
        for filler in &fillers {
            owned.add_backend(filler.clone(), true, None);
        }
        for filler in &fillers {
            owned.retire_backend(filler, Emptiness::Empty);
        }
    }
    assert!(
        in_the_record(&identity),
        "the record dropped the server's row while a program ran below it"
    );

    // The program ends and nothing reads it yet. The next read is of a program of the session's
    // job, and its trim is the first after the program below the server ended.
    job.refuse_to_end(false);
    let _ = job.terminate(1);
    eventually("the program below the server ended", || !running(&below));
    let other = AgentJob::create().expect("a job of the case's own");
    let later = waiting_in(&other, Some(&session));
    wired.owned().observe();
    assert!(
        !in_the_record(&identity) && !in_the_record(&below),
        "the rows of the server and of the program that ended were kept"
    );

    // The case ends what it made.
    let _ = other.terminate(1);
    eventually("the later program ended", || !running(&later));
    kr_worker::windows::job::release_agent(&identity);
}

/// A retirement that found the job empty leaves a record that reads complete at the closure: no
/// "no job kept" note, no survivor, and the registry has let the job go.
#[tokio::test]
async fn kr_req_07_64_a_clean_retirement_reads_complete_at_closure() {
    let (stand_in, session) = (stand_in(), session());
    let server = start_server(&stand_in, &session).await;
    let wired = Wired::of(&session, &server, true);
    let retirement = server.retire(&*wired, tokio::time::Instant::now()).await;
    assert_eq!(retirement.emptiness, Emptiness::Empty);
    assert!(retirement.survivors.is_empty());
    assert!(
        agent_job(server.identity()).is_none(),
        "an empty job is let go"
    );

    let mut owned = wired.owned();
    owned.observe();
    assert!(
        owned.unestablished().is_empty(),
        "{:?}",
        owned.unestablished()
    );
    assert!(owned.surviving().is_empty());
    assert_eq!(
        owned.coverage(),
        kr_protocol::session::OwnershipCoverage::Complete
    );
}

/// A copy of the record made before the retirement reads the job it was given after the job is
/// let go, and notes nothing for it: the registry is not asked.
#[tokio::test]
async fn kr_req_07_64_an_observation_copied_before_the_release_reads_its_own_job() {
    let (stand_in, session) = (stand_in(), session());
    let server = start_server(&stand_in, &session).await;
    let wired = Wired::of(&session, &server, true);
    let mut copy = wired.owned().begin_observation();
    let retirement = server.retire(&*wired, tokio::time::Instant::now()).await;
    assert_eq!(retirement.emptiness, Emptiness::Empty);
    assert!(agent_job(server.identity()).is_none());

    copy.read();
    wired.owned().finish_observation(copy);
    assert!(
        wired.owned().unestablished().is_empty(),
        "{:?}",
        wired.owned().unestablished()
    );
}

/// A copy made after the retirement has no entry for the root: it reads nothing and notes nothing.
#[tokio::test]
async fn kr_req_07_64_an_observation_after_the_release_notes_nothing() {
    let (stand_in, session) = (stand_in(), session());
    let server = start_server(&stand_in, &session).await;
    let wired = Wired::of(&session, &server, true);
    let retirement = server.retire(&*wired, tokio::time::Instant::now()).await;
    assert_eq!(retirement.emptiness, Emptiness::Empty);

    let mut copy = wired.owned().begin_observation();
    copy.read();
    wired.owned().finish_observation(copy);
    assert!(
        wired.owned().unestablished().is_empty(),
        "{:?}",
        wired.owned().unestablished()
    );
}

/// A job that will not list what it holds is an enumeration that failed: the retirement is
/// `Unknown`, the registry's hold survives the server's destruction, and a copy made earlier keeps
/// its own job.
#[tokio::test]
async fn kr_req_07_60_a_failed_enumeration_is_unknown_and_keeps_the_hold() {
    let (stand_in, session) = (stand_in(), session());
    let server = start_server(&stand_in, &session).await;
    let wired = Wired::of(&session, &server, true);
    let job = Arc::clone(server.job());
    let identity = server.identity().clone();
    let mut copy = wired.owned().begin_observation();
    job.refuse_to_list(true);

    let retirement = server.retire(&*wired, tokio::time::Instant::now()).await;
    assert_eq!(retirement.emptiness, Emptiness::Unknown);
    assert_eq!(
        *wired.retired.lock().expect("the list"),
        vec![(identity.clone(), Emptiness::Unknown)]
    );
    assert!(
        agent_job(&identity).is_some(),
        "an unknown retirement keeps the job"
    );
    // The destruction of a server whose retirement ran neither ends the job nor lets it go, and
    // does not so much as ask for the job to be ended.
    let asked = job.terminations();
    drop(server);
    assert_eq!(
        job.terminations(),
        asked,
        "the destruction of a retired server asked for its job to be ended"
    );
    assert!(
        agent_job(&identity).is_some(),
        "the hold survives the destruction"
    );

    // The copy made earlier reads the job it holds, which lists again: nothing is noted for it
    // beyond the retirement's own note.
    job.refuse_to_list(false);
    copy.read();
    wired.owned().finish_observation(copy);
    let notes = wired.owned().unestablished();
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(notes[0].contains("could not be read"), "{notes:?}");
    kr_worker::windows::job::release_agent(&identity);
}

/// A job that refuses to end, with a program in it, leaves the retirement `Nonempty`, the program
/// among the survivors, and the registry's hold in place after the server is dropped.
#[tokio::test]
async fn kr_req_07_60_a_survivor_that_is_not_ended_is_nonempty_and_keeps_the_hold() {
    let (stand_in, session) = (stand_in(), session());
    let server = start_server(&stand_in, &session).await;
    let wired = Wired::of(&session, &server, true);
    let below = waiting_in(server.job(), Some(&session));
    let job = Arc::clone(server.job());
    let identity = server.identity().clone();
    job.refuse_to_end(true);

    let retirement = server.retire(&*wired, tokio::time::Instant::now()).await;
    assert_eq!(retirement.emptiness, Emptiness::Nonempty);
    assert!(
        retirement.survivors.contains(&below),
        "{:?}",
        retirement.survivors
    );
    assert_ne!(retirement.ended, Ended::Already);
    assert!(
        agent_job(&identity).is_some(),
        "a nonempty retirement keeps the job"
    );
    // The retirement asked for the job to be ended and was refused; the destruction asks no more.
    let asked = job.terminations();
    assert!(asked >= 1, "the retirement tried to end the job");
    drop(server);
    assert_eq!(
        job.terminations(),
        asked,
        "the destruction of a retired server asked for its job to be ended"
    );
    assert!(
        agent_job(&identity).is_some(),
        "the hold survives the destruction"
    );
    assert!(
        running(&below),
        "nothing ended the program the retirement could not"
    );

    // The case ends what it made.
    job.refuse_to_end(false);
    let _ = job.terminate(1);
    eventually("the program ended", || !running(&below));
    kr_worker::windows::job::release_agent(&identity);
}

/// The program below a server ends with its retirement, and a child of the session's root shell
/// (in the session's job and not in the server's) keeps running.
#[tokio::test]
async fn kr_req_07_64_the_grandchild_ends_and_the_shell_child_lives() {
    let (stand_in, session) = (stand_in(), session());
    let server = start_server(&stand_in, &session).await;
    let wired = Wired::of(&session, &server, true);
    let below = waiting_in(server.job(), Some(&session));
    let shell_job = AgentJob::create().expect("a job of the case's own");
    let shell_child = waiting_in(&shell_job, Some(&session));
    end_root(&server);

    let retirement = server.retire(&*wired, tokio::time::Instant::now()).await;
    assert_eq!(retirement.emptiness, Emptiness::Empty);
    eventually("the program below the server ended", || !running(&below));
    assert!(
        running(&shell_child),
        "the shell's child is not the server's"
    );
    assert!(!retirement.forced.contains(&shell_child));
    let _ = shell_job.terminate(1);
    eventually("the shell's child ended", || !running(&shell_child));
}

/// A server whose process ends at once, with nothing below it, retires `Already` and empty.
#[tokio::test]
async fn kr_req_07_64_a_server_that_exits_at_once_with_nothing_below_it() {
    let (stand_in, session) = (stand_in(), session());
    let server = start_server(&stand_in, &session).await;
    let wired = Wired::of(&session, &server, true);
    end_root(&server);

    let retirement = server.retire(&*wired, tokio::time::Instant::now()).await;
    assert_eq!(retirement.ended, Ended::Already);
    assert_eq!(retirement.emptiness, Emptiness::Empty);
    assert!(retirement.forced.is_empty() && retirement.survivors.is_empty());
    assert!(agent_job(server.identity()).is_none());
}

/// A server inside the session's job writes no "outside its ownership boundary" note; one
/// recorded as outside it does.
#[tokio::test]
async fn kr_req_07_64_a_server_inside_the_session_job_writes_no_boundary_note() {
    let (stand_in, session) = (stand_in(), session());
    let server = start_server(&stand_in, &session).await;
    let pid = u32::try_from(server.identity().pid.get()).expect("a process number");
    assert!(
        matches!(session.job.member(pid), MemberReading::Held(_)),
        "the server runs in the session's job"
    );
    let inside = Wired::of(&session, &server, true);
    assert!(
        inside.owned().unestablished().is_empty(),
        "{:?}",
        inside.owned().unestablished()
    );
    let outside = Wired::of(&session, &server, false);
    let notes = outside.owned().unestablished();
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(
        notes[0].contains("outside its ownership boundary"),
        "{notes:?}"
    );

    let retirement = server.retire(&*inside, tokio::time::Instant::now()).await;
    assert_eq!(retirement.emptiness, Emptiness::Empty);
}
