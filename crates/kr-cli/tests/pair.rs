//! `kr pair` against a real control daemon on the network, and a host's first owner confirmed at a
//! real terminal.
//!
//! The daemon is the `kr-controller` executable the workspace builds beside this test, copied to the
//! internal disk and put on the network on loopback alone, with no relay and no discovery; it keeps
//! its keys in its own temporary host and has no owner when it starts. `kr` runs on a real
//! pseudo-terminal where the first owner's confirmation needs one, and on plain pipes where what is
//! tested is that it refuses. A build of this crate alone that has not built the daemon yet fails
//! and says why, rather than counting a check it did not run as one that passed.
//!
//! Where a test needs a live session, this test hosts one itself, in the daemon's environment: a
//! real session whose real worker answers whether a process is one of its own, published where
//! `kr` finds every session. The daemon did not start it and leaves it alone.

#![cfg(unix)]

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kr_cli::setup::{OPENING_PROMPT, OPENING_STOPPED};
use kr_ipc::client::LocalClient;
use kr_ipc::endpoint::Listener;
use kr_ipc::testing::started_environment::{StartedEnvironment, USER_MANAGER_VARIABLES};
use kr_ipc::verify::WorkerIdentity;
use kr_protocol::confirmation::{OwnerConfirmationPendingParams, OwnerConfirmationPendingResult};
use kr_protocol::hello::PROTOCOL_VERSION;
use kr_protocol::hostinfo::configuration::ConfigurationDocument;
use kr_protocol::identity::{DesktopBinding, WorkerProfile};
use kr_protocol::ids::{BuildId, ControllerGeneration, SessionEpoch, SessionId};
use kr_protocol::local::LocalClientKind;
use kr_protocol::method::Method;
use kr_protocol::scalars::{Nullable, TimestampMs};
use kr_protocol::session::{Dimensions, DisplayNumber, LaunchProfile, ShellMode};
use kr_protocol::worker::WorkerDescriptor;
use kr_worker::pty::ShellCommand;
use kr_worker::runtime::SessionRuntime;
use kr_worker::service::{ServiceBinding, WorkerService};
use kr_worker::session::{Session, SessionConfig};
use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use serde_json::Value;

mod support;

use support::kr;

/// How long a wait for something to happen is given. It fails when the thing never happens.
const LIVENESS_DEADLINE: Duration = Duration::from_secs(120);

/// The steps of `kr setup` that a case skips to leave the pairing alone: the run's one prompt is
/// then the opening's, and no other step reads or changes anything of the machine.
const SETUP_STEPS_BUT_THE_PAIRING: [&str; 12] = [
    "check", "path", "shell", "startup", "network", "start", "login", "boot", "linger", "power",
    "agents", "account",
];

/// Returns an executable the workspace builds beside this test, when it has been built.
fn beside_this_test(name: &str) -> Option<PathBuf> {
    let executable = std::env::current_exe().ok()?;
    let profile = executable.parent()?.parent()?;
    let candidate = profile.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    candidate.is_file().then_some(candidate)
}

/// A host tree with a running daemon on the network, and the `kr` that talks to it.
struct Host {
    daemon: Option<std::process::Child>,
    temp: kr_ipc::testing::TempHost,
}

impl Drop for Host {
    fn drop(&mut self) {
        if let Some(mut daemon) = self.daemon.take() {
            let _ = daemon.kill();
            let _ = daemon.wait();
        }
    }
}

impl Host {
    async fn start() -> Self {
        let controller = beside_this_test("kr-controller-held").unwrap_or_else(|| {
            panic!(
                "the kr-controller-held executable is not built beside this test, so this check \
                 cannot run; a workspace test run builds it, and so does `cargo build -p \
                 kr-controller --features testing --bin kr-controller-held`"
            )
        });
        let temp = kr_ipc::testing::TempHost::create();
        // The configuration document is what puts a host on the network: this one joins on
        // loopback alone, and selects no relay and no discovery.
        let mut document = ConfigurationDocument::empty();
        document.revision = 1;
        document.network.enabled = Nullable::some(true);
        document.network.bind_address = Nullable::some("127.0.0.1:0".to_owned());
        let path = kr_worker::config::document_path(&temp.environment());
        std::fs::create_dir_all(path.parent().expect("the document has a directory"))
            .expect("the state directory");
        kr_ipc::paths::write_owner_only_file(
            &path,
            kr_protocol::hostinfo::configuration::contents(&document).as_bytes(),
        )
        .expect("the configuration document");
        let bin = temp.root().join("bin");
        std::fs::create_dir_all(&bin).expect("a directory for the executable");
        let controller = copy_into(&controller, &bin, "kr-controller");
        let log = std::fs::File::create(temp.root().join("daemon.log")).expect("the daemon's log");
        let mut command = std::process::Command::new(&controller);
        // The daemon is given a home and a search path inside the tree, not the person's. It keeps
        // the variables of the user's service manager, which it chooses its supervisor by.
        StartedEnvironment::within(temp.root())
            .apply_keeping(&mut command, &USER_MANAGER_VARIABLES);
        let child = command
            .current_dir(temp.root())
            .arg("--runtime-dir")
            .arg(temp.root().join("r"))
            .arg("--state-dir")
            .arg(temp.root().join("s"))
            .arg("--secret-store")
            .arg("file")
            .stdin(std::process::Stdio::null())
            .stdout(log.try_clone().expect("duplicates the log"))
            .stderr(log)
            .spawn()
            .expect("the daemon starts");
        let host = Self {
            daemon: Some(child),
            temp,
        };
        let endpoint = host
            .temp
            .environment()
            .controller_endpoint()
            .expect("an endpoint");
        let started = Instant::now();
        while LocalClient::connect(&endpoint, LocalClientKind::Cli, build())
            .await
            .is_err()
        {
            assert!(
                started.elapsed() < LIVENESS_DEADLINE,
                "the daemon did not answer; its log says: {}",
                host.log()
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        host
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.temp.root().join("daemon.log")).unwrap_or_default()
    }

    /// How many owner confirmations this host holds that nobody has answered: what a command
    /// asked of the host and left waiting.
    async fn pending_confirmations(&self) -> usize {
        let endpoint = self
            .temp
            .environment()
            .controller_endpoint()
            .expect("an endpoint");
        let mut client = LocalClient::connect(&endpoint, LocalClientKind::Cli, build())
            .await
            .expect("connects to the daemon");
        let pending: OwnerConfirmationPendingResult = kr_cli::bind::read(
            &mut client,
            Method::OwnerConfirmationPending,
            &OwnerConfirmationPendingParams::default(),
        )
        .await
        .expect("the host lists what is pending");
        pending.pending.len()
    }

    /// The environment `kr` runs with: this host's directories, and nothing of this test's own.
    fn environment(&self) -> Vec<(String, String)> {
        vec![
            ("PATH".to_owned(), "/usr/bin:/bin".to_owned()),
            (
                "KR_RUNTIME_DIR".to_owned(),
                self.temp.paths().runtime_root().display().to_string(),
            ),
            (
                "KR_STATE_DIR".to_owned(),
                self.temp.paths().state_root().display().to_string(),
            ),
        ]
    }

    /// Runs `kr` on plain pipes.
    fn kr(&self, arguments: &[&str]) -> std::process::Output {
        std::process::Command::new(kr())
            .args(arguments)
            .env_clear()
            .envs(self.environment())
            .current_dir("/")
            .stdin(std::process::Stdio::null())
            .output()
            .expect("runs kr")
    }

    /// Proves on the host that no invitation is open. The host offers one invitation at a time and
    /// refuses a second as already on offer, so a first-owner invitation that it issues now shows
    /// that nothing was open before; the invitation is withdrawn again.
    fn no_invitation_is_open(&self, because: &str) {
        let terminal = self.on_terminal(&["pair", "invite", "--owner", "--direct"], &[]);
        let (succeeded, printed) = terminal.finish();
        assert!(
            succeeded && !printed.contains("already offering"),
            "an invitation was open on the host ({because}): {printed}"
        );
        let cancelled = self.kr_json(&["pair", "cancel", &invitation_in(&printed), "--json"]);
        assert_eq!(
            cancelled["status"]["consumed"]["reason"], "cancelled",
            "{cancelled}"
        );
    }

    /// Runs `kr` on plain pipes and reads what it printed as JSON.
    fn kr_json(&self, arguments: &[&str]) -> Value {
        let output = self.kr(arguments);
        assert!(
            output.status.success(),
            "kr {}: {}",
            arguments.join(" "),
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).expect("kr printed JSON")
    }

    /// Runs `kr` on a pseudo-terminal of its own, which is its controlling terminal.
    fn on_terminal(&self, arguments: &[&str], extra: &[(&str, &str)]) -> OnTerminal {
        self.program_on_terminal(&kr(), arguments, extra, &[])
    }

    /// Runs the `kr setup` of a copy of this host's `kr` on a pseudo-terminal of its own, with every
    /// step skipped but the pairing, so that the run's one prompt is the opening's. `queued` is
    /// written to the terminal before the program starts, as keys that were pressed before it ran.
    /// `input_from` is the slave of another terminal that the program gets as its standard input.
    ///
    /// The copy stands in a folder of its own with the two programs a host needs beside it, so that
    /// it runs as the `kr` of an installation, and its home is a folder of this host's.
    fn setup_on_terminal(&self, queued: &[u8], input_from: Option<&Path>) -> OnTerminal {
        let (installed, home, arguments) = self.setup_copy();
        match input_from {
            None => {
                self.program_on_terminal(&installed, &arguments, &[("HOME", home.as_str())], queued)
            }
            Some(other) => {
                // The shell opens the other terminal as standard input and runs `kr` in its place:
                // the first terminal stays the controlling terminal and the program's output.
                let mut run = vec![
                    "-c",
                    "tty=$1; shift; exec \"$@\" < \"$tty\"",
                    "sh",
                    other.to_str().expect("a path"),
                    installed.to_str().expect("a path"),
                ];
                run.extend_from_slice(&arguments);
                self.program_on_terminal(
                    Path::new("/bin/sh"),
                    &run,
                    &[("HOME", home.as_str())],
                    queued,
                )
            }
        }
    }

    /// Runs the `kr setup` of a copy of this host's `kr`, as [`Self::setup_on_terminal`] does, with a
    /// pipe as its standard input: the pseudo-terminal stays its controlling terminal and its output.
    fn setup_on_terminal_with_piped_input(&self) -> OnTerminal {
        let (installed, home, arguments) = self.setup_copy();
        // The shell runs `kr` as the end of a pipeline, so that its standard input is the pipe that
        // the first command of the pipeline writes to, and not a terminal.
        let mut run = vec![
            "-c",
            "true | \"$@\"",
            "sh",
            installed.to_str().expect("a path"),
        ];
        run.extend_from_slice(&arguments);
        self.program_on_terminal(Path::new("/bin/sh"), &run, &[("HOME", home.as_str())], &[])
    }

    /// The copy of this host's `kr` that a setup run starts, the home folder that it uses, and the
    /// arguments of a run that skips every step but the pairing.
    fn setup_copy(&self) -> (PathBuf, String, Vec<&'static str>) {
        let bin = self.temp.root().join("setup-bin");
        std::fs::create_dir_all(&bin).expect("a folder for the copy");
        let installed = copy_into(&kr(), &bin, "kr");
        for beside in ["kr-controller", "kr-worker"] {
            std::fs::write(bin.join(beside), b"").expect("a program that stands beside kr");
        }
        let home = self.temp.root().join("home");
        std::fs::create_dir_all(&home).expect("a home folder");
        let mut arguments = vec!["setup"];
        for step in SETUP_STEPS_BUT_THE_PAIRING {
            arguments.extend(["--skip", step]);
        }
        let home = home.to_str().expect("a path").to_owned();
        (installed, home, arguments)
    }

    /// Runs `kr` on a pseudo-terminal of its own, below `depth` shells that each wait for the one
    /// below them rather than replacing themselves with it.
    fn nested_on_terminal(&self, depth: usize, arguments: &[&str]) -> OnTerminal {
        let script = self.temp.root().join("nest.sh");
        std::fs::write(
            &script,
            "n=$1\nshift\nif [ \"$n\" -gt 0 ]; then\n  /bin/sh \"$0\" \"$((n - 1))\" \"$@\"\n  \
             status=$?\n  exit \"$status\"\nfi\nexec \"$@\"\n",
        )
        .expect("the nesting script");
        let depth = depth.to_string();
        let kr = kr();
        let mut nested = vec![
            script.to_str().expect("a path"),
            depth.as_str(),
            kr.to_str().expect("a path"),
        ];
        nested.extend_from_slice(arguments);
        self.program_on_terminal(Path::new("/bin/sh"), &nested, &[], &[])
    }

    /// Runs `program` on a pseudo-terminal of its own. `queued` is typed on the terminal before the
    /// program starts: it stands in the terminal's input queue until something reads or discards it.
    fn program_on_terminal(
        &self,
        program: &Path,
        arguments: &[&str],
        extra: &[(&str, &str)],
        queued: &[u8],
    ) -> OnTerminal {
        let pty = native_pty_system()
            .openpty(PtySize {
                rows: 80,
                cols: 240,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("opens a terminal");
        let mut writer = pty.master.take_writer().expect("a writer");
        if !queued.is_empty() {
            writer.write_all(queued).expect("queues the keys");
            writer.flush().expect("flushes the keys");
        }
        let mut command = CommandBuilder::new(program);
        command.args(arguments);
        command.env_clear();
        for (name, value) in self.environment() {
            command.env(name, value);
        }
        command.env("TERM", "xterm-256color");
        for (name, value) in extra {
            command.env(name, value);
        }
        command.cwd("/");
        let child = pty.slave.spawn_command(command).expect("starts kr");
        drop(pty.slave);
        let output = TerminalOutput::collect(pty.master.try_clone_reader().expect("a reader"));
        OnTerminal {
            child,
            output,
            writer,
            _master: pty.master,
        }
    }

    /// Starts a live session in this host's environment, whose root shell runs `script`, and
    /// publishes it where `kr` finds sessions.
    ///
    /// The session's worker holds a controller key of its own: the daemon's identity is in the
    /// daemon's store, and no controller ever connects to this session anyway.
    fn session(&self, script: &str) -> Hosted {
        let environment = self.temp.environment();
        let environment_id = self.temp.environment_id();
        let session_id = SessionId::new(kr_ipc::new_uuid());
        let display = DisplayNumber::new(1);
        let boot = kr_ipc::identity::boot_identity().expect("a boot identity");
        let process =
            kr_ipc::identity::current_process_start_identity().expect("a process identity");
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
        let store = kr_crypto::store::MemoryStore::new();
        let controller = kr_ipc::verify::ControllerIdentity::initialise(&store, environment_id)
            .expect("a controller identity");
        let mut variables = self.environment();
        variables.push(("TERM".to_owned(), "xterm-256color".to_owned()));
        let config = SessionConfig {
            session_id,
            session_epoch: SessionEpoch::V1,
            environment_id,
            display_number: display,
            shell: ShellCommand {
                program: "/bin/sh".to_owned(),
                arguments: vec!["-c".to_owned(), script.to_owned()],
                cwd: "/".to_owned(),
                environment: variables,
            },
            shell_mode: ShellMode::NativeCompat,
            worker_profile: WorkerProfile::HeadlessUser,
            desktop: DesktopBinding::none(),
            dimensions: Dimensions::new(240, 40),
            journal_path: Some(environment.journal_database(session_id)),
            spool_directory: Some(environment.session_spool(session_id)),
            worker_endpoint: None,
            send_queue_bytes: 1024 * 1024,
            resident_bytes: 256 * 1024,
            time: kr_worker::action::time::TimeSources::system(),
            launch_profile: LaunchProfile::default(),
        };
        let mut session = Session::open(config).expect("opens the session");
        session.launch().expect("launches the shell");
        let runtime = Arc::new(
            SessionRuntime::start(session, Arc::new(kr_ipc::clock::SystemSharedClock))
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
                    build_id: build(),
                    journal_path: None,
                },
            )
            .expect("a worker service"),
        );
        let serving = kr_ipc::testing::Serving::spawn(Arc::clone(&service).serve(listener));
        kr_ipc::descriptor::publish(
            &environment,
            &WorkerDescriptor {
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
            },
        )
        .expect("publishes the descriptor");
        Hosted {
            session_id,
            runtime,
            _service: service,
            _serving: serving,
        }
    }

    /// Puts a session descriptor nobody can read among the environment's descriptors.
    fn unreadable_descriptor(&self) {
        use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
        let directory = self.temp.environment().descriptors_dir();
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&directory)
            .expect("the descriptors directory");
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(directory.join("00000000-0000-4000-8000-000000000002.kr"))
            .and_then(|mut file| file.write_all(b"not a descriptor"))
            .expect("an unreadable descriptor");
    }
}

/// A live session this test hosts, and its worker.
struct Hosted {
    session_id: SessionId,
    runtime: Arc<SessionRuntime>,
    _service: Arc<WorkerService>,
    _serving: kr_ipc::testing::Serving,
}

impl Hosted {
    /// Waits for the session's own terminal to have shown `marker`, and returns what it showed.
    async fn shown(&self, marker: &str) -> String {
        let started = Instant::now();
        loop {
            let mut seen = Vec::new();
            let mut cursor = 0_u64;
            loop {
                let page = self
                    .runtime
                    .session()
                    .history_page(cursor, 1024 * 1024)
                    .expect("reads what the session retained");
                if page.bytes.as_slice().is_empty() {
                    break;
                }
                seen.extend_from_slice(page.bytes.as_slice());
                cursor = page.next_cursor.get();
            }
            let seen = String::from_utf8_lossy(&seen).into_owned();
            if seen.contains(marker) {
                return seen;
            }
            assert!(
                started.elapsed() < LIVENESS_DEADLINE,
                "waited {:?} for {marker:?} in the session; it shows: {seen}",
                started.elapsed()
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

/// `kr` running on a pseudo-terminal.
struct OnTerminal {
    child: Box<dyn portable_pty::Child + Send + Sync>,
    output: TerminalOutput,
    writer: Box<dyn Write + Send>,
    _master: Box<dyn portable_pty::MasterPty + Send>,
}

/// The command this case started is ended with the case, whatever the case's outcome: it is the
/// case's own child, and nothing else is signalled. The child is signalled only while it still
/// lives: once it was reaped its process number can belong to another process, and the pty library
/// signals the number it stored. A read of its state that fails signals nothing.
impl Drop for OnTerminal {
    fn drop(&mut self) {
        self.output.stop();
        if !matches!(self.child.try_wait(), Ok(None)) {
            return;
        }
        let _ = self.child.kill();
        let started = Instant::now();
        while matches!(self.child.try_wait(), Ok(None)) && started.elapsed() < REAP_WITHIN {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// How long the end of a case waits for the child it signalled to be gone.
const REAP_WITHIN: Duration = Duration::from_secs(5);

impl OnTerminal {
    /// Types `keys` on the terminal.
    fn type_keys(&mut self, keys: &[u8]) {
        self.writer.write_all(keys).expect("types on the terminal");
        self.writer.flush().expect("flushes the keys");
    }

    /// Waits for the command to end for at most `bound`, and returns its exit code and what it
    /// printed, or nothing where it still runs: a case that expects the end says so in its own
    /// words.
    fn ends_within(&mut self, bound: Duration) -> Option<(u32, String)> {
        let started = Instant::now();
        loop {
            if let Some(status) = self.child.try_wait().expect("the command's state") {
                // Whatever the command wrote before it ended is read before the reader is judged.
                std::thread::sleep(Duration::from_millis(200));
                return Some((status.exit_code(), self.output.text()));
            }
            if started.elapsed() >= bound {
                return None;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Waits for the command to end, and returns whether it succeeded and what it printed.
    fn finish(self) -> (bool, String) {
        let (code, printed) = self.finish_with_code();
        (code == 0, printed)
    }

    /// Waits for the command to end, and returns its exit code and what it printed.
    fn finish_with_code(mut self) -> (u32, String) {
        let started = Instant::now();
        let status = loop {
            if let Some(status) = self.child.try_wait().expect("the command's state") {
                break status;
            }
            assert!(
                started.elapsed() < LIVENESS_DEADLINE,
                "kr did not finish; it printed: {}",
                self.output.text()
            );
            std::thread::sleep(Duration::from_millis(20));
        };
        // Whatever the command wrote before it ended is read before the reader is judged.
        std::thread::sleep(Duration::from_millis(200));
        (status.exit_code(), self.output.text())
    }
}

/// Everything a pseudo-terminal's command has written, collected as it arrives.
///
/// It keeps at most [`KEPT_OUTPUT`] bytes, the first ones, and reads on without keeping more so that
/// the command is never held by a full terminal. The reader stops when the terminal closes, or at
/// its next read after the case ends the command ([`Self::stop`]). Its read blocks until a byte
/// arrives or the terminal closes, and the thread is not joined: it stops with the terminal's end,
/// not at once.
#[derive(Clone)]
struct TerminalOutput {
    seen: Arc<Mutex<Vec<u8>>>,
    stopped: Arc<std::sync::atomic::AtomicBool>,
}

/// The most that a case keeps of what its command wrote.
const KEPT_OUTPUT: usize = 1 << 20;

impl TerminalOutput {
    fn collect(mut reader: Box<dyn Read + Send>) -> Self {
        use std::sync::atomic::Ordering;

        let seen = Arc::new(Mutex::new(Vec::new()));
        let stopped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let collected = Arc::clone(&seen);
        let stop = Arc::clone(&stopped);
        std::thread::spawn(move || {
            let mut buffer = [0_u8; 4096];
            while !stop.load(Ordering::SeqCst) {
                let Ok(read) = reader.read(&mut buffer) else {
                    break;
                };
                if read == 0 {
                    break;
                }
                if let Ok(mut seen) = collected.lock() {
                    let room = KEPT_OUTPUT.saturating_sub(seen.len());
                    seen.extend_from_slice(&buffer[..read.min(room)]);
                }
            }
        });
        Self { seen, stopped }
    }

    /// Ends the reader at its next read: the case no longer looks at what the command writes.
    fn stop(&self) {
        self.stopped
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.seen.lock().expect("the output")).into_owned()
    }

    fn expect(&self, marker: &str, what: &str) {
        let started = Instant::now();
        while !self.text().contains(marker) {
            assert!(
                started.elapsed() < LIVENESS_DEADLINE,
                "{what}: waited {:?} for {marker:?}; the terminal shows: {}",
                started.elapsed(),
                self.text()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn build() -> BuildId {
    BuildId::new("kr-test/0").expect("a build identifier")
}

fn copy_into(source: &Path, directory: &Path, name: &str) -> PathBuf {
    let destination = directory.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    kr_ipc::testing::place_program(source, &destination);
    destination
}

/// KR-REQ-10.04, KR-REQ-10.53: a host with no owner has its first owner invitation confirmed at
/// the controlling terminal of the person who asked for it, and shows the QR code a new device
/// scans; the invitation it issued is then read and withdrawn by the same owner.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_first_owner_invitation_is_confirmed_at_the_terminal() {
    let host = Host::start().await;
    let terminal = host.on_terminal(&["pair", "invite", "--owner", "--direct"], &[]);
    // No word is asked: the invitation is issued at once, with the first owner's sentence above
    // its code.
    terminal.output.expect(
        "The device that you approve becomes its owner",
        "kr says what the device becomes",
    );
    terminal
        .output
        .expect("kr pair confirm ", "kr issues the invitation");
    let (succeeded, printed) = terminal.finish();
    assert!(succeeded, "kr pair invite: {printed}\n{}", host.log());
    assert!(
        printed.contains("Scan this QR code with the new device"),
        "{printed}"
    );
    assert!(printed.contains("\u{1b}[30;47m"), "the QR code is drawn");
    let invitation = printed
        .split("kr pair confirm ")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .expect("the invitation's identity")
        .to_owned();

    let status = host.kr_json(&["pair", "status", &invitation, "--json"]);
    assert!(status["status"]["open"].is_object(), "{status}");
    assert_eq!(status["owner"]["mode"], "direct", "{status}");
    assert_eq!(status["owner"]["grant_kind"], "personal_owner", "{status}");
    let shown = host.kr(&["pair", "status", &invitation]);
    let shown = String::from_utf8_lossy(&shown.stdout);
    assert!(
        shown.contains(&format!("Invitation {invitation}: open")),
        "{shown}"
    );
    assert!(
        !shown.contains("wrong codes"),
        "a direct invitation has no guesses: {shown}"
    );
    let cancelled = host.kr_json(&["pair", "cancel", &invitation, "--json"]);
    assert_eq!(
        cancelled["status"]["consumed"]["reason"], "cancelled",
        "{cancelled}"
    );
}

/// KR-REQ-10.53: the first owner is not confirmed where there is no terminal: with standard input
/// and output on pipes, `kr` refuses before asking anything, and nothing is issued.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_first_owner_is_not_confirmed_without_a_terminal() {
    let host = Host::start().await;
    let output = host.kr(&["pair", "invite", "--owner", "--direct"]);
    assert_eq!(
        output.status.code(),
        Some(6),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("needs a terminal"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    host.no_invitation_is_open("no terminal");
}

/// KR-REQ-10.53: a terminal inside a KalaReach session is not where the first owner is
/// confirmed: with `KR_SESSION` or `KR_ATTACHMENT` set, `kr` refuses on a real terminal.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_first_owner_is_not_confirmed_inside_a_session() {
    let host = Host::start().await;
    for variable in ["KR_SESSION", "KR_ATTACHMENT"] {
        let terminal = host.on_terminal(
            &["pair", "invite", "--owner", "--direct"],
            &[(variable, "00000000-0000-4000-8000-000000000001")],
        );
        let (succeeded, printed) = terminal.finish();
        assert!(!succeeded, "{printed}");
        assert!(printed.contains(&format!("{variable} is set")), "{printed}");
        host.no_invitation_is_open(&format!("{variable} is set"));
    }
}

/// KR-REQ-10.53: where it cannot be established whether this process is inside a session (a
/// session descriptor that cannot be read), the first owner is not confirmed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_first_owner_is_not_confirmed_where_membership_is_unknown() {
    let host = Host::start().await;
    host.unreadable_descriptor();
    let terminal = host.on_terminal(&["pair", "invite", "--owner", "--direct"], &[]);
    let (succeeded, printed) = terminal.finish();
    assert!(!succeeded, "{printed}");
    assert!(printed.contains("cannot be established"), "{printed}");
    // The descriptor that nobody can read is taken away again, so that a first-owner invitation
    // can be asked of the host: what it shows is that the refused run issued none.
    std::fs::remove_file(
        host.temp
            .environment()
            .descriptors_dir()
            .join("00000000-0000-4000-8000-000000000002.kr"),
    )
    .expect("takes the unreadable descriptor away");
    host.no_invitation_is_open("the descriptor could not be read");
}

/// KR-REQ-10.53: an environment whose identity cannot be read may hold sessions nobody can ask
/// about, so the first owner is not confirmed while one is there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_first_owner_is_not_confirmed_where_an_environment_cannot_be_read() {
    use std::os::unix::fs::DirBuilderExt as _;
    let host = Host::start().await;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(
            host.temp
                .paths()
                .state_root()
                .join("environments")
                .join("unidentified"),
        )
        .expect("an environment directory with no identity");
    let terminal = host.on_terminal(&["pair", "invite", "--owner", "--direct"], &[]);
    let (succeeded, printed) = terminal.finish();
    assert!(!succeeded, "{printed}");
    assert!(printed.contains("cannot be identified"), "{printed}");
    // The environment without an identity is taken away again, so that a first-owner invitation
    // can be asked of the host: what it shows is that the refused run issued none.
    std::fs::remove_dir(
        host.temp
            .paths()
            .state_root()
            .join("environments")
            .join("unidentified"),
    )
    .expect("takes the environment without an identity away");
    host.no_invitation_is_open("the environment could not be identified");
}

/// KR-REQ-10.53: with a session live, a terminal outside it is still where the first owner is
/// confirmed: the session's worker establishes that `kr` is not one of its own, and `kr` goes on to
/// ask the person.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_first_owner_is_confirmed_outside_a_live_session() {
    let host = Host::start().await;
    let _session = host.session("exec cat");
    let terminal = host.on_terminal(&["pair", "invite", "--owner", "--direct"], &[]);
    // No word is asked: the invitation is issued at once, with the first owner's sentence above
    // its code.
    terminal.output.expect(
        "The device that you approve becomes its owner",
        "kr says what the device becomes",
    );
    let (succeeded, printed) = terminal.finish();
    assert!(succeeded, "kr pair invite: {printed}\n{}", host.log());
    assert!(printed.contains("kr pair confirm "), "{printed}");
}

/// KR-REQ-10.53: a process inside a live session is not where the first owner is confirmed, even
/// with `KR_SESSION` and `KR_ATTACHMENT` unset: the session's worker recognises it as its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_first_owner_is_not_confirmed_by_a_session_that_hides_its_variables() {
    let host = Host::start().await;
    // The session's shell waits for the session to be published, which is what makes it a
    // session `kr` can find, before it runs `kr` inside it.
    let published = host.temp.root().join("published");
    let session = host.session(&format!(
        "unset KR_SESSION KR_ATTACHMENT; while [ ! -e '{}' ]; do sleep 0.1; done; '{}' pair invite \
         --owner --direct; echo \"kr ended $?\"; exec cat",
        published.display(),
        kr().display()
    ));
    std::fs::write(&published, b"").expect("says the session is published");
    let shown = session.shown("kr ended").await;
    assert!(
        shown.contains(&format!(
            "this process is inside session {}",
            session.session_id
        )),
        "{shown}"
    );
    assert!(!shown.contains("kr ended 0"), "{shown}");
    host.no_invitation_is_open("the run inside the session was refused");
}

/// KR-REQ-10.53: where a live session's worker cannot establish whether `kr` is one of its own, the
/// first owner is not confirmed. A process further below the session's start than the worker
/// follows is such a case: the worker can say neither that it is inside nor that it is outside.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_first_owner_is_not_confirmed_where_a_worker_cannot_establish_membership() {
    let host = Host::start().await;
    let _session = host.session("exec cat");
    let terminal = host.nested_on_terminal(70, &["pair", "invite", "--owner", "--direct"]);
    let (succeeded, printed) = terminal.finish();
    assert!(!succeeded, "{printed}");
    assert!(printed.contains("cannot be established"), "{printed}");
    assert!(printed.contains("could not be established"), "{printed}");
    host.no_invitation_is_open("the worker could not establish membership");
}

/// A host with no owner pairs its first owner before anything else: an invitation for a guest is
/// refused before anything is asked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_with_no_owner_pairs_its_owner_first() {
    let host = Host::start().await;
    let output = host.kr(&["pair", "invite", "--guest", "--direct"]);
    assert_eq!(output.status.code(), Some(8));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("kr pair invite --owner"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// The guided pairing is not started where there is no terminal: with standard input and output on
/// pipes, `kr pair` refuses with the exit code of a missing terminal, names the three plain
/// subcommands, and asks nothing of the host.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_guided_pairing_is_not_started_without_a_terminal() {
    let host = Host::start().await;
    let output = host.kr(&["pair", "--direct"]);
    let said = String::from_utf8_lossy(&output.stderr);
    assert_eq!(host.pending_confirmations().await, 0, "{said}");
    host.no_invitation_is_open("no terminal");
    assert_eq!(output.status.code(), Some(6), "{said}");
    for subcommand in ["kr pair invite", "kr pair status", "kr pair confirm"] {
        assert!(said.contains(subcommand), "{subcommand} is named: {said}");
    }
}

/// The guided pairing has no `--json` form: it refuses as a usage mistake and asks nothing of the
/// host.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_guided_pairing_has_no_json_form() {
    let host = Host::start().await;
    let output = host.kr(&["pair", "--json"]);
    assert_eq!(
        output.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(host.pending_confirmations().await, 0);
    host.no_invitation_is_open("--json");
}

/// The guided pairing is not started inside a KalaReach session: with `KR_SESSION` or
/// `KR_ATTACHMENT` set, `kr pair` refuses on a real terminal with the exit code of a session, asks
/// nothing of the person, and sends the host nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_guided_pairing_is_not_started_inside_a_session() {
    let host = Host::start().await;
    for variable in ["KR_SESSION", "KR_ATTACHMENT"] {
        let terminal = host.on_terminal(
            &["pair", "--direct"],
            &[(variable, "00000000-0000-4000-8000-000000000001")],
        );
        let (code, printed) = terminal.finish_with_code();
        assert_eq!(
            host.pending_confirmations().await,
            0,
            "nothing reached the host: {printed}"
        );
        host.no_invitation_is_open(&format!("{variable} is set"));
        assert_eq!(code, 8, "{printed}");
        assert!(printed.contains(&format!("{variable} is set")), "{printed}");
    }
}

/// The guided pairing issues the invitation that `kr pair invite --owner` issues, and when that
/// invitation is withdrawn it ends with the exit code of a cancelled pairing: nothing was
/// confirmed, and no verification value was asked for.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_guided_pairing_issues_the_owner_invitation_and_ends_cancelled_when_it_is_withdrawn() {
    let host = Host::start().await;
    let terminal = host.on_terminal(&["pair", "--direct"], &[]);
    // No word is asked: the invitation is issued at once, with the first owner's sentence above
    // its code.
    terminal.output.expect(
        "The device that you approve becomes its owner",
        "kr says what the device becomes",
    );
    terminal.output.expect(
        "Scan this QR code with the new device",
        "kr issues the invitation",
    );
    let guided = invitation_in(&terminal.output.text());
    let guided_status = host.kr_json(&["pair", "status", &guided, "--json"]);
    assert!(
        guided_status["status"]["open"].is_object(),
        "{guided_status}"
    );
    assert_eq!(guided_status["owner"]["mode"], "direct", "{guided_status}");
    assert_eq!(
        guided_status["owner"]["grant_kind"], "personal_owner",
        "{guided_status}"
    );
    assert!(
        terminal
            .output
            .text()
            .contains("Scan this QR code with the new device"),
        "the invitation is shown as kr pair invite shows it: {}",
        terminal.output.text()
    );

    let cancelled = host.kr_json(&["pair", "cancel", &guided, "--json"]);
    assert_eq!(
        cancelled["status"]["consumed"]["reason"], "cancelled",
        "{cancelled}"
    );
    let (code, printed) = terminal.finish_with_code();
    assert_eq!(code, 10, "{printed}");
    assert!(printed.contains("nothing was paired"), "{printed}");
    assert!(
        !printed.contains("verification value the new device shows"),
        "nothing was confirmed: {printed}"
    );
    assert!(
        !printed.contains("Make a new invitation"),
        "a withdrawn invitation is not offered again: {printed}"
    );
    assert!(
        !printed.contains("kr pair confirm") && !printed.contains("--origin"),
        "the run approves by itself, so it prints no command to approve by hand: {printed}"
    );

    // The invitation the subcommand issues is the same one: what the host holds of it is the same.
    let plain = host.on_terminal(&["pair", "invite", "--owner", "--direct"], &[]);
    plain.output.expect(
        "The device that you approve becomes its owner",
        "kr says what the device becomes",
    );
    plain
        .output
        .expect("kr pair confirm ", "kr issues the invitation");
    let (succeeded, printed) = plain.finish();
    assert!(succeeded, "{printed}");
    let issued = invitation_in(&printed);
    let plain_status = host.kr_json(&["pair", "status", &issued, "--json"]);
    for field in ["mode", "grant_kind", "proposed_grant"] {
        assert_eq!(
            guided_status["owner"][field], plain_status["owner"][field],
            "the invitation's {field}: {guided_status} against {plain_status}"
        );
    }
}

/// The invitation a `kr pair` run printed, as the word between `Invitation ` and `, open`.
fn invitation_in(printed: &str) -> String {
    printed
        .split("Invitation ")
        .skip(1)
        .find_map(|rest| rest.split_once(", open"))
        .map(|(invitation, _)| invitation.trim().to_owned())
        .expect("the invitation's identity")
}

/// One guided pairing runs at a time in an environment. A second `kr pair` refuses before it asks
/// anything: it says that another run works here and names that run's invitation. The first run's
/// invitation stays open, its note stays, and the first run ends only when its own invitation is
/// withdrawn, from the case's own handle.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_second_guided_pairing_is_refused_while_the_first_runs() {
    let host = Host::start().await;
    let first = host.on_terminal(&["pair", "--direct"], &[]);
    first.output.expect(
        "The device that you approve becomes its owner",
        "kr says what the device becomes",
    );
    first.output.expect(
        "Scan this QR code with the new device",
        "kr issues the invitation",
    );
    let invitation = invitation_in(&first.output.text());

    let mut second = host.on_terminal(&["pair", "--direct"], &[]);
    // The second run either refuses or, with no lock, finds the first run's invitation and asks
    // whether to end it.
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(60)
        && !second.output.text().contains("another kr pair")
        && !second.output.text().contains("Make a new invitation")
    {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // Whatever the second run asks, the person says yes: a run with no lock would end the first
    // run's invitation now. A run that was refused has ended, and what is typed to it is lost.
    let _ = second.writer.write_all(b"y\r");
    let _ = second.writer.flush();
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(60) && matches!(second.child.try_wait(), Ok(None))
    {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let status = host.kr_json(&["pair", "status", &invitation, "--json"]);
    assert!(
        status["status"]["open"].is_object(),
        "the first run's invitation stands: {status}"
    );
    let said = second.output.text();
    assert!(
        said.contains("another kr pair is running here, with invitation"),
        "the second run is refused: {said}"
    );
    assert!(
        said.contains(&invitation),
        "the refusal names the first run's invitation {invitation}: {said}"
    );
    let note = host
        .temp
        .environment()
        .runtime_dir()
        .join("guided-pairing-invitation");
    assert_eq!(
        std::fs::read_to_string(&note)
            .map(|text| text.trim().to_owned())
            .ok(),
        Some(invitation.clone()),
        "the first run's note stands"
    );
    let (code, printed) = second.finish_with_code();
    assert_eq!(code, 8, "{printed}");

    let cancelled = host.kr_json(&["pair", "cancel", &invitation, "--json"]);
    assert_eq!(
        cancelled["status"]["consumed"]["reason"], "cancelled",
        "{cancelled}"
    );
    let (code, printed) = first.finish_with_code();
    assert_eq!(code, 10, "{printed}");
}

/// How long the command is given to end against a host that answers late: the bound on a read
/// (thirty seconds) with room to spare. A command that is still running then was never bounded.
const SLOW_HOST_GUARD: Duration = Duration::from_secs(90);

/// How long the stand-in host takes to answer the first request: after the bound on a read, and
/// before the guard.
const LATE_ANSWER: Duration = Duration::from_secs(45);

/// The first read of the host's status in `kr pair confirm` is bounded: a host that answers the
/// opening exchange and then answers the status read after the bound ends the command at the bound,
/// with the code and the words for a host that did not answer in time, and does not hold it, its lock
/// or `kr setup` for the late answer, let alone for ever. The command runs in this test, against a
/// stand-in host of the case's own temporary folder. The late answer is a refusal, so that a command
/// that waited for it would end with the refusal's code and words instead.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_that_answers_the_first_status_read_late_does_not_hold_the_confirmation() {
    let temp = kr_ipc::testing::TempHost::create();
    let paths =
        kr_ipc::paths::HostPaths::new(temp.root().join("r"), temp.root().join("s")).expect("roots");
    let environment_id = paths.open_environment_id().expect("an environment");
    let endpoint = paths
        .environment(environment_id)
        .controller_endpoint()
        .expect("an endpoint path");
    let listener = Listener::bind(&endpoint).expect("a local endpoint");
    let slow = tokio::spawn(answer_the_first_request_late(listener, environment_id));
    let invitation = kr_protocol::ids::InvitationId::new(kr_ipc::new_uuid());
    let ended = tokio::time::timeout(
        SLOW_HOST_GUARD,
        kr_cli::pair::run(
            &paths,
            kr_cli::cli::PairCommand::Confirm(kr_cli::cli::PairInvitationArguments {
                invitation: invitation.to_string(),
                environment: None,
            }),
            false,
        ),
    )
    .await
    .expect("the command was still running at the guard: it was never bounded");
    slow.abort();
    // What the command itself ended with, as values.
    let (code, words) = match &ended {
        Err(error) => (Some(error.exit_code()), error.to_string()),
        Ok(_) => (None, "the confirmation was taken".to_owned()),
    };
    assert_eq!(code, Some(3), "the command ended with: {words}");
    assert!(
        words.contains("the read of invitation"),
        "the words are those of a status read: {words}"
    );
}

/// A stand-in host that answers one caller's opening exchange, reads its first request, and answers
/// that request with a refusal after [`LATE_ANSWER`]. It reads every later request without answering.
async fn answer_the_first_request_late(
    listener: Listener,
    environment_id: kr_protocol::ids::EnvironmentId,
) {
    use kr_protocol::envelope::{ControlFrame, Outcome, Response};
    use kr_protocol::error::{ErrorCode, ProtocolError};

    let Ok((connection, peer)) = listener.accept().await else {
        return;
    };
    let (mut reader, mut writer) =
        kr_ipc::framed::split(connection, kr_protocol::frame::StreamKind::Control);
    let Ok(ControlFrame::Hello(hello)) = reader.read_message::<ControlFrame>().await else {
        return;
    };
    let connection_id =
        kr_protocol::ids::ConnectionId::new(kr_protocol::scalars::Uuid::from_bytes([42; 16]));
    let acknowledgement = kr_protocol::local::LocalHelloAck {
        selected_version: PROTOCOL_VERSION,
        role: kr_protocol::local::LocalRole::Controller,
        connection_id,
        environment_id,
        boot_identity: kr_ipc::identity::boot_identity().expect("a boot identity"),
        peer: kr_protocol::local::LocalPeer {
            uid: kr_protocol::scalars::U64::new(u64::from(peer.uid)),
            gid: kr_protocol::scalars::U64::new(u64::from(peer.gid)),
            pid: kr_protocol::scalars::Nullable::null(),
        },
        action_window: kr_protocol::hello::ActionWindow {
            action_window_id: kr_protocol::ids::ActionWindowId::new("window-1")
                .expect("a literal window identifier"),
            connection_id,
            boot_epoch: kr_protocol::ids::BootEpoch::new(1),
            issued_at_ms: kr_protocol::scalars::TimestampMs::new(0),
            valid_for_ms: kr_protocol::scalars::DurationMs::new(60_000),
        },
        capabilities: kr_protocol::scalars::CanonicalSet::new(),
        max_receive: hello.max_receive,
        build: None,
    };
    if writer
        .write_message(&ControlFrame::HelloAck(Box::new(acknowledgement)))
        .await
        .is_err()
    {
        return;
    }
    let Ok(ControlFrame::Request(request)) = reader.read_message::<ControlFrame>().await else {
        return;
    };
    tokio::time::sleep(LATE_ANSWER).await;
    let late = Response {
        request_id: request.request_id,
        outcome: Outcome::Error(ProtocolError::new(
            ErrorCode::PermissionDenied,
            "this host does not know the invitation",
        )),
    };
    if writer
        .write_message(&ControlFrame::Response(late))
        .await
        .is_err()
    {
        return;
    }
    // Every later request is read and none is answered, until the caller lets go of the connection.
    while reader.read_message::<ControlFrame>().await.is_ok() {}
}

/// What `kr setup` says where the person stops at its opening, and the opening's prompt, which it
/// shows last before it waits for the person: both are the product's own constants.
const NOTHING_CHANGED: &str = OPENING_STOPPED;

/// The key that ends the input of a terminal, and the key that interrupts its program.
const END_OF_INPUT: u8 = 0x04;
const INTERRUPT: u8 = 0x03;

/// How long a case gives `kr setup` to end after the key that stops it: far longer than the end
/// takes, and far shorter than the pairing that a run which went on would wait in.
const SETUP_STOPS_WITHIN: Duration = Duration::from_secs(20);

/// An Enter that was typed before `kr setup` started is not the answer to its opening: the prompt
/// throws away what stood in the terminal's queue. The end of the input that follows the prompt
/// ends the run with nothing changed, and the host holds no invitation: the pairing never started.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_enter_typed_before_setup_started_is_not_the_answer_to_its_opening() {
    let host = Host::start().await;
    let mut terminal = host.setup_on_terminal(b"\n", None);
    terminal
        .output
        .expect(OPENING_PROMPT, "setup asks at its opening");
    terminal.type_keys(&[END_OF_INPUT]);
    let Some((code, printed)) = terminal.ends_within(SETUP_STOPS_WITHIN) else {
        panic!(
            "the queued Enter answered the opening, and setup went on: {}",
            terminal.output.text()
        );
    };
    assert_eq!(code, 0, "setup ended with a failure: {printed}");
    assert!(printed.contains(NOTHING_CHANGED), "{printed}");
    host.no_invitation_is_open("a queued Enter does not answer the opening");
}

/// Another terminal given as standard input cannot supply the Enter that answers the opening: the
/// program reads its controlling terminal. The Enter typed on the other terminal changes nothing,
/// and the end of the input typed on the controlling terminal ends the run with nothing changed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn another_terminal_as_standard_input_cannot_answer_the_opening_of_setup() {
    let host = Host::start().await;
    let other = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("opens another terminal");
    let name = other
        .master
        .tty_name()
        .expect("the other terminal has a name");
    let mut typed_there = other.master.take_writer().expect("a writer");
    let mut terminal = host.setup_on_terminal(&[], Some(&name));
    terminal
        .output
        .expect(OPENING_PROMPT, "setup asks at its opening");
    typed_there
        .write_all(b"\n")
        .expect("types an Enter on the other terminal");
    typed_there.flush().expect("flushes the Enter");
    terminal.type_keys(&[END_OF_INPUT]);
    let Some((code, printed)) = terminal.ends_within(SETUP_STOPS_WITHIN) else {
        panic!(
            "the Enter on the other terminal answered the opening, and setup went on: {}",
            terminal.output.text()
        );
    };
    assert_eq!(code, 0, "setup ended with a failure: {printed}");
    assert!(
        printed.contains(NOTHING_CHANGED),
        "the Enter on the other terminal answered the opening: {printed}"
    );
    host.no_invitation_is_open("another terminal's Enter does not answer the opening");
    // The other terminal stays open to the end: its slave end is held by this case.
    drop(other);
}

/// An interrupt at the opening ends the run with a failure status, and the host holds no
/// invitation: the pairing never started. The record is not looked at here, because every step but
/// the pairing is skipped and nothing in this run could write one; that a stop at the opening
/// writes no record is the case of `tests/setup.rs` whose steps have work to do.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_interrupt_at_the_opening_of_setup_ends_the_run_and_starts_no_pairing() {
    let host = Host::start().await;
    let mut terminal = host.setup_on_terminal(&[], None);
    terminal
        .output
        .expect(OPENING_PROMPT, "setup asks at its opening");
    terminal.type_keys(&[INTERRUPT]);
    let Some((code, printed)) = terminal.ends_within(SETUP_STOPS_WITHIN) else {
        panic!("an interrupt did not end setup: {}", terminal.output.text());
    };
    assert_ne!(code, 0, "an interrupt is not an answer: {printed}");
    host.no_invitation_is_open("an interrupt does not answer the opening");
}

/// The installer runs kr by its full path. A repeat run can see the block in the profile
/// before the terminal that ran the installer has picked it up.
#[test]
fn rerunning_setup_distinguishes_the_saved_path_from_the_current_terminal() {
    use kr_cli::setup::plan::Step;

    let host = Host {
        daemon: None,
        temp: kr_ipc::testing::TempHost::create(),
    };
    let (installed, home, _) = host.setup_copy();
    let bin = installed.parent().expect("bin");
    let profile = Path::new(&home).join(".zshrc");
    let record = host.temp.paths().state_root().join("setup.json");
    let mut arguments = vec!["setup"];
    for step in Step::ALL {
        if step != Step::Path {
            arguments.extend(["--skip", step.id()]);
        }
    }
    let setup = |path: &str| {
        let mut terminal = host.program_on_terminal(
            &installed,
            &arguments,
            &[
                ("HOME", &home),
                ("SHELL", "/bin/zsh"),
                ("PATH", path),
                ("KR_NO_UPDATE_CHECK", "1"),
            ],
            &[],
        );
        terminal.output.expect(OPENING_PROMPT, "setup asks once");
        terminal.type_keys(b"\n");
        let (code, printed) = terminal.finish_with_code();
        assert_eq!(code, 0, "{printed}");
        assert_eq!(printed.matches(OPENING_PROMPT).count(), 1, "{printed}");
        let (_, after) = printed.split_once(OPENING_PROMPT).expect("one prompt");
        after.trim().to_owned()
    };

    // The home has no kr. Only the next shell includes bin.
    let first = setup(&home);
    assert_eq!(
        first.matches("Open a new terminal to use it.").count(),
        1,
        "{first}"
    );
    let block = std::fs::read(&profile).expect("the saved search path");
    let saved = std::fs::read(&record).expect("the setup record");
    for (path, expected) in [
        (
            bin.to_str().expect("bin"),
            "KalaReach is ready. Type kr to start a session.",
        ),
        (
            home.as_str(),
            "KalaReach is ready. In a new terminal, type kr to start a session.",
        ),
    ] {
        let closing = setup(path);
        assert_eq!(std::fs::read(&profile).expect("profile"), block);
        assert_eq!(std::fs::read(&record).expect("record"), saved);
        assert_eq!(closing, expected, "repeat setup in the same home");
    }
}

/// The line that `kr setup` says just before it starts the pairing.
const PAIRING_STARTS: &str = "Get the app on your phone";

/// The words of the refusal that the guided pairing gives where its standard input or output is no
/// terminal.
const NO_TERMINAL_REFUSAL: &str = "kr pair guides the whole pairing at a terminal";

/// How long a case gives the pairing that setup started to end on its own before it stops it.
const PAIRING_SETTLES: Duration = Duration::from_secs(15);

/// The words that setup says where the pairing's program could not be started.
const PAIRING_NOT_STARTED: &str = "could not start `kr pair`";

/// A run of `kr setup` whose standard input is a pipe and that has a controlling terminal accepts
/// the opening's Enter from that terminal, and the pairing that it starts reads the same terminal:
/// the pairing is not refused for a standard input that is no terminal. This host selects no
/// rendezvous service, so the pairing that setup asks for ends at the host's refusal or waits for a
/// device; either way it got past the terminal check, which a refusal for the standard input would
/// not, and either way the program wrote words of its own after setup's line: an error of its own
/// (`kr: `) or the invitation it made. A program that never started writes neither, and setup says
/// that it could not start it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_pairing_that_setup_starts_reads_the_controlling_terminal_when_standard_input_is_a_pipe()
 {
    let host = Host::start().await;
    let mut terminal = host.setup_on_terminal_with_piped_input();
    terminal
        .output
        .expect(OPENING_PROMPT, "setup asks at its opening");
    terminal.type_keys(b"\n");
    terminal
        .output
        .expect(PAIRING_STARTS, "setup goes on to the pairing");
    let ended = terminal.ends_within(PAIRING_SETTLES).or_else(|| {
        terminal.type_keys(&[INTERRUPT]);
        terminal.ends_within(SETUP_STOPS_WITHIN)
    });
    let Some((_, printed)) = ended else {
        panic!(
            "setup did not end after the interrupt: {}",
            terminal.output.text()
        );
    };
    assert!(
        !printed.contains(NO_TERMINAL_REFUSAL),
        "the pairing refused the standard input of a run that has a controlling terminal: {printed}"
    );
    let after = printed
        .split_once(PAIRING_STARTS)
        .map_or("", |(_, after)| after);
    assert!(
        !after.contains(PAIRING_NOT_STARTED),
        "the pairing's program could not be started: {printed}"
    );
    assert!(
        after.contains("kr: ") || after.contains("Invitation "),
        "the pairing's program wrote no words of its own, so it may never have started: {printed}"
    );
}
