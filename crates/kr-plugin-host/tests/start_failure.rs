//! A real plugin host process that cannot start tells the launcher that started it why.
//!
//! The host here is the program itself, run as a plain child by cargo's own path with an empty
//! home and the plain path, and the launcher is this test's `HostReservation` in the role the
//! control daemon has. The case takes the child's own process identity as the one the service
//! manager reported, which is what the launcher compares the connecting process with. No job is
//! registered and no service manager is called.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kr_ipc::endpoint::Listener;
use kr_ipc::framed::split;
use kr_ipc::paths::{Endpoint, EnvironmentPaths, HostPaths, MAX_SOCKET_PATH_LEN};
use kr_ipc::testing::{PrivateTempDir, TempHost};
use kr_plugin_service::launcher::{HostReservation, LaunchError, host_endpoint};
use kr_plugin_service::protocol::{HostProtocol, MAX_FAILURE_REASON_BYTES};
use kr_protocol::frame::StreamKind;
use kr_protocol::ids::EnvironmentId;
use kr_protocol::scalars::Uuid;

/// How a host ended, and when the thread that collects it looked: each time counted from just
/// before the test spawned the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SeenEnd {
    /// How the host ended.
    status: ExitStatus,
    /// The time from just before the test spawned the host to the collector's look that found the
    /// host ended.
    seen_after: Duration,
    /// The time, from the same instant, at which the collector's last look that found the host
    /// still running began; `None` when the first look found it ended.
    alive_until: Option<Duration>,
}

/// A host process, collected as soon as it ends and ended when the case ends, however it ends.
///
/// A host that ended and was not collected stays a zombie that the system still names, which a
/// launcher can authenticate: so a thread of its own collects the child and the case reads the
/// identity at once, before the host has had time to end.
struct Running {
    /// The host's identity as the service manager would have reported it.
    identity: kr_protocol::identity::ProcessStartIdentity,
    /// Set by the collector when it finds the host ended; not set when the case stops the host.
    ended: Arc<Mutex<Option<SeenEnd>>>,
    stop: Arc<AtomicBool>,
    collector: Option<std::thread::JoinHandle<()>>,
    /// Where its home is, kept until the process is gone, and where its standard error is written.
    home: PrivateTempDir,
}

impl Running {
    fn start(arguments: &[String]) -> Self {
        Self::spawn(arguments, false)
    }

    /// A host whose security library cannot start: the variable names the file it runs from.
    fn start_down(arguments: &[String]) -> Self {
        Self::spawn(arguments, true)
    }

    /// Where the host's standard error is written, in its home.
    fn standard_error_file(home: &Path) -> PathBuf {
        home.join("standard-error")
    }

    /// What the host wrote on its standard error.
    fn said(&self) -> String {
        std::fs::read_to_string(Self::standard_error_file(self.home.path()))
            .expect("the host's standard error")
    }

    fn spawn(arguments: &[String], down: bool) -> Self {
        let home = PrivateTempDir::create();
        let program = Path::new(env!("CARGO_BIN_EXE_kr-plugin-host"));
        let mut command = Command::new(program);
        command
            .args(arguments)
            .env_clear()
            .env("HOME", home.path())
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(
                std::fs::File::create(Self::standard_error_file(home.path()))
                    .expect("a file for the host's standard error"),
            );
        if down {
            command.env(
                "KR_TEST_CRYPTO_DOWN",
                std::fs::canonicalize(program).expect("the host's own file"),
            );
        }
        let spawned_at = Instant::now();
        let mut child = command.spawn().expect("the plugin host starts");
        let identity =
            kr_ipc::identity::process_start_identity(child.id()).expect("the host's identity");
        let ended = Arc::new(Mutex::new(None));
        let stop = Arc::new(AtomicBool::new(false));
        let collector = {
            let (ended, stop) = (Arc::clone(&ended), Arc::clone(&stop));
            std::thread::spawn(move || {
                let mut alive_until = None;
                loop {
                    let looked_at = spawned_at.elapsed();
                    match child.try_wait() {
                        Ok(Some(status)) => {
                            let seen_after = spawned_at.elapsed();
                            *ended.lock().expect("the end") = Some(SeenEnd {
                                status,
                                seen_after,
                                alive_until,
                            });
                            return;
                        }
                        Ok(None) => alive_until = Some(looked_at),
                        Err(_) => {}
                    }
                    if stop.load(Ordering::Relaxed) {
                        let _killed = child.kill();
                        let _collected = child.wait();
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            })
        };
        Self {
            identity,
            ended,
            stop,
            collector: Some(collector),
            home,
        }
    }

    fn identity(&self) -> kr_protocol::identity::ProcessStartIdentity {
        self.identity.clone()
    }

    /// How the host ended and when the collector saw it, when it has ended.
    fn seen_end(&self) -> Option<SeenEnd> {
        *self.ended.lock().expect("the end")
    }

    /// How the host ended, when it has.
    fn status(&self) -> Option<ExitStatus> {
        self.seen_end().map(|end| end.status)
    }

    /// How the host ended and when the collector saw it, whenever it does: the caller bounds the
    /// wait.
    async fn ends(&self) -> SeenEnd {
        loop {
            if let Some(end) = self.seen_end() {
                return end;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// How the host ended, waiting for it for at most `limit`.
    async fn ends_within(&self, limit: Duration) -> Option<ExitStatus> {
        let until = tokio::time::Instant::now() + limit;
        loop {
            if let Some(status) = self.status() {
                return Some(status);
            }
            if tokio::time::Instant::now() > until {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(collector) = self.collector.take() {
            let _joined = collector.join();
        }
    }
}

/// One environment on a private tree, and the packages folder a host is told about.
struct Setup {
    environment: EnvironmentPaths,
    /// Declared last: the folders go after everything that works in them.
    tree: TempHost,
}

impl Setup {
    fn new() -> Self {
        let tree = TempHost::create();
        let environment = tree.environment();
        environment.create().expect("the environment's folders");
        Self { environment, tree }
    }

    /// Where the host binds the endpoint workers use.
    fn endpoint(&self) -> Endpoint {
        host_endpoint(&self.environment, &HostProtocol::V3).expect("the host's endpoint")
    }

    fn path(&self) -> PathBuf {
        self.endpoint().as_path().to_path_buf()
    }

    fn arguments(&self, reservation: &HostReservation) -> Vec<String> {
        let packages = self.environment.state_dir().join("packages");
        std::fs::create_dir_all(&packages).expect("a packages folder");
        reservation.arguments(&self.environment, &packages)
    }

    /// What the launcher gives for `host`, which was started for `reservation`, and how the host
    /// ended if it ended before the launcher gave anything.
    ///
    /// A host whose library cannot start connects, writes its failure and keeps the connection
    /// until the launcher closes it, and for at most five seconds after its check fails
    /// (`FAILURE_HANDOFF` in `run.rs`; the five seconds here are a copy of that private constant).
    /// A launcher that refuses the peer or the frame closes the connection without an answer, and
    /// the host then ends at once. A launcher that has not taken the failure within those five
    /// seconds does not hear the host, and a case that claims it is heard fails then.
    ///
    /// When the host ended first the first answer is `None` and the second is `Some`, as soon as
    /// the collector saw the end and not at the end of the launcher's wait. An end seen less than
    /// five seconds after the test started the host is a fault, not a slow runner; a later end does
    /// not show which.
    async fn heard_unless_it_ends(
        &self,
        reservation: HostReservation,
        host: &Running,
    ) -> (Option<Result<(), LaunchError>>, Option<SeenEnd>) {
        let launched = host.identity();
        tokio::select! {
            biased;
            heard = reservation.accept(&self.environment, &launched, Duration::from_secs(20)) => {
                (Some(heard.map(|_| ())), None)
            }
            end = host.ends() => (None, Some(end)),
        }
    }

    /// What the launcher gives when a host started with `arguments` is accepted `delay` after the
    /// host was started.
    async fn heard_after(
        &self,
        reservation: HostReservation,
        arguments: &[String],
        delay: Duration,
    ) -> Result<(), LaunchError> {
        let host = Running::start(arguments);
        tokio::time::sleep(delay).await;
        reservation
            .accept(&self.environment, &host.identity(), Duration::from_secs(20))
            .await
            .map(|_| ())
    }

    /// [`Self::heard_after`] for a reservation and arguments made here.
    async fn heard(&self, delay: Duration) -> Result<(), LaunchError> {
        let reservation =
            HostReservation::open(&self.environment, HostProtocol::V3).expect("a reservation");
        let arguments = self.arguments(&reservation);
        self.heard_after(reservation, &arguments, delay).await
    }
}

/// The arguments with `value` in place of the one after `flag`.
fn with_argument(arguments: &[String], flag: &str, value: &str) -> Vec<String> {
    let mut changed = arguments.to_vec();
    let at = changed
        .iter()
        .position(|argument| argument == flag)
        .expect("the flag is among the arguments");
    changed[at + 1] = value.to_owned();
    changed
}

/// A file at the host's endpoint is named, and the launcher is told so.
#[tokio::test]
async fn a_host_whose_endpoint_has_a_file_on_it_tells_the_launcher_why() {
    let setup = Setup::new();
    let path = setup.path();
    std::fs::write(&path, b"mine").expect("a file at the endpoint");
    let heard = setup
        .heard(Duration::ZERO)
        .await
        .expect_err("a host that cannot start does not report in");
    let LaunchError::HostFailed { reason } = heard else {
        panic!("the host's reason, not {heard:?}");
    };
    assert!(
        reason.starts_with("the plugin host could not listen on ")
            && reason.contains(&path.display().to_string())
            && reason.contains("a file")
            && reason.contains("kr does not remove what it did not make"),
        "{reason}"
    );
    assert_eq!(std::fs::read(&path).expect("the file"), b"mine");
}

/// A live listener at the host's endpoint is named by the process that holds it, and the words do
/// not tell the person to remove anything.
#[tokio::test]
async fn a_host_whose_endpoint_is_held_by_a_live_listener_tells_the_launcher_why() {
    let setup = Setup::new();
    let _held = Listener::bind(&setup.endpoint()).expect("a live listener of this process");
    let heard = setup
        .heard(Duration::ZERO)
        .await
        .expect_err("a host that cannot start does not report in");
    let LaunchError::HostFailed { reason } = heard else {
        panic!("the host's reason, not {heard:?}");
    };
    assert!(
        reason.contains(&format!("process {} started", std::process::id())),
        "{reason}"
    );
    assert!(!reason.contains("remove"), "{reason}");
}

/// The host that fails first is still heard by a launcher that accepts a second and a half late,
/// because it waits for the launcher to close before it ends.
#[tokio::test]
async fn a_failure_is_heard_when_the_launcher_accepts_a_second_late() {
    let setup = Setup::new();
    std::fs::write(setup.path(), b"mine").expect("a file at the endpoint");
    let heard = setup
        .heard(Duration::from_millis(1500))
        .await
        .expect_err("a host that cannot start does not report in");
    let LaunchError::HostFailed { reason } = heard else {
        panic!("the host's reason, not {heard:?}");
    };
    assert!(reason.contains("could not listen on"), "{reason}");
}

/// A step before the endpoint exists says the host could not start, and never says "listen".
#[tokio::test]
async fn a_step_before_the_endpoint_exists_says_it_could_not_start() {
    let setup = Setup::new();
    let reservation =
        HostReservation::open(&setup.environment, HostProtocol::V3).expect("a reservation");
    let blocker = setup.tree.root().join("blocker");
    std::fs::write(&blocker, b"a file where a folder is wanted").expect("a file");
    let arguments = with_argument(
        &setup.arguments(&reservation),
        "--runtime-dir",
        &blocker.join("run").display().to_string(),
    );
    let heard = setup
        .heard_after(reservation, &arguments, Duration::ZERO)
        .await
        .expect_err("a host that cannot start does not report in");
    let LaunchError::HostFailed { reason } = heard else {
        panic!("the host's reason, not {heard:?}");
    };
    assert!(
        reason.starts_with("the plugin host could not start: ") && !reason.contains("listen"),
        "{reason}"
    );
}

/// A host whose launcher's rendezvous path is as long as a socket path can be still sends its
/// whole reason, within the bound.
#[tokio::test]
async fn a_reason_from_the_longest_rendezvous_path_arrives_whole_and_within_its_bound() {
    let root = PrivateTempDir::create();
    let state = PrivateTempDir::create();
    let environment_id = EnvironmentId::new(Uuid::from_bytes([7; 16]));
    let paths_at = |runtime: &Path| {
        let paths = HostPaths::new(runtime, state.path()).expect("paths");
        let environment = paths.environment(environment_id);
        environment.create().expect("the environment's folders");
        environment
    };
    // The rendezvous endpoint's length with no padding, then the padding that makes it exactly the
    // longest a socket path may be.
    let unpadded = {
        let environment = paths_at(root.path());
        let reservation =
            HostReservation::open(&environment, HostProtocol::V3).expect("a reservation");
        reservation.endpoint().as_path().as_os_str().len()
    };
    let padding = MAX_SOCKET_PATH_LEN - unpadded;
    assert!(padding >= 2, "the temporary folder is already too long");
    let padded = root.path().join("p".repeat(padding - 1));
    kr_ipc::paths::create_dir_all_owner_only(&padded).expect("the padded folder");
    let environment = paths_at(&padded);
    let reservation = HostReservation::open(&environment, HostProtocol::V3).expect("a reservation");
    assert_eq!(
        reservation.endpoint().as_path().as_os_str().len(),
        MAX_SOCKET_PATH_LEN
    );
    let endpoint = host_endpoint(&environment, &HostProtocol::V3).expect("the host's endpoint");
    std::fs::write(endpoint.as_path(), b"mine").expect("a file at the endpoint");
    let packages = state.path().join("packages");
    std::fs::create_dir_all(&packages).expect("a packages folder");
    let arguments = reservation.arguments(&environment, &packages);
    let host = Running::start(&arguments);
    let heard = reservation
        .accept(&environment, &host.identity(), Duration::from_secs(20))
        .await
        .expect_err("a host that cannot start does not report in");
    let LaunchError::HostFailed { reason } = heard else {
        panic!("the host's reason, not {heard:?}");
    };
    assert!(reason.len() <= MAX_FAILURE_REASON_BYTES, "{reason}");
    assert!(
        reason.ends_with("if you do not need it, move it away"),
        "{reason}"
    );
}

/// The host holds its endpoint from the bind until the daemon accepts: a daemon that has read the
/// claim and not answered leaves the endpoint taken.
#[tokio::test]
async fn the_endpoint_stays_held_from_the_bind_until_the_daemon_accepts() {
    let setup = Setup::new();
    let rendezvous_path = setup.environment.runtime_dir().join("raw.sock");
    let rendezvous = Endpoint::from_path(&rendezvous_path).expect("a rendezvous endpoint");
    let daemon = Listener::bind(&rendezvous).expect("a raw listener");
    let reservation =
        HostReservation::open(&setup.environment, HostProtocol::V3).expect("a reservation");
    let arguments = with_argument(
        &setup.arguments(&reservation),
        "--rendezvous",
        &rendezvous.as_text(),
    );
    let _host = Running::start(&arguments);
    let (connection, _peer) = tokio::time::timeout(Duration::from_secs(20), daemon.accept())
        .await
        .expect("the host connects")
        .expect("an accepted connection");
    let (mut reader, _writer) = split(connection, StreamKind::Control);
    // The claim is read, within the bound of the accept above, and no answer is given.
    tokio::time::timeout(Duration::from_secs(20), reader.read_payload())
        .await
        .expect("the host sends its claim")
        .expect("the host's claim");
    assert!(
        Listener::bind(&setup.endpoint()).is_err(),
        "a second bind of the host's endpoint is refused while the host holds it"
    );
}

/// A host whose launcher takes its failure and never closes the connection ends by itself.
#[tokio::test]
async fn a_host_waits_for_the_launcher_to_close_and_then_ends_by_itself() {
    let setup = Setup::new();
    std::fs::write(setup.path(), b"mine").expect("a file at the endpoint");
    let rendezvous_path = setup.environment.runtime_dir().join("raw.sock");
    let rendezvous = Endpoint::from_path(&rendezvous_path).expect("a rendezvous endpoint");
    let daemon = Listener::bind(&rendezvous).expect("a raw listener");
    let reservation =
        HostReservation::open(&setup.environment, HostProtocol::V3).expect("a reservation");
    let arguments = with_argument(
        &setup.arguments(&reservation),
        "--rendezvous",
        &rendezvous.as_text(),
    );
    let host = Running::start(&arguments);
    // The connection is accepted and held open: nothing is read from it and nothing is closed.
    let _held = tokio::time::timeout(Duration::from_secs(20), daemon.accept())
        .await
        .expect("the host connects")
        .expect("an accepted connection");
    let status = host
        .ends_within(Duration::from_secs(30))
        .await
        .expect("the host ends by itself");
    assert!(!status.success(), "{status}");
}

/// The connection the host holds to the launcher is the one it connects first: a host with nowhere
/// to report in has bound nothing.
#[tokio::test]
async fn a_host_that_cannot_connect_binds_nothing() {
    let setup = Setup::new();
    let reservation =
        HostReservation::open(&setup.environment, HostProtocol::V3).expect("a reservation");
    let arguments = with_argument(
        &setup.arguments(&reservation),
        "--rendezvous",
        &setup
            .environment
            .runtime_dir()
            .join("absent.sock")
            .display()
            .to_string(),
    );
    let host = Running::start(&arguments);
    let status = host
        .ends_within(Duration::from_secs(30))
        .await
        .expect("the host ends");
    assert!(!status.success(), "{status}");
    assert!(!setup.path().exists(), "the host bound its endpoint");
}

/// What the person is told, for a part of the host that the host starts.
const LIBRARY_SENTENCE: &str = "This copy of KalaReach cannot start its security library, so it did not run and changed nothing. You can start the host again; if this message comes back, get help at reach.kala.to/support.";

/// The line under it.
const LIBRARY_DETAIL: &str = "libsodium could not initialise (sodium_init returned -1)";

/// What the launcher is told when the host's security library cannot start.
const LIBRARY_REASON: &str = "the plugin host could not start: its security library did not start";

/// What a case says when the host ended before the launcher gave anything. The value it fails on
/// gives how the host ended, when the collector saw the end and when it last saw the host running;
/// the five seconds are a copy of the host's `FAILURE_HANDOFF`.
const ENDED_FIRST: &str = "the host ended before the launcher heard it: an end seen less than \
     five seconds (the host's `FAILURE_HANDOFF`) after the test started the host is a fault, not \
     a slow runner; a later end does not show which";

/// A host whose library cannot start is heard at once by the launcher that started it, says why on
/// its standard error, and ends with the library's status.
#[tokio::test]
async fn a_host_whose_library_cannot_start_is_heard_and_stops_with_status_69() {
    let setup = Setup::new();
    let reservation =
        HostReservation::open(&setup.environment, HostProtocol::V3).expect("a reservation");
    let arguments = setup.arguments(&reservation);
    let host = Running::start_down(&arguments);
    let (heard, ended_first) = setup.heard_unless_it_ends(reservation, &host).await;
    assert_eq!(ended_first, None, "{ENDED_FIRST}");
    let Some(Err(LaunchError::HostFailed { reason })) = heard else {
        panic!("the launcher hears the host's reason, not {heard:?}");
    };
    assert_eq!(reason, LIBRARY_REASON);
    let status = host
        .ends_within(Duration::from_secs(30))
        .await
        .expect("the host ends");
    assert_eq!(status.code(), Some(69), "{status}");
    assert_eq!(
        host.said(),
        format!("kr-plugin-host: {LIBRARY_SENTENCE}\nkr-plugin-host: detail: {LIBRARY_DETAIL}\n")
    );
}

/// A host whose library cannot start leaves no endpoint and makes no cache folder, though the
/// launcher is told.
#[tokio::test]
async fn a_host_whose_library_cannot_start_leaves_no_endpoint_and_makes_no_cache_folder() {
    let setup = Setup::new();
    let reservation =
        HostReservation::open(&setup.environment, HostProtocol::V3).expect("a reservation");
    let arguments = setup.arguments(&reservation);
    let host = Running::start_down(&arguments);
    let (heard, ended_first) = setup.heard_unless_it_ends(reservation, &host).await;
    assert_eq!(ended_first, None, "{ENDED_FIRST}");
    assert!(
        matches!(heard, Some(Err(LaunchError::HostFailed { .. }))),
        "the launcher hears a failure, not {heard:?}"
    );
    host.ends_within(Duration::from_secs(30))
        .await
        .expect("the host ends");
    assert!(!setup.path().exists(), "the host left its endpoint");
    // The cache folder is the first thing the host's service makes once its endpoint is bound, and
    // it stays when the host ends; the socket file goes with the listener.
    let cache = setup
        .environment
        .state_dir()
        .join(kr_plugin_host::Options::CACHE_DIRECTORY);
    assert!(!cache.exists(), "the host made its cache folder");
}
