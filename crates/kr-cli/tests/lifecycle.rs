//! A session's whole local life, driven from the command line the way a person drives it.
//!
//! Every part is a real process the operating system can see: a control daemon, the worker it
//! starts for each session, a shell in that worker's pseudo-terminal, `kr` on terminals of its own,
//! and an agent inside the session that reaches its person through the contact tools. Each step is
//! checked twice: in what the product reports, and in what the operating system shows about the
//! processes involved.
//!
//! The first test is the whole path. `kr new` creates a session and attaches the terminal it runs
//! on. The session's shell runs a scripted agent, a small shell program standing in for a coding
//! agent, that starts `kr agent-tools --stdio` as its own child, asks one question with `ask_user`
//! and waits on it with `wait_for_answer`. A person answers from another window with
//! `kr question`, and the wait returns exactly that answer. The first terminal is detached from
//! another window while a second window watches: the session, its shell and its agent go on
//! running, and the watching window stays attached. The first terminal attaches again and is drawn
//! the screen as it is rather than the history that made it, and the session ends when its shell
//! exits. The other tests are the other ways a session ends: end of input, a crash, and `kr close`
//! with its grace period and drain. Every attachment is sent how its session closed and ends with
//! the status that implies, one attachment or two, and an attachment whose connection is lost
//! without a closure still ends as a lost connection. Nothing that ends is started again.
//!
//! The daemon runs in this test's process, as it does in the host suites, and starts each worker as
//! a detached process of its own, which is how a host without a service manager starts one. The
//! worker is the one this workspace builds. It is copied to the internal disk with the command
//! binaries, and the host's runtime and state directories, every working directory and everything
//! the agent writes are on the internal disk too. The daemon keeps its keys in the file store
//! inside the host's own tree.

#![cfg(unix)]

use std::io::{Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use kr_controller::registry::{LaunchPhase, Registry};
use kr_controller::service::{Controller, ControllerSetup};
use kr_controller::supervision::{
    DetachedSupervisor, LaunchOutcome, NoTerminal, WorkerLaunch, WorkerSupervisor,
};
use kr_crypto::store::{StoreSelection, open_store_in};
use kr_ipc::client::LocalClient;
use kr_ipc::endpoint::Listener;
use kr_ipc::identity::{ProcessState, process_start_identity, process_state};
use kr_ipc::paths::EnvironmentPaths;
use kr_ipc::testing::started_environment::StartedEnvironment;
use kr_ipc::verify::ControllerIdentity;
use kr_protocol::attachment::{
    AttachMode, AttachmentCapability, SessionAttachParams, SessionAttachResult,
};
use kr_protocol::desktop::InhibitionReason;
use kr_protocol::envelope::{ActionTarget, ControlFrame};
use kr_protocol::identity::ProcessStartIdentity;
use kr_protocol::ids::{
    ActionId, AttachmentId, BuildId, EnvironmentId, InputLeaseEpoch, InputSequence, SessionEpoch,
    SessionId,
};
use kr_protocol::input::{InputAcquireParams, InputAcquireResult, InputContent, InputWriteParams};
use kr_protocol::local::LocalClientKind;
use kr_protocol::method::Method;
use kr_protocol::recovery::{
    EventStream, EventsSnapshotParams, EventsSnapshotResult, EventsSubscribeParams, OutputEvent,
};
use kr_protocol::scalars::{CanonicalSet, Nullable};
use kr_protocol::session::{
    ClosureReason, ClosureRecord, INVISIBLE_DEFAULT_DIMENSIONS, SESSION_CLOSED_EVENT,
    SessionReadParams, SessionReadResult,
};
use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use serde_json::Value;

mod support;

use support::kr;
use support::terminal::{self, Answering};

/// The scripted agent the session's shell runs.
const SCRIPTED_AGENT: &str = include_str!("support/scripted_agent.sh");

/// A job that ignores the request to stop, says when it is asked, and counts until it is forced.
///
/// When the request reaches it, it says so on the terminal and then creates `asked`, whose time the
/// kernel sets: the request was sent no later than that, and a job that has created it has already
/// said it was asked. Each number goes to the terminal first and is then published whole to
/// `last-tick` by a rename, so every number on record is one the job had already written to the
/// terminal. The request stops the `sleep` the job is waiting in, and it starts another.
const STUBBORN_JOB: &str = r#"#!/bin/sh
trap 'printf "the job was asked to stop\n"; [ -e asked ] || : > asked' HUP TERM
printf '%s\n' "$$" > stubborn.pid
n=0
while :; do
  n=$((n + 1))
  printf 'tick-%s\n' "$n"
  printf '%s\n' "$n" > last-tick.partial && mv last-tick.partial last-tick
  sleep 0.05
done
"#;

/// The prompt every session's shell prints, which is how a test knows the shell is reading.
const PROMPT: &str = "kr-session$ ";

/// What the person answers the agent's question with.
const ANSWER: &str = "call it Kalareach one";

/// How long a wait for something that has to happen is given.
///
/// A liveness bound, not a measurement: it is there to fail when something never happens, and a
/// host that is only slow is waited for. These suites run beside others on shared machines, and one
/// that runs at background priority beside builds of its own has taken more than two minutes to
/// close a session whose shell wrote two megabytes, so the bound is long enough that only a wait
/// on something that is not coming ends by it.
const LIVENESS_DEADLINE: Duration = Duration::from_secs(600);

/// How long a real terminal application is given to open a window through the profile and for the
/// window's `kr` to have created and attached its session: a failure's bound, not a wait the case
/// depends on, and long enough for a loaded machine to start an application.
const WINDOW_DEADLINE: Duration = Duration::from_secs(240);

/// How long a command a failing test runs while it cleans up is given.
///
/// Shorter than a liveness bound, because what follows it is the forced end of whatever the test
/// knows is still running, and a daemon that no longer answers must not keep that from happening.
const CLEANUP_COMMAND_DEADLINE: Duration = Duration::from_secs(20);

/// How long the daemon's runtime is given to finish once it has been told to stop.
const DAEMON_SHUTDOWN: Duration = Duration::from_secs(10);

/// How long a command's output is waited for once the command has exited.
///
/// Its pipes close when it exits, unless something it started holds them open; this is the bound on
/// that.
const OUTPUT_HANDOVER: Duration = Duration::from_secs(5);

/// How long a closed session is watched for anything starting again.
///
/// Longer than the drain, which is the longest anything in a closure waits: a restart would follow
/// the closure, and it would follow it inside this window.
const RESTART_WATCH: Duration = Duration::from_secs(3);

/// The grace period section 7 gives an owned process between the request to stop and force.
const GRACE_PERIOD: Duration = Duration::from_secs(5);

/// How long section 7 lets output drain after the owned processes have stopped.
const DRAIN_PERIOD: Duration = Duration::from_secs(2);

/// How many closes the cases that watch a fixed number of them watch before the machine is judged
/// too busy to watch one.
///
/// Every timing check of a close is a bound read from a watch that samples the process table. A
/// watch that was not scheduled at the moment a check depends on has seen neither a pass nor a
/// failure: that close says so, and another is watched. A bound that what was seen contradicts
/// fails at once. The explicit close of `kr close` watches another for as long as the last one
/// showed nothing either way, and is ended by the liveness bound.
const CLOSE_ATTEMPTS: usize = 3;

/// How close to a moment a sample has to be to speak for it.
const RESOLUTION: Duration = Duration::from_millis(50);

/// How far past five seconds the force may come and still count as coming when the grace ended.
///
/// The worker looks for survivors every 50 ms, and the earliest the request to stop can be placed
/// is when the close was sent, before the daemon passed it on; this covers both with room to
/// spare. A grace that ran on for seconds exceeds it.
const GRACE_TOLERANCE: Duration = Duration::from_millis(500);

/// What the worker is allowed beyond the drain to be scheduled and write the closure record.
const RECORD_ALLOWANCE: Duration = Duration::from_secs(1);

/// What a terminal that implements both keyboard protocols answers `kr`'s capability queries with,
/// ending with the device attributes that close the exchange.
const PROBE_ANSWER: &[u8] = b"\x1b[?5u\x1b[>4;2m\x1b[?62;22c";

/// The status an attachment ends with when its session closed cleanly: its shell exited with
/// status 0, or somebody closed it.
const CLEAN: i32 = 0;

/// The status an attachment ends with when its session closed any other way: the general failure.
const NOT_CLEAN: i32 = 1;

/// The status an attachment ends with when its connection ended without a closure.
const CONNECTION_LOST: i32 = 3;

/// What an attachment says when its session's shell exited with `status`.
fn exited_with(status: u64) -> Vec<u8> {
    format!("the session closed: its shell exited with status {status}").into_bytes()
}

/// What an attachment says when a signal ended its session's shell, named as the record names it.
fn ended_by(signal: &str) -> Vec<u8> {
    format!("the session closed: a signal ended its shell ({signal})").into_bytes()
}

/// What an attachment says when its session was closed on request.
const CLOSED_ON_REQUEST: &[u8] = b"the session closed: it was closed on request";

/// What an attachment says when its connection ended without a closure.
const CONNECTION_ENDED: &[u8] = b"the connection to the session ended";

fn build() -> BuildId {
    BuildId::new("kr-test/0").expect("a build identifier")
}

/// The worker binary the daemons start: the one this workspace built, copied to the internal disk.
///
/// It is copied once for this whole process, into the directory the command binaries went to, and
/// run once there so the operating system's first look at a new binary happens here rather than
/// inside a create. That directory goes when this process does.
///
/// # Panics
///
/// Panics when the build has no worker. A demonstration that skipped would report a pass for a
/// path it never ran: `scripts/end-to-end.sh` builds the worker before it runs this, and a
/// workspace test run builds it with everything else.
///
/// Panics as well when the worker there is of another build: one whose version names another
/// release or another protocol version. Building this suite alone does not rebuild the worker, so
/// one an earlier build of this workspace left in the target directory would otherwise be started,
/// and every test that attaches to it would fail for a reason that has nothing to do with the test.
fn worker() -> &'static Path {
    static COPIED: OnceLock<PathBuf> = OnceLock::new();
    COPIED.get_or_init(|| {
        let mut directory = std::env::current_exe().expect("the test binary");
        directory.pop();
        if directory.file_name().is_some_and(|name| name == "deps") {
            directory.pop();
        }
        let built = directory.join("kr-worker");
        assert!(
            built.is_file(),
            "this demonstration starts a real worker process and there is none at {}; build it \
             with `cargo build -p kr-worker` or run `scripts/end-to-end.sh`, which does",
            built.display()
        );
        let copied = support::command_binaries().join("kr-worker");
        kr_ipc::testing::place_and_start_once(&built, &copied, &["--version"]);
        let mut asked = std::process::Command::new(&copied);
        asked
            .arg("--version")
            .env_clear()
            .current_dir(support::command_binaries());
        let said = output_within(asked, LIVENESS_DEADLINE)
            .unwrap_or_else(|error| panic!("kr-worker --version {error}"));
        let said = String::from_utf8_lossy(&said.stdout).trim().to_owned();
        let this = format!(
            "kr-worker {} (protocol {})",
            env!("CARGO_PKG_VERSION"),
            kr_protocol::hello::PACKAGE_VERSION
        );
        assert_eq!(
            said,
            this,
            "the kr-worker at {} is of another build: it says {said:?}, and this suite is {this:?}; \
             build the worker from this tree with `cargo build -p kr-worker` and run the suite again",
            built.display()
        );
        copied
    })
}

/// Quotes a path for the POSIX shell lines this test writes.
fn quoted(path: &Path) -> String {
    let text = path.display().to_string();
    assert!(
        !text.contains('\''),
        "a path this test quotes has no quote in it: {text}"
    );
    format!("'{text}'")
}

/// Makes a named pipe.
fn make_fifo(path: &Path) {
    let mut command = std::process::Command::new("mkfifo");
    command.arg(path).env_clear().env("PATH", "/usr/bin:/bin");
    let output = output_within(command, LIVENESS_DEADLINE)
        .unwrap_or_else(|error| panic!("mkfifo {}: {error}", path.display()));
    assert!(output.status.success(), "mkfifo {}", path.display());
}

/// Runs `command` with nothing on its input, and waits at most `within` for it to exit.
///
/// What it prints is read by threads of its own, so a command that prints more than a pipe holds
/// cannot stall. One still running at `within` is killed and collected. Once it has exited, what it
/// printed is waited for until one further deadline, [`OUTPUT_HANDOVER`] later, for both pipes
/// together; so no command here takes longer than `within` and that hand-over together.
fn output_within(
    mut command: std::process::Command,
    within: Duration,
) -> Result<std::process::Output, String> {
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|error| format!("could not start: {error}"))?;
    let stdout = read_in_the_background(child.stdout.take());
    let stderr = read_in_the_background(child.stderr.take());
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let handed_over_by = Instant::now() + OUTPUT_HANDOVER;
                let stdout =
                    stdout.recv_timeout(handed_over_by.saturating_duration_since(Instant::now()));
                let stderr =
                    stderr.recv_timeout(handed_over_by.saturating_duration_since(Instant::now()));
                return match (stdout, stderr) {
                    (Ok(stdout), Ok(stderr)) => Ok(std::process::Output {
                        status,
                        stdout,
                        stderr,
                    }),
                    _ => Err(format!(
                        "exited {status}, and something it started still held what it printed \
                         open"
                    )),
                };
            }
            Ok(None) if started.elapsed() < within => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("was still running after {within:?}, and was ended"));
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("could not be waited for: {error}"));
            }
        }
    }
}

/// Reads one of a command's output pipes to its end, and hands over what it read.
fn read_in_the_background(
    pipe: Option<impl Read + Send + 'static>,
) -> std::sync::mpsc::Receiver<Vec<u8>> {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut bytes);
        }
        let _ = sender.send(bytes);
    });
    receiver
}

/// A host of this test's own: its tree, the worker it starts, and its control daemon.
struct Host {
    /// The directory every session's shell starts in. The scripted agent and its gates are here.
    work: PathBuf,
    /// The home directory every process this test starts is given, so none of them reads the
    /// person's own.
    home: PathBuf,
    daemon: Option<Daemon>,
    /// How many workers the daemon has been asked to start, one for each create it took.
    starts: Arc<std::sync::atomic::AtomicUsize>,
    /// The file whose standing holds every start of a worker back: a case makes it to keep a create
    /// unanswered, and removes it to let the create go on.
    hold: PathBuf,
    /// Every process this test learned the identity of, so a test that fails part way can end the
    /// ones that are still running.
    started: Mutex<Vec<(ProcessStartIdentity, String)>>,
    /// Reads of the worker and the daemon over their local endpoints.
    runtime: tokio::runtime::Runtime,
    // Declared last: the directory is removed after every field above has let go of its files.
    /// The runtime and state directories, held in an option so a failed test can keep them.
    temp: Option<kr_ipc::testing::TempHost>,
}

impl Host {
    fn start() -> Self {
        // Copied and run once before anything starts, so no wait below pays for the first run of a
        // binary the operating system has not seen before.
        let worker = worker();
        let temp = kr_ipc::testing::TempHost::create();
        let root = temp.root().to_path_buf();
        let work = root.join("w");
        let home = root.join("h");
        for directory in [&work, &home] {
            std::fs::create_dir(directory).expect("a directory on the internal disk");
            std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700))
                .expect("makes it the owner's alone");
        }
        kr_ipc::testing::place_script(&work.join("agent"), SCRIPTED_AGENT);
        // The agent's tool configuration: which `kr` to start, and the host it belongs to.
        std::fs::write(
            work.join("agent.conf"),
            format!(
                "kr={}\nkr_runtime_dir={}\nkr_state_dir={}\n",
                quoted(&kr()),
                quoted(temp.paths().runtime_root()),
                quoted(temp.paths().state_root()),
            ),
        )
        .expect("writes the agent's configuration");
        kr_ipc::testing::place_script(&work.join("stubborn"), STUBBORN_JOB);
        for gate in ["go-on", "finish"] {
            make_fifo(&work.join(gate));
        }
        let starts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let hold = root.join("hold-creates");
        let daemon = Daemon::start(
            temp.root().to_path_buf(),
            temp.environment(),
            temp.environment_id(),
            worker.to_path_buf(),
            Held {
                inner: DetachedSupervisor::new(),
                starts: Arc::clone(&starts),
                hold: hold.clone(),
            },
        );
        Self {
            temp: Some(temp),
            work,
            home,
            daemon: Some(daemon),
            starts,
            hold,
            started: Mutex::new(Vec::new()),
            runtime: tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("a runtime for local reads"),
        }
    }

    fn tree(&self) -> &kr_ipc::testing::TempHost {
        self.temp.as_ref().expect("the host tree is still held")
    }

    fn root(&self) -> &Path {
        self.tree().root()
    }

    fn environment(&self) -> EnvironmentPaths {
        self.tree().environment()
    }

    /// The environment every process this test starts is given, and nothing else.
    fn variables(&self) -> Vec<(&'static str, String)> {
        vec![
            ("PATH", "/usr/bin:/bin".to_owned()),
            ("TERM", "xterm-256color".to_owned()),
            // The shell a session starts in when its command names none.
            ("SHELL", "/bin/sh".to_owned()),
            ("HOME", self.home.display().to_string()),
            (
                "KR_RUNTIME_DIR",
                self.tree().paths().runtime_root().display().to_string(),
            ),
            (
                "KR_STATE_DIR",
                self.tree().paths().state_root().display().to_string(),
            ),
        ]
    }

    /// Opens a window, creates a session in it with `kr new`, and waits for the session's shell to
    /// read.
    ///
    /// The window's own shell prints how `kr new` ended and then runs `then`. The prompt is given
    /// to `kr new` itself, whose environment is the one the session's shell starts from: a
    /// window's shell is not interactive, and does not pass a prompt on.
    fn create_in_window(&self, then: &str) -> (Window, Created) {
        self.create_in_window_with("", then)
    }

    /// [`Self::create_in_window`] with more options for `kr new`.
    fn create_in_window_with(&self, options: &str, then: &str) -> (Window, Created) {
        let (window, queries) = Window::open_answering(
            self,
            &format!(
                "env 'PS1={PROMPT}' {} new --attach {options} --headless --shell /bin/sh \
                 --shell-mode native_compat --startup interactive --cwd {}; printf '\\nnew-%s-%s\\n' finished \"$?\"; {then}",
                quoted(&kr()),
                quoted(&self.work)
            ),
        );
        window.answered(0, queries);
        window.wait_for(0, PROMPT.as_bytes(), "the new session's shell is reading");
        let listed = self.only_live_session();
        let session_id: SessionId = listed["session_id"]
            .as_str()
            .expect("an identifier")
            .parse()
            .expect("a session identifier");
        let display = listed["display_number"]
            .as_u64()
            .expect("a display number")
            .to_string();
        let worker = self.worker_of(session_id);
        let snapshot = self.snapshot(session_id);
        let root = snapshot
            .session
            .root_process
            .as_ref()
            .cloned()
            .expect("the session names its root shell");
        self.record(&root, "a session's shell");
        (
            window,
            Created {
                session_id,
                display,
                listed,
                snapshot,
                worker,
                root,
            },
        )
    }

    /// Opens a window whose shell runs `kr new --attach` against a host that is not there and has
    /// no startup chosen, so the command fails before a session exists, then prints how `kr`
    /// ended and waits for a line.
    ///
    /// `before` runs first in the window's shell.
    fn window_whose_new_fails(&self, options: &str, before: &str) -> Window {
        let (runtime, state) = (
            self.root().join("no-host-run"),
            self.root().join("no-host-state"),
        );
        for directory in [&runtime, &state] {
            std::fs::create_dir_all(directory).expect("a directory");
            std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700))
                .expect("makes it the owner's alone");
        }
        Window::open(
            self,
            &format!(
                "{before}env KR_RUNTIME_DIR={} KR_STATE_DIR={} {} new --attach {options}; \
                 printf '\\nnew-%s-%s\\n' finished \"$?\"; IFS= read -r _",
                quoted(&runtime),
                quoted(&state),
                quoted(&kr()),
            ),
        )
    }

    /// How many workers the daemon has been asked to start: one for each create it took.
    fn creates(&self) -> usize {
        self.starts.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Keeps every create the daemon takes from here on unanswered until the guard is dropped.
    fn hold_creates(&self) -> HeldCreates {
        std::fs::write(&self.hold, b"").expect("the file that holds a create");
        HeldCreates(self.hold.clone())
    }

    /// How many sessions `kr list` reports as live.
    fn live_sessions(&self) -> usize {
        self.kr_json(&["list"])["sessions"]
            .as_array()
            .expect("a list of sessions")
            .len()
    }

    /// Applies one change to the host's configuration document, as `kr host` does.
    fn configure(&self, change: &kr_protocol::hostinfo::configuration::Change) {
        let environment = self.environment();
        let writers =
            kr_cli::barrier::hold_for_configuration(&environment).expect("the writers' lock");
        let permit = kr_cli::barrier::permit(&writers, &kr_cli::doctor::configuration::WRITTEN)
            .expect("a permit");
        kr_cli::doctor::configuration::apply(&environment, change, &permit)
            .expect("the document takes the change");
    }

    /// A program of the person's shell's place that says it ran and ends with status 7, so that a
    /// case sees which window ended in a shell without a shell that reads the terminal.
    fn stand_in_shell(&self) -> PathBuf {
        let path = self.work.join("stand-in-shell");
        kr_ipc::testing::place_script(&path, STAND_IN_SHELL);
        path
    }

    /// The options a window's `kr new` is given to make the same session every case of this file
    /// makes: headless, a plain shell, the person's own start files not involved.
    fn session_options(&self) -> String {
        format!(
            "--headless --shell /bin/sh --shell-mode native_compat --startup interactive --cwd {}",
            quoted(&self.work)
        )
    }

    /// The line a window runs: `kr new --attach --or-shell` with `variables` set for it and
    /// `options` after it.
    fn or_shell_command(&self, variables: &str, options: &str) -> String {
        format!(
            "env {variables} {} new --attach --or-shell {options}",
            quoted(&kr())
        )
    }

    /// A window whose shell runs `command`, prints how it ended and waits for a line.
    fn window_ending(&self, command: &str) -> Window {
        Window::open(
            self,
            &format!("{command}; printf '\\nnew-%s-%s\\n' finished \"$?\"; IFS= read -r _"),
        )
    }

    /// Creates a session with no terminal of its own, and describes it as the host and the kernel
    /// do.
    fn create_invisible(&self) -> Created {
        let work = self.work.display().to_string();
        let listed = self.kr_json(&[
            "new",
            "--shell-mode",
            "native_compat",
            "--invisible",
            "--headless",
            "--shell",
            "/bin/sh",
            "--startup",
            "interactive",
            "--cwd",
            &work,
        ]);
        let session_id: SessionId = listed["session_id"]
            .as_str()
            .expect("an identifier")
            .parse()
            .expect("a session identifier");
        let display = listed["display_number"]
            .as_u64()
            .expect("a display number")
            .to_string();
        let worker = self.worker_of(session_id);
        let snapshot = self.snapshot(session_id);
        let root = snapshot
            .session
            .root_process
            .as_ref()
            .cloned()
            .expect("the session names its root shell");
        self.record(&root, "a session's shell");
        Created {
            session_id,
            display,
            listed,
            snapshot,
            worker,
            root,
        }
    }

    /// Runs `kr` as a command in another window: no terminal, and the host's directories.
    fn kr(&self, arguments: &[&str]) -> std::process::Output {
        self.kr_within(arguments, LIVENESS_DEADLINE)
            .unwrap_or_else(|error| panic!("kr {arguments:?} {error}"))
    }

    /// Runs `kr` the same way, and waits at most `within` for it.
    fn kr_within(
        &self,
        arguments: &[&str],
        within: Duration,
    ) -> Result<std::process::Output, String> {
        let mut command = std::process::Command::new(kr());
        command
            .args(arguments)
            .env_clear()
            .envs(self.variables())
            .current_dir(self.root());
        output_within(command, within)
    }

    /// Runs `kr` with `--json`, requires it to succeed, and returns what it printed.
    fn kr_json(&self, arguments: &[&str]) -> Value {
        let mut arguments = arguments.to_vec();
        arguments.push("--json");
        let output = self.kr(&arguments);
        assert!(
            output.status.success(),
            "kr {arguments:?} exited {:?}: {}{}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
            panic!(
                "kr {arguments:?} printed a document: {error}: {}",
                String::from_utf8_lossy(&output.stdout)
            )
        })
    }

    /// The one live session, as `kr list` reports it.
    fn only_live_session(&self) -> Value {
        let listed = self.kr_json(&["list"]);
        let sessions = listed["sessions"].as_array().expect("a list of sessions");
        assert_eq!(sessions.len(), 1, "one session is live: {listed}");
        sessions[0].clone()
    }

    /// Waits for `kr status` to report the session closed, and returns that report.
    fn wait_until_closed(&self, session: &str) -> Value {
        let started = Instant::now();
        loop {
            let output = self.kr(&["status", session, "--json"]);
            let said = match serde_json::from_slice::<Value>(&output.stdout) {
                Ok(report) if output.status.success() => {
                    if report["state"] == "closed" {
                        return report;
                    }
                    report.to_string()
                }
                _ => format!(
                    "exit {:?}: {}{}",
                    output.status.code(),
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                ),
            };
            assert!(
                started.elapsed() < LIVENESS_DEADLINE,
                "waited {:?} for session {session} to close; kr status last said {said}",
                started.elapsed()
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Watches a session until `kr status` reads it closed, and says between which moments it
    /// became so.
    ///
    /// Returns the report, the moment the last reading that found the session not yet closed was
    /// asked for, and the moment the reading that found it closed came back. A reading that found
    /// it open read it after it was asked for, so the session became closed after the first moment
    /// and before the second.
    fn observe_closing(&self, session: &str) -> (Value, Option<SystemTime>, SystemTime) {
        let started = Instant::now();
        let mut open_at = None;
        loop {
            let asked = SystemTime::now();
            let output = self.kr(&["status", session, "--json"]);
            if output.status.success()
                && let Ok(report) = serde_json::from_slice::<Value>(&output.stdout)
            {
                if report["state"] == "closed" {
                    return (report, open_at, SystemTime::now());
                }
                open_at = Some(asked);
            }
            assert!(
                started.elapsed() < LIVENESS_DEADLINE,
                "waited {:?} for session {session} to close",
                started.elapsed()
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Reads the session's own state from its worker: who is attached, and its root shell.
    fn snapshot(&self, session_id: SessionId) -> EventsSnapshotResult {
        let environment = self.environment();
        let descriptor = kr_ipc::descriptor::read_all(&environment)
            .expect("reads the published descriptors")
            .into_iter()
            .filter_map(|entry| entry.descriptor.ok())
            .find(|descriptor| descriptor.session_id == session_id)
            .unwrap_or_else(|| panic!("session {session_id} has a published worker"));
        let read = self.runtime.block_on(async {
            tokio::time::timeout(LIVENESS_DEADLINE, async {
                let endpoint = kr_ipc::paths::Endpoint::from_path(&descriptor.endpoint)
                    .expect("the descriptor names an endpoint");
                let mut client = LocalClient::connect(&endpoint, LocalClientKind::Cli, build())
                    .await
                    .expect("reaches the worker");
                client
                    .verify_worker(&descriptor)
                    .await
                    .expect("the worker proves it is the one the descriptor names");
                client
                    .request(
                        Method::EventsSnapshot,
                        &EventsSnapshotParams {
                            session_id,
                            agent_resources_from: kr_protocol::scalars::Nullable::null(),
                        },
                    )
                    .await
                    .expect("the request reaches the worker")
                    .unwrap_or_else(|error| panic!("the worker refused the snapshot: {error}"))
                    .to_typed()
                    .expect("decodes the snapshot")
            })
            .await
        });
        read.unwrap_or_else(|_| {
            panic!("the worker did not answer a snapshot within {LIVENESS_DEADLINE:?}")
        })
    }

    /// Reads the whole closure record the daemon keeps for a session.
    fn closure(&self, session_id: SessionId) -> ClosureRecord {
        let endpoint = self
            .environment()
            .controller_endpoint()
            .expect("the daemon's endpoint");
        let read = self.runtime.block_on(async {
            tokio::time::timeout(LIVENESS_DEADLINE, async {
                let mut client = LocalClient::connect(&endpoint, LocalClientKind::Cli, build())
                    .await
                    .expect("reaches the daemon");
                client
                    .request(Method::SessionRead, &SessionReadParams { session_id })
                    .await
                    .expect("the request reaches the daemon")
                    .unwrap_or_else(|error| panic!("the daemon refused the read: {error}"))
                    .to_typed::<SessionReadResult>()
                    .expect("decodes the read")
            })
            .await
        });
        let read = read.unwrap_or_else(|_| {
            panic!("the daemon did not answer a read within {LIVENESS_DEADLINE:?}")
        });
        read.session
            .closure
            .as_ref()
            .cloned()
            .expect("a closed session has a closure record")
    }

    /// The process identity of the worker the daemon started for a session.
    fn worker_of(&self, session_id: SessionId) -> ProcessStartIdentity {
        let environment = self.environment();
        let registry = Registry::open(
            environment.registry_database(),
            environment.environment_id(),
        )
        .expect("opens the registry");
        let worker = registry
            .workers()
            .expect("reads the worker records")
            .into_iter()
            .find(|worker| worker.session_id == session_id)
            .unwrap_or_else(|| panic!("session {session_id} has a worker record"))
            .process_identity;
        self.record(&worker, "a worker");
        worker
    }

    /// Remembers a process this test started or learned of, for the failing path's cleanup.
    fn record(&self, identity: &ProcessStartIdentity, what: &str) {
        self.started
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((identity.clone(), what.to_owned()));
    }

    /// Reads a process identifier something in the session wrote into the working directory, and
    /// returns the process the kernel says it names.
    fn written_process(&self, file: &str, what: &str) -> ProcessStartIdentity {
        let path = self.work.join(file);
        let pid = until(what, || {
            std::fs::read_to_string(&path)
                .ok()
                .and_then(|text| text.trim().parse::<u32>().ok())
        });
        let identity = process_start_identity(pid)
            .unwrap_or_else(|error| panic!("the kernel describes {what}, process {pid}: {error}"));
        self.record(&identity, what);
        identity
    }

    /// Reads one reply the agent kept, once it has written it.
    fn agent_reply(&self, file: &str) -> Value {
        let path = self.work.join(file);
        let text = until(&format!("the agent to keep its {file}"), || {
            std::fs::read_to_string(&path).ok()
        });
        serde_json::from_str(&text)
            .unwrap_or_else(|error| panic!("the agent kept a reply in {file}: {error}: {text}"))
    }

    /// Lets the agent past one of its gates.
    fn open_gate(&self, gate: &str) {
        let fifo = self.work.join(gate);
        let started = Instant::now();
        loop {
            match std::fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&fifo)
            {
                Ok(mut file) => {
                    file.write_all(b"\n").expect("writes into the gate");
                    return;
                }
                // Nobody is reading it yet: the agent has not reached this gate.
                Err(error) if error.raw_os_error() == Some(libc::ENXIO) => {
                    assert!(
                        started.elapsed() < LIVENESS_DEADLINE,
                        "waited {:?} for the agent to reach its {gate} gate",
                        started.elapsed()
                    );
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(error) => panic!("opens the {gate} gate: {error}"),
            }
        }
    }

    /// The questions `kr question list` shows, as a person in another window would ask.
    fn questions(&self) -> Vec<Value> {
        self.kr_json(&["question", "list"])["questions"]
            .as_array()
            .expect("a list of questions")
            .clone()
    }

    /// Every worker process of this host that is running.
    ///
    /// A worker is started with the environment it belongs to among its arguments, and this host's
    /// environment is its own, so the process table names every worker this host started and no
    /// other.
    fn running_workers(&self) -> Vec<u32> {
        let mut command = std::process::Command::new("pgrep");
        command
            .arg("-f")
            .arg("--")
            .arg(format!("--environment {}", self.tree().environment_id()));
        let listing = output_within(command, LIVENESS_DEADLINE)
            .unwrap_or_else(|error| panic!("pgrep {error}"));
        String::from_utf8_lossy(&listing.stdout)
            .lines()
            .filter_map(|line| line.trim().parse::<u32>().ok())
            .collect()
    }

    /// Watches closed sessions for a while and requires that nothing starts again.
    ///
    /// Nothing may: no worker of this host is running, nothing is live, and every session the host
    /// lists is one this test created, closed, with no replacement beside it.
    fn nothing_restarts(&self, closed: &[SessionId]) {
        let watching = Instant::now();
        loop {
            let workers = self.running_workers();
            assert!(
                workers.is_empty(),
                "no worker of this host is running once its sessions have closed: {workers:?}"
            );
            let live = self.kr_json(&["list"]);
            assert!(
                live["sessions"]
                    .as_array()
                    .is_some_and(std::vec::Vec::is_empty),
                "no session is live again: {live}"
            );
            if watching.elapsed() >= RESTART_WATCH {
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        let everything = self.kr_json(&["list", "--include-closed"]);
        let listed: Vec<(String, String)> = everything["sessions"]
            .as_array()
            .expect("a list of sessions")
            .iter()
            .map(|session| {
                (
                    session["session_id"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned(),
                    session["state"].as_str().unwrap_or_default().to_owned(),
                )
            })
            .collect();
        let mut expected: Vec<(String, String)> = closed
            .iter()
            .map(|session_id| (session_id.to_string(), "closed".to_owned()))
            .collect();
        let mut listed_sorted = listed.clone();
        listed_sorted.sort();
        expected.sort();
        assert_eq!(
            listed_sorted, expected,
            "the host lists exactly the sessions this test created, each closed: {everything}"
        );
    }

    /// Ends what a test that failed part way left running.
    ///
    /// The ordinary end has closed every session and seen every process go, so this finds nothing.
    /// A failure leaves sessions open: each is closed through the host first, which stops what it
    /// owns with the grace period and the force a person's close would use. A worker still
    /// running after that is ended outright, as this process's own child, whose number nothing
    /// else can hold until it is collected; its shell loses its terminal with it. Nothing else is
    /// signalled: whatever is still running is returned, and the host tree is kept for it.
    fn end_what_is_left(&self) -> Vec<String> {
        if let Ok(listed) = self.kr_within(&["list", "--json"], CLEANUP_COMMAND_DEADLINE)
            && let Ok(listed) = serde_json::from_slice::<Value>(&listed.stdout)
            && let Some(sessions) = listed["sessions"].as_array()
        {
            for session in sessions {
                if let Some(session_id) = session["session_id"].as_str() {
                    let _ = self.kr_within(&["close", session_id], CLEANUP_COMMAND_DEADLINE);
                }
            }
        }
        let mut following = self
            .started
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let environment = self.environment();
        if let Ok(registry) = Registry::open(
            environment.registry_database(),
            environment.environment_id(),
        ) {
            if let Ok(workers) = registry.workers() {
                following.extend(
                    workers
                        .into_iter()
                        .map(|worker| (worker.process_identity, "a worker".to_owned())),
                );
            }
            for phase in [
                LaunchPhase::Spawned,
                LaunchPhase::Claimed,
                LaunchPhase::Live,
                LaunchPhase::Fenced,
            ] {
                if let Ok(reservations) = registry.reservations_in(phase) {
                    following.extend(reservations.into_iter().filter_map(|reservation| {
                        reservation
                            .launcher_identity
                            .map(|identity| (identity, "a launched worker".to_owned()))
                    }));
                }
            }
        }
        // A closure takes its grace period and its drain; anything still running after twice that
        // is not going to stop by itself, and is forced.
        let mut patience = Instant::now() + (GRACE_PERIOD + DRAIN_PERIOD) * 2;
        let mut forced = false;
        loop {
            following
                .retain(|(identity, _)| !matches!(process_state(identity), ProcessState::Ended));
            if following.is_empty() {
                return Vec::new();
            }
            if Instant::now() >= patience {
                if forced {
                    return following
                        .iter()
                        .map(|(identity, what)| format!("{what}, process {}", identity.pid.get()))
                        .collect();
                }
                for (identity, what) in &following {
                    if !own_child(identity) {
                        continue;
                    }
                    eprintln!(
                        "ending {what}, process {}, this test's own child, which it did not see end",
                        identity.pid.get()
                    );
                    if let Ok(pid) = i32::try_from(identity.pid.get())
                        && let Some(pid) = rustix::process::Pid::from_raw(pid)
                    {
                        let _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
                    }
                }
                forced = true;
                patience = Instant::now() + GRACE_PERIOD;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let unresolved = self.end_what_is_left();
        drop(self.daemon.take());
        // Whatever the ending above did not reach has a worker that nothing will close afterwards.
        if let Err(left) = support::leave_no_worker_of(self.root()) {
            if std::thread::panicking() {
                eprintln!("{left}");
            } else {
                panic!("{left}");
            }
        }
        if unresolved.is_empty() {
            return;
        }
        // Not established as ended. The tree stays, because removing the directories a live
        // process is reading is a worse state to leave a machine in than a directory to remove.
        if let Some(temp) = self.temp.take() {
            eprintln!(
                "the host tree has been kept at {} because these did not end: {unresolved:?}",
                temp.root().display()
            );
            std::mem::forget(temp);
        }
    }
}

/// A session `kr new` created, as the host and the kernel describe it.
struct Created {
    session_id: SessionId,
    /// Its display number, as a person types it.
    display: String,
    /// What `kr list` reported for it.
    listed: Value,
    /// What its worker reported once its shell was reading.
    snapshot: EventsSnapshotResult,
    /// The worker the daemon started for it.
    worker: ProcessStartIdentity,
    /// Its root shell.
    root: ProcessStartIdentity,
}

/// A client of a session's worker that attaches a terminal and reads only when this test says so.
///
/// `kr attach` reads what it is sent as it arrives. This stands for a client that has stopped
/// reading, which only a client the test drives itself can be: while nothing here is reading, what
/// the worker sends it waits in the connection, and the connection fills.
struct Stalling {
    client: LocalClient,
    session_id: SessionId,
    attachment_id: AttachmentId,
    /// The input lease, for the client that types.
    epoch: Option<InputLeaseEpoch>,
}

impl Stalling {
    /// Attaches a terminal of the session's own size to its worker, takes the input lease when
    /// `typing`, and subscribes to the session's output and state.
    fn attach(host: &Host, session_id: SessionId, typing: bool) -> Self {
        let descriptor = kr_ipc::descriptor::read_all(&host.environment())
            .expect("reads the published descriptors")
            .into_iter()
            .filter_map(|entry| entry.descriptor.ok())
            .find(|descriptor| descriptor.session_id == session_id)
            .unwrap_or_else(|| panic!("session {session_id} has a published worker"));
        let attached = host.runtime.block_on(async {
            tokio::time::timeout(LIVENESS_DEADLINE, async {
                let endpoint = kr_ipc::paths::Endpoint::from_path(&descriptor.endpoint)
                    .expect("the descriptor names an endpoint");
                let mut client = LocalClient::connect(&endpoint, LocalClientKind::Cli, build())
                    .await
                    .expect("reaches the worker");
                client
                    .verify_worker(&descriptor)
                    .await
                    .expect("the worker proves it is the one the descriptor names");
                let target = ActionTarget {
                    environment_id: descriptor.environment_id,
                    session_id: Nullable::some(session_id),
                    session_epoch: Nullable::some(SessionEpoch::V1),
                    application_instance_id: Nullable::null(),
                    agent_binding_revision: Nullable::null(),
                };
                let mut requested = CanonicalSet::new();
                requested.insert(AttachmentCapability::ObserveTerminal);
                requested.insert(AttachmentCapability::Input);
                let attached: SessionAttachResult = client
                    .mutate(
                        Method::SessionAttach,
                        ActionId::new(kr_ipc::new_uuid()),
                        target.clone(),
                        &SessionAttachParams {
                            session_id,
                            mode: AttachMode::Terminal,
                            claim_geometry: false,
                            dimensions: Nullable::some(INVISIBLE_DEFAULT_DIMENSIONS),
                            terminal_profile_id: Nullable::some("xterm-256color".to_owned()),
                            requested,
                        },
                    )
                    .await
                    .expect("the attach reaches the worker")
                    .unwrap_or_else(|error| panic!("the worker refused the attach: {error}"))
                    .to_typed()
                    .expect("decodes the attach");
                let attachment_id = attached.attachment.attachment_id;
                let epoch = if typing {
                    let lease: InputAcquireResult = client
                        .mutate(
                            Method::InputAcquire,
                            ActionId::new(kr_ipc::new_uuid()),
                            target,
                            &InputAcquireParams {
                                session_id,
                                attachment_id,
                                expected_epoch: Nullable::null(),
                            },
                        )
                        .await
                        .expect("the lease request reaches the worker")
                        .unwrap_or_else(|error| panic!("the worker refused the lease: {error}"))
                        .to_typed()
                        .expect("decodes the lease");
                    Some(lease.lease.epoch)
                } else {
                    None
                };
                // Last: a client drops what it is sent while it waits for an answer of its own,
                // and from here everything it is sent is what this test is about.
                let mut streams = CanonicalSet::new();
                streams.insert(EventStream::Output);
                streams.insert(EventStream::SessionState);
                client
                    .request(
                        Method::EventsSubscribe,
                        &EventsSubscribeParams {
                            session_id,
                            attachment_id,
                            streams,
                            from_cursor: Nullable::null(),
                        },
                    )
                    .await
                    .expect("the subscription reaches the worker")
                    .unwrap_or_else(|error| panic!("the worker refused the subscription: {error}"));
                Self {
                    client,
                    session_id,
                    attachment_id,
                    epoch,
                }
            })
            .await
        });
        attached.unwrap_or_else(|_| {
            panic!("the worker did not attach this client within {LIVENESS_DEADLINE:?}")
        })
    }

    /// Types `bytes` into the session through this client's input lease.
    fn type_bytes(&mut self, host: &Host, bytes: &[u8]) {
        let epoch = self.epoch.expect("this client took the input lease");
        let params = InputWriteParams {
            session_id: self.session_id,
            attachment_id: self.attachment_id,
            epoch,
            sequence: InputSequence::new(0),
            input: InputContent::Bytes {
                bytes: kr_protocol::scalars::Bytes::new(bytes.to_vec()),
            },
        };
        let written = host.runtime.block_on(async {
            tokio::time::timeout(
                LIVENESS_DEADLINE,
                self.client.request(Method::InputWrite, &params),
            )
            .await
        });
        written
            .unwrap_or_else(|_| {
                panic!("the worker did not take the input within {LIVENESS_DEADLINE:?}")
            })
            .expect("the input reaches the worker")
            .unwrap_or_else(|error| panic!("the worker refused the input: {error}"));
    }

    /// Reads what this client was sent until something ends its stream, and says what did.
    ///
    /// The output is read as the one stream it is. What is kept of it is the longest run of the
    /// generated byte, and whether the output from the marker that announces the run onwards is
    /// one continuous span of the session's stream: every event beginning at the cursor the last
    /// one ended at. A byte lost changes the run or breaks the span; so does one sent twice.
    fn read_to_the_end(&mut self, host: &Host) -> Found {
        host.runtime.block_on(async {
            let started = tokio::time::Instant::now();
            let (mut run, mut longest) = (0_usize, 0_usize);
            let mut tail: Vec<u8> = Vec::new();
            let mut span = Span::Unmarked;
            loop {
                let remaining = LIVENESS_DEADLINE.saturating_sub(started.elapsed());
                match tokio::time::timeout(remaining, self.client.recv()).await {
                    Err(_) => return Found::Silent,
                    Ok(Err(error)) => {
                        return if connection_ended(&error) {
                            Found::Ended {
                                at: SystemTime::now(),
                                error: error.to_string(),
                                longest,
                            }
                        } else {
                            Found::Malformed(error.to_string())
                        };
                    }
                    Ok(Ok(ControlFrame::Notification(notification)))
                        if notification.event_type.as_str() == SESSION_CLOSED_EVENT =>
                    {
                        return match notification.payload.to_typed::<ClosureRecord>() {
                            Ok(record) => Found::Closure {
                                record,
                                longest,
                                span,
                            },
                            Err(error) => Found::Undecodable(error.to_string()),
                        };
                    }
                    Ok(Ok(ControlFrame::Notification(notification)))
                        if notification.event_type.as_str() == "session.output" =>
                    {
                        let event: OutputEvent = match notification.payload.to_typed() {
                            Ok(event) => event,
                            Err(error) => return Found::Malformed(error.to_string()),
                        };
                        let bytes = event.bytes.as_slice();
                        for byte in bytes {
                            run = if *byte == GENERATED { run + 1 } else { 0 };
                            longest = longest.max(run);
                        }
                        let ends_at = event.cursor.get() + bytes.len() as u64;
                        span = match span {
                            Span::Unmarked => {
                                tail.extend_from_slice(bytes);
                                if contains(&tail, FLOOD_MARKER) {
                                    Span::Continuous(ends_at)
                                } else {
                                    let keep = tail.len().saturating_sub(FLOOD_MARKER.len());
                                    tail.drain(..keep);
                                    Span::Unmarked
                                }
                            }
                            Span::Continuous(expected) if event.cursor.get() == expected => {
                                Span::Continuous(ends_at)
                            }
                            Span::Continuous(expected) => Span::Broken {
                                expected,
                                found: event.cursor.get(),
                            },
                            broken @ Span::Broken { .. } => broken,
                        };
                    }
                    Ok(Ok(_)) => {}
                }
            }
        })
    }
}

/// Whether a failure to read is a connection that ended: the peer closed it, at a frame boundary
/// or part way through one, or reset it.
fn connection_ended(error: &kr_ipc::IpcError) -> bool {
    match error {
        kr_ipc::IpcError::PeerClosed | kr_ipc::IpcError::TruncatedFrame { .. } => true,
        kr_ipc::IpcError::Socket { source, .. } => matches!(
            source.kind(),
            std::io::ErrorKind::ConnectionReset
                | std::io::ErrorKind::ConnectionAborted
                | std::io::ErrorKind::BrokenPipe
                | std::io::ErrorKind::UnexpectedEof
        ),
        _ => false,
    }
}

/// The byte the stalled-attachment session writes, and how many of it in one run.
///
/// The line that makes it names it by its octal code, so the line's own echo does not contain it.
const GENERATED: u8 = b'A';
const GENERATED_COUNT: usize = 2_000_000;

/// What the stalled-attachment session writes on the line before the run. The line that makes it
/// writes it from two pieces, so the line's own echo does not contain it either.
const FLOOD_MARKER: &[u8] = b"kr-flood-begins";

/// Whether the output from the marker on is one continuous span of the session's stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Span {
    /// The marker has not arrived.
    Unmarked,
    /// Every event since the marker began where the one before it ended; the next one begins here.
    Continuous(u64),
    /// An event began somewhere other than where the one before it ended.
    Broken { expected: u64, found: u64 },
}

/// What a client that reads its stream to the end finds there.
#[derive(Debug)]
enum Found {
    /// The closure, the longest run of the generated byte that came before it, and whether the
    /// output from the run's marker on was one continuous span.
    Closure {
        record: ClosureRecord,
        longest: usize,
        span: Span,
    },
    /// The end of the connection with no closure before it: when this test saw it, why, and the
    /// longest run of the generated byte that came first.
    Ended {
        at: SystemTime,
        error: String,
        longest: usize,
    },
    /// A frame or an output event that did not decode.
    Malformed(String),
    /// A closure this test could not decode.
    Undecodable(String),
    /// Nothing ended the stream within the liveness deadline.
    Silent,
}

/// The longest the detached supervisor holds a start back for a file that stands: a case that fails
/// before it removes the file leaves nothing waiting for ever.
const HOLD_BOUND: Duration = Duration::from_secs(150);

/// The detached supervisor, counting every worker it is asked to start and holding each start back
/// for as long as the file `hold` stands, up to [`HOLD_BOUND`]: a create whose worker is not yet
/// started is a create the host has not answered, which is what a window's wait is for.
#[derive(Debug)]
struct Held {
    inner: DetachedSupervisor,
    starts: Arc<std::sync::atomic::AtomicUsize>,
    hold: PathBuf,
}

impl WorkerSupervisor for Held {
    fn start(&self, launch: &WorkerLaunch) -> LaunchOutcome {
        self.starts
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let began = Instant::now();
        while self.hold.exists() && began.elapsed() < HOLD_BOUND {
            std::thread::sleep(Duration::from_millis(20));
        }
        self.inner.start(launch)
    }

    fn describe(&self) -> &'static str {
        self.inner.describe()
    }
}

/// The control daemon, serving on a runtime of its own in a thread of its own.
///
/// In an installation the daemon is a process of its own. Here it is a runtime of its own, so
/// nothing this test does while it waits on a terminal or a process can hold the daemon up.
struct Daemon {
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Daemon {
    fn start(
        tree: PathBuf,
        paths: EnvironmentPaths,
        environment_id: EnvironmentId,
        worker: PathBuf,
        supervisor: Held,
    ) -> Self {
        let (ready, started) = std::sync::mpsc::channel::<Result<(), String>>();
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let thread = std::thread::Builder::new()
            .name("control daemon".to_owned())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(4)
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(error) => {
                        let _ = ready.send(Err(error.to_string()));
                        return;
                    }
                };
                runtime.block_on(serve(
                    tree,
                    paths,
                    environment_id,
                    worker,
                    supervisor,
                    ready,
                    stopped,
                ));
                // Whatever the daemon still had running is given a bounded moment, so a task that
                // will not stop cannot keep this test from ending.
                runtime.shutdown_timeout(DAEMON_SHUTDOWN);
            })
            .expect("starts the daemon's thread");
        match started.recv_timeout(LIVENESS_DEADLINE) {
            Ok(Ok(())) => {}
            Ok(Err(detail)) => panic!("the control daemon did not start: {detail}"),
            Err(error) => panic!("the control daemon did not say it had started: {error}"),
        }
        Self {
            stop: Some(stop),
            thread: Some(thread),
        }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Starts the control daemon and serves until told to stop.
///
/// It is what `kr-controller` does, with two choices a test has to make: the detached supervisor,
/// so a worker is a process of its own rather than a job left in the person's own service manager,
/// and the file store inside the host's tree for its keys.
async fn serve(
    tree: PathBuf,
    paths: EnvironmentPaths,
    environment_id: EnvironmentId,
    worker: PathBuf,
    supervisor: Held,
    ready: std::sync::mpsc::Sender<Result<(), String>>,
    stopped: tokio::sync::oneshot::Receiver<()>,
) {
    let secrets = paths.secrets_dir();
    let boot_identity = match kr_ipc::identity::boot_identity() {
        Ok(identity) => identity,
        Err(error) => {
            let _ = ready.send(Err(error.to_string()));
            return;
        }
    };
    let started = Controller::start(ControllerSetup {
        paths: paths.clone(),
        environment_id,
        identity: Box::new(move || {
            let store = open_store_in(&secrets).map_err(|error| {
                kr_controller::ControllerError::NotConfigured(error.to_string())
            })?;
            ControllerIdentity::open(store.store.as_ref(), environment_id, false)
                .map_err(|error| kr_controller::ControllerError::NotConfigured(error.to_string()))
        }),
        secret_store: StoreSelection::File,
        boot_identity,
        supervisor: Box::new(supervisor),
        worker_program: worker,
        build_id: build(),
        release: "0".to_owned(),
        shell_packages: None,
        terminal: Box::new(NoTerminal),
    })
    .await;
    let controller = match started {
        Ok(controller) => controller,
        Err(error) => {
            let _ = ready.send(Err(error.to_string()));
            return;
        }
    };
    // Its sessions run a login shell: they are given a home inside the tree, not the person's.
    controller.set_host_environment(StartedEnvironment::within(&tree).host_variables());
    let listeners = paths
        .rendezvous_endpoint()
        .and_then(|endpoint| Listener::bind(&endpoint))
        .and_then(|rendezvous| {
            paths
                .controller_endpoint()
                .and_then(|endpoint| Listener::bind(&endpoint))
                .map(|clients| (rendezvous, clients))
        });
    let (rendezvous, clients) = match listeners {
        Ok(listeners) => listeners,
        Err(error) => {
            let _ = ready.send(Err(error.to_string()));
            return;
        }
    };
    let serving = [
        tokio::spawn(Arc::clone(&controller).serve_rendezvous(rendezvous)),
        tokio::spawn(Arc::clone(&controller).serve_clients(clients)),
    ];
    let _ = ready.send(Ok(()));
    let _ = stopped.await;
    for task in &serving {
        task.abort();
    }
    let _ = tokio::time::timeout(DAEMON_SHUTDOWN, async {
        for task in serving {
            let _ = task.await;
        }
    })
    .await;
    drop(controller);
}

/// Everything a terminal has been sent, collected by a thread that never blocks the test and that
/// types the replies the terminal owes as the questions they answer arrive.
#[derive(Clone)]
struct Screen {
    seen: terminal::Collected,
}

impl Screen {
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

    /// How much the terminal has been sent so far. A later wait can start from here.
    fn mark(&self) -> usize {
        terminal::mark(&self.seen)
    }

    /// What the terminal has been sent since a mark.
    fn since(&self, mark: usize) -> Vec<u8> {
        terminal::since(&self.seen, mark)
    }

    fn contains_since(&self, mark: usize, marker: &[u8]) -> bool {
        contains(&self.since(mark), marker)
    }

    /// Waits for `marker` to arrive after `mark`, and fails with what did arrive when it never
    /// does.
    fn wait_for(&self, mark: usize, marker: &[u8], what: &str) {
        let started = Instant::now();
        loop {
            if self.contains_since(mark, marker) {
                return;
            }
            assert!(
                started.elapsed() < LIVENESS_DEADLINE,
                "{what}: waited {:?} for {:?} on the terminal, which was sent: {}",
                started.elapsed(),
                String::from_utf8_lossy(marker),
                String::from_utf8_lossy(&self.since(mark)).escape_debug()
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

/// Owes the answer to the next capability exchange `kr` starts on `screen`'s terminal after `mark`,
/// typed through `keys` the moment the question that ends the exchange has arrived.
fn answer_capability_exchange(screen: &Screen, keys: &terminal::Keys, mark: usize) -> Answering {
    terminal::reply_to(&screen.seen, mark, b"\x1b[c", 1, PROBE_ANSWER, keys)
}

/// A terminal window: a pseudo-terminal with a shell on it, as a person's own terminal has.
///
/// The shell is the session leader and `kr` runs inside it, which is how a person's terminal is
/// arranged: `kr new` and `kr attach` are commands in a window, not the window itself.
struct Window {
    /// The terminal pair, held open for as long as the window is.
    _terminal: portable_pty::PtyPair,
    shell: Box<dyn portable_pty::Child + Send + Sync>,
    /// The shell was ended through its handle and reaped: nothing signals it again.
    shell_ended: bool,
    screen: Screen,
    keys: terminal::Keys,
}

impl Window {
    /// Opens a window whose shell runs `script`, which asks the terminal nothing.
    fn open(host: &Host, script: &str) -> Self {
        Self::start(host, script, |_, _| ()).0
    }

    /// Opens a window whose shell runs `script`, a command of which asks the terminal what it is,
    /// and returns what waits for the answer.
    ///
    /// The answer is owed before the shell starts, so that it is typed the moment the question
    /// arrives: the exchange has one second in all.
    fn open_answering(host: &Host, script: &str) -> (Self, Answering) {
        Self::start(host, script, |screen, keys| {
            answer_capability_exchange(screen, keys, 0)
        })
    }

    /// Opens the window's terminal and starts reading it, calls `owing` with what it reads and
    /// types through to register the replies the terminal owes, and only then starts the shell
    /// that runs `script`: a command the shell starts asks a terminal that is already read, and
    /// whose answer is already owed.
    fn start<T>(
        host: &Host,
        script: &str,
        owing: impl FnOnce(&Screen, &terminal::Keys) -> T,
    ) -> (Self, T) {
        let terminal = native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("opens a terminal");
        let screen = Screen::collect(terminal.master.try_clone_reader().expect("a reader"));
        let keys = terminal::keys(terminal.master.take_writer().expect("a writer"));
        let owed = owing(&screen, &keys);
        let mut command = CommandBuilder::new("/bin/sh");
        command.arg("-c");
        command.arg(script);
        command.env_clear();
        for (name, value) in host.variables() {
            command.env(name, value);
        }
        command.cwd(host.root());
        let shell = terminal
            .slave
            .spawn_command(command)
            .expect("starts the window's shell");
        (
            Self {
                _terminal: terminal,
                shell,
                shell_ended: false,
                screen,
                keys,
            },
            owed,
        )
    }

    fn mark(&self) -> usize {
        self.screen.mark()
    }

    fn wait_for(&self, mark: usize, marker: &[u8], what: &str) {
        self.screen.wait_for(mark, marker, what);
    }

    /// Types into the window.
    fn type_text(&self, bytes: &[u8]) {
        let mut keys = self.keys.lock().unwrap_or_else(PoisonError::into_inner);
        keys.write_all(bytes).expect("types into the terminal");
        keys.flush().expect("and it reaches the terminal");
    }

    /// Waits for the window's shell to print `marker` and an exit status after `mark`, and returns
    /// the status.
    fn exit_status_after(&self, mark: usize, marker: &str, what: &str) -> i32 {
        until(what, || self.status_shown_after(mark, marker))
    }

    /// The status that the window's shell has printed after `marker` since `mark`, if the line that
    /// holds it is whole. It waits for nothing.
    fn status_shown_after(&self, mark: usize, marker: &str) -> Option<i32> {
        let text = String::from_utf8_lossy(&self.screen.since(mark)).into_owned();
        let rest = &text[text.find(marker)? + marker.len()..];
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        // Only once the line is whole: a status is followed by the end of its line.
        rest[digits.len()..]
            .starts_with(['\r', '\n'])
            .then(|| digits.parse().ok())
            .flatten()
    }

    /// Waits up to `bound` for `marker` to be sent to the terminal, and says whether it was.
    fn shows_within(&self, marker: &[u8], bound: Duration) -> bool {
        let started = Instant::now();
        loop {
            if self.screen.contains_since(0, marker) {
                return true;
            }
            if started.elapsed() >= bound {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Ends the window's shell through its own handle and reaps it, once. The shell is the case's
    /// own child, and nothing else is signalled.
    fn end_the_shell(&mut self) {
        if !self.shell_ended {
            self.shell_ended = true;
            let _ = self.shell.kill();
            let _ = self.shell.wait();
        }
    }

    /// Waits for the attachment in this window to end after `mark`, and requires the status it
    /// ended with and the line it said.
    ///
    /// `marker` is what the window's shell prints before the status of the `kr` it ran.
    fn attachment_ended(&self, mark: usize, marker: &str, status: i32, said: &[u8], what: &str) {
        let ended = self.exit_status_after(mark, marker, what);
        let shown = self.screen.since(mark);
        assert_eq!(
            ended,
            status,
            "{what}: the attachment ended with status {ended}, not {status}: {}",
            String::from_utf8_lossy(&shown).escape_debug()
        );
        assert!(
            contains(&shown, said),
            "{what}: the attachment said {:?}: {}",
            String::from_utf8_lossy(said),
            String::from_utf8_lossy(&shown).escape_debug()
        );
    }

    /// Answers the next capability exchange `kr` starts on this terminal after `mark`.
    ///
    /// The reply is typed by the thread that collects what the terminal is sent, the moment the
    /// question that ends the exchange has arrived: the exchange has one second in all.
    fn answer_capability_queries(&self, mark: usize) -> Answering {
        answer_capability_exchange(&self.screen, &self.keys, mark)
    }

    /// Requires that `queries`, started at `mark`, were answered.
    fn answered(&self, mark: usize, queries: Answering) {
        assert!(
            queries.typed_within(LIVENESS_DEADLINE),
            "kr asked this terminal what it is before attaching: the answer was not typed within \
             {LIVENESS_DEADLINE:?}; the terminal was sent: {}",
            String::from_utf8_lossy(&self.screen.since(mark)).escape_debug()
        );
    }

    /// Waits until the terminal is back in line mode with echo, which is how `kr` found it.
    ///
    /// An attachment puts its terminal into raw mode, and whatever ends the attachment puts it
    /// back. The modes are the kernel's, read from the terminal device itself, which is opened
    /// without becoming anybody's controlling terminal.
    fn wait_until_put_back(&self, what: &str) {
        let device = self
            ._terminal
            .master
            .tty_name()
            .expect("the terminal has a device");
        let terminal = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK)
            .open(&device)
            .unwrap_or_else(|error| panic!("opens {}: {error}", device.display()));
        until(what, || {
            let modes = rustix::termios::tcgetattr(&terminal).expect("reads the terminal's modes");
            (modes
                .local_modes
                .contains(rustix::termios::LocalModes::ICANON)
                && modes
                    .local_modes
                    .contains(rustix::termios::LocalModes::ECHO))
            .then_some(())
        });
    }

    /// Waits until whatever reads this window's terminal has read everything typed into it.
    ///
    /// The count is the kernel's own, of what is waiting in the terminal's input queue, read from
    /// the device without becoming anybody's controlling terminal and without reading anything.
    fn wait_until_read(&self, what: &str) {
        let device = self
            ._terminal
            .master
            .tty_name()
            .expect("the terminal has a device");
        let terminal = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK)
            .open(&device)
            .unwrap_or_else(|error| panic!("opens {}: {error}", device.display()));
        until(what, || {
            (rustix::io::ioctl_fionread(&terminal).expect("reads what is waiting to be read") == 0)
                .then_some(())
        });
    }

    /// Waits until the terminal is in single-key mode, which is how `kr` waits for a key.
    ///
    /// The modes are the kernel's, read from the terminal device itself. `ended` is what the
    /// window's shell prints once `kr` has ended: seeing it first means `kr` never waited, and the
    /// wait fails there instead of running out its deadline. Start the wait after the line that
    /// says the window is held, because an attachment leaves line mode too.
    fn wait_until_single_key(&self, mark: usize, ended: &str, what: &str) {
        let device = self
            ._terminal
            .master
            .tty_name()
            .expect("the terminal has a device");
        let terminal = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK)
            .open(&device)
            .unwrap_or_else(|error| panic!("opens {}: {error}", device.display()));
        until(what, || {
            let shown = self.screen.since(mark);
            assert!(
                !contains(&shown, ended.as_bytes()),
                "{what}: kr ended without waiting for a key: {}",
                String::from_utf8_lossy(&shown).escape_debug()
            );
            let modes = rustix::termios::tcgetattr(&terminal).expect("reads the terminal's modes");
            (!modes
                .local_modes
                .contains(rustix::termios::LocalModes::ICANON))
            .then_some(())
        });
    }

    /// The `kr` process this window's shell is running.
    fn kr_process(&self) -> ProcessStartIdentity {
        let shell = self
            .shell
            .process_id()
            .expect("the shell has an identifier");
        let pid = until("the window's shell to start kr", || {
            children_of(shell)
                .into_iter()
                .find(|pid| command_of(*pid).starts_with(&kr().display().to_string()))
        });
        process_start_identity(pid).expect("the kernel describes the kr process")
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        self.end_the_shell();
    }
}

/// Opens a window that watches a session and never types, and waits until it has been drawn the
/// session's screen, which it can only be once it is subscribed.
///
/// Its shell prints `watch-finished-` and the status `kr attach` ended with.
fn watcher(host: &Host, display: &str) -> Window {
    let window = Window::open(
        host,
        &format!(
            "{kr} attach --no-probe {display}; printf '\\nwatch-%s-%s\\n' finished \"$?\"; \
             IFS= read -r _",
            kr = quoted(&kr()),
        ),
    );
    window.wait_for(
        0,
        PROMPT.as_bytes(),
        "the watching window was drawn the session's screen",
    );
    window
}

/// Polls until `found` has an answer, and fails with how long it waited when it never does.
fn until<T>(what: &str, mut found: impl FnMut() -> Option<T>) -> T {
    let started = Instant::now();
    loop {
        if let Some(value) = found() {
            return value;
        }
        assert!(
            started.elapsed() < LIVENESS_DEADLINE,
            "waited {:?} for {what}",
            started.elapsed()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn running(identity: &ProcessStartIdentity) -> bool {
    matches!(process_state(identity), ProcessState::Running)
}

/// Waits until the kernel says a process has ended, and returns when it first said so.
fn ended(identity: &ProcessStartIdentity, what: &str) -> Instant {
    until(&format!("{what} to end"), || {
        matches!(process_state(identity), ProcessState::Ended).then(Instant::now)
    })
}

/// The parent the kernel names for a process.
fn parent_of(pid: u32) -> u32 {
    let mut command = std::process::Command::new("ps");
    command.args(["-o", "ppid=", "-p", &pid.to_string()]);
    let output =
        output_within(command, LIVENESS_DEADLINE).unwrap_or_else(|error| panic!("ps {error}"));
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse()
        .unwrap_or_else(|_| panic!("the process table names a parent for process {pid}"))
}

/// Whether `ancestor` is on the kernel's parent chain of `pid`.
fn descends_from(pid: u32, ancestor: u32) -> bool {
    let mut current = pid;
    for _ in 0..64 {
        if current == ancestor {
            return true;
        }
        if current <= 1 {
            return false;
        }
        current = parent_of(current);
    }
    false
}

fn children_of(pid: u32) -> Vec<u32> {
    let mut command = std::process::Command::new("pgrep");
    command.args(["-P", &pid.to_string()]);
    let listing =
        output_within(command, LIVENESS_DEADLINE).unwrap_or_else(|error| panic!("pgrep {error}"));
    String::from_utf8_lossy(&listing.stdout)
        .lines()
        .filter_map(|line| line.trim().parse().ok())
        .collect()
}

fn command_of(pid: u32) -> String {
    let mut command = std::process::Command::new("ps");
    command.args(["-o", "command=", "-p", &pid.to_string()]);
    let named =
        output_within(command, LIVENESS_DEADLINE).unwrap_or_else(|error| panic!("ps {error}"));
    String::from_utf8_lossy(&named.stdout).trim().to_owned()
}

/// Collects the exit status of a worker this process started, as the kernel reports it.
///
/// The daemon runs in this process, so every worker it started is this process's child, and its
/// status is this process's to collect.
fn worker_exit_status(worker: &ProcessStartIdentity) -> i32 {
    let pid = rustix::process::Pid::from_raw(
        i32::try_from(worker.pid.get()).expect("a process identifier"),
    )
    .expect("a process identifier");
    let status = until("the worker to exit", || {
        rustix::process::waitpid(Some(pid), rustix::process::WaitOptions::NOHANG)
            .expect("the worker is this process's child")
            .map(|(_, status)| status)
    });
    status.exit_status().unwrap_or_else(|| {
        panic!(
            "the worker exited rather than being ended by a signal: {:?}",
            status.terminating_signal()
        )
    })
}

/// Collects the status of a worker this test killed, and requires that the kill is what ended it.
fn worker_killed(worker: &ProcessStartIdentity) {
    let pid = rustix::process::Pid::from_raw(
        i32::try_from(worker.pid.get()).expect("a process identifier"),
    )
    .expect("a process identifier");
    let status = until("the killed worker to be collected", || {
        rustix::process::waitpid(Some(pid), rustix::process::WaitOptions::NOHANG)
            .expect("the worker is this process's child")
            .map(|(_, status)| status)
    });
    assert_eq!(
        status.terminating_signal(),
        Some(libc::SIGKILL),
        "the worker was ended by the kill: {status:?}"
    );
}

/// Whether a process is this test process's own child, which it has not collected, and is still
/// the process the kernel described when it was recorded.
///
/// The parent is asked first. A child keeps its number until its parent collects it, and this
/// test collects its workers only after it is done with them, so a number established as a
/// child's cannot come to name anything else; the identity then says it is the recorded one. A
/// process table that cannot be read establishes nothing.
fn own_child(identity: &ProcessStartIdentity) -> bool {
    let mut command = std::process::Command::new("ps");
    command.args(["-o", "ppid=", "-p", &identity.pid.get().to_string()]);
    output_within(command, CLEANUP_COMMAND_DEADLINE)
        .ok()
        .and_then(|output| {
            String::from_utf8_lossy(&output.stdout)
                .trim()
                .parse::<u32>()
                .ok()
        })
        == Some(std::process::id())
        && running(identity)
}

/// Kills a worker this test's daemon started, which is this test process's own child.
///
/// The daemon runs in this process and starts each worker as a detached process, so every worker
/// is this process's child until this test collects it. Nothing else is signalled by its number.
fn kill_own_child(identity: &ProcessStartIdentity, what: &str) {
    assert!(
        own_child(identity),
        "{what} is this test process's own running child before it is killed"
    );
    rustix::process::kill_process(
        rustix::process::Pid::from_raw(i32::try_from(identity.pid.get()).expect("an identifier"))
            .expect("an identifier"),
        rustix::process::Signal::KILL,
    )
    .unwrap_or_else(|error| panic!("kills {what}: {error}"));
}

/// Whether `haystack` shows `prefix` followed by exactly `number`.
fn shows_number(haystack: &[u8], prefix: &[u8], number: u64) -> bool {
    let wanted = [prefix, number.to_string().as_bytes()].concat();
    haystack
        .windows(wanted.len())
        .enumerate()
        .any(|(at, window)| {
            window == wanted.as_slice()
                && !haystack
                    .get(at + wanted.len())
                    .is_some_and(u8::is_ascii_digit)
        })
}

/// The kernel's view of some processes, sampled from before a request until each has ended.
///
/// Every sample bounds when a process ended: one that found it running was taken before it ended,
/// and one that found it gone was taken after. Each is recorded on the side that keeps its bound
/// honest, the start of a sample that found the process running and the end of one that found it
/// gone. [`Watch::start`] returns only once a sample has found every process running, so a watch
/// that is held up afterwards can only leave the interval between the two wider; it cannot narrow
/// it or move it.
struct Watch {
    thread: std::thread::JoinHandle<Vec<Seen>>,
}

/// Between which moments the watch saw one process end, on both clocks.
#[derive(Clone, Copy, Debug)]
struct Seen {
    /// The start of the last sample that found it running.
    running: Instant,
    /// The same moment on the system clock, which the closure record and file times are in.
    running_at: SystemTime,
    /// The end of the first sample that found it gone.
    gone: Instant,
    /// The same moment on the system clock.
    gone_at: SystemTime,
}

impl Watch {
    /// Starts watching, and returns once a sample has found every process running.
    ///
    /// # Panics
    ///
    /// Panics when a process is not running when the watch begins, which everything the watch is
    /// for depends on.
    fn start(processes: Vec<ProcessStartIdentity>) -> Self {
        let (ready, began) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            let started = Instant::now();
            let mut running: Vec<Option<(Instant, SystemTime)>> = vec![None; processes.len()];
            let mut gone: Vec<Option<(Instant, SystemTime)>> = vec![None; processes.len()];
            let mut ready = Some(ready);
            while gone.iter().any(Option::is_none) && started.elapsed() < LIVENESS_DEADLINE {
                for (index, identity) in processes.iter().enumerate() {
                    if gone[index].is_some() {
                        continue;
                    }
                    let before = (Instant::now(), SystemTime::now());
                    match process_state(identity) {
                        ProcessState::Running => running[index] = Some(before),
                        ProcessState::Ended => {
                            gone[index] = Some((Instant::now(), SystemTime::now()));
                        }
                        ProcessState::Unknown { .. } => {}
                    }
                }
                // Said after the first round, whatever that round found.
                if let Some(ready) = ready.take() {
                    let _ = ready.send(running.iter().all(Option::is_some));
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            running
                .into_iter()
                .zip(gone)
                .map(|(running, gone)| {
                    let (running, running_at) = running
                        .unwrap_or_else(|| panic!("a watched process was never seen running"));
                    let (gone, gone_at) = gone.unwrap_or_else(|| {
                        panic!("a watched process was still running after {LIVENESS_DEADLINE:?}")
                    });
                    Seen {
                        running,
                        running_at,
                        gone,
                        gone_at,
                    }
                })
                .collect()
        });
        let all_running = began
            .recv_timeout(LIVENESS_DEADLINE)
            .unwrap_or_else(|_| panic!("the watch took no sample within {LIVENESS_DEADLINE:?}"));
        assert!(
            all_running,
            "every watched process was running when the watch began"
        );
        Self { thread }
    }

    /// Waits until every watched process has ended, and says when each was seen to.
    fn finish(self) -> Vec<Seen> {
        self.thread.join().unwrap_or_else(|panic| {
            let detail = panic
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| panic.downcast_ref::<&str>().map(|text| (*text).to_owned()))
                .unwrap_or_else(|| "the watch failed".to_owned());
            panic!("{detail}")
        })
    }
}

/// KR-REQ-01.01, the local leg; KR-REQ-07.52: a session created on the command line carries an
/// agent's question to its person, outlives the terminal that made it, is attached again, and ends
/// when its own shell exits.
///
/// KR-REQ-07.02: `kr new --attach`, run in a real terminal against a running daemon, creates the
/// session and attaches that terminal to it, and the session's shell reads there.
#[test]
fn a_session_made_by_kr_new_carries_a_question_outlives_its_terminal_and_ends_with_its_shell() {
    let host = Host::start();

    // KR-REQ-01.01: a person creates a session from the command line, in the terminal they are
    // using, and that terminal is attached to it. Once that attachment ends, the same window can
    // attach again.
    let (first, created) = host.create_in_window(&format!(
        "IFS= read -r selector; {kr} attach \"$selector\"; \
         printf '\\nattach-%s-%s\\n' finished \"$?\"; IFS= read -r _",
        kr = quoted(&kr()),
    ));
    let Created {
        session_id,
        display,
        listed: session,
        snapshot: created,
        worker,
        root,
    } = created;
    assert_eq!(session["state"], "live");
    assert_eq!(
        session["attachments"], 1,
        "the creating terminal is attached"
    );
    assert_eq!(session["shell_mode"], "native_compat");
    assert_eq!(session["shell"], "/bin/sh");

    // What the operating system shows: the daemon started a worker, the worker started the shell,
    // and neither belongs to the terminal that asked for them.
    let kr_new = first.kr_process();
    assert!(running(&worker) && running(&root) && running(&kr_new));
    let root_pid = u32::try_from(root.pid.get()).expect("a process identifier");
    let worker_pid = u32::try_from(worker.pid.get()).expect("a process identifier");
    let kr_new_pid = u32::try_from(kr_new.pid.get()).expect("a process identifier");
    assert_eq!(
        parent_of(root_pid),
        worker_pid,
        "the root shell is the worker's own child"
    );
    assert_eq!(
        parent_of(worker_pid),
        std::process::id(),
        "the worker was started by the control daemon"
    );
    assert!(
        !descends_from(worker_pid, kr_new_pid),
        "the worker is not a descendant of the kr new that asked for it"
    );
    assert_eq!(
        host.running_workers(),
        vec![worker_pid],
        "the process table names this host's one worker"
    );
    assert_eq!(created.attachments.len(), 1);
    let first_attachment = created.attachments[0].attachment_id;

    // KR-REQ-01.01: an agent running in the session asks its person a question through the contact
    // tools. It is started the way a person starts one, by typing its name at the prompt.
    let asking = first.mark();
    first.type_text(b"\"$PWD\"/agent; printf 'agent-%s-%s\\n' exited \"$?\"\r");
    let question = until("the agent's question to be waiting", || {
        host.questions().into_iter().next()
    });
    let agent = host.written_process("agent.pid", "the scripted agent");
    let tools = host.written_process("tools.pid", "the agent's tool server");
    let agent_pid = u32::try_from(agent.pid.get()).expect("a process identifier");
    let tools_pid = u32::try_from(tools.pid.get()).expect("a process identifier");
    assert_eq!(
        parent_of(agent_pid),
        root_pid,
        "the agent is a command the session's shell ran"
    );
    assert_eq!(
        parent_of(tools_pid),
        agent_pid,
        "and the tool server is the agent's own child"
    );
    let question_id = question["question_id"]
        .as_str()
        .expect("an identifier")
        .to_owned();
    assert_eq!(question["state"], "pending");
    assert_eq!(question["session_id"], session_id.to_string());
    assert_eq!(question["question"], "What should the release be called?");
    assert_eq!(question["unverified_agent_label"], "scripted agent");
    assert_eq!(
        question["verified_source"]["pid"],
        u64::from(tools_pid),
        "the host names the process that asked, which is the one the kernel shows: {question}"
    );
    assert_eq!(question["verified_source"]["ancestry"], true);
    assert!(
        question["verified_source"]["executable"]
            .as_str()
            .is_some_and(|executable| executable.ends_with("kr")),
        "and the executable it is running: {question}"
    );

    // KR-REQ-01.01: the person answers from another window, and the agent's wait returns exactly
    // that answer.
    let answered_now = host.kr_json(&["question", "answer", &question_id, "--text", ANSWER]);
    assert_eq!(answered_now["state"], "answered");
    let waited = host.agent_reply("answered.json");
    let result = &waited["result"];
    assert_ne!(result["isError"], true, "the wait succeeded: {waited}");
    let returned = &result["structuredContent"];
    assert_eq!(returned["question_id"], question_id);
    assert_eq!(returned["state"], "answered");
    assert_eq!(returned["answer"]["kind"], "input");
    assert_eq!(
        returned["answer"]["text"], ANSWER,
        "the wait returned exactly the answer the person gave: {waited}"
    );
    first.wait_for(
        asking,
        format!("the agent was answered: {ANSWER}").as_bytes(),
        "the agent said what it was told",
    );
    assert!(
        host.questions().is_empty(),
        "nothing is waiting for an answer any more"
    );

    // A second window attaches to watch the same session.
    let second = Window::open(
        &host,
        &format!(
            "{kr} attach --no-probe {display}; printf '\\nwatch-%s-%s\\n' finished \"$?\"; \
             IFS= read -r _",
            kr = quoted(&kr()),
        ),
    );
    second.wait_for(
        0,
        b"the agent was answered",
        "the second window was drawn the session's screen",
    );
    let watching = host.snapshot(session_id);
    assert_eq!(watching.attachments.len(), 2, "two windows are attached");
    assert_eq!(watching.attachments[0].attachment_id, first_attachment);
    let second_attachment = watching.attachments[1].attachment_id;
    let watcher = second.kr_process();

    // KR-REQ-07.52: detaching the first window from another one removes that attachment and
    // nothing else. The session, its shell, its agent and the other window all carry on.
    let detached = host.kr_json(&[
        "detach",
        &display,
        "--attachment",
        &first_attachment.to_string(),
    ]);
    assert_eq!(detached["detached"], first_attachment.to_string());
    assert_eq!(detached["remaining"], 1, "one attachment remains");
    first.wait_for(
        asking,
        b"new-finished-0",
        "kr new ended when its attachment was detached, and a detach is not a failure",
    );
    first.wait_until_put_back("the first window's terminal came back when it was detached");
    let after_detach = host.snapshot(session_id);
    assert_eq!(
        after_detach.session.state,
        kr_protocol::session::SessionState::Live
    );
    assert_eq!(
        after_detach
            .attachments
            .iter()
            .map(|attachment| attachment.attachment_id)
            .collect::<Vec<_>>(),
        vec![second_attachment],
        "the watching window's attachment is the one left"
    );
    let listed = host.only_live_session();
    assert_eq!(listed["state"], "live");
    assert_eq!(listed["attachments"], 1);
    assert!(
        !running(&kr_new),
        "the kr new process has exited: the detach ended it"
    );
    for (identity, what) in [
        (&worker, "the worker"),
        (&root, "the root shell"),
        (&agent, "the agent"),
        (&tools, "the agent's tool server"),
        (&watcher, "the watching window's kr attach"),
    ] {
        assert!(
            running(identity),
            "{what} is still running after the detach"
        );
    }

    // The agent keeps working with nobody's terminal of its own attached, and the window still
    // attached sees it happen.
    let watched = second.mark();
    host.open_gate("go-on");
    second.wait_for(
        watched,
        b"the screen as it is now",
        "the agent went on running after the detach, and the window still attached saw it",
    );

    // KR-REQ-01.01: the first window attaches again, to the same live session, and is drawn the
    // screen as it is now rather than the history that made it. The clipboard write, the bell and
    // the line that was overwritten are all in that history, and none of them is on the screen.
    let reattaching = first.mark();
    let queries = first.answer_capability_queries(reattaching);
    first.type_text(format!("{display}\r").as_bytes());
    first.answered(reattaching, queries);
    first.wait_for(
        reattaching,
        b"the screen as it is now",
        "the reattached window was drawn the session's current screen",
    );
    let drawn = first.screen.since(reattaching);
    assert!(
        contains(&drawn, b"the agent kept running after the detach"),
        "what happened while it was away is on the screen it was drawn: {}",
        String::from_utf8_lossy(&drawn).escape_debug()
    );
    assert!(
        !contains(&drawn, b"\x1b]52;"),
        "the clipboard is not written again for a window that was not there: {}",
        String::from_utf8_lossy(&drawn).escape_debug()
    );
    assert!(
        !drawn.contains(&0x07),
        "the bell does not ring again: {}",
        String::from_utf8_lossy(&drawn).escape_debug()
    );
    assert!(
        !contains(&drawn, b"a line the screen no longer shows"),
        "a line the screen no longer shows is not shown: {}",
        String::from_utf8_lossy(&drawn).escape_debug()
    );
    let reattach = first.kr_process();
    let reattached = host.snapshot(session_id);
    assert_eq!(reattached.session.session_id, session_id);
    assert_eq!(
        reattached.session.root_process.as_ref(),
        Some(&root),
        "the same shell"
    );
    assert_eq!(
        reattached.attachments.len(),
        2,
        "the watching window and the one that came back"
    );
    assert!(running(&worker), "and the same worker");

    // The agent finishes when it is told to, and the shell says how it and its tool server ended.
    host.open_gate("finish");
    first.wait_for(
        reattaching,
        b"the tool server exited with status 0",
        "the agent ended its tool server",
    );
    first.wait_for(reattaching, b"agent-exited-0", "the agent exited");
    ended(&agent, "the agent");
    ended(&tools, "the agent's tool server");

    // KR-REQ-07.52: the shell's own exit closes the session, and its exit status is the one the
    // closure records.
    let ending = first.mark();
    first.type_text(b"exit 7\r");
    let closed = host.wait_until_closed(&session_id.to_string());
    assert_eq!(closed["closure"]["reason"], "root_exit");
    assert_eq!(closed["closure"]["exit_code"], 7);
    ended(&root, "the root shell");
    assert_eq!(
        worker_exit_status(&worker),
        0,
        "the worker ended with its session, and ended cleanly"
    );
    // KR-REQ-07.52: both windows still attached are told how the session closed, and each ends with
    // the status that implies and says so. A shell that exited with status 7 failed, so each ends
    // with the general failure rather than as a lost connection. Each gets its terminal back.
    first.attachment_ended(
        ending,
        "attach-finished-",
        NOT_CLEAN,
        &exited_with(7),
        "the reattached window's attachment ended with the session",
    );
    second.attachment_ended(
        watched,
        "watch-finished-",
        NOT_CLEAN,
        &exited_with(7),
        "the watching window's attachment ended with the session",
    );
    ended(&reattach, "the reattached window's kr attach");
    ended(&watcher, "the watching window's kr attach");
    first.wait_until_put_back("the reattached window's terminal came back");
    second.wait_until_put_back("the watching window's terminal came back");

    // KR-REQ-07.52 and KR-REQ-05.05: and nothing starts it again. Attaching to it by the number it
    // was listed under is refused as a session that has closed, with how it closed, rather than
    // answered with a new one.
    host.nothing_restarts(&[session_id]);
    let refused = Window::open(
        &host,
        &format!(
            "{kr} attach {display}; printf '\\nrefused-%s-%s\\n' attach \"$?\"; IFS= read -r _",
            kr = quoted(&kr()),
        ),
    );
    refused.wait_for(
        0,
        b"refused-attach-8",
        "an attach to the closed session ended as one to a closed session",
    );
    let said = refused.screen.since(0);
    assert!(
        !contains(&said, b"SESSION_CLOSED") && contains(&said, b"has closed"),
        "and said so, without the protocol's code: {}",
        String::from_utf8_lossy(&said).escape_debug()
    );
    assert!(
        host.running_workers().is_empty(),
        "no worker was started for it"
    );
    assert_eq!(
        host.kr_json(&["list", "--include-closed"])["sessions"]
            .as_array()
            .map(Vec::len),
        Some(1),
        "and no session was created in its place"
    );
}

/// What `kr status` reports about the host's sleep for one session, as its JSON carries it.
fn power_in_status(host: &Host, display: &str) -> Value {
    host.kr_json(&["status", display])["power"].clone()
}

/// The sleep report `kr status` has for one session once the host is counting `pending` requests.
fn power_counting(host: &Host, display: &str, pending: u64) -> Value {
    until(
        &format!("the host to count {pending} pending requests in kr status"),
        || {
            let power = power_in_status(host, display);
            (power["pending_requests"] == pending).then_some(power)
        },
    )
}

/// The sleep report `kr status` has for one session once what it prints agrees with what its JSON
/// reports.
///
/// Each `kr status` is an evaluation of its own, which asks the platform for the power source and
/// for the assertion, each with a limit of its own, and a platform that is slow answers differently
/// from one evaluation to the next. The two forms agree on any evaluation that is not disturbed, so
/// the case asks again until they do.
fn power_as_printed(host: &Host, display: &str) -> Value {
    let started = Instant::now();
    loop {
        let power = power_in_status(host, display);
        let printed = host.kr(&["status", display]);
        assert!(printed.status.success(), "kr status failed");
        let printed = String::from_utf8_lossy(&printed.stdout).into_owned();
        if let Some(line) = power["description"].as_str()
            && printed.lines().any(|printed| printed == line)
        {
            return power;
        }
        assert!(
            started.elapsed() < LIVENESS_DEADLINE,
            "kr status never printed the sleep line its JSON reports; the JSON said {power}, and it \
             printed {printed}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// KR-REQ-03.27 and KR-REQ-26.16: a host whose owner has not chosen to stay awake does not, however
/// much is waiting; the owner chooses it as a validated edit that applies at once and is shown with
/// its source; an agent's open question then keeps the host awake, which `kr status` says and gives
/// the reason for; and the answer lets it go, which `kr status` says too.
///
/// A real daemon and worker, a scripted agent in a session asking one question, and `kr` for
/// everything a person does. Whether the platform confirms the assertion decides which of two
/// lines `kr status` has while the question is open, and the case asserts the one the platform's
/// own answer implies; the branch it took is printed.
#[test]
fn a_host_kept_awake_for_a_question_says_so_in_kr_status_and_lets_go_when_it_is_answered() {
    let host = Host::start();
    let (window, created) = host.create_in_window("IFS= read -r _");
    let display = created.display.clone();
    let document = kr_cli::doctor::configuration::document_path(&host.environment());

    // Offered, and never silently enabled: the host says how to choose, and an agent's question in
    // a session changes nothing about the host's sleep.
    let offered = host.kr(&["host", "power"]);
    assert!(offered.status.success(), "kr host power failed");
    let offered = String::from_utf8_lossy(&offered.stdout).into_owned();
    assert!(
        offered.contains("kr host power --set mains_only"),
        "the host says how to choose: {offered}"
    );
    window.type_text(b"\"$PWD\"/agent\r");
    let question = until("the agent's question to be waiting", || {
        host.questions().into_iter().next()
    });
    let question_id = question["question_id"]
        .as_str()
        .expect("an identifier")
        .to_owned();
    let unchosen = power_as_printed(&host, &display);
    assert_eq!(unchosen["setting"], "off", "{unchosen}");
    assert_eq!(unchosen["active"], false, "{unchosen}");
    assert_eq!(
        unchosen["pending_requests"], 0,
        "a host whose owner chose nothing is not even asked what is outstanding: {unchosen}"
    );
    assert!(
        !document.exists(),
        "nothing was chosen, so nothing was written"
    );
    // The default reads `off` and the configuration declares nothing.
    let default = host.kr_json(&["host", "power"]);
    assert_eq!(default["power"]["setting"], "off", "{default}");
    assert_eq!(default["setting_declared"], false, "{default}");

    // The owner's choice: one validated edit of the host's configuration, which the host applies
    // at once and shows with where it came from.
    let chosen = host.kr(&["host", "power", "--set", "battery_too"]);
    assert!(
        chosen.status.success(),
        "kr host power --set failed: {}",
        String::from_utf8_lossy(&chosen.stderr)
    );
    assert_eq!(
        kr_cli::doctor::configuration::load(&host.environment()).revision(),
        1,
        "one validated edit, one revision"
    );
    power_counting(&host, &display, 1);
    let held = power_as_printed(&host, &display);
    assert_eq!(held["pending_requests"], 1, "{held}");
    let line = held["description"].as_str().expect("a line").to_owned();
    println!(
        "kr status while the question was open (the platform held the assertion: {}): {line}",
        held["active"]
    );
    if held["active"] == true {
        assert_eq!(held["reason"], "pending_requests", "{held}");
        assert!(
            line.starts_with("sleep inhibited (battery_too): "),
            "{line}"
        );
        assert!(
            line.contains(InhibitionReason::PendingRequests.describe()),
            "the line gives the reason the host holds the assertion: {line}"
        );
    } else {
        assert!(
            line.starts_with(&format!(
                "sleep policy unchanged (battery_too): {}",
                kr_cli::report::PLATFORM_HELD_NOTHING
            )),
            "the line says the work justifies an assertion and the platform held none: {line}"
        );
    }
    let doctor = host.kr(&["doctor", "--json"]);
    let report: Value =
        serde_json::from_slice(&doctor.stdout).expect("kr doctor printed a document");
    let row = report["configuration"]["values"]
        .as_array()
        .and_then(|values| {
            values
                .iter()
                .find(|value| value["key"] == "sleep_inhibition")
        })
        .cloned()
        .unwrap_or_else(|| panic!("kr doctor reports the sleep setting: {report}"));
    assert_eq!(row["value"], "battery_too", "{row}");
    assert_eq!(row["source"], "host_configuration", "{row}");
    assert_eq!(row["effect"], "immediately", "{row}");
    assert_eq!(row["origin"], document.display().to_string(), "{row}");

    // The person answers, which ends the question, and the host lets go.
    let answered = host.kr_json(&["question", "answer", &question_id, "--text", ANSWER]);
    assert_eq!(answered["state"], "answered", "{answered}");
    power_counting(&host, &display, 0);
    let released = power_as_printed(&host, &display);
    assert_eq!(released["active"], false, "{released}");
    let line = released["description"].as_str().expect("a line");
    assert!(
        line.starts_with("sleep policy unchanged (battery_too): ")
            && line.ends_with(kr_cli::report::NOTHING_JUSTIFIES_AN_ASSERTION),
        "the host says that nothing justifies an assertion now: {line}"
    );

    // And choosing nothing again puts the first form back.
    let off = host.kr(&["host", "power", "--set", "off"]);
    assert!(off.status.success(), "kr host power --set off failed");
    let off = power_in_status(&host, &display);
    assert_eq!(off["setting"], "off", "{off}");
    assert_eq!(off["active"], false, "{off}");
    // A chosen `off` reads like the default, and the configuration declares it.
    let declared = host.kr_json(&["host", "power"]);
    assert_eq!(declared["power"]["setting"], "off", "{declared}");
    assert_eq!(declared["setting_declared"], true, "{declared}");
}

/// KR-REQ-07.52: end of input and a crash close a session just as its shell's own exit does, and
/// neither is started again.
#[test]
fn end_of_input_and_a_crash_each_close_their_session_and_neither_is_restarted() {
    let host = Host::start();

    // End of input: in a native_compat session Ctrl-D at the prompt is the shell's own, and the
    // shell ends there.
    let (first, input) = host.create_in_window("IFS= read -r _");
    let Created {
        session_id: ended_by_input,
        worker,
        root,
        ..
    } = input;
    let typing = first.mark();
    first.type_text(b"\x04");
    let closed = host.wait_until_closed(&ended_by_input.to_string());
    assert_eq!(closed["closure"]["reason"], "root_exit");
    assert_eq!(closed["closure"]["exit_code"], 0);
    ended(&root, "the shell that read the end of its input");
    assert_eq!(worker_exit_status(&worker), 0);
    first.attachment_ended(
        typing,
        "new-finished-",
        CLEAN,
        &exited_with(0),
        "the attachment ended with the session its shell ended cleanly",
    );
    first.wait_until_put_back("the terminal came back when the session closed");

    // A crash: the shell is killed outright, and the session closes with the signal that did it.
    // The signal is the shell's own, sent to itself from the line typed into it, so nothing here
    // signals a process by a number this test does not hold.
    let (second, crash) = host.create_in_window("IFS= read -r _");
    assert_eq!(
        crash.listed["display_number"], 2,
        "a display number is never used twice"
    );
    let Created {
        session_id: crashed,
        worker,
        root,
        ..
    } = crash;
    let crashing = second.mark();
    assert!(running(&root), "the shell is running before it is killed");
    second.type_text(b"kill -KILL $$\r");
    let closed = host.wait_until_closed(&crashed.to_string());
    assert_eq!(closed["closure"]["reason"], "root_signal");
    let signal = closed["closure"]["signal"]
        .as_str()
        .unwrap_or_else(|| panic!("the closure names the signal that ended the shell: {closed}"));
    assert_eq!(worker_exit_status(&worker), 0);
    second.attachment_ended(
        crashing,
        "new-finished-",
        NOT_CLEAN,
        &ended_by(signal),
        "the attachment ended with the session its shell crashed out of",
    );
    second.wait_until_put_back("the terminal came back when the session closed");

    // Neither is started again.
    host.nothing_restarts(&[ended_by_input, crashed]);
}

/// KR-REQ-07.52: however the shell ends, by its own exit, the end of its input or a crash, every
/// attachment is sent how the session closed and ends with the status that implies, whether the
/// session has one attachment or two; and nothing is started again.
#[test]
fn each_way_a_shell_ends_reaches_one_attachment_or_two_with_the_status_it_implies() {
    let host = Host::start();

    // Its own exit, seen by the one terminal that made the session. The shell's status is in what
    // the attachment says, and the attachment ends with the general failure: 3 is the status a lost
    // connection ends with, and a shell's own status never stands in for one of the command's.
    let (alone, exited) = host.create_in_window("IFS= read -r _");
    let exiting = alone.mark();
    alone.type_text(b"exit 3\r");
    let closed = host.wait_until_closed(&exited.session_id.to_string());
    assert_eq!(closed["closure"]["reason"], "root_exit");
    assert_eq!(closed["closure"]["exit_code"], 3);
    alone.attachment_ended(
        exiting,
        "new-finished-",
        NOT_CLEAN,
        &exited_with(3),
        "the only attachment of a session whose shell exited with status 3",
    );
    alone.wait_until_put_back("the terminal came back when the session closed");
    ended(&exited.root, "the shell that exited");
    assert_eq!(worker_exit_status(&exited.worker), 0);

    // The end of its input, seen by two: the terminal that made the session, where Ctrl-D is typed,
    // and one that only watches. A shell that read the end of its input after a command that
    // succeeded exits with status 0, which is a clean end for both.
    let (typing, input) = host.create_in_window("IFS= read -r _");
    let watching = watcher(&host, &input.display);
    let (typed, watched) = (typing.mark(), watching.mark());
    typing.type_text(b"\x04");
    let closed = host.wait_until_closed(&input.session_id.to_string());
    assert_eq!(closed["closure"]["reason"], "root_exit");
    assert_eq!(closed["closure"]["exit_code"], 0);
    for (window, mark, marker, what) in [
        (
            &typing,
            typed,
            "new-finished-",
            "the terminal the end of input was typed into",
        ),
        (
            &watching,
            watched,
            "watch-finished-",
            "the terminal that watched",
        ),
    ] {
        window.attachment_ended(mark, marker, CLEAN, &exited_with(0), what);
        window.wait_until_put_back(what);
    }
    ended(&input.root, "the shell that read the end of its input");
    assert_eq!(worker_exit_status(&input.worker), 0);

    // A crash, seen by two: the shell is killed outright while both terminals are attached. The
    // signal is the shell's own, sent to itself from the line typed into it, so nothing here
    // signals a process by a number this test does not hold.
    let (making, crash) = host.create_in_window("IFS= read -r _");
    let onlooker = watcher(&host, &crash.display);
    let (made, looked) = (making.mark(), onlooker.mark());
    making.type_text(b"kill -KILL $$\r");
    let closed = host.wait_until_closed(&crash.session_id.to_string());
    assert_eq!(closed["closure"]["reason"], "root_signal");
    let signal = closed["closure"]["signal"]
        .as_str()
        .unwrap_or_else(|| panic!("the closure names the signal that ended the shell: {closed}"));
    for (window, mark, marker, what) in [
        (
            &making,
            made,
            "new-finished-",
            "the terminal that made the crashed session",
        ),
        (
            &onlooker,
            looked,
            "watch-finished-",
            "the terminal that watched it",
        ),
    ] {
        window.attachment_ended(mark, marker, NOT_CLEAN, &ended_by(signal), what);
        window.wait_until_put_back(what);
    }
    assert_eq!(worker_exit_status(&crash.worker), 0);

    host.nothing_restarts(&[exited.session_id, input.session_id, crash.session_id]);
}

/// A connection that ends without a closure is still a lost connection: when a worker is killed
/// outright it tells nobody anything, and each attachment ends with the status that says its
/// connection was lost. The host records the closure the worker could not, and nothing is started
/// again.
#[test]
fn a_connection_lost_without_a_closure_still_ends_each_attachment_as_a_lost_connection() {
    let host = Host::start();
    let (making, created) = host.create_in_window("IFS= read -r _");
    let onlooker = watcher(&host, &created.display);
    let (made, looked) = (making.mark(), onlooker.mark());
    kill_own_child(&created.worker, "the worker");
    for (window, mark, marker, what) in [
        (
            &making,
            made,
            "new-finished-",
            "the terminal that made the session",
        ),
        (
            &onlooker,
            looked,
            "watch-finished-",
            "the terminal that watched it",
        ),
    ] {
        window.attachment_ended(mark, marker, CONNECTION_LOST, CONNECTION_ENDED, what);
        window.wait_until_put_back(what);
    }
    worker_killed(&created.worker);
    let closed = host.wait_until_closed(&created.session_id.to_string());
    assert_eq!(
        closed["closure"]["reason"], "worker_crash",
        "the host recorded how the session ended, since its worker could not: {closed}"
    );
    ended(&created.root, "the shell of the worker that was killed");
    host.nothing_restarts(&[created.session_id]);
}

/// How long a refusal is given to reach the attachment once `kr` has read the line it refuses.
///
/// Nothing outside shows that it has arrived. A refusal still on its way when the worker goes
/// changes nothing that is checked: a connection lost without a closure ends the same way either
/// way, so this only decides how often the refusal is part of what is shown.
const REFUSAL_SETTLE: Duration = Duration::from_millis(300);

/// One session refuses a line because it is closing, and then loses its worker before it says how
/// it closed.
///
/// Returns the session, and what was missed when the machine took the grace period up before the
/// worker could be killed inside it: the worker then finishes the closure, and nothing is shown.
fn refused_then_killed(host: &Host) -> (SessionId, Result<(), String>) {
    let (window, created) = host.create_in_window("IFS= read -r _");
    // The shell ignores the request to stop, so the session stays closing for its grace period.
    let preparing = window.mark();
    window.type_text(b"trap '' HUP TERM; printf 'kr-%s\\n' trapped\r");
    window.wait_for(
        preparing,
        b"kr-trapped",
        "the shell set itself to ignore the request to stop",
    );
    let kr_new = window.kr_process();
    let before_close = window.mark();
    let requested = Instant::now();
    let accepted = host.kr_json(&["close", &created.display]);
    assert_eq!(accepted["state"], "closing");
    // The line is refused, and the terminal it was typed into stays, waiting for the closure.
    window.type_text(b"touch typed-while-closing\r");
    window.wait_until_read("kr to read the line typed while the session was closing");
    std::thread::sleep(REFUSAL_SETTLE);
    if requested.elapsed() + RECORD_ALLOWANCE >= GRACE_PERIOD {
        // The worker is about to finish the closure it owes the attachment. What happens next is
        // that closure reaching it, which the other tests show; it is let finish and nothing is
        // counted.
        window.attachment_ended(
            before_close,
            "new-finished-",
            CLEAN,
            CLOSED_ON_REQUEST,
            "the attachment of a close the worker finished",
        );
        host.wait_until_closed(&created.session_id.to_string());
        assert_eq!(worker_exit_status(&created.worker), 0);
        return (
            created.session_id,
            Err(format!(
                "the worker could not be killed until {:?} into its grace period",
                requested.elapsed()
            )),
        );
    }
    assert!(
        running(&kr_new),
        "the attachment the line was typed into is still waiting for the closure"
    );
    kill_own_child(
        &created.worker,
        "the worker, before it says how its session closed",
    );
    window.attachment_ended(
        before_close,
        "new-finished-",
        CONNECTION_LOST,
        CONNECTION_ENDED,
        "the attachment that was refused a line and then lost its worker",
    );
    window.wait_until_put_back("the terminal came back when its connection was lost");
    worker_killed(&created.worker);
    // The shell ignores the hangup its terminal's end brought, but not the end of input that
    // comes with it: an interactive shell whose terminal has gone reads the end of its input and
    // exits. Nothing here signals it.
    ended(&created.root, "the shell that ignored the request to stop");
    let closed = host.wait_until_closed(&created.session_id.to_string());
    assert_eq!(closed["state"], "closed");
    assert!(
        !host.work.join("typed-while-closing").exists(),
        "the refused line never reached the shell"
    );
    (created.session_id, Ok(()))
}

/// A connection lost without a closure is a lost connection even after the session refused the
/// attachment's input because it was closing: a refusal says the session had begun to close, not
/// how it ended, and a worker that goes before it says so could have gone for any reason.
#[test]
fn an_attachment_refused_while_closing_that_then_loses_its_worker_ends_as_a_lost_connection() {
    let host = Host::start();
    let mut sessions = Vec::new();
    let mut missed = Vec::new();
    for attempt in 1..=CLOSE_ATTEMPTS {
        let (session_id, observed) = refused_then_killed(&host);
        sessions.push(session_id);
        match observed {
            Ok(()) => {
                host.nothing_restarts(&sessions);
                return;
            }
            Err(reason) => {
                eprintln!("attempt {attempt} shows nothing either way: {reason}");
                missed.push(reason);
            }
        }
    }
    panic!(
        "the worker could not be killed inside the grace period in any of {CLOSE_ATTEMPTS} \
         attempts: {missed:?}"
    );
}

/// How long a worker waits for an attachment that is not reading to be sent the closure.
const NOTICE_BOUND: Duration = kr_worker::runtime::CLOSURE_NOTICE_TIMEOUT;

/// How far a moment this test measures may fall short of the bound and still be on its far side.
///
/// A sample that finds the worker gone comes a moment after it went.
const BOUND_SLACK: Duration = Duration::from_millis(500);

/// What a worker may take beyond its bound to end, counted from the earliest moment its session
/// can have become closed, for its end to count as held to the bound.
const EXIT_ALLOWANCE: Duration = Duration::from_secs(2);

/// How far past its bound a worker may still be running, counted the same way, before the test
/// takes it that the worker does not keep to its bound.
///
/// This is a watchdog, and it rests on an assumption about the host: that no machine this suite
/// runs on starts a worker's wait, or ends the worker once the wait is over, this late. Nothing
/// outside the worker sees when the wait begins, so a late end cannot be told from a late start;
/// between the allowance and this limit an attempt shows nothing either way, and a worker that
/// waits too long every time is missed in every attempt, which fails the test all the same. The
/// limit applies only to an attempt whose readings of `kr status` place the closure. One they
/// cannot place shows nothing either way, and the watch's own liveness bound still fails a worker
/// that never ends.
///
/// The bound itself is measured in the worker's own closure tests
/// (`crates/kr-worker/tests/closure.rs`, Unix only). They start the same wait the worker makes
/// before it exits, so they know when it began: it holds for the whole bound, and it ends within
/// a scheduling allowance of a timer set to that bound as the wait began. This test keeps what
/// only a real worker process shows: that it waits, and that it ends.
const EXIT_LIMIT: Duration = Duration::from_secs(10);

/// How closely the readings of `kr status` have to place the moment the session became closed for
/// the worker's end to be measured from it.
const PLACEMENT: Duration = Duration::from_secs(1);

/// One session closes while two of its attachments have stopped reading.
///
/// Returns the session, and what was missed when this test was not scheduled at a moment a check
/// depends on. Such a session shows nothing either way; a check that what was seen contradicts
/// fails here.
///
/// The worker begins its wait a moment after its session becomes closed, which is after the
/// record is written durably; the record's own time is taken before that write, which on a busy
/// machine can be seconds earlier. So the wait cannot begin before the record's time, and nothing
/// the worker owes can end it sooner than that time and the bound. The readings of `kr status`
/// place the moment the session became closed between the last one that found it open and the one
/// that found it closed. Measured from the earlier of the two, an end within the bound and an
/// allowance is held to the bound, and where the readings place the moment a worker still running
/// long after that fails; an end in between, or readings too far apart to place the moment, shows
/// nothing either way.
///
/// Both connections are made to hold far more output than any local transport this product runs
/// on holds: two megabytes, where a socket or a pipe takes a few hundred kilobytes at the most. A
/// transport that took it all would let a correct worker send both closures and end at once, and
/// the check that the worker is still waiting would then fail rather than pass: a wrong premise
/// shows as a failure here, never as a pass. How much a stalled connection holds is set on the
/// worker's side, which a separate worker process keeps to itself. The worker's own closure tests
/// serve on a transport whose buffer they set and watch the delivery stop part way through a frame
/// before they rely on it.
fn stalled_attachments(host: &Host) -> (SessionId, Result<(), String>) {
    let created = host.create_invisible();
    let gate = host.work.join("flood");
    let _ = std::fs::remove_file(&gate);
    make_fifo(&gate);
    // The client that never reads again is the one that types. A client waiting for the answer to
    // what it typed reads whatever arrives first, so the output waits behind a gate until that
    // answer is in: from then on neither client reads anything until the session has closed.
    let mut never = Stalling::attach(host, created.session_id, true);
    let mut resuming = Stalling::attach(host, created.session_id, false);
    let watch = Watch::start(vec![created.worker.clone()]);
    let mut missed = Vec::new();
    never.type_bytes(
        host,
        format!(
            "read -r _ < \"$PWD\"/flood; printf 'kr-%s\\n' flood-begins; \
             head -c {GENERATED_COUNT} /dev/zero | tr '\\0' '\\101'; exit 0\r"
        )
        .as_bytes(),
    );
    host.open_gate("flood");
    let (closed, open_at, seen) = host.observe_closing(&created.session_id.to_string());
    assert_eq!(closed["closure"]["reason"], "root_exit");
    assert_eq!(closed["closure"]["exit_code"], 0);
    let recorded = UNIX_EPOCH
        + Duration::from_millis(
            closed["closure"]["closed_at_ms"]
                .as_u64()
                .expect("the closure says when"),
        );
    let since = |moment: SystemTime| moment.duration_since(recorded).unwrap_or_default();
    // The earliest moment the session can have become closed.
    let became = open_at.map_or(recorded, |open| open.max(recorded));
    let placed = seen.duration_since(became).unwrap_or_default() <= PLACEMENT;
    let after_became = |moment: SystemTime| moment.duration_since(became).unwrap_or_default();
    // KR-REQ-07.52: the worker is still there, because it owes both clients how the session
    // closed; and the client that reads again is sent all the output it was owed and then the
    // closure.
    let still_there = running(&created.worker);
    let looked = SystemTime::now();
    if still_there {
        match resuming.read_to_the_end(host) {
            Found::Closure {
                record,
                longest,
                span,
            } => {
                assert_eq!(record.session_id, created.session_id);
                assert_eq!(record.reason, ClosureReason::RootExit);
                assert_eq!(
                    record.root_exit_code.as_ref().map(|code| code.get()),
                    Some(0)
                );
                assert_eq!(
                    longest, GENERATED_COUNT,
                    "the closure came after the whole of the output, in one piece"
                );
                assert!(
                    matches!(span, Span::Continuous(_)),
                    "and after the output from its marker on as one continuous span: {span:?}"
                );
            }
            Found::Ended { at, error, longest } => {
                assert!(
                    since(at) + BOUND_SLACK >= NOTICE_BOUND,
                    "the connection of the client that read again ended {:?} after the closure's \
                     record, before the worker's bound, with no closure after a run of {longest}: \
                     {error}",
                    since(at)
                );
                missed.push(format!(
                    "the client that read again was still reading {:?} after the closure's \
                     record, at the worker's bound",
                    since(at)
                ));
            }
            Found::Malformed(error) => {
                panic!("the client that read again was sent something that did not decode: {error}")
            }
            Found::Undecodable(error) => {
                panic!("the client that read again was sent a closure that did not decode: {error}")
            }
            Found::Silent => panic!(
                "nothing ended the stream of the client that read again within \
                 {LIVENESS_DEADLINE:?}"
            ),
        }
    } else {
        assert!(
            since(looked) + BOUND_SLACK >= NOTICE_BOUND,
            "the worker had gone {:?} after the closure's record, while it still owed two \
             attachments how",
            since(looked)
        );
        missed.push(format!(
            "the worker was first looked for {:?} after the closure's record, at its bound",
            since(looked)
        ));
    }
    // The worker waited its bound for the client that never read again, and not longer: the watch
    // places its end between its last running sample and its first gone one.
    let end = watch.finish()[0];
    assert!(
        since(end.gone_at) + BOUND_SLACK >= NOTICE_BOUND,
        "the worker had gone {:?} after the closure's record, before its bound, while a client \
         still owed the closure had not read it",
        since(end.gone_at)
    );
    if placed {
        assert!(
            after_became(end.running_at) <= NOTICE_BOUND + EXIT_LIMIT,
            "the worker was still running {:?} after its session became closed, long past its \
             bound",
            after_became(end.running_at)
        );
    } else {
        missed.push(format!(
            "the readings of kr status could not place when the session became closed: between \
             {:?} and {:?} after the closure's record",
            since(became),
            since(seen)
        ));
    }
    if since(end.running_at) + BOUND_SLACK < NOTICE_BOUND
        || after_became(end.gone_at) > NOTICE_BOUND + EXIT_ALLOWANCE
    {
        missed.push(format!(
            "the worker's end lay between {:?} and {:?} after the closure's record, which the \
             watch could not hold to the bound",
            since(end.running_at),
            since(end.gone_at)
        ));
    }
    assert_eq!(worker_exit_status(&created.worker), 0);
    // What the client that never read again finds is the output it could take and then the end
    // of its connection, with no closure after them.
    match never.read_to_the_end(host) {
        Found::Ended { .. } => {}
        Found::Closure {
            record, longest, ..
        } => panic!(
            "the client that never read again was sent the closure after a run of {longest}: \
             {record:?}"
        ),
        Found::Malformed(error) => panic!(
            "the client that never read again was sent something that did not decode: {error}"
        ),
        Found::Undecodable(error) => panic!(
            "the client that never read again was sent a closure that did not decode: {error}"
        ),
        Found::Silent => panic!(
            "nothing ended the stream of the client that never read again within \
             {LIVENESS_DEADLINE:?}"
        ),
    }
    ended(&created.root, "the shell that exited");
    (
        created.session_id,
        if missed.is_empty() {
            Ok(())
        } else {
            Err(missed.join("; "))
        },
    )
}

/// KR-REQ-07.52: a worker whose session has closed stays until an attachment that had stopped
/// reading has been sent the closure, and does not stay past its bound for one that never reads
/// again.
#[test]
fn a_worker_waits_for_an_attachment_that_stopped_reading_but_not_past_its_bound() {
    let host = Host::start();
    let mut sessions = Vec::new();
    let mut missed = Vec::new();
    for attempt in 1..=CLOSE_ATTEMPTS {
        let (session_id, observed) = stalled_attachments(&host);
        sessions.push(session_id);
        match observed {
            Ok(()) => {
                host.nothing_restarts(&sessions);
                return;
            }
            Err(reason) => {
                eprintln!("attempt {attempt} shows nothing either way: {reason}");
                missed.push(reason);
            }
        }
    }
    panic!(
        "the moments the checks depend on were missed in each of {CLOSE_ATTEMPTS} attempts: {missed:?}"
    );
}

/// One explicit close of a new session, watched from before the request.
///
/// Returns the session, and what the watch missed when it was not scheduled at a moment a check
/// depends on: such a close shows nothing either way, and the caller watches another. A check that
/// what was seen contradicts fails here.
fn close_explicitly(host: &Host) -> (SessionId, Result<(), String>) {
    for left in ["stubborn.pid", "last-tick", "last-tick.partial", "asked"] {
        let _ = std::fs::remove_file(host.work.join(left));
    }
    let (window, created) = host.create_in_window("IFS= read -r _");
    let Created {
        session_id,
        display,
        worker,
        root,
        ..
    } = created;
    let mut missed = Vec::new();

    // A second window watches and never types, so it stays attached for as long as the worker is
    // there to send it anything.
    let watching = Window::open(
        host,
        &format!(
            "{kr} attach --no-probe {display}; printf '\\nwatch-%s-%s\\n' finished \"$?\"; \
             IFS= read -r _",
            kr = quoted(&kr()),
        ),
    );
    watching.wait_for(
        0,
        PROMPT.as_bytes(),
        "the watching window was drawn the session's screen",
    );

    // The shell ignores the request to stop, and so does a job of its, which also says when it is
    // asked and counts until it is forced. The job starts first: a signal a shell ignores is
    // ignored by everything it starts after, and then the job could not say it had been asked.
    let preparing = window.mark();
    window.type_text(b"\"$PWD\"/stubborn & trap '' HUP TERM; printf 'stubborn-%s\\n' ready\r");
    window.wait_for(
        preparing,
        b"stubborn-ready",
        "the shell set itself to ignore the request to stop",
    );
    let job = host.written_process("stubborn.pid", "the job that ignores the request to stop");
    // What the checks below read from the job is on record before the close is asked for, or it is
    // read as optional and its absence leaves the close unobserved: the job's identifier above, the
    // first number it publishes here, which a rename only ever replaces, and `asked` further on.
    until("the job to publish its first number", || {
        std::fs::read_to_string(host.work.join("last-tick"))
            .ok()
            .and_then(|text| text.trim().parse::<u64>().ok())
    });
    let kr_new = window.kr_process();
    assert!(running(&root) && running(&job) && running(&kr_new));

    // KR-REQ-07.53: the answer to the close is the session already closing, with its closure being
    // recorded durably.
    let watch = Watch::start(vec![root.clone(), job.clone()]);
    let before_close = window.mark();
    let requested = Instant::now();
    let accepted = host.kr_json(&["close", &display]);
    assert_eq!(accepted["state"], "closing");
    assert_eq!(accepted["durability"], "durable");

    // KR-REQ-07.53: from then on input is refused. The shell is still running and reading, and this
    // line would create a file if it reached it. The attachment that carries it is refused it, stays
    // until the closure arrives, and ends with the status the closure implies, saying that what was
    // typed went nowhere.
    let typed_while_attached = running(&kr_new);
    window.type_text(b"touch typed-while-closing\r");
    let status = host.kr_json(&["status", &display]);
    let status_read = Instant::now();
    // Looked for from before the close: the attachment cannot end before it.
    let attachment_exit = window.exit_status_after(
        before_close,
        "new-finished-",
        "the attachment the line was typed into to end",
    );
    let seen = watch.finish();
    let (shell_seen, job_seen) = (seen[0], seen[1]);
    assert_ne!(
        status["state"], "live",
        "a session being closed never reads as live again"
    );
    if shell_seen.running >= status_read {
        assert_eq!(
            status["state"], "closing",
            "a client reading the session while its shell still runs reads it closing"
        );
    } else {
        missed.push("the shell was not seen running once the status had been read".to_owned());
    }
    // A close somebody asked for is a clean end, so the attachment ends successfully, and says how
    // the session closed.
    let told = window.screen.since(before_close);
    assert_eq!(
        attachment_exit,
        CLEAN,
        "the attachment the line was typed into ended with the closure's own status: {}",
        String::from_utf8_lossy(&told).escape_debug()
    );
    assert!(
        contains(&told, CLOSED_ON_REQUEST),
        "and said the session was closed on request: {}",
        String::from_utf8_lossy(&told).escape_debug()
    );
    if typed_while_attached && shell_seen.running >= status_read {
        assert!(
            contains(
                &told,
                b"what was typed while it was closing was not delivered"
            ),
            "the attachment was refused the line while the shell still ran, and said so: {}",
            String::from_utf8_lossy(&told).escape_debug()
        );
    } else {
        missed.push(
            "the line was not typed while the attachment was there, or the shell was not seen \
             running after it"
                .to_owned(),
        );
    }

    // KR-REQ-07.53: five seconds are allowed, and then what is left is forced. The request to stop
    // was sent no earlier than the close and no later than the moment the job recorded being asked;
    // each process ended after its last running sample and before its first gone one. So the grace
    // each was given lies between two bounds, and those have to hold it to the five seconds. A job
    // that was held up until the force came never recorded being asked: that leaves the grace
    // bounded from one side only, which can still show an early stop but nothing else.
    let asked_at = std::fs::metadata(host.work.join("asked"))
        .and_then(|about| about.modified())
        .ok();
    if asked_at.is_none() {
        missed.push("the job did not record being asked to stop before it was forced".to_owned());
    }
    for (seen, what) in [(shell_seen, "the shell"), (job_seen, "its job")] {
        let at_most = seen.gone.duration_since(requested);
        assert!(
            at_most + RESOLUTION >= GRACE_PERIOD,
            "{what} was gone at most {at_most:?} after the request to stop, before the five \
             seconds were up"
        );
        let Some(asked_at) = asked_at else {
            continue;
        };
        let at_least = seen.running_at.duration_since(asked_at).unwrap_or_default();
        assert!(
            at_least <= GRACE_PERIOD + GRACE_TOLERANCE,
            "{what} was still running at least {at_least:?} after the request to stop: the force \
             came well after the five seconds"
        );
        if at_least + RESOLUTION < GRACE_PERIOD || at_most > GRACE_PERIOD + GRACE_TOLERANCE {
            missed.push(format!(
                "{what}'s grace lay between {at_least:?} and {at_most:?}, and the watch could not \
                 hold it to the five seconds"
            ));
        }
    }

    // KR-REQ-07.53: the final status: why the session closed, what it ended and how, recorded
    // durably.
    let closed = host.wait_until_closed(&session_id.to_string());
    assert_eq!(closed["closure"]["reason"], "close_requested");
    assert_eq!(closed["closure"]["durability"], "durable");
    let record = host.closure(session_id);
    for (identity, what) in [(&root, "the shell"), (&job, "its job")] {
        let terminated = record
            .terminated
            .iter()
            .find(|process| &process.identity == identity)
            .unwrap_or_else(|| panic!("the closure names {what} among what it ended: {record:?}"));
        assert!(
            terminated.forced,
            "{what} needed force after the grace period, and the record says so"
        );
    }
    assert!(
        record.root_signal.is_present(),
        "the record names the signal that ended the shell: {record:?}"
    );

    // KR-REQ-07.53: output drains for up to two seconds after the owned processes have stopped, and
    // then the final status is recorded. The last of them stopped after the later of their last
    // running samples and before the later of their first gone ones, and the worker took the
    // record's time within the millisecond that time names; the drain lies between the two bounds
    // that makes. That the record was written durably is what its durability says, checked above.
    let recorded_from = UNIX_EPOCH + Duration::from_millis(record.closed_at_ms.get());
    let recorded_until = recorded_from + Duration::from_millis(1);
    let stopped_after = shell_seen.running_at.max(job_seen.running_at);
    let stopped_before = shell_seen.gone_at.max(job_seen.gone_at);
    let longest = recorded_until
        .duration_since(stopped_after)
        .unwrap_or_else(|_| {
            panic!(
                "the final status was recorded before the last owned process stopped: {record:?}"
            )
        });
    let shortest = recorded_from.duration_since(stopped_before).ok();
    assert!(
        shortest.is_none_or(|shortest| shortest <= DRAIN_PERIOD + RECORD_ALLOWANCE),
        "the final status was recorded at least {shortest:?} after the last owned process \
         stopped, beyond the two seconds output may drain for"
    );
    if shortest.is_none() || longest > DRAIN_PERIOD + RECORD_ALLOWANCE {
        missed.push(format!(
            "the drain lay between {shortest:?} and {longest:?}, and the watch could not place it"
        ));
    }

    // What the job wrote while it was being stopped reached the window still attached, and so did
    // the last number it had published, which it had written to the terminal first. Then the
    // closure did, and the window ended with its status.
    watching.attachment_ended(
        0,
        "watch-finished-",
        CLEAN,
        CLOSED_ON_REQUEST,
        "the watching window's attachment ended with the session",
    );
    let last_tick: u64 = std::fs::read_to_string(host.work.join("last-tick"))
        .expect("the job published the numbers it wrote")
        .trim()
        .parse()
        .expect("a number, published whole");
    let shown = watching.screen.since(0);
    // A job that recorded being asked had already said so on the terminal.
    if asked_at.is_some() {
        assert!(
            contains(&shown, b"the job was asked to stop"),
            "what the job wrote when it was asked to stop reached the window still attached: {}",
            String::from_utf8_lossy(&shown).escape_debug()
        );
    }
    assert!(
        shows_number(&shown, b"tick-", last_tick),
        "and so did the last number it published, tick-{last_tick}: {}",
        String::from_utf8_lossy(&shown).escape_debug()
    );
    assert!(
        !host.work.join("typed-while-closing").exists(),
        "the line typed after the close was accepted never reached the shell"
    );

    // The final status is what every later client reads, and asking again changes nothing.
    let again = host.kr_json(&["close", &display]);
    assert_eq!(again["state"], "closed");
    let read_again = host.kr_json(&["status", &session_id.to_string()]);
    assert_eq!(read_again["closure"], closed["closure"]);
    assert_eq!(worker_exit_status(&worker), 0);
    (
        session_id,
        if missed.is_empty() {
            Ok(())
        } else {
            Err(missed.join("; "))
        },
    )
}

/// KR-REQ-07.53: `kr close` answers with the session closing and refuses input from then on, allows
/// what the session owns five seconds, forces what is left, drains its output for up to two more
/// seconds and records the final status every later client reads. KR-REQ-07.52: nothing restarts
/// it.
#[test]
fn kr_close_is_closing_at_once_then_grace_force_drain_and_a_final_status() {
    let host = Host::start();
    let mut closed = Vec::new();
    let mut missed = Vec::new();
    let started = Instant::now();
    // Another close is watched for as long as the last one showed nothing either way: what ends
    // this is a close the watch saw in full, or the liveness bound on a watch that never does.
    loop {
        let (session_id, observed) = close_explicitly(&host);
        closed.push(session_id);
        match observed {
            Ok(()) => {
                // KR-REQ-07.52: and nothing starts any of them again.
                host.nothing_restarts(&closed);
                return;
            }
            Err(reason) => {
                eprintln!(
                    "close {} shows nothing either way, because the watch missed a moment it \
                     depends on: {reason}",
                    closed.len()
                );
                missed.push(reason);
            }
        }
        assert!(
            started.elapsed() < LIVENESS_DEADLINE,
            "the watch missed a moment the checks depend on in each of {} closes in {:?}; the \
             last three: {:?}",
            closed.len(),
            started.elapsed(),
            &missed[missed.len().saturating_sub(3)..]
        );
    }
}

/* ------------------------------------------------------------------------------------------ */
/* A worker of another build                                                                   */
/* ------------------------------------------------------------------------------------------ */

/// How long `kr attach` is given to say that it cannot show a session whose worker is of another
/// build, and to stop.
///
/// Saying so takes the worker's answer to the hello and its proof, which take milliseconds; the
/// bound is for a loaded machine. A `kr` still running at the end of it is waiting for a screen it
/// cannot read, and has said nothing about why.
const OTHER_BUILD_BOUND: Duration = Duration::from_secs(20);

/// The display number a worker of another build publishes its session under: far above any the
/// daemon gives out in one test.
const OTHER_BUILD_DISPLAY: u64 = 900;

/// What a worker of another build says about itself in its answer to the hello.
#[derive(Clone, Debug)]
enum Stated {
    /// Nothing, as a worker of a build before the statement says: its answer to the hello names no
    /// build, and every screen it sends opens with the reset that build wrote.
    Nothing,
    /// A build. The worker sends that build's screens: this build's when the two protocol
    /// versions share a compatibility level, and otherwise the reset an earlier build wrote.
    Build(kr_protocol::local::LocalBuild),
    /// A worker that takes a connection and never answers it.
    Silent,
}

impl Stated {
    /// Whether a `kr` of this build can read the screens this worker sends.
    fn readable(&self) -> bool {
        match self {
            Self::Nothing | Self::Silent => false,
            Self::Build(build) => build
                .protocol_version
                .shares_frames_with(kr_protocol::hello::PACKAGE_VERSION),
        }
    }
}

/// The build identifier a worker of another build states.
fn another_worker_build(
    protocol_version: kr_protocol::hello::PackageVersion,
) -> kr_protocol::local::LocalBuild {
    kr_protocol::local::LocalBuild {
        build_id: BuildId::new("kr-worker/0.1.0").expect("a build identifier"),
        protocol_version,
    }
}

/// The reset that opens a screen, as a worker of an earlier build writes it: before a screen named
/// the revision of the window it is drawn for, so without that member.
#[derive(serde::Serialize)]
struct EarlierReset {
    projection_generation: kr_protocol::scalars::U64,
    cursor: kr_protocol::scalars::U64,
    reason: kr_protocol::projection::ProjectionResetReason,
}

/// A worker of another build, serving a session the daemon never created.
///
/// A worker outlives an upgrade, so a `kr` of this build can meet one. This one publishes its
/// descriptor where `kr` looks for a session's, proves itself with a key of its own as a session's
/// worker does, and answers an attach, the input lease and a subscription the way a worker does.
/// What sets it apart is what it states about its build, and the screens it sends.
struct AnotherBuild {
    environment: EnvironmentPaths,
    session_id: SessionId,
    /// Every method a client asked of it, in the order asked.
    asked: Arc<Mutex<Vec<String>>>,
    /// The runtime its endpoint is served on; the endpoint goes with it.
    runtime: Option<tokio::runtime::Runtime>,
}

impl AnotherBuild {
    /// Publishes a session under [`OTHER_BUILD_DISPLAY`] and serves it as a worker that states
    /// `stated`.
    fn start(host: &Host, stated: Stated) -> Self {
        use kr_protocol::hello::PROTOCOL_VERSION;
        use kr_protocol::session::DisplayNumber;
        use kr_protocol::worker::WorkerDescriptor;

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("a runtime for the worker");
        let environment = host.environment();
        let session_id = SessionId::new(kr_ipc::new_uuid());
        let boot = kr_ipc::identity::boot_identity().expect("a boot identity");
        let process =
            kr_ipc::identity::current_process_start_identity().expect("a process identity");
        let identity = Arc::new(
            kr_ipc::verify::WorkerIdentity::generate(
                session_id,
                SessionEpoch::V1,
                boot.clone(),
                process.clone(),
                PROTOCOL_VERSION,
            )
            .expect("a session key"),
        );
        let display = DisplayNumber::new(OTHER_BUILD_DISPLAY);
        let endpoint = environment.worker_endpoint(display).expect("an endpoint");
        let descriptor = WorkerDescriptor {
            session_id,
            session_epoch: SessionEpoch::V1,
            environment_id: host.tree().environment_id(),
            display_number: display,
            boot_identity: boot,
            process_start_identity: process,
            protocol_version: PROTOCOL_VERSION,
            endpoint: endpoint.as_text(),
            worker_public_key: *identity.public_key(),
            worker_profile: kr_protocol::identity::WorkerProfile::HeadlessUser,
            published_at_ms: kr_protocol::scalars::TimestampMs::new(0),
        };
        let listener = {
            let _entered = runtime.enter();
            Listener::bind(&endpoint).expect("binds the endpoint")
        };
        kr_ipc::descriptor::publish(&environment, &descriptor).expect("publishes the descriptor");
        let asked = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&asked);
        runtime.spawn(async move {
            while let Ok((connection, peer)) = listener.accept().await {
                tokio::spawn(serve_as_another_build(
                    connection,
                    peer,
                    descriptor.clone(),
                    Arc::clone(&identity),
                    stated.clone(),
                    Arc::clone(&recorded),
                ));
            }
        });
        Self {
            environment,
            session_id,
            asked,
            runtime: Some(runtime),
        }
    }

    /// Every method a client has asked of this worker so far.
    fn asked(&self) -> Vec<String> {
        self.asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl Drop for AnotherBuild {
    fn drop(&mut self) {
        let _ = kr_ipc::descriptor::retire(&self.environment, self.session_id);
        // Dropped, not shut down in the background: the endpoint is free once this returns, so a
        // case that starts another worker on the same display next finds nobody listening.
        drop(self.runtime.take());
    }
}

/// Serves one connection as a worker of another build does.
async fn serve_as_another_build(
    connection: kr_ipc::endpoint::Connection,
    peer: kr_ipc::peer::PeerIdentity,
    descriptor: kr_protocol::worker::WorkerDescriptor,
    identity: Arc<kr_ipc::verify::WorkerIdentity>,
    stated: Stated,
    asked: Arc<Mutex<Vec<String>>>,
) {
    use kr_protocol::attachment::{
        AttachmentSummary, GeometryState, PresentationReason, TerminalPresentationMode,
    };
    use kr_protocol::envelope::{Notification, Outcome, ParamsValue, Response};
    use kr_protocol::hello::{ActionWindow, PROTOCOL_VERSION};
    use kr_protocol::ids::{
        ActionWindowId, AttachmentOrdinal, ConnectionId, EventSequence, EventType, GeometryEpoch,
        StreamId,
    };
    use kr_protocol::local::{LocalHelloAck, LocalRole};
    use kr_protocol::scalars::{DurationMs, TimestampMs, U64};

    let (mut reader, mut writer) =
        kr_ipc::framed::split(connection, kr_protocol::frame::StreamKind::Control);
    if matches!(stated, Stated::Silent) {
        // Held open, and answered with nothing.
        std::future::pending::<()>().await;
    }
    let Ok(ControlFrame::Hello(hello)) = reader.read_message::<ControlFrame>().await else {
        return;
    };
    let connection_id = ConnectionId::new(kr_ipc::new_uuid());
    let acknowledgement = LocalHelloAck {
        selected_version: PROTOCOL_VERSION,
        role: LocalRole::Worker,
        connection_id,
        environment_id: descriptor.environment_id,
        boot_identity: descriptor.boot_identity.clone(),
        peer: peer.to_wire(),
        action_window: ActionWindow {
            action_window_id: ActionWindowId::new("another-build").expect("a window identifier"),
            connection_id,
            boot_epoch: kr_ipc::identity::boot_epoch(&descriptor.boot_identity)
                .expect("a boot epoch"),
            issued_at_ms: TimestampMs::new(kr_ipc::now_ms().get()),
            valid_for_ms: DurationMs::new(60_000),
        },
        capabilities: CanonicalSet::new(),
        max_receive: hello.max_receive,
        build: match &stated {
            Stated::Nothing | Stated::Silent => None,
            Stated::Build(build) => Some(build.clone()),
        },
    };
    if writer
        .write_message(&ControlFrame::HelloAck(Box::new(acknowledgement)))
        .await
        .is_err()
    {
        return;
    }
    let attachment_id = AttachmentId::new(kr_ipc::new_uuid());
    let answer = |request_id, value: ParamsValue| {
        ControlFrame::Response(Response {
            request_id,
            outcome: Outcome::Ok(value),
        })
    };
    let note = |method: String| {
        asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(method);
    };
    while let Ok(frame) = reader.read_message::<ControlFrame>().await {
        let (reply, then_a_screen) = match frame {
            ControlFrame::VerifyChallenge(challenge) => (
                ControlFrame::VerifyProof(
                    identity
                        .answer(&challenge, &descriptor.endpoint)
                        .expect("a proof"),
                ),
                false,
            ),
            ControlFrame::Mutation(mutation) => {
                note(mutation.method.to_string());
                match mutation.method.method() {
                    Some(Method::SessionAttach) => {
                        let Ok(asked_for) = mutation.params.to_typed::<SessionAttachParams>()
                        else {
                            return;
                        };
                        let result = SessionAttachResult {
                            attachment: AttachmentSummary {
                                attachment_id,
                                ordinal: AttachmentOrdinal::new(1),
                                mode: asked_for.mode,
                                claim_geometry: asked_for.claim_geometry,
                                dimensions: asked_for.dimensions,
                                presentation: Nullable::some(TerminalPresentationMode::Viewport),
                                presentation_reason: Some(PresentationReason::NoTerminalProfile),
                                terminal_profile_id: asked_for.terminal_profile_id.clone(),
                                granted: asked_for.requested.clone(),
                                attached_at_ms: TimestampMs::new(kr_ipc::now_ms().get()),
                            },
                            geometry: GeometryState {
                                owner: Nullable::some(attachment_id),
                                epoch: GeometryEpoch::new(1),
                                dimensions: asked_for
                                    .dimensions
                                    .0
                                    .unwrap_or(INVISIBLE_DEFAULT_DIMENSIONS),
                            },
                            output_cursor: U64::ZERO,
                        };
                        (
                            answer(
                                mutation.request_id,
                                ParamsValue::from_typed(&result).expect("encodes"),
                            ),
                            false,
                        )
                    }
                    Some(Method::InputAcquire) => {
                        let result = InputAcquireResult {
                            lease: kr_protocol::input::InputLeaseState {
                                epoch: InputLeaseEpoch::new(1),
                                holder: Nullable::some(attachment_id),
                                connection_id: Nullable::some(connection_id),
                                next_sequence: InputSequence::new(0),
                            },
                            discarded_bytes: U64::ZERO,
                            closed_open_paste: false,
                        };
                        (
                            answer(
                                mutation.request_id,
                                ParamsValue::from_typed(&result).expect("encodes"),
                            ),
                            false,
                        )
                    }
                    _ => continue,
                }
            }
            ControlFrame::Request(request) => {
                note(request.method.to_string());
                // The question that asks whether the asking process is inside the session is
                // answered as a worker answers a process it holds: the question is unknown.
                if request.method.method() == Some(Method::QuestionReadOwn) {
                    let held = ControlFrame::Response(Response {
                        request_id: request.request_id,
                        outcome: Outcome::Error(kr_protocol::error::ProtocolError::new(
                            kr_protocol::error::ErrorCode::PermissionDenied,
                            "no such question here",
                        )),
                    });
                    if writer.write_message(&held).await.is_err() {
                        return;
                    }
                    continue;
                }
                if request.method.method() != Some(Method::EventsSubscribe) {
                    continue;
                }
                let result = kr_protocol::recovery::EventsSubscribeResult {
                    stream_id: StreamId::new(kr_worker::service::OUTPUT_STREAM)
                        .expect("a stream name"),
                    from_cursor: U64::ZERO,
                    oldest_retained_cursor: U64::ZERO,
                    gap: Nullable::null(),
                    agent_resources: kr_protocol::projection::AgentResourceSnapshot {
                        snapshot_id: U64::ZERO,
                        stream_generation: U64::ZERO,
                        cursor: U64::ZERO,
                        resources: Vec::new(),
                        continue_after: Nullable::null(),
                    },
                    agent_instances: kr_protocol::projection::AgentInstanceList {
                        sequence: U64::ZERO,
                        instances: Vec::new(),
                    },
                };
                (
                    answer(
                        request.request_id,
                        ParamsValue::from_typed(&result).expect("encodes"),
                    ),
                    true,
                )
            }
            _ => continue,
        };
        if writer.write_message(&reply).await.is_err() {
            return;
        }
        if then_a_screen {
            // Every subscription is sent a screen, and a `kr` that cannot read one asks again. A
            // worker answers at once; this one waits a moment first, so the exchange a test is
            // watching cannot fill the machine.
            tokio::time::sleep(Duration::from_millis(100)).await;
            let events = if stated.readable() {
                a_screen_of_this_build()
            } else {
                vec![(
                    kr_protocol::projection::PROJECTION_RESET_EVENT,
                    ParamsValue::from_typed(&EarlierReset {
                        projection_generation: U64::new(1),
                        cursor: U64::ZERO,
                        reason: kr_protocol::projection::ProjectionResetReason::Attached,
                    })
                    .expect("encodes"),
                )]
            };
            for (sequence, (event_type, payload)) in (0_u64..).zip(events) {
                let event = Notification {
                    stream_id: StreamId::new(kr_worker::service::OUTPUT_STREAM)
                        .expect("a stream name"),
                    sequence: EventSequence::new(sequence),
                    event_type: EventType::new(event_type).expect("an event type"),
                    payload,
                };
                if writer
                    .write_message(&ControlFrame::Notification(event))
                    .await
                    .is_err()
                {
                    return;
                }
            }
        }
    }
}

/// The line on the one screen a worker of a build this build reads sends.
const ANOTHER_BUILD_SCREEN: &str = "the screen of a worker a patch number apart";

/// A subscription's opening screen as a worker of a build this build reads sends it: its reset,
/// its header and one page of rows, the first of which says [`ANOTHER_BUILD_SCREEN`].
fn a_screen_of_this_build() -> Vec<(&'static str, kr_protocol::envelope::ParamsValue)> {
    use kr_protocol::envelope::ParamsValue;
    use kr_protocol::projection::{
        CellRendition, CellRun, CharsetState, KittyKeyboardState, MarginState, PaletteProvenance,
        PaletteState, ProjectedBuffer, ProjectedCursor, ProjectedKeyboard, ProjectedRow,
        ProjectedTitle, ProjectedViewport, ProjectionReset, ProjectionResetReason,
        ProjectionRowPage, ProjectionSnapshot, Rgb,
    };
    use kr_protocol::scalars::U64;
    use kr_protocol::session::Dimensions;

    const COLUMNS: u64 = 80;
    const ROWS: u64 = 24;
    let colour = |red, green, blue| Rgb { red, green, blue };
    let reset = ProjectionReset {
        projection_generation: U64::new(1),
        cursor: U64::ZERO,
        reason: ProjectionResetReason::Attached,
        window_revision: U64::ZERO,
    };
    let header = ProjectionSnapshot {
        projection_generation: U64::new(1),
        output_cursor: U64::ZERO,
        window_revision: U64::ZERO,
        active_buffer: ProjectedBuffer::Primary,
        dimensions: Dimensions::new(COLUMNS, ROWS),
        viewport: ProjectedViewport {
            top_row: U64::ZERO,
            screen_top_row: U64::ZERO,
            rows: U64::new(ROWS),
            left_column: U64::ZERO,
            columns: U64::new(COLUMNS),
        },
        cursor: ProjectedCursor {
            column: U64::ZERO,
            row: U64::new(1),
            visible: true,
            style: U64::new(1),
            pending_wrap: false,
        },
        saved_cursors: Vec::new(),
        margins: MarginState {
            top: U64::ZERO,
            bottom: U64::new(ROWS - 1),
            left: U64::ZERO,
            right: U64::new(COLUMNS - 1),
        },
        rendition: CellRendition::PLAIN,
        tab_stops: Vec::new(),
        charsets: CharsetState {
            g0: "Ascii".to_owned(),
            g1: "Ascii".to_owned(),
            shift_out: false,
        },
        modes: Vec::new(),
        keypad_application: false,
        keyboard: ProjectedKeyboard {
            modify_other_keys: U64::ZERO,
            primary: KittyKeyboardState {
                flags: Nullable::null(),
                stack: Vec::new(),
            },
            alternate: KittyKeyboardState {
                flags: Nullable::null(),
                stack: Vec::new(),
            },
        },
        title: ProjectedTitle::default(),
        title_stack: Vec::new(),
        hyperlink: Nullable::null(),
        palette: PaletteState {
            source: PaletteProvenance::DarkPreset,
            foreground: colour(0xdc, 0xdc, 0xda),
            background: colour(0x07, 0x12, 0x17),
            cursor: colour(0xdc, 0xdc, 0xda),
            pointer_foreground: colour(0xdc, 0xdc, 0xda),
            pointer_background: colour(0x07, 0x12, 0x17),
            selection_background: colour(0x31, 0x5e, 0x4a),
            selection_foreground: colour(0xff, 0xff, 0xff),
            overrides: Vec::new(),
        },
        oldest_retained_row: U64::ZERO,
        evicted: false,
        degraded: false,
    };
    let rows = ProjectionRowPage {
        projection_generation: U64::new(1),
        output_cursor: U64::ZERO,
        buffer: ProjectedBuffer::Primary,
        rows: vec![ProjectedRow {
            row: U64::ZERO,
            soft_wrapped: false,
            truncated: false,
            runs: vec![CellRun {
                column: U64::ZERO,
                cells: U64::new(u64::try_from(ANOTHER_BUILD_SCREEN.len()).expect("a short line")),
                text: ANOTHER_BUILD_SCREEN.to_owned(),
                rendition: CellRendition::PLAIN,
                hyperlink: Nullable::null(),
            }],
        }],
        oldest_retained_row: U64::ZERO,
        evicted: false,
        more: false,
    };
    vec![
        (
            kr_protocol::projection::PROJECTION_RESET_EVENT,
            ParamsValue::from_typed(&reset).expect("encodes"),
        ),
        (
            kr_protocol::projection::PROJECTION_SNAPSHOT_EVENT,
            ParamsValue::from_typed(&header).expect("encodes"),
        ),
        (
            kr_protocol::projection::PROJECTION_ROWS_EVENT,
            ParamsValue::from_typed(&rows).expect("encodes"),
        ),
    ]
}

/// What the shell of a window [`attach_window`] opens prints before the status `kr attach` ended
/// with.
const ATTACH_FINISHED: &str = "attach-finished-";

/// Opens a window whose shell attaches to the session of a worker of another build, and then
/// prints how `kr attach` ended.
fn attach_window(host: &Host) -> Window {
    Window::open(
        host,
        &format!(
            "{kr} attach --no-probe {OTHER_BUILD_DISPLAY}; printf '\\n{ATTACH_FINISHED}%s\\n' \"$?\"; \
             IFS= read -r _",
            kr = quoted(&kr()),
        ),
    )
}

/// Waits for the `kr attach` in `window` to end, and returns the status it ended with and what the
/// terminal was sent. Fails with what the terminal had been sent, and what `kr` had asked of the
/// worker, when `kr` is still attached at [`OTHER_BUILD_BOUND`].
fn attach_ended(window: &Window, asked: &Mutex<Vec<String>>) -> (i32, String) {
    let started = Instant::now();
    loop {
        let shown = String::from_utf8_lossy(&window.screen.since(0)).into_owned();
        if let Some(at) = shown.find(ATTACH_FINISHED) {
            let rest = &shown[at + ATTACH_FINISHED.len()..];
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            // Only once the line is whole: a status is followed by the end of its line.
            if rest[digits.len()..].starts_with(['\r', '\n']) {
                return (digits.parse().expect("a status"), shown);
            }
        }
        assert!(
            started.elapsed() < OTHER_BUILD_BOUND,
            "kr was still attached to the worker of another build after {:?} and had said nothing \
             about why it showed no screen; it asked the worker for {:?}, and the terminal was \
             sent: {}",
            started.elapsed(),
            asked.lock().unwrap_or_else(PoisonError::into_inner),
            shown.escape_debug()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Requires `shown` to say each of `said`.
fn says_each(shown: &str, said: &[&str]) {
    for said in said {
        assert!(
            shown.contains(said),
            "kr says {said:?}: {}",
            shown.escape_debug()
        );
    }
}

/// A `kr` of this build attached to a session whose worker is of an earlier build, as a worker
/// that outlived an upgrade is, says that it cannot show the session and why, names what to do,
/// and stops. It asks nothing of the session first: no attachment is made, no size is claimed and
/// no input lease is taken. What it must not do is attach, be sent screens it cannot read and wait
/// on them without a word.
#[test]
fn kr_names_a_worker_of_an_earlier_build_and_stops_rather_than_waiting_on_its_screens() {
    let host = Host::start();
    let worker = AnotherBuild::start(&host, Stated::Nothing);
    let window = attach_window(&host);
    let (status, shown) = attach_ended(&window, &worker.asked);
    assert_eq!(status, 8, "the status of a refused request: {shown}");
    says_each(
        &shown,
        &[
            "Update this app or the host",
            "session 900",
            "an earlier build",
            "kr close 900",
            "a kr of the worker's build",
        ],
    );
    let asked = worker.asked();
    assert!(
        asked.is_empty(),
        "nothing of the session is asked for before the refusal: {asked:?}"
    );
    window.wait_until_put_back("the terminal to be back as kr found it");
}

/// A worker that states a protocol version of another compatibility level, another minor number
/// below 1.0.0, is refused the same way, and the refusal names both builds and both versions.
#[test]
fn kr_names_a_worker_of_another_protocol_version_and_both_builds_and_stops() {
    let ours = kr_protocol::hello::PACKAGE_VERSION;
    let theirs = if ours.major == 0 {
        kr_protocol::hello::PackageVersion::new(0, ours.minor.checked_sub(1).unwrap_or(1), 4)
    } else {
        kr_protocol::hello::PackageVersion::new(ours.major - 1, 9, 4)
    };
    assert!(!theirs.shares_frames_with(ours), "{theirs} and {ours}");
    let host = Host::start();
    let worker = AnotherBuild::start(&host, Stated::Build(another_worker_build(theirs)));
    let window = attach_window(&host);
    let (status, shown) = attach_ended(&window, &worker.asked);
    assert_eq!(status, 8, "the status of a refused request: {shown}");
    says_each(
        &shown,
        &[
            "Update this app or the host",
            &format!("session 900 runs on kr-worker/0.1.0 with protocol {theirs}"),
            &format!(
                "this is {} with protocol {ours}",
                kr_cli::build_id().as_str()
            ),
            "kr close 900",
            "a kr of the worker's build",
        ],
    );
    let asked = worker.asked();
    assert!(
        asked.is_empty(),
        "nothing of the session is asked for before the refusal: {asked:?}"
    );
    window.wait_until_put_back("the terminal to be back as kr found it");
}

/// The control: a worker whose protocol version differs from this build's in the patch number
/// alone is attached to as before, and its screen is drawn.
#[test]
fn a_worker_a_patch_number_apart_is_attached_to_and_drawn() {
    let ours = kr_protocol::hello::PACKAGE_VERSION;
    let theirs = kr_protocol::hello::PackageVersion::new(ours.major, ours.minor, ours.patch + 1);
    let host = Host::start();
    let worker = AnotherBuild::start(&host, Stated::Build(another_worker_build(theirs)));
    let window = attach_window(&host);
    window.wait_for(
        0,
        ANOTHER_BUILD_SCREEN.as_bytes(),
        "kr drew the screen of the worker a patch number apart",
    );
    let asked = worker.asked();
    for method in ["session.attach", "input.acquire", "events.subscribe"] {
        assert!(
            asked.iter().any(|asked| asked == method),
            "kr asked for {method}: {asked:?}"
        );
    }
    // The worker goes, and the attachment ends as any does whose connection ended.
    let recorded = Arc::clone(&worker.asked);
    drop(worker);
    let (status, shown) = attach_ended(&window, &recorded);
    assert_eq!(status, CONNECTION_LOST, "{}", shown.escape_debug());
    assert!(
        contains(shown.as_bytes(), CONNECTION_ENDED),
        "{}",
        shown.escape_debug()
    );
    window.wait_until_put_back("the terminal to be back as kr found it");
}

// ---------------------------------------------------------------------------------------------
// A session whose worker runs another release is reached through that release's own `kr`
// ---------------------------------------------------------------------------------------------

/// The manifest of a release of a store of the tests' own, stating `protocol` as its level.
fn release_manifest(
    release: &kr_protocol::update::ReleaseName,
    protocol: kr_protocol::hello::PackageVersion,
) -> String {
    serde_json::json!({
        "signed": {
            "_type": "kalareach-release",
            "release": release,
            "sequence": "1",
            "commit": "4254aa6e62e585478ff8dcff5518f23c7263f4ce",
            "target": "aarch64-apple-darwin",
            "os_floor": { "system": "macos", "version": "14.0" },
            "protocol_version": protocol,
            "public_majors": [1],
            "retained_levels": ["0.48"],
            "shells": [],
            "agents": [],
            "dependencies": { "lock_sha256": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA", "pinned": [], "vectors": [] },
            "stores": [{
                "store": "registry",
                "scope": "environment",
                "path": "registry.sqlite",
                "recording": { "kind": "sqlite_table", "table": "schema_version" },
                "version": 7,
                "migrates_from": 1,
            }],
            "files": [],
        },
        "signatures": [],
    })
    .to_string()
}

/// A store of two releases: the one whose `kr` the tests run, and the one a worker of another
/// protocol level runs, whose `kr` is a program that writes down what it was started with.
struct Releases {
    store: kr_ipc::install::Store,
    /// The `kr` under test, in its release of the store.
    kr: PathBuf,
    /// The release the worker runs.
    theirs: kr_protocol::update::ReleaseName,
    /// The protocol version the worker states.
    protocol: kr_protocol::hello::PackageVersion,
    /// What the other release's `kr` writes when it is started.
    recorded: PathBuf,
}

impl Releases {
    fn new(host: &Host) -> Self {
        use kr_ipc::install::{Program, Store};
        use kr_protocol::hello::{PACKAGE_VERSION, PackageVersion};
        use kr_protocol::update::ReleaseName;

        let store = Store::at(host.root().join("store"));
        store.create_directories().expect("the store's directories");
        std::fs::write(store.record(), b"{}\n").expect("the store's record");
        let mine = ReleaseName::new("0.1.0+aaaaaaaaaaaa").expect("a release");
        let theirs = ReleaseName::new("0.2.0+bbbbbbbbbbbb").expect("a release");
        let protocol = PackageVersion::new(PACKAGE_VERSION.major, PACKAGE_VERSION.minor + 1, 0);
        for (release, version) in [(&mine, PACKAGE_VERSION), (&theirs, protocol)] {
            std::fs::create_dir_all(store.release_directory(release).join("bin"))
                .expect("the release's bin");
            std::fs::write(store.manifest(release), release_manifest(release, version))
                .expect("the manifest");
        }
        let kr_here = store
            .release_directory(&mine)
            .join("bin")
            .join(Program::Kr.file_name());
        kr_ipc::testing::place_program(&kr(), &kr_here);
        kr_ipc::testing::place_program(
            &support::kr_attach_guard(),
            &store
                .release_directory(&mine)
                .join("bin")
                .join(Program::AttachGuard.file_name()),
        );
        let recorded = host.root().join("recorded");
        let recorder = store
            .release_directory(&theirs)
            .join("bin")
            .join(Program::Kr.file_name());
        kr_ipc::testing::place_script(
            &recorder,
            format!(
                "#!/bin/sh\nprintf 'args:%s\\nmarker:%s\\n' \"$*\" \"$KR_HELPER_FROM\" > '{path}.tmp'\n\
                 mv '{path}.tmp' '{path}'\n",
                path = recorded.display()
            ),
        );
        Self {
            store,
            kr: kr_here,
            theirs,
            protocol,
            recorded,
        }
    }

    /// What the worker of this release states: the release's name and its protocol version.
    fn stated(&self) -> Stated {
        Stated::Build(kr_protocol::local::LocalBuild {
            build_id: BuildId::new(format!("kr-worker/{}", self.theirs)).expect("a build"),
            protocol_version: self.protocol,
        })
    }

    /// The `kr` of the worker's release, which the other `kr` is handed to.
    fn their_kr(&self) -> PathBuf {
        self.store
            .release_directory(&self.theirs)
            .join("bin")
            .join(kr_ipc::install::Program::Kr.file_name())
    }

    /// The `kr` under test, run as a command: no terminal, and the host's directories.
    fn run(&self, host: &Host, arguments: &[&str], marker: Option<&str>) -> std::process::Output {
        let mut command = std::process::Command::new(&self.kr);
        command
            .args(arguments)
            .env_clear()
            .envs(host.variables())
            .current_dir(host.root());
        if let Some(marker) = marker {
            command.env("KR_HELPER_FROM", marker);
        }
        output_within(command, LIVENESS_DEADLINE)
            .unwrap_or_else(|error| panic!("kr {arguments:?} {error}"))
    }

    /// What the other release's `kr` wrote when it was started, once it has.
    fn what_it_was_started_with(&self) -> Vec<String> {
        let mut seen = None;
        until("the other release's kr to have been started", || {
            seen = std::fs::read_to_string(&self.recorded).ok();
            seen.is_some().then_some(())
        });
        seen.expect("recorded").lines().map(str::to_owned).collect()
    }
}

/// A `kr` run from one release of a store, meeting a session whose worker runs another release at
/// another protocol level, replaces itself with the `kr` of that release, with the session named
/// by its identifier. It does so before it touches a terminal (this one has none, and a `kr` that
/// went on to attach would fail for want of one), asks the worker of nothing, and starts the other
/// `kr` holding its release.
#[test]
fn kr_attach_and_detach_are_handed_to_the_kr_of_the_workers_release() {
    let host = Host::start();
    let releases = Releases::new(&host);
    let worker = AnotherBuild::start(&host, releases.stated());

    let ran = releases.run(&host, &["attach", "--no-probe", "900"], None);
    assert!(
        ran.status.success(),
        "{}",
        String::from_utf8_lossy(&ran.stderr)
    );
    let started = releases.what_it_was_started_with();
    assert_eq!(
        started,
        [
            format!("args:attach {} --no-probe", worker.session_id),
            "marker:0.1.0+aaaaaaaaaaaa".to_owned()
        ]
    );
    std::fs::remove_file(&releases.recorded).expect("cleared");

    // A display number two environments could share is not what the other `kr` is given.
    let ran = releases.run(&host, &["--json", "detach", "900"], None);
    assert!(
        ran.status.success(),
        "{}",
        String::from_utf8_lossy(&ran.stderr)
    );
    assert_eq!(
        releases.what_it_was_started_with()[0],
        format!("args:--json detach {}", worker.session_id)
    );
    let asked = worker.asked();
    assert!(
        asked.is_empty(),
        "nothing of the session is asked for before the hand-over: {asked:?}"
    );
}

/// The `kr` that was started in another's place never starts another: with the marker set it is the
/// `kr` it is, and a worker it does not read is refused as it always was. A worker whose release the
/// store does not hold, and one whose release is being removed, are not reached through a `kr`
/// either.
#[test]
fn kr_goes_on_as_it_always_did_where_no_other_kr_is_for_the_worker() {
    // The marker stops a second hand-over.
    let host = Host::start();
    let releases = Releases::new(&host);
    let worker = AnotherBuild::start(&host, releases.stated());
    let window = Window::open(
        &host,
        &format!(
            "KR_HELPER_FROM=0.1.0+aaaaaaaaaaaa {kr} attach --no-probe {OTHER_BUILD_DISPLAY}; \
             printf '\\n{ATTACH_FINISHED}%s\\n' \"$?\"; IFS= read -r _",
            kr = quoted(&releases.kr),
        ),
    );
    let (status, shown) = attach_ended(&window, &worker.asked);
    assert_eq!(
        status, 8,
        "refused as a worker of another level always was: {shown}"
    );
    assert!(!releases.recorded.exists(), "no other kr was started");
    window.wait_until_put_back("the terminal to be back as kr found it");
    // A detach is refused the same way, and the worker is sent nothing.
    let ran = releases.run(&host, &["detach", "900"], Some("0.1.0+aaaaaaaaaaaa"));
    assert_eq!(
        ran.status.code(),
        Some(8),
        "{}",
        String::from_utf8_lossy(&ran.stderr)
    );
    assert!(
        worker
            .asked()
            .iter()
            .all(|method| method != "session.detach"),
        "nothing was sent to the worker: {:?}",
        worker.asked()
    );
    drop(worker);

    // A worker whose release the store lacks.
    let lacking = AnotherBuild::start(
        &host,
        Stated::Build(kr_protocol::local::LocalBuild {
            build_id: BuildId::new("kr-worker/0.9.0+cccccccccccc").expect("a build"),
            protocol_version: releases.protocol,
        }),
    );
    let window = Window::open(
        &host,
        &format!(
            "{kr} attach --no-probe {OTHER_BUILD_DISPLAY}; printf '\\n{ATTACH_FINISHED}%s\\n' \"$?\"; \
             IFS= read -r _",
            kr = quoted(&releases.kr),
        ),
    );
    let (status, _) = attach_ended(&window, &lacking.asked);
    assert_eq!(status, 8);
    assert!(!releases.recorded.exists(), "no other kr was started");
    window.wait_until_put_back("the terminal to be back as kr found it");
    drop(lacking);

    // A worker whose release an update has taken to remove is not waited for.
    let removing = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(releases.store.manifest(&releases.theirs))
        .expect("the manifest opens");
    removing.lock().expect("the removal's lock");
    let worker = AnotherBuild::start(&host, releases.stated());
    let window = Window::open(
        &host,
        &format!(
            "{kr} attach --no-probe {OTHER_BUILD_DISPLAY}; printf '\\n{ATTACH_FINISHED}%s\\n' \"$?\"; \
             IFS= read -r _",
            kr = quoted(&releases.kr),
        ),
    );
    let (status, _) = attach_ended(&window, &worker.asked);
    assert_eq!(status, 8);
    assert!(!releases.recorded.exists(), "no other kr was started");
    window.wait_until_put_back("the terminal to be back as kr found it");
    drop(removing);
}

/// A worker whose protocol version differs from this build's in the patch number alone is the same
/// level, and a `kr` run from a store attaches to it itself.
#[test]
fn kr_attaches_itself_to_a_worker_of_its_own_level_even_where_the_store_holds_other_releases() {
    let host = Host::start();
    let releases = Releases::new(&host);
    let ours = kr_protocol::hello::PACKAGE_VERSION;
    let _worker = AnotherBuild::start(
        &host,
        Stated::Build(kr_protocol::local::LocalBuild {
            build_id: BuildId::new(format!("kr-worker/{}", releases.theirs)).expect("a build"),
            protocol_version: kr_protocol::hello::PackageVersion::new(
                ours.major,
                ours.minor,
                ours.patch + 1,
            ),
        }),
    );
    let window = Window::open(
        &host,
        &format!(
            "{kr} attach --no-probe {OTHER_BUILD_DISPLAY}; printf '\\n{ATTACH_FINISHED}%s\\n' \"$?\"; \
             IFS= read -r _",
            kr = quoted(&releases.kr),
        ),
    );
    window.wait_for(
        0,
        ANOTHER_BUILD_SCREEN.as_bytes(),
        "kr drew the screen of the worker of its own level",
    );
    assert!(!releases.recorded.exists(), "no other kr was started");
}

/// The contact tools find the session they serve before they serve, and a session whose worker runs
/// another release is served by that release's own tools.
#[test]
fn the_contact_tools_are_handed_to_the_kr_of_the_workers_release() {
    let host = Host::start();
    let releases = Releases::new(&host);
    let _worker = AnotherBuild::start(&host, releases.stated());
    let ran = releases.run(&host, &["agent-tools", "--stdio"], None);
    assert!(
        ran.status.success(),
        "{}",
        String::from_utf8_lossy(&ran.stderr)
    );
    assert_eq!(
        releases.what_it_was_started_with(),
        [
            "args:agent-tools --stdio".to_owned(),
            "marker:0.1.0+aaaaaaaaaaaa".to_owned()
        ]
    );
}

/// A session none of whose workers answers is looked for for a bounded time, after which the tools
/// serve, answering each call as they always did.
#[test]
fn the_contact_tools_serve_when_the_session_they_look_for_does_not_answer() {
    use std::io::{BufRead as _, BufReader};

    let host = Host::start();
    let releases = Releases::new(&host);
    let _silent = AnotherBuild::start(&host, Stated::Silent);
    let mut command = std::process::Command::new(&releases.kr);
    command
        .args(["agent-tools", "--stdio"])
        .env_clear()
        .envs(host.variables())
        .current_dir(host.root())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let mut child = command.spawn().expect("the tools start");
    let mut input = child.stdin.take().expect("their input");
    input
        .write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\
              \"protocolVersion\":\"2025-06-18\",\"capabilities\":{},\
              \"clientInfo\":{\"name\":\"test\",\"version\":\"0\"}}}\n",
        )
        .expect("the request");
    input.flush().expect("sent");
    let output = child.stdout.take().expect("their output");
    let (first, answered) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = BufReader::new(output).read_line(&mut line);
        let _ = first.send(line);
    });
    let line = answered
        .recv_timeout(LIVENESS_DEADLINE)
        .unwrap_or_else(|_| String::from("no answer"));
    drop(input);
    let _ = child.kill();
    let _ = child.wait();
    assert!(
        line.contains("\"result\""),
        "the tools answered the request after they gave up looking: {line}"
    );
    assert!(!releases.recorded.exists(), "no other kr was started");
}

/// Tools that find a session whose worker runs another release, and that no `kr` of that release
/// takes over, refuse each call by name and create nothing in the session.
#[test]
fn the_contact_tools_refuse_a_worker_of_another_release_that_no_kr_takes_over() {
    use std::io::{BufRead as _, BufReader};

    let host = Host::start();
    let releases = Releases::new(&host);
    let worker = AnotherBuild::start(&host, releases.stated());
    let mut command = std::process::Command::new(&releases.kr);
    command
        .args(["agent-tools", "--stdio"])
        .env_clear()
        .envs(host.variables())
        // Set, as it is for a `kr` started in another's place: the tools do not hand over again.
        .env("KR_HELPER_FROM", "0.1.0+aaaaaaaaaaaa")
        .current_dir(host.root())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let mut child = command.spawn().expect("the tools start");
    let mut input = child.stdin.take().expect("their input");
    let output = child.stdout.take().expect("their output");
    let (lines, read) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(output).lines().map_while(Result::ok) {
            if lines.send(line).is_err() {
                break;
            }
        }
    });
    input
        .write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\
              \"protocolVersion\":\"2025-06-18\",\"capabilities\":{},\
              \"clientInfo\":{\"name\":\"test\",\"version\":\"0\"}}}\n\
              {\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n\
              {\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\
              \"name\":\"send_notification\",\"arguments\":{\"dedup_id\":\"refused\",\
              \"text\":\"done\",\"severity\":\"info\"}}}\n",
        )
        .expect("the requests");
    input.flush().expect("sent");
    let answer = loop {
        let line = read
            .recv_timeout(LIVENESS_DEADLINE)
            .expect("the tools answered the call");
        let document: Value = serde_json::from_str(&line).expect("a message");
        if document["id"] == 2 {
            break document;
        }
    };
    drop(input);
    let _ = child.kill();
    let _ = child.wait();
    assert_eq!(answer["result"]["isError"], true, "{answer}");
    assert_eq!(
        answer["result"]["structuredContent"]["code"], "UNSUPPORTED_SCHEMA",
        "{answer}"
    );
    assert!(!releases.recorded.exists(), "no other kr was started");
    assert!(
        worker
            .asked()
            .iter()
            .all(|method| method == "question.read_own"),
        "nothing but the probe every worker is sent: {:?}",
        worker.asked()
    );
}

/// A command that reads a worker of another release's questions does not: it says which session it
/// did not read, what that session runs, and the command of the release that reads it, and it asks
/// the worker nothing. A listing says so beside the questions it did read.
#[test]
fn the_question_commands_say_which_worker_they_did_not_read_and_who_does() {
    let host = Host::start();
    let releases = Releases::new(&host);
    let worker = AnotherBuild::start(&host, releases.stated());
    let question = kr_protocol::ids::QuestionId::new(kr_ipc::new_uuid()).to_string();
    for command in ["show", "cancel"] {
        let ran = releases.run(&host, &["question", command, &question], None);
        assert_eq!(
            ran.status.code(),
            Some(8),
            "{command}: {}{}",
            String::from_utf8_lossy(&ran.stdout),
            String::from_utf8_lossy(&ran.stderr)
        );
        let said = String::from_utf8_lossy(&ran.stderr).into_owned();
        says_each(
            &said,
            &[
                "session 900 was not read",
                "kr-worker/0.2.0+bbbbbbbbbbbb",
                &releases.their_kr().display().to_string(),
                "nothing was sent",
            ],
        );
    }
    {
        let command = ["status", "900"];
        let ran = releases.run(&host, &command, None);
        assert_eq!(
            ran.status.code(),
            Some(8),
            "{command:?}: {}",
            String::from_utf8_lossy(&ran.stderr)
        );
        says_each(
            &String::from_utf8_lossy(&ran.stderr),
            &["session 900 was not read", "kr-worker/0.2.0+bbbbbbbbbbbb"],
        );
    }
    let listed = releases.run(&host, &["--json", "question", "list"], None);
    assert!(
        listed.status.success(),
        "{}",
        String::from_utf8_lossy(&listed.stderr)
    );
    let document: Value = serde_json::from_slice(&listed.stdout).expect("a document");
    assert_eq!(document["questions"], serde_json::json!([]));
    assert_eq!(document["unread"].as_array().map(Vec::len), Some(1));
    assert!(
        worker.asked().iter().all(|method| !matches!(
            method.as_str(),
            "question.read" | "session.read" | "session.close"
        )),
        "nothing of the session was read or closed: {:?}",
        worker.asked()
    );
}

/// What a held window says once it waits.
const HELD: &[u8] = b"press any key to close it";

/// KR-REQ-01.21, KR-REQ-07.42: a window whose `kr new --attach --hold-on-failure` fails before a
/// session exists stays open, in single-key mode, until a key is pressed, then ends with the
/// status the same failure has without the option and puts its terminal back. What was typed
/// before the failure is not that key, a terminate signal ends the wait with the terminal put
/// back, and a `--json` run never waits.
#[test]
fn a_window_whose_new_fails_before_a_session_stays_until_a_key_is_pressed() {
    let host = Host::start();

    // The control: without the option the failure ends the command at once, with its status.
    let plain = host.window_whose_new_fails("", "");
    let without = plain.exit_status_after(0, "new-finished-", "kr new without the option ends");
    assert_ne!(without, 0, "the host is not there, so the command fails");
    assert!(
        !contains(&plain.screen.since(0), HELD),
        "a window without the option is not held"
    );

    // With the option the window waits, and one key ends it with the same status.
    let held = host.window_whose_new_fails("--hold-on-failure", "");
    held.wait_until_single_key(0, "new-finished-", "kr waits for a key");
    held.wait_for(0, HELD, "the window says it is held");
    held.type_text(b"x");
    assert_eq!(
        held.exit_status_after(0, "new-finished-", "the key ends the wait"),
        without,
        "the failure's status is the same with the option"
    );
    held.wait_until_put_back("the terminal came back when the key ended the wait");

    // What was typed before the failure is thrown away: it is not the key. The gate keeps the
    // window's shell from starting `kr` until the line is typed.
    let gate = host.work.join("go-on");
    let queued = host.window_whose_new_fails(
        "--hold-on-failure",
        &format!("cat {} >/dev/null; ", quoted(&gate)),
    );
    queued.type_text(b"q");
    std::fs::write(&gate, b"go").expect("opens the gate");
    queued.wait_until_single_key(
        0,
        "new-finished-",
        "what was typed before did not end the wait",
    );
    queued.wait_for(0, HELD, "the window says it is held");
    queued.type_text(b"x");
    assert_eq!(
        queued.exit_status_after(0, "new-finished-", "the key ends the wait"),
        without
    );

    // A terminate signal ends the wait the way the signal would, with the terminal put back.
    let signalled = host.window_whose_new_fails("--hold-on-failure", "");
    signalled.wait_until_single_key(0, "new-finished-", "kr waits for a key");
    signalled.wait_for(0, HELD, "the window says it is held");
    let waiting = signalled.kr_process();
    rustix::process::kill_process(
        rustix::process::Pid::from_raw(i32::try_from(waiting.pid.get()).expect("an identifier"))
            .expect("an identifier"),
        rustix::process::Signal::TERM,
    )
    .expect("signals the kr that waits");
    assert_eq!(
        signalled.exit_status_after(0, "new-finished-", "the signal ends the wait"),
        128 + libc::SIGTERM,
        "the window's shell sees kr ended by the signal"
    );
    signalled.wait_until_put_back("the terminal came back when the signal ended the wait");

    // A run that asks for a document never waits.
    let machine = host.window_whose_new_fails("--hold-on-failure --json", "");
    machine.exit_status_after(0, "new-finished-", "a json run ends at once");
    assert!(
        !contains(&machine.screen.since(0), HELD),
        "a json run is not held"
    );
}

/// KR-REQ-01.21, KR-REQ-07.42: a window whose attachment is lost after the session was made waits
/// for one key, not two, and ends with the status a lost connection has; a window whose session
/// ends because its shell exited, with any status, closes with no key.
#[test]
fn a_window_held_after_its_attachment_needs_one_key_and_one_whose_shell_exited_none() {
    let host = Host::start();

    let (lost, created) = host.create_in_window_with("--hold-on-failure", "IFS= read -r _");
    kill_own_child(&created.worker, "the worker");
    lost.wait_until_single_key(0, "new-finished-", "kr waits for a key");
    lost.wait_for(0, HELD, "the window says it is held");
    lost.type_text(b"x");
    lost.attachment_ended(
        0,
        "new-finished-",
        CONNECTION_LOST,
        CONNECTION_ENDED,
        "the attachment whose connection was lost, ended by one key",
    );
    lost.wait_until_put_back("the terminal came back when the key ended the wait");
    worker_killed(&created.worker);
    host.wait_until_closed(&created.session_id.to_string());

    let (alone, exited) = host.create_in_window_with("--hold-on-failure", "IFS= read -r _");
    let exiting = alone.mark();
    alone.type_text(b"exit 3\r");
    alone.attachment_ended(
        exiting,
        "new-finished-",
        NOT_CLEAN,
        &exited_with(3),
        "the only attachment of a session whose shell exited with status 3",
    );
    assert!(
        !contains(&alone.screen.since(exiting), HELD),
        "a shell's own exit is not held for"
    );
    alone.wait_until_put_back("the terminal came back when the session closed");
    ended(&exited.root, "the shell that exited");
}

/// KR-REQ-01.21, KR-REQ-07.42: a window whose session's shell a signal ended is held for one key,
/// and ends with the status of a session that closed that way; a window whose session was closed on
/// request is not held and ends with status 0.
#[test]
fn a_window_whose_shell_a_signal_ended_is_held_and_one_closed_on_request_is_not() {
    let host = Host::start();

    let (killed, created) = host.create_in_window_with("--hold-on-failure", "IFS= read -r _");
    let killing = killed.mark();
    killed.type_text(b"kill -KILL $$\r");
    killed.wait_for(killing, HELD, "the window says it is held");
    killed.wait_until_single_key(killing, "new-finished-", "kr waits for a key");
    killed.type_text(b"x");
    killed.attachment_ended(
        killing,
        "new-finished-",
        NOT_CLEAN,
        b"a signal ended its shell",
        "the attachment whose shell a signal ended, ended by one key",
    );
    killed.wait_until_put_back("the terminal came back when the key ended the wait");
    host.wait_until_closed(&created.session_id.to_string());

    let (asked, requested) = host.create_in_window_with("--hold-on-failure", "IFS= read -r _");
    let closing = asked.mark();
    let closed = host.kr(&["close", &requested.session_id.to_string()]);
    assert!(
        closed.status.success(),
        "kr close: {}",
        String::from_utf8_lossy(&closed.stderr)
    );
    asked.attachment_ended(
        closing,
        "new-finished-",
        CLEAN,
        CLOSED_ON_REQUEST,
        "the only attachment of a session closed on request",
    );
    assert!(
        !contains(&asked.screen.since(closing), HELD),
        "a close on request is not held for"
    );
    asked.wait_until_put_back("the terminal came back when the session closed");
    host.wait_until_closed(&requested.session_id.to_string());
}

/// What a shell that stands in for the person's own does: it says it ran, and ends with a status
/// that no session's shell and no refusal of `kr` has, so a case reads which window ended in a
/// shell, and with what, without a shell that reads the terminal.
const STAND_IN_SHELL: &str = "#!/bin/sh\nprintf 'stand-in-shell-ran\\n'\nexit 7\n";

/// What the stand-in shell prints, which no echo of a typed line holds.
const STAND_IN_RAN: &[u8] = b"stand-in-shell-ran";

/// The status the stand-in shell ends with, which the window's own shell prints for the `kr` it ran.
const STAND_IN_STATUS: i32 = 7;

/// What every line of a window's fallback begins with.
const A_FALLBACK_LINE: &[u8] = b"plain shell:";

/// What a window says once its create has gone unanswered for two seconds.
const THE_WAIT_LINE: &[u8] = b"KalaReach is starting your shell; press Ctrl-C for a plain shell";

/// The prompt of a plain shell a case asks for, which a session's own prompt is not.
const PLAIN_PROMPT: &str = "plain$ ";

/// A well-formed session identifier this host never had.
const NEVER_HELD: &str = "0badc0de-0000-4000-8000-00000000c105";

/// Keeps every create of a host unanswered while it stands.
struct HeldCreates(PathBuf);

impl Drop for HeldCreates {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// A listener at an environment's control endpoint that takes every connection and never answers
/// one, so that a window finds a host that is there and says nothing. It ends with the case.
struct NoAnswer {
    stop: Arc<std::sync::atomic::AtomicBool>,
    serving: Option<std::thread::JoinHandle<()>>,
}

impl NoAnswer {
    fn at(paths: &EnvironmentPaths) -> Self {
        let endpoint = paths.controller_endpoint().expect("an endpoint");
        let listener = Listener::bind(&endpoint).expect("binds the control endpoint");
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let serving = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("a runtime");
            runtime.block_on(async {
                let began = Instant::now();
                let mut held = Vec::new();
                while !stopped.load(std::sync::atomic::Ordering::SeqCst)
                    && began.elapsed() < LIVENESS_DEADLINE
                {
                    if let Ok(Ok((connection, _))) =
                        tokio::time::timeout(Duration::from_millis(50), listener.accept()).await
                    {
                        held.push(connection);
                    }
                }
            });
        });
        Self {
            stop,
            serving: Some(serving),
        }
    }
}

impl Drop for NoAnswer {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some(serving) = self.serving.take() {
            let _ = serving.join();
        }
    }
}

/// Sends `signal` to the process `identity` names.
fn signal_to(identity: &ProcessStartIdentity, signal: rustix::process::Signal) {
    rustix::process::kill_process(
        rustix::process::Pid::from_raw(i32::try_from(identity.pid.get()).expect("an identifier"))
            .expect("an identifier"),
        signal,
    )
    .expect("signals the kr that waits");
}

/// Requires that the window ended in the stand-in shell: it ran, and its status is the one the
/// window's own shell printed for the `kr` it started.
fn ends_in_the_stand_in(window: &Window, what: &str) {
    let status = window.exit_status_after(0, "new-finished-", what);
    let shown = window.screen.since(0);
    assert_eq!(
        status,
        STAND_IN_STATUS,
        "{what}: the window ended in the stand-in shell: {}",
        String::from_utf8_lossy(&shown).escape_debug()
    );
    assert!(
        contains(&shown, STAND_IN_RAN),
        "{what}: the stand-in shell ran: {}",
        String::from_utf8_lossy(&shown).escape_debug()
    );
}

/// Requires that the window says nothing of KalaReach: a window that skips, or works, has no line.
fn says_nothing(window: &Window, what: &str) {
    let shown = window.screen.since(0);
    for word in [&b"KalaReach"[..], A_FALLBACK_LINE] {
        assert!(
            !contains(&shown, word),
            "{what}: the window says nothing of its own: {}",
            String::from_utf8_lossy(&shown).escape_debug()
        );
    }
}

/// Requires that `line` is the one line the window said before its shell ran.
fn says_one_line_before_the_shell(window: &Window, line: &str, what: &str) {
    let shown = String::from_utf8_lossy(&window.screen.since(0)).into_owned();
    let said = shown
        .find(line)
        .unwrap_or_else(|| panic!("{what}: the window said {line:?}: {}", shown.escape_debug()));
    let ran = shown
        .find(std::str::from_utf8(STAND_IN_RAN).expect("text"))
        .expect("the stand-in shell ran");
    assert!(said < ran, "{what}: the line comes before the shell");
    assert_eq!(
        shown.matches("plain shell:").count(),
        1,
        "{what}: one line and no more: {}",
        shown.escape_debug()
    );
}

/// KR-REQ-01.21, KR-REQ-07.42: a window whose `kr new --attach --or-shell` runs inside an attachment's
/// process tree, away from a terminal, or in the background of its terminal, makes no session. The
/// first and the third end in the shell and say nothing; the second has no terminal to give a
/// shell, and ends with its refusal. A window inside a session is the same: the session's worker
/// says this process is its own, so nothing is made and the shell is the person's.
///
/// Fails when the flag parses and does nothing: each window would make a session or fail with a
/// refusal, and none would end in the stand-in shell. Root is not a case here: the build host runs
/// the suite as an ordinary account, and the unit case of the first step holds it.
#[test]
fn a_window_inside_a_session_or_without_a_terminal_or_in_the_background_makes_no_session() {
    let host = Host::start();
    let shell = format!("SHELL={}", quoted(&host.stand_in_shell()));
    let options = host.session_options();

    // The variable of an attachment: the shell, no line, no create.
    let attached =
        host.window_ending(&host.or_shell_command(&format!("KR_ATTACHMENT=1 {shell}"), &options));
    ends_in_the_stand_in(&attached, "a window with KR_ATTACHMENT set");
    says_nothing(&attached, "a window with KR_ATTACHMENT set");
    assert_eq!(host.creates(), 0, "an attachment's window made no session");

    // No terminal: refused with no shell, and nothing made.
    let piped = host.window_ending(&format!(
        "{} </dev/null",
        host.or_shell_command(&shell, &options)
    ));
    let status = piped.exit_status_after(0, "new-finished-", "a window with no terminal");
    assert!(
        status != 0 && status != STAND_IN_STATUS,
        "a window with no terminal is refused and given no shell: status {status}"
    );
    assert!(
        !contains(&piped.screen.since(0), STAND_IN_RAN),
        "no shell is given where there is no terminal for it"
    );
    assert_eq!(
        host.creates(),
        0,
        "a window with no terminal made no session"
    );

    // In the background of its terminal: the window's shell starts the command under job control.
    let command = host.or_shell_command(&shell, &options);
    let background = Window::open(
        &host,
        &format!(
            "set -m; case $- in *m*) printf '\\njob-control-on\\n';; esac; {command} & wait $!; \
             printf '\\nnew-%s-%s\\n' finished \"$?\"; IFS= read -r _"
        ),
    );
    ends_in_the_stand_in(&background, "a window in the background of its terminal");
    assert!(
        contains(&background.screen.since(0), b"job-control-on"),
        "the window's shell has job control, so its command runs in the background"
    );
    says_nothing(&background, "a window in the background of its terminal");
    assert_eq!(
        host.creates(),
        0,
        "a window in the background made no session"
    );

    // Inside a session: the variable names a session whose worker says this process is its own.
    let (inside, _created) = host.create_in_window_with("", "IFS= read -r _");
    let before = host.creates();
    let nested = host.or_shell_command(
        &format!(
            "{shell} KR_RUNTIME_DIR={} KR_STATE_DIR={}",
            quoted(host.tree().paths().runtime_root()),
            quoted(host.tree().paths().state_root())
        ),
        &options,
    );
    let typed = inside.mark();
    inside.type_text(format!("{nested}; printf '\\nnested-%s-%s\\n' finished \"$?\"\r").as_bytes());
    assert_eq!(
        inside.exit_status_after(typed, "nested-finished-", "a command inside a session"),
        STAND_IN_STATUS,
        "a command typed inside a session ended in the shell"
    );
    assert!(
        contains(&inside.screen.since(typed), STAND_IN_RAN),
        "the shell the command gave inside the session ran"
    );
    assert!(
        !contains(&inside.screen.since(typed), A_FALLBACK_LINE),
        "a window inside a session says nothing"
    );
    assert_eq!(
        host.creates(),
        before,
        "inside a session no session is made"
    );
    assert_eq!(host.live_sessions(), 1, "the one session is the one inside");
}

/// KR-REQ-01.21, KR-REQ-07.42: a `KR_SESSION` that a window inherited and that is not true makes a
/// session at once: a session the host never held, a session that has closed (its worker has
/// ended), and a live session this process is not inside, each. No line is said.
///
/// Fails when the flag parses and does nothing: no session is made, and no prompt is reached.
#[test]
fn a_window_whose_session_variable_is_stale_or_names_another_session_makes_a_session() {
    let host = Host::start();
    let options = host.session_options();
    let other = host.create_invisible();
    let gone = host.create_invisible();
    let closed = host.kr(&["close", &gone.session_id.to_string()]);
    assert!(
        closed.status.success(),
        "kr close: {}",
        String::from_utf8_lossy(&closed.stderr)
    );
    host.wait_until_closed(&gone.session_id.to_string());

    for (variable, what) in [
        (NEVER_HELD.to_owned(), "a session the host never held"),
        (gone.session_id.to_string(), "a session that has closed"),
        (
            other.session_id.to_string(),
            "a live session this window is not inside",
        ),
    ] {
        let before = host.creates();
        let command =
            host.or_shell_command(&format!("'PS1={PROMPT}' KR_SESSION={variable}"), &options);
        let (window, queries) = Window::open_answering(
            &host,
            &format!("{command}; printf '\\nnew-%s-%s\\n' finished \"$?\"; IFS= read -r _"),
        );
        window.answered(0, queries);
        window.wait_for(0, PROMPT.as_bytes(), what);
        says_nothing(&window, what);
        assert_eq!(host.creates(), before + 1, "{what}: one session was made");
    }
}

/// KR-REQ-01.21, KR-REQ-07.42: a window finds no host in four ways, and each ends in the shell
/// after the one line of its own, with no daemon started. A host that was never set up, a start
/// that is chosen and is not running, a configuration document that cannot be used, and a host
/// that is there and never says hello (the look is bound at three seconds).
///
/// Fails when the flag parses and does nothing: the command would start a daemon or refuse, and
/// the stand-in shell would not run.
#[test]
fn a_window_with_no_host_says_why_in_one_line_before_its_shell_and_starts_nothing() {
    let host = Host::start();
    let shell = format!("SHELL={}", quoted(&host.stand_in_shell()));
    let options = host.session_options();
    let in_world = |world: &kr_ipc::testing::TempHost| {
        host.or_shell_command(
            &format!(
                "{shell} KR_RUNTIME_DIR={} KR_STATE_DIR={}",
                quoted(world.paths().runtime_root()),
                quoted(world.paths().state_root())
            ),
            &options,
        )
    };

    let chosen: &[u8] =
        br#"{"version": 1, "revision": 1, "startup": {"controller": "standalone"}}"#;
    for (what, document, line) in [
        (
            "a host that was never set up",
            None,
            "plain shell: KalaReach is not set up; run kr setup",
        ),
        (
            "a host with a start chosen that is not running",
            Some(chosen),
            "plain shell: KalaReach is not running; type kr to start it",
        ),
        (
            "a configuration document that cannot be used",
            Some(&b"this is not a document"[..]),
            "plain shell: KalaReach cannot read its settings; run kr doctor",
        ),
    ] {
        let world = kr_ipc::testing::TempHost::create();
        if let Some(document) = document {
            kr_ipc::paths::write_owner_only_file(
                &kr_cli::doctor::configuration::document_path(&world.environment()),
                document,
            )
            .expect("writes the configuration document");
        }
        let window = host.window_ending(&in_world(&world));
        ends_in_the_stand_in(&window, what);
        says_one_line_before_the_shell(&window, line, what);
        assert!(
            !world
                .environment()
                .controller_endpoint()
                .expect("an endpoint")
                .as_path()
                .exists(),
            "{what}: no daemon was started"
        );
    }

    let world = kr_ipc::testing::TempHost::create();
    let _silent = NoAnswer::at(&world.environment());
    let began = Instant::now();
    let window = host.window_ending(&in_world(&world));
    ends_in_the_stand_in(&window, "a host that never says hello");
    says_one_line_before_the_shell(
        &window,
        "plain shell: KalaReach made no session (",
        "a host that never says hello",
    );
    assert!(
        began.elapsed() < Duration::from_secs(30),
        "the look at the host is bound at three seconds: it took {:?}",
        began.elapsed()
    );
    assert_eq!(
        host.creates(),
        0,
        "the host of the other cases was never asked"
    );
}

/// KR-REQ-01.21, KR-REQ-07.42: a window whose create the host has not answered says so after two
/// seconds and ends in the shell at once at an interrupt or at a hangup, with no fallback line;
/// text typed in the wait is not lost and reaches the shell; a create that is answered before
/// the interrupt gives the session, and what is typed after goes to the session.
///
/// The interrupt and the hangup are sent to the `kr` itself: the window's own shell is not an
/// interactive one and would end with the signal. A create left in the wait leaves at most one idle
/// session, for `kr close --idle` to close: the host closes none of its own accord.
///
/// Fails when the flag parses and does nothing: no line is said at two seconds, and a signal ends
/// the command with the signal's status and no shell.
#[test]
fn a_window_that_waits_for_its_session_says_so_and_ends_in_the_shell_at_an_interrupt_or_a_hangup() {
    let host = Host::start();
    let shell = format!("SHELL={}", quoted(&host.stand_in_shell()));
    let options = host.session_options();
    let command = host.or_shell_command(&shell, &options);

    for (signal, what) in [
        (rustix::process::Signal::INT, "an interrupt"),
        (rustix::process::Signal::HUP, "a hangup"),
    ] {
        let held = host.hold_creates();
        let window = host.window_ending(&command);
        window.wait_for(0, THE_WAIT_LINE, what);
        assert!(
            !contains(&window.screen.since(0), STAND_IN_RAN),
            "{what}: no shell runs while the host has not answered"
        );
        signal_to(&window.kr_process(), signal);
        ends_in_the_stand_in(&window, what);
        let shown = window.screen.since(0);
        assert!(
            !contains(&shown, A_FALLBACK_LINE),
            "{what}: a wait the person ended has no fallback line: {}",
            String::from_utf8_lossy(&shown).escape_debug()
        );
        assert_eq!(
            shown
                .windows(THE_WAIT_LINE.len())
                .filter(|window| *window == THE_WAIT_LINE)
                .count(),
            1,
            "{what}: the wait line is said once"
        );
        drop(held);
    }
    // One session for each create left in the wait at most, and none of them attached.
    let settled = Instant::now();
    while host.creates() < 2 && settled.elapsed() < LIVENESS_DEADLINE {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        host.live_sessions() <= 2,
        "a window left in the wait leaves one idle session at most"
    );

    // What was typed in the wait is not lost: it is in the terminal's queue for the shell.
    let held = host.hold_creates();
    let typing = host.window_ending(
        &host.or_shell_command(&format!("'PS1={PLAIN_PROMPT}' SHELL=/bin/sh"), &options),
    );
    typing.wait_for(0, THE_WAIT_LINE, "the wait line, before the text is typed");
    typing.type_text(b"printf 'typed-%s\\n' in-the-wait\r");
    signal_to(&typing.kr_process(), rustix::process::Signal::INT);
    typing.wait_for(
        0,
        b"typed-in-the-wait",
        "the plain shell ran what was typed in the wait",
    );
    drop(held);

    // A create answered before the interrupt gives the session, and the text typed after goes to it.
    let held = host.hold_creates();
    let command = host.or_shell_command(&format!("'PS1={PROMPT}' {shell}"), &options);
    let (answered, queries) = Window::open_answering(
        &host,
        &format!("{command}; printf '\\nnew-%s-%s\\n' finished \"$?\"; IFS= read -r _"),
    );
    answered.wait_for(0, THE_WAIT_LINE, "the wait line, before the host answers");
    drop(held);
    answered.answered(0, queries);
    answered.wait_for(0, PROMPT.as_bytes(), "the answered create is a session");
    let typed = answered.mark();
    answered.type_text(b"printf 'typed-%s\\n' after-the-answer\r");
    answered.wait_for(
        typed,
        b"typed-after-the-answer",
        "the session's shell ran it",
    );
    assert!(
        !contains(&answered.screen.since(0), STAND_IN_RAN)
            && !contains(&answered.screen.since(0), A_FALLBACK_LINE),
        "an answered create is a session and not a fallback"
    );
}

/// KR-REQ-01.21, KR-REQ-07.42: a window that is closed after its session's first prompt ends its
/// `kr` by the hangup, puts its terminal back, and leaves the session the window made as it was:
/// live, for `kr close --idle` or the next attach, with no line said, no shell run and no session
/// closed.
///
/// The hangup is sent to the `kr` itself, as in the wait before the create is answered: the
/// window's own shell is not an interactive one and would end with the signal.
///
/// Fails when the hangup is caught and nothing ends (the wait for the status runs out), or when the
/// command closes the session of a window that was closed.
#[test]
fn a_window_closed_after_its_first_prompt_ends_by_the_hangup_and_leaves_its_session() {
    let host = Host::start();
    let shell = format!("SHELL={}", quoted(&host.stand_in_shell()));
    let command =
        host.or_shell_command(&format!("'PS1={PROMPT}' {shell}"), &host.session_options());
    let (window, queries) = Window::open_answering(
        &host,
        &format!("{command}; printf '\\nnew-%s-%s\\n' finished \"$?\"; IFS= read -r _"),
    );
    window.answered(0, queries);
    window.wait_for(0, PROMPT.as_bytes(), "the session's shell is reading");
    says_nothing(&window, "a window that works");
    assert_eq!(host.live_sessions(), 1, "the window made one session");

    signal_to(&window.kr_process(), rustix::process::Signal::HUP);
    assert_eq!(
        window.exit_status_after(0, "new-finished-", "the window's kr to end by the hangup"),
        128 + libc::SIGHUP,
        "a hangup after the first prompt ends the command by the signal"
    );
    window.wait_until_put_back("the terminal came back when the command ended");
    let shown = window.screen.since(0);
    assert!(
        !contains(&shown, STAND_IN_RAN) && !contains(&shown, A_FALLBACK_LINE),
        "a window that was closed gets no shell and no line: {}",
        String::from_utf8_lossy(&shown).escape_debug()
    );
    assert_eq!(
        host.live_sessions(),
        1,
        "the session of a window that was closed is not closed with it"
    );
}

/// KR-REQ-01.21, KR-REQ-07.42: a create the host refuses ends in the shell after the one line that
/// names what to do: the limit line names `kr close --idle` and no number; any other refusal is
/// `made no session` with the reason's first line. A mistake of usage on the line is the same, and
/// a line that asks for `--json` is a usage error with no shell.
///
/// Fails when the flag parses and does nothing: the refusal would end the command with its own
/// words and no shell.
#[test]
fn a_window_whose_create_is_refused_says_why_in_one_line_and_ends_in_the_shell() {
    let host = Host::start();
    let shell = format!("SHELL={}", quoted(&host.stand_in_shell()));
    let options = host.session_options();

    host.configure(&kr_protocol::hostinfo::configuration::Change::SessionLimit(
        Some(1),
    ));
    let _first = host.create_invisible();
    let over = host.window_ending(&host.or_shell_command(&shell, &options));
    ends_in_the_stand_in(&over, "a create over the limit");
    says_one_line_before_the_shell(
        &over,
        "plain shell: KalaReach has no room for another session; kr close --idle frees room",
        "a create over the limit",
    );
    assert_eq!(host.live_sessions(), 1, "the refused create left nothing");

    let before = host.creates();
    let mistaken =
        host.window_ending(&host.or_shell_command(&shell, &format!("{options} --no-such-option")));
    ends_in_the_stand_in(&mistaken, "a line with an option the command does not take");
    says_one_line_before_the_shell(
        &mistaken,
        "plain shell: KalaReach made no session (",
        "a line with an option the command does not take",
    );
    assert_eq!(host.creates(), before, "a usage mistake made no session");

    let machine = host.window_ending(&host.or_shell_command(&shell, &format!("{options} --json")));
    assert_eq!(
        machine.exit_status_after(0, "new-finished-", "a line that asks for --json"),
        2,
        "a line that asks for --json is a usage error"
    );
    assert!(
        !contains(&machine.screen.since(0), STAND_IN_RAN),
        "no shell is given to a script that reads a document"
    );
    assert_eq!(host.creates(), before, "a usage error made no session");
}

/// KR-REQ-01.21, KR-REQ-07.42: an attach that fails before its first frame closes the session its
/// create made, by identifier, and the window ends in the shell after the `made no session` line;
/// no session is left. The terminal here answers nothing the attach asks of it, which fails the
/// attach.
///
/// Fails when the flag parses and does nothing: the session stays live, and no shell runs.
#[test]
fn a_window_whose_attach_fails_before_its_first_frame_closes_its_session_and_ends_in_the_shell() {
    let host = Host::start();
    let shell = format!("SHELL={}", quoted(&host.stand_in_shell()));
    let window = host.window_ending(&host.or_shell_command(&shell, &host.session_options()));
    ends_in_the_stand_in(&window, "a window whose attach fails");
    says_one_line_before_the_shell(
        &window,
        "plain shell: KalaReach made no session (",
        "a window whose attach fails",
    );
    assert_eq!(host.creates(), 1, "the create was answered, once");
    until("the session the window made is closed", || {
        (host.live_sessions() == 0).then_some(())
    });
}

/// KR-REQ-01.21, KR-REQ-07.42: a window that works prints nothing of its own before the session's
/// first prompt, and nothing when its session ends cleanly; a failure after the create answered
/// holds the window for a key as `--hold-on-failure` does, and never gives a shell.
///
/// Fails when the flag parses and does nothing: the host would be asked for no session, or the
/// failure after the create would end in a shell.
#[test]
fn a_window_that_works_prints_nothing_and_a_failure_after_the_create_holds_it() {
    let host = Host::start();

    let (lost, created) = host.create_in_window_with("--or-shell", "IFS= read -r _");
    says_nothing(&lost, "a window that works");
    kill_own_child(&created.worker, "the worker");
    lost.wait_until_single_key(0, "new-finished-", "kr waits for a key");
    lost.wait_for(0, HELD, "the window says it is held");
    lost.type_text(b"x");
    lost.attachment_ended(
        0,
        "new-finished-",
        CONNECTION_LOST,
        CONNECTION_ENDED,
        "the attachment whose connection was lost, ended by one key",
    );
    assert!(
        !contains(&lost.screen.since(0), A_FALLBACK_LINE),
        "a failure after the create never gives a shell"
    );
    lost.wait_until_put_back("the terminal came back when the key ended the wait");
    worker_killed(&created.worker);
    host.wait_until_closed(&created.session_id.to_string());

    let (alone, exited) = host.create_in_window_with("--or-shell", "IFS= read -r _");
    let exiting = alone.mark();
    alone.type_text(b"exit 0\r");
    assert_eq!(
        alone.exit_status_after(exiting, "new-finished-", "a session whose shell exited"),
        CLEAN,
        "a shell's own exit ends the window with the shell's status"
    );
    assert!(
        !contains(&alone.screen.since(exiting), &exited_with(0)),
        "a session that ends cleanly leaves no closing report in a window"
    );
    alone.wait_until_put_back("the terminal came back when the session closed");
    ended(&exited.root, "the shell that exited");
}

/// KR-REQ-01.21, KR-REQ-07.42: `kr close --idle` closes the sessions of the environment that no one
/// is attached to and whose shell is at a prompt with nothing running under it, and only those, and
/// only once they are a minute old; it says how many in one line; and at the limit it frees the room
/// that the limit line of a window promises: the next window is a session.
///
/// Three sessions at a limit of three: one with no attachment and nothing running, one with an
/// attachment, one whose shell has a job in the background and no attachment. A window at the limit
/// gets the line that names the command. The command, run at once, closes none (they are young);
/// run after a minute, it closes the first and leaves the other two.
///
/// Fails today: the command takes no `--idle`.
#[test]
fn kr_close_idle_closes_only_the_old_unattached_sessions_at_a_prompt_with_nothing_running() {
    let host = Host::start();
    host.configure(&kr_protocol::hostinfo::configuration::Change::SessionLimit(
        Some(3),
    ));
    let shell = format!("SHELL={}", quoted(&host.stand_in_shell()));
    let options = host.session_options();

    let live_ids = || -> Vec<String> {
        host.kr_json(&["list"])["sessions"]
            .as_array()
            .expect("a list of sessions")
            .iter()
            .filter_map(|session| session["session_id"].as_str().map(str::to_owned))
            .collect()
    };
    // A window that makes a session and stays attached to it, and the session's identifier.
    let session_window = |what: &str| -> (Window, String) {
        let known = live_ids();
        let command = host.or_shell_command(&format!("'PS1={PROMPT}' {shell}"), &options);
        let (window, queries) = Window::open_answering(
            &host,
            &format!("{command}; printf '\\nnew-%s-%s\\n' finished \"$?\"; IFS= read -r _"),
        );
        window.answered(0, queries);
        window.wait_for(0, PROMPT.as_bytes(), what);
        let made = live_ids()
            .into_iter()
            .find(|id| !known.contains(id))
            .expect("the window made a session");
        (window, made)
    };

    let idle = host.create_invisible().session_id.to_string();
    let (_attached_window, attached) = session_window("the attached session");
    let (mut busy_window, busy) = session_window("the session that will run a job");
    let started = busy_window.mark();
    busy_window.type_text(b"sleep 600 & printf 'job-%s\\n' started\r");
    busy_window.wait_for(started, b"job-started", "the shell started its job");
    busy_window.end_the_shell();
    until("the session with a job has no attachment", || {
        (host.kr_json(&["status", &busy])["attachments"].as_u64() == Some(0)).then_some(())
    });

    // At the limit a window says which command frees room.
    let full = host.window_ending(&host.or_shell_command(&shell, &options));
    ends_in_the_stand_in(&full, "a window at the limit");
    says_one_line_before_the_shell(
        &full,
        "plain shell: KalaReach has no room for another session; kr close --idle frees room",
        "a window at the limit",
    );

    // Young sessions are left, and the line says how many were closed.
    let young = host.kr(&["close", "--idle"]);
    assert!(
        young.status.success(),
        "kr close --idle: {}",
        String::from_utf8_lossy(&young.stderr)
    );
    assert!(
        String::from_utf8_lossy(&young.stdout).contains("closed 0 idle sessions in environment"),
        "one line with the count: {}",
        String::from_utf8_lossy(&young.stdout)
    );
    assert_eq!(
        host.live_sessions(),
        3,
        "sessions younger than a minute stay"
    );

    std::thread::sleep(kr_cli::close_idle::MINIMUM_AGE + Duration::from_secs(2));
    let closed = host.kr_json(&["close", "--idle"]);
    assert_eq!(closed["closed"], 1, "one session was idle: {closed}");
    let listed = host.kr_json(&["list"]);
    let left: Vec<&str> = listed["sessions"]
        .as_array()
        .expect("a list of sessions")
        .iter()
        .filter_map(|session| session["session_id"].as_str())
        .collect();
    assert_eq!(left.len(), 2, "two sessions are left: {listed}");
    assert!(
        left.contains(&attached.as_str())
            && left.contains(&busy.as_str())
            && !left.contains(&idle.as_str()),
        "the attached session and the one with a job stay, the idle one is closed: {listed}"
    );

    // The room is there: the next window is a session.
    let command = host.or_shell_command(&format!("'PS1={PROMPT}' {shell}"), &options);
    let (window, queries) = Window::open_answering(
        &host,
        &format!("{command}; printf '\\nnew-%s-%s\\n' finished \"$?\"; IFS= read -r _"),
    );
    window.answered(0, queries);
    window.wait_for(0, PROMPT.as_bytes(), "the next window is a session");
    says_nothing(&window, "the window that finds room");
    assert_eq!(host.live_sessions(), 3);
}

/// The 16 hexadecimal digits that follow `prefix` in `shown`, as a number.
#[cfg(target_os = "linux")]
fn hexadecimal_after(shown: &str, prefix: &str) -> Option<u64> {
    shown.match_indices(prefix).find_map(|(at, _)| {
        let digits = shown.get(at + prefix.len()..at + prefix.len() + 16)?;
        u64::from_str_radix(digits, 16).ok()
    })
}

/// KR-REQ-01.21, KR-REQ-07.42: the plain shell a window ends in is a shell as the person's terminal
/// would have started it. `kr` is gone from the process (the shell's status is the window's), the
/// shell has the default disposition of SIGPIPE, which the Rust runtime ignores and an `exec`
/// would hand on, and blocks no signal; it holds no socket and no pipe it inherited; and the
/// terminal is in line mode with echo. It is not a login shell, which only macOS asks for.
///
/// The window reaches the shell at the end of the longest road to it: `kr` connects to the host,
/// asks for a session and is answered, catches the signals it holds for its life, puts the terminal
/// in the mode of an attachment, is refused its first frame by a terminal that answers nothing, and
/// goes back to the person's terminal; the session it made is closed. What the shell reads is what
/// that work left, which a window that goes straight to the shell has not done.
///
/// Linux only: the dispositions are read from `/proc`. Fails when the flag parses and does
/// nothing: no shell runs.
#[cfg(target_os = "linux")]
#[test]
fn the_plain_shell_a_window_ends_in_has_default_signals_no_inherited_descriptor_and_a_cooked_terminal()
 {
    let host = Host::start();
    // A copy of the system's shell under a name of its own, so that the case reads the name it was
    // started under and runs a real shell that reads the terminal.
    let copy = host.work.join("kr-test-sh");
    std::fs::copy("/bin/sh", &copy).expect("a copy of the system's shell");
    std::fs::set_permissions(&copy, std::fs::Permissions::from_mode(0o755))
        .expect("makes it a program");
    // No variable of an attachment: the window asks the host for a session, and the terminal that
    // answers nothing fails its attach, so the shell comes after the `made no session` line.
    let command = host.or_shell_command(
        &format!("'PS1={PLAIN_PROMPT}' SHELL={}", quoted(&copy)),
        &host.session_options(),
    );
    let window = host.window_ending(&command);
    window.wait_for(0, PLAIN_PROMPT.as_bytes(), "the plain shell is reading");
    assert_eq!(
        host.creates(),
        1,
        "the window reached its shell after a create that was answered"
    );
    let said = String::from_utf8_lossy(&window.screen.since(0)).into_owned();
    assert!(
        said.contains("plain shell: KalaReach made no session (")
            && said.matches("plain shell:").count() == 1,
        "the shell came after a failed attach, which said so in one line: {}",
        said.escape_debug()
    );
    until("the session the failed attach made is closed", || {
        (host.live_sessions() == 0).then_some(())
    });

    let mark = window.mark();
    window.type_text(b"printf 'zero-%s\\n' \"$0\"\r");
    // The shell is run by the path `SHELL` names, so `$0` is that path; a login shell's is the file
    // name with a dash before it, which this does not match.
    let zero = format!("zero-{}", copy.display());
    window.wait_for(
        mark,
        zero.as_bytes(),
        "the shell was started by its own path: not as a login shell, which only macOS asks for",
    );

    let mark = window.mark();
    window.type_text(
        b"printf 'sigign-%s\\n' \"$(awk '/^SigIgn:/ {print $2}' /proc/$$/status)\"; \
          printf 'sigblk-%s\\n' \"$(awk '/^SigBlk:/ {print $2}' /proc/$$/status)\"; \
          ls -l /proc/$$/fd; printf 'descriptors-%s\\n' done\r",
    );
    window.wait_for(mark, b"descriptors-done", "the shell's state was read");
    let shown = String::from_utf8_lossy(&window.screen.since(mark)).into_owned();
    let ignored = hexadecimal_after(&shown, "sigign-").expect("the ignored signals");
    let blocked = hexadecimal_after(&shown, "sigblk-").expect("the blocked signals");
    assert_eq!(
        ignored & (1 << (libc::SIGPIPE - 1)),
        0,
        "SIGPIPE has its default disposition in the shell: {shown}"
    );
    assert_eq!(blocked, 0, "no signal is blocked in the shell: {shown}");
    assert!(
        !shown.contains("socket:") && !shown.contains("pipe:"),
        "the shell holds no socket and no pipe it inherited: {shown}"
    );

    let mark = window.mark();
    window.type_text(b"stty -a; printf 'terminal-%s\\n' done\r");
    window.wait_for(mark, b"terminal-done", "the terminal's modes were read");
    let modes = String::from_utf8_lossy(&window.screen.since(mark)).into_owned();
    let words: Vec<&str> = modes
        .split(|character: char| character.is_whitespace() || character == ';')
        .collect();
    for mode in ["icanon", "echo"] {
        assert!(
            words.contains(&mode) && !words.contains(&format!("-{mode}").as_str()),
            "the terminal is in line mode with echo ({mode}): {modes}"
        );
    }

    let mark = window.mark();
    window.type_text(b"exit 5\r");
    assert_eq!(
        window.exit_status_after(mark, "new-finished-", "the shell's own exit"),
        5,
        "kr is no longer between the shell and the window: its status is the shell's"
    );
}

/// The value of a KDE configuration file's line as the file keeps it, back to the text it holds.
fn kconfig_unescaped(value: &str) -> String {
    let mut text = String::new();
    let mut characters = value.chars();
    while let Some(character) = characters.next() {
        if character != '\\' {
            text.push(character);
            continue;
        }
        match characters.next() {
            Some('s') => text.push(' '),
            Some('n') => text.push('\n'),
            Some('t') => text.push('\t'),
            Some('r') => text.push('\r'),
            Some(other) => text.push(other),
            None => text.push('\\'),
        }
    }
    text
}

/// KR-REQ-01.21, KR-REQ-07.42: a new window opened through the Konsole profile creates a session,
/// each time. The profile is installed with the real command, the command is read back out of the
/// file Konsole reads and run exactly as it is stored, twice, in a real pseudo-terminal against one
/// real control daemon, with `kr` in a directory whose name holds a space; the session list shows
/// two live sessions, one attachment each.
///
/// The host is set up as a person sets it up: the shell mode through `kr host shell-mode`, the
/// execution context through the configuration document, and the shell through the window's
/// `SHELL`.
#[test]
fn a_new_window_through_the_konsole_profile_creates_a_session_each_time() {
    use kr_shell_integration::host::terminal_profile::record::{PROFILE_WRITTEN, ProfileRecord};
    use kr_shell_integration::host::terminal_profile::{
        self as profile, ProfileHome, ProfileTerminal,
    };

    let host = Host::start();
    host.kr_json(&["host", "shell-mode", "--set", "native_compat"]);
    {
        let environment = host.environment();
        let writers =
            kr_cli::barrier::hold_for_configuration(&environment).expect("the writers' lock");
        let permit = kr_cli::barrier::permit(&writers, &kr_cli::doctor::configuration::WRITTEN)
            .expect("a permit");
        kr_cli::doctor::configuration::apply(
            &environment,
            &kr_protocol::hostinfo::configuration::Change::WorkerProfile(
                kr_protocol::identity::WorkerProfile::HeadlessUser,
            ),
            &permit,
        )
        .expect("this host creates headless sessions");
    }

    // A `kr` in a directory whose name holds a space, as the macOS store's is, and Konsole standing
    // in on the path of the person who installs.
    let program_directory = host.root().join("kr dir");
    std::fs::create_dir(&program_directory).expect("a directory");
    for name in ["kr", "kr-attach-guard"] {
        kr_ipc::testing::place_program(
            &support::command_binaries().join(name),
            &program_directory.join(name),
        );
    }
    let programs = host.root().join("programs");
    std::fs::create_dir(&programs).expect("a directory");
    std::fs::write(programs.join("konsole"), b"#!/bin/sh\n").expect("Konsole stands in");
    let places = ProfileHome::under(&host.home, vec![programs]);
    let command: Vec<String> = [
        program_directory.join("kr").to_str().expect("text"),
        "new",
        "--attach",
        "--or-shell",
    ]
    .map(str::to_owned)
    .to_vec();
    {
        let paths = host.tree().paths();
        let writers = kr_cli::barrier::hold(paths).expect("the writers' lock");
        let permit = kr_cli::barrier::permit(&writers, &PROFILE_WRITTEN).expect("a permit");
        let record = ProfileRecord::in_state_directory(paths.state_root());
        let held = record.hold(&permit).expect("holds the record");
        let plan =
            profile::plan(ProfileTerminal::Konsole, &places, &command, None).expect("a plan");
        profile::install(&held, &plan).expect("installs");
    }

    // What Konsole reads from the file is what the window runs.
    let file = host.home.join(".local/share/konsole/KalaReach.profile");
    let written = std::fs::read_to_string(&file).expect("the profile");
    let stored = kconfig_unescaped(
        written
            .lines()
            .find_map(|line| line.strip_prefix("Command="))
            .expect("the profile holds a command"),
    );
    let open = || {
        let (window, queries) = Window::open_answering(
            &host,
            &format!("{stored}; printf '\\nnew-%s-%s\\n' finished \"$?\"; IFS= read -r _"),
        );
        window.answered(0, queries);
        window
    };
    let sessions_attached = |wanted: usize| -> Vec<Value> {
        until(
            "the sessions of the windows opened through the profile",
            || {
                let listed = host.kr_json(&["list"]);
                let sessions = listed["sessions"]
                    .as_array()
                    .expect("a list of sessions")
                    .clone();
                (sessions.len() == wanted
                    && sessions
                        .iter()
                        .all(|session| session["state"] == "live" && session["attachments"] == 1))
                .then_some(sessions)
            },
        )
    };

    let first = open();
    let one = sessions_attached(1);
    let second = open();
    let two = sessions_attached(2);
    assert_ne!(
        two[0]["session_id"], two[1]["session_id"],
        "each window has a session of its own"
    );
    assert!(
        two.iter()
            .any(|session| session["session_id"] == one[0]["session_id"]),
        "the first window's session is still there"
    );

    // Each window is closed with its session.
    let workers: Vec<_> = two
        .iter()
        .map(|session| {
            let id: SessionId = session["session_id"]
                .as_str()
                .expect("an identifier")
                .parse()
                .expect("a session identifier");
            (id, host.worker_of(id))
        })
        .collect();
    for (id, _) in &workers {
        let closed = host.kr(&["close", &id.to_string()]);
        assert!(
            closed.status.success(),
            "kr close: {}",
            String::from_utf8_lossy(&closed.stderr)
        );
        host.wait_until_closed(&id.to_string());
    }
    for (_, worker) in &workers {
        assert_eq!(worker_exit_status(worker), 0);
    }
    drop((first, second));
}

/// `kr` typed alone at a terminal creates a session as `kr new` does, and attaches that terminal to
/// it: one live session with one attachment, which closes with its worker's own status.
///
/// The host is set up as a person sets it up: the shell mode through `kr host shell-mode`, the
/// execution context through the configuration document, and the shell through the window's
/// `SHELL`.
#[test]
fn a_bare_kr_at_a_terminal_creates_a_session_and_attaches_it() {
    let host = Host::start();
    host.kr_json(&["host", "shell-mode", "--set", "native_compat"]);
    {
        let environment = host.environment();
        let writers =
            kr_cli::barrier::hold_for_configuration(&environment).expect("the writers' lock");
        let permit = kr_cli::barrier::permit(&writers, &kr_cli::doctor::configuration::WRITTEN)
            .expect("a permit");
        kr_cli::doctor::configuration::apply(
            &environment,
            &kr_protocol::hostinfo::configuration::Change::WorkerProfile(
                kr_protocol::identity::WorkerProfile::HeadlessUser,
            ),
            &permit,
        )
        .expect("this host creates headless sessions");
    }

    let (window, queries) = Window::open_answering(
        &host,
        &format!(
            "{}; printf '\\nbare-%s-%s\\n' finished \"$?\"; IFS= read -r _",
            quoted(&kr())
        ),
    );
    window.answered(0, queries);
    let sessions = until("the session that a bare kr created", || {
        let listed = host.kr_json(&["list"]);
        let sessions = listed["sessions"]
            .as_array()
            .expect("a list of sessions")
            .clone();
        (sessions.len() == 1 && sessions[0]["state"] == "live" && sessions[0]["attachments"] == 1)
            .then_some(sessions)
    });
    assert_eq!(sessions.len(), 1, "one session is made");
    assert_eq!(
        sessions[0]["attachments"], 1,
        "this terminal is attached to it"
    );

    let id: SessionId = sessions[0]["session_id"]
        .as_str()
        .expect("an identifier")
        .parse()
        .expect("a session identifier");
    let worker = host.worker_of(id);
    let closed = host.kr(&["close", &id.to_string()]);
    assert!(
        closed.status.success(),
        "kr close: {}",
        String::from_utf8_lossy(&closed.stderr)
    );
    host.wait_until_closed(&id.to_string());
    assert_eq!(worker_exit_status(&worker), 0);
    // The bare kr's own status is the one an attachment of `kr new` ends with when its session was
    // closed on request.
    window.attachment_ended(
        0,
        "bare-finished-",
        CLEAN,
        CLOSED_ON_REQUEST,
        "the attachment of a bare kr ended with its session",
    );
    drop(window);
}

/// What the parser says of a line of no word at all: it would show the help for want of a command,
/// and the usage says the line is not one the command takes.
const A_BARE_LINE_IS_REFUSED: &str = "the command line is not one this command takes";

/// What the parser says of a word that is no command of the program, and of an option that the
/// command does not take. It names the kind of the mistake and never repeats what was typed.
const AN_UNKNOWN_COMMAND: &str = "a subcommand this command does not have was given";
const AN_UNKNOWN_OPTION: &str = "an argument this command does not take was given";

/// A line that only the help prints, as the line of a refusal never does.
const THE_HELPS_FIRST_LINE: &str = "KalaReach: persistent terminal sessions";

/// What the parser ends every usage mistake with: the one thing a refusal of the command's own says
/// and a refusal of `kr new` does not.
const THE_PARSERS_HINT: &str = "try '--help'";

/// How long the line that runs in the background of the window's terminal has to end. A line that
/// is refused ends at once; a faulty one can stop at its first read of the terminal.
const A_LINE_IN_THE_BACKGROUND_ENDS_WITHIN: Duration = Duration::from_secs(60);

/// A loopback address that only counts what asks it, for the case that must see whether the
/// update pointer is asked. It ends with the case, and no wait of it outlasts the window's own
/// liveness limit.
struct Counted {
    port: u16,
    asked: Arc<std::sync::atomic::AtomicUsize>,
    stop: Arc<std::sync::atomic::AtomicBool>,
    serving: Option<std::thread::JoinHandle<()>>,
}

impl Counted {
    fn start() -> Self {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a loopback listener");
        listener
            .set_nonblocking(true)
            .expect("a listener that does not wait");
        let port = listener.local_addr().expect("an address").port();
        let (asked, stop) = (
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicBool::new(false)),
        );
        let (counting, stopped) = (Arc::clone(&asked), Arc::clone(&stop));
        let serving = std::thread::spawn(move || {
            let began = Instant::now();
            while !stopped.load(Ordering::SeqCst) && began.elapsed() < LIVENESS_DEADLINE {
                // A request is counted while its connection is still held, and dropped with the
                // connection afterwards: nothing answers it.
                if let Ok((_connection, _)) = listener.accept() {
                    counting.fetch_add(1, Ordering::SeqCst);
                } else {
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        });
        Self {
            port,
            asked,
            stop,
            serving: Some(serving),
        }
    }

    /// How many requests the address has taken.
    fn requests(&self) -> usize {
        self.asked.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some(serving) = self.serving.take() {
            let _ = serving.join();
        }
    }
}

/// A world with no host at all, as a tester build that was never set up finds it: its runtime
/// folder is empty, its state folder holds only the mark that setup writes once a person was told
/// what the daily check does, so a check is due, nothing listens in it and no start is chosen. The
/// address that a tester build reads its pointer from is set to a listener that counts.
///
/// A line that reached the path of `kr new` would be refused before it started anything, and would
/// say so by its own words; a notice that ran after a refused line would make files, read the
/// address and write its record.
struct NoHost {
    runtime: PathBuf,
    state: PathBuf,
    pointer: Counted,
}

impl NoHost {
    fn make(host: &Host, name: &str) -> Self {
        let (runtime, state) = (
            host.root().join(format!("{name}-run")),
            host.root().join(format!("{name}-state")),
        );
        for directory in [&runtime, &state] {
            std::fs::create_dir_all(directory).expect("a directory");
            std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700))
                .expect("makes it the owner's alone");
        }
        kr_cli::update_notice::mark_told(&state).expect("setup's mark");
        Self {
            runtime,
            state,
            pointer: Counted::start(),
        }
    }

    /// The start of a command line that runs `kr` in this world, with `variables` as well.
    fn kr_with(&self, variables: &str) -> String {
        format!(
            "env KR_RUNTIME_DIR={} KR_STATE_DIR={} \
             KR_UPDATE_POINTER_ADDRESS=http://127.0.0.1:{}/tester/latest.json \
             KR_UPDATE_POINTER_BASE=http://127.0.0.1:{}/releases {variables} {}",
            quoted(&self.runtime),
            quoted(&self.state),
            self.pointer.port,
            self.pointer.port,
            quoted(&kr())
        )
    }

    /// Every file and folder of the world with the whole content of each file.
    fn held(&self) -> Vec<(PathBuf, Option<Vec<u8>>)> {
        fn everything_in(directory: &Path, found: &mut Vec<(PathBuf, Option<Vec<u8>>)>) {
            for entry in std::fs::read_dir(directory).expect("a directory") {
                let path = entry.expect("an entry").path();
                if path.is_dir() {
                    found.push((path.clone(), None));
                    everything_in(&path, found);
                } else {
                    let content = std::fs::read(&path).expect("a file");
                    found.push((path, Some(content)));
                }
            }
        }

        let mut found = Vec::new();
        for directory in [&self.runtime, &self.state] {
            everything_in(directory, &mut found);
        }
        found.sort();
        found
    }
}

/// The text that a window shows from the end of the line of `after` to the line of `marker`.
fn shown_between(shown: &str, after: Option<&str>, marker: &str) -> String {
    let start = after.map_or(0, |earlier| {
        let at = shown.find(earlier).expect("the earlier marker was printed");
        at + shown[at..].find('\n').map_or(0, |end| end + 1)
    });
    let end = shown.find(marker).expect("the marker was printed");
    shown[start..end].to_owned()
}

/// `kr` typed alone where standard input, standard output and standard error are not all terminals
/// starts nothing and makes nothing: it is a line that lacks a command, so it says so in the
/// parser's own words and exits with the parser's status, and the update notice does not follow it.
/// `kr --json` alone, at a terminal, is refused the same way, and so is a bare `kr` in the
/// background of its terminal: the window's shell starts it under job control (`set -m`, then `&`
/// and `wait`), so that it keeps the terminal as its input and another process group holds the
/// terminal's foreground.
///
/// Each line says the parser's words between its own marker and the one before it, and the world's
/// folders are compared, name by name and byte by byte, before any status is read. One line takes
/// its input from a regular file, and one has its standard error in a file of its own, where its
/// words are read.
///
/// The notice stays away from every refused line, not only a bare one or one with `--json`: a
/// command the program does not have, an option it does not take, an option that a known command
/// does not take, a bad word before `--help` and one empty word are lines of this case too, and
/// each is refused in the parser's words for its mistake.
#[test]
fn a_bare_kr_without_three_terminals_is_refused_and_makes_nothing() {
    let host = Host::start();
    let world = NoHost::make(&host, "no-host");
    let (input, errors) = (host.root().join("typed-input"), host.root().join("errors"));
    std::fs::write(&input, b"\n").expect("an input file");
    let before = world.held();
    assert!(
        !before.is_empty(),
        "the world holds setup's mark: {before:?}"
    );

    let bare = world.kr_with("");
    let mut window = Window::open(
        &host,
        &format!(
            "{bare} </dev/null; printf '\\nonly-output-%s\\n' \"$?\"; \
             {{ {bare}; printf '\\nonly-input-%s\\n' \"$?\"; }} | cat; \
             {{ {bare} </dev/null; printf '\\nneither-%s\\n' \"$?\"; }} | cat; \
             {bare} <{}; printf '\\nfrom-a-file-%s\\n' \"$?\"; \
             {bare} 2>{}; printf '\\nerrors-in-a-file-%s\\n' \"$?\"; \
             {bare} --json; printf '\\njson-%s\\n' \"$?\"; \
             {bare} bogus; printf '\\nunknown-command-%s\\n' \"$?\"; \
             {bare} --bogus; printf '\\nunknown-option-%s\\n' \"$?\"; \
             {bare} list --bogus; printf '\\nbad-option-%s\\n' \"$?\"; \
             {bare} bogus --help; printf '\\nbad-word-before-help-%s\\n' \"$?\"; \
             {bare} ''; printf '\\nempty-word-at-a-terminal-%s\\n' \"$?\"; \
             {bare} '' </dev/null; printf '\\nempty-word-away-%s\\n' \"$?\"; \
             printf '\\nforeground-lines-done\\n'; \
             set -m; case $- in *m*) printf '\\njob-control-on\\n';; \
             *) printf '\\njob-control-off\\n';; esac; \
             {bare} & wait $!; printf '\\nin-the-background-%s\\n' \"$?\"; \
             printf '\\nall-done\\n'",
            quoted(&input),
            quoted(&errors)
        ),
    );
    // Each line's marker, what it is, and the words of the parser's refusal that it must say.
    let markers = [
        (
            "only-output-",
            "kr with only its output at a terminal",
            A_BARE_LINE_IS_REFUSED,
        ),
        (
            "only-input-",
            "kr with only its input at a terminal",
            A_BARE_LINE_IS_REFUSED,
        ),
        (
            "neither-",
            "kr with neither at a terminal",
            A_BARE_LINE_IS_REFUSED,
        ),
        (
            "from-a-file-",
            "kr with its input from a regular file",
            A_BARE_LINE_IS_REFUSED,
        ),
        (
            "errors-in-a-file-",
            "kr with its errors in a file",
            A_BARE_LINE_IS_REFUSED,
        ),
        ("json-", "kr --json alone at a terminal", ""),
        (
            "unknown-command-",
            "kr with a command it does not have",
            AN_UNKNOWN_COMMAND,
        ),
        (
            "unknown-option-",
            "kr with an option it does not take",
            AN_UNKNOWN_OPTION,
        ),
        (
            "bad-option-",
            "kr list with an option it does not take",
            AN_UNKNOWN_OPTION,
        ),
        (
            "bad-word-before-help-",
            "kr with a bad word before --help",
            AN_UNKNOWN_COMMAND,
        ),
        (
            "empty-word-at-a-terminal-",
            "kr with one empty word at a terminal",
            AN_UNKNOWN_COMMAND,
        ),
        (
            "empty-word-away-",
            "kr with one empty word and its input away from a terminal",
            AN_UNKNOWN_COMMAND,
        ),
        (
            "in-the-background-",
            "kr in the background of its terminal",
            A_BARE_LINE_IS_REFUSED,
        ),
    ];
    // The lines before the last one end by themselves. The last one runs in the background of the
    // window's terminal, where a faulty kr can stop at its first read of the terminal and leave the
    // shell waiting for it: it has a bound of its own, and at the bound the case ends its own shell
    // through its handle and goes on to the same assertions, so that a fault is found in what the
    // case reads and not in the wait alone. The folders are looked at before any status is read.
    window.wait_for(
        0,
        b"foreground-lines-done",
        "the lines that run in the window's foreground",
    );
    if !window.shows_within(b"all-done", A_LINE_IN_THE_BACKGROUND_ENDS_WITHIN) {
        window.end_the_shell();
    }
    assert_eq!(
        world.held(),
        before,
        "nothing was made or changed in the host's folders"
    );
    assert_eq!(
        world.pointer.requests(),
        0,
        "the update pointer's address was never asked"
    );

    let shown = String::from_utf8_lossy(&window.screen.since(0)).into_owned();
    assert!(
        shown.contains("job-control-on"),
        "the window's shell has job control, so its last line runs in the background of the \
         terminal: {}",
        shown.escape_debug()
    );
    let in_the_file = std::fs::read_to_string(&errors).expect("the errors the line wrote");
    let mut earlier = None;
    for (marker, what, says) in markers {
        let status = window.status_shown_after(0, marker);
        assert!(
            status.is_some(),
            "{what} ended with a status within the window's bound: {}",
            shown.escape_debug()
        );
        let said = if marker == "errors-in-a-file-" {
            in_the_file.clone()
        } else {
            shown_between(&shown, earlier, marker)
        };
        assert!(
            said.contains(THE_PARSERS_HINT),
            "{what} says the parser's words: {}",
            said.escape_debug()
        );
        assert!(
            said.contains(says),
            "{what} is refused in the parser's words for its mistake: {}",
            said.escape_debug()
        );
        assert!(
            !said.contains(THE_HELPS_FIRST_LINE),
            "{what} is refused and is not answered with the help: {}",
            said.escape_debug()
        );
        assert!(
            !said.contains("are not terminals"),
            "{what} did not reach the path of kr new: {}",
            said.escape_debug()
        );
        assert_eq!(status, Some(2), "{what} is a usage mistake");
        earlier = Some(marker);
    }

    // The control: the same world, asked by a line that is no refusal, at a terminal, is followed by
    // the notice, which makes the host's files and asks the address. A case that cannot see that
    // would pass for a notice that ran after every refused line.
    let control = NoHost::make(&host, "control");
    let (control_before, control_bare) = (control.held(), control.kr_with(""));
    let window = Window::open(
        &host,
        &format!("{control_bare} --version; printf '\\ncontrol-%s\\n' \"$?\""),
    );
    assert_eq!(window.exit_status_after(0, "control-", "kr --version"), 0);
    assert!(
        control.pointer.requests() >= 1,
        "the notice asked the address after a line that is no refusal"
    );
    assert_ne!(
        control.held(),
        control_before,
        "and it made the files of a read"
    );
}

/// `kr` typed alone inside a session refuses, as `kr new` inside one does not: with one sentence
/// that names `kr new`, the status of a usage mistake, and nothing started or written. Either
/// variable that marks a session does it, and the notice does not follow.
#[test]
fn a_bare_kr_inside_a_session_is_refused_and_makes_nothing() {
    let host = Host::start();
    let world = NoHost::make(&host, "in-a-session");
    let before = world.held();

    let window = Window::open(
        &host,
        &format!(
            "{}; printf '\\nsession-%s\\n' \"$?\"; {}; printf '\\nattachment-%s\\n' \"$?\"; \
             printf '\\nall-done\\n'",
            world.kr_with("KR_SESSION=1"),
            world.kr_with("KR_ATTACHMENT=1")
        ),
    );
    // Both lines are over when the shell prints its completion marker: wait for that, and look at
    // the folders and the requests before any status is read.
    window.wait_for(0, b"all-done", "the window's shell ended both lines");
    assert_eq!(
        world.held(),
        before,
        "nothing was made or changed in the host's folders"
    );
    assert_eq!(
        world.pointer.requests(),
        0,
        "the update pointer's address was never asked"
    );
    let shown = String::from_utf8_lossy(&window.screen.since(0)).into_owned();
    for (marker, after, what) in [
        ("session-", None, "kr with KR_SESSION set"),
        ("attachment-", Some("session-"), "kr with KR_ATTACHMENT set"),
    ] {
        let status = window.status_shown_after(0, marker);
        assert!(
            status.is_some(),
            "{what} ended with a status: {}",
            shown.escape_debug()
        );
        let said = shown_between(&shown, after, marker);
        assert!(
            said.contains("You are in a KalaReach session. To start another one, run `kr new`."),
            "{what} says it is in a session and names kr new: {}",
            said.escape_debug()
        );
        assert!(
            !said.contains(A_BARE_LINE_IS_REFUSED) && !said.contains("are not terminals"),
            "{what} is refused by the sentence of the bare form alone: {}",
            said.escape_debug()
        );
        assert_eq!(status, Some(2), "{what} is a usage mistake");
    }
}

/// A program on this machine's search path.
fn on_the_path(program: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|directory| directory.join(program))
        .find(|candidate| candidate.is_file())
}

/// Whether every program a headless emulator run needs is here. Where one is not, the case is
/// skipped out loud, unless `KR_REQUIRE_LINUX_TERMINALS` is set, which makes it a failure: the
/// build box sets it, so a machine that lost its emulators cannot pass for one that ran them.
fn emulator_programs_are_here(programs: &[&str]) -> bool {
    let missing: Vec<&&str> = programs
        .iter()
        .filter(|program| on_the_path(program).is_none())
        .collect();
    if missing.is_empty() {
        return true;
    }
    assert!(
        std::env::var_os("KR_REQUIRE_LINUX_TERMINALS").is_none(),
        "KR_REQUIRE_LINUX_TERMINALS is set, and {missing:?} are not installed here"
    );
    eprintln!("skipped: {missing:?} are not installed here");
    false
}

/// A real terminal application opened on a virtual display and a bus of their own, running a shell
/// script, and the process group it runs in, ended by its exact identifier when this is dropped.
///
/// The bus the application runs on starts the desktop's document portal, whose runtime directory is
/// the case's own, and the portal mounts a file system of its own in it (`doc`). A group that is
/// killed leaves that mount behind with no portal to serve it, and a mount under the case's tree
/// stops anything that removes the tree. So ending the group also takes down every mount the
/// session left under the case's tree, whichever of the applications started the portal.
struct HeadlessEmulator {
    child: std::cell::RefCell<std::process::Child>,
    /// What the script and the application printed.
    log: PathBuf,
    /// The case's tree, under which nothing stays mounted once the application has ended.
    root: PathBuf,
    /// Whether the group has been ended already, so that it is not signalled again by a number the
    /// system may have given to another process since.
    ended: std::cell::Cell<bool>,
}

/// The mount points under `root`, deepest first, from the kernel's table of this process's mounts.
fn mounts_under(root: &Path) -> std::io::Result<Vec<PathBuf>> {
    use std::os::unix::ffi::OsStringExt as _;

    let root = std::fs::canonicalize(root)?;
    let table = std::fs::read_to_string("/proc/self/mountinfo")?;
    let mut found: Vec<PathBuf> = table
        .lines()
        // The fifth field is the mount point, with a space, a tab, a line break and a backslash
        // written as three octal digits after a backslash.
        .filter_map(|line| line.split(' ').nth(4))
        .map(|field| {
            let bytes = field.as_bytes();
            let mut decoded = Vec::with_capacity(bytes.len());
            let mut at = 0;
            while at < bytes.len() {
                let octal = (bytes[at] == b'\\')
                    .then(|| bytes.get(at + 1..at + 4))
                    .flatten()
                    .and_then(|digits| std::str::from_utf8(digits).ok())
                    .and_then(|digits| u8::from_str_radix(digits, 8).ok());
                match octal {
                    Some(byte) => {
                        decoded.push(byte);
                        at += 4;
                    }
                    None => {
                        decoded.push(bytes[at]);
                        at += 1;
                    }
                }
            }
            PathBuf::from(std::ffi::OsString::from_vec(decoded))
        })
        .filter(|mount| mount.starts_with(&root))
        .collect();
    found.sort_by_key(|mount| std::cmp::Reverse(mount.components().count()));
    Ok(found)
}

/// Takes down a mount with FUSE's own program, which lets a user unmount what is theirs, under
/// either of the names it is installed by.
fn unmount(mount: &Path) -> Result<(), String> {
    let mut why = String::from("no unmount program is installed");
    for program in ["fusermount3", "fusermount"] {
        match std::process::Command::new(program)
            .arg("-u")
            .arg("--")
            .arg(mount)
            .stdin(std::process::Stdio::null())
            .output()
        {
            Ok(output) if output.status.success() => return Ok(()),
            Ok(output) => {
                why = format!(
                    "{program} -u: {} {}",
                    output.status,
                    String::from_utf8_lossy(&output.stderr).trim()
                );
            }
            Err(error) => why = format!("{program} did not start: {error}"),
        }
    }
    Err(why)
}

/// How long the process a rootless container runtime keeps beside its containers is given to be
/// gone once it has been told to end.
const PAUSE_PROCESS_ENDS_WITHIN: Duration = Duration::from_secs(10);

/// Ends the process a rootless container runtime keeps beside its containers, if the application
/// the case ran asked the runtime anything, and says why it could not.
///
/// The runtime starts it in a session of its own, so the end of the application's group does not
/// reach it, and it lives on after the case with the case's runtime directory in its environment.
/// Its number is in the runtime directory, and it is ended only if its environment names that
/// directory. The process is taken by its start identity before its environment is read, and ended
/// by that identity, so a number that passes to another process between the steps is left alone.
///
/// # Errors
///
/// Returns why the process could not be identified, why the system would not end it, or that it
/// was still there [`PAUSE_PROCESS_ENDS_WITHIN`] after it was told to go.
fn end_the_container_runtimes_pause_process(runtime: &Path) -> Result<(), String> {
    end_the_pause_process_through(
        runtime,
        |identity| kr_ipc::identity::stop_process(identity, kr_ipc::identity::Stop::Kill),
        |number| std::fs::read(format!("/proc/{number}/environ")),
        PAUSE_PROCESS_ENDS_WITHIN,
    )
}

/// [`end_the_container_runtimes_pause_process`], ending the process by `stop`, reading the
/// environment of a process by `environment_of`, and waiting `ends_within` for it to be gone.
fn end_the_pause_process_through(
    runtime: &Path,
    stop: impl Fn(&ProcessStartIdentity) -> kr_ipc::identity::Stopped,
    environment_of: impl Fn(u32) -> std::io::Result<Vec<u8>>,
    ends_within: Duration,
) -> Result<(), String> {
    use kr_ipc::identity::Stopped;

    let Some(number) = std::fs::read_to_string(runtime.join("libpod/tmp/pause.pid"))
        .ok()
        .and_then(|text| text.trim().parse::<u32>().ok())
    else {
        return Ok(());
    };
    // A number the runtime left in its file for a process that has gone is the end the case wants;
    // a process that cannot be told from a stranger is not left to a guess.
    let identity = match kr_ipc::identity::query_process(number) {
        kr_ipc::identity::ProcessQuery::Present(identity) => identity,
        kr_ipc::identity::ProcessQuery::Gone => return Ok(()),
        kr_ipc::identity::ProcessQuery::CannotEstablish(error) => {
            return Err(format!(
                "the container runtime's pause process {number} could not be identified: {error}"
            ));
        }
    };
    let wanted = format!("XDG_RUNTIME_DIR={}", runtime.display());
    // A process whose environment cannot be read is not known to be another's: it is not left to a
    // guess, and not taken for one that is not the case's. One that has gone since is the end the
    // case wants.
    let started_here = match environment_of(number) {
        Ok(environment) => environment
            .split(|byte| *byte == 0)
            .any(|variable| variable == wanted.as_bytes()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(format!(
                "the environment of the container runtime's pause process {number} could not be \
                 read: {error}"
            ));
        }
    };
    if !started_here {
        return Ok(());
    }
    match stop(&identity) {
        Stopped::Signalled | Stopped::Gone => {}
        refused => {
            return Err(format!(
                "the container runtime's pause process {number} was not ended: {refused:?}"
            ));
        }
    }
    let begun = Instant::now();
    loop {
        match process_state(&identity) {
            ProcessState::Ended => return Ok(()),
            ProcessState::Running if begun.elapsed() < ends_within => {
                std::thread::sleep(Duration::from_millis(20));
            }
            state => {
                return Err(format!(
                    "the container runtime's pause process {number} was {state:?} {ends_within:?} \
                     after it was told to end"
                ));
            }
        }
    }
}

/// The environment of the process `number`, as the kernel keeps it.
#[cfg(target_os = "linux")]
fn the_environment_of_a_process(number: u32) -> std::io::Result<Vec<u8>> {
    std::fs::read(format!("/proc/{number}/environ"))
}

/// A child of this test that is ended when the guard is dropped, whatever the test does with it
/// and whatever it does before it hands the guard on: a child that nothing ends goes on for as long
/// as it was told to, holding the output of the whole run.
#[cfg(target_os = "linux")]
struct EndedWithTheCase(std::process::Child);

#[cfg(target_os = "linux")]
impl EndedWithTheCase {
    /// Ends the child now and collects it, for as long as a kill takes and no longer: true when it
    /// was collected. A child that does not go (one stuck in the kernel) is reported by the false
    /// and not waited for.
    fn end(&mut self) -> bool {
        let _ = self.0.kill();
        let gone = Instant::now() + Duration::from_secs(10);
        while matches!(self.0.try_wait(), Ok(None)) && Instant::now() < gone {
            std::thread::sleep(Duration::from_millis(5));
        }
        !matches!(self.0.try_wait(), Ok(None))
    }
}

#[cfg(target_os = "linux")]
impl std::ops::Deref for EndedWithTheCase {
    type Target = std::process::Child;

    fn deref(&self) -> &std::process::Child {
        &self.0
    }
}

#[cfg(target_os = "linux")]
impl std::ops::DerefMut for EndedWithTheCase {
    fn deref_mut(&mut self) -> &mut std::process::Child {
        &mut self.0
    }
}

#[cfg(target_os = "linux")]
impl Drop for EndedWithTheCase {
    fn drop(&mut self) {
        if !self.end() {
            eprintln!(
                "the child {} was still there 10 seconds after it was killed",
                self.0.id()
            );
        }
    }
}

/// A process that stands for the pause process of a runtime whose runtime directory is
/// `runtime`: it lives on, with the variable the runtime gives it, and its number is in the file
/// the runtime keeps it in. It is ended with the case that asks for it, from the moment it exists.
#[cfg(target_os = "linux")]
fn a_pause_process(runtime: &Path, environment: &Path) -> EndedWithTheCase {
    a_pause_process_through(
        runtime,
        environment,
        the_environment_of_a_process,
        Duration::from_secs(30),
    )
}

/// [`a_pause_process`], reading what the process shows of its environment by `environment_of`, and
/// failing the case when it has not shown the variable `shows_within` after it was started.
#[cfg(target_os = "linux")]
fn a_pause_process_through(
    runtime: &Path,
    environment: &Path,
    environment_of: impl Fn(u32) -> std::io::Result<Vec<u8>>,
    shows_within: Duration,
) -> EndedWithTheCase {
    let child = EndedWithTheCase(
        std::process::Command::new("sleep")
            .arg("300")
            .env("XDG_RUNTIME_DIR", environment)
            .stdin(std::process::Stdio::null())
            .spawn()
            .expect("starts a process"),
    );
    let number = child.id();
    // A process that has just started shows no environment for a moment, though its program is
    // running: the cases that read it wait until it shows the variable, and not for a time.
    let wanted = format!("XDG_RUNTIME_DIR={}", environment.display());
    let begun = Instant::now();
    while !environment_of(number).is_ok_and(|shown| {
        shown
            .split(|byte| *byte == 0)
            .any(|v| v == wanted.as_bytes())
    }) {
        assert!(
            begun.elapsed() < shows_within,
            "the stand-in process never showed the environment it was given"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    std::fs::create_dir_all(runtime.join("libpod/tmp")).expect("the runtime's directory");
    std::fs::write(runtime.join("libpod/tmp/pause.pid"), format!("{number}\n"))
        .expect("the file that names it");
    child
}

/// A child that its case fails before handing it on is ended all the same, and collected: the
/// guard that ends it is the case's, not the caller's. It is looked for by the identity it had
/// while it ran, so that a number another process took since is not taken for it.
#[cfg(target_os = "linux")]
#[test]
fn a_child_a_case_fails_before_handing_it_on_is_ended_with_the_case() {
    // Held from the moment it exists: a read of its identity that fails leaves nothing behind.
    let guard = EndedWithTheCase(
        std::process::Command::new("sleep")
            .arg("300")
            .stdin(std::process::Stdio::null())
            .spawn()
            .expect("starts a process"),
    );
    let identity = process_start_identity(guard.id()).expect("the child's identity");
    let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _guard = guard;
        panic!("the case fails before it hands the child on");
    }));
    assert!(failed.is_err());
    let gone = matches!(process_state(&identity), ProcessState::Ended);
    if !gone {
        let _ = kr_ipc::identity::stop_process(&identity, kr_ipc::identity::Stop::Kill);
    }
    assert!(
        gone,
        "the child was still there after the case that held it failed"
    );
}

/// A stand-in pause process whose environment is never shown fails its case, and is ended with it:
/// the process exists from the moment it is started, and the case fails inside the call that
/// started it, before anything was handed on.
#[cfg(target_os = "linux")]
#[test]
fn a_pause_process_that_never_shows_its_environment_is_ended_with_the_case() {
    let runtime = tempfile::tempdir().expect("a directory");
    let identity = std::cell::RefCell::new(None);
    let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        a_pause_process_through(
            runtime.path(),
            runtime.path(),
            |number| {
                identity
                    .borrow_mut()
                    .get_or_insert_with(|| process_start_identity(number).expect("an identity"));
                Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
            },
            Duration::from_millis(100),
        )
    }));
    assert!(
        failed.is_err(),
        "a process that shows nothing fails the case"
    );
    let identity = identity
        .into_inner()
        .expect("the process was looked at while it ran");
    let gone = matches!(process_state(&identity), ProcessState::Ended);
    if !gone {
        let _ = kr_ipc::identity::stop_process(&identity, kr_ipc::identity::Stop::Kill);
    }
    assert!(
        gone,
        "the stand-in process was left running by the case that failed"
    );
}

/// The pause process a case left, which names the case's runtime directory, is ended by the case's
/// teardown and is gone when that says so.
#[cfg(target_os = "linux")]
#[test]
fn the_pause_process_a_case_left_is_ended_and_seen_to_end() {
    let runtime = tempfile::tempdir().expect("a directory");
    let mut pause = a_pause_process(runtime.path(), runtime.path());
    end_the_container_runtimes_pause_process(runtime.path()).expect("the process is ended");
    // The process is this test's child, so its end is read from its status.
    assert!(
        pause.try_wait().expect("its state").is_some(),
        "the process was still running when the teardown said it had ended it"
    );
}

/// A process the file names that was not started in the case's runtime directory is not the case's
/// to end.
#[cfg(target_os = "linux")]
#[test]
fn a_process_that_does_not_name_the_runtime_directory_is_left_alone() {
    let runtime = tempfile::tempdir().expect("a directory");
    let elsewhere = tempfile::tempdir().expect("a directory");
    let mut other = a_pause_process(runtime.path(), elsewhere.path());
    end_the_container_runtimes_pause_process(runtime.path()).expect("nothing to end");
    let running = other.try_wait().expect("its state").is_none();
    assert!(running, "a process of another directory was ended");
}

/// A stop the system refuses leaves the process alive, and the teardown says so: a case that
/// ended with the process running does not pass.
#[cfg(target_os = "linux")]
#[test]
fn a_stop_that_is_refused_leaves_the_pause_process_and_is_reported() {
    let runtime = tempfile::tempdir().expect("a directory");
    let _pause = a_pause_process(runtime.path(), runtime.path());
    let result = end_the_pause_process_through(
        runtime.path(),
        |_| kr_ipc::identity::Stopped::Refused("not allowed".to_owned()),
        the_environment_of_a_process,
        Duration::from_secs(1),
    );
    let why = result.expect_err("a refusal is an error");
    assert!(why.contains("was not ended"), "{why}");
}

/// A live pause process whose environment cannot be read is not known to be another's, so the
/// case does not pass over it: the teardown says that it could not tell.
#[cfg(target_os = "linux")]
#[test]
fn a_live_pause_process_whose_environment_cannot_be_read_is_reported() {
    let runtime = tempfile::tempdir().expect("a directory");
    let _pause = a_pause_process(runtime.path(), runtime.path());
    let result = end_the_pause_process_through(
        runtime.path(),
        |_| panic!("a process that is not known to be the case's is not stopped"),
        |_| {
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "not allowed",
            ))
        },
        Duration::from_secs(1),
    );
    let why = result.expect_err("an environment that cannot be read is an error");
    assert!(why.contains("could not be read"), "{why}");
}

/// A live pause process whose environment is gone when it is read has gone since it was looked at,
/// which is the end the case wants: it is not reported, and nothing is stopped.
#[cfg(target_os = "linux")]
#[test]
fn a_pause_process_that_goes_between_the_looking_and_the_reading_is_the_end_wanted() {
    let runtime = tempfile::tempdir().expect("a directory");
    let _pause = a_pause_process(runtime.path(), runtime.path());
    end_the_pause_process_through(
        runtime.path(),
        |_| panic!("there is nothing to stop"),
        |_| Err(std::io::Error::from(std::io::ErrorKind::NotFound)),
        Duration::from_secs(1),
    )
    .expect("a process that has gone since is the end that was wanted");
}

/// A number the runtime left in its file for a process that has gone is the end the case wants: it
/// is not reported, and nothing is stopped.
#[cfg(target_os = "linux")]
#[test]
fn a_pause_process_that_has_already_gone_is_not_reported_and_nothing_is_stopped() {
    let runtime = tempfile::tempdir().expect("a directory");
    let mut pause = a_pause_process(runtime.path(), runtime.path());
    assert!(
        pause.end(),
        "the process was still there 10 s after it was killed"
    );
    end_the_pause_process_through(
        runtime.path(),
        |_| panic!("there is nothing to stop"),
        the_environment_of_a_process,
        Duration::from_secs(1),
    )
    .expect("a process that has gone is the end that was wanted");
}

/// A stop that was delivered and did not end the process within the time given is reported too.
#[cfg(target_os = "linux")]
#[test]
fn a_pause_process_that_is_still_there_after_the_stop_is_reported() {
    let runtime = tempfile::tempdir().expect("a directory");
    let _pause = a_pause_process(runtime.path(), runtime.path());
    let result = end_the_pause_process_through(
        runtime.path(),
        |_| kr_ipc::identity::Stopped::Signalled,
        the_environment_of_a_process,
        Duration::from_millis(300),
    );
    let why = result.expect_err("a process that stays is an error");
    assert!(why.contains("after it was told to end"), "{why}");
}

/// Whether the teardown of an emulator left nothing: no mount under its tree, and the container
/// runtime's pause process ended or not there. A mount that is gone with a pause process that is
/// not leaves the case with a process running on the machine.
fn nothing_is_left(mounts_left: &[PathBuf], pause: &Result<(), String>) -> bool {
    mounts_left.is_empty() && pause.is_ok()
}

#[cfg(target_os = "linux")]
#[test]
fn a_teardown_that_left_a_mount_or_the_pause_process_has_not_left_nothing() {
    let mount = PathBuf::from("/a/mount");
    assert!(nothing_is_left(&[], &Ok(())));
    assert!(!nothing_is_left(&[mount], &Ok(())));
    assert!(!nothing_is_left(
        &[],
        &Err("the pause process was not ended".to_owned())
    ));
}

impl HeadlessEmulator {
    /// Runs `script` under `xvfb-run` and `dbus-run-session`, as the person `host` describes, with
    /// the variables the windows the application opens will run `kr` with: set before the bus
    /// starts, because a service the bus starts has the bus's own environment.
    fn start(host: &Host, script: &str) -> Self {
        use std::os::unix::process::CommandExt as _;

        let data = host.home.join(".local/share");
        let config = host.home.join(".config");
        let runtime = host.root().join("xdg-runtime");
        std::fs::create_dir_all(&runtime).expect("a directory");
        std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700))
            .expect("a private directory");
        let log = host.root().join("emulator.log");
        let printed = || std::fs::File::create(&log).expect("a log file");
        let mut command = std::process::Command::new("xvfb-run");
        command
            .args([
                "-a",
                "-s",
                "-screen 0 1024x768x24",
                "dbus-run-session",
                "--",
            ])
            .args(["sh", "-c", script])
            .env_clear()
            .envs(host.variables())
            .env("XDG_DATA_HOME", &data)
            .env("XDG_CONFIG_HOME", &config)
            .env("XDG_RUNTIME_DIR", &runtime)
            // GNOME Terminal's server refuses to start in a locale that is not UTF-8.
            .env("LANG", "C.UTF-8")
            .env("QT_QPA_PLATFORM", "offscreen")
            .env("GSK_RENDERER", "cairo")
            .env("LIBGL_ALWAYS_SOFTWARE", "1")
            .current_dir(host.root())
            .stdin(std::process::Stdio::null())
            .stdout(printed())
            .stderr(printed())
            // The application, its bus and its display are one group, which is ended as one.
            .process_group(0);
        let child = command.spawn().expect("starts the emulator");
        Self {
            child: std::cell::RefCell::new(child),
            log,
            root: host.root().to_path_buf(),
            ended: std::cell::Cell::new(false),
        }
    }

    /// Ends the application's group and the container runtime's pause process, takes down what the
    /// application's session mounted under the case's tree, and says what is still mounted there,
    /// or what could not be ended, and why, if anything is.
    ///
    /// # Errors
    ///
    /// Returns the mounts that stay, each with why it could not be taken down, and the pause
    /// process if it was not seen to end.
    fn end(&self) -> Result<(), String> {
        if !self.ended.replace(true) {
            // The group is the child's own, named by the child's identifier.
            let mut child = self.child.borrow_mut();
            if let Some(group) = i32::try_from(child.id())
                .ok()
                .and_then(rustix::process::Pid::from_raw)
            {
                let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
            }
            let _ = child.wait();
        }
        let pause = end_the_container_runtimes_pause_process(&self.root.join("xdg-runtime"));
        let table =
            |error: std::io::Error| format!("the table of mounts could not be read: {error}");
        let mut refused = Vec::new();
        if let Err(why) = &pause {
            refused.push(why.clone());
        }
        for mount in mounts_under(&self.root).map_err(table)? {
            if let Err(why) = unmount(&mount) {
                refused.push(format!("{}: {why}", mount.display()));
            }
        }
        // What the table shows afterwards decides, not what the program said.
        let left = mounts_under(&self.root).map_err(table)?;
        if nothing_is_left(&left, &pause) {
            Ok(())
        } else {
            Err(format!(
                "still mounted: {left:?}\nnot taken down: {}",
                refused.join("; ")
            ))
        }
    }

    /// Fails the case, with what was printed, if the script ended with a failure.
    fn assert_running_or_ended_cleanly(&self) {
        if let Some(status) = self
            .child
            .borrow_mut()
            .try_wait()
            .expect("the script's state")
        {
            assert!(
                status.success(),
                "the script that runs the emulator ended with {status}:\n{}",
                std::fs::read_to_string(&self.log).unwrap_or_default()
            );
        }
    }

    /// Fails the case, with what was printed, if the script ended: it waits at its gates until the
    /// case lets it go, so an end before then means the profile or a window did not come up.
    fn assert_running(&self) {
        if let Some(status) = self
            .child
            .borrow_mut()
            .try_wait()
            .expect("the script's state")
        {
            panic!(
                "the script that runs the emulator ended with {status} before the case let it go:\n{}",
                std::fs::read_to_string(&self.log).unwrap_or_default()
            );
        }
    }
}

impl Drop for HeadlessEmulator {
    fn drop(&mut self) {
        // A case that failed part way ends here, with nothing mounted left under its tree either.
        let _ = self.end();
    }
}

/// Lets the script that waits on a FIFO go on, once it is waiting on it: a FIFO opened for writing
/// with nothing reading it is refused, which is the condition waited for.
fn release(gate: &Path) {
    until("the script waits at its gate", || {
        std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(gate)
            .ok()
            .map(|mut open| {
                let _ = open.write_all(b"go");
            })
    });
}

/// KR-REQ-01.21, KR-REQ-07.42: a real terminal application opens a window through the KalaReach
/// profile, headless, and a session is created and attached for it, each time. The profile is
/// written by the real `kr host terminal-profile install` in the same session bus the application
/// reads its settings from, the application runs on a virtual display, and the decision is the
/// session list: a new live session with one attachment for each window the profile opened. The
/// host is set up as in the case above this one.
///
/// `used` is shell that runs before the install, for an application that is refused until the
/// person has used it once (Ptyxis writes its first profile when it first starts).
///
/// `$profile` in the two commands that open a window is the identifier of the profile `kr` wrote,
/// for an application that is opened by it. `without_a_scope_manager` puts a stand-in for
/// `systemd-run` first on the application's search path, for one that starts a command inside a
/// systemd user scope: the session bus here is private and has no systemd behind it, so the real
/// program refuses, and the stand-in runs the command it is given and nothing more.
fn windows_through_the_profile_create_a_session_each(
    programs: &[&str],
    terminal: &str,
    used: &str,
    without_a_scope_manager: bool,
    open_first: &str,
    open_second: &str,
) {
    if !emulator_programs_are_here(programs) {
        return;
    }
    let host = Host::start();
    host.kr_json(&["host", "shell-mode", "--set", "native_compat"]);
    {
        let environment = host.environment();
        let writers =
            kr_cli::barrier::hold_for_configuration(&environment).expect("the writers' lock");
        let permit = kr_cli::barrier::permit(&writers, &kr_cli::doctor::configuration::WRITTEN)
            .expect("a permit");
        kr_cli::doctor::configuration::apply(
            &environment,
            &kr_protocol::hostinfo::configuration::Change::WorkerProfile(
                kr_protocol::identity::WorkerProfile::HeadlessUser,
            ),
            &permit,
        )
        .expect("this host creates headless sessions");
    }
    let program_directory = host.root().join("kr dir");
    std::fs::create_dir(&program_directory).expect("a directory");
    for name in ["kr", "kr-attach-guard"] {
        kr_ipc::testing::place_program(
            &support::command_binaries().join(name),
            &program_directory.join(name),
        );
    }
    let (first, second) = (host.work.join("go-on"), host.work.join("finish"));
    let removal = host.work.join("removal.json");
    let kr = quoted(&program_directory.join("kr"));
    let stand_in = host.root().join("scope-stand-in");
    let search_path = if without_a_scope_manager {
        std::fs::create_dir(&stand_in).expect("a directory");
        let program = stand_in.join("systemd-run");
        kr_ipc::testing::place_script(
            &program,
            "#!/bin/sh\n\
             [ \"$1\" = --version ] && exec /usr/bin/systemd-run --version\n\
             while [ $# -gt 0 ]; do case \"$1\" in --*) shift ;; *) break ;; esac; done\n\
             exec \"$@\"\n",
        );
        format!("PATH={}:\"$PATH\"\n", quoted(&stand_in))
    } else {
        String::new()
    };
    let script = format!(
        "{used}\n\
         {kr} host terminal-profile install {terminal} || exit 1\n\
         {search_path}\
         profile=$({kr} host terminal-profile status --json | \
           grep -o '/org/gnome/Ptyxis/Profiles/[^/\"]*' | head -1 | sed 's|.*/||')\n\
         {open_first}\n\
         cat {first} >/dev/null\n\
         {open_second}\n\
         cat {second} >/dev/null\n\
         {kr} host terminal-profile remove --json >{removal}\n",
        first = quoted(&first),
        second = quoted(&second),
        removal = quoted(&removal),
    );
    let emulator = HeadlessEmulator::start(&host, &script);
    let live = |wanted: usize| -> Vec<Value> {
        let started = Instant::now();
        loop {
            emulator.assert_running();
            let listed = host.kr_json(&["list"]);
            let sessions = listed["sessions"]
                .as_array()
                .expect("a list of sessions")
                .clone();
            if sessions.len() == wanted
                && sessions
                    .iter()
                    .all(|session| session["state"] == "live" && session["attachments"] == 1)
            {
                return sessions;
            }
            assert!(
                started.elapsed() < WINDOW_DEADLINE,
                "waited {:?} for {wanted} live sessions of the windows the application opened; \
                 the list is {listed}; the script printed:\n{}",
                started.elapsed(),
                std::fs::read_to_string(&emulator.log).unwrap_or_default()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    let one = live(1);
    release(&first);
    let two = live(2);
    assert_ne!(
        two[0]["session_id"], two[1]["session_id"],
        "each window has a session of its own"
    );
    assert!(
        two.iter()
            .any(|session| session["session_id"] == one[0]["session_id"]),
        "the first window's session is still there"
    );

    let workers: Vec<_> = two
        .iter()
        .map(|session| {
            let id: SessionId = session["session_id"]
                .as_str()
                .expect("an identifier")
                .parse()
                .expect("a session identifier");
            (id, host.worker_of(id))
        })
        .collect();
    for (id, _) in &workers {
        let closed = host.kr(&["close", &id.to_string()]);
        assert!(
            closed.status.success(),
            "kr close: {}",
            String::from_utf8_lossy(&closed.stderr)
        );
        host.wait_until_closed(&id.to_string());
    }
    for (_, worker) in &workers {
        assert_eq!(worker_exit_status(worker), 0);
    }
    release(&second);
    // The profile the application has opened windows through is still the one kr wrote: a removal,
    // run in the application's own session, takes it out.
    let removed: Value = until("the removal the script runs", || {
        emulator.assert_running_or_ended_cleanly();
        std::fs::read_to_string(&removal)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
    });
    assert_eq!(removed["ok"], true, "{removed}");
    assert_eq!(removed["profiles"][0]["result"], "removed", "{removed}");
    // The application and its bus are over, and the document portal their session started has left
    // no mount under this case's tree: a mount there would stop the tree being removed.
    if let Err(left) = emulator.end() {
        panic!("the application did not leave the case's tree clean when it ended:\n{left}");
    }
}

/// KR-REQ-01.21, KR-REQ-07.42: a real GNOME Terminal opens a window and then a tab through the
/// profile, and each has a session.
#[test]
fn a_real_gnome_terminal_opens_a_window_and_a_tab_through_the_profile_and_each_has_a_session() {
    windows_through_the_profile_create_a_session_each(
        &[
            "xvfb-run",
            "dbus-run-session",
            "gnome-terminal",
            "gsettings",
        ],
        "gnome-terminal",
        "",
        false,
        "gnome-terminal --window --profile=KalaReach",
        "gnome-terminal --tab --profile=KalaReach",
    );
}

/// KR-REQ-01.21, KR-REQ-07.42: a real Konsole opens two windows through the profile, and each has a
/// session.
#[test]
fn a_real_konsole_opens_two_windows_through_the_profile_and_each_has_a_session() {
    windows_through_the_profile_create_a_session_each(
        &["xvfb-run", "dbus-run-session", "konsole"],
        "konsole",
        "",
        false,
        "konsole --separate --profile KalaReach &",
        "konsole --separate --profile KalaReach &",
    );
}

/// KR-REQ-01.21, KR-REQ-07.42: a real Ptyxis opens a tab, and then a second one in the same
/// application, through the profile, and each has a session. Ptyxis reads the profile `kr` wrote
/// from the settings database and starts its command through its own agent; only the scope that
/// agent asks systemd for is a stand-in.
#[test]
fn a_real_ptyxis_opens_two_tabs_through_the_profile_and_each_has_a_session() {
    windows_through_the_profile_create_a_session_each(
        &["xvfb-run", "dbus-run-session", "ptyxis", "gsettings"],
        "ptyxis",
        "mine=0123456789abcdef0123456789abcdef\n\
         gsettings set org.gnome.Ptyxis profile-uuids \"['$mine']\"\n\
         gsettings set org.gnome.Ptyxis default-profile-uuid \"'$mine'\"\n\
         gsettings set org.gnome.Ptyxis.Profile:/org/gnome/Ptyxis/Profiles/$mine/ label \"'Mine'\"",
        true,
        "ptyxis --tab-with-profile=$profile &",
        "ptyxis --tab-with-profile=$profile &",
    );
}
