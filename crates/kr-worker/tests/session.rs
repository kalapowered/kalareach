//! A session with a real shell in a real pseudo-terminal.
//!
//! These exercise the parts a unit test cannot reach: a shell that actually runs, output that
//! actually arrives through the fan-out, and a closure that actually terminates a process group.

use std::time::Duration;

use kr_protocol::attachment::{AttachMode, AttachmentCapability, SessionAttachParams};
use kr_protocol::identity::{DesktopBinding, WorkerProfile};
use kr_protocol::ids::{AttachmentId, ConnectionId, EnvironmentId, SessionEpoch, SessionId};
use kr_protocol::scalars::{CanonicalSet, Nullable, Uuid};
use kr_protocol::session::{
    ClosureReason, ClosureRecord, Dimensions, DisplayNumber, OwnershipCoverage, SessionState,
    ShellMode,
};
use kr_worker::output::OutputDelivery;
use kr_worker::runtime::SessionRuntime;
use kr_worker::session::{Session, SessionConfig};

mod common;
#[path = "common/shutdown.rs"]
mod shutdown;

use common::{carries, produced};

fn close_on_exit(
    host: &kr_ipc::testing::TempHost,
    runtime: &std::sync::Arc<SessionRuntime>,
) -> Option<shutdown::Shutdown> {
    // Windows owns the shell through its job.
    cfg!(unix).then(|| shutdown::Shutdown::new(host, runtime, None))
}

/// How long a wait for something to appear is given.
///
/// A liveness wait is not a measurement: it is there to fail when something never happens. Thirty
/// seconds, and the shorter windows beside it, were inside the range the slowest reference hosts
/// reach when several suites share them, which turned these waits into coin tosses; two minutes is
/// outside it. The poll intervals are unchanged, so a wait that succeeds costs what it always did.
/// What is deliberately *not* raised is a window that asserts something never arrives, or one that
/// samples what arrives inside it: those are not waiting for anything.
const LIVENESS_DEADLINE: Duration = Duration::from_secs(120);

fn configuration(host: &kr_ipc::testing::TempHost, script: &str) -> SessionConfig {
    let session_id = SessionId::new(kr_ipc::new_uuid());
    SessionConfig {
        session_id,
        session_epoch: SessionEpoch::V1,
        environment_id: host.environment_id(),
        display_number: DisplayNumber::new(1),
        shell: kr_worker::testing::posix_script(script),
        shell_mode: ShellMode::NativeCompat,
        worker_profile: WorkerProfile::HeadlessUser,
        desktop: DesktopBinding::none(),
        dimensions: Dimensions::new(80, 24),
        journal_path: Some(host.environment().journal_database(session_id)),
        spool_directory: Some(host.environment().session_spool(session_id)),
        worker_endpoint: None,
        send_queue_bytes: 8 * 1024 * 1024,
        resident_bytes: 1024 * 1024,
        time: kr_worker::action::time::TimeSources::system(),
        launch_profile: kr_protocol::session::LaunchProfile::default(),
    }
}

fn terminal_attachment(session_id: SessionId) -> SessionAttachParams {
    let mut requested = CanonicalSet::new();
    requested.insert(AttachmentCapability::ObserveTerminal);
    requested.insert(AttachmentCapability::Input);
    requested.insert(AttachmentCapability::Geometry);
    SessionAttachParams {
        session_id,
        mode: AttachMode::Terminal,
        claim_geometry: true,
        dimensions: Nullable::some(Dimensions::new(80, 24)),
        terminal_profile_id: Nullable::some("xterm-256color".to_owned()),
        requested,
    }
}

/// Waits for a session's closure record, and fails with how long it waited when none arrives.
///
/// `what` says which closure the caller is waiting for.
async fn closure_record(runtime: &SessionRuntime, what: &str) -> ClosureRecord {
    let started = tokio::time::Instant::now();
    match tokio::time::timeout(LIVENESS_DEADLINE, runtime.wait_closed()).await {
        Ok(record) => record,
        Err(_) => panic!(
            "waited {:?} for the closure record: {what}",
            started.elapsed()
        ),
    }
}

/// Waits for `check` to give something, polling, for at most [`LIVENESS_DEADLINE`].
async fn until<T>(what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let started = tokio::time::Instant::now();
    loop {
        if let Some(found) = check() {
            return found;
        }
        assert!(
            started.elapsed() < LIVENESS_DEADLINE,
            "waited {LIVENESS_DEADLINE:?} for {what}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Collects a session's output until `marker` arrives.
///
/// A marker that never arrives is a failure here rather than partial output a caller has to make
/// sense of, and the failure says how long it waited and what for.
async fn collect(stream: &mut kr_worker::output::OutputStream, marker: &[u8]) -> Vec<u8> {
    let mut seen = Vec::new();
    let started = tokio::time::Instant::now();
    let deadline = started + LIVENESS_DEADLINE;
    while tokio::time::Instant::now() < deadline {
        // A quiet moment is not an answer. What ends this is the marker, a stream that has closed,
        // or the deadline; a gap between deliveries is a busy machine rather than a host that has
        // stopped, and the interval this waits in is the one it always used.
        match tokio::time::timeout(Duration::from_secs(5), stream.recv()).await {
            Ok(Some(OutputDelivery::Bytes { bytes, .. })) => {
                seen.extend_from_slice(&bytes);
                if seen.windows(marker.len()).any(|window| window == marker) {
                    break;
                }
            }
            Ok(Some(_)) | Err(_) => {}
            Ok(None) => break,
        }
    }
    assert!(
        seen.windows(marker.len()).any(|window| window == marker),
        "waited {:?} for {:?} in the session's output: {:?}",
        started.elapsed(),
        String::from_utf8_lossy(marker),
        String::from_utf8_lossy(&seen)
    );
    seen
}

/// KR-REQ-07.51: the session moves through creating, live, closing and closed, a live session may
/// have no attachment at all, and what the application is doing is a field of its own beside the
/// lifecycle state rather than a state of it.
#[tokio::test(flavor = "multi_thread")]
async fn a_session_runs_a_shell_and_its_output_reaches_an_attachment() {
    let host = kr_ipc::testing::TempHost::create();
    let config = configuration(&host, "printf 'kr-session-marker\\n'; exec cat");
    let session_id = config.session_id;
    let mut session = Session::open(config).expect("opens");
    assert_eq!(session.state(), SessionState::Creating);
    assert_eq!(session.summary().state, SessionState::Creating);
    assert!(
        !session.summary().application_state.is_present(),
        "nothing is running in a session that has not launched its shell"
    );
    session.launch().expect("launches");
    assert_eq!(session.state(), SessionState::Live);
    assert!(session.root_identity().is_some());
    let live = session.summary();
    assert_eq!(live.state, SessionState::Live);
    assert_eq!(
        live.application_state.as_ref(),
        Some(&kr_protocol::session::ApplicationState::ShellReady),
        "the application state is reported beside the lifecycle state"
    );

    let attachment_id = AttachmentId::new(kr_ipc::new_uuid());
    let mut requested = CanonicalSet::new();
    requested.insert(AttachmentCapability::ObserveTerminal);
    requested.insert(AttachmentCapability::Input);
    requested.insert(AttachmentCapability::Geometry);
    let result = session
        .attach(&terminal_attachment(session_id), requested, attachment_id)
        .expect("attaches");
    assert_eq!(
        result.geometry.owner.as_ref(),
        Some(&attachment_id),
        "the first eligible claim owns the size"
    );
    let mut stream = session.subscribe(attachment_id).expect("subscribes");

    let runtime = SessionRuntime::start(
        session,
        std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
    )
    .expect("starts");
    let seen = collect(&mut stream, b"kr-session-marker").await;
    assert!(
        seen.windows(17)
            .any(|window| window == b"kr-session-marker"),
        "the shell's output reached the attachment: {seen:?}"
    );

    // Input goes to the shell in order and comes back through the same stream.
    {
        let mut session = runtime.session();
        session
            .acquire_input(attachment_id, ConnectionId::new(kr_ipc::new_uuid()), None)
            .expect("takes the lease");
        let epoch = session.lease().epoch.get();
        session
            .write_input(
                attachment_id,
                epoch,
                0,
                b"kr-input-marker\n",
                None,
                std::time::Instant::now(),
            )
            .expect("writes");
    }
    runtime.flush_input();
    let echoed = collect(&mut stream, b"kr-input-marker").await;
    assert!(
        echoed
            .windows(15)
            .any(|window| window == b"kr-input-marker"),
        "input reached the shell and its output came back: {echoed:?}"
    );

    // Detaching removes the attachment and the session stays live with none.
    {
        let mut session = runtime.session();
        let detached = session.detach(attachment_id, None).expect("detaches");
        assert_eq!(detached.remaining.get(), 0);
        assert_eq!(session.state(), SessionState::Live);
        let summary = session.summary();
        assert_eq!(summary.state, SessionState::Live);
        assert_eq!(summary.attachment_count.get(), 0);
    }

    let runtime = std::sync::Arc::new(runtime);
    let (acceptance, gate) = runtime.close(ClosureReason::CloseRequested);
    assert_eq!(acceptance.state, SessionState::Closing);
    assert_eq!(runtime.session().summary().state, SessionState::Closing);
    assert!(acceptance.initiated);
    assert!(
        acceptance.closure.is_none(),
        "the acceptance comes before the record"
    );
    gate.release();
    let record = closure_record(&runtime, "the closure finishes").await;
    assert_eq!(record.session_id, session_id);
    assert_eq!(record.reason, ClosureReason::CloseRequested);
    // A job object holds every process the shell started, and a process here does not replace
    // itself by `exec` as a Unix process does, so the closure can name more than one.
    if cfg!(windows) {
        assert!(
            record
                .terminated
                .iter()
                .any(|process| process.name.0.as_deref() == Some("the session's root shell")),
            "the closure names the root shell it stopped: {:?}",
            record.terminated
        );
    } else {
        assert_eq!(record.terminated.len(), 1);
    }
    assert_eq!(runtime.state(), SessionState::Closed);
    assert_eq!(runtime.session().summary().state, SessionState::Closed);
    let _ = record.ownership_coverage;
}

/// KR-REQ-07.52: a session that ends straight after writing still delivers the last of what it
/// wrote before its closure. The engine holds the last character of a run back in case a combining
/// mark follows it, and a session whose shell ends at that moment has nothing more to follow it.
#[tokio::test(flavor = "multi_thread")]
async fn the_last_character_a_session_wrote_reaches_its_attachment_before_the_closure() {
    let host = kr_ipc::testing::TempHost::create();
    let config = configuration(&host, "exec cat");
    let session_id = config.session_id;
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");
    let attachment_id = AttachmentId::new(kr_ipc::new_uuid());
    let mut requested = CanonicalSet::new();
    requested.insert(AttachmentCapability::ObserveTerminal);
    requested.insert(AttachmentCapability::Input);
    session
        .attach(&terminal_attachment(session_id), requested, attachment_id)
        .expect("attaches");
    let mut stream = session.subscribe(attachment_id).expect("subscribes");

    // Output that stops part way through a run of text, as a program that prints without a newline
    // and exits leaves it, and the shell's own end straight after it.
    session
        .ingest_output(b"kr-last-words")
        .expect("the session accepts output");
    session.note_shell_exit(kr_worker::pty::ShellExit {
        code: 0,
        signal: None,
    });
    let mut seen = Vec::new();
    loop {
        match tokio::time::timeout(LIVENESS_DEADLINE, stream.recv()).await {
            Ok(Some(OutputDelivery::Bytes { bytes, .. })) => seen.extend_from_slice(&bytes),
            Ok(Some(OutputDelivery::Closed(notice))) => {
                assert_eq!(notice.record().reason, ClosureReason::RootExit);
                break;
            }
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => panic!(
                "the stream ended without the closure: {:?}",
                String::from_utf8_lossy(&seen)
            ),
        }
    }
    assert!(
        seen.ends_with(b"kr-last-words"),
        "all of the output came before the closure, its last character included: {:?}",
        String::from_utf8_lossy(&seen)
    );
    let _ = session.force_close();
}

/// KR-REQ-06.12: the session root shell is not a superuser shell: the process a session launches
/// as its root shell runs with the real and effective user of the host that started it.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn the_root_shell_runs_as_the_hosts_own_user() {
    let host = kr_ipc::testing::TempHost::create();
    let config = configuration(
        &host,
        "printf 'kr-uid:%s:%s:kr-end\\n' \"$(id -u)\" \"$(id -ru)\"; exec cat",
    );
    let session_id = config.session_id;
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");
    let attachment_id = AttachmentId::new(kr_ipc::new_uuid());
    let mut requested = CanonicalSet::new();
    requested.insert(AttachmentCapability::ObserveTerminal);
    requested.insert(AttachmentCapability::Input);
    requested.insert(AttachmentCapability::Geometry);
    session
        .attach(&terminal_attachment(session_id), requested, attachment_id)
        .expect("attaches");
    let mut stream = session.subscribe(attachment_id).expect("subscribes");
    let runtime = SessionRuntime::start(
        session,
        std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
    )
    .expect("starts");

    let seen = collect(&mut stream, b":kr-end").await;
    let text = String::from_utf8_lossy(&seen);
    let reported = text
        .split("kr-uid:")
        .nth(1)
        .and_then(|rest| rest.split(":kr-end").next())
        .unwrap_or_else(|| panic!("the shell reported its user: {text:?}"));
    let own = kr_ipc::paths::current_uid().to_string();
    assert_eq!(
        reported,
        format!("{own}:{own}"),
        "the root shell's effective and real user are the host's own"
    );

    let runtime = std::sync::Arc::new(runtime);
    let (_, gate) = runtime.close(ClosureReason::CloseRequested);
    gate.release();
    closure_record(&runtime, "the closure finishes").await;
}

/// KR-REQ-07.01: the pseudo-terminal exists, at the session's size, before the root shell starts,
/// so the first thing the shell sees of its terminal is that size.
#[tokio::test(flavor = "multi_thread")]
async fn the_terminal_exists_at_its_size_before_the_root_shell_starts() {
    let host = kr_ipc::testing::TempHost::create();
    let mut config = configuration(&host, "stty size; exec cat");
    config.dimensions = Dimensions::new(100, 30);
    let mut session = Session::open(config).expect("opens");
    assert_eq!(session.state(), SessionState::Creating);
    assert!(
        session.root_identity().is_none(),
        "no shell has been started"
    );
    assert_eq!(
        session.geometry().dimensions,
        Dimensions::new(100, 30),
        "the terminal already has the session's size"
    );
    session.launch().expect("launches");
    let runtime = std::sync::Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts"),
    );
    // Nothing resized the terminal after the shell started, so this is the size it started at.
    produced(&runtime, b"30 100\r\n").await;
    let (_, gate) = runtime.close(ClosureReason::CloseRequested);
    gate.release();
    closure_record(&runtime, "the closure finishes").await;
}

/// KR-REQ-02.01: one worker's session holds the pseudo-terminal and the root shell in it, the
/// canonical screen, the input lease, the size and its own receipt journal. No control daemon
/// takes part here: none of these is lent to it or kept by it.
#[tokio::test(flavor = "multi_thread")]
async fn one_session_holds_its_terminal_screen_lease_size_and_journal() {
    let host = kr_ipc::testing::TempHost::create();
    let config = configuration(&host, "printf 'kr-owned-marker\\n'; exec cat");
    let session_id = config.session_id;
    let journal = config.journal_path.clone().expect("a journal of its own");
    let mut session = Session::open(config).expect("opens");
    // The receipt journal is this session's own database, opened by it.
    assert!(
        session.journal().is_some(),
        "the session keeps its receipts"
    );
    assert!(
        journal.is_file(),
        "in its own database: {}",
        journal.display()
    );

    session.launch().expect("launches");
    let root = session.root_identity().expect("the root shell it started");
    let attachment_id = AttachmentId::new(kr_ipc::new_uuid());
    let mut requested = CanonicalSet::new();
    requested.insert(AttachmentCapability::ObserveTerminal);
    requested.insert(AttachmentCapability::Input);
    requested.insert(AttachmentCapability::Geometry);
    session
        .attach(&terminal_attachment(session_id), requested, attachment_id)
        .expect("attaches");
    session
        .acquire_input(attachment_id, ConnectionId::new(kr_ipc::new_uuid()), None)
        .expect("takes the lease");
    let runtime = std::sync::Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts"),
    );
    produced(&runtime, b"kr-owned-marker\r\n").await;

    {
        let mut session = runtime.session();
        // The size and the lease are the session's to say, and one snapshot of it says both. The
        // agent resources a snapshot carries come from the host's broker, which holds none here.
        let snapshot = session.snapshot(kr_protocol::projection::AgentResourceSnapshot {
            snapshot_id: kr_protocol::scalars::U64::new(0),
            stream_generation: kr_protocol::scalars::U64::new(0),
            cursor: kr_protocol::scalars::U64::new(0),
            resources: Vec::new(),
            continue_after: Nullable::null(),
        });
        assert_eq!(snapshot.session.session_id, session_id);
        assert_eq!(snapshot.session.root_process.as_ref(), Some(&root));
        assert_eq!(snapshot.geometry.owner.as_ref(), Some(&attachment_id));
        assert_eq!(snapshot.lease.holder.as_ref(), Some(&attachment_id));
        // The screen is drawn from the canonical grid this session keeps, not from anything a
        // client or a daemon holds.
        let (_, screen) = session
            .restoration(attachment_id)
            .expect("draws the screen");
        assert!(
            carries(&screen, b"kr-owned-marker"),
            "the screen carries what the shell printed: {}",
            String::from_utf8_lossy(&screen).escape_debug()
        );
    }
    assert!(
        carries(&retained(&runtime), b"kr-owned-marker"),
        "and the output it retains does too"
    );

    let (_, gate) = runtime.close(ClosureReason::CloseRequested);
    gate.release();
    let record = closure_record(&runtime, "the closure finishes").await;
    assert!(
        record
            .terminated
            .iter()
            .any(|process| process.identity == root),
        "closing the session ends the shell it started: {record:?}"
    );
}

/// KR-REQ-07.56: `nohup` and `disown` do not take a process out of what the session owns: closing
/// the session still ends both, and the record says the boundary could not account for a process
/// that left it, so the platform's limit stays visible.
/// KR-REQ-07.61: on macOS the session's processes are the ones in its terminal's session and
/// process group, tracked by identifier and start value.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn nohup_and_disown_do_not_take_a_process_out_of_the_session() {
    let host = kr_ipc::testing::TempHost::create();
    // Two long sleeps started the ways a person keeps a job past a hang-up: one under `nohup`, one
    // backgrounded and disowned by a shell that has the builtin, which then exits and leaves it
    // behind. Both identifiers are printed, and then the root shell waits.
    let config = configuration(
        &host,
        "nohup sleep 300 >/dev/null 2>&1 & held=$!; \
         disowned=$(bash -c 'sleep 300 >/dev/null 2>&1 & disown; echo $!'); \
         printf 'kr-pids:%s:%s:kr-end\\n' \"$held\" \"$disowned\"; exec cat",
    );
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");
    let runtime = std::sync::Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts"),
    );
    produced(&runtime, b":kr-end\r\n").await;
    let seen = String::from_utf8_lossy(&retained(&runtime)).into_owned();
    let pids: Vec<u64> = seen
        .split("kr-pids:")
        .nth(1)
        .expect("the identifiers were printed")
        .split(':')
        .take(2)
        .map(|pid| pid.trim().parse().expect("a process identifier"))
        .collect();
    assert_eq!(pids.len(), 2, "{seen:?}");
    let running = |pid: u64| {
        std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .status()
            .is_ok_and(|status| status.success())
    };
    assert!(
        pids.iter().all(|pid| running(*pid)),
        "both jobs are running before the close: {pids:?}"
    );

    let (_, gate) = runtime.close(ClosureReason::CloseRequested);
    gate.release();
    let record = closure_record(&runtime, "the closure finishes").await;
    for pid in &pids {
        let ended = record
            .terminated
            .iter()
            .find(|process| process.identity.pid.get() == *pid)
            .unwrap_or_else(|| panic!("process {pid} is one the session ended: {record:?}"));
        // Asked of the identity the record names, which is the identifier and the start value
        // together. A process that has ended and is waiting for its parent to collect it has
        // ended, and an identifier the kernel has since given to somebody else is not this one.
        assert_eq!(
            kr_ipc::identity::process_state(&ended.identity),
            kr_ipc::identity::ProcessState::Ended,
            "and process {pid} is gone"
        );
    }
    // A terminal's process group is the boundary here, and a process that leaves it with `setsid`
    // would not be found. The record says so rather than claiming every process was accounted for.
    assert_eq!(record.ownership_coverage, OwnershipCoverage::Incomplete);
}

/// Ends the process it holds when it is dropped, so that a failed case leaves nothing running.
#[cfg(unix)]
struct Job(kr_protocol::identity::ProcessStartIdentity);

#[cfg(unix)]
impl Drop for Job {
    fn drop(&mut self) {
        if kr_ipc::identity::process_state(&self.0) == kr_ipc::identity::ProcessState::Running
            && let Some(pid) = i32::try_from(self.0.pid.get())
                .ok()
                .and_then(rustix::process::Pid::from_raw)
        {
            let _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
        }
    }
}

/// A forced close ends what the session owns whether or not the root shell's status can be read.
/// Here the shell is ended and collected by somebody else, so asking after it fails, and a job of
/// the session that ignores a hang-up is still running when the close is forced: it is ended, and
/// the close still says that the shell could not be asked after.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_forced_close_ends_what_the_session_owns_when_the_root_shells_status_cannot_be_read() {
    let host = kr_ipc::testing::TempHost::create();
    // A quote in the name is part of what the script has to carry through.
    let named = host.root().join("the job's identifier");
    let config = configuration(
        &host,
        &format!(
            "nohup sleep 300 >/dev/null 2>&1 & echo $! > {}; exec cat",
            kr_worker::testing::shell_quoted(&named)
        ),
    );
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");
    let started = std::time::Instant::now();
    let job = loop {
        if let Some(pid) = std::fs::read_to_string(&named)
            .ok()
            .and_then(|text| text.trim().parse::<u32>().ok())
        {
            break pid;
        }
        assert!(
            started.elapsed() < LIVENESS_DEADLINE,
            "the root shell names the job it started"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let job = Job(kr_ipc::identity::process_start_identity(job).expect("the job is running"));
    session.observe_owned();
    assert!(
        session
            .owned()
            .expect("a launched session owns its processes")
            .surviving()
            .contains(&job.0),
        "the session owns the job"
    );

    let root = session.root_identity().expect("a root shell").pid.get();
    let root = i32::try_from(root)
        .ok()
        .and_then(rustix::process::Pid::from_raw)
        .expect("a process identifier");
    rustix::process::kill_process(root, rustix::process::Signal::KILL).expect("the shell is ended");
    rustix::process::waitpid(Some(root), rustix::process::WaitOptions::empty())
        .expect("the shell is collected");

    assert!(
        session.force_close().is_err(),
        "the shell's status was collected elsewhere, so it cannot be read"
    );
    let started = std::time::Instant::now();
    while kr_ipc::identity::process_state(&job.0) == kr_ipc::identity::ProcessState::Running {
        assert!(
            started.elapsed() < LIVENESS_DEADLINE,
            "the forced close ended the job the session owns"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_root_shell_that_exits_closes_the_session_and_nothing_restarts_it() {
    let host = kr_ipc::testing::TempHost::create();
    let config = configuration(&host, "printf 'bye\\n'; exit 7");
    let runtime = std::sync::Arc::new(
        kr_worker::runtime::start(
            config,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts a session"),
    );
    let record = closure_record(&runtime, "the session closes on its own").await;
    assert!(
        matches!(
            record.reason,
            ClosureReason::RootExit | ClosureReason::RootSignal
        ),
        "the record names the root shell's own exit: {:?}",
        record.reason
    );
    assert_eq!(runtime.state(), SessionState::Closed);
    // Nothing starts a second shell.
    assert!(runtime.session().root_identity().is_some());
}

/// A shell that ends before it writes what a test waits for fails that wait once its session has
/// closed, with what the shell wrote, and the test is not left to wait out the liveness bound. A
/// shell that cannot start, as one the platform refuses to run does, ends this way.
#[tokio::test(flavor = "multi_thread")]
async fn a_shell_that_ends_before_its_marker_fails_the_wait_with_what_it_wrote() {
    let host = kr_ipc::testing::TempHost::create();
    let config = configuration(&host, "printf 'kr-early\\n'; exit 3");
    let runtime = std::sync::Arc::new(
        kr_worker::runtime::start(
            config,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts a session"),
    );
    let waiting = {
        let runtime = std::sync::Arc::clone(&runtime);
        tokio::spawn(async move { produced(&runtime, b"kr-never.").await })
    };
    // A fraction of the liveness bound: a wait that fails because the shell ended does so as soon
    // as the closure has, which is nowhere near it.
    let waited = tokio::time::timeout(LIVENESS_DEADLINE / 4, waiting)
        .await
        .expect("the wait ended when the shell's session closed, not at the liveness bound");
    let failure = waited.expect_err("the wait fails: the marker is never written");
    let panic = failure.into_panic();
    let said = panic
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| panic.downcast_ref::<&str>().map(|said| (*said).to_owned()))
        .expect("the wait failed with a message");
    assert!(
        said.contains("closed"),
        "it says the session closed: {said}"
    );
    assert!(
        said.contains("kr-early"),
        "and what the shell wrote: {said}"
    );
}

/// KR-REQ-07.55: a duplicate close returns the existing state: one asked while the closure runs
/// joins it rather than starting another, and one asked after it has finished is answered with the
/// final record.
#[tokio::test(flavor = "multi_thread")]
async fn a_closed_session_refuses_input_and_a_second_close_joins_the_first() {
    let host = kr_ipc::testing::TempHost::create();
    let config = configuration(&host, "exec cat");
    let session_id = config.session_id;
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");
    let attachment_id = AttachmentId::new(kr_ipc::new_uuid());
    let mut requested = CanonicalSet::new();
    requested.insert(AttachmentCapability::Input);
    requested.insert(AttachmentCapability::ObserveTerminal);
    session
        .attach(&terminal_attachment(session_id), requested, attachment_id)
        .expect("attaches");
    session
        .acquire_input(attachment_id, ConnectionId::new(kr_ipc::new_uuid()), None)
        .expect("takes the lease");
    let epoch = session.lease().epoch.get();

    let runtime = std::sync::Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts"),
    );
    let (first, gate) = runtime.close(ClosureReason::CloseRequested);
    assert!(first.initiated);
    // Input is rejected from the moment the state changed, before anything was signalled.
    let refused = runtime.session().write_input(
        attachment_id,
        epoch,
        0,
        b"x",
        None,
        std::time::Instant::now(),
    );
    assert!(refused.is_err(), "a closing session rejects input");
    // A second request joins the closure already under way rather than starting another.
    let (second, second_gate) = runtime.close(ClosureReason::CloseRequested);
    assert!(!second.initiated);
    assert_eq!(second.state, SessionState::Closing);
    second_gate.release();
    gate.release();
    let record = closure_record(&runtime, "the closure finishes").await;
    assert_eq!(record.session_id, session_id);
    assert!(matches!(
        record.ownership_coverage,
        OwnershipCoverage::Complete | OwnershipCoverage::Incomplete
    ));
    // A close that arrives after the closure is answered with the state and the record that
    // closure left, and begins nothing.
    let (third, third_gate) = runtime.close(ClosureReason::CloseRequested);
    third_gate.release();
    assert!(!third.initiated);
    assert_eq!(third.state, SessionState::Closed);
    assert_eq!(third.closure.as_ref(), Some(&record));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slow_attachment_is_resynchronised_and_the_others_keep_receiving() {
    let host = kr_ipc::testing::TempHost::create();
    let config = configuration(
        &host,
        "i=0; while [ $i -lt 400 ]; do printf 'kr-bulk-%s-0123456789012345678901234567890123456789\\n' $i; i=$((i+1)); done; printf 'kr-bulk-end\\n'; exec cat",
    );
    let session_id = config.session_id;
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");

    let quick_id = AttachmentId::new(kr_ipc::new_uuid());
    let slow_id = AttachmentId::new(kr_ipc::new_uuid());
    for id in [quick_id, slow_id] {
        let mut requested = CanonicalSet::new();
        requested.insert(AttachmentCapability::ObserveTerminal);
        session
            .attach(&terminal_attachment(session_id), requested, id)
            .expect("attaches");
    }
    let mut quick = session.subscribe(quick_id).expect("subscribes");
    // A bound small enough that an attachment which stops reading reaches it. The other keeps the
    // session's own bound, so one client's queue cannot affect another's.
    let mut slow = session.subscribe_within(slow_id, 1024).expect("subscribes");

    let runtime = SessionRuntime::start(
        session,
        std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
    )
    .expect("starts");
    let runtime = std::sync::Arc::new(runtime);
    let _closing = close_on_exit(&host, &runtime);
    // The quick subscriber drains; the slow one is left alone until afterwards.
    let seen = collect(&mut quick, b"kr-bulk-end").await;
    assert!(
        seen.windows(11).any(|window| window == b"kr-bulk-end"),
        "the reading attachment received everything, unaffected by the one that did not"
    );

    let mut resynchronised = false;
    let started = tokio::time::Instant::now();
    let deadline = started + LIVENESS_DEADLINE;
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_secs(5), slow.recv()).await {
            Ok(Some(OutputDelivery::Resync(_))) => {
                resynchronised = true;
                break;
            }
            // A quiet moment is a busy machine, not an answer.
            Ok(Some(_)) | Err(_) => {}
            Ok(None) => break,
        }
    }
    assert!(
        resynchronised,
        "waited {:?} for the attachment that stopped reading to be told to resynchronise",
        started.elapsed()
    );
    drop((quick, slow));
    let _ = runtime.state();
    let _ = EnvironmentId::new(Uuid::NIL);
}

/// Opens a live session with one attachment holding the lease inside an open bracketed paste.
///
/// This is the state every closure and detach path has to be able to end cleanly: the application
/// has been given a paste start, so something has to give it the end, and bytes the previous lease
/// handed to the writer must not reach the application after that lease is gone.
async fn mid_paste(
    host: &kr_ipc::testing::TempHost,
    mut config: SessionConfig,
) -> (std::sync::Arc<SessionRuntime>, AttachmentId, u64) {
    let _ = host;
    config.shell.arguments = vec!["-c".to_owned(), "exec cat".to_owned()];
    let session_id = config.session_id;
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");
    let attachment_id = AttachmentId::new(kr_ipc::new_uuid());
    let mut requested = CanonicalSet::new();
    requested.insert(AttachmentCapability::ObserveTerminal);
    requested.insert(AttachmentCapability::Input);
    requested.insert(AttachmentCapability::Geometry);
    session
        .attach(&terminal_attachment(session_id), requested, attachment_id)
        .expect("attaches");
    session
        .acquire_input(attachment_id, ConnectionId::new(kr_ipc::new_uuid()), None)
        .expect("takes the lease");
    let epoch = session.lease().epoch.get();
    // The application has turned bracketed paste on, and a paste has started.
    session.set_bracketed_paste(true);
    session
        .write_input(
            attachment_id,
            epoch,
            0,
            b"\x1b[200~pasted",
            None,
            std::time::Instant::now(),
        )
        .expect("writes the start of a paste");
    assert!(session.paste_open(), "the application is inside a paste");
    let runtime = std::sync::Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts"),
    );
    runtime.flush_input();
    (runtime, attachment_id, epoch)
}

#[tokio::test(flavor = "multi_thread")]
async fn detaching_mid_paste_publishes_the_fence_and_closes_the_paste() {
    let host = kr_ipc::testing::TempHost::create();
    let config = configuration(&host, "exec cat");
    let (runtime, attachment_id, epoch) = mid_paste(&host, config).await;
    let _closing = close_on_exit(&host, &runtime);

    {
        let mut session = runtime.session();
        session.detach(attachment_id, None).expect("detaches");
        runtime.flush_input();
    }
    let session = runtime.session();
    assert!(!session.paste_open(), "the detach closed the open paste");
    assert!(
        session.input_fence() > epoch,
        "and released the lease the attachment held"
    );
    assert_eq!(
        runtime.input_fence(),
        session.input_fence(),
        "the writer is comparing against the fence the detach moved"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_root_shell_that_exits_mid_paste_publishes_the_fence_and_closes_the_paste() {
    let host = kr_ipc::testing::TempHost::create();
    let config = configuration(&host, "exec cat");
    let (runtime, attachment_id, epoch) = mid_paste(&host, config).await;

    // End of transmission at a `cat` reading a terminal ends the shell, which is the root-exit
    // closure path: nothing asked for it, so nothing else is going to publish the fence.
    {
        let mut session = runtime.session();
        session
            .write_input(
                attachment_id,
                epoch,
                1,
                b"\n\x04\x04",
                None,
                std::time::Instant::now(),
            )
            .expect("writes end of transmission");
        runtime.flush_input();
    }
    let record = closure_record(&runtime, "the session closes when its root shell exits").await;
    assert!(matches!(
        record.reason,
        ClosureReason::RootExit | ClosureReason::RootSignal
    ));
    let session = runtime.session();
    assert!(
        !session.paste_open(),
        "the root-exit closure closed the open paste"
    );
    assert!(
        session.input_fence() > epoch,
        "and released the lease the attachment held"
    );
    assert_eq!(
        runtime.input_fence(),
        session.input_fence(),
        "the writer is comparing against the fence the closure moved"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_desktop_that_ends_mid_paste_publishes_the_fence_and_closes_the_paste() {
    let host = kr_ipc::testing::TempHost::create();
    let mut config = configuration(&host, "exec cat");
    // A desktop-bound worker whose login is not the one this host is in. Section 7 ends such a
    // session with `desktop_lost`, and nothing asked for that closure either.
    config.worker_profile = WorkerProfile::DesktopBound;
    config.desktop = DesktopBinding {
        desktop_session_id: Nullable::null(),
        login_generation: Nullable::some(kr_protocol::scalars::U64::new(u64::MAX)),
    };
    let (runtime, _attachment_id, epoch) = mid_paste(&host, config).await;

    let record = closure_record(&runtime, "the session closes when its desktop ends").await;
    assert_eq!(record.reason, ClosureReason::DesktopLost);
    let session = runtime.session();
    assert!(
        !session.paste_open(),
        "the desktop-loss closure closed the open paste"
    );
    assert!(
        session.input_fence() > epoch,
        "and released the lease the attachment held"
    );
    assert_eq!(
        runtime.input_fence(),
        session.input_fence(),
        "the writer is comparing against the fence the closure moved"
    );
}

/// Returns `bytes` of input made of complete lines.
///
/// A line discipline in its ordinary mode holds a completed line for the application to read and
/// stops taking more once it is holding all it can. Input without a line ending is discarded
/// instead, which tests nothing.
fn lines(bytes: usize) -> Vec<u8> {
    let mut input = Vec::with_capacity(bytes);
    while input.len() < bytes {
        let remaining = bytes - input.len();
        let run = remaining.min(80).saturating_sub(1);
        input.extend(std::iter::repeat_n(b'a', run));
        input.push(b'\n');
    }
    input.truncate(bytes);
    input
}

/// Reads everything the session has retained, as raw bytes.
///
/// The raw history is what the application actually produced, before the canonical grid decides
/// what any of it means, which is what a test about delivery has to look at.
fn retained(runtime: &SessionRuntime) -> Vec<u8> {
    let session = runtime.session();
    let mut seen = Vec::new();
    let mut cursor = 0_u64;
    loop {
        let page = session
            .history_page(cursor, 1024 * 1024)
            .expect("reads the retained output");
        if page.bytes.as_slice().is_empty() {
            break;
        }
        seen.extend_from_slice(page.bytes.as_slice());
        cursor = page.next_cursor.get();
    }
    seen
}

/// Waits for `marker` to appear in the session's retained output.
///
/// A marker that never appears is a failure here rather than an empty answer a caller has to make
/// sense of, and the failure says how long it waited and what for. A session that closes before
/// the marker appears fails the wait at once, with how it closed and what its shell wrote.
async fn retained_within(runtime: &SessionRuntime, marker: &[u8], within: Duration) -> Vec<u8> {
    common::retained_carrying(runtime, marker, 1, within).await
}

#[tokio::test(flavor = "multi_thread")]
async fn input_beyond_the_session_budget_is_refused_rather_than_acknowledged() {
    let host = kr_ipc::testing::TempHost::create();
    // A shell that never reads its input. Everything written to the terminal stops at the line
    // discipline, which is exactly the state the budget exists for.
    let config = configuration(&host, "sleep 120");
    let session_id = config.session_id;
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");
    let attachment_id = AttachmentId::new(kr_ipc::new_uuid());
    let mut requested = CanonicalSet::new();
    requested.insert(AttachmentCapability::ObserveTerminal);
    requested.insert(AttachmentCapability::Input);
    session
        .attach(&terminal_attachment(session_id), requested, attachment_id)
        .expect("attaches");
    session
        .acquire_input(attachment_id, ConnectionId::new(kr_ipc::new_uuid()), None)
        .expect("takes the lease");
    let epoch = session.lease().epoch.get();
    let runtime = std::sync::Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts"),
    );
    let _closing = close_on_exit(&host, &runtime);

    // The protocol's own frame limit, written again and again by a lease holder that is within its
    // rights on every single frame. The lines are what make the terminal stop taking them: a line
    // discipline holds a completed line for the application to read, so an application that never
    // reads is a terminal that fills.
    let frame = lines(kr_protocol::limits::MAX_INPUT_FRAME_LEN);
    let mut refusal = None;
    let mut accepted = 0_u64;
    for sequence in 0..64 {
        let outcome = {
            let mut session = runtime.session();
            let outcome = session.write_input(
                attachment_id,
                epoch,
                sequence,
                &frame,
                None,
                std::time::Instant::now(),
            );
            if outcome.is_ok() {
                runtime.flush_input();
            }
            outcome
        };
        match outcome {
            Ok(_) => accepted += 1,
            Err(error) => {
                refusal = Some(error);
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let refusal = refusal.expect("the queue is bounded, so the writes stop being accepted");
    assert!(
        matches!(
            refusal,
            kr_worker::error::WorkerError::InputRoomFull {
                bound: kr_worker::input_room::Full::Bytes
            }
        ),
        "the room is named as what ran out, apart from a terminal that has gone: {refusal:?}"
    );
    assert_eq!(
        refusal.to_protocol_error().code,
        kr_protocol::error::ErrorCode::ResourceUnavailable,
        "the refusal names the reason rather than acknowledging bytes nothing has taken"
    );
    let said = refusal.to_string();
    assert!(
        said.contains(" bytes are already waiting for it, so these bytes were not accepted"),
        "{said}"
    );
    assert!(
        !said.contains("  "),
        "a run of spaces in the wording: {said:?}"
    );
    assert!(
        accepted > 0,
        "an application that is not reading still accepts what fits"
    );
    assert!(
        runtime.session().input().lock().input_room().held().bytes
            <= kr_worker::session::MAX_QUEUED_INPUT_BYTES,
        "and nothing beyond the budget was ever queued"
    );
}

#[tokio::test(flavor = "multi_thread")]
#[cfg_attr(
    windows,
    ignore = "a Unix terminal stops taking input while the application is not reading, which holds the paste this case takes over; a Windows pseudo-console takes it at once"
)]
async fn a_takeover_closes_a_delivered_paste_and_abandons_the_old_lease_bytes() {
    // The end of the paste arrives in a frame of its own, behind the body.
    takeover_mid_paste(false).await;
}

#[tokio::test(flavor = "multi_thread")]
#[cfg_attr(
    windows,
    ignore = "a Unix terminal stops taking input while the application is not reading, which holds the paste this case takes over; a Windows pseudo-console takes it at once"
)]
async fn a_takeover_closes_a_paste_whose_end_was_in_the_half_that_never_arrived() {
    // One frame carries the whole paste, start to end. The framer reads it as a paste that opened
    // and closed, so nothing about the batch's *final* framing says a terminator is needed; what
    // needs one is the half of it the application actually received.
    takeover_mid_paste(true).await;
}

/// Takes the lease over from a writer that is part way through a paste.
///
/// `one_frame` decides where the end of the paste is: behind the body in a frame of its own, or in
/// the same frame as the start. Either way the application is given the start and not the end, and
/// either way it must be given an end before the next actor's input.
async fn takeover_mid_paste(one_frame: bool) {
    let host = kr_ipc::testing::TempHost::create();
    // The application sets the modes a full-screen application sets, then reads nothing for five
    // seconds, so the writer is inside a batch when the takeover happens, and then reads
    // everything, so what it was given can be looked at. Each mode earns its place: without the
    // line discipline holding whole lines the terminal stops taking input rather than discarding
    // it, which is what makes the writer wait; with the echo off the output is what the
    // application received rather than what the terminal repeated back as it arrived; and
    // bracketed paste is what makes the host track the framing at all.
    let config = configuration(
        &host,
        "stty raw -echo; printf '\\033[?2004hkr-ready\\n'; sleep 5; exec cat",
    );
    let session_id = config.session_id;
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");
    let first = AttachmentId::new(kr_ipc::new_uuid());
    let second = AttachmentId::new(kr_ipc::new_uuid());
    for id in [first, second] {
        let mut requested = CanonicalSet::new();
        requested.insert(AttachmentCapability::ObserveTerminal);
        requested.insert(AttachmentCapability::Input);
        session
            .attach(&terminal_attachment(session_id), requested, id)
            .expect("attaches");
    }
    session
        .acquire_input(first, ConnectionId::new(kr_ipc::new_uuid()), None)
        .expect("takes the lease");
    let epoch = session.lease().epoch.get();
    let runtime = std::sync::Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts"),
    );
    let _closing = close_on_exit(&host, &runtime);
    // Nothing is written until the application has set those modes. Bracketed paste is the
    // application's own, read from the canonical grid rather than asserted here, because that is
    // where the framer reads it from in production.
    let ready = retained_within(&runtime, b"kr-ready", LIVENESS_DEADLINE).await;
    assert!(
        ready.windows(8).any(|window| window == b"kr-ready"),
        "the application is running and its terminal is in the mode this test needs"
    );
    assert!(
        runtime.session().engine().bracketed_paste(),
        "and it has turned bracketed paste on"
    );

    // A paste that starts, a body far larger than the terminal will take while nothing is reading,
    // and the terminator behind it. The terminator is accepted, so the framer considers the paste
    // closed; it has not been written, so the application does not.
    const BODY: usize = 32 * 1024;
    let mut start = Vec::from(b"\x1b[200~");
    start.extend(lines(BODY));
    if one_frame {
        start.extend_from_slice(b"\x1b[201~");
    }
    {
        let mut session = runtime.session();
        session
            .write_input(first, epoch, 0, &start, None, std::time::Instant::now())
            .expect("writes the start of the paste");
        if !one_frame {
            session
                .write_input(
                    first,
                    epoch,
                    1,
                    b"\x1b[201~",
                    None,
                    std::time::Instant::now(),
                )
                .expect("writes the terminator");
        }
        runtime.flush_input();
    }

    // The takeover has to happen while the writer is *inside* that batch: the terminal has taken
    // the start of the paste and everything after it is waiting for an application that is not
    // reading. A terminal takes a whole write or none of it, so the queue counter cannot show that
    // the writer has begun; the notice the lease change left for it can. The writer clears that
    // notice when it takes it, and it is queued ahead of the paste, so a cleared notice means the
    // writer has moved on to the batch that opens the paste.
    let notice = runtime.session().input().lock().lease_change_queued();
    let started = tokio::time::Instant::now();
    let deadline = started + LIVENESS_DEADLINE;
    while notice.load(std::sync::atomic::Ordering::Acquire) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "waited {:?} for the writer to begin the batch that opens the paste",
            started.elapsed()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    let queued = runtime.session().input().lock().queued_lease_bytes();
    assert!(
        queued.load() > 0,
        "and is waiting inside it, because the application is not reading"
    );
    let taken = {
        let mut session = runtime.session();
        let taken = session
            .acquire_input(second, ConnectionId::new(kr_ipc::new_uuid()), None)
            .expect("takes the lease over");
        runtime.flush_input();
        taken
    };
    assert!(
        taken.discarded_bytes.get() > 0,
        "the takeover reports the bytes it did not deliver: {taken:?}"
    );
    let next_epoch = taken.lease.epoch.get();
    {
        let mut session = runtime.session();
        session
            .write_input(
                second,
                next_epoch,
                0,
                b"kr-new-lease\n",
                None,
                std::time::Instant::now(),
            )
            .expect("the new lease writes");
        runtime.flush_input();
    }

    let seen = retained_within(&runtime, b"kr-new-lease", LIVENESS_DEADLINE).await;
    let text = String::from_utf8_lossy(&seen).into_owned();
    let terminator = text
        .find("\u{1b}[201~")
        .expect("the application was given the end of the paste it was given the start of");
    let new_lease = text
        .find("kr-new-lease")
        .expect("and then the next actor's input");
    assert!(
        terminator < new_lease,
        "the paste was closed before the new lease's input reached the application"
    );
    // And the rest of the old lease's batch never arrived: the writer abandoned it at the takeover
    // rather than finishing it once the application started reading. What is compared is the tail
    // the takeover itself reported discarding against what the application is short of, byte for
    // byte: how much of the batch the terminal had already taken before that is the host's own
    // buffer size and differs between platforms, so it is not what this is about. Both counts are
    // of `a` bytes, because the line endings are not `a` and the paste delimiters are not either.
    let written = {
        let mut written = start.clone();
        if !one_frame {
            written.extend_from_slice(b"\x1b[201~");
        }
        written
    };
    let discarded = usize::try_from(taken.discarded_bytes.get()).expect("a count of bytes");
    assert!(
        discarded <= written.len(),
        "the takeover discarded a tail of what the old lease queued: {discarded} of {}",
        written.len()
    );
    let abandoned = written[written.len() - discarded..]
        .iter()
        .filter(|byte| **byte == b'a')
        .count();
    // The body the application was given, taken from between the delimiters rather than from the
    // whole of what the session retained, so that the markers this test prints cannot be counted.
    let opened = text
        .find("\u{1b}[200~")
        .expect("the application was given the start of the paste")
        + "\u{1b}[200~".len();
    let given = seen[opened..terminator]
        .iter()
        .filter(|byte| **byte == b'a')
        .count();
    let sent = start.iter().filter(|byte| **byte == b'a').count();
    assert!(
        sent.saturating_sub(given) >= abandoned,
        "a partly written batch of an ended lease is abandoned, not completed: the application was \
         given {given} of the {sent} bytes the body held, and the {abandoned} of them in the tail \
         the takeover discarded were never among them"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_takeover_publishes_the_fence_before_it_counts_what_the_old_lease_left() {
    // The receipt says how many of the previous holder's bytes never reached the application. That
    // answer is only true if the writer had already stopped writing them when it was counted, so
    // the fence goes out with the lease change itself and the count is taken afterwards. Counting
    // first would report bytes as discarded that a writer still on the old fence went on to write.
    let host = kr_ipc::testing::TempHost::create();
    let config = configuration(&host, "sleep 120");
    let session_id = config.session_id;
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");
    let first = AttachmentId::new(kr_ipc::new_uuid());
    let second = AttachmentId::new(kr_ipc::new_uuid());
    for id in [first, second] {
        let mut requested = CanonicalSet::new();
        requested.insert(AttachmentCapability::ObserveTerminal);
        requested.insert(AttachmentCapability::Input);
        session
            .attach(&terminal_attachment(session_id), requested, id)
            .expect("attaches");
    }
    session
        .acquire_input(first, ConnectionId::new(kr_ipc::new_uuid()), None)
        .expect("takes the lease");
    let epoch = session.lease().epoch.get();
    let runtime = std::sync::Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts"),
    );
    let _closing = close_on_exit(&host, &runtime);

    // More than the terminal of an application that never reads will take, so the writer is still
    // holding some of it when the lease changes.
    let batch = lines(256 * 1024);
    {
        let mut session = runtime.session();
        session
            .write_input(first, epoch, 0, &batch, None, std::time::Instant::now())
            .expect("writes");
        runtime.flush_input();
    }
    // The lease changes while the writer is part way through: some of the batch is with the
    // application and the rest is waiting for a terminal that has no room.
    let total = batch.len();
    let queued = runtime.session().input().lock().queued_lease_bytes();
    let started = tokio::time::Instant::now();
    let deadline = started + LIVENESS_DEADLINE;
    loop {
        let waiting = queued.load();
        if waiting > 0 && waiting < total {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "waited {:?} for the writer to deliver some of the batch and wait with the rest: \
             {waiting} of {total} bytes queued",
            started.elapsed()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let taken = {
        let mut session = runtime.session();
        let taken = session
            .acquire_input(second, ConnectionId::new(kr_ipc::new_uuid()), None)
            .expect("takes the lease over");
        // Read before the flush, because the receipt already exists: whatever it reported as
        // discarded has to be bytes the writer can no longer write, and the fence is what stops it.
        assert_eq!(
            runtime.input_fence(),
            taken.lease.epoch.get(),
            "the writer was told the lease changed before the bytes it was holding were counted"
        );
        assert_eq!(
            session.input().lock().queued_lease_bytes().load(),
            0,
            "and the count the receipt took belongs to the lease that ended"
        );
        runtime.flush_input();
        taken
    };
    assert!(
        taken.discarded_bytes.get() > 0,
        "the takeover reports what it did not deliver: {taken:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_geometry_the_session_budget_cannot_admit_is_refused_before_anything_moves() {
    // A size is refused by what it would cost, not only by what the kernel will take: both screen
    // buffers at that geometry have to fit the session's budget, and one that does not is refused
    // before a cell is allocated. The answer names a resource rather than the caller's argument,
    // because the same size is one another session runs at and a client answers it by asking for a
    // size that fits.
    let host = kr_ipc::testing::TempHost::create();
    let config = configuration(&host, "sleep 120");
    let session_id = config.session_id;
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");
    let attachment_id = AttachmentId::new(kr_ipc::new_uuid());
    let mut requested = CanonicalSet::new();
    requested.insert(AttachmentCapability::ObserveTerminal);
    requested.insert(AttachmentCapability::Geometry);
    session
        .attach(&terminal_attachment(session_id), requested, attachment_id)
        .expect("attaches");
    let before = session.geometry();

    let refused = session
        .resize(
            attachment_id,
            Dimensions::new(2_048, 128),
            before.epoch.get(),
        )
        .expect_err("a geometry that does not fit the session's budget is refused");
    assert_eq!(
        refused.to_protocol_error().code,
        kr_protocol::error::ErrorCode::ResourceUnavailable,
        "the refusal names the resource: {refused}"
    );
    let after = session.geometry();
    assert_eq!(
        (after.dimensions, after.epoch),
        (before.dimensions, before.epoch),
        "and the terminal the application is looking at did not move"
    );
    let runtime = std::sync::Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts"),
    );
    let _closing = close_on_exit(&host, &runtime);
}

#[tokio::test(flavor = "multi_thread")]
#[cfg_attr(
    windows,
    ignore = "this case counts every byte sent against those received and discarded, and a Windows pseudo-console adds sequences of its own to what it sends"
)]
async fn a_takeover_reports_exactly_the_bytes_the_application_never_received() {
    // The receipt is a promise about what reached the application, so it has to be exact in both
    // directions: a byte counted as discarded must not arrive afterwards, and a byte that arrived
    // must not be counted. The lease change and the writer share one boundary, so no write of the
    // ended lease's bytes can begin after the count, and none was part way through while it was
    // taken.
    let host = kr_ipc::testing::TempHost::create();
    // Raw mode, so every byte the application receives is the byte that was written, and nothing
    // is read for five seconds, so the writer is inside the batch when the lease changes.
    let config = configuration(
        &host,
        "stty raw -echo; printf 'kr-up\\n'; sleep 5; exec cat",
    );
    let session_id = config.session_id;
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");
    let first = AttachmentId::new(kr_ipc::new_uuid());
    let second = AttachmentId::new(kr_ipc::new_uuid());
    for id in [first, second] {
        let mut requested = CanonicalSet::new();
        requested.insert(AttachmentCapability::ObserveTerminal);
        requested.insert(AttachmentCapability::Input);
        session
            .attach(&terminal_attachment(session_id), requested, id)
            .expect("attaches");
    }
    session
        .acquire_input(first, ConnectionId::new(kr_ipc::new_uuid()), None)
        .expect("takes the lease");
    let epoch = session.lease().epoch.get();
    let runtime = std::sync::Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts"),
    );
    let _closing = close_on_exit(&host, &runtime);
    // Nothing in this test's own markers is an `a`, because `a` is what the counting is about.
    let ready = retained_within(&runtime, b"kr-up", LIVENESS_DEADLINE).await;
    assert!(
        ready.windows(5).any(|window| window == b"kr-up"),
        "the application is running and its terminal takes bytes as they are"
    );

    // Nothing but `a`, so what the application received can be counted against what was sent.
    const SENT: usize = 256 * 1024;
    let batch = vec![b'a'; SENT];
    {
        let mut session = runtime.session();
        session
            .write_input(first, epoch, 0, &batch, None, std::time::Instant::now())
            .expect("writes");
        runtime.flush_input();
    }
    // The lease changes while the writer is part way through: some of the batch is with the
    // application and the rest is waiting for a terminal that has no room.
    let total = batch.len();
    let queued = runtime.session().input().lock().queued_lease_bytes();
    let started = tokio::time::Instant::now();
    let deadline = started + LIVENESS_DEADLINE;
    loop {
        let waiting = queued.load();
        if waiting > 0 && waiting < total {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "waited {:?} for the writer to deliver some of the batch and wait with the rest: \
             {waiting} of {total} bytes queued",
            started.elapsed()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let taken = {
        let mut session = runtime.session();
        let taken = session
            .acquire_input(second, ConnectionId::new(kr_ipc::new_uuid()), None)
            .expect("takes the lease over");
        runtime.flush_input();
        taken
    };
    let discarded = usize::try_from(taken.discarded_bytes.get()).expect("fits");
    assert!(
        discarded > 0 && discarded < SENT,
        "some of it reached the application and some did not: {discarded} of {SENT}"
    );

    // The application starts reading, and what it echoes is what it was given. Nothing the receipt
    // called discarded may appear in it, and nothing it received may be missing from it.
    let next_epoch = taken.lease.epoch.get();
    {
        let mut session = runtime.session();
        session
            .write_input(
                second,
                next_epoch,
                0,
                b"kr-next",
                None,
                std::time::Instant::now(),
            )
            .expect("the new lease writes");
        runtime.flush_input();
    }
    let _ = retained_within(&runtime, b"kr-next", LIVENESS_DEADLINE).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let seen = retained(&runtime);
    let received = seen.iter().filter(|byte| **byte == b'a').count();
    assert_eq!(
        received + discarded,
        SENT,
        "every byte was either received or reported as discarded, and none was both: \
         {received} received, {discarded} discarded, {SENT} sent"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_succession_the_budget_refuses_leaves_the_size_unowned_rather_than_with_who_left() {
    // The attachment that owned the size has gone, and the one next in line asks for a geometry
    // this session cannot afford. The size stays where it was, because nothing moved it, but it
    // cannot stay with an attachment that is not there any more: a session naming an owner nobody
    // can reach is a session whose next eligible claim has nowhere to go.
    let host = kr_ipc::testing::TempHost::create();
    let config = configuration(&host, "sleep 120");
    let session_id = config.session_id;
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");

    let owner = AttachmentId::new(kr_ipc::new_uuid());
    let mut requested = CanonicalSet::new();
    requested.insert(AttachmentCapability::ObserveTerminal);
    requested.insert(AttachmentCapability::Geometry);
    session
        .attach(&terminal_attachment(session_id), requested.clone(), owner)
        .expect("attaches the owner");

    // The one next in line, at a size whose two screen buffers do not fit the session's budget.
    let waiting = AttachmentId::new(kr_ipc::new_uuid());
    let mut params = terminal_attachment(session_id);
    params.claim_geometry = true;
    params.dimensions = Nullable::some(Dimensions::new(2_048, 128));
    session
        .attach(&params, requested, waiting)
        .expect("attaches the one next in line");

    let before = session.geometry();
    let refused = session
        .detach(owner, None)
        .expect_err("the succession is refused");
    assert_eq!(
        refused.to_protocol_error().code,
        kr_protocol::error::ErrorCode::ResourceUnavailable,
        "and it is refused for what it would cost: {refused}"
    );
    let after = session.geometry();
    assert_eq!(
        after.dimensions, before.dimensions,
        "the terminal the application is looking at did not move"
    );
    assert!(
        after.owner.0.is_none(),
        "and the size is not left with the attachment that has gone: {:?}",
        after.owner
    );
    assert!(
        after.epoch.get() > before.epoch.get(),
        "the ownership that changed advanced the epoch, so a client holding the state from before \
         the owner left cannot transfer the size against it: {} then {}",
        before.epoch.get(),
        after.epoch.get()
    );
    let runtime = std::sync::Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts"),
    );
    let _closing = close_on_exit(&host, &runtime);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_withdrawn_claim_the_budget_refuses_leaves_the_size_unowned_rather_than_with_who_withdrew()
 {
    // The attachment that owned the size withdraws its claim, and the one next in line asks for a
    // geometry this session cannot afford. The withdrawal happened: the attachment asked for it and
    // the claim is gone. So the size cannot go back to it either, for the same reason a departed
    // owner does not get it back - an attachment that holds no claim is not an owner, and a session
    // naming one has nowhere for its next eligible claim to go, and nothing stops the one that
    // withdrew from resizing the session it gave up.
    let host = kr_ipc::testing::TempHost::create();
    let config = configuration(&host, "sleep 120");
    let session_id = config.session_id;
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");

    let owner = AttachmentId::new(kr_ipc::new_uuid());
    let mut requested = CanonicalSet::new();
    requested.insert(AttachmentCapability::ObserveTerminal);
    requested.insert(AttachmentCapability::Geometry);
    session
        .attach(&terminal_attachment(session_id), requested.clone(), owner)
        .expect("attaches the owner");

    // The one next in line, at a size whose two screen buffers do not fit the session's budget.
    let waiting = AttachmentId::new(kr_ipc::new_uuid());
    let mut params = terminal_attachment(session_id);
    params.claim_geometry = true;
    params.dimensions = Nullable::some(Dimensions::new(2_048, 128));
    session
        .attach(&params, requested, waiting)
        .expect("attaches the one next in line");

    let before = session.geometry();
    let refused = session
        .configure(owner, false)
        .expect_err("the succession the withdrawal produced is refused");
    assert_eq!(
        refused.to_protocol_error().code,
        kr_protocol::error::ErrorCode::ResourceUnavailable,
        "and it is refused for what it would cost: {refused}"
    );

    let after = session.geometry();
    assert_eq!(
        after.dimensions, before.dimensions,
        "the terminal the application is looking at did not move"
    );
    assert!(
        session
            .attachments()
            .iter()
            .any(|attachment| attachment.attachment_id == owner && !attachment.claim_geometry),
        "the claim the attachment withdrew is withdrawn"
    );
    assert!(
        after.owner.0.is_none(),
        "and the size is not left with the attachment that withdrew its claim: {:?}",
        after.owner
    );
    assert!(
        after.epoch.get() > before.epoch.get(),
        "the ownership that changed advanced the epoch, so a client holding the state from before \
         the claim went cannot transfer the size against it: {} then {}",
        before.epoch.get(),
        after.epoch.get()
    );
    let refused = session
        .resize(owner, Dimensions::new(100, 30), after.epoch.get())
        .expect_err("what withdrew its claim cannot resize the session it gave up");
    assert_eq!(
        refused.to_protocol_error().code,
        kr_protocol::error::ErrorCode::GeometryNotOwner,
        "and it is refused as not the owner: {refused}"
    );

    let runtime = std::sync::Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts"),
    );
    let _closing = close_on_exit(&host, &runtime);
}

#[tokio::test(flavor = "multi_thread")]
async fn input_for_a_terminal_that_has_gone_is_refused_rather_than_acknowledged() {
    // The writer sets this latch on its way out, and it goes out for one reason: a terminal that
    // will take nothing more. An acknowledgement after that would say bytes reached an application
    // that nothing can reach, which is the one thing an acknowledgement must not mean.
    let host = kr_ipc::testing::TempHost::create();
    let config = configuration(&host, "sleep 120");
    let session_id = config.session_id;
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");
    let attachment = AttachmentId::new(kr_ipc::new_uuid());
    let mut requested = CanonicalSet::new();
    requested.insert(AttachmentCapability::ObserveTerminal);
    requested.insert(AttachmentCapability::Input);
    session
        .attach(&terminal_attachment(session_id), requested, attachment)
        .expect("attaches");
    let held = session
        .acquire_input(attachment, ConnectionId::new(kr_ipc::new_uuid()), None)
        .expect("takes the keys");
    let epoch = held.lease.epoch.get();
    session
        .write_input(
            attachment,
            epoch,
            0,
            b"before",
            None,
            std::time::Instant::now(),
        )
        .expect("an ordinary write while the terminal is there");

    session
        .input()
        .lock()
        .terminal_gone_latch()
        .store(true, std::sync::atomic::Ordering::Release);

    let refused = session
        .write_input(
            attachment,
            epoch,
            1,
            b"after",
            None,
            std::time::Instant::now(),
        )
        .expect_err("the terminal takes nothing more");
    assert_eq!(
        refused.to_protocol_error().code,
        kr_protocol::error::ErrorCode::ResourceUnavailable,
        "and it is the resource it is rather than a closure: {refused}"
    );
    assert_eq!(
        session.state(),
        SessionState::Live,
        "the session itself is still open; what happened to the shell is the monitor's question"
    );

    let runtime = std::sync::Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts"),
    );
    let _closing = close_on_exit(&host, &runtime);
}

/// An attachment that never declared what terminal it is, which is what `--no-probe` chooses.
fn undeclared_attachment(session_id: SessionId) -> SessionAttachParams {
    let mut params = terminal_attachment(session_id);
    params.claim_geometry = false;
    params.terminal_profile_id = Nullable::null();
    params
}

#[tokio::test(flavor = "multi_thread")]
async fn a_controller_whose_keys_cannot_be_established_is_refused_the_keys() {
    // Section 8: `input.acquire` checks that the attachment can supply the encoding the application
    // reads. An attachment nobody was allowed to ask about is left in whatever encoding its
    // terminal already had, and the host will not put it into another: it cannot be shown to send
    // what the application reads, in either direction, so it is refused control and keeps
    // everything else.
    let host = kr_ipc::testing::TempHost::create();
    let config = configuration(&host, "sleep 120");
    let session_id = config.session_id;
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");

    let mut requested = CanonicalSet::new();
    requested.insert(AttachmentCapability::ObserveTerminal);
    requested.insert(AttachmentCapability::Input);
    let declared = AttachmentId::new(kr_ipc::new_uuid());
    // A terminal that implements the protocol this test then has the application negotiate. What a
    // declared name buys is what that terminal is known to implement, so the name has to be one
    // whose keyboard covers the encoding the application asks for.
    let kitty_capable = SessionAttachParams {
        terminal_profile_id: Nullable::some("xterm-kitty".to_owned()),
        ..terminal_attachment(session_id)
    };
    session
        .attach(&kitty_capable, requested.clone(), declared)
        .expect("attaches the one that declared its terminal");
    let undeclared = AttachmentId::new(kr_ipc::new_uuid());
    session
        .attach(&undeclared_attachment(session_id), requested, undeclared)
        .expect("attaches the one that declared nothing");

    // The application has negotiated nothing, which is the case the previous round allowed: a
    // terminal left in an enhanced protocol by whatever ran before this attachment sends key
    // events this application reads as something else entirely.
    let refused = session
        .acquire_input(undeclared, ConnectionId::new(kr_ipc::new_uuid()), None)
        .expect_err("what its keys mean was never established");
    assert_eq!(
        refused.to_protocol_error().code,
        kr_protocol::error::ErrorCode::InputIncompatible,
        "and it is refused as the incompatibility it is: {refused}"
    );

    // And the other direction: the application asks for all keys as escape codes.
    session
        .ingest_output(b"\x1b[=8;1u")
        .expect("the session accepts output");
    let refused = session
        .acquire_input(undeclared, ConnectionId::new(kr_ipc::new_uuid()), None)
        .expect_err("the keys it would send are not the keys the application reads");
    assert_eq!(
        refused.to_protocol_error().code,
        kr_protocol::error::ErrorCode::InputIncompatible,
        "under an enhanced protocol too: {refused}"
    );
    assert!(
        session.subscribe(undeclared).is_ok(),
        "it goes on watching the session it cannot type into"
    );
    session
        .acquire_input(declared, ConnectionId::new(kr_ipc::new_uuid()), None)
        .expect("the one whose terminal the host may put into the protocol takes the keys");

    let runtime = std::sync::Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts"),
    );
    let _closing = close_on_exit(&host, &runtime);
}

/// Returns the number a marker line carries, from bytes an attachment received.
fn marked_number(output: &[u8], marker: &[u8]) -> Option<u64> {
    let at = output
        .windows(marker.len())
        .position(|window| window == marker)?
        + marker.len();
    let digits: Vec<u8> = output[at..]
        .iter()
        .copied()
        .take_while(u8::is_ascii_digit)
        .collect();
    String::from_utf8(digits).ok()?.parse().ok()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_root_shell_that_exits_at_once_is_noticed_before_the_first_wait() {
    // The exit can happen before anything is watching for it: the shell is launched, and it is
    // gone by the time the supervision has opened the child signal it would have been reported on.
    // So the shell's status is asked for once before that supervision waits at all, and this case
    // has the shell gone before the supervision starts. The signal of its exit has been and gone,
    // the end of the terminal does not decide the exit, the sweep is an hour away, and the
    // session's input and output no longer wake the supervision, so that first look is what finds
    // the exit. What would find it without the look depends on the host: the poll every hundred
    // milliseconds where the supervision has one (Windows, and a host that cannot open the child
    // signal), and the end of another child of this process where it waits on the child signal
    // (a child of another case running in this binary, or a process the shell left behind that the
    // worker adopted). On those hosts the case passes without the look and shows that the exit is
    // noticed however long the start took; it fails without the look only where nothing else wakes
    // the supervision.
    let host = kr_ipc::testing::TempHost::create();
    let config = configuration(&host, "sleep 600 & printf 'kr-leaving\\n'; exit 7");
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");
    session.set_idle_sweep(Duration::from_secs(3600));
    session.activity().silence_marks();
    let shell = session.root_identity().expect("a root shell");
    until("the shell to have gone", || {
        (kr_ipc::identity::process_state(&shell) == kr_ipc::identity::ProcessState::Ended)
            .then_some(())
    })
    .await;
    let runtime = std::sync::Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts"),
    );
    let record = closure_record(&runtime, "the session closes on its own").await;

    assert_eq!(record.reason, ClosureReason::RootExit);
    assert_eq!(
        record.root_exit_code.0.map(kr_protocol::scalars::U64::get),
        Some(7),
        "the shell's own status"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_root_shell_that_exits_after_the_session_settles_is_noticed_by_its_own_exit() {
    // The case the child signal is actually for. The session is quiet before the shell exits, so
    // what is left to report the exit is the exit itself, against a sweep that would not come
    // round for thirty seconds.
    //
    // So nothing else is left to find it. The sweep is put an hour away, and the session's input
    // and output no longer wake the supervision or bring its next observation forward. The shell
    // is held at a gate. The host is asked to look at the session once the shell has named the
    // gate, and the gate is opened when the worker's record of the session names it and the look
    // that made the record has ended, which is after the shell was asked about and found alive,
    // however long the start took. From then on the supervision has no wake but a child's exit,
    // by the child signal where there is one and by the short poll of the shell's status where
    // there is not, so a closure that follows the gate is the shell's exit being reported. On Unix
    // the signal also comes for a child of another case in this test process, which no case of
    // this shape can tell from the shell's own.
    let host = kr_ipc::testing::TempHost::create();
    let gate_identifier = if cfg!(windows) {
        "$(cat /proc/$gate/winpid)"
    } else {
        "$gate"
    };
    let mut config = configuration(
        &host,
        &format!(
            "sleep 600 & ( while [ ! -e kr-go ]; do sleep 0.2; done ) & gate=$!; \
             printf '%s\\n' \"{gate_identifier}\" > kr-gate.pid; wait $gate; exit 7"
        ),
    );
    config.shell.cwd = host.root().to_string_lossy().into_owned();
    let session_id = config.session_id;
    let journal = config.journal_path.clone().expect("a journal of its own");
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");
    session.set_idle_sweep(Duration::from_secs(3600));
    session.activity().silence_marks();
    let runtime = std::sync::Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts"),
    );

    let gate = until("the shell to name its gate", || {
        let pid = std::fs::read_to_string(host.root().join("kr-gate.pid"))
            .ok()?
            .trim()
            .parse::<u32>()
            .ok()?;
        kr_ipc::identity::process_start_identity(pid).ok()
    })
    .await;
    runtime.observe_now();
    until("the supervision to have recorded the gate", || {
        kr_worker::journal::Journal::open_read_only(&journal)
            .ok()?
            .read_owned(session_id)
            .ok()??
            .processes
            .contains(&gate)
            .then_some(())
    })
    .await;
    until("the supervision to have finished that look", || {
        (!runtime.supervision_is_looking()).then_some(())
    })
    .await;
    std::fs::write(host.root().join("kr-go"), b"").expect("opens the gate");
    let record = closure_record(&runtime, "the session closes on its own").await;

    assert_eq!(record.reason, ClosureReason::RootExit);
    assert_eq!(
        record.root_exit_code.0.map(kr_protocol::scalars::U64::get),
        Some(7),
        "the shell's own status"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_that_ends_before_the_session_does_is_still_in_its_record() {
    // What the observation cadence is for. A closure signals what is still running, so a job that
    // started and finished while the session was live is in the record only because the host had
    // already seen it, and what makes the host look is the session's own traffic.
    //
    // The job is held at a gate until the worker's record of the session names it, so that it is
    // certainly seen alive however long the host takes to look; a job that ended on a timer could
    // end unseen on a loaded machine. The shell names the job and then writes a line every moment it
    // waits, which is the traffic the cadence is made of and keeps the session from going quiet. The
    // gate is opened once the record names the job, the shell collects the job and says so, and
    // the closure happens after the job is certainly gone.
    let host = kr_ipc::testing::TempHost::create();
    // The process a record names is the operating system's own identifier. Where the shell's `$!`
    // is a number of its own runtime's, which is so on Windows, the job's own identifier is read
    // from the runtime's table of processes.
    let job_identifier = if cfg!(windows) {
        "$(cat /proc/$job/winpid)"
    } else {
        "$job"
    };
    let mut config = configuration(
        &host,
        &format!(
            "( while [ ! -e kr-go ]; do sleep 0.2; done ) & job=$!; \
             printf 'kr-job %s\\n' \"{job_identifier}\"; \
             while [ ! -e kr-go ]; do printf 'kr-waiting\\n'; sleep 0.2; done; \
             wait $job; printf 'kr-reaped\\n'; exec cat"
        ),
    );
    config.shell.cwd = host.root().to_string_lossy().into_owned();
    let session_id = config.session_id;
    let journal = config.journal_path.clone().expect("a journal of its own");
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");
    let attachment_id = AttachmentId::new(kr_ipc::new_uuid());
    let mut requested = CanonicalSet::new();
    requested.insert(AttachmentCapability::ObserveTerminal);
    session
        .attach(&terminal_attachment(session_id), requested, attachment_id)
        .expect("attaches");
    let mut stream = session.subscribe(attachment_id).expect("subscribes");
    let runtime = std::sync::Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts"),
    );

    let named = collect(&mut stream, b"kr-waiting").await;
    let job = marked_number(&named, b"kr-job ").unwrap_or_else(|| {
        panic!(
            "the shell names the job it started: {}",
            String::from_utf8_lossy(&named)
        )
    });
    let identity = u32::try_from(job)
        .ok()
        .and_then(|pid| kr_ipc::identity::process_start_identity(pid).ok())
        .expect("the job is running, held at its gate");
    until("the worker's record to name the job", || {
        kr_worker::journal::Journal::open_read_only(&journal)
            .ok()?
            .read_owned(session_id)
            .ok()??
            .processes
            .contains(&identity)
            .then_some(())
    })
    .await;
    std::fs::write(host.root().join("kr-go"), b"").expect("opens the gate");
    let seen = collect(&mut stream, b"kr-reaped").await;
    assert!(
        seen.windows(9).any(|window| window == b"kr-reaped"),
        "the shell collected the job before this closes the session: {}",
        String::from_utf8_lossy(&seen)
    );
    assert_eq!(
        runtime.state(),
        SessionState::Live,
        "the shell is still there"
    );

    runtime.close(ClosureReason::CloseRequested).1.release();
    let record = closure_record(&runtime, "the closure finishes").await;

    assert_eq!(record.reason, ClosureReason::CloseRequested);
    assert!(
        record
            .terminated
            .iter()
            .any(|process| process.identity.pid.get() == job),
        "the record names the job the shell started and collected, process {job}: {:?}",
        record.terminated
    );
    assert!(
        record
            .terminated
            .iter()
            .any(|process| process.name.0.as_deref() == Some("the session's root shell")),
        "and says which of them was the root shell: {:?}",
        record.terminated
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_shell_that_has_already_ended_is_a_closed_session_rather_than_a_failed_launch() {
    // A shell can be gone before the host has read its start identity: a startup file that says
    // `exit`, a program that cannot open what it needs, a command that is not the shell it was
    // declared to be. On macOS the kernel then refuses to describe the process at all, and a host
    // that took that for a launch failure would report a shell that ran as a shell that never
    // started, and lose its status with the error. This session ran, so it closes.
    let host = kr_ipc::testing::TempHost::create();
    let config = configuration(&host, "exit 3");
    let runtime = std::sync::Arc::new(
        kr_worker::runtime::start(
            config,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("the shell ran, so the session was created"),
    );
    let record = closure_record(&runtime, "the session closes on the root shell's exit").await;

    assert_eq!(record.reason, ClosureReason::RootExit);
    assert_eq!(
        record.root_exit_code.0.map(kr_protocol::scalars::U64::get),
        Some(3),
        "with the status the shell left, read from the child rather than guessed"
    );
    let root = record
        .terminated
        .iter()
        .find(|process| process.name.0.as_deref() == Some("the session's root shell"))
        .unwrap_or_else(|| {
            panic!(
                "the record names the shell it stopped: {:?}",
                record.terminated
            )
        });
    assert_eq!(
        Some(&root.identity),
        runtime.session().root_identity().as_ref(),
        "and the identity in the record is the one the host held for the shell"
    );
    assert!(
        !root.forced,
        "a shell that had already left was not forced to: {root:?}"
    );
    // A terminal process group never claims complete coverage; a job object holds every process
    // the shell started, so on this platform the boundary does.
    assert_eq!(
        record.ownership_coverage,
        if cfg!(windows) {
            OwnershipCoverage::Complete
        } else {
            OwnershipCoverage::Incomplete
        },
        "the boundary is a terminal process group on a Unix host and a job object on Windows"
    );
    assert!(
        record.surviving.is_empty(),
        "and nothing is left behind: {:?}",
        record.surviving
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_shell_the_host_described_keeps_the_identity_the_kernel_gave_it() {
    // The other side of the same path. This shell waits to be told to leave, so it is certainly
    // alive while the host reads it and the identity in the record is the kernel's own rather than
    // the reserved one that says nobody could take a reading. Nothing here rests on how long a
    // sleep takes: the shell exits when this test writes to it, and not before. Its exit is then
    // collected by the supervision rather than at launch, which is why the wait below allows for
    // either wake that can find it, the child signal or the sweep behind it.
    let host = kr_ipc::testing::TempHost::create();
    let config = configuration(&host, "printf 'kr-alive\\n'; read leave; exit 5");
    let session_id = config.session_id;
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");
    let attachment_id = AttachmentId::new(kr_ipc::new_uuid());
    let mut requested = CanonicalSet::new();
    requested.insert(AttachmentCapability::ObserveTerminal);
    requested.insert(AttachmentCapability::Input);
    session
        .attach(&terminal_attachment(session_id), requested, attachment_id)
        .expect("attaches");
    session
        .acquire_input(attachment_id, ConnectionId::new(kr_ipc::new_uuid()), None)
        .expect("takes the lease");
    let epoch = session.lease().epoch.get();
    let mut stream = session.subscribe(attachment_id).expect("subscribes");
    let described = session
        .root_identity()
        .expect("the host read the shell it started");
    assert_ne!(
        described.start_value.get(),
        kr_ipc::identity::START_VALUE_UNREAD,
        "the kernel described this shell, so its identity is a reading"
    );
    let runtime = std::sync::Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts"),
    );

    // The shell says it is there, and then it is told to leave. Both are events rather than delays.
    let seen = collect(&mut stream, b"kr-alive").await;
    assert!(
        seen.windows(8).any(|window| window == b"kr-alive"),
        "the shell was running and reading: {}",
        String::from_utf8_lossy(&seen)
    );
    {
        let mut session = runtime.session();
        session
            .write_input(
                attachment_id,
                epoch,
                0,
                b"leave\n",
                None,
                std::time::Instant::now(),
            )
            .expect("writes the line the shell is waiting for");
        runtime.flush_input();
    }

    let record = closure_record(&runtime, "the session closes on the root shell's exit").await;

    assert_eq!(record.reason, ClosureReason::RootExit);
    assert_eq!(
        record.root_exit_code.0.map(kr_protocol::scalars::U64::get),
        Some(5)
    );
    assert!(
        record
            .terminated
            .iter()
            .any(|process| process.identity == described),
        "and the record carries that same identity: {:?}",
        record.terminated
    );
}

/// KR-REQ-08.44: the palette a create request names reaches the session the launch starts.
///
/// Through the path the worker process uses: the create request the controller admitted, converted
/// into the choice the session is opened with, and applied by `start_or_record` between opening the
/// session and starting its shell. A launch that carried the field and dropped it would leave every
/// session on the profile default, which is what this asserts against.
#[tokio::test(flavor = "multi_thread")]
async fn the_palette_a_create_request_names_reaches_the_launched_session() {
    use kr_protocol::projection::Rgb as WireRgb;
    use kr_protocol::session::{
        EnvironmentVariable, PalettePreset, PaletteRequest, Presentation, ProbedPalette,
        SessionCreateParams,
    };
    use kr_worker::snapshot::PaletteChoice;

    let create = |palette| SessionCreateParams {
        environment_id: kr_protocol::ids::EnvironmentId::new(kr_ipc::new_uuid()),
        presentation: Presentation::Invisible,
        shell: Nullable::null(),
        shell_mode: ShellMode::NativeCompat,
        cwd: Nullable::null(),
        dimensions: Nullable::null(),
        worker_profile: WorkerProfile::HeadlessUser,
        environment_snapshot: Vec::<EnvironmentVariable>::new(),
        palette: Nullable(palette),
        launch_profile: kr_protocol::session::LaunchProfile::default(),
        terminal: Nullable::null(),
    };

    for (request, expected) in [
        (None, kr_term::palette::PaletteSource::ProfileDefault),
        (
            Some(PaletteRequest::Preset(PalettePreset::Light)),
            kr_term::palette::PaletteSource::LightPreset,
        ),
        (
            Some(PaletteRequest::Preset(PalettePreset::Dark)),
            kr_term::palette::PaletteSource::DarkPreset,
        ),
        (
            Some(PaletteRequest::Probe(ProbedPalette {
                foreground: WireRgb {
                    red: 0xd0,
                    green: 0xd4,
                    blue: 0xd8,
                },
                background: WireRgb {
                    red: 0x10,
                    green: 0x12,
                    blue: 0x18,
                },
            })),
            kr_term::palette::PaletteSource::ClientPreference,
        ),
    ] {
        let host = kr_ipc::testing::TempHost::create();
        let config = configuration(&host, "sleep 30");
        // Exactly what the worker process does with the specification the controller sent it.
        let choice = PaletteChoice::from_request(create(request).palette.0);
        let runtime = kr_worker::runtime::start_or_record(
            config,
            kr_protocol::session::SessionEnvironmentSources {
                path: kr_protocol::session::EnvironmentSource::Unset,
                locale: kr_protocol::session::EnvironmentSource::Unset,
                cwd: kr_protocol::session::WorkingDirectorySource::WorkerDefault,
            },
            choice,
            kr_protocol::worker::PrivacyLaunch {
                generation: kr_protocol::scalars::U64::ZERO,
                enabled: false,
            },
            kr_worker::session::StartTerms::default(),
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("the session launches");
        assert_eq!(
            runtime.session().palette_source(),
            expected,
            "the form the create request named is what the launched session records"
        );
        let (_, gate) = runtime.close(ClosureReason::CloseRequested);
        gate.release();
        let _ = closure_record(&runtime, "the session closes").await;
    }
}

/// A script that leaves `marker` behind when it runs, written for the POSIX shell a session is given
/// on every machine this suite runs on.
///
/// The shell's own redirection makes the file, so no utility has to be on its path.
fn leaves_mark(marker: &std::path::Path) -> String {
    format!(": > {}", kr_worker::testing::shell_quoted(marker))
}

/// A start that was refused created no process, and so left no mark.
///
/// What decides it is whether the session's terminal was handed to a start, which is settled by
/// the time the refusal returns. The mark is what a process would have left, and is not what
/// decides: the file is read at that instant, a process created a moment before has almost never
/// written it yet, and the look would pass whatever had happened.
fn assert_the_terminal_was_not_used(session: &Session, marker: &std::path::Path) {
    assert!(
        !session.terminal_was_used(),
        "a refused start was given the terminal"
    );
    assert!(!marker.exists(), "and so left no mark");
}

/// What a directory holds, for the message of a mark that is not where the command was to leave it.
fn names_in(directory: &std::path::Path) -> Vec<String> {
    std::fs::read_dir(directory)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default()
}

/// A session whose root is a command, opened and about to launch in `cwd` with `not_after_boot_ms`
/// as the moment after which the command does not start. The command leaves a mark if it runs.
fn command_session(
    host: &kr_ipc::testing::TempHost,
    cwd: &std::path::Path,
    not_after_boot_ms: u64,
) -> (Session, std::path::PathBuf) {
    let marker = host.root().join("the-command-ran");
    let mut config = configuration(host, &leaves_mark(&marker));
    config.shell.cwd = cwd.display().to_string();
    let mut session = Session::open(config).expect("opens");
    session.start_under(kr_worker::session::StartTerms {
        root_is_command: true,
        not_after_boot_ms: Some(not_after_boot_ms),
        expected_start: None,
    });
    (session, marker)
}

/// A command whose moment has passed by the time its process would be created does not start: the
/// session closes with the record of a launch that failed, and no process is created for it.
#[tokio::test(flavor = "multi_thread")]
async fn a_command_does_not_start_after_the_moment_it_was_accepted_for() {
    let host = kr_ipc::testing::TempHost::create();
    let (mut session, marker) = command_session(&host, host.root(), 0);
    let error = session.launch().expect_err("the command does not start");
    assert_eq!(
        error.code(),
        kr_protocol::error::ErrorCode::PermissionDenied
    );
    assert_eq!(
        session
            .closure()
            .expect("a refused start leaves its record")
            .reason,
        ClosureReason::RootLaunchFailed
    );
    assert_the_terminal_was_not_used(&session, &marker);
}

/// A shell a workflow named is held to the moment the daemon accepted its start for, as a command
/// is: past it, no process is created and the session closes with the record of a launch that
/// failed. The control is the same shell before its moment, which starts and is not a command's
/// session.
#[tokio::test(flavor = "multi_thread")]
async fn a_shell_a_workflow_named_does_not_start_after_the_moment_it_was_accepted_for() {
    for (not_after_boot_ms, starts) in [(0, false), (u64::MAX, true)] {
        let host = kr_ipc::testing::TempHost::create();
        let marker = host.root().join("the-shell-ran");
        let config = configuration(&host, &format!("{}; sleep 30", leaves_mark(&marker)));
        let mut session = Session::open(config).expect("opens");
        session.start_under(kr_worker::session::StartTerms {
            root_is_command: false,
            not_after_boot_ms: Some(not_after_boot_ms),
            expected_start: None,
        });
        if starts {
            session.launch().expect("the shell starts");
            assert_eq!(session.summary().root, None, "its root is a shell");
            let runtime = std::sync::Arc::new(
                SessionRuntime::start(
                    session,
                    std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
                )
                .expect("starts"),
            );
            let (_, gate) = runtime.close(ClosureReason::CloseRequested);
            gate.release();
            let _ = closure_record(&runtime, "the session closes").await;
        } else {
            let error = session.launch().expect_err("the shell does not start");
            assert_eq!(
                error.code(),
                kr_protocol::error::ErrorCode::PermissionDenied
            );
            assert_eq!(
                session
                    .closure()
                    .expect("a refused start leaves its record")
                    .reason,
                ClosureReason::RootLaunchFailed
            );
            assert_the_terminal_was_not_used(&session, &marker);
        }
    }
}

/// A command whose directory is not there does not start: the shell would run it in the account's
/// home directory instead, which nobody chose.
#[tokio::test(flavor = "multi_thread")]
async fn a_command_does_not_start_in_a_directory_that_is_not_there() {
    let host = kr_ipc::testing::TempHost::create();
    let (mut session, marker) = command_session(&host, &host.root().join("not-there"), u64::MAX);
    let error = session.launch().expect_err("the command does not start");
    assert_eq!(error.code(), kr_protocol::error::ErrorCode::InvalidArgument);
    assert!(
        session.closure().is_some(),
        "a refused start leaves its record"
    );
    assert_the_terminal_was_not_used(&session, &marker);
}

/// The control of the two above: the same command, before its moment and in a directory that is
/// there, runs, and its session says from the first summary on that its root is a command.
#[tokio::test(flavor = "multi_thread")]
async fn a_command_starts_in_time_in_a_directory_that_is_there() {
    let host = kr_ipc::testing::TempHost::create();
    let (mut session, marker) = command_session(&host, host.root(), u64::MAX);
    session.launch().expect("the command starts");
    assert!(
        session.terminal_was_used(),
        "a start that goes ahead is given the terminal, which is what the refusals are told from"
    );
    assert_eq!(
        session.summary().root,
        Some(kr_protocol::session::SessionRoot::Command)
    );
    let runtime = std::sync::Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts"),
    );
    let record = closure_record(&runtime, "the command ends with its session").await;
    assert_eq!(record.reason, ClosureReason::RootExit);
    assert!(
        marker.exists(),
        "the command ran; the directory holds {:?}",
        names_in(host.root())
    );
}

/// A session whose start is held to the chain of its directory starts in that directory and says
/// the chain it read. The control is the first half. Once the directory is replaced by another one
/// under the same name, a session held to the chain taken before does not start: it closes with
/// the record of a launch that failed, no process is created for it, and it leaves no mark.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_session_held_to_a_chain_starts_only_in_the_directory_that_has_it() {
    let host = kr_ipc::testing::TempHost::create();
    let (work, old) = (host.root().join("work"), host.root().join("old"));
    std::fs::create_dir(&work).expect("the directory the session is to start in");
    let chain_of_what_was_opened = |path: &std::path::Path| {
        let held = kr_transfer::open_start_directory(path).expect("the directory opens");
        kr_transfer::identity_chain_from(
            kr_transfer::dir_from_descriptor(&held).expect("a copy of the handle"),
        )
        .expect("the chain reads")
    };
    let expected = chain_of_what_was_opened(&work);
    let held_to = |expected: &[kr_transfer::ObjectIdentity], marker: &std::path::Path| {
        let mut config = configuration(&host, &leaves_mark(marker));
        config.shell.cwd = work.display().to_string();
        let home = host.root().join("home");
        std::fs::create_dir_all(&home).expect("the home directory inside the host");
        config
            .shell
            .environment
            .push(("HOME".to_owned(), home.display().to_string()));
        let mut session = Session::open(config).expect("opens");
        session.start_under(kr_worker::session::StartTerms {
            expected_start: Some(expected.to_vec()),
            ..kr_worker::session::StartTerms::default()
        });
        session
    };

    let first_marker = host.root().join("the-first-ran");
    let mut session = held_to(&expected, &first_marker);
    session.launch().expect("the shell starts");
    assert_eq!(session.start_chain(), Some(expected.as_slice()));
    let runtime = std::sync::Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts"),
    );
    let record = closure_record(&runtime, "the shell ends with its session").await;
    assert_eq!(record.reason, ClosureReason::RootExit);
    assert!(first_marker.exists(), "the shell ran in the directory");

    std::fs::rename(&work, &old).expect("the directory goes");
    std::fs::create_dir(&work).expect("another directory takes its name");
    let second_marker = host.root().join("the-second-ran");
    let mut session = held_to(&expected, &second_marker);
    let error = session.launch().expect_err("the shell does not start");
    assert!(error.to_string().contains("changed"), "{error}");
    assert_eq!(
        session
            .closure()
            .expect("a refused start leaves its record")
            .reason,
        ClosureReason::RootLaunchFailed
    );
    assert_the_terminal_was_not_used(&session, &second_marker);
}

/// KR-REQ-07.15: silence is not a reason to close a session. A live session with no attachment, no
/// output and nothing asked of it is still live, and has no closure record, after the slowest sweep
/// the host makes of it: nothing closes a session for being idle unless an explicit policy says
/// so, and this host has no such policy.
#[tokio::test(flavor = "multi_thread")]
async fn a_silent_session_is_never_closed_for_its_silence() {
    let host = kr_ipc::testing::TempHost::create();
    let config = configuration(&host, "exec cat");
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");
    let runtime = std::sync::Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts"),
    );
    tokio::time::sleep(kr_worker::lifecycle::IDLE_SWEEP_INTERVAL + Duration::from_secs(5)).await;
    assert_eq!(runtime.state(), SessionState::Live);
    assert!(
        runtime.session().closure().is_none(),
        "nothing closed the session while it was idle"
    );
    let (_, gate) = runtime.close(ClosureReason::CloseRequested);
    gate.release();
    closure_record(&runtime, "the closure finishes").await;
}

/// KR-REQ-07.46: a new shell owns its terminal before it starts a child. The root shell leads a
/// session of its own, its own group is the terminal's foreground group from the moment it is
/// launched, and the first process it starts is already in that session and that group, on the
/// same controlling terminal.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_new_shell_owns_its_terminal_before_it_starts_a_child() {
    use rustix::process::{Pid, getpgid, getsid};

    let host = kr_ipc::testing::TempHost::create();
    let config = configuration(
        &host,
        "sleep 300 & printf 'kr-first-child:%s:kr-end\\n' \"$!\"; exec cat",
    );
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");
    let root = session.root_identity().expect("the root shell").pid.get();
    let foreground = session.foreground_group();
    let runtime = std::sync::Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts"),
    );
    produced(&runtime, b":kr-end\r\n").await;
    let seen = String::from_utf8_lossy(&retained(&runtime)).into_owned();
    let child: u64 = seen
        .split("kr-first-child:")
        .nth(1)
        .and_then(|rest| rest.split(':').next())
        .expect("the child's identifier was printed")
        .trim()
        .parse()
        .expect("a process identifier");
    let pid = |raw: u64| {
        Pid::from_raw(i32::try_from(raw).expect("a process identifier")).expect("a process")
    };

    assert_eq!(
        getsid(Some(pid(root))).expect("its session"),
        pid(root),
        "the root shell leads a session of its own"
    );
    assert_eq!(
        getpgid(Some(pid(root))).expect("its group"),
        pid(root),
        "and a group of its own"
    );
    assert_eq!(
        foreground,
        Some(i32::try_from(root).expect("a process identifier")),
        "its group is the terminal's foreground group from the moment it is launched"
    );
    assert_eq!(
        getsid(Some(pid(child))).expect("its session"),
        pid(root),
        "the first child is in the root shell's session"
    );
    assert_eq!(
        getpgid(Some(pid(child))).expect("its group"),
        pid(root),
        "and in the terminal's foreground group"
    );
    let terminal_of = |raw: u64| {
        let listed = std::process::Command::new("ps")
            .args(["-o", "tty=", "-p", &raw.to_string()])
            .output()
            .expect("ps runs");
        String::from_utf8_lossy(&listed.stdout).trim().to_owned()
    };
    let terminal = terminal_of(root);
    assert!(
        !terminal.is_empty() && !terminal.starts_with('?'),
        "the root shell has a controlling terminal: {terminal:?}"
    );
    assert_eq!(terminal_of(child), terminal, "the child holds the same one");

    let (_, gate) = runtime.close(ClosureReason::CloseRequested);
    gate.release();
    closure_record(&runtime, "the closure finishes").await;
}

/// KR-REQ-09.09: a session that launched its shell and cannot start its runtime ends the shell
/// before it returns the failure. The worker reports a launch that failed to the daemon, which
/// records it and tells a repeat of the create that the launch failed; a shell left running would
/// make that false.
///
/// The terminal's writer is taken once, so a runtime started after something else took it cannot
/// take it, which is how a session ends up launched and unable to start.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_session_that_launched_its_shell_and_cannot_start_ends_the_shell() {
    let host = kr_ipc::testing::TempHost::create();
    let mut session = Session::open(configuration(&host, "exec sleep 60")).expect("opens");
    session.launch().expect("launches the shell");
    let shell = session.root_identity().expect("a shell is running");
    let _taken = session.input_writer().expect("takes the writer once");

    let started = SessionRuntime::start(
        session,
        std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
    );
    assert!(started.is_err(), "a runtime cannot take a writer twice");
    assert!(
        matches!(
            kr_ipc::identity::process_state(&shell),
            kr_ipc::identity::ProcessState::Ended
        ),
        "the shell the session launched is still running"
    );
}

/// KR-REQ-09.09: a worker whose launch failed waits for its root shell to end for the bound it is
/// given and no longer, and says whether the shell ended. A shell it does not see end is one it
/// does not report over, so a wait that never gave up would leave the worker without an answer to
/// give.
///
/// The shell here reads its input for ever until it is closed, so it has not ended when the bound
/// does: the case decides by what the wait returns, and a wait without a bound never returns.
#[tokio::test(flavor = "multi_thread")]
async fn a_runtime_gives_up_waiting_for_a_shell_that_is_still_running_at_the_bound() {
    let host = kr_ipc::testing::TempHost::create();
    let mut session = Session::open(configuration(&host, "exec cat")).expect("opens");
    session.launch().expect("launches");
    let runtime = std::sync::Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts"),
    );

    let ended = tokio::time::timeout(
        Duration::from_secs(60),
        runtime.root_ended_within(Duration::from_millis(100)),
    )
    .await
    .expect("the wait gave up at its bound");
    assert!(!ended, "the shell is still running");

    runtime.close(ClosureReason::CloseRequested).1.release();
    assert!(
        runtime.root_ended_within(LIVENESS_DEADLINE).await,
        "the shell ended once the session was closed"
    );
    closure_record(&runtime, "the closure finishes").await;
}

/// KR-REQ-09.09: the same for a session that has no runtime, which waits on the thread it is
/// called on. The wait is made on a thread of its own, so that a wait without a bound fails the case
/// rather than holding it.
#[tokio::test(flavor = "multi_thread")]
async fn a_session_gives_up_waiting_for_a_shell_that_is_still_running_at_the_bound() {
    let host = kr_ipc::testing::TempHost::create();
    let mut session = Session::open(configuration(&host, "exec cat")).expect("opens");
    session.launch().expect("launches");

    let (told, heard) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let ended = session.wait_root_ended_for(Duration::from_millis(100));
        let _ = told.send((session, ended));
    });
    let (mut session, ended) = heard
        .recv_timeout(Duration::from_secs(60))
        .expect("the wait gave up at its bound");
    assert!(!ended, "the shell is still running");

    assert!(
        session.end_launched_shell(LIVENESS_DEADLINE),
        "the shell ended once the session was asked to end it"
    );
}

/// What the stored record of a session says: whether it carries the line that says a program was
/// started outside the session's job.
fn stored_says_a_program_was_started(path: &std::path::Path, session_id: SessionId) -> bool {
    kr_worker::journal::Journal::open(path)
        .expect("opens the journal")
        .read_owned(session_id)
        .expect("reads the record")
        .is_some_and(|record| {
            record
                .limits
                .contains(&kr_worker::ownership::EXTERNAL_START_LIMIT.to_owned())
        })
}

/// KR-REQ-07.63: the record that says a program was started is written in order with every other
/// write of the record, and the program may exist only once it is on disk.
///
/// An older record is in flight in the thread that writes the record: it has been taken and has not
/// been written. The request that makes room for a program is asked meanwhile. It must not be
/// answered while the older record is in flight, and when it is answered the stored record carries
/// the line, which the older record, written first, must not take away: a worker that died between
/// the answer and the next write would otherwise leave a program running that no record named.
#[tokio::test(flavor = "multi_thread")]
async fn a_program_may_start_only_once_the_record_that_says_so_is_on_disk_after_every_older_write()
{
    let host = kr_ipc::testing::TempHost::create();
    let config = configuration(&host, "exec cat");
    let session_id = config.session_id;
    let journal = config.journal_path.clone().expect("a journal file");
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");
    let runtime = std::sync::Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts"),
    );
    assert!(
        !stored_says_a_program_was_started(&journal, session_id),
        "control: no program was started yet"
    );

    // An older record in flight: the thread has it and waits before it writes it. A note changes
    // what the record says, and a reading of what runs below a server hands the record over.
    let (arrived, release) = runtime
        .session()
        .hold_next_owned_write()
        .expect("the session has a thread that writes the record");
    runtime
        .session()
        .owned()
        .expect("the session owns its shell")
        .note_unestablished("an older reading of the session's processes");
    let nothing = kr_ipc::identity::current_process_start_identity().expect("a process identity");
    assert!(runtime.session().read_below_server(&nothing).is_empty());
    tokio::time::timeout(LIVENESS_DEADLINE, arrived)
        .await
        .expect("the thread comes to the record it holds")
        .expect("the thread says so");

    // The request that makes room for a program, asked while that record is in flight.
    let (answered, heard) = std::sync::mpsc::channel();
    let asking = {
        let runtime = std::sync::Arc::clone(&runtime);
        std::thread::spawn(move || {
            let outcome = runtime.session().begin_external();
            let _ = answered.send(());
            outcome
        })
    };
    let early = heard.recv_timeout(Duration::from_millis(500));
    assert!(
        early.is_err(),
        "the request was answered while an older record was still in flight, so a program could \
         have been created before the line was ordered after it"
    );

    release.send(()).expect("the thread is let go");
    heard
        .recv_timeout(LIVENESS_DEADLINE)
        .expect("the request is answered once the older record is written");
    asking
        .join()
        .expect("the request ended")
        .expect("room is made for the program");
    assert!(
        stored_says_a_program_was_started(&journal, session_id),
        "the stored record carries the line when the request is answered"
    );

    // Nothing written afterwards takes it away.
    runtime
        .session()
        .owned()
        .expect("owns")
        .note_unestablished("a later reading");
    assert!(runtime.session().read_below_server(&nothing).is_empty());
    let (_, gate) = runtime.close(ClosureReason::CloseRequested);
    gate.release();
    closure_record(&runtime, "the closure finishes").await;
    assert!(
        stored_says_a_program_was_started(&journal, session_id),
        "the line stays in the stored record after later writes and the closure"
    );
}

/// KR-REQ-07.63: the wait for the record that says a program was started is bounded (thirty
/// seconds). An older record stays in flight past the bound, so the request is refused with the
/// journal's refusal and no program is made; the line that is written once the older record is let
/// go names no program.
#[tokio::test(flavor = "multi_thread")]
async fn no_program_is_started_when_the_record_that_says_so_is_not_written_within_the_bound() {
    let host = kr_ipc::testing::TempHost::create();
    let config = configuration(&host, "exec cat");
    let session_id = config.session_id;
    let journal = config.journal_path.clone().expect("a journal file");
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");
    let runtime = std::sync::Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts"),
    );
    let (arrived, release) = runtime
        .session()
        .hold_next_owned_write()
        .expect("the session has a thread that writes the record");
    runtime
        .session()
        .owned()
        .expect("the session owns its shell")
        .note_unestablished("an older reading of the session's processes");
    let nothing = kr_ipc::identity::current_process_start_identity().expect("a process identity");
    assert!(runtime.session().read_below_server(&nothing).is_empty());
    tokio::time::timeout(LIVENESS_DEADLINE, arrived)
        .await
        .expect("the thread comes to the record it holds")
        .expect("the thread says so");

    let started = std::time::Instant::now();
    let refused = {
        let runtime = std::sync::Arc::clone(&runtime);
        std::thread::spawn(move || runtime.session().begin_external())
    }
    .join()
    .expect("the request ended")
    .expect_err("no room is made while the record is not on disk");
    let waited = started.elapsed();
    assert!(
        waited >= Duration::from_secs(29),
        "the request waited for the record up to its bound, not less: {waited:?}"
    );
    assert!(
        waited < Duration::from_secs(90),
        "the wait for the record has a bound: {waited:?}"
    );
    assert_eq!(
        refused.to_protocol_error().code,
        kr_protocol::error::ErrorCode::StorageUnavailable,
        "the refusal says the journal could not take the record: {refused:?}"
    );

    // The thread writes the older record it holds, with no line, and then the record that carries
    // it; the closure hands its own record to the thread and does not wait for it, so the line is
    // waited for before the session is closed.
    release.send(()).expect("the thread is let go");
    until(
        "the late write to leave the line in the stored record",
        || stored_says_a_program_was_started(&journal, session_id).then_some(()),
    )
    .await;
    let (_, gate) = runtime.close(ClosureReason::CloseRequested);
    gate.release();
    closure_record(&runtime, "the closure finishes").await;
    assert!(
        stored_says_a_program_was_started(&journal, session_id),
        "the line a late write leaves stays in the stored record after the closure, and it names \
         no program"
    );
}

/// KR-REQ-07.63: no room is made for a program in a session that is closing, and no line is
/// written for it: nothing the closure has begun to stop would find the program.
#[tokio::test(flavor = "multi_thread")]
async fn no_program_is_started_for_a_session_that_is_closing() {
    let host = kr_ipc::testing::TempHost::create();
    let config = configuration(&host, "exec cat");
    let session_id = config.session_id;
    let journal = config.journal_path.clone().expect("a journal file");
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");
    let runtime = std::sync::Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts"),
    );
    let (first, gate) = runtime.close(ClosureReason::CloseRequested);
    assert!(first.initiated);

    let refused = runtime
        .session()
        .begin_external()
        .expect_err("a closing session makes no room for a program");
    assert_eq!(
        refused.to_protocol_error().code,
        kr_protocol::error::ErrorCode::SessionClosed,
        "the refusal says the session is closing: {refused:?}"
    );
    gate.release();
    closure_record(&runtime, "the closure finishes").await;
    assert!(
        !stored_says_a_program_was_started(&journal, session_id),
        "no line was written for a program that was refused"
    );
}

/// The files of the journal at `path`: the main file, and its `-wal` and `-shm` where they stand,
/// each with the name it is moved to under `extension`.
///
/// A connection that holds the journal open keeps the files it has, so moving all of them takes
/// the journal from its path whole, and nothing of it is left there for another journal to meet.
#[cfg(unix)]
fn journal_files(
    path: &std::path::Path,
    extension: &str,
) -> Vec<(std::path::PathBuf, std::path::PathBuf)> {
    ["", "-wal", "-shm"]
        .into_iter()
        .map(|suffix| {
            (
                std::path::PathBuf::from(format!("{}{suffix}", path.display())),
                path.with_extension(format!("{extension}{suffix}")),
            )
        })
        .filter(|(source, _)| source.exists())
        .collect()
}

/// The closure record of a session says whether the journal holds it. The session's own connection
/// goes on writing to the file it opened after that file has left the path, so the write of the
/// closure succeeds and holds nothing a reader of the path will find: the closure must say
/// `volatile`, as the session's durability answer does for the same journal.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_session_whose_journal_has_gone_from_its_path_closes_as_volatile() {
    let host = kr_ipc::testing::TempHost::create();
    let config = configuration(&host, "exec cat");
    let journal = config.journal_path.clone().expect("a journal file");
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");
    let runtime = std::sync::Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts"),
    );

    for (source, target) in journal_files(&journal, "gone") {
        std::fs::rename(source, target).expect("the journal goes from its path");
    }
    assert!(!journal.exists(), "the journal is still at its path");
    let (_, gate) = runtime.close(ClosureReason::CloseRequested);
    gate.release();
    let record = closure_record(&runtime, "the closure finishes").await;
    assert_eq!(
        record.durability,
        kr_protocol::session::Durability::Volatile,
        "the closure claims a record in a journal that is not at its path"
    );
    assert!(
        runtime.session().journal_failure().is_some(),
        "the session's durability answer still says its journal is whole"
    );
}

/// A started session whose thread that writes the record of what it owns refuses every write, with
/// the journal still where the session made it.
///
/// What the thread reads after a refusal is whether the path still names the session's journal, so
/// a case can take the journal from its path and have the thread find it gone, with no write to
/// the disk and no stall of the disk. Returns the runtime and the journal's path.
#[cfg(unix)]
fn started_with_refused_record_writes(
    host: &kr_ipc::testing::TempHost,
) -> (std::sync::Arc<SessionRuntime>, std::path::PathBuf) {
    let config = configuration(host, "exec cat");
    let journal = config.journal_path.clone().expect("a journal file");
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");
    let runtime = std::sync::Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts"),
    );
    runtime.session().refuse_owned_writes();
    (runtime, journal)
}

/// The words of the session's journal failure, when it has one.
#[cfg(unix)]
fn says_the_journal_is_unavailable(runtime: &SessionRuntime) -> bool {
    runtime
        .session()
        .journal_failure()
        .is_some_and(|words| words.starts_with("the session journal is unavailable"))
}

/// The thread that writes the record of what the session owns hands the loss of the session's
/// journal to the session: the health the session reads is the one the thread notes, and the
/// session clears it by its own recovery once the journal is back.
///
/// The journal goes while the thread has a record it cannot write. The session's own recovery
/// leaves the fault while the journal is gone, though its connection still answers. The thread is
/// held at the start of its next try while the journal returns and the session recovers, so no try
/// of the thread comes between the two.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_journal_the_record_thread_finds_gone_turns_the_sessions_answer_until_it_is_back() {
    let host = kr_ipc::testing::TempHost::create();
    let (runtime, journal) = started_with_refused_record_writes(&host);
    assert!(
        runtime.session().journal_failure().is_none(),
        "a journal in its place was reported lost"
    );

    let files = journal_files(&journal, "gone");
    for (source, target) in &files {
        std::fs::rename(source, target).expect("the journal goes from its path");
    }
    runtime
        .session()
        .begin_external()
        .expect_err("a record that no journal took is not on disk");
    assert!(
        says_the_journal_is_unavailable(&runtime),
        "the session does not say its journal is gone: {:?}",
        runtime.session().journal_failure()
    );
    assert!(
        runtime.session().recover_journal().is_none(),
        "the session recovered a journal that is not at its path"
    );
    assert!(
        runtime.session().journal_failure().is_some(),
        "the fault of a journal that is gone was cleared"
    );

    let (arrived, release) = runtime
        .session()
        .hold_next_owned_write()
        .expect("the session has a thread that writes the record");
    tokio::time::timeout(LIVENESS_DEADLINE, arrived)
        .await
        .expect("the thread comes to its next try")
        .expect("the thread says so");
    for (source, target) in files {
        std::fs::rename(target, source).expect("the journal comes back");
    }
    assert!(
        runtime.session().recover_journal().is_some(),
        "the journal is back and the session did not recover"
    );
    assert!(
        runtime.session().journal_failure().is_none(),
        "the journal is back and the session still says it is gone"
    );

    // The thread's next try finds the journal in its place and says nothing.
    release.send(()).expect("the thread is let go");
    let (arrived, release) = runtime
        .session()
        .hold_next_owned_write()
        .expect("the session has a thread that writes the record");
    tokio::time::timeout(LIVENESS_DEADLINE, arrived)
        .await
        .expect("the thread comes to its try after that")
        .expect("the thread says so");
    assert!(
        runtime.session().journal_failure().is_none(),
        "the thread reported a journal that is in its place"
    );
    release.send(()).expect("the thread is let go");

    let (_, gate) = runtime.close(ClosureReason::CloseRequested);
    gate.release();
    closure_record(&runtime, "the closure finishes").await;
}

/// The thread holds the path to the file the session made, not to a name: another journal at the
/// same path is not the session's, and the thread says the session's is lost. A thread that was
/// given no file would find a journal in place and treat the refusal as a busy one.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_journal_replaced_by_another_file_is_found_gone_by_the_record_thread() {
    let host = kr_ipc::testing::TempHost::create();
    let (runtime, journal) = started_with_refused_record_writes(&host);
    let other = journal.with_extension("other");
    drop(kr_worker::journal::Journal::open(&other).expect("another journal"));

    let files = journal_files(&journal, "saved");
    for (source, target) in &files {
        std::fs::rename(source, target).expect("the journal goes from its path");
    }
    std::fs::rename(&other, &journal).expect("the other journal takes its place");
    runtime
        .session()
        .begin_external()
        .expect_err("a record that no journal of the session's took is not on disk");
    assert!(
        says_the_journal_is_unavailable(&runtime),
        "the session does not say its journal is gone: {:?}",
        runtime.session().journal_failure()
    );

    std::fs::rename(&journal, &other).expect("the other journal goes");
    for (source, target) in files {
        std::fs::rename(target, source).expect("the journal comes back");
    }
    let (_, gate) = runtime.close(ClosureReason::CloseRequested);
    gate.release();
    closure_record(&runtime, "the closure finishes").await;
}

/// What a start of the root shell waits for before it is asked whether it may go ahead. Apple
/// only: the start lock is a real lock there, and a unit value on Linux.
#[cfg(target_vendor = "apple")]
mod admission_during_contention {
    use std::time::{Duration, Instant};

    use kr_protocol::session::Dimensions;
    use kr_worker::error::WorkerError;
    use kr_worker::pty::{Pty, RootShell};
    use kr_worker::testing::{StartLockHold, start_lock_busy};

    use super::leaves_mark;

    /// How long a case waits for something that has to happen before it says it did not.
    const CASE_WAIT: Duration = Duration::from_secs(30);

    /// How long a root shell that an unexpected success returned is given to be gone.
    const GUARD_WAIT: Duration = Duration::from_secs(5);

    /// How long the thread of the case that lets the lock go waits for the start to be seen
    /// waiting.
    const RELEASE_MAX: Duration = Duration::from_secs(3);

    /// Waits until `condition` holds, and says by `what` that it did not within `bound`.
    fn until(mut condition: impl FnMut() -> bool, bound: Duration, what: &str) {
        let end = Instant::now() + bound;
        while !condition() {
            assert!(Instant::now() < end, "{what}: not so after {bound:?}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The root shells a case was handed, which it ends by their child handle however it ends.
    #[derive(Default)]
    struct Shells(Vec<RootShell>);

    impl Drop for Shells {
        fn drop(&mut self) {
            for shell in &mut self.0 {
                let _ = shell.force_stop();
                let end = Instant::now() + GUARD_WAIT;
                while matches!(shell.try_wait(), Ok(None)) && Instant::now() < end {
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
        }
    }

    /// A command that leaves a mark when it runs and ends at once.
    fn marking(
        host: &kr_ipc::testing::TempHost,
        marker: &std::path::Path,
    ) -> kr_worker::pty::ShellCommand {
        let mut command = kr_worker::testing::posix_script(&leaves_mark(marker));
        command.cwd = host.root().display().to_string();
        command
    }

    /// KR-REQ-11.26: a start that waits for the start lock is asked whether it may go ahead after
    /// the wait and not before it: where the moment it was accepted for passes while another thread
    /// holds the lock, the start is refused for that moment, and its command never ran.
    ///
    /// A start with its moment still ahead goes through first, so that a start that never runs does
    /// not pass for one that is refused.
    #[test]
    fn kr_req_11_26_a_start_that_waited_for_the_lock_is_admitted_after_the_wait() {
        let host = kr_ipc::testing::TempHost::create();
        let mut shells = Shells::default();

        let ran = host.root().join("the-first-command-ran");
        let mut pty = Pty::open(Dimensions::new(80, 24)).expect("a terminal");
        shells.0.push(
            pty.launch(&marking(&host, &ran), |_| Ok(()))
                .expect("a start with nothing in its way goes through"),
        );
        until(|| ran.exists(), CASE_WAIT, "the first command ran");

        let marker = host.root().join("the-command-ran");
        let mut pty = Pty::open(Dimensions::new(80, 24)).expect("a terminal");
        let command = marking(&host, &marker);
        let hold = StartLockHold::take();
        until(
            || hold.taken(),
            CASE_WAIT,
            "another thread holds the start lock",
        );
        let moment = Instant::now() + Duration::from_millis(300);
        let busy_before = start_lock_busy();
        // A plain thread lets the lock go once the moment has passed and the start is seen waiting:
        // before the case's own bound for it, and long before the lock's.
        let letting_go = std::thread::spawn(move || {
            let end = Instant::now() + RELEASE_MAX;
            while Instant::now() < end
                && (Instant::now() < moment || start_lock_busy() == busy_before)
            {
                std::thread::sleep(Duration::from_millis(5));
            }
            hold.release();
        });
        let answer = pty.launch(&command, |_| {
            if Instant::now() >= moment {
                Err(WorkerError::PermissionDenied {
                    detail: "the moment this start was accepted for passed before its process \
                             could be created"
                        .to_owned(),
                })
            } else {
                Ok(())
            }
        });
        letting_go.join().expect("the thread that lets the lock go");
        let refused = match answer {
            Ok(shell) => {
                shells.0.push(shell);
                panic!("a start whose moment passed while it waited for the lock went ahead");
            }
            Err(error) => error,
        };
        assert_eq!(
            refused.code(),
            kr_protocol::error::ErrorCode::PermissionDenied,
            "the start was refused for another reason: {refused:?}"
        );
        assert!(
            !marker.exists(),
            "the command ran though its moment had passed"
        );
    }
}
