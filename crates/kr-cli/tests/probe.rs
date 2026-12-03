//! The bounded capability probe, in a real terminal.
//!
//! Section 8 makes the probe a small, bounded, synchronous conversation with the terminal a person
//! is sitting in front of, and it happens once, before the application receives any input. Four
//! properties of it can only be checked with a real terminal on the other end, and they are what
//! these tests are:
//!
//! * the exchange ends with the device-attributes terminator, after every question it asked;
//! * the terminal's replies never enter the application's input, and what the person typed while
//!   the host was asking does;
//! * a terminal that does not finish the exchange fails that attach attempt, with its own modes put
//!   back, rather than timing out into live forwarding on a stream a late reply could still reach;
//! * `--no-probe` asks the terminal nothing at all.

#![cfg(unix)]

use std::io::Read;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use kr_ipc::endpoint::Listener;
use kr_ipc::verify::WorkerIdentity;
use kr_protocol::hello::PROTOCOL_VERSION;
use kr_protocol::identity::{DesktopBinding, WorkerProfile};
use kr_protocol::ids::{BuildId, ControllerGeneration, SessionEpoch, SessionId};
use kr_protocol::scalars::TimestampMs;
use kr_protocol::session::{Dimensions, DisplayNumber, ShellMode};
use kr_protocol::worker::WorkerDescriptor;
use kr_worker::pty::ShellCommand;
use kr_worker::runtime::SessionRuntime;
use kr_worker::service::{ServiceBinding, WorkerService};
use kr_worker::session::{Session, SessionConfig};
use portable_pty::{CommandBuilder, PtySize, native_pty_system};

mod support;

use support::kr;
use support::terminal::{self, Answering, Collected, Keys};

/// A session this test hosts, with its descriptor published where `kr` will find it.
struct Hosted {
    display: DisplayNumber,
    runtime: Arc<SessionRuntime>,
    _service: Arc<WorkerService>,
    _serving: kr_ipc::testing::Serving,
    // Declared last: the directory is removed after every field above has let go of its files.
    temp: kr_ipc::testing::TempHost,
}

async fn hosted(script: &str) -> Hosted {
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    let environment_id = temp.environment_id();
    let session_id = SessionId::new(kr_ipc::new_uuid());
    let display = DisplayNumber::new(1);
    let boot = kr_ipc::identity::boot_identity().expect("a boot identity");
    let process = kr_ipc::identity::current_process_start_identity().expect("a process identity");
    let identity = Arc::new(
        WorkerIdentity::generate(
            session_id,
            SessionEpoch::V1,
            boot.clone(),
            process.clone(),
            PROTOCOL_VERSION,
        )
        .expect("a session key"),
    );
    let store =
        kr_crypto::store::open_store_in(&environment.secrets_dir()).expect("a secret store");
    let controller =
        kr_ipc::verify::ControllerIdentity::initialise(store.store.as_ref(), environment_id)
            .expect("a controller identity");

    let config = SessionConfig {
        session_id,
        session_epoch: SessionEpoch::V1,
        environment_id,
        display_number: display,
        shell: ShellCommand {
            program: "/bin/sh".to_owned(),
            arguments: vec!["-c".to_owned(), script.to_owned()],
            cwd: "/".to_owned(),
            expected_start: None,
            environment: vec![
                ("PATH".to_owned(), "/usr/bin:/bin".to_owned()),
                ("PS1".to_owned(), String::new()),
            ],
        },
        shell_mode: ShellMode::NativeCompat,
        worker_profile: WorkerProfile::HeadlessUser,
        desktop: DesktopBinding::none(),
        dimensions: Dimensions::new(80, 24),
        journal_path: Some(environment.journal_database(session_id)),
        spool_directory: Some(environment.session_spool(session_id)),
        worker_endpoint: None,
        send_queue_bytes: 1024 * 1024,
        resident_bytes: 256 * 1024,
        time: kr_worker::action::time::TimeSources::system(),
        launch_profile: kr_protocol::session::LaunchProfile::default(),
    };
    let mut session = Session::open(config).expect("opens the session");
    session.launch().expect("launches the shell");
    let runtime = Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts the runtime"),
    );

    let endpoint = environment.worker_endpoint(display).expect("an endpoint");
    let listener = Listener::bind(&endpoint).expect("binds the endpoint");
    let service = Arc::new(
        WorkerService::new(
            Arc::clone(&runtime),
            Arc::clone(&identity),
            endpoint.clone(),
            ServiceBinding {
                environment_id,
                boot_identity: boot.clone(),
                controller_public_key: *controller.public_key(),
                controller_generation: ControllerGeneration::new(1),
                build_id: BuildId::new("kr-test/0").expect("a build identifier"),
                journal_path: None,
            },
        )
        .expect("a worker service"),
    );
    let serving = kr_ipc::testing::Serving::spawn(Arc::clone(&service).serve(listener));

    let descriptor = WorkerDescriptor {
        session_id,
        session_epoch: SessionEpoch::V1,
        environment_id,
        display_number: display,
        boot_identity: boot,
        process_start_identity: process,
        protocol_version: PROTOCOL_VERSION,
        endpoint: endpoint.as_text(),
        worker_public_key: *identity.public_key(),
        worker_profile: WorkerProfile::HeadlessUser,
        published_at_ms: TimestampMs::new(0),
    };
    kr_ipc::descriptor::publish(&environment, &descriptor).expect("publishes the descriptor");

    let _ = descriptor;
    Hosted {
        temp,
        display,
        runtime,
        _service: service,
        _serving: serving,
    }
}

/// Runs a shell on the terminal, with `kr` inside it.
///
/// The shell is the session leader, which is how a person's terminal actually works: `kr attach`
/// is a command *inside* a session, not the session itself. It matters here because killing a
/// session leader makes the operating system revoke the terminal from every process that holds it,
/// and a test that killed one would be testing a condition the command is never in.
fn shell_running(hosted: &Hosted, command_line: &str) -> CommandBuilder {
    shell_over(
        hosted.temp.paths().runtime_root(),
        hosted.temp.paths().state_root(),
        command_line,
    )
}

/// As [`shell_running`], over roots that need not exist.
fn shell_over(runtime_root: &Path, state_root: &Path, command_line: &str) -> CommandBuilder {
    let mut builder = CommandBuilder::new("/bin/sh");
    builder.arg("-c");
    builder.arg(command_line);
    builder.env_clear();
    builder.env("PATH", "/usr/bin:/bin");
    builder.env("TERM", "xterm-256color");
    builder.env("KR_RUNTIME_DIR", runtime_root.display().to_string());
    builder.env("KR_STATE_DIR", state_root.display().to_string());
    builder.cwd("/");
    builder
}

/// Returns the descriptor the terminal's state is read through.
///
/// A pseudo-terminal pair shares one line discipline, so the master answers for the state the
/// attached command set on the slave. It is the end this test holds open.
fn terminal_fd(pty: &portable_pty::PtyPair) -> std::os::fd::BorrowedFd<'_> {
    let raw = pty
        .master
        .as_raw_fd()
        .expect("the terminal has a descriptor");
    // The descriptor belongs to the terminal pair, which outlives every use of this borrow in
    // these tests.
    #[expect(
        unsafe_code,
        reason = "borrowing a descriptor the caller owns has no safe form"
    )]
    unsafe {
        std::os::fd::BorrowedFd::borrow_raw(raw)
    }
}

/// Everything the terminal has produced, collected by a thread that never blocks the test.
///
/// A blocking read with nothing to read outlasts any deadline the caller sets, so the reading
/// happens somewhere else and the test only ever looks at what has arrived.
#[derive(Clone)]
struct TerminalOutput {
    seen: Collected,
}

impl TerminalOutput {
    /// Starts reading the terminal, and returns once the thread that reads it is running.
    ///
    /// It is called, and the replies the terminal owes are registered, before the command that
    /// writes to the terminal is started: the command asks the terminal what it is and gives up on
    /// an answer after one second, and a thread started after it can be scheduled later than that.
    fn collect(reader: Box<dyn Read + Send>) -> Self {
        Self {
            seen: terminal::collect(reader),
        }
    }

    /// Types `reply` the moment `question` has arrived in what the terminal is sent.
    fn reply_to(&self, question: &'static [u8], reply: &[u8], keys: &Keys) -> Answering {
        terminal::reply_to(&self.seen, 0, question, 1, reply, keys)
    }

    /// Waits for the marker to appear, or for the deadline to pass.
    fn wait_for(&self, marker: &[u8], within: Duration) -> bool {
        let deadline = Instant::now() + within;
        while Instant::now() < deadline {
            if self.contains(marker) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        self.contains(marker)
    }

    fn contains(&self, marker: &[u8]) -> bool {
        contains(&self.snapshot(), marker)
    }

    /// Everything the terminal has been sent so far.
    fn snapshot(&self) -> Vec<u8> {
        terminal::bytes(&self.seen)
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.snapshot()).into_owned()
    }
}

/// Every capability query the command could write, whichever profile a terminal declares.
///
/// The set it actually writes follows the profile, because section 8 requires every question asked
/// to be answered: a terminal calling itself `xterm-256color` is asked for no capability beyond the
/// terminator. These are all of them, so a test can prove that a question was *not* asked.
const QUERIES: &[&[u8]] = &[
    b"\x1b[>0q",
    b"\x1b]10;?",
    b"\x1b]11;?",
    b"\x1b[?u",
    b"\x1b[?4m",
    b"\x1b[?2026$p",
    b"\x1b[c",
];

/// The mode reports, which are asked of a terminal declaring one of xterm's names.
///
/// They are not capability questions. Each is the state of a mode this attachment is about to
/// change, every one has a documented default, and a terminal that does not answer is restored to
/// that default rather than refused.
const MODE_QUERIES: &[&[u8]] = &[
    b"\x1b[?25$p",
    b"\x1b[?1000$p",
    b"\x1b[?1002$p",
    b"\x1b[?1003$p",
    b"\x1b[?1006$p",
    b"\x1b[?2004$p",
];

/// The one query a terminal that promises nothing beyond the terminator is asked.
const TERMINATOR: &[u8] = b"\x1b[c";

/// Reads everything the session's application actually received.
fn application_saw(runtime: &SessionRuntime) -> Vec<u8> {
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

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

/// Where each query appears in what the terminal was sent, or `None` for one that never arrived.
fn offset_of(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// A shell that echoes its input, so what the application received is visible from outside.
const ECHOES_ITS_INPUT: &str = "stty raw -echo; printf 'kr-ready.'; exec cat";

/// KR-REQ-08.42 and KR-ACC-025: the exchange ends with the terminator, and no reply reaches the
/// application.
/// KR-REQ-08.14: the attach asks only the questions its terminal's profile qualifies, before any
/// input is forwarded, and the terminal's replies never enter the application's input.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_exchange_ends_with_the_terminator_and_no_reply_reaches_the_application() {
    let hosted = hosted(ECHOES_ITS_INPUT).await;
    let pty = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("opens a terminal");
    let display = hosted.display.get().to_string();
    let output = TerminalOutput::collect(pty.master.try_clone_reader().expect("a reader"));
    let keys = terminal::keys(pty.master.take_writer().expect("a writer"));
    // The terminal answers every question, and the person types through the middle of it. The
    // answer is typed the moment the question that ends the exchange has arrived: the exchange has
    // one second in all, and the questions asked are read from what was sent by then.
    let answering = output.reply_to(
        b"\x1b[c",
        b"\x1b[?5u\x1b]10;rgb:ff/ff/ff\x1b\\typed-during\x1b[>4;2m\x1b[?62;22c",
        &keys,
    );
    let mut shell = pty
        .slave
        .spawn_command(shell_running(
            &hosted,
            &format!(
                "{} attach {display}; printf 'attach-finished-%s\n' \"$?\"",
                kr().display()
            ),
        ))
        .expect("starts the shell");
    assert!(
        answering.typed_within(Duration::from_secs(30)),
        "the command asked the terminal what it is: {}",
        output.text().escape_debug()
    );
    let asked = output.snapshot();
    // This terminal declares itself `xterm-256color`, which promises an answer to the terminator
    // and to nothing else. Section 8 requires every question asked to be answered, so every other
    // question is one this command may not ask: it is not asked, rather than asked and forgiven.
    let terminator = offset_of(&asked, TERMINATOR).unwrap_or_else(|| {
        panic!(
            "the command asked for the device attributes: {}",
            String::from_utf8_lossy(&asked).escape_debug()
        )
    });
    for query in QUERIES {
        if *query == TERMINATOR {
            continue;
        }
        assert!(
            offset_of(&asked, query).is_none(),
            "no capability was asked of a terminal that promises none: {:?} in {}",
            String::from_utf8_lossy(query),
            String::from_utf8_lossy(&asked).escape_debug()
        );
    }
    // The modes this attachment is about to change are asked about, and asked about first: what
    // comes back is what a detach puts the terminal into, and a value read after the change would
    // be the session's rather than the person's.
    for query in MODE_QUERIES {
        let at = offset_of(&asked, query).unwrap_or_else(|| {
            panic!(
                "the mode this attachment will change is read first: {:?} in {}",
                String::from_utf8_lossy(query),
                String::from_utf8_lossy(&asked).escape_debug()
            )
        });
        assert!(
            at < terminator,
            "and before the terminator, which is what proves nothing else is coming"
        );
    }

    // What the application received. The answers are not in it, and the typing is.
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut seen = Vec::new();
    while Instant::now() < deadline {
        seen = application_saw(&hosted.runtime);
        if contains(&seen, b"typed-during") {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        contains(&seen, b"typed-during"),
        "what the person typed while the host was asking reached the application: {}",
        String::from_utf8_lossy(&seen).escape_debug()
    );
    for reply in [
        &b"\x1b[?5u"[..],
        b"\x1b[>4;2m",
        b"\x1b[?62;22c",
        b"rgb:ff/ff/ff",
    ] {
        assert!(
            !contains(&seen, reply),
            "no reply entered the application's input: {:?} is in {}",
            String::from_utf8_lossy(reply),
            String::from_utf8_lossy(&seen).escape_debug()
        );
    }
    let _ = shell.kill();
    let _ = shell.wait();
}

/// KR-REQ-08.42 and KR-ACC-025: a terminal that never finishes fails the attempt, modes intact.
/// KR-REQ-08.14: the exchange is bounded and synchronous, and it never times out into forwarding.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_terminal_that_never_finishes_the_exchange_fails_the_attempt() {
    let hosted = hosted("while true; do printf 'kr-ready.'; sleep 1; done").await;
    let pty = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("opens a terminal");
    let before = rustix::termios::tcgetattr(terminal_fd(&pty)).expect("reads the terminal's modes");
    let display = hosted.display.get().to_string();
    let output = TerminalOutput::collect(pty.master.try_clone_reader().expect("a reader"));
    let mut shell = pty
        .slave
        .spawn_command(shell_running(
            &hosted,
            &format!(
                "{} attach {display}; printf 'attach-finished-%s\n' \"$?\"",
                kr().display()
            ),
        ))
        .expect("starts the shell");
    // Nothing answers. The exchange has one second, and the attempt fails rather than beginning to
    // forward on a stream that may still receive a late reply.
    let started = Instant::now();
    assert!(
        output.wait_for(b"attach-finished-", Duration::from_secs(40)),
        "the command finished: {}",
        output.text().escape_debug()
    );
    assert!(
        output.contains(b"attach-finished-6"),
        "with the terminal failure's own exit code: {}",
        output.text().escape_debug()
    );
    assert!(
        started.elapsed() < Duration::from_secs(40),
        "and it did not wait indefinitely"
    );
    // The modes it changed to read the answers are the modes it put back.
    let after = rustix::termios::tcgetattr(terminal_fd(&pty)).expect("reads the terminal's modes");
    assert_eq!(
        after.local_modes.bits(),
        before.local_modes.bits(),
        "a failed probe leaves the terminal's own modes"
    );
    assert_eq!(after.input_modes.bits(), before.input_modes.bits());
    // And nothing of the terminal's own keyboard negotiation was cleared: nothing had begun
    // forwarding, so nothing could have changed it.
    assert!(
        !output.contains(b"\x1b[>4m"),
        "an attach that failed before it forwarded leaves the keyboard protocols alone: {}",
        output.text().escape_debug()
    );
    let _ = shell.kill();
    let _ = shell.wait();
}

/// A writer that waits before it writes, as the far end of a network does: a terminal reached over
/// a connection answers a moment after it is asked, never in the microseconds the command takes to
/// reach its first wait for the answer.
#[cfg(target_os = "linux")]
struct Late<W> {
    inner: W,
    by: Duration,
}

#[cfg(target_os = "linux")]
impl<W: std::io::Write> std::io::Write for Late<W> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        std::thread::sleep(self.by);
        self.inner.write(bytes)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// Runs `start` with this thread's timer slack at `slack` and on one processor, which the process it
/// starts is given and keeps, and puts the thread's own back afterwards.
///
/// The system wakes the timers of a process it runs at background priority late, by as much as a
/// slack of this size: a sleep of a millisecond takes a second and a half. It does so when nothing
/// else wakes a timer on the processor in the meantime, and a process alone on its processor has
/// nothing else, so the process is given the last processor it may use.
#[cfg(target_os = "linux")]
fn started_with_timers_woken_late<T>(slack: Duration, start: impl FnOnce() -> T) -> T {
    let slack_before = rustix::thread::current_timer_slack().expect("reads the timer slack");
    let processors = rustix::thread::sched_getaffinity(None).expect("reads the processors");
    let last = (0..rustix::thread::CpuSet::MAX_CPU)
        .rev()
        .find(|processor| processors.is_set(*processor))
        .expect("a processor this thread may use");
    let mut alone = rustix::thread::CpuSet::new();
    alone.set(last);
    let raised = u64::try_from(slack.as_nanos()).expect("a slack that fits");
    rustix::thread::set_current_timer_slack(std::num::NonZeroU64::new(raised))
        .expect("raises the timer slack");
    rustix::thread::sched_setaffinity(None, &alone).expect("keeps the thread on one processor");
    let started = start();
    rustix::thread::sched_setaffinity(None, &processors).expect("gives the processors back");
    rustix::thread::set_current_timer_slack(std::num::NonZeroU64::new(slack_before))
        .expect("puts the timer slack back");
    started
}

/// KR-REQ-08.14: the exchange with the terminal ends when the terminal answers, and not when a
/// timer wakes. The command runs with its timers woken a second and a half late, as the system wakes
/// a process at background priority, and the terminal answers a moment after it is asked: an
/// exchange that waited by sleeping between looks would be asleep until its second was gone, and
/// fails the attempt with an answer that was there in a tenth of it. Linux only, because only
/// there can a test give a process the slack the system gives a background one.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_exchange_ends_when_the_terminal_answers_in_a_process_whose_timers_wake_late() {
    let hosted = hosted(ECHOES_ITS_INPUT).await;
    let pty = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("opens a terminal");
    let display = hosted.display.get().to_string();
    // Collected, and answered, by threads that are made with this thread's own slack, before the
    // slack is raised and before the shell that asks is started.
    let output = TerminalOutput::collect(pty.master.try_clone_reader().expect("a reader"));
    let keys = terminal::keys(Box::new(Late {
        inner: pty.master.take_writer().expect("a writer"),
        by: Duration::from_millis(100),
    }));
    let answering = output.reply_to(b"\x1b[c", b"\x1b[?5u\x1b[>4;2m\x1b[?62;22c", &keys);
    let mut shell = started_with_timers_woken_late(Duration::from_millis(1500), || {
        pty.slave
            .spawn_command(shell_running(
                &hosted,
                &format!(
                    "{} attach {display}; printf 'attach-finished-%s\n' \"$?\"",
                    kr().display()
                ),
            ))
            .expect("starts the shell")
    });
    assert!(
        answering.typed_within(Duration::from_secs(30)),
        "the command asked the terminal what it is: {}",
        output.text().escape_debug()
    );
    // The attachment began, which it does only once the exchange has ended with the answer.
    assert!(
        output.wait_for(b"kr-ready.", Duration::from_secs(30)),
        "the exchange ended with the answer and the session's screen reached the terminal: {}",
        output.text().escape_debug()
    );
    assert!(
        !output.contains(b"attach-finished-"),
        "and the command did not fail the attempt: {}",
        output.text().escape_debug()
    );
    let _ = shell.kill();
    let _ = shell.wait();
}

/// KR-REQ-08.43: `--no-probe` asks the terminal nothing at all.
/// KR-REQ-08.14: with no probe chosen, no question is sent at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_probe_asks_the_terminal_nothing() {
    let hosted = hosted("while true; do printf 'kr-ready.'; sleep 1; done").await;
    let pty = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("opens a terminal");
    let display = hosted.display.get().to_string();
    let output = TerminalOutput::collect(pty.master.try_clone_reader().expect("a reader"));
    let mut shell = pty
        .slave
        .spawn_command(shell_running(
            &hosted,
            &format!(
                "{} attach --no-probe {display}; printf 'attach-finished-%s\n' \"$?\"",
                kr().display()
            ),
        ))
        .expect("starts the shell");
    // The screen arrives: the choice is made before anything is written, so there is no handshake
    // to wait for and the attachment simply begins.
    assert!(
        output.wait_for(b"kr-ready.", Duration::from_secs(30)),
        "the session's screen reached the terminal: {}",
        output.text().escape_debug()
    );
    for query in QUERIES.iter().chain(MODE_QUERIES) {
        assert!(
            !output.contains(query),
            "no question was asked: {:?} reached the terminal in {}",
            String::from_utf8_lossy(query),
            output.text().escape_debug()
        );
    }
    let _ = TERMINATOR;
    let _ = shell.kill();
    let _ = shell.wait();
}

/// KR-REQ-07.04: when the exchange with the creating terminal fails, the create goes no further.
/// `kr new --attach` asks this terminal for its colours and gets no answer, and it fails with the
/// terminal's own exit code rather than the one a missing host gives: it stopped before asking for
/// a session at all, so no shell was started for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_create_whose_terminal_exchange_fails_asks_for_no_session() {
    // A tree of this test's own with no control daemon in it. Asking it for a session would fail
    // with the missing host's code, which is how this test tells the two failures apart.
    let hosted = hosted("while true; do printf 'kr-ready.'; sleep 1; done").await;
    let pty = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("opens a terminal");
    let output = TerminalOutput::collect(pty.master.try_clone_reader().expect("a reader"));
    let mut shell = pty
        .slave
        .spawn_command(shell_running(
            &hosted,
            &format!(
                "{} new --attach --palette probe; printf 'create-finished-%s\\n' \"$?\"",
                kr().display()
            ),
        ))
        .expect("starts the shell");
    assert!(
        output.wait_for(b"create-finished-", Duration::from_secs(40)),
        "the command finished: {}",
        output.text().escape_debug()
    );
    assert!(
        output.contains(b"create-finished-6"),
        "with the terminal failure's own exit code, before any session was asked for: {}",
        output.text().escape_debug()
    );
    let _ = shell.kill();
    let _ = shell.wait();
}

/// The permission bits a directory carries.
fn mode_of(directory: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;

    std::fs::metadata(directory)
        .unwrap_or_else(|error| panic!("{}: {error}", directory.display()))
        .permissions()
        .mode()
        & 0o777
}

/// Runs `kr new --attach --palette probe` on a terminal that answers nothing, under the mask a
/// login starts with and over the given roots, and returns once it has failed. The probe writes
/// its record of the unanswered question before it asks, in the runtime root.
async fn unanswered_probe(runtime: &Path, state: &Path) {
    let pty = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("opens a terminal");
    let output = TerminalOutput::collect(pty.master.try_clone_reader().expect("a reader"));
    let mut shell = pty
        .slave
        .spawn_command(shell_over(
            runtime,
            state,
            &format!(
                "umask 022; {} new --attach --palette probe; printf 'create-finished-%s\\n' \"$?\"",
                kr().display()
            ),
        ))
        .expect("starts the shell");
    assert!(
        output.wait_for(b"create-finished-", Duration::from_secs(40)),
        "the command finished: {}",
        output.text().escape_debug()
    );
    let _ = shell.kill();
    let _ = shell.wait();
}

/// How many records of an unanswered question a runtime root holds.
fn records_in(probes: &Path) -> usize {
    std::fs::read_dir(probes)
        .unwrap_or_else(|error| panic!("the probe's records are in {}: {error}", probes.display()))
        .count()
}

/// KR-REQ-24.26: the first command of a fresh install that asks the terminal what it can do, run
/// under the mask a login starts with, leaves the runtime root and the record of the question
/// owner-only. The probe is the first thing to make the runtime root, and a root left open would
/// refuse the start that follows.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_probe_on_a_fresh_install_leaves_the_runtime_root_owner_only() {
    let base = kr_ipc::testing::PrivateTempDir::create();
    let above = base.path().join("fresh");
    let runtime = above.join("runtime");
    unanswered_probe(&runtime, &base.path().join("state")).await;

    let probes = runtime.join("probes");
    assert_eq!(
        records_in(&probes),
        1,
        "the question that went unanswered is recorded"
    );
    for made in [&above, &runtime, &probes] {
        assert_eq!(mode_of(made), 0o700, "{}", made.display());
    }
}

/// KR-REQ-24.26: the directory of the records that an earlier release made with the umask's mode,
/// inside a runtime root that was always owner-only, is used as it is: a probe still records the
/// question it asks, and the directory is not refused for its mode.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_probe_over_a_records_directory_an_earlier_release_left_open_still_records() {
    use std::os::unix::fs::PermissionsExt as _;

    let base = kr_ipc::testing::PrivateTempDir::create();
    let runtime = base.path().join("runtime");
    let probes = runtime.join("probes");
    kr_ipc::paths::create_private_tree(&runtime, &runtime).expect("an owner-only runtime root");
    std::fs::create_dir(&probes).expect("the records' directory");
    std::fs::set_permissions(&probes, std::fs::Permissions::from_mode(0o755)).expect("opened");

    unanswered_probe(&runtime, &base.path().join("state")).await;

    assert_eq!(
        records_in(&probes),
        1,
        "the question that went unanswered is recorded"
    );
}

/// KR-REQ-24.26: a runtime root that is open to others is not written into: a probe on a terminal
/// records nothing in it, since another account could have put a link where the record goes, and
/// the root is left as it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_probe_writes_no_record_into_a_runtime_root_open_to_others() {
    use std::os::unix::fs::PermissionsExt as _;

    let base = kr_ipc::testing::PrivateTempDir::create();
    let runtime = base.path().join("runtime");
    std::fs::create_dir(&runtime).expect("a runtime root");
    std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o755)).expect("opened");

    unanswered_probe(&runtime, &base.path().join("state")).await;

    assert!(
        !runtime.join("probes").exists(),
        "nothing was made in a root that others can write to"
    );
    assert_eq!(mode_of(&runtime), 0o755, "the root is left as it was");
}
