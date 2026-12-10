//! `kr pair` for a host's first owner, against a real control daemon on Windows.
//!
//! The Unix twin of these cases is `crates/kr-cli/tests/pair.rs`. This one exists because the first
//! owner's confirmation rests on things this platform does its own way: whether a standard stream is
//! a console, and whether this process is inside a KalaReach session, whose membership a session's
//! worker answers over its own named pipe. The daemon is the `kr-controller` executable the
//! workspace builds beside this test, put on the network on loopback alone and serving its local
//! control endpoint; it has no owner when it starts.
//!
//! What the daemon's network listener does on this platform is the first thing these tests
//! establish: [`Host::start`] does not return until the daemon answers its local endpoint, and it
//! cannot answer that until it has bound the listener the configuration asks for.

#![cfg(windows)]

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kr_ipc::client::LocalClient;
use kr_protocol::hostinfo::configuration::ConfigurationDocument;
use kr_protocol::local::LocalClientKind;
use kr_protocol::scalars::Nullable;
use portable_pty::{CommandBuilder, PtySize, native_pty_system};

mod support;
#[path = "../../kr-controller/tests/teardown/mod.rs"]
mod teardown;
mod windows_session;

use support::kr;
use windows_session::{LIVENESS_DEADLINE, WorkerHost, WorkerTerminal, build};

/// How long a process this test told to stop is given to go before the test moves on without it.
const STOP_DEADLINE: Duration = Duration::from_secs(10);

/// Stops a process this test started and waits a bounded time for it to go, so a process that
/// will not stop is never waited on for good. Returns what happened, for a failure message.
fn stop(child: &mut std::process::Child) -> String {
    let killed = child.kill();
    let asked = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return format!("it stopped ({status})"),
            Ok(None) if asked.elapsed() < STOP_DEADLINE => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Ok(None) => {
                return format!(
                    "it was still running {STOP_DEADLINE:?} after it was told to stop ({killed:?})"
                );
            }
            Err(error) => {
                return format!("its state could not be read after it was told to stop: {error}");
            }
        }
    }
}

/// Returns an executable the workspace builds beside this test, when it has been built.
fn beside_this_test(name: &str) -> Option<PathBuf> {
    let executable = std::env::current_exe().ok()?;
    let profile = executable.parent()?.parent()?;
    let candidate = profile.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    candidate.is_file().then_some(candidate)
}

/// Copies an executable where a launched process may run it from, and returns its new path.
fn copy_into(source: &Path, directory: &Path) -> PathBuf {
    let destination = directory.join(source.file_name().expect("the executable has a name"));
    kr_ipc::testing::place_program(source, &destination);
    destination
}

/// A host tree with a running daemon on loopback, and the `kr` that talks to it over its local
/// control endpoint.
struct Host {
    daemon: Option<std::process::Child>,
    temp: kr_ipc::testing::TempHost,
}

impl Drop for Host {
    fn drop(&mut self) {
        if let Some(mut daemon) = self.daemon.take() {
            stop(&mut daemon);
        }
    }
}

impl Host {
    async fn start() -> Self {
        let controller = beside_this_test("kr-controller").unwrap_or_else(|| {
            panic!(
                "the kr-controller executable is not built beside this test, so this check cannot \
                 run; build it with `cargo build -p kr-controller` first"
            )
        });
        let temp = kr_ipc::testing::TempHost::create();
        // The configuration document puts the host on the network: loopback alone, no relay and no
        // discovery. Binding this listener on this platform is what these tests first establish.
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
        let controller = copy_into(&controller, &bin);
        let log = std::fs::File::create(temp.root().join("daemon.log")).expect("the daemon's log");
        let child = std::process::Command::new(&controller)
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
                "the daemon did not answer its local endpoint; its log says: {}",
                host.log()
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        host
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.temp.root().join("daemon.log")).unwrap_or_default()
    }

    /// The environment `kr` runs with: this host's directories on top of the platform's own, and
    /// never a session or attachment identifier of this test's own.
    fn environment(&self) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
        environment_of(
            self.temp.paths().runtime_root(),
            self.temp.paths().state_root(),
        )
    }

    /// Runs `kr` on a pseudo-console of its own, which is its controlling terminal, with `extra` set
    /// on top of the host environment.
    fn on_console(&self, arguments: &[&str], extra: &[(&str, &str)]) -> OnConsole {
        on_console_with(self.environment(), arguments, extra)
    }

    /// Proves on the host that no invitation is open: see [`no_invitation_is_open_with`].
    fn no_invitation_is_open(&self, because: &str) {
        no_invitation_is_open_with(self.environment(), because);
    }

    /// Writes an unreadable file where a session descriptor would be, so a guard that reads the
    /// sessions cannot establish whether this process is inside one.
    fn unreadable_descriptor(&self) {
        let directory = self.temp.environment().descriptors_dir();
        std::fs::create_dir_all(&directory).expect("the descriptors directory");
        std::fs::write(
            directory.join("00000000-0000-4000-8000-000000000002.kr"),
            b"not a descriptor",
        )
        .expect("an unreadable descriptor");
    }

    /// Runs `kr` on plain pipes, with `extra` set on top of the host environment. It keeps this
    /// process's console, as a command piped to another at a console does, so a guard that let it
    /// through could leave it waiting there for someone to type: past the deadline it is stopped
    /// and the test fails rather than waiting for good.
    fn kr(&self, arguments: &[&str], extra: &[(&str, &str)]) -> std::process::Output {
        let cwd = system_drive_root();
        let mut command = std::process::Command::new(kr());
        command.args(arguments).env_clear().envs(self.environment());
        for (name, value) in extra {
            command.env(name, value);
        }
        let mut child = command
            .current_dir(&cwd)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("runs kr");
        let stdout = Drained::collect(child.stdout.take().expect("kr's standard output"));
        let stderr = Drained::collect(child.stderr.take().expect("kr's standard error"));
        let started = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait().expect("kr's state") {
                break status;
            }
            if started.elapsed() >= LIVENESS_DEADLINE {
                let stopped = stop(&mut child);
                panic!(
                    "kr did not finish within {LIVENESS_DEADLINE:?} and was told to stop, and \
                     {stopped}; its standard error says: {}",
                    String::from_utf8_lossy(&stderr.so_far())
                );
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        std::process::Output {
            status,
            stdout: stdout.finish(),
            stderr: stderr.finish(),
        }
    }
}

/// The environment `kr` runs with for a host whose directories are `runtime_root` and `state_root`:
/// the platform's own on top of which the host's directories stand, and never a session or
/// attachment identifier of this test's own.
fn environment_of(
    runtime_root: &Path,
    state_root: &Path,
) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    // The process's own variables as the system holds them: a name or value that is not text is
    // handed on as it is, where reading them as text would stop this test on it.
    let mut environment: Vec<(std::ffi::OsString, std::ffi::OsString)> = std::env::vars_os()
        .filter(|(name, _)| name != "KR_SESSION" && name != "KR_ATTACHMENT")
        .collect();
    environment.push(("KR_RUNTIME_DIR".into(), runtime_root.into()));
    environment.push(("KR_STATE_DIR".into(), state_root.into()));
    environment
}

/// The root of the system drive, which exists, is readable, and is not the build tree.
fn system_drive_root() -> std::ffi::OsString {
    std::env::var_os("SystemDrive").map_or_else(
        || std::ffi::OsString::from(r"C:\"),
        |drive| {
            let mut root = drive;
            root.push(r"\");
            root
        },
    )
}

/// Runs `kr` on a pseudo-console of its own, which is its controlling terminal, with the
/// environment `environment` and `extra` set on top of it.
fn on_console_with(
    environment: Vec<(std::ffi::OsString, std::ffi::OsString)>,
    arguments: &[&str],
    extra: &[(&str, &str)],
) -> OnConsole {
    let pty = native_pty_system()
        .openpty(PtySize {
            rows: 40,
            cols: 200,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("opens a console");
    let mut command = CommandBuilder::new(kr());
    command.args(arguments);
    command.env_clear();
    for (name, value) in environment {
        command.env(name, value);
    }
    command.env("TERM", "xterm-256color");
    for (name, value) in extra {
        command.env(name, value);
    }
    command.cwd(system_drive_root());
    let child = pty.slave.spawn_command(command).expect("starts kr");
    drop(pty.slave);
    let writer: Arc<Mutex<Box<dyn Write + Send>>> =
        Arc::new(Mutex::new(pty.master.take_writer().expect("a writer")));
    let output = ConsoleOutput::collect(
        pty.master.try_clone_reader().expect("a reader"),
        Arc::clone(&writer),
    );
    OnConsole {
        child,
        output,
        _writer: writer,
        _master: pty.master,
    }
}

/// Proves on the host that no invitation is open. The host offers one invitation at a time and
/// refuses a second as already on offer, so a first-owner invitation that it issues now, at a
/// console outside every session, shows that nothing was open before; the invitation is withdrawn
/// again. The host is the one whose directories `environment` holds.
fn no_invitation_is_open_with(
    environment: Vec<(std::ffi::OsString, std::ffi::OsString)>,
    because: &str,
) {
    let console = on_console_with(
        environment.clone(),
        &["pair", "invite", "--owner", "--direct"],
        &[],
    );
    let (succeeded, printed) = console.finish("kr pair confirm ");
    assert!(
        succeeded && !printed.contains("already offering"),
        "an invitation was open on the host ({because}): {printed}"
    );
    let invitation = printed
        .split("kr pair confirm ")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .expect("the invitation's identity")
        .to_owned();
    let cancelled = std::process::Command::new(kr())
        .args(["pair", "cancel", &invitation, "--json"])
        .env_clear()
        .envs(environment)
        .current_dir(system_drive_root())
        .stdin(std::process::Stdio::null())
        .output()
        .expect("runs kr");
    assert!(
        cancelled.status.success()
            && String::from_utf8_lossy(&cancelled.stdout).contains("cancelled"),
        "the invitation is withdrawn: {}",
        String::from_utf8_lossy(&cancelled.stdout)
    );
}

/// Everything a pipe from `kr` has carried, read on a thread of its own so a full pipe never holds
/// `kr` up.
struct Drained {
    seen: Arc<Mutex<Vec<u8>>>,
    reader: std::thread::JoinHandle<std::io::Result<()>>,
}

impl Drained {
    fn collect(mut pipe: impl Read + Send + 'static) -> Self {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let collected = Arc::clone(&seen);
        let reader = std::thread::spawn(move || {
            let mut buffer = [0_u8; 4096];
            loop {
                match pipe.read(&mut buffer) {
                    Ok(0) => return Ok(()),
                    Ok(read) => {
                        if let Ok(mut seen) = collected.lock() {
                            seen.extend_from_slice(&buffer[..read]);
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(error) => return Err(error),
                }
            }
        });
        Self { seen, reader }
    }

    fn so_far(&self) -> Vec<u8> {
        self.seen
            .lock()
            .map(|seen| seen.to_vec())
            .unwrap_or_default()
    }

    /// Everything the pipe carried, once it has closed, which it does when `kr` has ended. A read
    /// that failed fails the test rather than passing part of the output off as all of it.
    fn finish(self) -> Vec<u8> {
        let started = Instant::now();
        while !self.reader.is_finished() {
            assert!(
                started.elapsed() < LIVENESS_DEADLINE,
                "a pipe from kr stayed open after kr ended"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let Self { seen, reader } = self;
        reader
            .join()
            .expect("the thread reading kr's pipe")
            .expect("kr's pipe is read to its end");
        seen.lock().expect("kr's output is not poisoned").to_vec()
    }
}

/// KR-REQ-10.53: the first owner is not confirmed where there is no terminal. With standard input
/// and output on pipes, `kr` refuses before asking anything, and nothing is issued. This also
/// establishes that the daemon's network listener came up on this platform: `kr` reached the daemon
/// for the challenge that precedes the terminal check.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_first_owner_is_not_confirmed_without_a_terminal() {
    let host = Host::start().await;
    let output = host.kr(&["pair", "invite", "--owner", "--direct"], &[]);
    assert_eq!(
        output.status.code(),
        Some(6),
        "stderr: {}\ndaemon: {}",
        String::from_utf8_lossy(&output.stderr),
        host.log()
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("needs a Windows console"),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    host.no_invitation_is_open("no console");
}

/// `kr` running on a pseudo-console of its own.
struct OnConsole {
    child: Box<dyn portable_pty::Child + Send + Sync>,
    output: ConsoleOutput,
    /// Kept so that the console's input stays open while the command runs.
    _writer: Arc<Mutex<Box<dyn Write + Send>>>,
    _master: Box<dyn portable_pty::MasterPty + Send>,
}

impl OnConsole {
    /// Waits for the command to end and its console to show `last`, and returns whether it
    /// succeeded and what it printed.
    ///
    /// `last` is what the command prints at its end. A command that has ended can still have its
    /// last lines on their way to this side of the console, and how long that takes is not this
    /// test's to know, so the end of the command does not end the wait: the console showing `last`
    /// does. A command writes in order, so what it printed before `last` is in what comes back with
    /// it, and a check that something was not printed is judged on all of it. The wait fails when
    /// the console's output has ended without `last`, and at the liveness deadline.
    fn finish(mut self, last: &str) -> (bool, String) {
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
        loop {
            // Read before the text is, so that a thread that was done has also added the last
            // bytes.
            let complete = self.output.complete();
            let text = self.output.text();
            if text.contains(last) {
                return (status.success(), text);
            }
            assert!(
                !complete,
                "kr ended ({status}) and its console showed all it will, without {last:?}: {text}"
            );
            assert!(
                started.elapsed() < LIVENESS_DEADLINE,
                "kr ended ({status}) and its console did not show {last:?} in {:?}: {text}",
                started.elapsed()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// Everything a console has printed so far, read on a thread of its own.
struct ConsoleOutput {
    seen: Arc<Mutex<Vec<u8>>>,
    /// Set by the thread once it has read the last of what the console will show.
    complete: Arc<AtomicBool>,
}

impl ConsoleOutput {
    fn collect(
        mut reader: Box<dyn Read + Send>,
        writer: Arc<Mutex<Box<dyn Write + Send>>>,
    ) -> Self {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let collected = Arc::clone(&seen);
        let complete = Arc::new(AtomicBool::new(false));
        let finished = Arc::clone(&complete);
        std::thread::spawn(move || {
            // The pseudo-console asks this terminal where its cursor is. portable-pty creates it with
            // PSEUDOCONSOLE_INHERIT_CURSOR, and with that flag the console host writes a cursor-position
            // report request (`ESC[6n`) when it starts and serves nothing to the process attached to it
            // until the terminal answers (`ESC[row;colR`). A real terminal answers at once; one that
            // never does holds `kr` before its first console call returns, so it never gets as far as
            // refusing or asking. This stand-in answers a fixed position, which is all the console host
            // needs.
            const QUERY: &[u8] = b"\x1b[6n";
            const REPLY: &[u8] = b"\x1b[1;1R";
            let mut answered = 0_usize;
            let mut buffer = [0_u8; 4096];
            while let Ok(read) = reader.read(&mut buffer) {
                if read == 0 {
                    break;
                }
                let asked = match collected.lock() {
                    Ok(mut seen) => {
                        seen.extend_from_slice(&buffer[..read]);
                        seen.windows(QUERY.len())
                            .filter(|window| *window == QUERY)
                            .count()
                    }
                    Err(_) => answered,
                };
                while answered < asked {
                    if let Ok(mut writer) = writer.lock() {
                        let _ = writer.write_all(REPLY);
                        let _ = writer.flush();
                    }
                    answered += 1;
                }
            }
            // After the last byte was added to what is seen, so a reader that finds this set reads
            // all of it.
            finished.store(true, Ordering::SeqCst);
        });
        Self { seen, complete }
    }

    /// Whether the console has shown everything it will: its thread has read to the end.
    fn complete(&self) -> bool {
        self.complete.load(Ordering::SeqCst)
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(
            &self
                .seen
                .lock()
                .expect("the console output is not poisoned"),
        )
        .into_owned()
    }

    /// Waits until the console shows `marker`, failing when it never does.
    fn expect(&self, marker: &str, what: &str) {
        let started = Instant::now();
        while !self.text().contains(marker) {
            assert!(
                started.elapsed() < LIVENESS_DEADLINE,
                "{what}: waited {:?} for {marker:?}; the console shows: {}",
                started.elapsed(),
                self.text()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// KR-REQ-10.53: a host with no owner has its first owner's invitation confirmed at a console
/// outside every session. `kr` asks the person to type `pair`, and on that it issues the invitation
/// a new device confirms.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_first_owner_invitation_is_confirmed_at_a_console() {
    let host = Host::start().await;
    let console = host.on_console(&["pair", "invite", "--owner", "--direct"], &[]);
    // No word is asked: the invitation is issued at once, with the first owner's sentence above
    // its code.
    console.output.expect(
        "The device that you approve becomes its owner",
        "kr says what the device becomes",
    );
    let (succeeded, printed) = console.finish("kr pair confirm ");
    assert!(succeeded, "kr pair invite: {printed}\n{}", host.log());
    assert!(
        printed.contains("kr pair confirm "),
        "kr issues the invitation: {printed}"
    );
}

/// KR-REQ-10.53: a console inside a KalaReach session is not where the first owner is confirmed.
/// With `KR_SESSION` or `KR_ATTACHMENT` set, `kr` refuses on a real console and asks nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_first_owner_is_not_confirmed_inside_a_session() {
    let host = Host::start().await;
    for variable in ["KR_SESSION", "KR_ATTACHMENT"] {
        let console = host.on_console(
            &["pair", "invite", "--owner", "--direct"],
            &[(variable, "00000000-0000-4000-8000-000000000001")],
        );
        let (succeeded, printed) = console.finish(&format!("{variable} is set"));
        assert!(!succeeded, "{printed}");
        assert!(printed.contains(&format!("{variable} is set")), "{printed}");
        host.no_invitation_is_open(&format!("{variable} is set"));
    }
}

/// KR-REQ-10.53: where it cannot be established whether this process is inside a session, because a
/// session descriptor cannot be read, the first owner is not confirmed even at a console.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_first_owner_is_not_confirmed_where_membership_is_unknown() {
    let host = Host::start().await;
    host.unreadable_descriptor();
    let console = host.on_console(&["pair", "invite", "--owner", "--direct"], &[]);
    let (succeeded, printed) = console.finish("cannot be established");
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

impl WorkerHost {
    /// Creates a session whose root shell is the Windows command shell, through this host's daemon,
    /// and returns it with its size.
    ///
    /// The command shell answers at once and runs what it is given with the worker's own token. Not
    /// the POSIX shell Git for Windows installs: its runtime makes the account's own identity the
    /// owner of what the processes under it create, where an administrator's processes give that to
    /// the Administrators group, so `kr` run under it takes this test's tree, which an
    /// administrator's test process made, for another account's and stops before it asks anything.
    async fn session(
        &self,
    ) -> (
        kr_protocol::ids::SessionId,
        kr_protocol::session::Dimensions,
    ) {
        self.kr_new(&["--shell-mode", "native_compat", "--shell", &command_shell()])
            .await
            .session()
    }
}

/// The Windows command shell, from the system directory.
fn command_shell() -> String {
    PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into()))
        .join("System32")
        .join("cmd.exe")
        .display()
        .to_string()
}

/// KR-REQ-10.53: a console inside a real worker's session is not where the first owner is
/// confirmed, even with `KR_SESSION` and `KR_ATTACHMENT` removed from it. `kr` asks every live
/// session's worker whether it is one of its own, and the worker, which put the session's shell in
/// its job before the shell ran, answers that it is. The worker is a process of its own, which the
/// environment's scheduled task started outside this test's job; `kr` runs from the session's root
/// shell on the worker's pseudo-console. With the variables left in place the refusal is theirs,
/// which shows they were there to remove.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_first_owner_is_not_confirmed_in_a_real_workers_session_without_its_variables() {
    let host = WorkerHost::start().await;
    let (session_id, dimensions) = host.session().await;
    let environment = host.tree.environment();
    let mut terminal = WorkerTerminal::attach(&environment, session_id, dimensions).await;
    let kr_path = kr();
    let roots = format!(
        "set \"KR_RUNTIME_DIR={}\" & set \"KR_STATE_DIR={}\"",
        host.tree.paths().runtime_root().display(),
        host.tree.paths().state_root().display()
    );
    // Each marker is escaped as typed, so the line the terminal echoes does not hold it: only what
    // the shell prints once `kr` has ended does. `if errorlevel` reads kr's exit status when it
    // runs, not when the line is read.
    terminal
        .type_line(&format!(
            "{roots} & set \"KR_SESSION=\" & set \"KR_ATTACHMENT=\" & \"{}\" pair invite --owner \
             --direct & if errorlevel 1 (echo K^R-refused) else (echo K^R-accepted)",
            kr_path.display()
        ))
        .await;
    let seen = terminal
        .shown("KR-", "kr runs in the session with its variables removed")
        .await;
    assert!(
        seen.contains(&format!("this process is inside session {session_id}")),
        "the session's worker recognised kr as its own: {seen}"
    );
    assert!(
        seen.contains("KR-refused") && !seen.contains("KR-accepted"),
        "and kr refused: {seen}"
    );
    // The refused run issued nothing: a console outside the session is given an invitation.
    let outside = environment_of(
        host.tree.paths().runtime_root(),
        host.tree.paths().state_root(),
    );
    tokio::task::spawn_blocking(move || {
        no_invitation_is_open_with(outside, "the run inside the worker's session was refused");
    })
    .await
    .expect("the host is asked for an invitation");

    terminal
        .type_line(&format!(
            "set \"KR_SESSION={session_id}\" & \"{}\" pair invite --owner --direct & if errorlevel 1 \
             (echo K^R-control-refused) else (echo K^R-control-accepted)",
            kr_path.display()
        ))
        .await;
    let seen = terminal
        .shown("KR-control-", "the control, with the variable in place")
        .await;
    assert!(
        seen.contains("KR_SESSION is set"),
        "with the variable in place the refusal is its: {seen}"
    );
    drop(terminal);
    let closed = tokio::task::spawn_blocking({
        let runtime_root = host.tree.paths().runtime_root().to_path_buf();
        let state_root = host.tree.paths().state_root().to_path_buf();
        move || {
            std::process::Command::new(kr())
                .args(["--json", "close", &session_id.to_string()])
                .env("KR_RUNTIME_DIR", runtime_root)
                .env("KR_STATE_DIR", state_root)
                .output()
                .expect("kr close runs")
        }
    })
    .await
    .expect("kr close is waited for");
    assert!(
        closed.status.success(),
        "{}",
        String::from_utf8_lossy(&closed.stdout)
    );
}
