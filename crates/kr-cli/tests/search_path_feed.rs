//! The search path `kr` reports to the control daemon, run the way a person runs it, against a real
//! daemon.
//!
//! The daemon is this test's own: the real `kr-controller` service on a host tree of the test's own,
//! with a supervisor that starts no worker. `kr` is the real binary, copied to the internal disk and
//! run with that tree's directories and a `PATH` of the case's own. `kr setup` and `kr doctor` are
//! given an argument that ends them with a usage failure right after they have sent their report,
//! so neither reaches a service manager or a shell profile. `kr` typed alone runs at a
//! pseudo-terminal of the case's own and is ended once its report has been counted. A relay between
//! `kr` and the daemon counts the reports that pass. The suite runs on Unix: the relay is a Unix
//! socket.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use kr_controller::service::{Controller, ControllerSetup};
use kr_controller::supervision::{LaunchOutcome, WorkerLaunch, WorkerSupervisor};
use kr_crypto::store::{StoreSelection, open_store_in};
use kr_ipc::endpoint::Listener;
use kr_ipc::verify::ControllerIdentity;
use kr_protocol::agent_programs::MAX_SEARCH_PATH_ENTRIES;
use kr_protocol::envelope::ControlFrame;
use kr_protocol::frame::{FrameCodec, StreamKind};
use kr_protocol::ids::BuildId;
use kr_protocol::method::Method;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

mod support;

/// The directories every case's `PATH` ends with, so that nothing `kr` itself looks for is lost.
const SYSTEM: &str = "/usr/bin:/bin";

fn build() -> BuildId {
    BuildId::new("kr-test/0").expect("a build identifier")
}

/// A supervisor that starts nothing. None of these commands needs a worker.
#[derive(Debug)]
struct NoWorkers;

impl WorkerSupervisor for NoWorkers {
    fn start(&self, _launch: &WorkerLaunch) -> LaunchOutcome {
        LaunchOutcome::NotStarted {
            detail: "this test starts no workers".to_owned(),
        }
    }

    fn describe(&self) -> &'static str {
        "a supervisor that starts nothing"
    }
}

/// The first whole frame at the front of `held`: whether it is a request of the report, and how many
/// bytes it takes. None where the bytes hold no whole frame yet.
fn first_frame(held: &[u8]) -> Option<(bool, usize)> {
    let (payload, used) = FrameCodec::new(StreamKind::Control).decode(held).ok()?;
    let a_report = matches!(
        kr_protocol::wire::decode::<ControlFrame>(payload, &StreamKind::Control.cbor_limits()),
        Ok(ControlFrame::Mutation(mutation))
            if mutation.method.method() == Some(Method::HostSearchPathReport)
    );
    Some((a_report, used))
}

/// Takes every whole frame off the front of `held`, the bytes `kr` has sent and the relay has not
/// yet read as frames, and says how many of them are requests of the report. A frame that is
/// not yet whole stays in `held`; a frame that is no request counts for nothing.
fn reports_in(held: &mut Vec<u8>) -> usize {
    let mut reports = 0;
    while let Some((a_report, used)) = first_frame(held) {
        reports += usize::from(a_report);
        held.drain(..used);
    }
    reports
}

/// Carries one connection between `kr` and the daemon in both directions, and counts each request
/// of the report that `kr` sends, read as a whole frame and not as a piece of the stream that holds
/// the report's name.
async fn carry(
    client: tokio::net::UnixStream,
    daemon: &Path,
    reports: Arc<AtomicUsize>,
) -> std::io::Result<()> {
    let server = tokio::net::UnixStream::connect(daemon).await?;
    let (mut from_client, mut to_client) = client.into_split();
    let (mut from_server, mut to_server) = server.into_split();
    let up = tokio::spawn(async move {
        let mut buffer = vec![0_u8; 16 * 1024];
        let mut held = Vec::new();
        loop {
            let read = match from_client.read(&mut buffer).await {
                Ok(0) | Err(_) => break,
                Ok(read) => read,
            };
            held.extend_from_slice(&buffer[..read]);
            reports.fetch_add(reports_in(&mut held), Ordering::SeqCst);
            if to_server.write_all(&buffer[..read]).await.is_err() {
                break;
            }
        }
    });
    let carried = tokio::io::copy(&mut from_server, &mut to_client)
        .await
        .map(|_| ());
    up.abort();
    carried
}

/// Accepts connections on `front` and carries each to `daemon`.
async fn relay(front: tokio::net::UnixListener, daemon: PathBuf, reports: Arc<AtomicUsize>) {
    while let Ok((client, _)) = front.accept().await {
        let (daemon, reports) = (daemon.clone(), Arc::clone(&reports));
        tokio::spawn(async move {
            let _ = carry(client, &daemon, reports).await;
        });
    }
}

/// A host tree, its running daemon and the relay in front of it.
struct Host {
    controller: Arc<Controller>,
    clients: tokio::task::JoinHandle<kr_controller::error::Result<()>>,
    relay: tokio::task::JoinHandle<()>,
    reports: Arc<AtomicUsize>,
    // Declared last: the directory is removed after every field above has let go of its files.
    temp: kr_ipc::testing::TempHost,
}

impl Drop for Host {
    fn drop(&mut self) {
        self.clients.abort();
        self.relay.abort();
    }
}

impl Host {
    async fn start() -> Self {
        use std::os::unix::fs::PermissionsExt as _;

        let temp = kr_ipc::testing::TempHost::create();
        let environment = temp.environment();
        let environment_id = temp.environment_id();
        let secrets = environment.secrets_dir();
        let controller = Controller::start(ControllerSetup {
            paths: environment.clone(),
            environment_id,
            identity: Box::new(move || {
                let store = open_store_in(&secrets).expect("a secret store in the test tree");
                Ok(
                    ControllerIdentity::open(store.store.as_ref(), environment_id, false)
                        .expect("an identity"),
                )
            }),
            secret_store: StoreSelection::File,
            boot_identity: kr_ipc::identity::boot_identity().expect("a boot identity"),
            supervisor: Box::new(NoWorkers),
            worker_program: PathBuf::from("/nonexistent/kr-worker"),
            build_id: build(),
            release: "0".to_owned(),
            shell_packages: None,
            terminal: Box::new(kr_controller::supervision::NoTerminal),
        })
        .await
        .expect("the daemon starts");
        // The daemon listens beside the endpoint `kr` finds, and the relay listens on that one.
        let endpoint = environment.controller_endpoint().expect("an endpoint");
        let served =
            kr_ipc::paths::Endpoint::from_path(endpoint.as_path().with_file_name("daemon.sock"))
                .expect("an endpoint");
        let front = tokio::net::UnixListener::bind(endpoint.as_path()).expect("the relay binds");
        std::fs::set_permissions(endpoint.as_path(), std::fs::Permissions::from_mode(0o600))
            .expect("an owner-only relay");
        let reports = Arc::new(AtomicUsize::new(0));
        let relay = tokio::spawn(relay(
            front,
            served.as_path().to_path_buf(),
            Arc::clone(&reports),
        ));
        let listener = Listener::bind(&served).expect("binds the endpoint");
        let clients = tokio::spawn(Arc::clone(&controller).serve_clients(listener));
        Self {
            temp,
            controller,
            clients,
            relay,
            reports,
        }
    }

    /// `kr` with `path` for its `PATH`, on plain pipes with this tree's directories, from the root
    /// directory.
    fn kr(&self, path: &str, line: &[&str]) -> Output {
        run(&self.temp, path, line)
    }

    /// `kr` typed alone at a terminal of its own, with `path` for its `PATH`, ended once the daemon
    /// has been sent `reports` reports in all, or after a minute.
    async fn kr_typed_alone(&self, path: &str, reports: usize) {
        use std::io::Read as _;

        let terminal = portable_pty::native_pty_system()
            .openpty(portable_pty::PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("opens a terminal");
        let mut command = portable_pty::CommandBuilder::new(support::kr());
        command.env_clear();
        command.env("PATH", path);
        command.env("HOME", self.temp.root());
        command.env("KR_RUNTIME_DIR", self.temp.paths().runtime_root());
        command.env("KR_STATE_DIR", self.temp.paths().state_root());
        command.cwd("/");
        let mut child = terminal.slave.spawn_command(command).expect("starts kr");
        drop(terminal.slave);
        // What the terminal shows is read and dropped, so that `kr` is never held by a full screen.
        let mut screen = terminal.master.try_clone_reader().expect("a reader");
        std::thread::spawn(move || {
            let mut sink = [0_u8; 4096];
            while screen.read(&mut sink).is_ok_and(|read| read > 0) {}
        });
        let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while self.reports() < reports && std::time::Instant::now() < until {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        let _ = child.kill();
        let _ = child.wait();
    }

    /// How many reports the daemon has been sent.
    fn reports(&self) -> usize {
        self.reports.load(Ordering::SeqCst)
    }

    /// The directories the daemon holds, which are the record's where one stands.
    fn directories(&self) -> Vec<PathBuf> {
        self.controller.catalogue().search_path().directories()
    }
}

/// Runs `kr` against the tree of `temp`, with `path` for its `PATH`.
fn run(temp: &kr_ipc::testing::TempHost, path: &str, line: &[&str]) -> Output {
    run_in(
        temp.root(),
        temp.paths().runtime_root(),
        temp.paths().state_root(),
        path,
        line,
    )
}

/// Runs `kr` with `home` for its home and `runtime` and `state` for its two roots, which need not
/// exist, with `path` for its `PATH`.
fn run_in(home: &Path, runtime: &Path, state: &Path, path: &str, line: &[&str]) -> Output {
    Command::new(support::kr())
        .args(line)
        .env_clear()
        .env("PATH", path)
        .env("HOME", home)
        .env("KR_RUNTIME_DIR", runtime)
        .env("KR_STATE_DIR", state)
        .current_dir("/")
        .stdin(Stdio::null())
        .output()
        .expect("kr runs")
}

/// What a run exited with, and what it wrote on standard output and on standard error.
fn said(output: &Output) -> (Option<i32>, String, String) {
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// The `PATH` of one case: two directories of its own, then the system's.
fn path_of(name: &str) -> (String, Vec<PathBuf>) {
    let (one, two) = (format!("/feed/{name}/one"), format!("/feed/{name}/two"));
    let directories = [one.as_str(), two.as_str(), "/usr/bin", "/bin"]
        .iter()
        .map(PathBuf::from)
        .collect();
    (format!("{one}:{two}:{SYSTEM}"), directories)
}

/// Each of `kr setup`, `kr doctor` and a bare `kr` sends the `PATH` of its own environment to the
/// daemon once, at its start: the daemon holds those directories in that order after each, and was
/// sent one report by each.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn each_of_the_three_commands_sends_its_own_search_path_once() {
    let host = Host::start().await;
    let bundle = host.temp.root().join("support.tar");
    let bundle = bundle.to_str().expect("a path that is text");
    // Each line ends in a usage failure that comes right after the report: setup with no terminal
    // and no `--yes` says it needs one, and a content bundle with no terminal and no digest is
    // refused before any host is asked.
    let commands: [(&str, &[&str]); 2] = [
        ("setup", &["setup"]),
        (
            "doctor",
            &["doctor", "--bundle", bundle, "--include-content"],
        ),
    ];
    for (name, line) in commands {
        let (path, directories) = path_of(name);
        let before = host.reports();
        host.kr(&path, line);
        assert_eq!(
            host.reports(),
            before + 1,
            "`kr {}` sends one report",
            line.join(" ")
        );
        assert_eq!(
            host.directories(),
            directories,
            "`kr {}` sends its own `PATH`",
            line.join(" ")
        );
    }
    // `kr` typed alone is `kr new` at a terminal, which only a pseudo-terminal of the case's own
    // can give it.
    let (path, directories) = path_of("alone");
    let before = host.reports();
    host.kr_typed_alone(&path, before + 1).await;
    assert_eq!(
        host.reports(),
        before + 1,
        "`kr` typed alone sends one report"
    );
    assert_eq!(
        host.directories(),
        directories,
        "`kr` typed alone sends its own `PATH`"
    );
}

/// A `kr new` is not `kr` typed alone, and sends no report. A terminal profile's own command is a
/// `kr new` with options, started with no shell, so its search path is poorer than the person's and
/// would replace the record that a `kr` typed at their terminal made.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_kr_new_with_an_option_sends_no_report() {
    let host = Host::start().await;
    let (path, directories) = path_of("profile");
    host.kr(&path, &["new", "--no-fenced-launch"]);
    assert_eq!(host.reports(), 0, "`kr new` with an option sent a report");
    assert_ne!(
        host.directories(),
        directories,
        "`kr new` with an option changed the record"
    );
}

/// A report that cannot be made changes nothing and is not mentioned: a daemon that refuses it
/// keeps the record it held, and a host with no daemon listening has none started and hears of
/// nothing. In both, the command says what it says without any feed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_feed_that_fails_changes_nothing_and_says_nothing() {
    let host = Host::start().await;
    let (path, directories) = path_of("first");
    let said_with_a_feed = said(&host.kr(&path, &["setup"]));
    assert_eq!(host.directories(), directories, "the first report is kept");

    // A report over the bound is refused whole: the record stands, and the command says the same.
    let many = (0..=MAX_SEARCH_PATH_ENTRIES)
        .map(|index| format!("/feed/d{index}"))
        .collect::<Vec<_>>()
        .join(":");
    let said_when_refused = said(&host.kr(&many, &["setup"]));
    assert_eq!(host.reports(), 2, "the refused report was sent");
    assert_eq!(
        host.directories(),
        directories,
        "a refused report changed the record"
    );
    assert_eq!(said_when_refused, said_with_a_feed);

    // A host with no daemon: nothing is started and nothing is said.
    let alone = kr_ipc::testing::TempHost::create();
    let said_alone = said(&run(&alone, &path, &["setup"]));
    assert_eq!(said_alone, said_with_a_feed);
    let endpoint = alone
        .environment()
        .controller_endpoint()
        .expect("an endpoint");
    assert!(
        !endpoint.as_path().exists(),
        "a report started a daemon, or left a socket"
    );
}

/// A `PATH` with no absolute entry is not reported: the daemon would drop every entry and keep an
/// empty record, and every package would read as not found until the next report. The record that
/// stands is kept, and the command says nothing of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_path_with_no_absolute_entry_sends_nothing_and_the_record_stands() {
    let host = Host::start().await;
    let (path, directories) = path_of("kept");
    host.kr(&path, &["setup"]);
    assert_eq!(host.reports(), 1, "the first report was sent");
    assert_eq!(host.directories(), directories, "the first report is kept");

    host.kr("bin:./tools::tools/bin", &["setup"]);
    assert_eq!(
        host.reports(),
        1,
        "a `PATH` with no absolute entry was sent"
    );
    assert_eq!(
        host.directories(),
        directories,
        "a `PATH` with no absolute entry changed the record"
    );
}

/// `kr setup` on a host that was never set up, stopped where it stops for no terminal, leaves the
/// host as it found it: the report finds no recorded identity, so it sends nothing and makes no
/// identity file, no state folder and no runtime folder before `kr setup` reads them.
#[test]
fn a_first_setup_finds_no_identity_and_no_folder_that_the_report_made() {
    let root = kr_ipc::testing::PrivateTempDir::create();
    let (runtime, state) = (root.path().join("r"), root.path().join("s"));
    let (path, _) = path_of("empty");
    let (_, out, err) = said(&run_in(root.path(), &runtime, &state, &path, &["setup"]));
    assert!(
        format!("{out}{err}").contains("needs a terminal"),
        "`kr setup` did not stop where it stops for no terminal: {out}{err}"
    );
    assert!(
        !state.join("environment-id").exists(),
        "the report made the environment's identity"
    );
    assert!(!state.exists(), "the report made the state folder");
    assert!(!runtime.exists(), "the report made the runtime folder");
}
