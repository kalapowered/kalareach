//! The command backends: the worker-owned endpoint an integrated invocation is given before it runs.
//!
//! Section 12 has an opt-in command integration establish the worker-owned backend before the native
//! program starts, preserve the command name and argument vector, and never create a gateway for a
//! program after it started. A native-bridge application such as Claude Code has no protocol for a
//! gateway to stand in front of: what its hooks and its channel need is a registration, published
//! before the application exists, that names the process they must descend from. The shell cannot
//! name that process before it forks, so the invocation's own process names itself.
//!
//! # The order
//!
//! 1. **Establish**, when the root shell asks to resolve an integrated invocation: an endpoint in a
//!    fresh owner-only directory, a credential, and a launch record that says where to connect and
//!    which variables the connector's verified manifest declares. Nothing is reserved and no
//!    registration exists yet. The answer names the registration's path, whose file name says which
//!    flags the integration added, and the installation's launcher. The shell exports the
//!    registration's path alone.
//! 2. **Present**: the shell runs the launcher in the child it forked for the invocation, and the
//!    launcher presents itself, with the credential, the executable and the argument vector.
//! 3. **Admit**: the process the kernel names is the root shell's own child, started after the
//!    establish, with the credential, running the file this backend hashed with the vector it
//!    answered. The launch profile is recorded, the instance registered by its reservation, and the
//!    registration published whole, naming that process. The launcher is told it is admitted.
//! 4. **Commit**, when the launcher says it is going: the backend is committed and says so, and only
//!    then does the launcher set the declared variables and exec the program in place, keeping its
//!    process identity, so the registration names the program before the program runs.
//!
//! A launcher that is refused, runs out of time or cannot reach the endpoint runs the invocation as
//! typed, without the flags and without the registration's variable. The declared variables were
//! never exported, so the program runs in the person's own environment exactly, their own value of
//! a declared variable included. The registration's file name says where the added flags stand in
//! the vector, so what was typed is known from the variable alone, whatever has become of the
//! backend.
//!
//! Every refusal of a presentation passes through one function, which says it in this worker's
//! diagnostics. A presentation whose credential authenticated has the reason kept in the backend's
//! record and told to the launcher in place of its admission; one whose credential did not
//! authenticate, or was not checked, is closed without a word and leaves nothing in the record.
//!
//! # A backend that runs a server
//!
//! A package whose integration declares a backend (an application whose terminal talks to a server
//! of its own) has the worker run that server for the invocation and point the terminal at a
//! gateway the worker serves. The order is the same four steps, with these differences, and only
//! on a Unix host, for a program that is a native executable and a plain launch of the terminal:
//!
//! * the launch record names the address of the gateway's socket, which the launcher writes in
//!   place of the integration's `{gateway}` element, and the launcher presents its environment;
//! * once the launcher says it is going, the worker starts the server (in a group of its own, with
//!   that environment less the launch's two variables), records it as a root of what the session
//!   owns and waits for the record to be on disk, and binds the socket; and only then commits;
//! * the program connects to the socket as the process the launch registered, and the gateway
//!   stands between its WebSocket and the server's standard streams;
//! * the program ending, the server failing, no connection within a bound, or the session closing
//!   ends the server, and what the session recorded below it, through one ending.
//!
//! # What is served
//!
//! One accept loop per backend, one task per accepted connection, at most
//! [`MAX_CONCURRENT_ADMISSIONS`] at once, each ended when the backend is retired. A bridge that
//! connects while a launch is being committed waits for the commit; one that connects to a backend no
//! launch holds is refused. A bridge is authenticated before it can ask whether the process executes
//! what was hashed, so only the program's own bridges decide that.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

use kr_protocol::broker::{
    AgentOwnership, AuthenticationState, BinaryIdentity, IntegrationMode, LaunchProfile,
};
use kr_protocol::identity::ProcessStartIdentity;
use kr_protocol::ids::{ApplicationInstanceId, EnvironmentId, LaunchProfileId, SessionId};
use kr_protocol::root::{CommandBackend, CwdRevision, PromptGeneration};
use kr_protocol::scalars::{Nullable, Uuid};
use kr_protocol::session::{CommandIntegration, EnvironmentVariable};

use crate::broker::Broker;
use crate::broker::attach::{NativeGateway, NativeLaunch, Opening, PresentedLaunch};
use crate::broker::bridge::{BridgeStream, BridgeSurface};
use crate::broker::connectors::{ConnectorSources, InstalledConnector};
use crate::broker::error::{BrokerError, Result};
use crate::broker::framing::Framing;
use crate::broker::image::{ExecutableIdentity, FileIdentity, HashedFiles};
use crate::broker::listener::Registration;
use crate::broker::process::{Credential, ManagedProcess};
use crate::broker::profiles::ForegroundMark;
#[cfg(unix)]
use crate::broker::server::{Retirement, Server};

#[cfg(unix)]
mod gateway_run;

/// The most admissions one backend runs at once.
///
/// A connection beyond them is closed unread: its hook answers `{}` and its report is lost, or its
/// channel fails its handshake, which is what a worker that does not answer already means.
pub const MAX_CONCURRENT_ADMISSIONS: usize = 16;

/// The prefix of a backend's registration file name, which goes on `.<at>.<count>`: where in the
/// answered vector the integration's flags start, and how many there are.
pub const REGISTRATION_PREFIX: &str = "registration";

/// How long a launch the backend admitted has to say it is going.
///
/// The launcher says so as soon as it reads its admission, so anything slower is a launcher that
/// is not going to run the program with the integration.
///
/// On Windows the launcher creates the program before it says so, and the first start of a program
/// the system has not run costs it up to three and a half seconds, because the system scans the
/// file again as its image is first mapped, so it has four seconds.
pub const GOING_DEADLINE: std::time::Duration =
    std::time::Duration::from_secs(if cfg!(windows) { 4 } else { 2 });

/// How long an admission waits for the executable's identity to be read.
///
/// The launcher gives the whole exchange two seconds on Unix and six on Windows; this leaves it
/// room to hear the answer.
///
/// Reading an agent's executable takes up to about four and a half seconds on Windows for a file of
/// 300 MB that the system has not seen: the system scans a fresh executable as it is first opened,
/// at up to ten milliseconds for each megabyte, and the hash follows. The wait there is five, which
/// still leaves the launcher room to hear the answer inside its six.
pub const IDENTITY_WAIT: std::time::Duration =
    std::time::Duration::from_millis(if cfg!(windows) { 5000 } else { 1500 });

/// How long a launcher that was told its launch is committed has to say it has resumed the
/// program, on a platform where it creates the program suspended and starts it only then.
#[cfg(windows)]
pub const RESUME_DEADLINE: std::time::Duration = std::time::Duration::from_secs(4);

/// The file a backend's launch record is published as.
pub const LAUNCH_RECORD_FILE: &str = "launch";

/// How often the committed program is looked at while it runs.
///
/// A socket reaching end of file and the process behind it exiting are two events in either order,
/// and neither is a bound on the other: a terminal can close its connection and go on running for
/// an hour, and a terminal whose connection stays open can exit at once. So the process is watched
/// for as long as it runs rather than for a window after something else happened.
const SUPERVISION_POLL: std::time::Duration = std::time::Duration::from_millis(250);

/// Where one backend is.
#[derive(Clone, Debug)]
pub enum BackendState {
    /// Established, and no launch holds it.
    Unbound,
    /// A launch was admitted and has not said it is going.
    Launching,
    /// A launch is running under it; bridges are admitted against its registration.
    Committed(Arc<Registration>),
    /// It has ended.
    Retired,
}

/// A backend's state and the lock that orders its commit, its confirmation and its retirement.
///
/// The commit (the state, the guard, the supervision) and the confirmation (still committed, then
/// the one line the launcher execs on) each run under the lock, and so does retirement. So a
/// retirement is either before the commit, which then fails; between the two, which withholds the
/// confirmation; or after the confirmation. The successful write of the confirmation is the
/// launch's commitment point: a launcher may still be between reading it and its exec when a later
/// retirement lands, and it then runs the program with the flags and without a backend, as a session
/// that closes a moment after its program started leaves it.
struct Lifecycle {
    state: tokio::sync::watch::Sender<BackendState>,
    lock: Mutex<()>,
}

impl Lifecycle {
    fn new(state: BackendState) -> Self {
        Self {
            state: tokio::sync::watch::channel(state).0,
            lock: Mutex::new(()),
        }
    }

    fn held(&self) -> std::sync::MutexGuard<'_, ()> {
        self.lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Moves a launch in progress to committed and runs `then` under the lock; a backend retired
    /// meanwhile stays retired, and `then` is not run.
    fn commit(&self, registration: Arc<Registration>, then: impl FnOnce()) -> bool {
        let _held = self.held();
        let moved = self.state.send_if_modified(|state| {
            if matches!(state, BackendState::Launching) {
                *state = BackendState::Committed(registration);
                true
            } else {
                false
            }
        });
        if moved {
            then();
        }
        moved
    }

    /// Runs `confirm` under the lock while the backend is still committed, and nothing otherwise.
    fn confirm<T>(&self, confirm: impl FnOnce() -> T) -> Option<T> {
        let _held = self.held();
        // The state is read and let go before `confirm` runs: what keeps retirement out while it
        // does is the lifecycle lock, and nothing else.
        let committed = matches!(*self.state.borrow(), BackendState::Committed(_));
        committed.then(confirm)
    }

    /// Marks the backend retired, under the lock.
    fn retire(&self) {
        let _held = self.held();
        self.state.send_replace(BackendState::Retired);
    }
}

/// The invocation one backend was established for, exactly.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Invocation {
    typed: Vec<String>,
    arguments: Vec<String>,
    added: Vec<String>,
    executable: String,
    cwd: String,
    cwd_revision: CwdRevision,
}

/// One established backend.
struct Backend {
    application_instance_id: ApplicationInstanceId,
    prompt_generation: PromptGeneration,
    invocation: Invocation,
    directory: PathBuf,
    registration: PathBuf,
    /// Set when the backend's line is over while a launch holds it, so a rollback retires it.
    line_over: AtomicBool,
    profile_id: LaunchProfileId,
    gateway: Arc<NativeGateway>,
    credential: Credential,
    root_shell: ProcessStartIdentity,
    established_at: Option<u64>,
    connector: Arc<InstalledConnector>,
    /// The frame of the admissions snapshot the connector came from, which the launch's binding
    /// is decided at.
    frame: Option<kr_protocol::admission::FrameId>,
    lifecycle: Lifecycle,
    identity: tokio::sync::watch::Receiver<Option<std::result::Result<ExecutableIdentity, String>>>,
    /// Why a bridge of this instance was refused for the image its process runs, once one was:
    /// every later bridge is refused too.
    image_refused: Mutex<Option<String>>,
    /// The executables already shown to hold the digest that was hashed, or, on Windows, the one
    /// process shown to have been created from it.
    image_verified: crate::broker::image::VerifiedFiles,
    /// The file the program was read through, opened for readers only and kept until the process
    /// made from it has been shown to be created from it.
    ///
    /// It is opened before the directory and before the hash, and the hash reads through it. While
    /// it is held nothing can rename, delete, write or copy over the file, so the path the
    /// launcher runs is the file that was hashed. It is given up when the verdict is taken.
    #[cfg(windows)]
    held_image: Arc<Mutex<Option<std::fs::File>>>,
    /// The path the invocation was resolved in, held from the drive's root to the directory, which
    /// is what keeps the directory the grant was opened on the directory the program works in.
    ///
    /// It is taken where the directory is opened, and let go of when the backend is retired.
    #[cfg(windows)]
    pinned: Arc<Mutex<Option<crate::windows::pin::Pin>>>,
    /// Why the newest failed launch of this backend did not go: it was refused after its credential
    /// authenticated, or the worker could not carry it through.
    ///
    /// It belongs to the backend and not to an instance: a launch that failed before its program
    /// was shown has no instance, and what a launcher declined survives the launch's rollback. A
    /// later refusal replaces it, including one for a second launcher that came while another
    /// launch held the backend. A launch that fails after its admission at a step that keeps no
    /// reason leaves the record as it was.
    launch_failure: Mutex<Option<String>>,
    /// Set when the backend is retired, so a reading of the executable in progress stops.
    stopped: Arc<AtomicBool>,
    /// Whether the files and the directory of this backend have been removed, held while they are.
    ///
    /// A backend is retired by whichever finds it over first (its program ending, its line ending,
    /// the session closing), and the directory's name is free for another backend once it is gone.
    /// A second retirement that removed the files again could remove the files of the backend that
    /// took the name, so the removal runs once, and a second retirement waits for it.
    removed: Mutex<bool>,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    /// What a backend that runs an application server for its program holds.
    #[cfg(unix)]
    gateway_run: Option<GatewayRun>,
    /// Set when the session is closing: the program's connection may end then, because the
    /// instance is gone, and its server is left for the closure to end once the acceptance of the
    /// close has been delivered.
    #[cfg(unix)]
    closing: AtomicBool,
    /// The operating-system user the session runs as.
    os_user: String,
    /// The directory the shell reported for this invocation, for a connector whose installation
    /// may read files.
    ///
    /// The reading that reads the executable opens it first, off the session's lock, and publishes
    /// the executable's identity only afterwards: an admission waits for that identity, so one that
    /// has it finds the directory opened, or never to be.
    host_directory: Arc<std::sync::OnceLock<kr_transfer::authority::AuthorisedDirectory>>,
    /// The session whose attached views a channel's transitions are delivered to, where one is.
    views: Option<(SessionId, Weak<crate::runtime::SessionRuntime>)>,
    /// What the session's views were last told this backend's instance is.
    ///
    /// Every announcement about the instance is decided while this is held, and made while it is
    /// still held, so the views hear its start, a refusal of its bridges and its end in the order
    /// they were decided, whichever task found each. The session's lock is taken first.
    announced: Mutex<Announced>,
    #[cfg(feature = "testing")]
    confirm_pause: Arc<Mutex<Option<ConfirmPause>>>,
    #[cfg(feature = "testing")]
    commit_pause: Arc<Mutex<Option<ConfirmPause>>>,
    #[cfg(all(feature = "testing", not(windows)))]
    admission_pause: Arc<Mutex<Option<ConfirmPause>>>,
    #[cfg(all(feature = "testing", not(windows)))]
    unpublish_pause: Arc<Mutex<Option<ConfirmPause>>>,
    #[cfg(all(feature = "testing", windows))]
    show_pause: Arc<Mutex<Option<ConfirmPause>>>,
    #[cfg(all(feature = "testing", windows))]
    started_signal: Arc<Mutex<Option<tokio::sync::oneshot::Sender<()>>>>,
}

/// The file name of the socket a program connects to the gateway at, in its backend's directory.
#[cfg(any(unix, windows))]
const GATEWAY_SOCKET: &str = "gw.sock";

/// How long a launcher waits for the answer to the launch it said it is going with, counted from
/// before it writes that it is going. This host counts a window of its own from the moment it reads
/// that line: the launcher's count began earlier and can end first, and a refusal written after
/// that is not read.
#[cfg(unix)]
const COMMIT_WINDOW: std::time::Duration = std::time::Duration::from_secs(2);

/// What is kept back from [`COMMIT_WINDOW`] when a refusal is written: the launcher counts its
/// window from before it writes that it is going, and this host reads that a moment later.
#[cfg(unix)]
const REFUSAL_MARGIN: std::time::Duration = std::time::Duration::from_millis(250);

/// What a backend that runs an application server for its program holds besides a bridge's
/// endpoint: where the program is to connect, how the server is started, and the server once it
/// is.
#[cfg(unix)]
struct GatewayRun {
    /// The socket the program connects to, bound when the launch is committed.
    socket: PathBuf,
    /// The address the launcher writes where the integration has `{gateway}`.
    address: String,
    /// The arguments the server is started with, as the package declares them.
    server_arguments: Vec<String>,
    /// The vector the program is run with: the one the shell was answered, with the address in
    /// place of `{gateway}`.
    expanded: Vec<String>,
    /// The server, from the moment it is started until it is taken out to be ended.
    server: Mutex<Option<Arc<Server>>>,
    /// The tables the gateway interprets the program's and the server's frames with, pinned for
    /// the instance when the launch is admitted.
    tables: Mutex<Option<crate::broker::connectors::NativeTables>>,
    /// The socket, from the moment it is bound until the task that accepts on it takes it.
    listener: Mutex<Option<crate::broker::endpoint::BoundEndpoint>>,
    /// The identity of the socket this backend's bind made, kept where the endpoint's move to the
    /// task that accepts does not take it: retirement removes `socket` only if it is still that
    /// socket, and where no bind succeeded there is none and nothing is removed.
    made: Mutex<Option<crate::broker::endpoint::SocketIdentity>>,
    /// Set when the program's one connection has been admitted: no other is.
    claimed: AtomicBool,
    /// The connection's owner while the program is connected, so a backend that is retired ends it.
    connection: Mutex<Option<Arc<crate::broker::Duplex>>>,
    /// The endings in progress, which a closing session waits for.
    ladders: Mutex<Vec<tokio::task::JoinHandle<Retirement>>>,
    /// How long the program has to connect once the launch is committed.
    connection_deadline: std::time::Duration,
    /// How long the views are given to be told what the program's connection settled when it
    /// ended.
    delivery_bound: std::time::Duration,
    /// What holds the telling of the views until a test lets it go, for this host's own tests.
    #[cfg(feature = "testing")]
    delivery_hold: Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
    broker: Arc<Broker>,
    handle: tokio::runtime::Handle,
    /// What the host has hashed of executables, so the server's is not read again.
    hashed: Arc<HashedFiles>,
}

#[cfg(unix)]
impl GatewayRun {
    /// Plans the gateway of one backend in `directory`, for the vector `answered`, whose added
    /// flags are the `count` elements from `at`.
    #[allow(clippy::too_many_arguments)]
    fn plan(
        directory: &Path,
        server_arguments: &[String],
        answered: &[String],
        at: usize,
        count: usize,
        broker: Arc<Broker>,
        handle: tokio::runtime::Handle,
        hashed: Arc<HashedFiles>,
        connection_deadline: std::time::Duration,
        delivery_bound: std::time::Duration,
        #[cfg(feature = "testing")] delivery_hold: Option<tokio::sync::oneshot::Receiver<()>>,
    ) -> Result<Self> {
        // Its length was judged before the backend's directory was made, with the bridge socket's
        // (`CommandBackends::refuse_a_runtime_directory_with_no_room_for_a_socket`).
        let socket = directory.join(GATEWAY_SOCKET);
        let address = format!("unix://{}", socket.display());
        let mut expanded = answered.to_vec();
        for element in expanded.iter_mut().skip(at).take(count) {
            if element == kr_plugin_sdk::integration::GATEWAY_PLACEHOLDER {
                element.clone_from(&address);
            }
        }
        Ok(Self {
            socket,
            address,
            server_arguments: server_arguments.to_vec(),
            expanded,
            server: Mutex::new(None),
            tables: Mutex::new(None),
            listener: Mutex::new(None),
            made: Mutex::new(None),
            claimed: AtomicBool::new(false),
            connection: Mutex::new(None),
            ladders: Mutex::new(Vec::new()),
            connection_deadline,
            delivery_bound,
            #[cfg(feature = "testing")]
            delivery_hold: Mutex::new(delivery_hold),
            broker,
            handle,
            hashed,
        })
    }
}

/// Whether `path` begins with an interpreter line, which makes the program it runs its interpreter.
#[cfg(unix)]
fn starts_with_interpreter_line(path: &Path) -> bool {
    use std::io::Read as _;
    // Opened without waiting and read only if it is a regular file: this runs with the session
    // held, and a FIFO in the executable's place must not hold it.
    let mut first = [0_u8; 2];
    crate::broker::image::open_without_waiting(path)
        .and_then(|mut file| {
            if !file.metadata()?.is_file() {
                return Ok(false);
            }
            file.read_exact(&mut first).map(|()| &first == b"#!")
        })
        .unwrap_or(false)
}

/// What a backend's instance was last announced as, and what may still be announced about it.
#[derive(Debug, Default)]
struct Announced {
    /// The instance as the views were told, once its program was announced as started.
    summary: Option<kr_protocol::projection::AgentInstanceSummary>,
    /// Why the instance's bridges are refused, where one was, whether or not it was announced yet.
    refusal: Option<String>,
    /// Set once the instance's end is decided, by its program's exit or by its session closing.
    /// Nothing about it is announced afterwards.
    ended: bool,
}

impl Announced {
    /// The program's start, unless its start was announced already or its end came first. A
    /// refusal found before the start goes out with it.
    fn start(
        &mut self,
        mut summary: kr_protocol::projection::AgentInstanceSummary,
    ) -> Option<kr_protocol::projection::AgentInstanceSummary> {
        if self.ended || self.summary.is_some() {
            return None;
        }
        summary.refusal = kr_protocol::scalars::Nullable(self.refusal.clone());
        self.summary = Some(summary.clone());
        Some(summary)
    }

    /// A refusal of the instance's bridges: kept for the start where the start is still to come,
    /// announced once for each new reason where it went, and never after the end.
    fn refuse(&mut self, why: &str) -> Option<kr_protocol::projection::AgentInstanceSummary> {
        let why = bounded_refusal(why);
        if self.ended || self.refusal.as_deref() == Some(why) {
            return None;
        }
        self.refusal = Some(why.to_owned());
        let summary = self.summary.as_mut()?;
        summary.refusal = kr_protocol::scalars::Nullable::some(why.to_owned());
        Some(summary.clone())
    }

    /// The instance's end, once, with the refusal that stood: announced where the start was.
    fn end(
        &mut self,
        at: kr_protocol::scalars::TimestampMs,
    ) -> Option<kr_protocol::projection::AgentInstanceSummary> {
        if self.ended {
            return None;
        }
        self.ended = true;
        let summary = self.summary.as_mut()?;
        summary.ended_at = kr_protocol::scalars::Nullable::some(at);
        summary.refusal = kr_protocol::scalars::Nullable(self.refusal.clone());
        Some(summary.clone())
    }
}

impl std::fmt::Debug for Backend {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Backend")
            .field("application_instance_id", &self.application_instance_id)
            .field("prompt_generation", &self.prompt_generation)
            .field("directory", &self.directory)
            .finish_non_exhaustive()
    }
}

/// What the session asks for when an integrated invocation is resolved.
#[derive(Clone, Debug)]
pub struct EstablishRequest<'a> {
    /// The prompt generation the invocation's line was accepted at.
    pub prompt_generation: PromptGeneration,
    /// The vector the shell resolved, command name first.
    pub typed: &'a [String],
    /// The vector the answer gives the launcher to run: the typed one with the flags added.
    pub arguments: &'a [String],
    /// The flags the integration added: all of the connector's, in order, or none where the
    /// person typed them.
    pub added: &'a [String],
    /// The session's integration entry the resolution came from.
    pub integration: &'a CommandIntegration,
    /// The executable the shell resolved the command name to.
    pub executable: &'a str,
    /// The working directory the invocation runs in.
    pub cwd: &'a str,
    /// The working-directory revision the shell reported.
    pub cwd_revision: CwdRevision,
    /// The session's root shell, whose own child the launcher must be.
    pub root_shell: ProcessStartIdentity,
}

/// The session's command backends.
pub struct CommandBackends {
    broker: Arc<Broker>,
    session_id: SessionId,
    environment_id: EnvironmentId,
    os_user: String,
    runtime_dir: PathBuf,
    /// The session's own root, made fresh at the first establish and removed at close.
    root: Mutex<Option<PathBuf>>,
    sources: Arc<ConnectorSources>,
    launcher: Option<PathBuf>,
    registered_forwarder: Option<PathBuf>,
    handle: tokio::runtime::Handle,
    publishes_credential_file: bool,
    backends: Mutex<Vec<Arc<Backend>>>,
    hashed: Arc<HashedFiles>,
    /// The session whose attached views a channel's transitions are delivered to, where one is.
    ///
    /// Held weakly: the session holds these backends, so a strong hold would keep both alive.
    views: Option<Weak<crate::runtime::SessionRuntime>>,
    /// The session's adoptions, which end with its backends when the session closes.
    #[cfg(unix)]
    adoptions: Option<Arc<crate::broker::adoption::Adoptions>>,
    /// The backends of a closing session whose servers are still to be ended, until the closure
    /// ends them ([`CommandBackends::end_servers`]).
    #[cfg(unix)]
    closing: Mutex<Vec<Arc<Backend>>>,
    /// Where the next committed launch stops before the launcher is told, for this host's own tests.
    #[cfg(feature = "testing")]
    confirm_pause: Arc<Mutex<Option<ConfirmPause>>>,
    /// Where the next launch that says it is going stops before it is committed, for this host's
    /// own tests.
    #[cfg(feature = "testing")]
    commit_pause: Arc<Mutex<Option<ConfirmPause>>>,
    /// Where the next launch stops after its registration is published and before its admission is
    /// written, for this host's own tests.
    #[cfg(all(feature = "testing", not(windows)))]
    admission_pause: Arc<Mutex<Option<ConfirmPause>>>,
    /// Where the next launch whose admission could not be written stops once its instance is given
    /// back, for this host's own tests.
    #[cfg(all(feature = "testing", not(windows)))]
    unpublish_pause: Arc<Mutex<Option<ConfirmPause>>>,
    /// Where the next launch that says it is going stops before its program is shown, for this
    /// host's own tests.
    #[cfg(all(feature = "testing", windows))]
    show_pause: Arc<Mutex<Option<ConfirmPause>>>,
    /// What tells a test that the next launch's launcher has said it started its program, for this
    /// host's own tests.
    #[cfg(all(feature = "testing", windows))]
    started_signal: Arc<Mutex<Option<tokio::sync::oneshot::Sender<()>>>>,
    /// Where the next backend's reading stops before it opens the directory it grants, for this
    /// host's own tests.
    #[cfg(feature = "testing")]
    directory_pause: Mutex<Option<DirectoryPause>>,
    /// How long a program has to connect to its gateway, for this host's own tests.
    #[cfg(feature = "testing")]
    connection_deadline: Mutex<Option<std::time::Duration>>,
    /// How long the views are given to be told what a gateway's ended connection settled, for
    /// this host's own tests.
    #[cfg(feature = "testing")]
    delivery_bound: Mutex<Option<std::time::Duration>>,
    /// What holds the next gateway's telling of the views, for this host's own tests.
    #[cfg(feature = "testing")]
    delivery_hold: Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
    /// Where the next close stops before it retires a backend, for this host's own tests.
    #[cfg(feature = "testing")]
    retire_pause: Mutex<Option<DirectoryPause>>,
    /// Where the next close stops once a backend's instance is ended and before its files are
    /// taken down, for this host's own tests.
    #[cfg(feature = "testing")]
    files_pause: Mutex<Option<DirectoryPause>>,
}

/// The two ends of one armed pause: what says the launch arrived there, and what lets it go on.
#[cfg(feature = "testing")]
type ConfirmPause = (
    tokio::sync::oneshot::Sender<()>,
    tokio::sync::oneshot::Receiver<()>,
);

/// The two ends of one armed pause before a directory is opened, taken on a blocking thread.
#[cfg(feature = "testing")]
type DirectoryPause = (std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>);

/// How long a paused directory open waits to be let go before it goes on by itself.
///
/// A pause no test releases, as when the open is somewhere it holds the test up, ends on its own,
/// so the test fails rather than waits for ever.
#[cfg(feature = "testing")]
const DIRECTORY_PAUSE_LIMIT: std::time::Duration = std::time::Duration::from_secs(5);

impl std::fmt::Debug for CommandBackends {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CommandBackends")
            .field("runtime_dir", &self.runtime_dir)
            .field("launcher", &self.launcher)
            .finish_non_exhaustive()
    }
}

/// Where one session's command backends live and what they launch through.
#[derive(Clone, Debug)]
pub struct CommandBackendsConfig {
    /// The session.
    pub session_id: SessionId,
    /// The environment the session runs in.
    pub environment_id: EnvironmentId,
    /// The operating-system user the session runs as.
    pub os_user: String,
    /// The directory the session's own root is made in, fresh, at the first establish.
    pub runtime_dir: PathBuf,
    /// The connectors the installation handed over.
    pub sources: Arc<ConnectorSources>,
    /// The installation's `kr-hook`, which the shell runs an integrated invocation through.
    pub launcher: Option<PathBuf>,
    /// The forwarder a package writes the path of where it registers it, by the path an update of
    /// the installation keeps naming the current one: the path the control daemon writes into a
    /// session's flags and into the registration files it installs. It is the same file as the
    /// launcher where nothing has been updated since this worker started.
    pub registered_forwarder: Option<PathBuf>,
}

impl CommandBackends {
    /// Builds the session's command backends.
    #[must_use]
    pub fn new(
        broker: Arc<Broker>,
        config: CommandBackendsConfig,
        handle: tokio::runtime::Handle,
    ) -> Self {
        // The kernel's record of a start is checked the first time it is used, and the check
        // creates a process. Making it here keeps that off the session's lock at the first
        // establish; a failed check is read again there and refuses the route by name.
        #[cfg(windows)]
        let _ = crate::windows::lineage::start_clock();
        Self {
            broker,
            session_id: config.session_id,
            environment_id: config.environment_id,
            os_user: config.os_user,
            runtime_dir: config.runtime_dir,
            root: Mutex::new(None),
            sources: config.sources,
            launcher: config.launcher,
            registered_forwarder: config.registered_forwarder,
            handle,
            publishes_credential_file: ManagedProcess::publishes_credential_file(),
            backends: Mutex::new(Vec::new()),
            hashed: Arc::new(HashedFiles::default()),
            views: None,
            #[cfg(unix)]
            adoptions: None,
            #[cfg(unix)]
            closing: Mutex::new(Vec::new()),
            #[cfg(feature = "testing")]
            confirm_pause: Arc::new(Mutex::new(None)),
            #[cfg(feature = "testing")]
            commit_pause: Arc::new(Mutex::new(None)),
            #[cfg(all(feature = "testing", not(windows)))]
            admission_pause: Arc::new(Mutex::new(None)),
            #[cfg(all(feature = "testing", not(windows)))]
            unpublish_pause: Arc::new(Mutex::new(None)),
            #[cfg(all(feature = "testing", windows))]
            show_pause: Arc::new(Mutex::new(None)),
            #[cfg(all(feature = "testing", windows))]
            started_signal: Arc::new(Mutex::new(None)),
            #[cfg(feature = "testing")]
            directory_pause: Mutex::new(None),
            #[cfg(feature = "testing")]
            connection_deadline: Mutex::new(None),
            #[cfg(feature = "testing")]
            delivery_bound: Mutex::new(None),
            #[cfg(feature = "testing")]
            delivery_hold: Mutex::new(None),
            #[cfg(feature = "testing")]
            retire_pause: Mutex::new(None),
            #[cfg(feature = "testing")]
            files_pause: Mutex::new(None),
        }
    }

    /// Sets how long a program has to connect to its gateway once its launch is committed, for
    /// this host's own tests. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    pub fn connect_within(&self, deadline: std::time::Duration) {
        *self
            .connection_deadline
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(deadline);
    }

    /// Sets how long the session's views are given to be told what the next gateway's connection
    /// settled when it ended, for this host's own tests. It is compiled away in every shipped
    /// build.
    #[cfg(feature = "testing")]
    pub fn deliver_within(&self, bound: std::time::Duration) {
        *self
            .delivery_bound
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(bound);
    }

    /// Holds the telling of the session's views, for the next gateway these backends plan, until
    /// the returned end is used or dropped, for this host's own tests. With a bound shorter than
    /// the hold the telling cannot finish in time, which is the case the views are then told to
    /// resynchronise for. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    pub fn hold_delivery(&self) -> tokio::sync::oneshot::Sender<()> {
        let (release, hold) = tokio::sync::oneshot::channel();
        *self
            .delivery_hold
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(hold);
        release
    }

    /// How long the session's views are given to be told what a gateway's connection settled when
    /// it ended.
    #[cfg(unix)]
    fn delivery_bound(&self) -> std::time::Duration {
        #[cfg(feature = "testing")]
        if let Some(bound) = *self
            .delivery_bound
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
        {
            return bound;
        }
        gateway_run::DELIVERY_BOUND
    }

    /// How long a program has to connect to its gateway once its launch is committed.
    #[cfg(unix)]
    fn connection_deadline(&self) -> std::time::Duration {
        #[cfg(feature = "testing")]
        if let Some(deadline) = *self
            .connection_deadline
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
        {
            return deadline;
        }
        gateway_run::CONNECTION_DEADLINE
    }

    /// Delivers the transitions of every channel these backends serve to the session's attached
    /// views.
    #[must_use]
    pub fn with_views(mut self, runtime: Weak<crate::runtime::SessionRuntime>) -> Self {
        self.views = Some(runtime);
        self
    }

    /// Ends the session's adoptions with its backends when the session closes.
    #[cfg(unix)]
    #[must_use]
    pub fn with_adoptions(mut self, adoptions: Arc<crate::broker::adoption::Adoptions>) -> Self {
        self.adoptions = Some(adoptions);
        self
    }

    /// Stops the next launch that says it is going after it is committed and before the launcher is
    /// told, for this host's own tests: the backend is committed while its process still runs the
    /// launcher.
    ///
    /// Returns the end that says the launch has arrived there and the end that lets it go on. It is
    /// compiled away in every shipped build.
    #[cfg(feature = "testing")]
    pub fn pause_before_confirming(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (arrived, watch) = tokio::sync::oneshot::channel();
        let (release, go) = tokio::sync::oneshot::channel();
        *self
            .confirm_pause
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((arrived, go));
        (watch, release)
    }

    /// Stops the next launch that says it is going before its program is shown, for this host's own
    /// tests: the launcher has created its program and named it, and nothing of this host has looked
    /// at it yet.
    ///
    /// Returns the end that says the launch has arrived there and the end that lets it go on. It is
    /// compiled away in every shipped build.
    #[cfg(all(feature = "testing", windows))]
    pub fn pause_before_showing(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (arrived, watch) = tokio::sync::oneshot::channel();
        let (release, go) = tokio::sync::oneshot::channel();
        *self
            .show_pause
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((arrived, go));
        (watch, release)
    }

    /// Tells a test when the next launch's launcher has said it started its program, for this
    /// host's own tests: the launch is then complete, and a launcher that is ended after this
    /// leaves the program it started running.
    ///
    /// Returns the end that is sent to when the launcher's word has been read. It is compiled away
    /// in every shipped build.
    #[cfg(all(feature = "testing", windows))]
    pub fn notify_when_started(&self) -> tokio::sync::oneshot::Receiver<()> {
        let (told, watch) = tokio::sync::oneshot::channel();
        *self
            .started_signal
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(told);
        watch
    }

    /// Stops the next backend's reading before it opens the directory its launch is granted, for
    /// this host's own tests: an open that takes its time.
    ///
    /// Returns the end that says the reading has arrived there and the end that lets it go on;
    /// unreleased, it goes on by itself after `DIRECTORY_PAUSE_LIMIT`. It is compiled away in
    /// every shipped build.
    #[cfg(feature = "testing")]
    pub fn pause_before_opening_the_directory(
        &self,
    ) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (arrived, watch) = std::sync::mpsc::channel();
        let (release, go) = std::sync::mpsc::channel();
        *self
            .directory_pause
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((arrived, go));
        (watch, release)
    }

    /// Stops the next launch that says it is going before it is committed, for this host's own
    /// tests: the backend is still being launched while it waits.
    ///
    /// Returns the end that says the launch has arrived there and the end that lets it go on. It
    /// is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    pub fn pause_before_committing(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (arrived, watch) = tokio::sync::oneshot::channel();
        let (release, go) = tokio::sync::oneshot::channel();
        *self
            .commit_pause
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((arrived, go));
        (watch, release)
    }

    /// Stops the next launch after its registration is published and before its admission is
    /// written, for this host's own tests: the launcher can be ended while the backend waits.
    ///
    /// Returns the end that says the launch has arrived there and the end that lets it go on. It
    /// is compiled away in every shipped build.
    #[cfg(all(feature = "testing", not(windows)))]
    pub fn pause_before_admitting(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (arrived, watch) = tokio::sync::oneshot::channel();
        let (release, go) = tokio::sync::oneshot::channel();
        *self
            .admission_pause
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((arrived, go));
        (watch, release)
    }

    /// Stops the next launch whose admission could not be written once its instance and binding are
    /// given back and before its registration is taken down, for this host's own tests: what is
    /// true then is what a reader of the registration sees while a launch is half taken back.
    ///
    /// Returns the end that says the launch has arrived there and the end that lets it go on. It
    /// is compiled away in every shipped build.
    #[cfg(all(feature = "testing", not(windows)))]
    pub fn pause_before_unpublishing(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (arrived, watch) = tokio::sync::oneshot::channel();
        let (release, go) = tokio::sync::oneshot::channel();
        *self
            .unpublish_pause
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((arrived, go));
        (watch, release)
    }

    /// Stops the next close once its first backend's instance is ended and before the backend's
    /// files are taken down, for this host's own tests: what is true then is what a reader of the
    /// registration sees while a close is half done.
    ///
    /// Returns the end that says the close has arrived there and the end that lets it go on. It is
    /// compiled away in every shipped build.
    #[cfg(feature = "testing")]
    pub fn pause_before_removing_files(
        &self,
    ) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (arrived, watch) = std::sync::mpsc::channel();
        let (release, go) = std::sync::mpsc::channel();
        *self
            .files_pause
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((arrived, go));
        (watch, release)
    }

    /// Stops the next close before it retires its first backend, for this host's own tests: a
    /// launch can then commit between the close starting and the retirement.
    ///
    /// Returns the end that says the close has arrived there and the end that lets it go on, which
    /// it also does once the test drops that end. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    pub fn pause_before_retiring(
        &self,
    ) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (arrived, watch) = std::sync::mpsc::channel();
        let (release, go) = std::sync::mpsc::channel();
        *self
            .retire_pause
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((arrived, go));
        (watch, release)
    }

    /// Answers establish as a platform that cannot publish a credential file would, for this host's
    /// own tests of that gate on a platform that can. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    #[must_use]
    pub const fn as_if_without_credential_files(mut self) -> Self {
        self.publishes_credential_file = false;
        self
    }

    /// Returns the connectors this session's backends are established from.
    #[must_use]
    pub const fn sources(&self) -> &Arc<ConnectorSources> {
        &self.sources
    }

    /// Establishes the backend one integrated invocation runs behind, or says why none can be.
    ///
    /// # Errors
    ///
    /// Returns the reason no backend is established; the invocation then runs as typed.
    pub fn establish(
        &self,
        request: &EstablishRequest<'_>,
    ) -> std::result::Result<CommandBackend, String> {
        // Everything that can refuse without creating anything is asked first.
        if !self.publishes_credential_file {
            return Err(
                "this platform cannot prove a file is closed to other accounts, so no backend's \
                 credential can be published"
                    .to_owned(),
            );
        }
        let command = request
            .typed
            .first()
            .ok_or_else(|| "the invocation names no command".to_owned())?;
        let (connector, frame) = self
            .sources
            .for_command_at(command)
            .ok_or_else(|| format!("no installed connector integrates {command:?}"))?;
        let declared = connector
            .integration()
            .ok_or_else(|| format!("no installed connector integrates {command:?}"))?;
        // The session was created with one package's integration, and only that package's may
        // launch under it: another that came to integrate the command since, whatever it declares,
        // is one whose integration the configuration never turned on for this session.
        if connector.plugin_id() != request.integration.plugin_id {
            return Err(format!(
                "{command:?} is integrated here by {}, and this session was created with the \
                 integration of {}",
                connector.plugin_id(),
                request.integration.plugin_id
            ));
        }
        // What the package declares is written with the forwarder's path where it names the
        // forwarder, as the daemon wrote it into the session's flags: the two have to be the same
        // text, byte for byte, and a package that names a forwarder this worker cannot name is one
        // whose flags this worker cannot compare.
        let declared_flags = kr_plugin_sdk::forwarder::expand_flags(
            &declared.flags,
            self.registered_forwarder.as_deref(),
        )
        .map_err(|error| {
            format!("the flags the installed connector declares cannot be written: {error}")
        })?;
        if declared_flags != request.integration.flags {
            return Err(format!(
                "the flags this session integrates {command:?} with are not the ones its installed \
                 connector declares"
            ));
        }
        // An application may look for a program started by a bare name in its own working directory
        // before its search path (Qoder CLI does on Windows), so flags that name the forwarder by
        // its own name would run a program planted there. The packages written before the
        // placeholder do. This refusal goes with the bare-name forms the native bridge executor
        // still reads, once no catalogue holds such a package.
        if cfg!(windows) && kr_plugin_sdk::forwarder::names_the_forwarder_itself(&declared.flags) {
            return Err(format!(
                "the flags the installed connector declares name the forwarder by its own name, \
                 which an application may look for in its working directory before its search \
                 path, so {command:?} runs as typed until the package names the forwarder by the \
                 placeholder"
            ));
        }
        // The flags are whole argument elements in a fixed order, so they are added as one run or,
        // where the person typed them, not at all: a value is never added without its flag.
        if !request.added.is_empty() && request.added != declared_flags.as_slice() {
            return Err(format!(
                "the answer adds only some of the flags {command:?} is integrated with, and they are \
                 added whole or not at all"
            ));
        }
        let launcher = self.launcher()?;
        check_executable(request.executable)?;
        // The command name matched the package; where the shell found it has to as well, so a
        // match rule that names its application's directory is held to it.
        if !connector.recognises(command, request.executable) {
            return Err(format!(
                "none of {}'s match rules recognises {command:?} where the shell found it, {}",
                connector.plugin_id(),
                request.executable
            ));
        }
        let added_at =
            added_run(request.typed, request.arguments, request.added).ok_or_else(|| {
                "the answered vector is not the typed one with the added flags as one run"
                    .to_owned()
            })?;
        // An integration that starts a backend serves a plain launch of the terminal and nothing
        // else: the server is started with the arguments the package declares, so an option typed
        // for the terminal, or a word that is another subcommand's name, would not reach it. The
        // refusal names what was typed, and the invocation runs as typed.
        if let Some(backend) = declared.backend.as_ref() {
            if let Some(why) = backend.refuses(request.typed) {
                return Err(format!("{why}, so this invocation runs as typed"));
            }
            self.check_gateway_route(request, connector.plugin_id())?;
        }

        // The last of what can refuse before anything is made: where the backend's sockets would be
        // is known from the runtime directory alone.
        #[cfg(unix)]
        self.refuse_a_runtime_directory_with_no_room_for_a_socket()?;

        let invocation = Invocation {
            typed: request.typed.to_vec(),
            arguments: request.arguments.to_vec(),
            added: request.added.to_vec(),
            executable: request.executable.to_owned(),
            cwd: request.cwd.to_owned(),
            cwd_revision: request.cwd_revision,
        };
        let mut backends = self
            .backends
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // A resolve for a later line says every earlier line is over.
        end_lines(&mut backends, |generation| {
            generation < request.prompt_generation
        });
        // One backend per line. A retry of the same invocation is answered with the backend it was
        // given; anything else in the line runs as typed.
        if let Some(existing) = backends
            .iter()
            .find(|backend| backend.prompt_generation == request.prompt_generation)
        {
            if existing.is_unbound() && existing.invocation == invocation {
                return Ok(self.answer(existing, request.prompt_generation, &launcher));
            }
            return Err(
                "this line already has a backend, and one line runs one integrated invocation"
                    .to_owned(),
            );
        }
        let backend = self
            .create(request, invocation, added_at, connector, frame, &launcher)
            .map_err(|error| error.to_string())?;
        let answer = self.answer(&backend, request.prompt_generation, &launcher);
        backends.push(backend);
        Ok(answer)
    }

    /// Retires the backends of lines that are over.
    ///
    /// A finished command block says its line is over; a backend no launch took for it, or for an
    /// earlier line, is retired. A backend a launch is running under ends with its program.
    pub fn line_ended(&self, prompt_generation: PromptGeneration) {
        let mut backends = self
            .backends
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        end_lines(&mut backends, |generation| generation <= prompt_generation);
    }

    /// Retires every backend, because the session is closing, removes the session's root, and
    /// returns the ends the session is to announce.
    ///
    /// No program is stopped here: the session's own closure owns the programs, and the servers
    /// that backends run are ended by it after the acceptance of the close has been delivered
    /// (`CommandBackends::end_servers`), since the requester may be a command that a server
    /// started. What ends here is each committed launch's instance, with its grant, since the
    /// session is ending its program, and every instance the session adopted. It is called with
    /// the session's lock held, so nothing here takes it: the session announces what this returns.
    /// A launcher that looks now finds nothing to present to, and runs what was typed.
    #[must_use]
    pub fn close(&self) -> Vec<kr_protocol::projection::AgentInstanceSummary> {
        let backends = std::mem::take(
            &mut *self
                .backends
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        let mut ended = Vec::new();
        for backend in backends {
            #[cfg(feature = "testing")]
            {
                let armed = self
                    .retire_pause
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take();
                if let Some((arrived, go)) = armed {
                    let _ = arrived.send(());
                    let _ = go.recv();
                }
            }
            // Marked first: the instance goes next, and what that does to the program's connection
            // is not a reason to end its server before the acceptance of the close is delivered.
            #[cfg(unix)]
            backend.closing.store(true, Ordering::SeqCst);
            // Retired next, under its lifecycle lock, so no launch commits under it afterwards;
            // then whatever instance it registered is ended, whichever state the launch had
            // reached: a committed one is the session's to end, and one a launch still holds is
            // given back by that launch's guard, for which an ended instance is nothing to undo;
            // and only then its files go, so that whoever finds the registration gone finds
            // nothing of the launch held.
            backend.fence();
            ended.extend(backend.end_at_close(&self.broker));
            #[cfg(feature = "testing")]
            {
                let armed = self
                    .files_pause
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take();
                if let Some((arrived, go)) = armed {
                    let _ = arrived.send(());
                    let _ = go.recv();
                }
            }
            backend.remove_files();
            #[cfg(unix)]
            if backend.gateway_run.is_some() {
                self.closing
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(backend);
            }
        }
        #[cfg(unix)]
        if let Some(adoptions) = self.adoptions.as_ref() {
            ended.extend(adoptions.close());
        }
        let root = self
            .root
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(root) = root {
            let _ = std::fs::remove_dir_all(root);
        }
        ended
    }

    /// Ends the servers the backends of a closing session run, and what the session recorded below
    /// them. What survived is in the session's record of its processes, which the closure's
    /// receipt reads.
    ///
    /// The session's closure calls this after the acceptance of the close has been delivered, and
    /// beside its own request to stop the processes it owns, so that a server ends gently, with
    /// the end of its input, before anything is forced. `begun` is when that stop began: nothing
    /// is forced before five seconds after it.
    #[cfg(unix)]
    pub async fn end_servers(&self, begun: tokio::time::Instant) {
        let closing = std::mem::take(
            &mut *self
                .closing
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        for backend in &closing {
            backend.end_gateway_since(begun);
        }
        for backend in &closing {
            backend.endings().await;
        }
    }

    /// Returns the session's root, once the first establish has made it.
    #[must_use]
    pub fn root(&self) -> Option<PathBuf> {
        self.root
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Returns the session's root, making it fresh the first time: a new name in the runtime
    /// directory, so no two sessions share one whatever their identifiers.
    fn session_root(&self) -> Result<PathBuf> {
        let mut root = self
            .root
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(root) = root.as_ref() {
            return Ok(root.clone());
        }
        let made = new_private_directory(&self.runtime_dir, SESSION_ROOT_PREFIX)?;
        *root = Some(made.clone());
        Ok(made)
    }

    /// Returns the state of the backend established for one instance, where one is.
    #[must_use]
    pub fn state_of(&self, application_instance_id: ApplicationInstanceId) -> Option<BackendState> {
        self.backends
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .find(|backend| backend.application_instance_id == application_instance_id)
            .map(|backend| backend.lifecycle.state.borrow().clone())
    }

    /// Returns why the newest failed launch of one line's backend did not go (refused after its
    /// credential authenticated, or not carried through by the worker), or nothing when no launch
    /// failed.
    ///
    /// It belongs to the backend and not to an instance: a launch that failed before its program was
    /// shown has no instance, and what a launcher declined or what the worker refused is kept here
    /// after the launch is given back. A later refusal replaces it, including one for a second
    /// launcher that came while another launch held the backend. A launch that fails after its
    /// admission at a step that keeps no reason leaves the record as it was.
    #[must_use]
    pub fn launch_failure_of(&self, prompt_generation: PromptGeneration) -> Option<String> {
        self.backends
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .find(|backend| backend.prompt_generation == prompt_generation)
            .and_then(|backend| {
                backend
                    .launch_failure
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone()
            })
    }

    /// Refuses a runtime directory with no room for the sockets a backend binds below it.
    ///
    /// A socket's address is a path, and a platform bounds it ([`kr_ipc::paths::MAX_SOCKET_PATH_LEN`]).
    /// A backend's sockets are three levels below the runtime directory: the session's root, the
    /// backend's own directory, and the socket's file name. How long the runtime directory is
    /// depends on where the host keeps its runtime files: a Mac's default is the system's per-user
    /// temporary directory, which is the same length for every user, but the directory a person
    /// names (`KR_RUNTIME_DIR`) is theirs, and on Linux the default is below the home directory
    /// where no runtime directory is set. So the longest of the two sockets this host binds (the
    /// launch's bridge socket and a gateway's) is measured against the limit before anything is made,
    /// and a directory that leaves no room is refused by name, once, here, rather than by a failed
    /// bind after the directories exist.
    #[cfg(unix)]
    fn refuse_a_runtime_directory_with_no_room_for_a_socket(
        &self,
    ) -> std::result::Result<(), String> {
        // Built with the joins that make the real paths, so a runtime directory that ends in a
        // separator is measured as the bind will see it.
        let digits = "0".repeat(NAME_DIGITS);
        let backend_directory = self
            .runtime_dir
            .join(format!("{SESSION_ROOT_PREFIX}{digits}"))
            .join(&digits);
        let longest = [
            crate::broker::listener::longest_launch_socket_name(),
            GATEWAY_SOCKET.to_owned(),
        ]
        .iter()
        .map(|name| backend_directory.join(name).as_os_str().len())
        .max()
        .unwrap_or_default();
        let runtime = self.runtime_dir.as_os_str().len();
        let limit = kr_ipc::paths::MAX_SOCKET_PATH_LEN;
        if longest > limit {
            return Err(format!(
                "the runtime directory {} is {runtime} bytes, so a backend's longest socket path \
                 below it would be {longest} bytes, and a socket's path is at most {limit} on this \
                 platform; a shorter runtime directory ({}) leaves room",
                self.runtime_dir.display(),
                kr_ipc::paths::RUNTIME_DIR_VARIABLE
            ));
        }
        Ok(())
    }

    /// Refuses a runtime directory with no room for the gateway's socket below it.
    ///
    /// Only the gateway's socket is measured, and only for an integration that declares a backend,
    /// because that is the one socket here that is bound as a socket: a launch's bridge is a pipe on
    /// Windows, with a bound of its own. The path is built with the joins that make the real one, so
    /// a runtime directory that ends in a separator is measured as the bind will see it, and a
    /// path that is not text is refused by name.
    #[cfg(windows)]
    fn refuse_a_runtime_directory_with_no_room_for_the_gateway_socket(
        &self,
    ) -> std::result::Result<(), String> {
        let digits = "0".repeat(NAME_DIGITS);
        let socket = self
            .runtime_dir
            .join(format!("{SESSION_ROOT_PREFIX}{digits}"))
            .join(&digits)
            .join(GATEWAY_SOCKET);
        crate::broker::endpoint::require_room_for_a_socket_path(
            &socket,
            crate::broker::endpoint::WINDOWS_SOCKET_PATH_LIMIT,
        )
        .map_err(|refusal| refusal.to_string())
    }

    /// Says why a launch of a program that has a server cannot be served by a gateway on this
    /// host, where it cannot.
    #[cfg(unix)]
    fn check_gateway_route(
        &self,
        request: &EstablishRequest<'_>,
        plugin: kr_protocol::ids::PluginId,
    ) -> std::result::Result<(), String> {
        if starts_with_interpreter_line(Path::new(request.executable)) {
            return Err(format!(
                "{} is a script, and the program it runs is its interpreter, so it gets no gateway \
                 and this invocation runs as typed",
                request.executable
            ));
        }
        if self.views.is_none() {
            return Err(format!(
                "{plugin} declares a backend, and this session keeps no record of its processes \
                 to hold the server in, so this invocation runs as typed"
            ));
        }
        Ok(())
    }

    /// Says why a launch of a program that has a server cannot be served by a gateway on this
    /// host: none is run on this platform.
    #[cfg(not(unix))]
    fn check_gateway_route(
        &self,
        _request: &EstablishRequest<'_>,
        plugin: kr_protocol::ids::PluginId,
    ) -> std::result::Result<(), String> {
        // A gateway's socket is a Unix-domain socket, and one is served only where the kernel
        // names the process that connects to it and where the socket's path fits. Both are judged
        // here, before anything is made or committed, so an invocation that cannot be served runs
        // as typed and is not told of a gateway it would then fail to reach.
        #[cfg(windows)]
        {
            crate::windows::uds::gateway_socket_names_its_peers()
                .and_then(|()| {
                    self.refuse_a_runtime_directory_with_no_room_for_the_gateway_socket()
                })
                .map_err(|why| format!("{why}, so this invocation runs as typed"))?;
        }
        Err(format!(
            "{plugin} declares a backend, and this platform runs none, so this invocation runs as \
             typed"
        ))
    }

    fn launcher(&self) -> std::result::Result<PathBuf, String> {
        let launcher = self
            .launcher
            .clone()
            .ok_or_else(|| "this installation has no launcher".to_owned())?;
        if !launcher.is_absolute() {
            return Err(format!(
                "the launcher {} is not an absolute path",
                launcher.display()
            ));
        }
        if !runnable(&launcher) {
            return Err(format!(
                "the launcher {} is not a file this account may execute",
                launcher.display()
            ));
        }
        Ok(launcher)
    }

    /// The answer the shell runs an established invocation from: the registration's path, which is
    /// the one variable the shell exports.
    ///
    /// The variables the connector's verified manifest declares are in the launch record, and the
    /// launcher sets them once the launch is committed. A shell that exported them would replace the
    /// person's own value of the same name before the launcher knew whether the launch would run,
    /// and an invocation that then runs as typed could not have it back.
    fn answer(
        &self,
        backend: &Backend,
        prompt_generation: PromptGeneration,
        launcher: &Path,
    ) -> CommandBackend {
        CommandBackend {
            session_id: self.session_id,
            prompt_generation,
            environment: vec![EnvironmentVariable {
                name: "KR_REGISTRATION".to_owned(),
                value: backend.registration.display().to_string(),
            }],
            launcher: launcher.display().to_string(),
        }
    }

    /// Makes one backend: its directory, endpoint, credential, launch record and tasks.
    fn create(
        &self,
        request: &EstablishRequest<'_>,
        invocation: Invocation,
        added_at: usize,
        connector: Arc<InstalledConnector>,
        frame: Option<kr_protocol::admission::FrameId>,
        launcher: &Path,
    ) -> Result<Arc<Backend>> {
        let _entered = self.handle.enter();
        // Asked before anything is made: a platform that cannot place a start on a clock that only
        // moves forward has no launch it could tell from one that began earlier, and says why.
        let established_at =
            forward_now().map_err(|detail| BrokerError::UnsupportedCapability {
                detail: format!(
                    "the kernel's record of when a process started cannot be used: {detail}"
                ),
            })?;
        let application_instance_id =
            ApplicationInstanceId::new(Uuid::from_bytes(*kr_ipc::new_uuid().as_bytes()));
        // A socket path has a small fixed bound, so the backend's directory has a short name of its
        // own rather than the instance's identifier; it is fresh, and taken new.
        let directory = new_private_directory(&self.session_root()?, "")?;
        let registration = directory.join(registration_name(added_at, invocation.added.len()));
        let profile_id = crate::broker::profiles::new_profile_id(kr_ipc::now_ms())?;
        let launch = NativeLaunch {
            profile_id: profile_id.clone(),
            expected_process: None,
            application_instance_id,
            plugin_id: connector.plugin_id(),
            installed_protocol_version: String::new(),
            framing: Framing::new(kr_protocol::gateway::NativeFraming::JsonLines),
            site: self.environment_id,
            os_user: self.os_user.clone(),
        };
        let mut gateway = NativeGateway::bind(Arc::clone(&self.broker), &directory, launch)?;
        // The hooks a package registers inline start the forwarder by the path they were written
        // with, which an update keeps current, so that is the forwarder a bridge of this launch has
        // to be running; the launcher is the one this worker's own release has.
        let forwarder = self.registered_forwarder.as_deref().unwrap_or(launcher);
        if let Some(installed) = connector.launch_bridge(forwarder) {
            gateway = gateway.with_bridge(installed)?;
        }
        let gateway = Arc::new(gateway);
        let credential = Credential::generate()?;
        let credential_path = directory.join(crate::broker::attach::CREDENTIAL_FILE);
        credential.write_file(&credential_path)?;
        // The hook events the package declares go beside the credential before any registration
        // exists. A launch whose map cannot be written is not made: the registration would
        // otherwise name no map, and the forwarder would read the application's hooks as Claude
        // Code's.
        if let Some(events) = connector.hook_events() {
            publish_hook_events(&directory, events)?;
        }
        // The variables the connector's verified manifest declares, in its order, which the
        // launcher sets only once the launch is committed.
        let variables: &[EnvironmentVariable] = connector
            .integration()
            .map_or(&[], |integration| integration.variables.as_slice());
        #[cfg(unix)]
        let gateway_run = connector
            .integration()
            .and_then(|integration| integration.backend.as_ref())
            .map(|declared| {
                GatewayRun::plan(
                    &directory,
                    &declared.arguments,
                    &invocation.arguments,
                    added_at,
                    invocation.added.len(),
                    Arc::clone(&self.broker),
                    self.handle.clone(),
                    Arc::clone(&self.hashed),
                    self.connection_deadline(),
                    self.delivery_bound(),
                    #[cfg(feature = "testing")]
                    self.delivery_hold
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .take(),
                )
            })
            .transpose()?;
        #[cfg_attr(
            windows,
            expect(
                unused_mut,
                reason = "only a Unix backend names a gateway in its record"
            )
        )]
        let mut record = serde_json::json!({
            "endpoint": gateway.address().for_diagnostics(),
            "credential": credential_path.display().to_string(),
            "variables": variables,
        });
        #[cfg(unix)]
        if let (Some(run), Some(members)) = (gateway_run.as_ref(), record.as_object_mut()) {
            members.insert("gateway".to_owned(), serde_json::json!(run.address));
        }
        kr_ipc::paths::write_owner_only_file(
            &directory.join(LAUNCH_RECORD_FILE),
            record.to_string().as_bytes(),
        )
        .map_err(|error| {
            BrokerError::ledger(format!("could not write the launch record: {error}"))
        })?;
        let (identity_sender, identity) = tokio::sync::watch::channel(None);
        // A connector whose installation may read files is granted the directory the shell
        // reported for this invocation.
        let reads_files =
            connector.granted(kr_plugin_sdk::capability::PluginCapability::FilesystemRead);
        let backend = Arc::new(Backend {
            application_instance_id,
            prompt_generation: request.prompt_generation,
            invocation,
            directory,
            registration,
            line_over: AtomicBool::new(false),
            profile_id,
            gateway,
            credential,
            root_shell: request.root_shell.clone(),
            established_at,
            connector,
            frame,
            lifecycle: Lifecycle::new(BackendState::Unbound),
            identity,
            image_refused: Mutex::new(None),
            announced: Mutex::new(Announced::default()),
            image_verified: crate::broker::image::VerifiedFiles::default(),
            #[cfg(windows)]
            held_image: Arc::new(Mutex::new(None)),
            #[cfg(windows)]
            pinned: Arc::new(Mutex::new(None)),
            launch_failure: Mutex::new(None),
            stopped: Arc::new(AtomicBool::new(false)),
            removed: Mutex::new(false),
            tasks: Mutex::new(Vec::new()),
            #[cfg(unix)]
            gateway_run,
            #[cfg(unix)]
            closing: AtomicBool::new(false),
            os_user: self.os_user.clone(),
            host_directory: Arc::new(std::sync::OnceLock::new()),
            views: self
                .views
                .as_ref()
                .map(|runtime| (self.session_id, Weak::clone(runtime))),
            #[cfg(feature = "testing")]
            confirm_pause: Arc::clone(&self.confirm_pause),
            #[cfg(feature = "testing")]
            commit_pause: Arc::clone(&self.commit_pause),
            #[cfg(all(feature = "testing", not(windows)))]
            admission_pause: Arc::clone(&self.admission_pause),
            #[cfg(all(feature = "testing", not(windows)))]
            unpublish_pause: Arc::clone(&self.unpublish_pause),
            #[cfg(all(feature = "testing", windows))]
            show_pause: Arc::clone(&self.show_pause),
            #[cfg(all(feature = "testing", windows))]
            started_signal: Arc::clone(&self.started_signal),
        });
        let reading = {
            let path = PathBuf::from(&backend.invocation.executable);
            let hashed = Arc::clone(&self.hashed);
            let connector = Arc::clone(&backend.connector);
            let stopped = Arc::clone(&backend.stopped);
            #[cfg(windows)]
            let holding = Arc::clone(&backend.held_image);
            #[cfg(windows)]
            let pinning = Arc::clone(&backend.pinned);
            let granted = Arc::clone(&backend.host_directory);
            let cwd = reads_files.then(|| PathBuf::from(request.cwd));
            let environment_id = self.environment_id;
            #[cfg(feature = "testing")]
            let pause = self
                .directory_pause
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            self.handle.spawn_blocking(move || {
                // Windows holds the executable first, before the directory is opened and before the
                // file is hashed, and the hash reads through the file that is held: what is hashed
                // and what the launch is shown against is one file object, which nothing can
                // rename, delete, write or copy over from here until the verdict. The hold is kept
                // where the launch can be held to it, and the hash reads through a duplicate of the
                // handle, so a reader of the held file never waits for the hash.
                #[cfg(windows)]
                let hashing = crate::broker::image::hold(&path).and_then(|file| {
                    let duplicate = file
                        .try_clone()
                        .map_err(|error| format!("{} cannot be read: {error}", path.display()))?;
                    *holding
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(file);
                    Ok(duplicate)
                });
                // The directory, here rather than under the session's lock, because a path on a
                // filesystem that has stopped answering can hold its open for as long as it likes.
                // Opened now, what the launch is granted is the directory at the reported
                // revision, whatever the path names later; one that cannot be opened leaves the
                // launch with no directory, and every reverse file request refused. An open that
                // outlasts the admission's wait for the identity below refuses the launch, which
                // then runs as typed.
                if let Some(cwd) = cwd {
                    #[cfg(feature = "testing")]
                    if let Some((arrived, go)) = pause {
                        let _ = arrived.send(());
                        let _ = go.recv_timeout(DIRECTORY_PAUSE_LIMIT);
                    }
                    // Windows holds the path first, from the drive's root to the directory, and
                    // opens the directory after: what is opened is then the object the path named
                    // while it was held, and a directory that is not the pinned one is granted
                    // nothing.
                    #[cfg(windows)]
                    {
                        if let Some(pin) = cwd
                            .to_str()
                            .and_then(|text| crate::windows::pin::pin(text).ok())
                            && let Ok(opened) =
                                kr_transfer::authority::AuthorisedDirectory::open_root(
                                    environment_id,
                                    &cwd,
                                )
                            && opened.identity() == pin.identity()
                        {
                            let _ = granted.set(opened);
                            *pinning
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(pin);
                        }
                    }
                    #[cfg(not(windows))]
                    if let Ok(opened) =
                        kr_transfer::authority::AuthorisedDirectory::open_root(environment_id, &cwd)
                    {
                        let _ = granted.set(opened);
                    }
                }
                #[cfg(windows)]
                let read = hashing
                    .and_then(|file| {
                        crate::broker::image::hash_held(&file, &path, &hashed, &stopped)
                    })
                    .inspect_err(|_| {
                        // A file that was refused is not held.
                        drop(
                            holding
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .take(),
                        );
                    });
                // Elsewhere the file is let go as soon as it has been read.
                #[cfg(not(windows))]
                let read = crate::broker::image::read_identity(&path, &hashed, &stopped);
                let read = read.map(|hashed| {
                    let version = connector
                        .qualified_version(&hashed.digest)
                        .map(str::to_owned);
                    ExecutableIdentity { hashed, version }
                });
                let _ = identity_sender.send(Some(read));
            })
        };
        drop(reading);
        let serving = self.handle.spawn(serve(
            Arc::clone(&backend),
            Arc::clone(&self.broker),
            self.environment_id,
        ));
        backend
            .tasks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(serving);
        Ok(backend)
    }
}

impl Backend {
    /// Announces the committed program to the session's views: launched through the integration,
    /// with the refusal of its bridges where one came first.
    fn announce_started(&self) {
        let summary = kr_protocol::projection::AgentInstanceSummary {
            application_instance_id: self.application_instance_id,
            plugin_id: kr_protocol::scalars::Nullable::some(self.connector.plugin_id()),
            profile_id: kr_protocol::scalars::Nullable::some(self.profile_id.clone()),
            mode: self.mode(),
            bypass: kr_protocol::scalars::Nullable::null(),
            started_at: kr_ipc::now_ms(),
            ended_at: kr_protocol::scalars::Nullable::null(),
            refusal: kr_protocol::scalars::Nullable::null(),
        };
        self.announce(|announced| announced.start(summary));
    }

    /// Records why the instance's bridges are refused, and announces it once the program has been.
    ///
    /// A refusal stands for every later bridge and is found again by each, so only a new reason is
    /// announced, and none after the end.
    fn announce_refusal(&self, why: &str) {
        self.announce(|announced| announced.refuse(why));
    }

    /// Announces the end of the program that was announced as started, unless its session's
    /// closing announced it first.
    fn announce_ended(&self) {
        self.announce(|announced| announced.end(kr_ipc::now_ms()));
    }

    /// Decides one announcement and makes it to the session's views, where this backend was given
    /// them.
    ///
    /// The session's lock is taken first and the announced state second, here and when the
    /// session's closing ends the instance, so the views hear each instance's announcements in the
    /// order they were decided and no two locks are ever taken the other way round.
    fn announce(
        &self,
        decide: impl FnOnce(&mut Announced) -> Option<kr_protocol::projection::AgentInstanceSummary>,
    ) {
        let runtime = self
            .views
            .as_ref()
            .and_then(|(_, runtime)| runtime.upgrade());
        let Some(runtime) = runtime else {
            let _ = decide(
                &mut self
                    .announced
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            );
            return;
        };
        let mut session = runtime.session();
        let decided = decide(
            &mut self
                .announced
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        if let Some(summary) = decided {
            session.announce_instance(summary);
        }
    }

    /// Ends this retired backend's instance, because its session is closing, and returns what the
    /// session is to announce.
    ///
    /// Called with the session's lock held, after the retirement. Nothing here stops the program,
    /// which the session's own closure ends; what ends here is the instance, its grant and what the
    /// views were told, so no list the session keeps names a program it is ending.
    fn end_at_close(
        &self,
        broker: &Broker,
    ) -> Option<kr_protocol::projection::AgentInstanceSummary> {
        let _ = broker.end(self.application_instance_id);
        self.announced
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .end(kr_ipc::now_ms())
    }

    /// How this backend integrates its program: through the gateway when it runs a server for it,
    /// and otherwise through the program's own bridge.
    fn mode(&self) -> IntegrationMode {
        #[cfg(unix)]
        if self.gateway_run.is_some() {
            return IntegrationMode::Gateway;
        }
        IntegrationMode::NativeBridge
    }

    /// The argument vector the program is run with: the one the shell was answered, and for a
    /// backend that runs a server, with the gateway's address where the integration has it.
    fn arguments_run(&self) -> Vec<String> {
        #[cfg(unix)]
        if let Some(run) = self.gateway_run.as_ref() {
            return run.expanded.clone();
        }
        self.invocation.arguments.clone()
    }

    fn is_unbound(&self) -> bool {
        matches!(*self.lifecycle.state.borrow(), BackendState::Unbound)
    }

    fn is_retired(&self) -> bool {
        matches!(*self.lifecycle.state.borrow(), BackendState::Retired)
    }

    /// Ends this backend: no more connections, no running admission, no endpoint, no credential, no
    /// registration, no launch record and no directory.
    ///
    /// Each admission task ends when it sees the state become retired, dropping its connection and
    /// any guard it holds. A launcher that looks later finds nothing and runs what was typed, which
    /// its variable's file name tells it.
    fn retire(&self) {
        self.fence();
        // The program's connection and the server end with the backend, unless the session is
        // closing and a retirement that raced its close finds the server the closure's.
        #[cfg(unix)]
        self.end_unless_closing();
        self.remove_files();
    }

    /// Closes this backend to launches: no more connections and no running admission. Nothing it
    /// published is taken down.
    fn fence(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        self.lifecycle.retire();
        for task in self
            .tasks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain(..)
        {
            task.abort();
        }
    }

    /// Takes down what this backend published: its credential, registration, launch record,
    /// sockets and directory. Idempotent.
    fn remove_files(&self) {
        // The path held for the grant is let go of with the backend: the directory can be renamed
        // again once nothing is using it for a launch.
        #[cfg(windows)]
        self.pinned
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let mut removed = self
            .removed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if std::mem::replace(&mut *removed, true) {
            return;
        }
        let _ = std::fs::remove_file(self.directory.join(crate::broker::attach::CREDENTIAL_FILE));
        let _ = std::fs::remove_file(self.directory.join(crate::broker::attach::EVENTS_FILE));
        let _ = std::fs::remove_file(&self.registration);
        let _ = std::fs::remove_file(self.directory.join(LAUNCH_RECORD_FILE));
        // Only the sockets this backend's binds made: a path that names something else is left, as
        // is one where no bind succeeded.
        #[cfg(unix)]
        self.gateway.remove_its_socket();
        #[cfg(unix)]
        if let Some(run) = self.gateway_run.as_ref()
            && let Some(made) = *run
                .made
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        {
            crate::broker::endpoint::remove_socket_made(&run.socket, made);
        }
        // The directory goes with what was in it, so the names a session draws from are used up
        // only by the backends it still holds and not by every backend it ever had.
        let _ = std::fs::remove_dir(&self.directory);
    }

    /// Marks this backend's line as over: unbound, it is retired now; being launched, its rollback
    /// will retire it. Returns true when it is done with and can be forgotten.
    fn end_line(&self) -> bool {
        self.line_over.store(true, Ordering::SeqCst);
        // Unbound to retired in one step, so that a launch cannot claim the backend between the
        // look and the retirement, and have its files taken down before its guard gives it back.
        let idle = self.lifecycle.state.send_if_modified(|state| {
            if matches!(state, BackendState::Unbound) {
                *state = BackendState::Retired;
                true
            } else {
                false
            }
        });
        if idle || self.is_retired() {
            self.retire();
            true
        } else {
            false
        }
    }

    /// Takes back a launch that did not go: the backend is unbound again for a retry of the same
    /// invocation, or retired when its line ended meanwhile.
    fn roll_back(&self) {
        let _ = std::fs::remove_file(&self.registration);
        // A server this launch started is ended, and the tables it pinned are let go of.
        #[cfg(unix)]
        self.end_gateway();
        let mut retired = false;
        self.lifecycle.state.send_if_modified(|state| {
            if matches!(state, BackendState::Launching) {
                if self.line_over.load(Ordering::SeqCst) {
                    *state = BackendState::Retired;
                    retired = true;
                } else {
                    *state = BackendState::Unbound;
                }
                true
            } else {
                false
            }
        });
        if retired {
            self.retire();
        }
    }

    /// Waits for the executable's identity, within `wait`.
    async fn identity(
        &self,
        wait: std::time::Duration,
    ) -> std::result::Result<ExecutableIdentity, String> {
        let mut identity = self.identity.clone();
        let read = tokio::time::timeout(wait, identity.wait_for(Option::is_some))
            .await
            .map_err(|_| "the executable's identity was not read in time".to_owned())?
            .map_err(|_| "the executable's identity was never read".to_owned())?
            .clone();
        read.unwrap_or_else(|| Err("the executable's identity was never read".to_owned()))
    }
}

/// Serves one backend's endpoint until the backend is retired.
async fn serve(backend: Arc<Backend>, broker: Arc<Broker>, environment_id: EnvironmentId) {
    let admissions = Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_ADMISSIONS));
    loop {
        let accepted = match backend.gateway.accept_next().await {
            Ok(accepted) => accepted,
            Err(_) => {
                if matches!(*backend.lifecycle.state.borrow(), BackendState::Retired) {
                    return;
                }
                // An accept the kernel refused, for a descriptor limit or a connection reset
                // before it was taken, is not the endpoint ending.
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                continue;
            }
        };
        // Beyond the bound a connection is closed unread.
        let Ok(permit) = Arc::clone(&admissions).try_acquire_owned() else {
            drop(accepted);
            continue;
        };
        let backend = Arc::clone(&backend);
        let broker = Arc::clone(&broker);
        tokio::spawn(async move {
            let _permit = permit;
            // Retiring the backend ends the admission wherever it is: its connection closes, and a
            // guard it holds gives back.
            let mut state = backend.lifecycle.state.subscribe();
            tokio::select! {
                biased;
                _ = state.wait_for(|state| matches!(state, BackendState::Retired)) => {}
                () = admit(Arc::clone(&backend), broker, environment_id, accepted) => {}
            }
        });
    }
}

/// Reads one connection's first frame and hands it to what it opened as.
async fn admit(
    backend: Arc<Backend>,
    broker: Arc<Broker>,
    environment_id: EnvironmentId,
    accepted: crate::broker::endpoint::Accepted,
) {
    let opened = match backend.gateway.open(accepted).await {
        Ok(opened) => opened,
        Err(_) => return,
    };
    match opened {
        Opening::Launch(presented) => {
            let _ = admit_launch(&backend, &broker, environment_id, presented).await;
        }
        // Nothing admits a launcher's connection yet: dropping it closes it.
        #[cfg(unix)]
        Opening::Acp(presented) => drop(presented),
        Opening::Bridge(pending) => {
            let Some(registration) = committed(
                &backend.lifecycle.state,
                crate::broker::attach::HELLO_DEADLINE,
            )
            .await
            else {
                return;
            };
            // Only the program's own bridges may ask whether it executes what was hashed.
            let Ok(authenticated) = backend.gateway.authenticate_bridge(pending, &registration)
            else {
                return;
            };
            // Off the runtime's threads: an executable whose metadata changed is hashed again.
            let verdict = {
                let backend = Arc::clone(&backend);
                let broker = Arc::clone(&broker);
                let registration = Arc::clone(&registration);
                tokio::task::spawn_blocking(move || verify(&backend, &broker, &registration)).await
            };
            match verdict {
                Ok(Ok(())) => {}
                Ok(Err(why)) => {
                    backend.announce_refusal(&why);
                    return;
                }
                Err(_) => return,
            }
            let Ok(admitted) = authenticated.admit().await else {
                return;
            };
            match admitted.surface {
                BridgeSurface::Hook => {
                    let _ = backend.gateway.observe_hook(admitted).await;
                }
                BridgeSurface::Channel => {
                    // Served in a task of its own, outside the admission bound, for as long as it
                    // is open. It is not one of the backend's tasks, which retirement aborts: the
                    // retirement is what ends it, and it ends through its own close, which settles
                    // what it relayed.
                    let version = backend
                        .identity
                        .borrow()
                        .as_ref()
                        .and_then(|read| read.as_ref().ok())
                        .and_then(|identity| identity.version.clone());
                    let launch = crate::broker::channels::ChannelLaunch {
                        broker,
                        application_instance_id: backend.application_instance_id,
                        connector: Arc::clone(&backend.connector),
                        version,
                        site: environment_id,
                        os_user: backend.os_user.clone(),
                        views: backend.views.clone(),
                    };
                    let mut state = backend.lifecycle.state.subscribe();
                    let retired = async move {
                        let _ = state
                            .wait_for(|state| matches!(state, BackendState::Retired))
                            .await;
                    };
                    tokio::spawn(crate::broker::channels::serve(launch, admitted, retired));
                }
            }
        }
    }
}

/// Waits, within `within`, for a launch being committed to be committed, and returns the
/// registration bridges are admitted against.
///
/// A bridge that connects while the launch it belongs to is still being committed is the program's
/// first hook or its channel, started the moment the launcher execs: it waits for the commit rather
/// than being refused for arriving first. A backend no launch holds admits no bridge.
async fn committed(
    state: &tokio::sync::watch::Sender<BackendState>,
    within: std::time::Duration,
) -> Option<Arc<Registration>> {
    let mut state = state.subscribe();
    let settled = tokio::time::timeout(
        within,
        state.wait_for(|state| !matches!(state, BackendState::Launching)),
    )
    .await
    .ok()?
    .ok()?
    .clone();
    match settled {
        BackendState::Committed(registration) => Some(registration),
        BackendState::Unbound | BackendState::Launching | BackendState::Retired => None,
    }
}

/// Checks, for each bridge, that the committed process executes what this backend hashed.
///
/// Only an authenticated bridge asks: it descends from the registered process, which starts no child
/// before its exec, so the check is never taken before the exec. It is taken again for every bridge,
/// because the program can exec another in its place; one refusal refuses every later bridge.
///
/// The refusal is first recorded here, and here the broker withdraws what it holds about the
/// instance, before either caller announces it, so a view that hears of the refusal reads the
/// evidence as it now stands. The refusal lock is held across that call, so no other bridge is
/// refused with a reason the broker has not yet been told.
fn verify(
    backend: &Backend,
    broker: &Broker,
    registration: &Registration,
) -> std::result::Result<(), String> {
    let mut refused = backend
        .image_refused
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(why) = refused.as_ref() {
        return Err(why.clone());
    }
    let identity = backend
        .identity
        .borrow()
        .clone()
        .unwrap_or_else(|| Err("the executable's identity was never read".to_owned()));
    let verified = identity.and_then(|identity| {
        crate::broker::image::verify_image(
            &registration.expected_process,
            &identity,
            &backend.image_verified,
            &backend.stopped,
        )
    });
    if let Err(why) = &verified {
        *refused = Some(why.clone());
        broker.image_refused(backend.application_instance_id, why);
    }
    verified
}

/// Reads the identity of the file a launch presented as its executable.
///
/// A path is read where a path is all there is. Windows holds the file this backend hashed, and the
/// file the path names cannot have moved while it is held, so the identity is the held file's own.
#[cfg(not(windows))]
fn presented_identity(_backend: &Backend, executable: &str) -> std::io::Result<FileIdentity> {
    std::fs::metadata(executable).map(|metadata| FileIdentity::of(&metadata))
}

/// Reads the identity of the file a launch presented as its executable, through the file this
/// backend holds, which cannot have been renamed, replaced or written since it was hashed.
#[cfg(windows)]
fn presented_identity(backend: &Backend, _executable: &str) -> std::io::Result<FileIdentity> {
    let held = backend
        .held_image
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    held.as_ref()
        .ok_or_else(|| {
            std::io::Error::other("the file this backend was established for is not held")
        })
        .and_then(FileIdentity::of_file)
}

/// Answers one launch that presented itself: admitted, or refused. Every refusal passes through
/// [`deny`], which keeps the reason and, to a launcher whose credential authenticated, tells it.
async fn admit_launch(
    backend: &Arc<Backend>,
    broker: &Arc<Broker>,
    environment_id: EnvironmentId,
    presented: PresentedLaunch,
) -> Result<()> {
    let PresentedLaunch {
        peer,
        credential,
        launch,
        mut stream,
    } = presented;
    let process = match authenticate_presentation(backend, &peer, &credential, &launch) {
        Ok(process) => process,
        Err(error) => return Err(deny(&backend.launch_failure, &mut stream, false, error).await),
    };
    let identity = match vet_presentation(backend, &launch).await {
        Ok(identity) => identity,
        Err(error) => return Err(deny(&backend.launch_failure, &mut stream, true, error).await),
    };
    // Unbound to launching, or refused: one launch per backend.
    let claimed = backend.lifecycle.state.send_if_modified(|state| {
        if matches!(state, BackendState::Unbound) {
            *state = BackendState::Launching;
            true
        } else {
            false
        }
    });
    if !claimed {
        let error = BrokerError::denied("this backend is not waiting for a launch");
        return Err(deny(&backend.launch_failure, &mut stream, true, error).await);
    }
    #[cfg(not(windows))]
    return continue_launch(
        backend,
        broker,
        environment_id,
        &process,
        &identity,
        stream,
        launch.environment,
    )
    .await;
    #[cfg(windows)]
    continue_launch(backend, broker, environment_id, &process, &identity, stream).await
}

/// Checks what a presentation says of its sender before its credential can be known: the kernel's
/// account of the peer, the process it names, the root shell's own child, started after this
/// backend was established, and finally the credential itself. Returns the process it is, which is
/// the launcher.
///
/// A presentation refused here has not proved it is the launcher, so it is told nothing.
fn authenticate_presentation(
    backend: &Backend,
    peer: &crate::broker::endpoint::PeerIdentity,
    credential: &[u8],
    launch: &crate::broker::attach::LaunchHello,
) -> Result<ProcessStartIdentity> {
    // The kernel's account of the peer, first: the owner, and the process it names, which is the one
    // the launcher says it is.
    if !peer.is_owner() {
        return Err(BrokerError::denied(
            "this connection is not the operating-system user who owns the session",
        ));
    }
    let process = peer.process().clone();
    if process.pid.get() != launch.pid || process.start_value.get() != launch.start {
        return Err(BrokerError::denied(
            "this connection says it is another process than the one the kernel named",
        ));
    }
    // The root shell's own child: the invocation's fork, and nothing further down. Where a parent
    // that has ended is still named, the shell must also have been running when this process
    // started.
    #[cfg(windows)]
    crate::windows::lineage::started_by(&process, &backend.root_shell).map_err(|why| {
        BrokerError::denied(format!(
            "this process was not started by the session's root shell: {why}"
        ))
    })?;
    #[cfg(not(windows))]
    {
        let parent = crate::questions::binding::parent_of(&process);
        if !parent.is_some_and(|parent| parent.matches(&backend.root_shell)) {
            return Err(BrokerError::denied(
                "this process was not started by the session's root shell",
            ));
        }
    }
    // Started after this backend was established, on the clock the kernel records starts on.
    started_after(&process, backend.established_at)?;
    if !backend.credential.authenticates(credential) {
        return Err(BrokerError::denied(
            "this connection did not present this backend's credential",
        ));
    }
    Ok(process)
}

/// Checks what a presentation whose credential authenticated says of what it will run: the file
/// this backend hashed, the vector it answered, and, for a backend that starts a server, the
/// environment it is to be started with. Returns the identity of that file.
///
/// The launcher holds the backend's credential, so it is told why it is refused.
async fn vet_presentation(
    backend: &Backend,
    launch: &crate::broker::attach::LaunchHello,
) -> Result<ExecutableIdentity> {
    let identity = backend
        .identity(IDENTITY_WAIT)
        .await
        .map_err(BrokerError::denied)?;
    let presented_file = presented_identity(backend, &launch.executable).map_err(|error| {
        BrokerError::denied(format!("the executable presented cannot be read: {error}"))
    })?;
    if launch.executable != backend.invocation.executable || presented_file != identity.hashed.file
    {
        return Err(BrokerError::denied(
            "the executable presented is not the file this backend was established for",
        ));
    }
    if launch.arguments != backend.invocation.arguments {
        return Err(BrokerError::denied(
            "the argument vector presented is not the one this backend answered",
        ));
    }
    // A backend that starts a server starts it with the launcher's environment, so a launcher that
    // presented none, or more than a backend takes, is refused by name.
    #[cfg(unix)]
    if backend.gateway_run.is_some() {
        match launch.environment.as_ref() {
            None => {
                return Err(BrokerError::denied(
                    "the launcher presented no environment, and this backend starts its server \
                     with it",
                ));
            }
            Some(environment)
                if environment.bytes() > kr_protocol::root::MAX_PRESENTED_ENVIRONMENT_BYTES =>
            {
                return Err(BrokerError::denied(
                    "the launcher presented more environment than a backend takes",
                ));
            }
            Some(_) => {}
        }
    }
    Ok(identity)
}

/// Takes a launch this admission claimed from its admission to its commitment, for a program that
/// replaces the launcher in place.
///
/// The launcher says it is going as soon as it reads its admission, and then execs: the process
/// that presented itself is the program, so the instance and the registration name it from the
/// admission on.
#[cfg(not(windows))]
async fn continue_launch(
    backend: &Arc<Backend>,
    broker: &Arc<Broker>,
    environment_id: EnvironmentId,
    process: &ProcessStartIdentity,
    identity: &ExecutableIdentity,
    mut stream: BridgeStream,
    environment: Option<crate::broker::attach::PresentedEnvironment>,
) -> Result<()> {
    let admitted = admit_claimed(
        backend,
        broker,
        environment_id,
        process,
        identity,
        &mut stream,
    )
    .await;
    let registered = match admitted {
        Ok(registered) => registered,
        Err(error) => {
            let error = deny(&backend.launch_failure, &mut stream, true, error).await;
            backend.roll_back();
            return Err(error);
        }
    };
    let (guard, registration) = registered;
    // The launcher says it is going as soon as it reads its admission, and then execs.
    let going = tokio::time::timeout(GOING_DEADLINE, stream.read_frame()).await;
    let said_going = matches!(
        going,
        Ok(Ok(Some(ref frame))) if is_going(frame)
    );
    if !said_going {
        drop(guard);
        backend.roll_back();
        return Err(BrokerError::denied(
            "the admitted launch did not say it is going",
        ));
    }
    #[cfg(unix)]
    let going_at = tokio::time::Instant::now();
    // A backend that runs a server starts it now, records it as a root of what the session owns,
    // and binds the socket the program connects to; it commits only with all three done, and a
    // launch that fails here is given back with its server ended. The launcher is waiting for the
    // commit, so it is told why there is none, as far as what is left of its window allows; the
    // reason is in the backend's record whether or not it could be written.
    #[cfg(unix)]
    if backend.gateway_run.is_some()
        && let Err(error) = gateway_run::start(backend, identity, environment).await
    {
        let why = gateway_failure_said(&error);
        record_failure(backend, why.clone());
        refuse(&mut stream, &why, going_at).await;
        drop(guard);
        backend.roll_back();
        return Err(error);
    }
    #[cfg(not(unix))]
    drop(environment);
    #[cfg(feature = "testing")]
    {
        let armed = backend
            .commit_pause
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some((arrived, go)) = armed {
            let _ = arrived.send(());
            let _ = go.await;
        }
    }
    // The commit, under the lifecycle lock: the state, the guard and the supervision together, or,
    // for a backend retired meanwhile, none of them, and the guard gives back.
    let mut guard = Some(guard);
    let registration = Arc::new(registration);
    let committed = backend.lifecycle.commit(Arc::clone(&registration), || {
        if let Some(guard) = guard.take() {
            guard.commit();
        }
        let supervising = tokio::spawn(supervise(
            Arc::clone(backend),
            Arc::clone(broker),
            process.clone(),
        ));
        let mut tasks = backend
            .tasks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        tasks.push(supervising);
        #[cfg(unix)]
        if backend.gateway_run.is_some() {
            tasks.push(tokio::spawn(gateway_run::accept(
                Arc::clone(backend),
                Arc::clone(broker),
                Arc::clone(&registration),
            )));
        }
    });
    if !committed {
        drop(guard);
        #[cfg(unix)]
        backend.end_gateway();
        return Err(BrokerError::denied("this backend was retired"));
    }
    #[cfg(feature = "testing")]
    {
        let armed = backend
            .confirm_pause
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some((arrived, go)) = armed {
            let _ = arrived.send(());
            let _ = go.await;
        }
    }
    // The launcher execs with the integration's flags only on this, written under the lifecycle
    // lock while the backend is still committed, and without waiting: the connection's buffer is
    // empty, and a write that would wait is a confirmation withheld. Should it not arrive, the
    // launcher runs what was typed without the variable, and the instance, which names that
    // process, has no bridge and ends with it.
    match backend
        .lifecycle
        .confirm(|| stream.try_write_frame(&confirmation()))
    {
        Some(Ok(true)) => Ok(()),
        Some(Ok(false)) => Err(BrokerError::UpstreamUnavailable {
            detail: "the launch's confirmation could not be written without waiting".to_owned(),
        }),
        Some(Err(error)) => Err(error),
        None => Err(BrokerError::denied(
            "this backend was retired before its launch was confirmed",
        )),
    }
}

/// What a launcher says when it says it is going, on a platform where it has created the program
/// suspended and names it.
#[cfg(any(windows, test))]
#[derive(Debug, PartialEq, Eq)]
enum Going {
    /// The program the launcher created, and the directory string it was given, which the program
    /// inherits.
    Program {
        /// The program's process identifier.
        pid: u32,
        /// The launcher's own current directory, where it could be read.
        directory: Option<String>,
    },
    /// The launcher could not create the program, and says why.
    Declined(String),
}

/// Reads the frame a launcher says it is going in.
#[cfg(any(windows, test))]
fn going_of(frame: &[u8]) -> std::result::Result<Going, String> {
    let value: serde_json::Value = serde_json::from_slice(frame)
        .map_err(|_| "the launcher's frame is not a frame it speaks".to_owned())?;
    let launch = value
        .get("kr_launch")
        .ok_or_else(|| "the launcher's frame is not a launch frame".to_owned())?;
    match launch.get("going").and_then(serde_json::Value::as_bool) {
        Some(true) => {
            let pid = launch
                .get("program")
                .and_then(serde_json::Value::as_u64)
                .and_then(|pid| u32::try_from(pid).ok())
                .ok_or_else(|| "the launcher says it is going and names no program".to_owned())?;
            let directory = launch
                .get("directory")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
            Ok(Going::Program { pid, directory })
        }
        Some(false) => Ok(Going::Declined(
            bounded_refusal(
                launch
                    .get("declined")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("the launcher declined to go and gave no reason"),
            )
            .to_owned(),
        )),
        None => Err("the launcher's frame does not say whether it is going".to_owned()),
    }
}

/// Returns true for the frame a launcher writes once it has started the program it created.
#[cfg(any(windows, test))]
fn is_resumed(frame: &[u8]) -> bool {
    serde_json::from_slice::<serde_json::Value>(frame).is_ok_and(|value| {
        value
            .get("kr_launch")
            .and_then(|launch| launch.get("resumed"))
            .and_then(serde_json::Value::as_bool)
            == Some(true)
    })
}

/// Records why a launch did not go, on the backend that took it.
fn record_failure(backend: &Backend, why: String) {
    keep_failure(&backend.launch_failure, why);
}

/// Keeps `why` in a backend's record of why its launch did not go, in place of what was there.
fn keep_failure(record: &Mutex<Option<String>>, why: String) {
    *record
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(why);
}

/// How long the reason for a refused launch is given to be written to its launcher. The frame is
/// one short line on a connection nothing else was written to, so this bounds only a launcher that
/// does not read.
const DENIAL_WRITE_BUDGET: std::time::Duration = std::time::Duration::from_millis(250);

/// Keeps the reason a presented launch is refused for, and tells the launcher where it may be told.
///
/// Every refusal of a presentation before its admission frame is written passes through here, and
/// each is one line in this worker's diagnostics. A presentation whose credential authenticated
/// is also kept in the backend's record, and told to its launcher in the frame that says a launch
/// is not committed, which the launcher reads in place of its admission. A presentation whose
/// credential did not authenticate, or was not checked yet, is neither kept in the record nor told
/// anything: a connection that does not hold the credential learns nothing of the backend, and
/// cannot replace the reason of the launch that does.
async fn deny(
    record: &Mutex<Option<String>>,
    stream: &mut BridgeStream,
    authenticated: bool,
    error: BrokerError,
) -> BrokerError {
    let why = said_to_launcher(&error.to_string());
    crate::diagnostics::tell(format_args!("a launch was not admitted: {why}"));
    if authenticated {
        keep_failure(record, why.clone());
        write_refusal(stream, &why, DENIAL_WRITE_BUDGET).await;
    }
    error
}

/// Records why a launch did not go, on the backend that took it, and returns it as the refusal.
#[cfg(windows)]
fn failed(backend: &Backend, why: String) -> BrokerError {
    record_failure(backend, why.clone());
    BrokerError::denied(why)
}

/// The saved conversation the launch of this backend works on, where its invocation names one.
fn saved_conversation_of(backend: &Backend) -> Option<String> {
    backend
        .connector
        .integration()
        .and_then(|declared| declared.backend.as_ref())
        .and_then(|declared| declared.saved_conversation(&backend.invocation.typed))
        .map(str::to_owned)
}

/// The profile one launch of this backend is recorded under.
fn launch_profile(
    backend: &Backend,
    environment_id: EnvironmentId,
    identity: &ExecutableIdentity,
) -> LaunchProfile {
    LaunchProfile {
        profile_id: backend.profile_id.clone(),
        environment_id,
        binary: BinaryIdentity {
            resolved_path: backend.invocation.executable.clone(),
            digest: identity.hashed.digest,
            version: identity
                .version
                .clone()
                .unwrap_or_else(|| "unknown".to_owned()),
            distribution: "command".to_owned(),
        },
        arguments: backend.arguments_run(),
        authentication: AuthenticationState::Unknown,
        mode: backend.mode(),
        // The program inherits the shell's own job, so it is held by whatever holds the shell.
        ownership: AgentOwnership::Full,
        vendor_mode: Nullable::null(),
        resolved_at: kr_ipc::now_ms(),
    }
}

/// The job of a program that was created suspended and has not been told it may start, which ends
/// the program with everything in the job when the launch that holds it ends for any reason before
/// the launcher has been confirmed: a refusal, a failed write, a launch dropped meanwhile.
///
/// Nothing the program could have started exists until it has run, so ending it costs nothing. The
/// guard stands down once the confirmation is written, because from then on the launcher may start
/// the program at any moment, and a program that has started and ended meanwhile retires its
/// backend, which must not end what it started; from there the resume deadline decides.
#[cfg(windows)]
struct Unstarted(Option<Arc<crate::windows::job::AgentJob>>);

#[cfg(windows)]
impl Unstarted {
    /// The confirmation is written: the launcher may start the program, and this ends nothing.
    fn stand_down(&mut self) {
        self.0 = None;
    }
}

#[cfg(windows)]
impl Drop for Unstarted {
    fn drop(&mut self) {
        if let Some(job) = self.0.take() {
            // Best effort: a program that cannot be ended is still in the session's job.
            let _ = job.terminate(1);
        }
    }
}

/// The program a launcher created, as the worker shows it: its identity, and the job it was put in.
#[cfg(windows)]
struct ShownProgram {
    process: ProcessStartIdentity,
    job: crate::windows::job::AgentJob,
}

/// Shows that the process a launcher named is the program this backend was established for.
///
/// Each of these is read from the kernel, and each refuses the launch on its own: the process is
/// the launcher's own child and was running when the launcher was; it started after this backend was
/// established; it was created from the file this backend hashed and holds; and it is put in a job of
/// its own, before it has run, so that what it starts is the program's.
#[cfg(windows)]
fn show_program(
    backend: &Backend,
    launcher: &ProcessStartIdentity,
    program: u32,
) -> std::result::Result<ShownProgram, String> {
    let process = kr_ipc::identity::started_process_identity(program)
        .map_err(|error| format!("the program cannot be identified: {error}"))?;
    if process.start_value.get() == kr_ipc::identity::START_VALUE_UNREAD {
        return Err("the program ended before it could be identified".to_owned());
    }
    crate::windows::lineage::started_by(&process, launcher)
        .map_err(|why| format!("the program was not started by the launcher: {why}"))?;
    let started = crate::windows::lineage::monotonic_start(&process)
        .map_err(|why| format!("when the program started cannot be read: {why}"))?;
    match backend.established_at {
        Some(established) if started >= established => {}
        Some(_) => {
            return Err("the program started before this backend was established".to_owned());
        }
        None => return Err("this platform keeps no record of when a program started".to_owned()),
    }
    {
        let held = backend
            .held_image
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let held = held
            .as_ref()
            .ok_or_else(|| "the file this backend was established for is not held".to_owned())?;
        crate::broker::image::show_image(&process, held)?;
    }
    let job = crate::windows::job::AgentJob::create()
        .map_err(|error| format!("the program's job cannot be made: {error}"))?;
    job.assign(program)
        .map_err(|error| format!("the program cannot be put in its job: {error}"))?;
    Ok(ShownProgram { process, job })
}

/// Makes the grant of the directory the program works in, where it can be made.
///
/// The directory the shell reported was held and opened when the backend was established. The
/// launcher says what directory the program inherits; that string is held the same way, and only
/// where it reaches the object the shell's did is anything granted: a launcher started in another
/// directory grants nothing. The commit reads the held directory's attributes again, and withdraws
/// the grant from one that has become a link. Nothing here fails a launch.
#[cfg(windows)]
async fn directory_grant(
    backend: &Backend,
    inherited: Option<String>,
) -> Option<crate::broker::host::HostFiles> {
    let granted = backend.host_directory.get()?;
    let reported = inherited?;
    let walked = tokio::task::spawn_blocking(move || crate::windows::pin::pin(&reported))
        .await
        .ok()?
        .ok()?;
    {
        let pinned = backend
            .pinned
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let pinned = pinned.as_ref()?;
        if walked.identity() != pinned.identity() {
            return None;
        }
    }
    drop(walked);
    granted.try_clone().ok().and_then(|root| {
        crate::broker::host::HostFiles::new(root, crate::broker::host::FileAccess::Read).ok()
    })
}

/// Takes a launch this admission claimed from its admission to its commitment, for a program the
/// launcher has created beside itself.
///
/// Windows has no `exec`: the launcher creates the program suspended, says it is going and names it,
/// and starts it only once the commitment arrives. So the instance, the registration and the job of
/// the program all name the program and not the launcher, and nothing is registered or published
/// until the program has been shown. A launch that fails before the commitment leaves the program
/// suspended and unrun: once the program has been shown this ends it with everything in its job,
/// and before that only the launcher, which ends it too, can; the launcher then runs what was typed.
#[cfg(windows)]
async fn continue_launch(
    backend: &Arc<Backend>,
    broker: &Arc<Broker>,
    environment_id: EnvironmentId,
    launcher: &ProcessStartIdentity,
    identity: &ExecutableIdentity,
    mut stream: BridgeStream,
) -> Result<()> {
    let idle = ForegroundMark::idle(backend.prompt_generation.get());
    let reserved = broker
        .prepare_launch(
            launch_profile(backend, environment_id, identity),
            idle.clone(),
            saved_conversation_of(backend),
        )
        .and_then(|intent| broker.execute_launch(&intent, &idle, backend.application_instance_id));
    let reservation = match reserved {
        Ok(reservation) => reservation,
        Err(error) => {
            let error = deny(&backend.launch_failure, &mut stream, true, error).await;
            backend.roll_back();
            return Err(error);
        }
    };
    if let Err(error) = stream.write_frame(&admission()).await {
        drop(reservation);
        let error = deny(&backend.launch_failure, &mut stream, true, error).await;
        backend.roll_back();
        return Err(error);
    }
    // The launcher creates the program and says so as soon as it reads its admission.
    let going = match tokio::time::timeout(GOING_DEADLINE, stream.read_frame()).await {
        Ok(Ok(Some(frame))) => going_of(&frame),
        Ok(_) => Err("the admitted launch closed without saying it is going".to_owned()),
        Err(_) => Err("the admitted launch did not say it is going in time".to_owned()),
    };
    let (program, directory) = match going {
        Ok(Going::Program { pid, directory }) => (pid, directory),
        Ok(Going::Declined(why)) => {
            drop(reservation);
            let error = failed(
                backend,
                format!("the launcher could not start the program: {why}"),
            );
            backend.roll_back();
            return Err(error);
        }
        Err(why) => {
            drop(reservation);
            let error = failed(backend, why);
            backend.roll_back();
            return Err(error);
        }
    };
    #[cfg(feature = "testing")]
    {
        let armed = backend
            .show_pause
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some((arrived, go)) = armed {
            let _ = arrived.send(());
            let _ = go.await;
        }
    }
    let shown = {
        let (backend, launcher) = (Arc::clone(backend), launcher.clone());
        tokio::task::spawn_blocking(move || show_program(&backend, &launcher, program))
            .await
            .unwrap_or_else(|_| Err("showing the program did not finish".to_owned()))
    };
    let ShownProgram { process, job } = match shown {
        Ok(shown) => shown,
        Err(why) => {
            drop(reservation);
            let error = failed(backend, why);
            backend.roll_back();
            return Err(error);
        }
    };
    // From here the program exists, shown to be the launcher's own child made from the held file,
    // and is ended unless the launcher says it started it.
    let job = Arc::new(job);
    let mut unstarted = Unstarted(Some(Arc::clone(&job)));
    // Registered by the reservation, with the program and not the launcher.
    let managed = ManagedProcess::new(
        backend.application_instance_id,
        process.clone(),
        crate::broker::process::TransportHandle {
            transport: crate::broker::process::BrokerTransport::PrivateSocket,
            application_instance_id: backend.application_instance_id,
            executable_digest: identity.hashed.digest,
            process: process.clone(),
        },
        backend.credential.duplicate(),
        kr_ipc::now_ms(),
    );
    let registered = match reservation.register(IntegrationMode::NativeBridge, Some(managed)) {
        Ok(registered) => registered,
        Err(refused) => {
            let error = failed(backend, refused.error.to_string());
            // The refused registration holds the reservation; it is let go of before the backend
            // is unbound, so a retry that claims the backend does not find the instance reserved.
            drop(refused);
            backend.roll_back();
            return Err(error);
        }
    };
    // Kept for the broker, which places what the program starts by what its job holds. The
    // registered launch lets it go again if the launch is given back.
    crate::windows::job::keep_agent(process.clone(), Arc::clone(&job));
    let finished = finish_binding(backend, broker, identity, &process, directory).await;
    let (registered, registration) = match finished {
        Ok(finished) => (registered, finished),
        Err(error) => {
            drop(registered);
            let error = failed(backend, error.to_string());
            backend.roll_back();
            return Err(error);
        }
    };
    #[cfg(feature = "testing")]
    {
        let armed = backend
            .commit_pause
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some((arrived, go)) = armed {
            let _ = arrived.send(());
            let _ = go.await;
        }
    }
    // The directory the grant was made on is read again at the commit: a principal that may write
    // to an empty directory can convert it to a link in place whatever is held, and the grant is
    // then withdrawn. It never moves: it keeps naming the directory that was held, and a read through
    // it after the conversion is refused.
    let still_a_directory = backend
        .pinned
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .is_none_or(|pin| pin.recheck().is_ok());
    if !still_a_directory {
        broker.withdraw_host_files(backend.application_instance_id);
    }
    // The commit, under the lifecycle lock: the state, the guard and the supervision together, or,
    // for a backend retired meanwhile, none of them, and the guard gives back. The verdict on the
    // program's image is recorded in the same step: it is final for the process.
    let mut guard = Some(registered);
    let shown_image =
        crate::broker::image::record_verdict(&process, identity, &backend.image_verified);
    let committed = shown_image.is_ok()
        && backend.lifecycle.commit(Arc::new(registration), || {
            if let Some(guard) = guard.take() {
                guard.commit();
            }
            let supervising = tokio::spawn(supervise(
                Arc::clone(backend),
                Arc::clone(broker),
                process.clone(),
            ));
            backend
                .tasks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(supervising);
        });
    if !committed {
        drop(guard);
        return Err(match shown_image {
            Err(why) => failed(backend, why),
            Ok(()) => BrokerError::denied("this backend was retired"),
        });
    }
    // The hold on the file ends with the commit. It kept the file from being renamed, deleted or
    // written from before the directory was opened and the file hashed until the program's
    // creation; the program's image is the verdict from here, which never reads a path, and a
    // program that updates itself in place while it runs must be able to.
    drop(
        backend
            .held_image
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take(),
    );
    #[cfg(feature = "testing")]
    {
        let armed = backend
            .confirm_pause
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some((arrived, go)) = armed {
            let _ = arrived.send(());
            let _ = go.await;
        }
    }
    // The launcher starts the program only on this, written under the lifecycle lock while the
    // backend is still committed, and without waiting. Should it not arrive, the launcher ends the
    // program it created and runs what was typed.
    match backend
        .lifecycle
        .confirm(|| stream.try_write_frame(&confirmation()))
    {
        Some(Ok(true)) => unstarted.stand_down(),
        Some(Ok(false)) => {
            return Err(BrokerError::UpstreamUnavailable {
                detail: "the launch's confirmation could not be written without waiting".to_owned(),
            });
        }
        Some(Err(error)) => return Err(error),
        None => {
            return Err(BrokerError::denied(
                "this backend was retired before its launch was confirmed",
            ));
        }
    }
    // The program is committed and not yet running. The launcher starts it and says so; one that
    // does not within its deadline, or that closes the connection, leaves a program that was
    // committed and never started, which is ended with everything in its job. A program that has
    // run and ended while this waits retires its backend and ends this wait, and what it started
    // is not ended.
    let resumed = match tokio::time::timeout(RESUME_DEADLINE, stream.read_frame()).await {
        Ok(Ok(Some(frame))) => is_resumed(&frame),
        _ => false,
    };
    if resumed {
        #[cfg(feature = "testing")]
        if let Some(told) = backend
            .started_signal
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            let _ = told.send(());
        }
        Ok(())
    } else {
        if let Some(job) = crate::windows::job::agent_job(&process) {
            let _ = job.terminate(1);
        }
        Err(BrokerError::denied(
            "the launcher did not say it started the program it was committed to",
        ))
    }
}

/// Writes the hook events a package declares beside a launch's credential, owner-only.
///
/// # Errors
///
/// Returns [`BrokerError`] when the events cannot be encoded or the file cannot be written.
fn publish_hook_events(
    directory: &Path,
    events: &kr_plugin_sdk::hook_events::HookEvents,
) -> Result<()> {
    let bytes = serde_json::to_vec(events).map_err(|error| {
        BrokerError::ledger(format!("could not encode the hook events: {error}"))
    })?;
    kr_ipc::paths::write_owner_only_file(
        &directory.join(crate::broker::attach::EVENTS_FILE),
        &bytes,
    )
    .map_err(|error| BrokerError::ledger(format!("could not write the hook events: {error}")))
}

/// The file of hook events a backend's launch wrote, when its package declares some.
fn events_of(backend: &Backend) -> Option<PathBuf> {
    backend
        .connector
        .hook_events()
        .map(|_| backend.directory.join(crate::broker::attach::EVENTS_FILE))
}

/// Binds the registered launch to its package, makes the directory's grant where one can be made,
/// and publishes the registration, which names the program.
#[cfg(windows)]
async fn finish_binding(
    backend: &Backend,
    broker: &Broker,
    identity: &ExecutableIdentity,
    process: &ProcessStartIdentity,
    inherited: Option<String>,
) -> Result<Registration> {
    let frame = backend
        .frame
        .ok_or_else(|| BrokerError::PreconditionFailed {
            detail: "this backend's connector came from no admissions this worker holds".to_owned(),
        })?;
    broker.bind(
        kr_protocol::ids::BrokerBindingId::new(kr_ipc::new_uuid()),
        backend.application_instance_id,
        backend.connector.package_digest(),
        frame,
        crate::broker::binder::MatchedExecutable {
            path: backend.invocation.executable.clone(),
            digest: identity.hashed.digest,
        },
        kr_ipc::now_ms(),
    )?;
    if let Some(files) = directory_grant(backend, inherited).await {
        broker.grant_host_files(backend.application_instance_id, files)?;
    }
    let registration = Registration::new(
        backend.gateway.address().clone(),
        backend.profile_id.clone(),
        backend.application_instance_id,
        process.clone(),
        backend
            .directory
            .join(crate::broker::attach::CREDENTIAL_FILE),
    )
    .with_events(events_of(backend));
    let published = format!("{}framing=json_lines\n", registration.to_file());
    kr_ipc::paths::write_owner_only_file(&backend.registration, published.as_bytes()).map_err(
        |error| BrokerError::ledger(format!("could not write the registration: {error}")),
    )?;
    Ok(registration)
}

/// Pins the connector's table, compiled for the executable that runs, for the backend's instance,
/// keeps it in `slot` for the gateway to interpret frames with, and withholds the conversation.
///
/// A table no signed record qualifies for this executable is a launch that fails here, and the
/// program runs as typed.
#[cfg_attr(
    windows,
    expect(
        dead_code,
        reason = "the Windows commit path calls it once it runs a gateway's server"
    )
)]
fn pin_tables(
    broker: &Broker,
    backend: &Backend,
    identity: &ExecutableIdentity,
    slot: &Mutex<Option<crate::broker::connectors::NativeTables>>,
) -> Result<()> {
    let tables = broker.pin_compiled(
        backend.application_instance_id,
        &backend.connector,
        &identity.hashed.digest,
    )?;
    *slot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(tables);
    // Until a reply the server sends names the conversation the terminal selected, nothing
    // vouches for it, and a table that says nothing about where it is named never lifts that.
    // Section 12 has rich mutations suspended until the binding is verified, the terminal
    // available meanwhile.
    broker.withhold_thread(backend.application_instance_id)
}

/// Records the launch, registers its instance by its reservation, publishes the registration and
/// answers `admitted`, all for a backend this admission claimed.
#[cfg(not(windows))]
async fn admit_claimed<'a>(
    backend: &Backend,
    broker: &'a Broker,
    environment_id: EnvironmentId,
    process: &ProcessStartIdentity,
    identity: &ExecutableIdentity,
    stream: &mut BridgeStream,
) -> Result<(crate::broker::RegisteredLaunch<'a>, Registration)> {
    let generation = backend.prompt_generation.get();
    let profile = launch_profile(backend, environment_id, identity);
    let idle = ForegroundMark::idle(generation);
    let intent = broker.prepare_launch(profile, idle.clone(), saved_conversation_of(backend))?;
    let reservation = broker.execute_launch(&intent, &idle, backend.application_instance_id)?;
    let managed = ManagedProcess::new(
        backend.application_instance_id,
        process.clone(),
        crate::broker::process::TransportHandle {
            transport: crate::broker::process::BrokerTransport::PrivateSocket,
            application_instance_id: backend.application_instance_id,
            executable_digest: identity.hashed.digest,
            process: process.clone(),
        },
        backend.credential.duplicate(),
        kr_ipc::now_ms(),
    );
    let registered = reservation
        .register(backend.mode(), Some(managed))
        .map_err(|refused| refused.error)?;
    // The instance is bound to the package this backend was established from, at the frame it was
    // decided at, from the admissions this worker holds. A package that left them since is refused
    // here, and the launch fails as any failure here does: what it registered is given back, its
    // binding with it, and the launcher runs what was typed.
    let frame = backend
        .frame
        .ok_or_else(|| BrokerError::PreconditionFailed {
            detail: "this backend's connector came from no admissions this worker holds".to_owned(),
        })?;
    broker.bind(
        kr_protocol::ids::BrokerBindingId::new(kr_ipc::new_uuid()),
        backend.application_instance_id,
        backend.connector.package_digest(),
        frame,
        crate::broker::binder::MatchedExecutable {
            path: backend.invocation.executable.clone(),
            digest: identity.hashed.digest,
        },
        kr_ipc::now_ms(),
    )?;
    // A backend that runs a server has the connector's table pinned for the instance.
    #[cfg(unix)]
    if let Some(run) = backend.gateway_run.as_ref() {
        pin_tables(broker, backend, identity, &run.tables)?;
    }
    // The directory the invocation was resolved in, for reading only and confined to its own
    // mount. The grant is the instance's, so it goes with the instance: a launch given back takes
    // it along, and so does the program's end. It is granted only when it is the directory the
    // launched process works in, as the kernel keeps it: the path was opened after the shell
    // reported it, and a directory moved away and replaced at that path meanwhile is another
    // directory. A directory no grant can be made from (its handle cannot be taken again, or its
    // mount cannot be told) is granted nothing, like one that could not be opened.
    let working = working_directory_of(process.pid.get());
    if let Some(files) = backend
        .host_directory
        .get()
        .filter(|directory| {
            working.is_some_and(|working| directory.check_identity(working).is_ok())
        })
        .and_then(|directory| directory.try_clone().ok())
        .and_then(|root| {
            crate::broker::host::HostFiles::new(root, crate::broker::host::FileAccess::Read).ok()
        })
    {
        broker.grant_host_files(backend.application_instance_id, files)?;
    }
    let registration = Registration::new(
        backend.gateway.address().clone(),
        backend.profile_id.clone(),
        backend.application_instance_id,
        process.clone(),
        backend
            .directory
            .join(crate::broker::attach::CREDENTIAL_FILE),
    )
    .with_events(events_of(backend));
    let published = format!("{}framing=json_lines\n", registration.to_file());
    let registration_path = &backend.registration;
    kr_ipc::paths::write_owner_only_file(registration_path, published.as_bytes()).map_err(
        |error| BrokerError::ledger(format!("could not write the registration: {error}")),
    )?;
    #[cfg(all(feature = "testing", not(windows)))]
    {
        let armed = backend
            .admission_pause
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some((arrived, go)) = armed {
            let _ = arrived.send(());
            let _ = go.await;
        }
    }
    if let Err(error) = stream.write_frame(&admission()).await {
        // The instance and its binding are given back first, and the registration is taken down
        // after, by the caller's roll-back: whoever finds the registration gone finds nothing of
        // the launch held.
        drop(registered);
        #[cfg(all(feature = "testing", not(windows)))]
        {
            let armed = backend
                .unpublish_pause
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            if let Some((arrived, go)) = armed {
                let _ = arrived.send(());
                let _ = go.await;
            }
        }
        return Err(error);
    }
    Ok((registered, registration))
}

/// The frame a launch that was admitted is answered with.
fn admission() -> Vec<u8> {
    serde_json::json!({ "kr_launch": { "admitted": true } })
        .to_string()
        .into_bytes()
}

/// The frame a launch that could not go on is answered with in place of the frame it waits for,
/// the admission or the confirmation: the launch is not committed, and the frame says why.
fn refusal_frame(why: &str) -> Vec<u8> {
    serde_json::json!({ "kr_launch": { "committed": false, "failed": why } })
        .to_string()
        .into_bytes()
}

/// What a gateway that did not start says to the launcher and to the backend's record: the words
/// of the refused bind, from the evidence it gave, or that the gateway did not start and why. Its
/// control characters are replaced and it is cut to [`MAX_REFUSAL_BYTES`].
#[cfg(unix)]
fn gateway_failure_said(error: &BrokerError) -> String {
    let text = match error {
        // The folder this backend made goes when its session closes, with what stands at the
        // address, and a command line after this one gets a folder of its own (a second run of the
        // same invocation in this line gets this backend again, and any other run in the line runs
        // as typed): so no instruction to move the thing away is given, and no claim that kr
        // leaves it for good.
        BrokerError::Listen {
            endpoint,
            refusal: kr_ipc::listen::ListenRefusal::NotASocket { object },
        } => format!(
            "the gateway could not listen on {endpoint}: it holds {}, which kr did not make; a \
             command line you run after this one gets a new folder for its gateway, so run the \
             command again",
            object.phrase()
        ),
        BrokerError::Listen { endpoint, refusal } => format!(
            "the gateway could not listen on {}",
            refusal.said_then(endpoint, "run the command again")
        ),
        other => format!("the gateway did not start: {other}"),
    };
    said_to_launcher(&text)
}

/// A reason as it is kept and told to a launcher: its control characters replaced by spaces and cut
/// to [`MAX_REFUSAL_BYTES`].
fn said_to_launcher(text: &str) -> String {
    let cleaned: String = text
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect();
    bounded_refusal(&cleaned).to_owned()
}

/// Writes the refusal frame whole within `budget`, and says whether it did. A write that waits
/// longer, or fails, or takes only part of the frame is not claimed: the connection is let go by
/// the caller, and the launcher reads what it reads of a connection that ends.
async fn write_refusal(stream: &mut BridgeStream, why: &str, budget: std::time::Duration) -> bool {
    matches!(
        tokio::time::timeout(budget, stream.write_frame(&refusal_frame(why))).await,
        Ok(Ok(()))
    )
}

/// Tells the launcher why its launch is not committed, within what is left of this host's own
/// window, counted from the moment it read that the launcher is going: none left is no write. Says
/// whether the refusal was written whole; the launcher may have stopped waiting before it was, and
/// a write is not a claim that it was read.
#[cfg(unix)]
async fn refuse(stream: &mut BridgeStream, why: &str, going_at: tokio::time::Instant) -> bool {
    let Some(budget) = COMMIT_WINDOW
        .saturating_sub(REFUSAL_MARGIN)
        .checked_sub(going_at.elapsed())
        .filter(|left| !left.is_zero())
    else {
        return false;
    };
    write_refusal(stream, why, budget).await
}

/// The frame a launch that was committed is answered with; the launcher execs on it.
fn confirmation() -> Vec<u8> {
    serde_json::json!({ "kr_launch": { "committed": true } })
        .to_string()
        .into_bytes()
}

/// Returns the identity of the directory a process works in, as the kernel keeps it: the directory
/// object itself, whatever path names it now.
#[cfg(target_os = "linux")]
fn working_directory_of(pid: u64) -> Option<kr_transfer::authority::ObjectIdentity> {
    use std::os::unix::fs::MetadataExt as _;
    let metadata = std::fs::metadata(format!("/proc/{pid}/cwd")).ok()?;
    Some(kr_transfer::authority::ObjectIdentity {
        device: metadata.dev(),
        file_id: metadata.ino(),
    })
}

/// Returns the identity of the directory a process works in, as the kernel keeps it: the directory
/// object itself, whatever path names it now.
#[cfg(target_os = "macos")]
fn working_directory_of(pid: u64) -> Option<kr_transfer::authority::ObjectIdentity> {
    let pid = i32::try_from(pid).ok()?;
    let info: WorkingDirectories = libproc::proc_pid::pidinfo(pid, 0).ok()?;
    let stat = &info.current.vnode.stat;
    Some(kr_transfer::authority::ObjectIdentity {
        device: u64::from(stat.vst_dev),
        file_id: stat.vst_ino,
    })
}

/// Returns the path of the directory a process works in, as the kernel names it now.
#[cfg(target_os = "macos")]
pub(crate) fn working_directory_path_of(pid: u64) -> Option<std::path::PathBuf> {
    let pid = i32::try_from(pid).ok()?;
    let info: WorkingDirectories = libproc::proc_pid::pidinfo(pid, 0).ok()?;
    let path = &info.current.path;
    let end = path.iter().position(|byte| *byte == 0)?;
    let text = std::str::from_utf8(&path[..end]).ok()?;
    (!text.is_empty()).then(|| std::path::PathBuf::from(text))
}

/// No platform record of a process's working directory is read here, so none is granted.
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
const fn working_directory_of(_pid: u64) -> Option<kr_transfer::authority::ObjectIdentity> {
    None
}

/// The kernel's `struct proc_vnodepathinfo`: the current and the root directory of a process.
#[cfg(target_os = "macos")]
#[repr(C)]
struct WorkingDirectories {
    current: VnodeWithPath,
    root: VnodeWithPath,
}

/// The kernel's `struct vnode_info_path`.
#[cfg(target_os = "macos")]
#[repr(C)]
struct VnodeWithPath {
    vnode: Vnode,
    path: [u8; 1024],
}

/// The kernel's `struct vnode_info`.
#[cfg(target_os = "macos")]
#[repr(C)]
struct Vnode {
    stat: libproc::net_info::VInfoStat,
    kind: i32,
    pad: i32,
    fsid: [i32; 2],
}

#[cfg(target_os = "macos")]
impl libproc::proc_pid::PIDInfo for WorkingDirectories {
    fn flavor() -> libproc::proc_pid::PidInfoFlavor {
        libproc::proc_pid::PidInfoFlavor::VNodePathInfo
    }
}

/// The most bytes of a refusal's reason an announcement carries.
///
/// A reason names paths the platform reported, and an announcement is carried whole in every
/// subscription's answer, so it is bounded where it is made.
pub const MAX_REFUSAL_BYTES: usize = 512;

/// Returns a refusal's reason cut to [`MAX_REFUSAL_BYTES`], at a character boundary.
fn bounded_refusal(why: &str) -> &str {
    if why.len() <= MAX_REFUSAL_BYTES {
        return why;
    }
    let mut end = MAX_REFUSAL_BYTES;
    while !why.is_char_boundary(end) {
        end -= 1;
    }
    &why[..end]
}

/// Returns true for the frame a launcher writes when it is about to exec the program.
#[cfg(not(windows))]
fn is_going(frame: &[u8]) -> bool {
    serde_json::from_slice::<serde_json::Value>(frame).is_ok_and(|value| {
        value
            .get("kr_launch")
            .and_then(|launch| launch.get("going"))
            .and_then(serde_json::Value::as_bool)
            == Some(true)
    })
}

/// Announces the committed program, watches it for as long as it runs, and ends the instance and
/// announces its end when it exits.
///
/// The start is announced here rather than where the launch is committed, so the one task that
/// announces the end has announced the start before it.
async fn supervise(backend: Arc<Backend>, broker: Arc<Broker>, process: ProcessStartIdentity) {
    backend.announce_started();
    loop {
        if matches!(
            kr_ipc::identity::process_state(&process),
            kr_ipc::identity::ProcessState::Ended
        ) {
            let _ = broker.end(backend.application_instance_id);
            // The program is gone: its server is ended too, and the connection with it, unless the
            // session is closing, whose closure ends the servers once the acceptance of its close
            // has been delivered.
            #[cfg(unix)]
            backend.end_unless_closing();
            backend.retire();
            backend.announce_ended();
            return;
        }
        tokio::time::sleep(SUPERVISION_POLL).await;
    }
}

/// Ends the lines `ended` says are over: their unbound backends are retired and forgotten, and a
/// backend being launched is marked so that its rollback retires it.
fn end_lines(backends: &mut Vec<Arc<Backend>>, ended: impl Fn(PromptGeneration) -> bool) {
    backends.retain(|backend| !(ended(backend.prompt_generation) && backend.end_line()));
}

/// Returns where the added flags stand in the answered vector: the index of the one run whose
/// removal gives the typed vector.
fn added_run(typed: &[String], answered: &[String], added: &[String]) -> Option<usize> {
    if answered.len() != typed.len().checked_add(added.len())? {
        return None;
    }
    if added.is_empty() {
        return (answered == typed).then_some(0);
    }
    (0..=typed.len()).find(|&at| {
        answered.get(at..at + added.len()) == Some(added)
            && answered.get(..at) == typed.get(..at)
            && answered.get(at + added.len()..) == typed.get(at..)
    })
}

/// The file name a backend's registration is published under, which tells the launcher where the
/// added flags stand: `registration.<at>.<count>`.
fn registration_name(at: usize, count: usize) -> String {
    format!("{REGISTRATION_PREFIX}.{at}.{count}")
}

/// Refuses an executable that is not an absolute path to a regular file.
fn check_executable(executable: &str) -> std::result::Result<(), String> {
    let path = Path::new(executable);
    if !path.is_absolute() {
        return Err(format!(
            "the executable {executable:?} is not an absolute path"
        ));
    }
    if !starts_directly(path) {
        return Err(format!(
            "first hit is {executable}, a script or shim that no launcher starts, so this invocation \
             runs as typed"
        ));
    }
    let metadata = std::fs::metadata(path)
        .map_err(|error| format!("the executable {executable:?} cannot be read: {error}"))?;
    if !metadata.is_file() {
        return Err(format!("the executable {executable:?} is not a file"));
    }
    Ok(())
}

/// Whether a launcher can start `path` itself, which is what an integrated invocation's executable
/// has to be.
///
/// On Windows that is a program: an `.exe` or a `.com`. A `.cmd`, a `.bat` or a `.ps1` (the shims
/// npm puts beside an agent it installs) is run by an interpreter whose identity is not the agent's,
/// so a launch of one would name the interpreter; the invocation runs as typed. Elsewhere any file is
/// asked, and an interpreter's script is refused where the program is read.
#[must_use]
pub fn starts_directly(path: &Path) -> bool {
    !cfg!(windows)
        || path.extension().is_some_and(|extension| {
            extension.eq_ignore_ascii_case("exe") || extension.eq_ignore_ascii_case("com")
        })
}

/// Whether `path` is a regular file this account may execute: what a launcher, and an executable a
/// command resolves to, are held to wherever this host needs to know that one would run.
///
/// The kernel is asked, for this account, rather than the mode read: an execute bit for another
/// account, or one an access list withdraws, runs nothing here.
#[must_use]
pub fn runnable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|metadata| metadata.is_file()) && executable_here(path)
}

#[cfg(unix)]
fn executable_here(path: &Path) -> bool {
    rustix::fs::access(path, rustix::fs::Access::EXEC_OK).is_ok()
}

#[cfg(not(unix))]
const fn executable_here(_path: &Path) -> bool {
    true
}

/// Makes one new owner-only directory at `directory`: `Ok(false)` when the name is already taken,
/// and a directory the host cannot show is private is an error, not a success.
///
/// On Unix the directory is made and then given its mode. On Windows it is made with its own
/// protected list in the one call, so there is no moment at which it carries the list of the
/// directory above it; the name is looked for first, and a name another launch took in the instant
/// between is read back by its list like any other directory this host publishes into.
fn create_new_private_directory(directory: &Path) -> Result<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        match std::fs::create_dir(directory) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => return Ok(false),
            Err(error) => {
                return Err(BrokerError::ledger(format!(
                    "could not make {}: {error}",
                    directory.display()
                )));
            }
        }
        std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700)).map_err(
            |error| {
                BrokerError::ledger(format!(
                    "could not make {} owner-only: {error}",
                    directory.display()
                ))
            },
        )?;
    }
    #[cfg(windows)]
    {
        if directory.exists() {
            return Ok(false);
        }
        kr_ipc::paths::create_private_directory(directory).map_err(|error| {
            BrokerError::ledger(format!(
                "could not make {} owner-only: {error}",
                directory.display()
            ))
        })?;
    }
    crate::broker::process::check_private_directory(directory)?;
    Ok(true)
}

/// What the name of a session's root begins with, before its [`NAME_DIGITS`] digits.
const SESSION_ROOT_PREFIX: &str = "c";

/// The hexadecimal digits in the name of a session's root and of a backend's directory.
///
/// A backend's socket is below both, and a socket path has 103 bytes on macOS, where the runtime
/// directory by default is already 67: the two names, their separators and the socket's own name
/// have to fit in the 36 that are left. Four digits keep them at 31. The name only has to differ
/// from the ones in the same directory, and a name that is taken is drawn again. A runtime
/// directory longer than the default leaves less, and one that leaves too little is refused before
/// anything is made (`CommandBackends::refuse_a_runtime_directory_with_no_room_for_a_socket`).
const NAME_DIGITS: usize = 4;

/// Makes a new owner-only directory with a short fresh name, `prefix` then [`NAME_DIGITS`]
/// hexadecimal digits, inside `root`; a name already there is drawn again.
fn new_private_directory(root: &Path, prefix: &str) -> Result<PathBuf> {
    for _ in 0..8 {
        let name: String = kr_ipc::new_uuid()
            .to_string()
            .chars()
            .filter(char::is_ascii_hexdigit)
            .take(NAME_DIGITS)
            .collect();
        let directory = root.join(format!("{prefix}{name}"));
        if create_new_private_directory(&directory)? {
            return Ok(directory);
        }
    }
    Err(BrokerError::ledger(format!(
        "no fresh backend directory could be made in {}",
        root.display()
    )))
}

/// Refuses a process that started before `established_at`, on the clock the kernel records starts
/// on, where the platform keeps such a record.
fn started_after(process: &ProcessStartIdentity, established_at: Option<u64>) -> Result<()> {
    #[cfg(windows)]
    let started = crate::windows::lineage::monotonic_start(process).map(Some);
    #[cfg(not(windows))]
    let started = crate::questions::binding::monotonic_start(process);
    let started = started.map_err(|why| {
        BrokerError::denied(format!(
            "the kernel's record of when this process started cannot be read: {why}"
        ))
    })?;
    match (started, established_at) {
        (Some(started), Some(established)) if started >= established => Ok(()),
        (Some(_), Some(_)) => Err(BrokerError::denied(
            "this process started before this backend was established",
        )),
        _ => Err(BrokerError::denied(
            "this platform keeps no forward-only record of when a process started",
        )),
    }
}

/// Reads the clock the kernel records a process's start on, now.
///
/// Linux records a start in clock ticks since the boot, on the clock that counts a suspend.
#[cfg(target_os = "linux")]
fn forward_now() -> std::result::Result<Option<u64>, String> {
    let now = rustix::time::clock_gettime(rustix::time::ClockId::Boottime);
    let ticks = rustix::param::clock_ticks_per_second();
    let seconds = u64::try_from(now.tv_sec).ok();
    let nanoseconds = u64::try_from(now.tv_nsec).ok();
    Ok(seconds.zip(nanoseconds).map(|(seconds, nanoseconds)| {
        seconds
            .saturating_mul(ticks)
            .saturating_add(nanoseconds.saturating_mul(ticks) / 1_000_000_000)
    }))
}

/// Reads the clock the kernel records a process's start on, now.
///
/// macOS records a start as the host's absolute time at the fork, in the units
/// `mach_absolute_time` reads.
#[cfg(target_os = "macos")]
#[expect(
    unsafe_code,
    reason = "mach_absolute_time takes nothing, touches no memory and cannot fail; it is the \
              clock the kernel's record of a process's start is on, and nothing safe reads it"
)]
#[expect(
    deprecated,
    reason = "libc points at a separate crate for the Mach calls, and this one call is all the \
              worker makes"
)]
fn forward_now() -> std::result::Result<Option<u64>, String> {
    // SAFETY: the function takes no argument and reads a counter; it has no precondition.
    Ok(Some(unsafe { libc::mach_absolute_time() }))
}

/// Reads the clock the kernel records a process's start on, now.
///
/// Windows records a start as the kernel's interrupt time, which counts sleep and never goes back
/// within a boot: the start of a process is the interrupt time when it was created.
#[cfg(windows)]
fn forward_now() -> std::result::Result<Option<u64>, String> {
    crate::windows::lineage::interrupt_now().map(Some)
}

/// This platform records no start on a clock that only moves forward.
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
const fn forward_now() -> std::result::Result<Option<u64>, String> {
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// KR-REQ-12.07: the frame a launch that could not go on is answered with is never taken for a
    /// commit, and carries its reason as the launcher reads it.
    #[cfg(unix)]
    #[test]
    fn a_refusal_frame_is_never_a_commit() {
        let frame = refusal_frame("the gateway \"did not\" start");
        let value: serde_json::Value = serde_json::from_slice(&frame).expect("a JSON frame");
        assert_eq!(value["kr_launch"]["committed"], false, "{value}");
        assert_eq!(
            value["kr_launch"]["failed"], "the gateway \"did not\" start",
            "{value}"
        );
        assert_ne!(frame, confirmation());
        assert!(!is_going(&frame));
        let committed = serde_json::from_slice::<serde_json::Value>(&confirmation())
            .expect("a JSON frame")["kr_launch"]["committed"]
            .as_bool();
        assert_eq!(committed, Some(true), "the confirmation is the commit");
    }

    /// KR-REQ-12.07: a gateway that could not bind its socket says where, and why, from the
    /// evidence the bind gave; any other failure says the gateway did not start and what stopped
    /// it; and both are one line, cut to the bound.
    #[cfg(unix)]
    #[test]
    fn a_gateway_that_did_not_start_says_why_in_one_bounded_line() {
        use kr_ipc::listen::{ListenRefusal, ObjectKind};

        let bind = BrokerError::Listen {
            endpoint: "/run/kr/gw.sock".to_owned(),
            refusal: ListenRefusal::NotASocket {
                object: ObjectKind::File,
            },
        };
        assert_eq!(
            gateway_failure_said(&bind),
            "the gateway could not listen on /run/kr/gw.sock: it holds a file, which kr did not \
             make; a command line you run after this one gets a new folder for its gateway, so \
             run the command again"
        );
        let held = BrokerError::Listen {
            endpoint: "/run/kr/gw.sock".to_owned(),
            refusal: ListenRefusal::Occupied,
        };
        assert_eq!(
            gateway_failure_said(&held),
            "the gateway could not listen on /run/kr/gw.sock: a socket already occupies it; run \
             the command again"
        );
        let other = gateway_failure_said(&BrokerError::UpstreamUnavailable {
            detail: "the server\nwas \u{1b}[31mnot started".to_owned(),
        });
        assert!(other.starts_with("the gateway did not start: "), "{other}");
        assert!(!other.contains("could not listen"), "{other}");
        assert!(
            other.chars().all(|character| !character.is_control()),
            "{other:?}"
        );
        let long = gateway_failure_said(&BrokerError::UpstreamUnavailable {
            detail: "\u{e9}".repeat(600),
        });
        assert!(long.len() <= MAX_REFUSAL_BYTES, "{}", long.len());
        assert!(long.starts_with("the gateway did not start: "), "{long}");
    }

    /// KR-REQ-12.07: the reason a refused launch is kept and told with is one line of at most
    /// [`MAX_REFUSAL_BYTES`] bytes, whatever the refusal's own text holds, and a presentation
    /// whose credential did not authenticate is neither kept nor told.
    #[tokio::test]
    async fn a_refused_launch_s_reason_is_one_cut_line_where_it_is_kept_and_told() {
        use kr_protocol::gateway::NativeFraming;
        use tokio::io::AsyncReadExt as _;

        let stream_of = || {
            let (here, there) = tokio::io::duplex(1 << 16);
            let (reader, writer) = tokio::io::split(here);
            (
                BridgeStream::new(
                    Box::new(reader),
                    Box::new(writer),
                    Vec::new(),
                    Framing::new(NativeFraming::JsonLines),
                ),
                there,
            )
        };
        let own = format!(
            "the file\ncould not be read\u{1b}[31m: {}",
            "\u{e9}".repeat(600)
        );

        let (mut stream, mut there) = stream_of();
        let record = Mutex::new(None);
        let returned = deny(&record, &mut stream, true, BrokerError::denied(own.clone())).await;
        assert_eq!(returned.to_string(), own, "the refusal itself is returned");
        let kept = record
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .expect("the reason is kept");
        assert!(kept.len() <= MAX_REFUSAL_BYTES, "{}", kept.len());
        assert!(kept.starts_with("the file could not be read "), "{kept}");
        assert!(
            kept.chars().all(|character| !character.is_control()),
            "{kept:?}"
        );
        drop(stream);
        let mut written = Vec::new();
        there.read_to_end(&mut written).await.expect("the frame");
        let line = written.strip_suffix(b"\n").expect("one line");
        assert!(!line.contains(&b'\n'), "one line");
        let frame: serde_json::Value = serde_json::from_slice(line).expect("a frame");
        assert_eq!(frame["kr_launch"]["committed"], false, "{frame}");
        assert_eq!(
            frame["kr_launch"]["failed"],
            kept.as_str(),
            "the same words"
        );

        let (mut stream, mut there) = stream_of();
        let record = Mutex::new(None);
        deny(&record, &mut stream, false, BrokerError::denied(own)).await;
        assert!(
            record
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_none(),
            "nothing is kept for a credential that did not authenticate"
        );
        drop(stream);
        let mut written = Vec::new();
        there.read_to_end(&mut written).await.expect("the end");
        assert!(written.is_empty(), "and nothing is told: {written:?}");
    }

    /// KR-REQ-12.07: a refusal that the connection takes whole is written whole, and one that it
    /// cannot take in the time given, or that has no time left, is not claimed. The clock is
    /// paused, so the windows are counted exactly.
    #[cfg(unix)]
    #[tokio::test(start_paused = true)]
    async fn a_refusal_that_cannot_be_written_in_time_is_not_claimed() {
        use kr_protocol::gateway::NativeFraming;
        use tokio::io::AsyncReadExt as _;

        let stream_of = |capacity| {
            let (here, there) = tokio::io::duplex(capacity);
            let (reader, writer) = tokio::io::split(here);
            (
                BridgeStream::new(
                    Box::new(reader),
                    Box::new(writer),
                    Vec::new(),
                    Framing::new(NativeFraming::JsonLines),
                ),
                there,
            )
        };

        let (mut roomy, mut there) = stream_of(1 << 16);
        assert!(write_refusal(&mut roomy, "why", std::time::Duration::from_secs(5)).await);
        let mut written = vec![0_u8; refusal_frame("why").len() + 1];
        there.read_exact(&mut written).await.expect("the frame");
        assert_eq!(&written[..written.len() - 1], &refusal_frame("why")[..]);
        assert_eq!(written.last(), Some(&b'\n'), "one line");

        // A connection that takes eight bytes and is never read from: the write stays pending.
        let (mut full, _unread) = stream_of(8);
        assert!(
            !write_refusal(&mut full, "why", std::time::Duration::from_millis(100)).await,
            "a write that waits past its budget is not claimed"
        );

        // A window part used up leaves the rest of it, less the margin, and a write that waits
        // past that is not claimed: a second of the two is gone, so seven hundred and fifty
        // milliseconds are left.
        // The peer takes what was written at nine hundred milliseconds, after the seven hundred
        // and fifty that are left and before the seventeen hundred and fifty of a whole window
        // less its margin: a write that ran on past what is left would finish and be claimed.
        let (mut part, mut unread) = stream_of(8);
        let begun = tokio::time::Instant::now();
        let going_at = begun
            .checked_sub(std::time::Duration::from_secs(1))
            .expect("the clock has run for a second");
        let reader = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(900)).await;
            let _ = tokio::io::copy(&mut unread, &mut tokio::io::sink()).await;
        });
        assert!(
            !refuse(&mut part, "why", going_at).await,
            "a write that waits past what is left of the window is not claimed"
        );
        assert_eq!(
            begun.elapsed(),
            COMMIT_WINDOW - REFUSAL_MARGIN - std::time::Duration::from_secs(1),
            "it waited for what was left, and no longer"
        );
        reader.abort();

        // A window already used up leaves no budget, and nothing is written.
        let (mut late, mut there) = stream_of(1 << 16);
        let long_ago = tokio::time::Instant::now()
            .checked_sub(COMMIT_WINDOW)
            .expect("the clock has run for the window");
        assert!(!refuse(&mut late, "why", long_ago).await);
        drop(late);
        let mut rest = Vec::new();
        there
            .read_to_end(&mut rest)
            .await
            .expect("reads to its end");
        assert!(rest.is_empty(), "nothing was written: {rest:?}");
    }

    /// A file is runnable only where this account may execute it: a mode that lets only another
    /// account execute it, or nobody, is not, and neither is a directory.
    #[cfg(unix)]
    #[test]
    fn a_file_is_runnable_only_where_this_account_may_execute_it() {
        use std::os::unix::fs::PermissionsExt as _;
        let directory = std::env::temp_dir().join(format!("kr-runnable-{}", kr_ipc::new_uuid()));
        std::fs::create_dir_all(&directory).expect("a directory");
        let program = directory.join("program");
        std::fs::write(&program, [0x7f, b'E', b'L', b'F']).expect("a program");
        let mut modes = vec![(0o700, true), (0o755, true), (0o600, false)];
        // The superuser may execute a file any execute bit allows, so only an ordinary account
        // has a mode that lets another account execute a file and not itself.
        if !rustix::process::geteuid().is_root() {
            modes.extend([(0o601, false), (0o610, false)]);
        }
        for (mode, expected) in modes {
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(mode))
                .expect("its mode");
            assert_eq!(runnable(&program), expected, "mode {mode:o}");
        }
        assert!(!runnable(&directory), "a directory is not runnable");
        assert!(!runnable(&directory.join("absent")), "nor is nothing");
        let _ = std::fs::remove_dir_all(&directory);
    }

    /// A backend's directory is made owner-only and is read back as such, and a name that is taken
    /// is drawn again rather than shared: the directories two backends get are two.
    #[test]
    fn a_backend_directory_is_made_owner_only_and_is_not_shared() {
        let root = std::env::temp_dir().join(format!("kr-backend-{}", kr_ipc::new_uuid()));
        kr_ipc::paths::create_private_directory(&root).expect("a private root");
        let first = new_private_directory(&root, "c").expect("a backend directory");
        let second = new_private_directory(&root, "c").expect("another backend directory");
        assert_ne!(first, second);
        for directory in [&first, &second] {
            assert!(directory.starts_with(&root));
            crate::broker::process::check_private_directory(directory)
                .expect("a directory this host made is owner-only");
        }
        assert!(
            !create_new_private_directory(&first).expect("a taken name is not an error"),
            "a name that is taken is not made again"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    fn summary() -> kr_protocol::projection::AgentInstanceSummary {
        kr_protocol::projection::AgentInstanceSummary {
            application_instance_id: ApplicationInstanceId::new(Uuid::from_bytes([3; 16])),
            plugin_id: kr_protocol::scalars::Nullable::null(),
            profile_id: kr_protocol::scalars::Nullable::null(),
            mode: IntegrationMode::NativeBridge,
            bypass: kr_protocol::scalars::Nullable::null(),
            started_at: kr_protocol::scalars::TimestampMs::new(1),
            ended_at: kr_protocol::scalars::Nullable::null(),
            refusal: kr_protocol::scalars::Nullable::null(),
        }
    }

    /// KR-REQ-12.07: an instance's end is final and carries the refusal that stood; a refusal found
    /// before the start goes out with the start, a reason goes out once, and nothing goes out after
    /// the end, whichever task finds it.
    #[test]
    fn kr_req_12_07_an_instance_s_end_is_final_and_carries_the_refusal_that_stood() {
        let mut announced = Announced::default();
        assert!(
            announced.refuse("first").is_none(),
            "nothing is announced before the start"
        );
        let started = announced.start(summary()).expect("the start");
        assert_eq!(started.refusal.as_ref().map(String::as_str), Some("first"));
        assert!(
            announced.start(summary()).is_none(),
            "the start goes out once"
        );
        let refused = announced.refuse("second").expect("a new reason");
        assert_eq!(refused.refusal.as_ref().map(String::as_str), Some("second"));
        assert!(
            announced.refuse("second").is_none(),
            "a reason goes out once"
        );
        let ended = announced
            .end(kr_protocol::scalars::TimestampMs::new(9))
            .expect("the end");
        assert!(ended.ended_at.is_present());
        assert_eq!(ended.refusal.as_ref().map(String::as_str), Some("second"));
        assert!(
            announced.refuse("third").is_none(),
            "a refusal found after the end is not announced"
        );
        assert!(
            announced
                .end(kr_protocol::scalars::TimestampMs::new(10))
                .is_none(),
            "the end goes out once"
        );
    }

    /// KR-REQ-12.07: an instance whose end was decided before its start was announced, as a session
    /// that closes before the supervision first runs decides it, is never announced as started.
    #[test]
    fn kr_req_12_07_an_end_before_the_start_announces_nothing() {
        let mut announced = Announced::default();
        assert!(
            announced
                .end(kr_protocol::scalars::TimestampMs::new(9))
                .is_none()
        );
        assert!(
            announced.start(summary()).is_none(),
            "a start after the end is not announced"
        );
    }

    /// A refusal's reason is cut at a character boundary within its bound.
    #[test]
    fn a_long_refusal_is_cut_at_a_character_boundary() {
        let long = "é".repeat(MAX_REFUSAL_BYTES);
        let cut = bounded_refusal(&long);
        assert!(cut.len() <= MAX_REFUSAL_BYTES);
        assert!(cut.len() >= MAX_REFUSAL_BYTES - 1);
        assert_eq!(bounded_refusal("short"), "short");
    }

    fn registration() -> Arc<Registration> {
        Arc::new(Registration::new(
            crate::broker::listener::ListenerAddress::PrivateSocket(PathBuf::from(
                "/run/kr/c/a/a-1.sock",
            )),
            LaunchProfileId::new("lp-1").expect("valid"),
            ApplicationInstanceId::new(Uuid::from_bytes([2; 16])),
            ProcessStartIdentity::new(
                41,
                kr_protocol::identity::ProcessStartSource::MacosProcBsdInfo,
                900,
            ),
            PathBuf::from("/run/kr/c/a/credential"),
        ))
    }

    /// A bridge that arrives while its launch is being committed waits for the commit and is then
    /// admitted against the registration; one that arrives while a launch is rolled back, or to a
    /// backend no launch holds, is not.
    #[tokio::test]
    async fn a_bridge_waits_for_the_launch_being_committed() {
        let (state, _) = tokio::sync::watch::channel(BackendState::Launching);
        let waiting = {
            let state = state.clone();
            tokio::spawn(async move { committed(&state, std::time::Duration::from_secs(5)).await })
        };
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(
            !waiting.is_finished(),
            "it waits while the launch is being committed"
        );
        state.send_replace(BackendState::Committed(registration()));
        assert!(
            waiting.await.expect("joins").is_some(),
            "and is admitted against the committed launch"
        );

        let (state, _) = tokio::sync::watch::channel(BackendState::Launching);
        let waiting = {
            let state = state.clone();
            tokio::spawn(async move { committed(&state, std::time::Duration::from_secs(5)).await })
        };
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        state.send_replace(BackendState::Unbound);
        assert!(
            waiting.await.expect("joins").is_none(),
            "a launch rolled back admits no bridge"
        );

        let (state, _) = tokio::sync::watch::channel(BackendState::Unbound);
        assert!(
            committed(&state, std::time::Duration::from_secs(5))
                .await
                .is_none(),
            "a backend no launch holds admits no bridge"
        );
    }

    fn words(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| (*part).to_owned()).collect()
    }

    #[test]
    fn the_added_flags_are_found_where_they_stand() {
        let added = words(&["--flag", "value"]);
        assert_eq!(
            added_run(
                &words(&["claude", "--", "prompt"]),
                &words(&["claude", "--flag", "value", "--", "prompt"]),
                &added
            ),
            Some(1)
        );
        assert_eq!(
            added_run(
                &words(&["claude", "-p"]),
                &words(&["claude", "-p", "--flag", "value"]),
                &added
            ),
            Some(2)
        );
        assert_eq!(
            added_run(&words(&["claude"]), &words(&["claude"]), &[]),
            Some(0),
            "nothing added"
        );
        assert_eq!(
            added_run(
                &words(&["claude", "-p"]),
                &words(&["claude", "--flag", "-p", "value"]),
                &added
            ),
            None,
            "not one run"
        );
        assert_eq!(
            added_run(
                &words(&["claude", "-p"]),
                &words(&["claude", "-q", "--flag", "value"]),
                &added
            ),
            None,
            "not the typed vector around it"
        );
        assert_eq!(registration_name(3, 2), "registration.3.2");
    }

    /// A retirement waits for a confirmation being written, and withholds one not yet begun; a
    /// retired backend is not committed.
    #[test]
    fn retirement_and_the_confirmation_exclude_each_other() {
        let lifecycle = Arc::new(Lifecycle::new(BackendState::Launching));
        assert!(lifecycle.commit(registration(), || {}));
        let (writing, written) = std::sync::mpsc::channel();
        let (finish, finished) = std::sync::mpsc::channel::<()>();
        let confirming = {
            let lifecycle = Arc::clone(&lifecycle);
            std::thread::spawn(move || {
                lifecycle.confirm(|| {
                    let _ = writing.send(());
                    let _ = finished.recv();
                    "written"
                })
            })
        };
        written.recv().expect("the confirmation is being written");
        let retiring = {
            let lifecycle = Arc::clone(&lifecycle);
            std::thread::spawn(move || lifecycle.retire())
        };
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(
            !retiring.is_finished(),
            "the retirement waits for the confirmation being written"
        );
        let _ = finish.send(());
        assert_eq!(confirming.join().expect("joins"), Some("written"));
        retiring.join().expect("joins");
        assert_eq!(
            lifecycle.confirm(|| "written"),
            None,
            "a retired backend confirms nothing"
        );
        assert!(
            !lifecycle.commit(registration(), || panic!(
                "nothing is run for a retired backend"
            )),
            "and commits nothing"
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn a_launcher_says_it_is_going_in_one_frame() {
        assert!(is_going(br#"{"kr_launch":{"going":true}}"#));
        assert!(!is_going(br#"{"kr_launch":{"going":false}}"#));
        assert!(!is_going(br#"{"kr_launch":{}}"#));
        assert!(!is_going(b"going"));
    }

    #[test]
    fn a_launcher_names_the_program_it_created_and_the_directory_it_works_in() {
        assert_eq!(
            going_of(br#"{"kr_launch":{"going":true,"program":4242,"directory":"C:\\work"}}"#),
            Ok(Going::Program {
                pid: 4242,
                directory: Some("C:\\work".to_owned())
            })
        );
        assert_eq!(
            going_of(br#"{"kr_launch":{"going":true,"program":7}}"#),
            Ok(Going::Program {
                pid: 7,
                directory: None
            }),
            "a directory the launcher could not read is not a refusal to go"
        );
        for refused in [
            &br#"{"kr_launch":{"going":true}}"#[..],
            br#"{"kr_launch":{"going":true,"program":"4"}}"#,
            br#"{"kr_launch":{"going":true,"program":99999999999}}"#,
            br#"{"kr_launch":{}}"#,
            br#"{"other":{"going":true}}"#,
            b"going",
        ] {
            assert!(going_of(refused).is_err(), "{refused:?}");
        }
    }

    #[test]
    fn a_launcher_that_declines_says_why_and_a_long_reason_is_cut() {
        assert_eq!(
            going_of(br#"{"kr_launch":{"going":false,"declined":"the job limits the desktop"}}"#),
            Ok(Going::Declined("the job limits the desktop".to_owned()))
        );
        let long = "x".repeat(2_000);
        let frame = format!(r#"{{"kr_launch":{{"going":false,"declined":"{long}"}}}}"#);
        let Ok(Going::Declined(why)) = going_of(frame.as_bytes()) else {
            panic!("a decline");
        };
        assert!(why.len() <= MAX_REFUSAL_BYTES, "{}", why.len());
        assert!(matches!(
            going_of(br#"{"kr_launch":{"going":false}}"#),
            Ok(Going::Declined(_))
        ));
    }

    #[test]
    fn a_launcher_says_it_resumed_the_program_in_one_frame() {
        assert!(is_resumed(br#"{"kr_launch":{"resumed":true}}"#));
        assert!(!is_resumed(br#"{"kr_launch":{"resumed":false}}"#));
        assert!(!is_resumed(br#"{"kr_launch":{"going":true}}"#));
        assert!(!is_resumed(b"resumed"));
    }
}
