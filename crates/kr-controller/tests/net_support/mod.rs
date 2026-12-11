//! A control daemon on the network and a device that really pairs with it.
//!
//! What this gives a suite is the pair of doors: the environment's owner on a local socket, and a
//! paired device on an authorised iroh connection, both speaking to the same daemon. It starts no
//! worker of its own, so it serves the methods the daemon answers itself; a suite that needs a
//! session starts a worker in this process ([`worker`]) or a worker process, and a worker process
//! belongs with the suites `scripts/end-to-end.sh` runs.
//!
//! Everything here is on the internal disk: the environment is a temporary host tree and the
//! repositories a project test builds live in a temporary directory beside it.

#![allow(dead_code)]

pub mod connect_report;
pub mod environment;
pub mod lane;
pub mod pairing;
pub mod room;
pub mod typing;
pub mod worker;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use iroh::{Endpoint, EndpointAddr};
use kr_client::session::Session;
use kr_client::transport::NetworkTransport;
use kr_controller::service::net::config::NetworkSettings;
use kr_controller::service::net::devices::DeviceRecord;
use kr_controller::service::net::{self, Network, NetworkSetup};
use kr_controller::service::{Clocks, Controller, ControllerSetup, WallClock};
use kr_controller::supervision::{LaunchOutcome, WorkerLaunch, WorkerSupervisor};
use kr_crypto::connect::PairedPeer;
use kr_crypto::keys::DeviceKeys;
use kr_crypto::store::{MemoryStore, StoreSelection, open_store_in};
use kr_ipc::client::LocalClient;
use kr_ipc::endpoint::Listener;
use kr_ipc::verify::ControllerIdentity;
use kr_pairing::direct::CandidateIdentity;
use kr_protocol::envelope::ActionTarget;
use kr_protocol::error::ProtocolError;
use kr_protocol::grant::{EnvironmentSelector, GrantExpiry, HistoryScope, SessionSelector};

/// The isolated runner checks the real ancestors of HOME before it enters its UID namespace.
/// Every other runner checks the entire path as part of each lookup.
#[cfg(unix)]
pub fn program_root<'a>(host: &Host, private: &'a kr_ipc::testing::PrivateTempDir) -> &'a Path {
    #[cfg(debug_assertions)]
    if let Some(value) = std::env::var_os("KR_TEST_PRIVATE_PROGRAM_ROOT") {
        assert_eq!(value, "1");
        assert_eq!(private.path().parent(), std::env::home_dir().as_deref());
        kr_controller::testing::set_program_root(host.controller(), private);
        return private.path();
    }
    #[cfg(not(debug_assertions))]
    let _ = (host, private);
    Path::new(kr_client::writers::ROOT)
}

/// How long the support waits for work that correct code does at speed, before it takes the wait for
/// hung. A test process or a machine that stalls for a minute freezes the work and the clock's
/// reading of it alike, so a wait that is shorter than a stall ends a case that has no fault. The
/// figure ends a case that a fault keeps and decides no assertion.
pub const LONG_WAIT: Duration = kr_controller::testing::ENVIRONMENT_HANDOVER_DEADLINE;
use kr_protocol::identity::BootIdentity;
use kr_protocol::ids::{
    ActionId, BuildId, DeviceId, DeviceKeyRevision, EnvironmentId, GrantId, SessionEpoch, SessionId,
};
use kr_protocol::invitation::InviteGrantKind;
use kr_protocol::local::LocalClientKind;
use kr_protocol::method::Method;
use kr_protocol::pairing::{DeviceName, DevicePlatform, ProposedGrant};
use kr_protocol::preauth::{PairStatusParams, PairStatusResult};
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::{CanonicalSet, Nullable};
use kr_protocol::sharing::{
    AuthorityNotice, GrantCreateParams, GrantCreateResult, GrantRedeemParams, RoleSelection,
    SessionRole,
};
use kr_transport::config::EndpointConfig;
use kr_transport::handshake::LocalIdentity;

/// Writes the configuration document an environment's daemon reads when it starts.
pub fn write_document(
    temp: &kr_ipc::testing::TempHost,
    document: &kr_protocol::hostinfo::configuration::ConfigurationDocument,
) {
    write_document_bytes(
        temp,
        kr_protocol::hostinfo::configuration::contents(document).as_bytes(),
    );
}

/// Writes `text` as the configuration document, where the document is kept.
pub fn write_document_text(temp: &kr_ipc::testing::TempHost, text: &str) {
    write_document_bytes(temp, text.as_bytes());
}

/// Writes a configuration document this host cannot use, where the document is kept.
pub fn write_unusable_document(temp: &kr_ipc::testing::TempHost) {
    write_document_bytes(temp, b"{ this is not a configuration document");
}

fn write_document_bytes(temp: &kr_ipc::testing::TempHost, contents: &[u8]) {
    let environment = temp.environment();
    let path = kr_protocol::hostinfo::configuration::document_path(
        environment.state_dir(),
        environment.state_root(),
        environment.environment_id(),
    );
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("the state directory");
    }
    kr_ipc::paths::write_owner_only_file(&path, contents).expect("the configuration document");
}

/// Where the managed account service stands for a daemon a suite starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AccountAt {
    /// At its own fixed origin, which a suite's stand-in is not at.
    Managed,
    /// At the voice broker the configuration document names, as a deployment that serves both from
    /// one origin does: a suite stands its service up there.
    Broker,
    /// At an origin the suite names, whatever the document's broker is: a host whose broker moved
    /// while the account service stayed where it was.
    Origin(String),
}

/// The voice broker the configuration document of `temp` names, when it names one.
fn broker_of(temp: &kr_ipc::testing::TempHost) -> Option<String> {
    let environment = temp.environment();
    let path = kr_protocol::hostinfo::configuration::document_path(
        environment.state_dir(),
        environment.state_root(),
        environment.environment_id(),
    );
    let bytes = std::fs::read(path).ok()?;
    kr_protocol::hostinfo::configuration::load(Some(&bytes))
        .document
        .and_then(|document| document.voice.broker_origin().map(str::to_owned))
}

/// A supervisor that starts nothing. These suites create no sessions.
#[derive(Debug)]
pub struct RefusingSupervisor;

impl WorkerSupervisor for RefusingSupervisor {
    fn start(&self, _launch: &WorkerLaunch) -> LaunchOutcome {
        LaunchOutcome::NotStarted {
            detail: "this test starts no workers".to_owned(),
        }
    }

    fn describe(&self) -> &'static str {
        "a supervisor that starts nothing"
    }
}

/// The build identity every party in these suites presents.
#[must_use]
pub fn build() -> BuildId {
    BuildId::new("kr-test/0").expect("a build identifier")
}

/// An endpoint bound to the loopback interface, so nothing leaves this machine.
#[must_use]
pub fn loopback() -> EndpointConfig {
    EndpointConfig {
        bind_addr: Some("127.0.0.1:0".parse().expect("a loopback address")),
        ..EndpointConfig::default()
    }
}

/// Returns once a datagram socket can be bound to `address`. A daemon that stood on an address and
/// was shut down does not free it at once: the endpoint closes its sockets only when the last handle
/// on it is dropped, and the tasks the shutdown ended drop theirs when the runtime next runs them.
/// A daemon started on that address before then fails to bind it. Another program can bind the
/// address after this returns: a daemon that then cannot bind it is started again
/// ([`Host::start_on`]).
///
/// # Panics
///
/// Panics when the address stays taken for [`LONG_WAIT`], or cannot be bound for another reason.
async fn until_the_address_is_free(address: std::net::SocketAddr) {
    let deadline = std::time::Instant::now() + LONG_WAIT;
    loop {
        match std::net::UdpSocket::bind(address) {
            Ok(socket) => {
                drop(socket);
                return;
            }
            Err(error)
                if error.kind() == std::io::ErrorKind::AddrInUse
                    && std::time::Instant::now() < deadline =>
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Err(error) => panic!("the daemon's address {address} cannot be bound: {error}"),
        }
    }
}

/// How many times a daemon is started on an address it was given, and has to have, when the address
/// is held by another program each time.
const BIND_TRIES: u32 = 5;

/// Lets a stopped daemon go. Each connection's task holds the daemon, and the daemon holds its
/// environment's lock until the last of them ends. Ending the loops that serve the clients ends the
/// tasks, at the runtime's next turns, whether or not a client is still connected. The bound only
/// ends a daemon that a fault keeps, and it is as long as a start is given to take over an
/// environment that is still held ([`kr_controller::testing::ENVIRONMENT_HANDOVER_DEADLINE`]): a
/// machine that stalls for a few seconds while a task still holds the daemon does not end the case.
///
/// # Panics
///
/// Panics when the daemon is still held that long after the call.
async fn let_go(controller: Arc<Controller>) {
    // This handle is let go first: a task that holds the daemon only while something else does
    // ends when this is the only thing besides such tasks that holds it.
    let daemon = Arc::downgrade(&controller);
    drop(controller);
    let deadline =
        std::time::Instant::now() + kr_controller::testing::ENVIRONMENT_HANDOVER_DEADLINE;
    while daemon.strong_count() > 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "the stopped daemon is still held in {} places",
            daemon.strong_count()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// What the transport says when the sockets of its endpoint cannot be bound, which is the one way a
/// held address makes a bind fail. Its other bind failures (the QUIC endpoint, the network monitor,
/// the TLS configuration) are not words of a held address.
const SOCKETS_NOT_BOUND: &str = "Failed to bind sockets";

/// The address a suite gave the daemon, when the daemon did not join the network because it could
/// not bind the sockets for that address. Only an address a device holds can be refused: a port the
/// system chooses cannot. Any other failure to join is no sign of a held address.
fn held_address(
    settings: &NetworkSettings,
    error: &impl std::fmt::Display,
) -> Option<std::net::SocketAddr> {
    let address = settings
        .endpoint
        .bind_addr
        .filter(|address| address.port() != 0)?;
    let said = error.to_string();
    (said.contains("could not be bound") && said.contains(SOCKETS_NOT_BOUND)).then_some(address)
}

/// One daemon, its local endpoint and its network, with a temporary environment of its own.
pub struct Host {
    controller: Arc<Controller>,
    network: Network,
    pub environment_id: EnvironmentId,
    endpoint: kr_ipc::paths::Endpoint,
    clients: tokio::task::JoinHandle<kr_controller::error::Result<()>>,
    _ending: kr_ipc::testing::Serving,
    /// The owner device the host was bootstrapped with.
    pub owner: Option<DeviceRecord>,
    /// That device's own endpoint and keys, for a suite that connects it.
    pub owner_device: Option<Device>,
    /// The rendezvous service this host offers codes through, in this process.
    pub room: room::TestRoom,
    /// The network settings the host was started with, which a restart keeps.
    settings: NetworkSettings,
    /// Where the account service stands for it, which a restart keeps.
    account_at: AccountAt,
    /// Where the host keeps its network keys, which a restart keeps: the same endpoint comes back.
    secrets: Arc<MemoryStore>,
    /// The clocks the daemon measures time on, which a restart keeps.
    clocks: Clocks,
    /// The boot a suite chose for the daemon, when it did not leave that to the machine; a restart
    /// keeps it.
    boot: Option<BootIdentity>,
    /// What else the host was started with, which a restart keeps.
    waits: Waits,
    /// When the start of this daemon returned, which a failed connect reports its age from.
    started: std::time::Instant,
    // Declared last: the directory is removed after every field above has let go of its files.
    temp: kr_ipc::testing::TempHost,
    work: kr_ipc::testing::PrivateTempDir,
}

/// A wall clock a suite moves by hand: the machine's own, and the time added to it.
#[derive(Clone, Debug, Default)]
pub struct MovedWall(Arc<std::sync::atomic::AtomicU64>);

impl MovedWall {
    /// A clock that reads the machine's own until it is moved.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Moves the clock `by` forward.
    pub fn advance(&self, by: Duration) {
        self.0.fetch_add(
            u64::try_from(by.as_millis()).unwrap_or(u64::MAX),
            std::sync::atomic::Ordering::SeqCst,
        );
    }

    /// Moves the clock `by` back, as a clock that was set wrong is put right.
    pub fn rewind(&self, by: Duration) {
        let by = u64::try_from(by.as_millis()).unwrap_or(u64::MAX);
        let _ = self.0.fetch_update(
            std::sync::atomic::Ordering::SeqCst,
            std::sync::atomic::Ordering::SeqCst,
            |moved| Some(moved.saturating_sub(by)),
        );
    }

    /// The time this clock reads, in UTC milliseconds.
    #[must_use]
    pub fn now_ms(&self) -> u64 {
        kr_ipc::now_ms().get() + self.0.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The daemon's clocks with this wall clock.
    #[must_use]
    pub fn clocks(&self) -> Clocks {
        let moved = Arc::clone(&self.0);
        Clocks {
            wall: WallClock::from_fn(move || {
                kr_ipc::now_ms().get() + moved.load(std::sync::atomic::Ordering::SeqCst)
            }),
            ..Clocks::system()
        }
    }
}

/// The clocks of a daemon a suite takes forward by hand, and a way to take both past a day.
///
/// Both run with the machine's own, as a running host's do: a daemon that restarts finds the wall
/// clock where the boot clock says it must be, and a wall clock that stood still while the machine
/// ran would be one that went backwards. The suite adds what it moves them by, as a machine that
/// slept past the end of a grant reads them. [`Moved::standing`] is the exception: its continuous
/// clock reads only what the suite adds.
#[derive(Clone, Debug)]
pub struct Moved {
    wall_ahead_ms: Arc<std::sync::atomic::AtomicU64>,
    continuous_ahead_ns: Arc<std::sync::atomic::AtomicU64>,
}

/// A continuous clock taken forward by what a suite adds to it: the machine's own, which counts
/// the real time that passes as well, or one that stands still and reads only what the suite added.
#[derive(Debug)]
struct ContinuousAhead {
    machine: Option<kr_transport::clock::SystemContinuousClock>,
    ahead_ns: Arc<std::sync::atomic::AtomicU64>,
}

impl kr_transport::clock::ContinuousClock for ContinuousAhead {
    fn now(&self) -> kr_transport::clock::ContinuousInstant {
        let now = match &self.machine {
            Some(machine) => kr_transport::clock::ContinuousClock::now(machine),
            None => {
                kr_transport::clock::ContinuousClock::now(&kr_transport::clock::ManualClock::new())
            }
        };
        let ahead = Duration::from_nanos(self.ahead_ns.load(std::sync::atomic::Ordering::Acquire));
        now.checked_add(ahead).unwrap_or(now)
    }
}

impl Moved {
    /// Clocks that read the machine's own until they are moved, and the handle that moves them.
    #[must_use]
    pub fn new() -> (Self, Clocks) {
        Self::on(Some(kr_transport::clock::SystemContinuousClock::new()))
    }

    /// As [`Self::new`], with a continuous clock that stands still until it is moved: the time it
    /// counts is exactly what the suite adds to it, however long the machine takes in between. A
    /// suite whose assertions are about how much time passed uses it, so that a machine that is
    /// busy cannot add seconds to what the suite moved the clock by. The wall clock still reads
    /// the machine's own, so a daemon's dealings with what is signed in real time are as they are
    /// on a running host, and no reading of it decides what the suite asserts.
    #[must_use]
    pub fn standing() -> (Self, Clocks) {
        Self::on(None)
    }

    fn on(machine: Option<kr_transport::clock::SystemContinuousClock>) -> (Self, Clocks) {
        let wall_ahead_ms = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let continuous_ahead_ns = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let clocks = Clocks {
            continuous: Arc::new(ContinuousAhead {
                machine,
                ahead_ns: Arc::clone(&continuous_ahead_ns),
            }),
            wall: WallClock::from_fn({
                let wall_ahead_ms = Arc::clone(&wall_ahead_ms);
                move || {
                    kr_ipc::now_ms().get() + wall_ahead_ms.load(std::sync::atomic::Ordering::SeqCst)
                }
            }),
        };
        (
            Self {
                wall_ahead_ms,
                continuous_ahead_ns,
            },
            clocks,
        )
    }

    /// Takes the wall clock `by` forward and leaves the continuous clock where it is.
    pub fn advance_wall(&self, by: Duration) {
        self.wall_ahead_ms.fetch_add(
            u64::try_from(by.as_millis()).unwrap_or(u64::MAX),
            std::sync::atomic::Ordering::SeqCst,
        );
    }

    /// Takes the wall clock `by` back, as a clock that was set wrong is put right, and leaves the
    /// continuous clock where it is. It undoes what was added to the wall clock, no more.
    pub fn rewind_wall(&self, by: Duration) {
        let by = u64::try_from(by.as_millis()).unwrap_or(u64::MAX);
        let _ = self.wall_ahead_ms.fetch_update(
            std::sync::atomic::Ordering::SeqCst,
            std::sync::atomic::Ordering::SeqCst,
            |ahead| Some(ahead.saturating_sub(by)),
        );
    }

    /// Takes both clocks `by` forward.
    ///
    /// The wall clock goes first. A daemon that reads between the two steps anchors the new wall
    /// reading at the old continuous instant, and its first reading after the continuous step
    /// finds the wall clock `by` behind that anchor and distrusts it.
    pub fn advance(&self, by: Duration) {
        self.advance_wall(by);
        self.continuous_ahead_ns.fetch_add(
            u64::try_from(by.as_nanos()).unwrap_or(u64::MAX),
            std::sync::atomic::Ordering::Release,
        );
    }

    /// Takes the continuous clock `by` forward and leaves the wall clock where it is: the clock
    /// that counts the time a machine sleeps has run on, and nothing else has.
    pub fn advance_continuous(&self, by: Duration) {
        self.continuous_ahead_ns.fetch_add(
            u64::try_from(by.as_nanos()).unwrap_or(u64::MAX),
            std::sync::atomic::Ordering::Release,
        );
    }

    /// Takes the wall clock two days on and leaves the continuous clock where it is: the grant
    /// `proposal` gives a session invitation has run out by UTC, and the deadlines a request was
    /// admitted under, which are counted on the continuous clock, have not.
    pub fn past_the_grant_by_utc(&self) {
        self.advance_wall(Duration::from_secs(2 * 24 * 60 * 60));
    }

    /// Takes both clocks two days on, past the day the grant `proposal` gives a session invitation
    /// lasts.
    ///
    /// A grant with no anchor in this boot would be refused if the wall clock were left behind;
    /// the cases that use this anchored theirs at the connection, and the grant ends on its
    /// continuous deadline whatever the host trusts.
    pub fn past_the_grant(&self) {
        self.advance(Duration::from_secs(2 * 24 * 60 * 60));
    }
}

/// What a suite hands a daemon besides its network settings.
#[derive(Clone, Default)]
pub struct Waits {
    /// The timer the daemon's carriers wait by, when the suite holds their waits. A daemon started
    /// with one also joins the network with its own key store, as a daemon's start does, so the
    /// host key it signs a service's requests with is the one its pairings recorded.
    pub timer: Option<Arc<dyn kr_controller::quiet::Timer>>,
    /// Whether the reader of the host's own mailbox waits by `timer` too. When it does not, it waits
    /// by a timer of its own that nothing releases, so that a suite reading the order of the
    /// carriers' waits meets only theirs. The keeper that lists the computer in the account never
    /// waits by `timer`: its pace is no wait of a suite's clock.
    pub reader_shares_the_timer: bool,
    /// The signed release matrix as the daemon reads it, when the suite serves one: the key the
    /// daemon verifies it against and the timer the daemon's reads of it wait by.
    pub release_matrix: Option<ReleaseMatrixStage>,
    /// How the daemon waits for the effect of a paired device's mutation before it answers that
    /// the outcome is unknown, when the suite does not take the daemon's own wait. A suite whose
    /// cases run Git and write to the disk on a machine that may be loaded gives it a long one; a
    /// suite about the wait holds the timer it is counted by.
    pub effect_wait: Option<kr_controller::testing::EffectWait>,
    /// The deadlines the daemon's client of the authority feed is made with, when the suite gives
    /// others than the product's. The client's deadlines run in real time: a suite that is not
    /// about them gives deadlines longer than its own bound on a wait, so that a stalled machine
    /// does not make the client give a request up.
    pub feed_deadlines: Option<kr_client::services::HttpDeadlines>,
    /// Whether the daemon joins the network with its own key store, as a daemon's start does, so
    /// that the keys its pairings declare are the device keys it holds. A daemon started with a
    /// `timer` does so too.
    pub one_key_store: bool,
}

/// How a suite stands the signed release matrix up for a daemon.
#[derive(Clone)]
pub struct ReleaseMatrixStage {
    /// The timer the daemon's reads of the matrix wait by.
    pub timer: Arc<kr_controller::testing::HeldTimer>,
    /// The keys the daemon verifies the matrix against.
    pub pins: kr_client::services::matrix::Pins,
    /// The proxy the configuration document sends every request of the daemon's through, when the
    /// suite puts one in the way.
    pub proxy_url: Option<String>,
    /// Whether the configuration document says the host uses relays only. The daemon's endpoint is
    /// still the one the suite gives it.
    pub relay_only: bool,
}

impl Host {
    /// Starts a daemon on a fresh environment and puts it on the loopback network.
    pub async fn start(owner: &DeviceKeys) -> Self {
        let mut host = Self::start_unowned().await;
        // The first owner is established the way a person establishes it: from this host's own
        // account, through the initial bootstrap, pairing the owner's device with a personal
        // owner grant. Every later confirmation in the suite is that device's.
        let (device, record) = bootstrap_owner(&host, owner).await;
        host.owner = Some(record);
        host.owner_device = Some(device);
        host
    }

    /// Starts a daemon as a daemon starts in the product, with its network's keys and its own
    /// device keys in one store, so that the keys its pairings declare are the device keys it holds,
    /// with `owner` as its first owner.
    pub async fn start_in_one_key_store(owner: &DeviceKeys) -> Self {
        let mut host = Self::start_on(
            kr_ipc::testing::TempHost::create(),
            room::TestRoom::new(),
            NetworkSettings {
                endpoint: loopback(),
                ..NetworkSettings::default()
            },
            AccountAt::Managed,
            Arc::new(MemoryStore::new()),
            Clocks::system(),
            None,
            Waits {
                one_key_store: true,
                ..Waits::default()
            },
        )
        .await;
        let (device, record) = bootstrap_owner(&host, owner).await;
        host.owner = Some(record);
        host.owner_device = Some(device);
        host
    }

    /// Starts a daemon on `temp`, an environment the suite has already put records in, with
    /// `owner` as its first owner.
    pub async fn start_on_environment(owner: &DeviceKeys, temp: kr_ipc::testing::TempHost) -> Self {
        let mut host = Self::start_on(
            temp,
            room::TestRoom::new(),
            NetworkSettings {
                endpoint: loopback(),
                ..NetworkSettings::default()
            },
            AccountAt::Managed,
            Arc::new(MemoryStore::new()),
            Clocks::system(),
            None,
            Waits::default(),
        )
        .await;
        let (device, record) = bootstrap_owner(&host, owner).await;
        host.owner = Some(record);
        host.owner_device = Some(device);
        host
    }

    /// Starts a daemon whose configuration document is `document`, which it reads once when it
    /// starts, with `owner` as its first owner.
    pub async fn start_with_document(
        owner: &DeviceKeys,
        document: &kr_protocol::hostinfo::configuration::ConfigurationDocument,
    ) -> Self {
        Self::start_with_document_at(owner, document, AccountAt::Broker).await
    }

    /// Starts a daemon whose configuration document is `document`, with the managed account
    /// service at `account_at`.
    pub async fn start_with_document_at(
        owner: &DeviceKeys,
        document: &kr_protocol::hostinfo::configuration::ConfigurationDocument,
        account_at: AccountAt,
    ) -> Self {
        Self::start_with_document_on(owner, document, account_at, Clocks::system()).await
    }

    /// Starts a daemon whose configuration document is `document`, on the clocks `clocks`, with
    /// the managed account service at the broker.
    pub async fn start_with_document_clocks(
        owner: &DeviceKeys,
        document: &kr_protocol::hostinfo::configuration::ConfigurationDocument,
        clocks: Clocks,
    ) -> Self {
        Self::start_with_document_on(owner, document, AccountAt::Broker, clocks).await
    }

    async fn start_with_document_on(
        owner: &DeviceKeys,
        document: &kr_protocol::hostinfo::configuration::ConfigurationDocument,
        account_at: AccountAt,
        clocks: Clocks,
    ) -> Self {
        let temp = kr_ipc::testing::TempHost::create();
        write_document(&temp, document);
        let mut host = Self::start_on(
            temp,
            room::TestRoom::new(),
            NetworkSettings {
                endpoint: loopback(),
                ..NetworkSettings::default()
            },
            account_at,
            Arc::new(MemoryStore::new()),
            clocks,
            None,
            Waits::default(),
        )
        .await;
        let (device, record) = bootstrap_owner(&host, owner).await;
        host.owner = Some(record);
        host.owner_device = Some(device);
        host
    }

    /// The public keys of the device keys this host's own secret store holds for it, which the
    /// daemon loaded when it started: the stored-envelope key among them is the one that opens
    /// what the host seals. (This suite's network keeps its own keys in a store of its own, so the
    /// pairing identity's keys are not these.)
    #[must_use]
    pub fn declared_keys(&self) -> kr_protocol::pairing::DevicePublicKeys {
        let secrets =
            open_store_in(&self.temp.environment().secrets_dir()).expect("the host's secret store");
        kr_crypto::store::load_device_keys(
            secrets.store.as_ref(),
            &net::device_key_scope(self.environment_id),
        )
        .expect("the host's keys can be read")
        .expect("the host stored its keys when it started")
        .public_keys()
    }

    /// The endpoint a paired device dials this host at, and the one its record of the host names.
    #[must_use]
    pub fn endpoint_id(&self) -> kr_protocol::scalars::EndpointKey {
        self.network.endpoint_id()
    }

    /// Starts a daemon whose configuration document selects the owner's own OpenAI key for voice
    /// calls, with `owner` as its first owner. The provider reaches OpenAI by `transport`, which
    /// stays placed while the returned guard lives, across a stop and a start of this environment.
    pub async fn start_with_own_voice(
        owner: &DeviceKeys,
        transport: Arc<dyn kr_client::services::own_voice::OwnVoiceTransport>,
    ) -> (Self, kr_controller::voice::own_key_hooks::Placed) {
        let (host, placed) = Self::start_own_voice_document(owner, Some(transport)).await;
        (host, placed.expect("a transport was placed"))
    }

    /// Starts a daemon whose configuration document selects the owner's own OpenAI key and that
    /// has no transport placed under it, so its provider asks the connector a daemon asks.
    pub async fn start_with_own_voice_unplaced(owner: &DeviceKeys) -> Self {
        Self::start_own_voice_document(owner, None).await.0
    }

    async fn start_own_voice_document(
        owner: &DeviceKeys,
        transport: Option<Arc<dyn kr_client::services::own_voice::OwnVoiceTransport>>,
    ) -> (Self, Option<kr_controller::voice::own_key_hooks::Placed>) {
        let temp = kr_ipc::testing::TempHost::create();
        let mut document = kr_protocol::hostinfo::configuration::ConfigurationDocument::empty();
        document.own_voice = kr_protocol::hostinfo::configuration::OwnVoiceSelection {
            provider: kr_protocol::scalars::Nullable::some(
                kr_protocol::hostinfo::configuration::OwnVoiceProvider::OpenaiLive,
            ),
        };
        write_document(&temp, &document);
        let placed = transport.map(|transport| {
            kr_controller::voice::own_key_hooks::place(temp.environment().state_dir(), transport)
        });
        let mut host = Self::start_on(
            temp,
            room::TestRoom::new(),
            NetworkSettings {
                endpoint: loopback(),
                ..NetworkSettings::default()
            },
            AccountAt::Managed,
            Arc::new(MemoryStore::new()),
            Clocks::system(),
            None,
            Waits::default(),
        )
        .await;
        let (device, record) = bootstrap_owner(&host, owner).await;
        host.owner = Some(record);
        host.owner_device = Some(device);
        (host, placed)
    }

    /// Where this daemon's runtime root is, which is where an operator puts what the host reads
    /// at run time.
    #[must_use]
    pub fn runtime_root(&self) -> &Path {
        self.temp.paths().runtime_root()
    }

    /// Starts a daemon with `owner` as its first owner on a fresh environment whose tree lies
    /// under `parent`, which is how a suite puts the host's directories under a home directory
    /// of its own choosing.
    pub async fn start_under(owner: &DeviceKeys, parent: &Path) -> Self {
        let mut host = Self::start_on(
            kr_ipc::testing::TempHost::create_in(parent),
            room::TestRoom::new(),
            NetworkSettings {
                endpoint: loopback(),
                ..NetworkSettings::default()
            },
            AccountAt::Managed,
            Arc::new(MemoryStore::new()),
            Clocks::system(),
            None,
            Waits::default(),
        )
        .await;
        let (device, record) = bootstrap_owner(&host, owner).await;
        host.owner = Some(record);
        host.owner_device = Some(device);
        host
    }

    /// The directory the daemon makes each session's working directory in.
    pub fn workers_dir(&self) -> PathBuf {
        self.temp.environment().workers_dir()
    }

    /// Starts a daemon on a fresh environment, on the network, with no owner yet.
    pub async fn start_unowned() -> Self {
        Self::start_unowned_on_clocks(Clocks::system()).await
    }

    /// Starts a daemon with `owner` as its first owner, as [`Self::start`] does, that waits for the
    /// effect of a paired device's mutation for the long wait a suite gives a loaded machine
    /// ([`kr_controller::testing::HUNG_EFFECT`]).
    pub async fn start_holding_effects(owner: &DeviceKeys) -> Self {
        Self::start_with_effect_wait(
            owner,
            kr_controller::testing::EffectWait::after(kr_controller::testing::HUNG_EFFECT),
        )
        .await
    }

    /// Starts a daemon with `owner` as its first owner, as [`Self::start`] does, that answers a
    /// paired device's mutation as one whose outcome is unknown once `wait` has ended without its
    /// effect ending.
    pub async fn start_with_effect_wait(
        owner: &DeviceKeys,
        wait: kr_controller::testing::EffectWait,
    ) -> Self {
        Self::start_with_effect_wait_on_clocks(owner, wait, Clocks::system()).await
    }

    /// As [`Self::start_with_effect_wait`], on the clocks a suite moves by hand.
    pub async fn start_with_effect_wait_on_clocks(
        owner: &DeviceKeys,
        wait: kr_controller::testing::EffectWait,
        clocks: Clocks,
    ) -> Self {
        let mut host = Self::start_on(
            kr_ipc::testing::TempHost::create(),
            room::TestRoom::new(),
            NetworkSettings {
                endpoint: loopback(),
                ..NetworkSettings::default()
            },
            AccountAt::Managed,
            Arc::new(MemoryStore::new()),
            clocks,
            None,
            Waits {
                effect_wait: Some(wait),
                ..Waits::default()
            },
        )
        .await;
        let (device, record) = bootstrap_owner(&host, owner).await;
        host.owner = Some(record);
        host.owner_device = Some(device);
        host
    }

    /// Starts a daemon with `owner` as its first owner, on the clocks a suite moves by hand, by
    /// the path a daemon takes on the machine's own.
    pub async fn start_on_clocks(owner: &DeviceKeys, clocks: Clocks) -> Self {
        let mut host = Self::start_unowned_on_clocks(clocks).await;
        let (device, record) = bootstrap_owner(&host, owner).await;
        host.owner = Some(record);
        host.owner_device = Some(device);
        host
    }

    /// Starts a daemon with `owner` as its first owner, on the clocks a suite moves by hand and the
    /// network settings it names: a suite that restarts the daemon and has it come back at the
    /// address it had names that address here.
    pub async fn start_on_clocks_with_settings(
        owner: &DeviceKeys,
        clocks: Clocks,
        settings: NetworkSettings,
    ) -> Self {
        let mut host = Self::start_on(
            kr_ipc::testing::TempHost::create(),
            room::TestRoom::new(),
            settings,
            AccountAt::Managed,
            Arc::new(MemoryStore::new()),
            clocks,
            None,
            Waits::default(),
        )
        .await;
        let (device, record) = bootstrap_owner(&host, owner).await;
        host.owner = Some(record);
        host.owner_device = Some(device);
        host
    }

    async fn start_unowned_on_clocks(clocks: Clocks) -> Self {
        Self::start_on(
            kr_ipc::testing::TempHost::create(),
            room::TestRoom::new(),
            NetworkSettings {
                endpoint: loopback(),
                ..NetworkSettings::default()
            },
            AccountAt::Managed,
            Arc::new(MemoryStore::new()),
            clocks,
            None,
            Waits::default(),
        )
        .await
    }

    /// Starts a daemon whose configuration document selects the authority feed at `origin`, whose
    /// carrier waits by `timer`, with `owner` as its first owner.
    pub async fn start_with_feed(
        owner: &DeviceKeys,
        origin: &str,
        timer: Arc<dyn kr_controller::quiet::Timer>,
    ) -> Self {
        Self::start_with_feed_on(owner, origin, timer, Clocks::system()).await
    }

    /// As [`Self::start_with_feed`], on the clocks a suite gives the daemon.
    pub async fn start_with_feed_on(
        owner: &DeviceKeys,
        origin: &str,
        timer: Arc<dyn kr_controller::quiet::Timer>,
        clocks: Clocks,
    ) -> Self {
        Self::start_with_feed_keys(
            owner,
            &DeviceKeys::generate().expect("host keys"),
            origin,
            timer,
            clocks,
            None,
        )
        .await
    }

    /// As [`Self::start_with_feed_on`], with `host_keys` as the host's own keys, put where the daemon
    /// finds them when it starts, so that a suite can sign for the host at the feed.
    pub async fn start_with_feed_keys(
        owner: &DeviceKeys,
        host_keys: &DeviceKeys,
        origin: &str,
        timer: Arc<dyn kr_controller::quiet::Timer>,
        clocks: Clocks,
        feed_deadlines: Option<kr_client::services::HttpDeadlines>,
    ) -> Self {
        let temp = kr_ipc::testing::TempHost::create();
        let secrets = open_store_in(&temp.environment().secrets_dir())
            .expect("a secret store for the test environment");
        kr_crypto::store::store_device_keys(
            secrets.store.as_ref(),
            &net::device_key_scope(temp.environment_id()),
            host_keys,
        )
        .expect("the host's keys are stored");
        drop(secrets);
        write_feed_document(&temp, Some(origin));
        let mut host = Self::start_on(
            temp,
            room::TestRoom::new(),
            NetworkSettings {
                endpoint: loopback(),
                ..NetworkSettings::default()
            },
            AccountAt::Managed,
            Arc::new(MemoryStore::new()),
            clocks,
            None,
            Waits {
                timer: Some(timer),
                reader_shares_the_timer: false,
                feed_deadlines,
                ..Waits::default()
            },
        )
        .await;
        let (device, record) = bootstrap_owner(&host, owner).await;
        host.owner = Some(record);
        host.owner_device = Some(device);
        host
    }

    /// Starts a daemon whose configuration document selects the authority feed at `origin`, whose
    /// carriers wait by `timer`, the reader of its own mailbox waiting by `timer` too, with `owner`
    /// as its first owner.
    ///
    /// The host's own keys are `host_keys`, put where the daemon finds them when it starts, so a
    /// suite can seal an item to the host's mailbox before the daemon reads it.
    pub async fn start_with_feed_and_keys(
        owner: &DeviceKeys,
        host_keys: &DeviceKeys,
        origin: &str,
        timer: Arc<dyn kr_controller::quiet::Timer>,
        clocks: Clocks,
    ) -> Self {
        let temp = kr_ipc::testing::TempHost::create();
        let secrets = open_store_in(&temp.environment().secrets_dir())
            .expect("a secret store for the test environment");
        kr_crypto::store::store_device_keys(
            secrets.store.as_ref(),
            &net::device_key_scope(temp.environment_id()),
            host_keys,
        )
        .expect("the host's keys are stored");
        drop(secrets);
        write_feed_document(&temp, Some(origin));
        let mut host = Self::start_on(
            temp,
            room::TestRoom::new(),
            NetworkSettings {
                endpoint: loopback(),
                ..NetworkSettings::default()
            },
            AccountAt::Managed,
            Arc::new(MemoryStore::new()),
            clocks,
            None,
            Waits {
                timer: Some(timer),
                reader_shares_the_timer: true,
                ..Waits::default()
            },
        )
        .await;
        let (device, record) = bootstrap_owner(&host, owner).await;
        host.owner = Some(record);
        host.owner_device = Some(device);
        host
    }

    /// Starts a daemon whose configuration document selects the relay lease service at `origin`,
    /// when it names one, whose carriers wait by `timer`, with `owner` as its first owner. The
    /// service is also the account service the host signs in at, as the managed one is, and the
    /// host is signed in with `sign_in` before its first owner is paired, so the first pass that
    /// the pairing wakes finds the sign-in.
    ///
    /// The host's own keys are `host_keys`, put where the daemon finds them when it starts, so a
    /// suite knows the key the service sees.
    pub async fn start_with_relay(
        owner: &DeviceKeys,
        host_keys: &DeviceKeys,
        origin: Option<&str>,
        sign_in: Option<kr_client::services::account::IssuedGrant>,
        timer: Arc<dyn kr_controller::quiet::Timer>,
        clocks: Clocks,
    ) -> Self {
        let account_at = origin.map_or(AccountAt::Managed, |origin| {
            AccountAt::Origin(origin.to_owned())
        });
        Self::start_with_relay_on(
            owner,
            host_keys,
            origin,
            account_at,
            sign_in,
            loopback(),
            timer,
            clocks,
        )
        .await
    }

    /// As [`Self::start_with_relay`], over the endpoint `endpoint` names, with the account service
    /// where `account_at` puts it.
    #[allow(clippy::too_many_arguments)]
    pub async fn start_with_relay_on(
        owner: &DeviceKeys,
        host_keys: &DeviceKeys,
        origin: Option<&str>,
        account_at: AccountAt,
        sign_in: Option<kr_client::services::account::IssuedGrant>,
        endpoint: EndpointConfig,
        timer: Arc<dyn kr_controller::quiet::Timer>,
        clocks: Clocks,
    ) -> Self {
        Self::start_with_relay_and_matrix(
            owner, host_keys, origin, account_at, sign_in, endpoint, timer, clocks, None,
        )
        .await
    }

    /// As [`Self::start_with_relay_on`], with the signed release matrix stood up as `matrix` says.
    #[allow(clippy::too_many_arguments)]
    pub async fn start_with_relay_and_matrix(
        owner: &DeviceKeys,
        host_keys: &DeviceKeys,
        origin: Option<&str>,
        account_at: AccountAt,
        sign_in: Option<kr_client::services::account::IssuedGrant>,
        endpoint: EndpointConfig,
        timer: Arc<dyn kr_controller::quiet::Timer>,
        clocks: Clocks,
        matrix: Option<ReleaseMatrixStage>,
    ) -> Self {
        let temp = kr_ipc::testing::TempHost::create();
        let secrets = open_store_in(&temp.environment().secrets_dir())
            .expect("a secret store for the test environment");
        kr_crypto::store::store_device_keys(
            secrets.store.as_ref(),
            &net::device_key_scope(temp.environment_id()),
            host_keys,
        )
        .expect("the host's keys are stored");
        drop(secrets);
        write_relay_document(&temp, origin);
        if let Some(stage) = matrix
            .as_ref()
            .filter(|stage| stage.proxy_url.is_some() || stage.relay_only)
        {
            let mut document = kr_protocol::hostinfo::configuration::ConfigurationDocument::empty();
            document.revision = 1;
            document.relay.origin = origin
                .map_or_else(kr_protocol::scalars::Nullable::null, |origin| {
                    kr_protocol::scalars::Nullable::some(origin.to_owned())
                });
            if let Some(proxy) = &stage.proxy_url {
                document.network.proxy_url = kr_protocol::scalars::Nullable::some(proxy.clone());
            }
            if stage.relay_only {
                document.network.relay_only = kr_protocol::scalars::Nullable::some(true);
                document.network.relay_urls =
                    kr_protocol::scalars::Nullable::some(vec!["https://relay.example".to_owned()]);
            }
            write_document(&temp, &document);
        }
        let mut host = Self::start_on(
            temp,
            room::TestRoom::new(),
            NetworkSettings {
                endpoint,
                ..NetworkSettings::default()
            },
            account_at,
            Arc::new(MemoryStore::new()),
            clocks,
            None,
            Waits {
                timer: Some(timer),
                reader_shares_the_timer: false,
                release_matrix: matrix,
                effect_wait: None,
                feed_deadlines: None,
                ..Waits::default()
            },
        )
        .await;
        if let Some(sign_in) = sign_in {
            host.controller()
                .host_account()
                .keep_for_test(sign_in)
                .await;
        }
        let (device, record) = bootstrap_owner(&host, owner).await;
        host.owner = Some(record);
        host.owner_device = Some(device);
        host
    }

    /// Starts a daemon whose network selects the services `endpoint` names, with `owner` as its
    /// first owner.
    pub async fn start_with_endpoint(owner: &DeviceKeys, endpoint: EndpointConfig) -> Self {
        Self::start_with_settings(
            owner,
            NetworkSettings {
                endpoint,
                ..NetworkSettings::default()
            },
        )
        .await
    }

    /// Starts a daemon whose network is built from `settings`, with `owner` as its first owner.
    pub async fn start_with_settings(owner: &DeviceKeys, settings: NetworkSettings) -> Self {
        let mut host = Self::start_on(
            kr_ipc::testing::TempHost::create(),
            room::TestRoom::new(),
            settings,
            AccountAt::Managed,
            Arc::new(MemoryStore::new()),
            Clocks::system(),
            None,
            Waits::default(),
        )
        .await;
        let (device, record) = bootstrap_owner(&host, owner).await;
        host.owner = Some(record);
        host.owner_device = Some(device);
        host
    }

    /// Has this daemon come back, when it restarts, at the address it is bound to now. A suite
    /// that starts a daemon on a loopback address of any port, and pairs a device with it, calls
    /// this once the daemon is up, so that the port is the one the system gave it and was never
    /// chosen first and left for another socket to take.
    ///
    /// # Panics
    ///
    /// Panics when the daemon is not bound to exactly one socket.
    pub fn comes_back_at_its_address(&mut self) {
        let [bound] = self.network.bound_sockets()[..] else {
            panic!("the daemon is bound to one socket");
        };
        self.settings.endpoint.bind_addr = Some(bound);
    }

    /// Stops this daemon and starts another on the same environment tree, the way a restart of
    /// the host does: every durable record stays, and nothing held in memory does.
    pub async fn restart(self) -> Self {
        let settings = self.settings.clone();
        self.restart_with(settings).await
    }

    /// Restarts this daemon as [`Self::restart`] does, with its network built from `settings`.
    pub async fn restart_with(self, settings: NetworkSettings) -> Self {
        self.shut_down().await.start(settings).await
    }

    /// Stops this daemon the way a restart of the host does, and keeps what the next one starts
    /// from: every durable record, and nothing held in memory.
    pub async fn shut_down(self) -> Stopped {
        let Self {
            temp,
            controller,
            network,
            clients,
            owner,
            room,
            settings,
            account_at,
            secrets,
            clocks,
            boot,
            waits,
            work,
            ..
        } = self;
        clients.abort();
        let _ = clients.await;
        network.shutdown().await;
        let_go(controller).await;
        Stopped {
            temp,
            room,
            owner,
            settings,
            account_at,
            secrets,
            clocks,
            boot,
            waits,
            work,
        }
    }

    /// Starts a daemon on the network over an environment tree that may already hold records,
    /// offering codes through `room`, with its network built from `settings`.
    ///
    /// A daemon that is given an address a device holds cannot take another, and the address is
    /// free only until another program binds it. When the daemon cannot bind the sockets for it,
    /// it is started again once the address can be bound, for as many as [`BIND_TRIES`] starts in
    /// all. Any other failure to join the network fails the start at once.
    #[allow(clippy::too_many_arguments)]
    async fn start_on(
        temp: kr_ipc::testing::TempHost,
        room: room::TestRoom,
        settings: NetworkSettings,
        account_at: AccountAt,
        secrets: Arc<MemoryStore>,
        clocks: Clocks,
        boot: Option<BootIdentity>,
        waits: Waits,
    ) -> Self {
        Self::start_on_trying(
            BIND_TRIES, temp, room, settings, account_at, secrets, clocks, boot, waits,
        )
        .await
    }

    /// One start of [`Self::start_on`], with `tries` starts left, this one included.
    #[allow(clippy::too_many_arguments)]
    async fn start_on_trying(
        tries: u32,
        temp: kr_ipc::testing::TempHost,
        room: room::TestRoom,
        settings: NetworkSettings,
        account_at: AccountAt,
        secrets: Arc<MemoryStore>,
        clocks: Clocks,
        boot: Option<BootIdentity>,
        waits: Waits,
    ) -> Self {
        connect_report::install_capture();
        if let Some(address) = settings
            .endpoint
            .bind_addr
            .filter(|address| address.port() != 0)
        {
            until_the_address_is_free(address).await;
        }
        let environment = temp.environment();
        let environment_id = temp.environment_id();
        let account_origin = match &account_at {
            AccountAt::Managed => None,
            AccountAt::Broker => broker_of(&temp),
            AccountAt::Origin(origin) => Some(origin.clone()),
        };
        let controller = kr_controller::testing::taken_over(|| {
            let secrets = environment.secrets_dir();
            // The daemon's start is a large future. On the heap it does not count against the
            // 2 MiB stack of the test thread, which a test that restarts a daemon and has a large
            // body of its own comes close to filling.
            let setup = ControllerSetup {
                paths: environment.clone(),
                environment_id,
                identity: Box::new(move || {
                    let store =
                        open_store_in(&secrets).expect("a secret store for the test environment");
                    Ok(
                        ControllerIdentity::open(store.store.as_ref(), environment_id, false)
                            .expect("an identity"),
                    )
                }),
                secret_store: StoreSelection::File,
                boot_identity: boot
                    .clone()
                    .unwrap_or_else(|| kr_ipc::identity::boot_identity().expect("a boot identity")),
                supervisor: Box::new(RefusingSupervisor),
                worker_program: PathBuf::from("/nonexistent/kr-worker"),
                build_id: build(),
                release: "0".to_owned(),
                shell_packages: None,
                terminal: Box::new(kr_controller::supervision::NoTerminal),
            };
            // Each thing a case gives the start wraps it in a future of its own, and a wrapper
            // holds the future it wraps twice over, so the wrapped start is large in a debug
            // build. Boxed, it is built once and then lives on the heap, off the stack of the
            // test thread, instead of being held by every future that awaits the start.
            Box::pin(kr_controller::testing::with_git_read_bound(
                kr_controller::testing::HUNG_GIT_READ,
                kr_controller::testing::with_account_origin(account_origin.clone(), async {
                    let started = async {
                        match &waits.timer {
                            Some(timer) if waits.reader_shares_the_timer => {
                                // The keeper's pace is no wait of the suite's clock: it waits by
                                // a timer of its own that nothing releases.
                                Box::pin(Controller::start_on_clocks_and_timers(
                                    setup,
                                    clocks.clone(),
                                    Arc::clone(timer),
                                    Arc::clone(timer),
                                    Arc::clone(timer),
                                    kr_controller::testing::HeldTimer::held(),
                                ))
                                .await
                            }
                            Some(timer) => {
                                Box::pin(Controller::start_on_clocks_and_timers(
                                    setup,
                                    clocks.clone(),
                                    Arc::clone(timer),
                                    kr_controller::testing::HeldTimer::held(),
                                    waits.release_matrix.as_ref().map_or_else(
                                        || kr_controller::testing::HeldTimer::held() as _,
                                        |stage| Arc::clone(&stage.timer) as _,
                                    ),
                                    kr_controller::testing::HeldTimer::held(),
                                ))
                                .await
                            }
                            None => {
                                Box::pin(Controller::start_on_clocks(setup, clocks.clone())).await
                            }
                        }
                    };
                    let started = async {
                        match waits.release_matrix.as_ref() {
                            Some(stage) => {
                                kr_controller::testing::with_release_matrix_pins(
                                    stage.pins.clone(),
                                    started,
                                )
                                .await
                            }
                            None => started.await,
                        }
                    };
                    let started = async {
                        match waits.feed_deadlines {
                            Some(deadlines) => {
                                kr_controller::testing::with_feed_deadlines(deadlines, started)
                                    .await
                            }
                            None => started.await,
                        }
                    };
                    match waits.effect_wait.clone() {
                        Some(wait) => kr_controller::testing::with_effect_wait(wait, started).await,
                        None => started.await,
                    }
                }),
            ))
        })
        .await
        .unwrap_or_else(|error| panic!("the daemon starts: {error}"));
        let endpoint = environment.controller_endpoint().expect("an endpoint");
        let listener = Listener::bind(&endpoint).expect("binds the client endpoint");
        let clients = tokio::spawn(Arc::clone(&controller).serve_clients(listener));
        let ending = kr_ipc::testing::Serving::guarding(&clients);
        // The endpoint configuration is this suite's own, so the network is registered here rather
        // than from the environment. Unless a case holds the daemon's timer or asks for one key
        // store, the network's keys are this suite's memory store, and the daemon's own keys stay
        // in the environment's directory, so these cases run two key sets in one start where the
        // product runs one.
        // The reason is scope: these suites do not test where the keys are kept, a restart on the
        // same tree would give the same endpoint back from the directory too, and rewriting them
        // all to one store is no part of what they check. `network_key_store.rs` is where the
        // one-store rule is shown.
        let joined = net::register(
            &controller,
            NetworkSetup {
                settings: settings.clone(),
                secrets: if waits.timer.is_some() || waits.one_key_store {
                    Arc::clone(controller.secret_store())
                } else {
                    Arc::clone(&secrets) as Arc<dyn kr_crypto::store::SecretStore>
                },
                rendezvous: Some(Arc::new(room.clone())),
            },
        )
        .await;
        let network = match joined {
            Ok(network) => network,
            // A daemon joins the network once, so the one that could not bind the sockets for its
            // address is let go and another is started over the same tree, as a restart does, when
            // the address can be bound again.
            Err(error) if tries > 1 && held_address(&settings, &error).is_some() => {
                clients.abort();
                let _ = clients.await;
                let_go(controller).await;
                return Box::pin(Self::start_on_trying(
                    tries - 1,
                    temp,
                    room,
                    settings,
                    account_at,
                    secrets,
                    clocks,
                    boot,
                    waits,
                ))
                .await;
            }
            Err(error) => match held_address(&settings, &error) {
                Some(address) => panic!(
                    "the daemon could not bind {address} in {BIND_TRIES} starts, each after the \
                     address could be bound: {error}"
                ),
                None => panic!("the daemon joins the network: {error}"),
            },
        };
        Self {
            temp,
            controller,
            network,
            environment_id,
            endpoint,
            clients,
            _ending: ending,
            work: kr_ipc::testing::PrivateTempDir::create(),
            owner: None,
            owner_device: None,
            room,
            settings,
            account_at,
            secrets,
            clocks,
            boot,
            waits,
            started: std::time::Instant::now(),
        }
    }

    /// The daemon's registry database, for a suite that holds a row as an earlier host wrote it.
    pub fn registry_database(&self) -> PathBuf {
        self.temp.environment().registry_database()
    }

    /// The daemon's local endpoint, which what runs on the person's machine connects to.
    #[must_use]
    pub const fn endpoint(&self) -> &kr_ipc::paths::Endpoint {
        &self.endpoint
    }

    /// The daemon's transfer journal, which a suite reads to see what the host holds of a device's uploads and drafts.
    pub fn transfer_database(&self) -> PathBuf {
        kr_transfer::StagingArea::store_path(&self.temp.environment())
    }

    /// The daemon's state directory, for a suite that reads a store the daemon keeps there.
    pub fn state_dir(&self) -> PathBuf {
        self.temp.environment().state_dir().to_path_buf()
    }

    /// The daemon's attention store, for a suite that puts a fault in it.
    pub fn attention_database(&self) -> PathBuf {
        self.temp
            .environment()
            .state_dir()
            .join("attention.sqlite3")
    }

    /// The daemon's environment paths, for a suite that opens one of its stores.
    pub fn environment_paths(&self) -> kr_ipc::paths::EnvironmentPaths {
        self.temp.environment()
    }

    /// The daemon's privacy record, for a suite that reads what it stored or puts a record in it
    /// that an earlier release left.
    pub fn privacy_database(&self) -> PathBuf {
        self.temp
            .environment()
            .state_dir()
            .join(kr_controller::privacy::PRIVACY_RECORD)
    }

    /// The record of the answers the daemon gave to a request for the disclosed checks, for a
    /// suite that puts a fault in it.
    pub fn capability_answers_database(&self) -> PathBuf {
        self.temp
            .environment()
            .state_dir()
            .join("capability-answers.sqlite3")
    }

    /// Arms the pause the next mutation stops at once it has looked for a retained answer, whether
    /// or not it found one. Returns the end that says the call has arrived, and the end that lets
    /// it go. The pause fires once.
    pub fn pause_retained_lookup(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        self.controller.pause_retained_lookup()
    }

    /// Arms the pause the next paired mutation or history page stops at after the worker replies,
    /// before the answer is checked against the device's authority. Returns the end that says the
    /// call has arrived, and the end that lets it go. The pause fires once.
    pub fn pause_after_the_worker_answered(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        self.controller.pause_after_the_worker_answered()
    }

    /// Arms the pause the connection of a paired device stops at once it has answered its next
    /// frame, before it goes on to the one after. A connection the authority feed's refusal has
    /// cut from its worker ends there, and closes under an answer the device has not yet read;
    /// held at the pause, it ends only when the pause is let go. Returns the end that says the
    /// answer has been written, and the end that lets the connection go on. The pause fires once.
    pub fn pause_after_a_frame_is_answered(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        self.controller.pause_after_a_frame_is_answered()
    }

    /// Stops the next write that records a closure in the daemon's registry, and returns the end
    /// that says the write has arrived and the end that lets it go.
    pub fn stall_the_next_closure_write(
        &self,
    ) -> (
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::SyncSender<()>,
    ) {
        self.controller.stall_the_next_closure_write()
    }

    /// Connects one local client on the daemon's own socket.
    pub async fn client(&self) -> LocalClient {
        LocalClient::connect(&self.endpoint, LocalClientKind::Cli, build())
            .await
            .expect("connects to the control endpoint")
    }

    /// The diagnostics the daemon answers.
    pub async fn doctor(&self) -> kr_protocol::hostinfo::HostDoctorResult {
        let mut local = self.client().await;
        pairing::read(&mut local, Method::HostDoctor, &())
            .await
            .expect("the host's diagnostics")
    }

    /// What the daemon says of the managed services it holds, in the `managed-services` check of
    /// the diagnostics it answers.
    pub async fn managed_services(&self) -> kr_protocol::hostinfo::DoctorCheck {
        let mut local = self.client().await;
        let doctor: kr_protocol::hostinfo::HostDoctorResult =
            pairing::read(&mut local, Method::HostDoctor, &())
                .await
                .expect("the host's diagnostics");
        doctor
            .checks
            .into_iter()
            .find(|check| check.id() == "managed-services")
            .expect("the managed-services check")
    }

    /// Where the daemon says its account stands.
    pub async fn account(&self) -> kr_protocol::host_account::AccountReport {
        let mut local = self.client().await;
        pairing::read(
            &mut local,
            Method::AccountStatus,
            &kr_protocol::host_account::AccountStatusParams {},
        )
        .await
        .expect("the host's account report")
    }

    /// Asserts that no account is signed in on this daemon and that its diagnostics name each
    /// managed integration a host can do without as one that is not configured, as something that
    /// does not apply and not as a fault.
    pub async fn assert_it_needs_no_account(&self) {
        use kr_client::services::ManagedService;
        use kr_protocol::host_account::AccountState;
        use kr_protocol::hostinfo::DoctorStatus;

        let account = self.account().await;
        assert_eq!(account.state, AccountState::SignedOut, "{account:?}");
        let check = self.managed_services().await;
        assert_eq!(
            check.status,
            DoctorStatus::NotApplicable,
            "{}",
            check.detail()
        );
        for service in [
            ManagedService::AccountLogin,
            ManagedService::RelayLeases,
            ManagedService::SyncBackup,
            ManagedService::ManagedInference,
        ] {
            assert!(
                check
                    .detail()
                    .contains(&format!("{}: not configured", service.as_str())),
                "{} is named as not configured: {}",
                service.as_str(),
                check.detail()
            );
        }
    }

    /// Returns the directory a project test builds its repositories in.
    #[must_use]
    pub fn work(&self) -> &Path {
        self.work.path()
    }

    /// Returns the environment tree this daemon owns.
    #[must_use]
    pub const fn tree(&self) -> &kr_ipc::testing::TempHost {
        &self.temp
    }

    /// Returns the daemon's network, for a suite that reads its records or its pairing service.
    #[must_use]
    pub const fn network(&self) -> &Network {
        &self.network
    }

    /// Returns the daemon itself, for a suite that asks it something directly.
    #[must_use]
    pub const fn controller(&self) -> &Arc<Controller> {
        &self.controller
    }

    /// How many connections of `device` the host is serving. A suite that has seen the host serve
    /// one and then finds none knows the host has recorded that it ended.
    #[must_use]
    pub fn connections_of(&self, device: &DeviceRecord) -> u32 {
        self.network.connections_of(device.device_id)
    }

    /// When the host last heard from each connection of `device`, the first counted first.
    #[must_use]
    pub fn heard_from_of(&self, device: &DeviceRecord) -> Vec<u64> {
        self.network.heard_from_of(device.device_id)
    }

    /// Makes the connections of `device` at these places, counting the first counted as the first,
    /// stand in for connections whose packets no longer arrive, all heard from at one time, now.
    pub fn silence_connections_of(&self, device: &DeviceRecord, places: std::ops::Range<usize>) {
        self.network
            .silence_connections_of(device.device_id, places);
    }

    /// Lets the host date the packets of the connections of `device` at these places again, after
    /// they stood in for connections whose packets no longer arrive.
    pub fn hear_connections_of(&self, device: &DeviceRecord, places: std::ops::Range<usize>) {
        self.network.hear_connections_of(device.device_id, places);
    }

    /// Holds the once-a-second readings of what each connection's transport has received, or lets
    /// them run again.
    pub fn hold_the_periodic_readings(&self, held: bool) {
        self.network.hold_the_periodic_readings(held);
    }

    /// Moves forward the time the host dates its connections' packets and chooses a connection to
    /// withdraw by: a silent connection then reads as silent for `by` longer, with no wait.
    pub fn advance_the_readings(&self, by: std::time::Duration) {
        self.network.advance_the_readings(by);
    }

    /// How many connections have a periodic reading running.
    #[must_use]
    pub fn readings_running(&self) -> usize {
        self.network.readings_running()
    }

    /// The record the host committed for `device_id`: the grant it was paired under and the keys
    /// it presents, as the host holds them.
    ///
    /// # Panics
    ///
    /// Panics when the record cannot be read or the host holds none for the device.
    #[must_use]
    pub fn record_of(&self, device_id: DeviceId) -> DeviceRecord {
        self.network
            .devices()
            .record_for_device(device_id)
            .expect("readable")
            .expect("the device's record")
    }

    /// Signs the owner's confirmation of one sensitive action against this host's own ledger.
    ///
    /// The challenge is the host's, issued here and consumed exactly once when the method presents
    /// it, so nothing a suite writes down can stand in for the ceremony. The owner half is the
    /// suite's for the same reason pairing's is: user presence is not something a daemon decides.
    /// `owner` is the owner device the host was started with, whose ceremony it is.
    #[must_use]
    pub fn confirm(
        &self,
        owner: &DeviceKeys,
        action: kr_protocol::pairing::SensitiveAction,
        digest: kr_protocol::scalars::Digest256,
    ) -> kr_protocol::pairing::OwnerConfirmationProof {
        let request = self
            .network
            .pairing()
            .owner()
            .challenge(kr_controller::service::net::owner::Resolved {
                action,
                digest,
                destination: None,
                rights: CanonicalSet::new(),
                display: kr_protocol::confirmation::ConfirmationDisplay::Described(
                    kr_protocol::confirmation::DescribedAction {
                        action,
                        action_digest: digest,
                        destination_keys: kr_protocol::scalars::Nullable::null(),
                        destination_rights: CanonicalSet::new(),
                    },
                ),
                bootstrap: false,
            })
            .expect("a challenge");
        kr_pairing::confirm::sign_confirmation(
            &owner.authorisation,
            &request,
            kr_protocol::pairing::ConfirmationChannel::OwnerDevicePresence,
        )
        .expect("a proof")
    }

    /// Stops the daemon and its network the way its process ending would.
    ///
    /// It does not wait for the tasks that still hold the daemon to end: a suite that starts
    /// another daemon on the tree does that through [`Self::restart`], which waits for them, and
    /// one that ends here leaves nothing that reads what they still write.
    pub async fn stop(self) {
        drop(self.stop_keeping_the_tree().await);
    }

    /// Stops the daemon as [`Self::stop`] does, and hands back the environment tree it ran on,
    /// which is removed when the caller drops it. A suite that looks at what a task of the stopped
    /// daemon still writes holds the tree until it has looked.
    ///
    /// The suite's handles on the daemon go first and the tree goes last, so a task that still
    /// holds the daemon writes into a tree that stands until the caller drops it.
    pub async fn stop_keeping_the_tree(self) -> kr_ipc::testing::TempHost {
        let Self {
            clients,
            network,
            controller,
            temp,
            ..
        } = self;
        clients.abort();
        let _ = clients.await;
        network.shutdown().await;
        drop(controller);
        temp
    }

    /// Stops the daemon as a host that only lets it go does: the loop that serves its clients is
    /// ended and every handle the suite held is dropped, with the network not shut down.
    ///
    /// Returns once the loop has ended and the handles are dropped. The connections the daemon was
    /// serving end at the next turns of the runtime, and the daemon with them.
    pub async fn dropped(self) {
        self.clients.abort();
        let _ = self.clients.await;
    }
}

/// A daemon a suite shut down, and what the next one on its environment tree starts from.
pub struct Stopped {
    room: room::TestRoom,
    owner: Option<DeviceRecord>,
    settings: NetworkSettings,
    account_at: AccountAt,
    secrets: Arc<MemoryStore>,
    clocks: Clocks,
    boot: Option<BootIdentity>,
    waits: Waits,
    // Declared last: the directory is removed after every field above has let go of its files.
    temp: kr_ipc::testing::TempHost,
    /// The directory the suite built its repositories in, which outlives the daemon.
    work: kr_ipc::testing::PrivateTempDir,
}

impl Stopped {
    /// Returns the environment tree the stopped daemon owned.
    #[must_use]
    pub const fn tree(&self) -> &kr_ipc::testing::TempHost {
        &self.temp
    }

    /// Returns the network settings the stopped daemon was started with.
    #[must_use]
    pub const fn settings(&self) -> &NetworkSettings {
        &self.settings
    }

    /// Has the next daemon find the account service at `origin`, wherever the document's voice
    /// broker is.
    pub fn account_service_stays_at(&mut self, origin: &str) {
        self.account_at = AccountAt::Origin(origin.to_owned());
    }

    /// Has the next daemon start in another boot of the machine, on `clocks`, which count from
    /// nothing in a boot of their own. `boot` names the boot: another value, another boot.
    pub fn reboot(&mut self, boot: u8, clocks: Clocks) {
        self.boot = Some(BootIdentity {
            source: kr_protocol::identity::BootIdentitySource::BootTime,
            value: kr_protocol::scalars::Bytes::new(vec![boot; 16]),
        });
        self.clocks = clocks;
    }

    /// Starts a daemon on the stopped one's environment tree, with its network built from
    /// `settings` and the stopped one's owner.
    pub async fn start(self, settings: NetworkSettings) -> Host {
        let Self {
            temp,
            room,
            owner,
            account_at,
            secrets,
            clocks,
            boot,
            waits,
            work,
            ..
        } = self;
        let mut host = Host::start_on(
            temp, room, settings, account_at, secrets, clocks, boot, waits,
        )
        .await;
        host.owner = owner;
        host.work = work;
        host
    }

    /// Starts a daemon on the stopped one's environment tree as [`Self::start`] does, its carriers
    /// waiting by `timer`. The reader of its own mailbox waits by a timer of its own that nothing
    /// releases.
    pub async fn start_with_timer(self, timer: Arc<dyn kr_controller::quiet::Timer>) -> Host {
        self.start_with_timer_and_reader(timer, false).await
    }

    /// As [`Self::start_with_timer`], the reader of the host's own mailbox waiting by `timer` too.
    pub async fn start_with_timer_shared_with_the_reader(
        self,
        timer: Arc<dyn kr_controller::quiet::Timer>,
    ) -> Host {
        self.start_with_timer_and_reader(timer, true).await
    }

    async fn start_with_timer_and_reader(
        self,
        timer: Arc<dyn kr_controller::quiet::Timer>,
        reader_shares_the_timer: bool,
    ) -> Host {
        let Self {
            temp,
            room,
            owner,
            settings,
            account_at,
            secrets,
            clocks,
            boot,
            waits,
            work,
        } = self;
        let mut host = Host::start_on(
            temp,
            room,
            settings,
            account_at,
            secrets,
            clocks,
            boot,
            Waits {
                timer: Some(timer),
                reader_shares_the_timer,
                release_matrix: waits.release_matrix,
                effect_wait: waits.effect_wait,
                feed_deadlines: waits.feed_deadlines,
                ..Waits::default()
            },
        )
        .await;
        host.owner = owner;
        host.work = work;
        host
    }
}

/// Writes the configuration document that selects the authority feed at `origin`, or one that
/// selects none, into a host tree.
pub fn write_feed_document(host: &kr_ipc::testing::TempHost, origin: Option<&str>) {
    let mut document = kr_protocol::hostinfo::configuration::ConfigurationDocument::empty();
    document.revision = 1;
    document.authority.origin = origin
        .map_or_else(kr_protocol::scalars::Nullable::null, |origin| {
            kr_protocol::scalars::Nullable::some(origin.to_owned())
        });
    write_document(host, &document);
}

/// The proxy settings of a machine, as a suite scripts them: every read answers the plain data
/// last set, and the reads are counted.
pub struct ScriptedSettings {
    reading: std::sync::Mutex<kr_controller::service::net::platform_proxy::Reading>,
    reads: std::sync::atomic::AtomicUsize,
}

impl ScriptedSettings {
    /// Settings that answer `raw` to every read.
    pub fn of(raw: kr_controller::service::net::platform_proxy::Raw) -> Arc<Self> {
        Arc::new(Self {
            reading: std::sync::Mutex::new(
                kr_controller::service::net::platform_proxy::Reading::Read(raw),
            ),
            reads: std::sync::atomic::AtomicUsize::new(0),
        })
    }

    /// Changes what every later read answers, as a person changes the machine's settings while a
    /// daemon runs.
    pub fn set(&self, raw: kr_controller::service::net::platform_proxy::Raw) {
        *self.reading.lock().expect("the scripted settings") =
            kr_controller::service::net::platform_proxy::Reading::Read(raw);
    }

    /// A Mac with a proxy auto-configuration script set, which this host does not run.
    pub fn pac() -> Arc<Self> {
        Self::of(Self::pac_raw())
    }

    /// A Mac whose network settings name an https proxy.
    pub fn https_proxy(host: &str, port: i64) -> Arc<Self> {
        Self::of(Self::https_proxy_raw(host, port))
    }

    /// The plain data of a Mac with a proxy auto-configuration script set.
    pub fn pac_raw() -> kr_controller::service::net::platform_proxy::Raw {
        kr_controller::service::net::platform_proxy::Raw::MacOs(
            kr_controller::service::net::platform_proxy::MacOsSettings {
                pac_enable: Some(1),
                ..Default::default()
            },
        )
    }

    /// The plain data of a Mac whose network settings name an https proxy.
    pub fn https_proxy_raw(
        host: &str,
        port: i64,
    ) -> kr_controller::service::net::platform_proxy::Raw {
        kr_controller::service::net::platform_proxy::Raw::MacOs(
            kr_controller::service::net::platform_proxy::MacOsSettings {
                https_enable: Some(1),
                https_host: Some(host.to_owned()),
                https_port: Some(port),
                ..Default::default()
            },
        )
    }

    /// The plain data of a Mac whose network settings set no proxy at all.
    pub fn direct_raw() -> kr_controller::service::net::platform_proxy::Raw {
        kr_controller::service::net::platform_proxy::Raw::MacOs(
            kr_controller::service::net::platform_proxy::MacOsSettings::default(),
        )
    }

    /// How many times the daemon read them.
    pub fn reads(&self) -> usize {
        self.reads.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl kr_controller::service::net::platform_proxy::PlatformSettings for ScriptedSettings {
    fn read(&self) -> kr_controller::service::net::platform_proxy::Reading {
        self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.reading.lock().expect("the scripted settings").clone()
    }
}

/// Writes the configuration document that follows the platform's proxy settings and selects the
/// authority feed at `feed` and the relay lease service at `relay`, where each is given.
pub fn write_following_document(
    host: &kr_ipc::testing::TempHost,
    feed: Option<&str>,
    relay: Option<&str>,
) {
    let mut document = kr_protocol::hostinfo::configuration::ConfigurationDocument::empty();
    document.revision = 1;
    document.network.platform_proxy = kr_protocol::scalars::Nullable::some(true);
    document.authority.origin = feed.map_or_else(kr_protocol::scalars::Nullable::null, |origin| {
        kr_protocol::scalars::Nullable::some(origin.to_owned())
    });
    document.relay.origin = relay.map_or_else(kr_protocol::scalars::Nullable::null, |origin| {
        kr_protocol::scalars::Nullable::some(origin.to_owned())
    });
    write_document(host, &document);
}

/// Writes the configuration document that selects the relay lease service at `origin`, or none,
/// into a host tree.
pub fn write_relay_document(host: &kr_ipc::testing::TempHost, origin: Option<&str>) {
    let mut document = kr_protocol::hostinfo::configuration::ConfigurationDocument::empty();
    document.revision = 1;
    document.relay.origin = origin.map_or_else(kr_protocol::scalars::Nullable::null, |origin| {
        kr_protocol::scalars::Nullable::some(origin.to_owned())
    });
    write_document(host, &document);
}

/// Gives the host of a stopped daemon an authorisation key of a new pair, the one the next daemon
/// on its tree signs with, and returns its public half.
pub fn replace_host_authorisation(
    host: &kr_ipc::testing::TempHost,
) -> kr_protocol::scalars::AuthorisationKey {
    let secrets = open_store_in(&host.environment().secrets_dir())
        .expect("a secret store for the test environment");
    let scope = net::device_key_scope(host.environment_id());
    let mut keys = kr_crypto::store::load_device_keys(secrets.store.as_ref(), &scope)
        .expect("the host's keys can be read")
        .expect("the host has keys");
    keys.authorisation =
        kr_crypto::keys::AuthorisationKeyPair::generate().expect("an authorisation key");
    kr_crypto::store::store_device_keys(secrets.store.as_ref(), &scope, &keys)
        .expect("the host's keys are stored");
    *keys.authorisation.public()
}

/// A device with keys of its own and an endpoint to dial from.
pub struct Device {
    keys: DeviceKeys,
    endpoint: Endpoint,
    identity: Arc<LocalIdentity>,
    /// The endpoints its paired dials made a connection over, held for as long as the device is, so
    /// that the connection stays up ([`PairedDial`]). A dial that fails adds none.
    dialers: Arc<std::sync::Mutex<Vec<Endpoint>>>,
}

impl Device {
    /// The device's own keys, for a suite that signs as the device.
    pub const fn keys(&self) -> &DeviceKeys {
        &self.keys
    }

    /// Creates a device that has not been paired with anything.
    pub async fn create() -> Self {
        Self::with_keys(DeviceKeys::generate().expect("device keys")).await
    }

    /// Creates a device that has not been paired with anything, over the endpoint `config` names.
    pub async fn create_on(config: &EndpointConfig) -> Self {
        Self::with_keys_on(config, DeviceKeys::generate().expect("device keys")).await
    }

    /// Creates an unpaired device holding `keys`.
    pub async fn with_keys(keys: DeviceKeys) -> Self {
        Self::with_keys_on(&loopback(), keys).await
    }

    /// Creates an unpaired device holding `keys`, over the endpoint `config` names.
    pub async fn with_keys_on(config: &EndpointConfig, keys: DeviceKeys) -> Self {
        let endpoint = kr_transport::endpoint::bind_dialer(config, &keys.transport)
            .await
            .expect("a dialling endpoint");
        // The identity a device presents before it is paired carries the identifier it will be
        // given; the host assigns the record's own identity when it commits the pairing.
        let device_id = DeviceId::new(kr_ipc::new_uuid());
        let identity = Arc::new(LocalIdentity::new(
            device_id,
            DeviceKeyRevision::new(1),
            *keys.transport.public(),
            keys.authorisation.clone(),
            build(),
        ));
        Self {
            keys,
            endpoint,
            identity,
            dialers: Arc::default(),
        }
    }

    /// Returns this device as a candidate for an invitation.
    #[must_use]
    pub fn candidate(&self) -> pairing::Candidate<'_> {
        pairing::Candidate {
            endpoint: &self.endpoint,
            identity: &self.identity,
            keys: &self.keys,
            declared: self.candidate_identity(),
        }
    }

    fn candidate_identity(&self) -> CandidateIdentity {
        CandidateIdentity {
            keys: self.keys.public_keys(),
            device_key_revision: DeviceKeyRevision::new(1),
            device_name: DeviceName::new("A test phone").expect("a name"),
            platform: DevicePlatform::Android,
            endpoint_id: *self.keys.transport.public(),
        }
    }

    /// The endpoint this device dials from.
    #[must_use]
    pub const fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    /// The socket addresses this device's own endpoint holds for `host`: the ones it dialled, and
    /// the ones an earlier incarnation of the host answered at.
    pub async fn addresses_held_for(&self, host: &Host) -> Vec<std::net::SocketAddr> {
        held_addresses(&self.endpoint, endpoint_id_of(host)).await
    }

    /// How many endpoints the device keeps for its paired dials: one for each dial that made a
    /// connection, and none for a dial that did not.
    pub fn dialers_kept(&self) -> usize {
        self.dialers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// The identity this device presents once the host has given it `device_id`.
    pub fn paired_identity(&self, device_id: DeviceId) -> Arc<LocalIdentity> {
        self.paired_identity_receiving(device_id, kr_protocol::hello::ReceiveLimits::default())
    }

    /// The identity this device presents when it says it can receive `max_receive` and no more.
    pub fn paired_identity_receiving(
        &self,
        device_id: DeviceId,
        max_receive: kr_protocol::hello::ReceiveLimits,
    ) -> Arc<LocalIdentity> {
        let mut identity = LocalIdentity::new(
            device_id,
            DeviceKeyRevision::new(1),
            *self.keys.transport.public(),
            self.keys.authorisation.clone(),
            build(),
        );
        identity.max_receive = max_receive;
        Arc::new(identity)
    }

    /// The identity of a device whose build offers the capability of the quiet item kind, as a
    /// phone build of this release does: the identity of the other cases offers none.
    pub fn paired_identity_offering_items(&self, device_id: DeviceId) -> Arc<LocalIdentity> {
        let mut identity = LocalIdentity::new(
            device_id,
            DeviceKeyRevision::new(1),
            *self.keys.transport.public(),
            self.keys.authorisation.clone(),
            build(),
        );
        identity.capabilities.insert(
            kr_protocol::ids::CapabilityId::new(kr_protocol::question::QUESTION_ITEMS_CAPABILITY)
                .expect("a capability identifier"),
        );
        Arc::new(identity)
    }
}

/// A grant carrying exactly the rights named, over every environment and session.
#[must_use]
pub fn proposal(actions: &[ActionRight]) -> ProposedGrant {
    ProposedGrant {
        parent_grant_id: kr_protocol::scalars::Nullable::null(),
        environment_selector: EnvironmentSelector::Any,
        session_selector: SessionSelector::Any,
        actions: actions.iter().copied().collect(),
        history: HistoryScope {
            lower_bound_ms: kr_protocol::scalars::Nullable::null(),
            include_live_screen: true,
            named_questions: CanonicalSet::new(),
            named_approvals: CanonicalSet::new(),
        },
        // A session invitation expires: persistent access is what owner pairing is for.
        expiry: GrantExpiry::At {
            expires_at_ms: kr_protocol::scalars::TimestampMs::new(
                kr_ipc::now_ms().get().saturating_add(24 * 60 * 60 * 1000),
            ),
        },
        organisation: kr_protocol::scalars::Nullable::null(),
    }
}

/// Establishes a host's first owner: pairs `owner` as a device with a personal owner grant, through
/// the initial bootstrap, over the host's own local socket.
///
/// The bootstrap's confirmations come from a key made for the ceremony, which is what the command
/// line does at an interactive terminal; the daemon cannot see that terminal, and the key proves
/// only that the same caller answered both challenges.
pub async fn bootstrap_owner(host: &Host, owner: &DeviceKeys) -> (Device, DeviceRecord) {
    let device = Device::with_keys(owner.clone()).await;
    let ceremony = DeviceKeys::generate().expect("a ceremony key");
    let signer = pairing::Signer::Bootstrap(&ceremony.authorisation);
    let mut client = host.client().await;
    let proposal = kr_pairing::grants::personal_owner_grant();
    let invited = pairing::invite_direct(
        host.environment_id,
        &mut client,
        InviteGrantKind::PersonalOwner,
        &proposal,
        &signer,
    )
    .await
    .expect("the host issues its first owner's invitation");
    let (connection, _candidate, _value) = pairing::redeem(&device.candidate(), &invited).await;
    let confirmed = pairing::confirm_candidate(
        host.environment_id,
        &mut client,
        invited.invitation_id,
        &signer,
    )
    .await
    .expect("the first owner is confirmed");
    assert!(
        confirmed.event.first_owner,
        "the bootstrap establishes the first owner"
    );
    connection.close(0u32.into(), b"paired");
    let record = host.record_of(confirmed.device_id);
    (device, record)
}

/// Runs a complete direct pairing under an exact proposed grant, and returns the committed record.
///
/// The owner half is the owner device's: issuing an invitation and approving a candidate each
/// need a fresh owner confirmation, which that device signs after its own ceremony. The owner's
/// local client relays the proofs; the daemon checks them against the paired owner device.
pub async fn pair_with(
    host: &Host,
    device: &Device,
    owner: &DeviceKeys,
    proposal: ProposedGrant,
) -> DeviceRecord {
    pair_keeping_the_invitation(host, device, owner, proposal)
        .await
        .0
}

/// Runs the pairing [`pair_with`] does, and returns the invitation it was made under and the value
/// both devices showed, for a suite that looks for them somewhere they must not be.
pub async fn pair_keeping_the_invitation(
    host: &Host,
    device: &Device,
    owner: &DeviceKeys,
    proposal: ProposedGrant,
) -> (
    DeviceRecord,
    kr_protocol::invitation::PairInviteResult,
    String,
) {
    let signer = pairing::Signer::OwnerDevice(owner);
    let mut client = host.client().await;
    let invited = pairing::invite_direct(
        host.environment_id,
        &mut client,
        InviteGrantKind::SessionInvitation,
        &proposal,
        &signer,
    )
    .await
    .expect("an invitation");
    let (connection, mut candidate, verification_value) =
        pairing::redeem(&device.candidate(), &invited).await;
    let status = pairing::owner_status(&mut client, invited.invitation_id)
        .await
        .expect("the owner's view");
    let shown = status
        .owner
        .0
        .and_then(|view| view.candidate.0)
        .expect("a candidate the owner is shown");
    assert_eq!(
        shown.verification_value, verification_value,
        "both devices show one value"
    );
    let confirmed = pairing::confirm_candidate(
        host.environment_id,
        &mut client,
        invited.invitation_id,
        &signer,
    )
    .await
    .expect("the pairing commits");

    // And the candidate learns it happened through the surface it is already on.
    let status: PairStatusResult = candidate
        .call(
            Method::PairStatus,
            &PairStatusParams {
                invitation_id: invited.invitation_id,
            },
        )
        .await
        .expect("the host answers the candidate");
    assert!(
        matches!(
            status.status,
            kr_protocol::pairing::PairStatus::Committed { device_id, .. }
                if device_id == confirmed.device_id
        ),
        "the candidate is told which device it became: {:?}",
        status.status
    );
    connection.close(0u32.into(), b"paired");
    (
        host.record_of(confirmed.device_id),
        invited,
        verification_value,
    )
}

/// Connects a paired device to the host it was paired with.
pub async fn connect(host: &Host, device: &Device, record: &DeviceRecord) -> Session {
    Session::start(Arc::new(paired_dial(host, device, record).dial().await)).expect("a session")
}

/// As [`connect`], for a device whose build offers the capability of the quiet item kind.
pub async fn connect_offering_items(
    host: &Host,
    device: &Device,
    record: &DeviceRecord,
) -> Session {
    let mut dial = paired_dial(host, device, record);
    dial.identity = device.paired_identity_offering_items(record.device_id);
    Session::start(Arc::new(dial.dial().await)).expect("a session")
}

/// What a paired device needs to dial the host it was paired with, again and again, with nothing of
/// the host or the device held: for a suite that puts something of its own between the device's
/// session and the host.
///
/// A dial goes out from an endpoint of its own that has the device's identity and has dialled
/// nothing before, because an endpoint that dialled the host remembers the addresses it had before
/// a restart, and on a machine that starts hundreds of hosts another host answers at one of them
/// with its own key. The cases therefore do not exercise a reconnect from an endpoint that
/// remembers a host's old addresses.
#[derive(Clone)]
pub struct PairedDial {
    from: DialFrom,
    addr: EndpointAddr,
    identity: Arc<LocalIdentity>,
    host_record: PairedPeer,
    /// When the host's start returned, for the report of a connect that fails.
    host_started: std::time::Instant,
}

/// The endpoint a paired dial goes out from.
#[derive(Clone)]
enum DialFrom {
    /// The device's own endpoint, for a dial through a relay, which the endpoint is bound to.
    Kept(Endpoint),
    /// An endpoint over loopback with the device's identity, bound at its first use: the first
    /// dial, the first read of the addresses it holds, or the first shut. The dial holds it for as
    /// long as the dial lives, and the device's list takes it only once a connection is made over
    /// it, so a dial that fails leaves no socket behind it.
    Fresh {
        keys: kr_crypto::keys::TransportIdentityKeyPair,
        bound: Arc<tokio::sync::OnceCell<Endpoint>>,
        /// The device's list, which holds the endpoint for as long as the device lives once a
        /// connection is made over it, so that the connection stays up.
        kept: Arc<std::sync::Mutex<Vec<Endpoint>>>,
        /// Whether the endpoint is in `kept` already, so that a second connection over it does
        /// not add it again.
        is_kept: Arc<std::sync::atomic::AtomicBool>,
    },
}

impl DialFrom {
    /// A fresh endpoint of `device`'s identity, not yet bound.
    fn fresh(device: &Device) -> Self {
        Self::Fresh {
            keys: device.keys.transport.clone(),
            bound: Arc::default(),
            kept: Arc::clone(&device.dialers),
            is_kept: Arc::default(),
        }
    }

    async fn endpoint(&self) -> Endpoint {
        match self {
            Self::Kept(endpoint) => endpoint.clone(),
            Self::Fresh { keys, bound, .. } => bound
                .get_or_init(|| async {
                    kr_transport::endpoint::bind_dialer(&loopback(), keys)
                        .await
                        .expect("a dialling endpoint")
                })
                .await
                .clone(),
        }
    }

    /// Hands a fresh endpoint to the device's list, once, after a connection is made over it.
    fn keep(&self) {
        let Self::Fresh {
            bound,
            kept,
            is_kept,
            ..
        } = self
        else {
            return;
        };
        let Some(endpoint) = bound.get() else {
            return;
        };
        if !is_kept.swap(true, std::sync::atomic::Ordering::AcqRel) {
            kept.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(endpoint.clone());
        }
    }
}

impl PairedDial {
    /// One connection of the device's to the host, authorised as the device, or the refusal the
    /// host gave it. An attempt the transport gave up on is made again, so the outcome is what the
    /// host decided and never that nothing answered.
    ///
    /// # Errors
    ///
    /// Returns the client's error when the host refuses the connection or it cannot be made.
    pub async fn try_dial(&self) -> std::result::Result<NetworkTransport, kr_client::ClientError> {
        let outcome = pairing::connect_until_answered(
            &self.from.endpoint().await,
            self.addr.clone(),
            &self.identity,
            &self.host_record,
        )
        .await;
        if outcome.is_ok() {
            self.from.keep();
        }
        outcome
    }

    /// The socket addresses the endpoint this dial goes out from holds for the host: none until
    /// the endpoint has dialled it, and then the addresses it dialled and learned.
    pub async fn addresses_held_for_the_host(&self) -> Vec<std::net::SocketAddr> {
        held_addresses(&self.from.endpoint().await, self.addr.id).await
    }

    /// Shuts the endpoint this dial goes out from, so that every connect of it fails at once: for
    /// a case that shows what a connect that cannot be made says.
    pub async fn shut_its_endpoint(&self) {
        self.from.endpoint().await.close().await;
    }

    /// One connection of the device's to the host, authorised as the device. When it cannot be
    /// made the case fails with the layer that failed, the error's chain, each attempt and what
    /// the process logged ([`connect_report`]).
    pub async fn dial(&self) -> NetworkTransport {
        match connect_report::dial(self).await {
            Ok(transport) => transport,
            Err(failed) => failed.into_panic(),
        }
    }

    /// One connection of the device's to the host, authorised as the device, kept as the
    /// connection itself and its handshake's result, for a suite that reads why it closed.
    pub async fn dial_held(
        &self,
    ) -> (
        iroh::endpoint::Connection,
        kr_transport::handshake::AuthorisedConnection,
    ) {
        let endpoint = self.from.endpoint().await;
        let connection = pairing::until_answered(
            || {
                kr_transport::endpoint::connect(
                    &endpoint,
                    self.addr.clone(),
                    kr_protocol::hello::ALPN,
                )
            },
            pairing::transport_error_gave_up_unanswered,
        )
        .await
        .expect("the host is reachable");
        self.from.keep();
        let authorised =
            kr_transport::handshake::connect(&connection, &self.identity, &self.host_record)
                .await
                .expect("the paired device is authorised");
        (connection, authorised)
    }
}

/// A connection to the host that its device made and then leaves unread, and the endpoint it was
/// made over.
pub struct Unread {
    /// The device's endpoint, held so that its connection stays up.
    pub endpoint: Endpoint,
    /// The connection itself.
    pub connection: iroh::endpoint::Connection,
    /// The handshake's result, whose control stream the device never reads.
    pub authorised: kr_transport::handshake::AuthorisedConnection,
}

/// One connection of `device`'s to `host`, authorised as the device, over an endpoint of its own
/// that lets the host send no more than `window` bytes on a stream before the device has read
/// some. The device reads the handshake, which gives the host the credit it needs for that, and
/// then reads nothing, so a word of the host's that is longer than `window` waits for credit that
/// never comes.
///
/// # Panics
///
/// Panics when the device cannot bind an endpoint, reach the host or be authorised.
pub async fn dial_unread(
    host: &Host,
    device: &Device,
    record: &DeviceRecord,
    window: u32,
) -> Unread {
    use iroh::endpoint::{QuicTransportConfig, VarInt, presets};

    let dial = paired_dial(host, device, record);
    let seed = device.keys().transport.export_endpoint_seed();
    let endpoint = Endpoint::builder(presets::Minimal)
        .secret_key(iroh::SecretKey::from_bytes(seed.expose()))
        .transport_config(
            QuicTransportConfig::builder()
                .stream_receive_window(VarInt::from_u32(window))
                .max_concurrent_uni_streams(VarInt::from_u32(0))
                .max_concurrent_bidi_streams(VarInt::from_u32(0))
                .build(),
        )
        .relay_mode(iroh::RelayMode::Disabled)
        .clear_ip_transports()
        .bind_addr("127.0.0.1:0")
        .expect("a loopback address")
        .bind()
        .await
        .expect("an endpoint that dials");
    // The host admits a burst of new connections and returns a place at a fixed rate, so an
    // attempt it turned away for that is made again.
    let deadline = tokio::time::Instant::now() + LONG_WAIT;
    let connection = loop {
        match kr_transport::endpoint::connect(
            &endpoint,
            dial.addr.clone(),
            kr_protocol::hello::ALPN,
        )
        .await
        {
            Ok(connection) => break connection,
            Err(error) if tokio::time::Instant::now() >= deadline => {
                panic!("the host is reachable: {error:?}")
            }
            Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
        }
    };
    let authorised =
        kr_transport::handshake::connect(&connection, &dial.identity, &dial.host_record)
            .await
            .expect("the paired device is authorised");
    Unread {
        endpoint,
        connection,
        authorised,
    }
}

/// How `device`, paired as `record`, dials `host`.
pub fn paired_dial(host: &Host, device: &Device, record: &DeviceRecord) -> PairedDial {
    paired_dial_receiving(
        host,
        device,
        record,
        kr_protocol::hello::ReceiveLimits::default(),
    )
}

/// How `device`, paired as `record`, dials `host` saying it can receive `max_receive` and no more.
pub fn paired_dial_receiving(
    host: &Host,
    device: &Device,
    record: &DeviceRecord,
    max_receive: kr_protocol::hello::ReceiveLimits,
) -> PairedDial {
    let mut dial = paired_dial_by(host, device, record);
    dial.identity = device.paired_identity_receiving(record.device_id, max_receive);
    for socket in host.network.bound_sockets() {
        dial.addr = dial.addr.with_ip_addr(socket);
    }
    dial
}

/// How `device`, paired as `record`, dials `host` through the relay at `relay` and by no other
/// route: the host's address names that relay and no socket. The dial goes out from the device's
/// own endpoint, which is the one bound to the relay.
pub fn paired_dial_through(
    host: &Host,
    device: &Device,
    record: &DeviceRecord,
    relay: &iroh::RelayUrl,
) -> PairedDial {
    let mut dial = paired_dial_by(host, device, record);
    dial.from = DialFrom::Kept(device.endpoint.clone());
    dial.addr = dial.addr.with_relay_url(relay.clone());
    dial
}

/// The identity a device dials `host` by.
fn endpoint_id_of(host: &Host) -> iroh::EndpointId {
    iroh::PublicKey::from_bytes(host.network.endpoint_id().as_bytes())
        .expect("a usable endpoint identity")
}

/// The socket addresses `endpoint` holds for `peer`, in order; none when it holds nothing for it.
async fn held_addresses(endpoint: &Endpoint, peer: iroh::EndpointId) -> Vec<std::net::SocketAddr> {
    let mut held = endpoint
        .remote_info(peer)
        .await
        .map(|info| {
            info.addrs()
                .filter_map(|address| match address.addr() {
                    iroh::TransportAddr::Ip(socket) => Some(*socket),
                    _ => None,
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    held.sort();
    held
}

fn paired_dial_by(host: &Host, device: &Device, record: &DeviceRecord) -> PairedDial {
    let pairing = host.network.pairing();
    let host_record = PairedPeer {
        device_id: pairing.identity().device_id,
        device_key_revision: DeviceKeyRevision::new(1),
        authorisation: pairing.identity().keys.authorisation,
        endpoint_id: host.network.endpoint_id(),
    };
    let addr = EndpointAddr::new(endpoint_id_of(host));
    PairedDial {
        from: DialFrom::fresh(device),
        addr,
        identity: device.paired_identity(record.device_id),
        host_record,
        host_started: host.started,
    }
}

/// A paired device that sends its own frames.
///
/// A client library allocates an action identity for every mutation, which is exactly right for a
/// client and no use at all to a suite that has to submit *the same* action twice. This connects
/// the same authorised transport and puts the frames on it directly.
///
/// A task reads the control stream from the moment of the connection, as a client's session does,
/// so a window the host renews to is the one the next mutation is presented under.
pub struct RawDevice {
    transport: Arc<NetworkTransport>,
    /// The action window the connection started with.
    first_window: kr_protocol::ids::ActionWindowId,
    windows: Arc<Windows>,
    next_request: std::sync::atomic::AtomicU64,
    /// The frames the reading task has found, in the order they arrived.
    heard: tokio::sync::Mutex<Heard>,
    /// Whether a wait for an answer keeps the frames it passes over, for [`Self::next_frame`].
    keeps: bool,
    /// The frames a wait for an answer passed over, which [`Self::next_frame`] gives back first.
    kept: std::sync::Mutex<std::collections::VecDeque<kr_protocol::envelope::ControlFrame>>,
    reading: tokio::task::JoinHandle<()>,
    /// How long a mutation this connection sends asks to stand, from the moment the host receives it,
    /// and how long [`Self::mutate_in`] waits for its answer.
    request_life: Duration,
}

/// The frames a task reading a control stream passes on, in the order they arrived.
type Heard = tokio::sync::mpsc::UnboundedReceiver<kr_protocol::envelope::ControlFrame>;

/// The action windows the host has given one connection: the one it started with, and then each
/// one the host renewed it to.
struct Windows {
    current: std::sync::Mutex<kr_protocol::ids::ActionWindowId>,
    /// How many times the host has renewed the window.
    renewals: tokio::sync::watch::Sender<usize>,
}

impl Drop for RawDevice {
    fn drop(&mut self) {
        // The reading task holds the transport, so it ends with the device.
        self.reading.abort();
    }
}

impl RawDevice {
    /// Connects a paired device and claims the receive side of its control stream.
    pub async fn connect(host: &Host, device: &Device, record: &DeviceRecord) -> Self {
        match Self::dialled(paired_dial(host, device, record)).await {
            Ok(device) => device,
            Err(failed) => failed.into_panic(),
        }
    }

    /// A paired connection that offers no setup capability.
    pub async fn without_setup(host: &Host, device: &Device, record: &DeviceRecord) -> Self {
        let mut dial = paired_dial(host, device, record);
        let identity = Arc::get_mut(&mut dial.identity).expect("fresh identity");
        identity.capabilities = identity
            .capabilities
            .iter()
            .filter(|item| item.as_str() != kr_protocol::confirmation::SETUP_CAPABILITY)
            .cloned()
            .collect();
        match Self::dialled(dial).await {
            Ok(device) => device,
            Err(failed) => failed.into_panic(),
        }
    }

    /// A paired connection that offers no checked Clear capability.
    pub async fn without_clear(host: &Host, device: &Device, record: &DeviceRecord) -> Self {
        let mut dial = paired_dial(host, device, record);
        let identity = Arc::get_mut(&mut dial.identity).expect("fresh identity");
        identity.capabilities = identity
            .capabilities
            .iter()
            .filter(|item| item.as_str() != kr_protocol::action::DRAFT_CLEAR_CAPABILITY)
            .cloned()
            .collect();
        match Self::dialled(dial).await {
            Ok(device) => device,
            Err(failed) => failed.into_panic(),
        }
    }

    /// Connects a paired device that says it can receive `max_receive` and no more.
    pub async fn connect_receiving(
        host: &Host,
        device: &Device,
        record: &DeviceRecord,
        max_receive: kr_protocol::hello::ReceiveLimits,
    ) -> Self {
        match Self::dialled(paired_dial_receiving(host, device, record, max_receive)).await {
            Ok(device) => device,
            Err(failed) => failed.into_panic(),
        }
    }

    /// Connects a device under the identity `record` gave it, and returns why the host did not let
    /// it in where it did not: a device that is not paired with `host` is one such. An attempt the
    /// transport gave up on is made again, so a refusal is the host's own.
    ///
    /// # Errors
    ///
    /// Returns the client's error when the host refuses the connection or it cannot be made.
    pub async fn admitted(
        host: &Host,
        device: &Device,
        record: &DeviceRecord,
    ) -> std::result::Result<Self, kr_client::ClientError> {
        Self::dialled(paired_dial(host, device, record))
            .await
            .map_err(|failed| failed.error)
    }

    /// As [`Self::admitted`], for a device that says it can receive `max_receive` and no more.
    ///
    /// # Errors
    ///
    /// Returns the client's error when the host refuses the connection or it cannot be made.
    pub async fn admitted_receiving(
        host: &Host,
        device: &Device,
        record: &DeviceRecord,
        max_receive: kr_protocol::hello::ReceiveLimits,
    ) -> std::result::Result<Self, kr_client::ClientError> {
        Self::dialled(paired_dial_receiving(host, device, record, max_receive))
            .await
            .map_err(|failed| failed.error)
    }

    async fn dialled(dial: PairedDial) -> std::result::Result<Self, connect_report::DialFailed> {
        let transport = connect_report::dial(&dial).await?;
        let first = {
            use kr_client::transport::ControlTransport as _;
            transport.initial_action_window().action_window_id.clone()
        };
        let transport = Arc::new(transport);
        let windows = Arc::new(Windows {
            current: std::sync::Mutex::new(first.clone()),
            renewals: tokio::sync::watch::channel(0).0,
        });
        let (found, heard) = tokio::sync::mpsc::unbounded_channel();
        let reading = tokio::spawn({
            use kr_client::transport::ControlTransport as _;
            use kr_protocol::envelope::{ControlEvent, ControlFrame};

            let transport = Arc::clone(&transport);
            let windows = Arc::clone(&windows);
            async move {
                while let Ok(Some(frame)) = transport.recv().await {
                    if let ControlFrame::Event(ControlEvent::ActionWindowRenewed(window)) = &frame {
                        *windows
                            .current
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) =
                            window.action_window_id.clone();
                        windows.renewals.send_modify(|renewals| *renewals += 1);
                    }
                    if found.send(frame).is_err() {
                        break;
                    }
                }
            }
        });
        Ok(Self {
            transport,
            first_window: first,
            windows,
            next_request: std::sync::atomic::AtomicU64::new(1),
            heard: tokio::sync::Mutex::new(heard),
            keeps: false,
            kept: std::sync::Mutex::new(std::collections::VecDeque::new()),
            reading,
            request_life: Duration::from_secs(120),
        })
    }

    /// Makes the waits of this connection for an answer keep every frame they pass over, in the
    /// order the frames arrived, and [`Self::next_frame`] and [`Self::next_answer`] give those back
    /// before anything that arrives later.
    ///
    /// A call is answered by the frame that names it, and a wait for that answer reads past every
    /// other frame. The host may send the first frames of a subscription before it answers the call
    /// that began it, so a suite that watches for one of them keeps what the call passes over. A
    /// connection that does not ask drops them: a frame kept for a suite that never reads it would
    /// be taken for a later one.
    #[must_use]
    pub fn keeping_what_a_wait_passes_over(mut self) -> Self {
        self.keeps = true;
        self
    }

    /// Keeps `frame`, which a wait for an answer has read past, when this connection keeps them.
    fn passed_over(&self, frame: kr_protocol::envelope::ControlFrame) {
        if self.keeps {
            self.kept
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push_back(frame);
        }
    }

    /// Has the mutations this connection sends ask to stand for `life` from the moment the host
    /// receives them, and [`Self::mutate_in`] wait that long for an answer. A case that holds a
    /// request at the host for as long as the case takes has the host's own limit on the request
    /// stand at the longest the protocol allows.
    #[must_use]
    pub fn lasting(mut self, life: Duration) -> Self {
        self.request_life = life;
        self
    }

    /// The next frame the host sent that nothing has read, or `None` when the control stream has
    /// ended.
    async fn heard_next(&self) -> Option<kr_protocol::envelope::ControlFrame> {
        self.heard.lock().await.recv().await
    }

    /// The action window this connection started with, which the host's renewals leave behind.
    pub fn first_action_window_id(&self) -> kr_protocol::ids::ActionWindowId {
        self.first_window.clone()
    }

    /// Waits until the host has renewed this connection's action window `times` times since the
    /// connection began. The host renews at half the window's validity, so each renewal comes at
    /// least that long after the one before it.
    ///
    /// # Panics
    ///
    /// Panics when it has not within two minutes, which only a host that renews no more ends.
    pub async fn until_renewed(&self, times: usize) {
        let mut renewals = self.windows.renewals.subscribe();
        tokio::time::timeout(
            Duration::from_secs(120),
            renewals.wait_for(|renewed| *renewed >= times),
        )
        .await
        .expect("the host renews the window in time")
        .expect("the connection still holds its windows");
    }

    /// Submits one mutation under the action identity given, and returns what the host answered.
    ///
    /// # Panics
    ///
    /// Panics when the host ends the control stream instead of answering; a suite whose mutation
    /// can withdraw the connection it was sent on asks [`Self::try_mutate`].
    pub async fn mutate<P: serde::Serialize + ?Sized>(
        &self,
        method: Method,
        action_id: kr_protocol::ids::ActionId,
        target: kr_protocol::envelope::ActionTarget,
        params: &P,
    ) -> std::result::Result<kr_protocol::envelope::ParamsValue, ProtocolError> {
        self.mutate_in(self.action_window_id(), method, action_id, target, params)
            .await
    }

    /// Submits one mutation as [`Self::mutate`] does, and returns `None` when the host ended the
    /// control stream instead of answering it: a mutation that makes the host withdraw the
    /// connection it came on may be answered or may lose its answer to the withdrawal.
    pub async fn try_mutate<P: serde::Serialize + ?Sized>(
        &self,
        method: Method,
        action_id: kr_protocol::ids::ActionId,
        target: kr_protocol::envelope::ActionTarget,
        params: &P,
    ) -> Option<std::result::Result<kr_protocol::envelope::ParamsValue, ProtocolError>> {
        self.try_mutate_in(self.action_window_id(), method, action_id, target, params)
            .await
    }

    /// Submits one mutation that names the subject facts it expects, and returns what the host
    /// answered.
    ///
    /// # Panics
    ///
    /// Panics when the host ends the control stream instead of answering.
    pub async fn mutate_expecting<E: serde::Serialize + ?Sized, P: serde::Serialize + ?Sized>(
        &self,
        method: Method,
        action_id: kr_protocol::ids::ActionId,
        target: kr_protocol::envelope::ActionTarget,
        expected: &E,
        params: &P,
    ) -> std::result::Result<kr_protocol::envelope::ParamsValue, ProtocolError> {
        use kr_client::transport::ControlTransport as _;
        use kr_protocol::envelope::{ControlFrame, Outcome, ParamsValue};

        let (request_id, mut frame) = self.mutation_frame(
            None,
            self.action_window_id(),
            method,
            action_id,
            target,
            params,
        );
        if let ControlFrame::Mutation(request) = &mut frame {
            request.expected = ParamsValue::from_typed(expected).expect("the facts encode");
        }
        self.transport
            .send(&frame)
            .await
            .expect("the frame is sent");
        loop {
            match self.heard_next().await {
                Some(ControlFrame::Response(response)) if response.request_id == request_id => {
                    return match response.outcome {
                        Outcome::Ok(value) => Ok(value),
                        Outcome::Error(error) => Err(error),
                    };
                }
                Some(other) => self.passed_over(other),
                None => panic!("the host ended the control stream instead of answering"),
            }
        }
    }

    /// The action window this connection holds: the one it was given, or the last one the host
    /// renewed it to.
    pub fn action_window_id(&self) -> kr_protocol::ids::ActionWindowId {
        self.windows
            .current
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// The frame that submits one mutation, and the request it is.
    fn mutation_frame<P: serde::Serialize + ?Sized>(
        &self,
        grant_id: Option<kr_protocol::ids::GrantId>,
        action_window_id: kr_protocol::ids::ActionWindowId,
        method: Method,
        action_id: kr_protocol::ids::ActionId,
        target: kr_protocol::envelope::ActionTarget,
        params: &P,
    ) -> (
        kr_protocol::ids::RequestId,
        kr_protocol::envelope::ControlFrame,
    ) {
        use kr_protocol::envelope::{ControlFrame, MutationRequest, ParamsValue};

        let request_id = kr_protocol::ids::RequestId::new(
            self.next_request
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        );
        let frame = ControlFrame::Mutation(Box::new(MutationRequest {
            request_id,
            method: method.into(),
            method_version: method.entry().version,
            action_id,
            grant_id: kr_protocol::scalars::Nullable(grant_id),
            target,
            expected: ParamsValue::empty(),
            action_window_id,
            requested_ttl_ms: kr_protocol::scalars::DurationMs::new(
                u64::try_from(self.request_life.as_millis()).expect("a life in milliseconds"),
            ),
            params: ParamsValue::from_typed(params).expect("the parameters encode"),
        }));
        (request_id, frame)
    }

    /// Submits one mutation and does not wait for the answer, and returns the request it is.
    pub async fn submit<P: serde::Serialize + ?Sized>(
        &self,
        method: Method,
        action_id: kr_protocol::ids::ActionId,
        target: kr_protocol::envelope::ActionTarget,
        params: &P,
    ) -> kr_protocol::ids::RequestId {
        use kr_client::transport::ControlTransport as _;

        let (request_id, frame) = self.mutation_frame(
            None,
            self.action_window_id(),
            method,
            action_id,
            target,
            params,
        );
        self.transport
            .send(&frame)
            .await
            .expect("the frame is sent");
        request_id
    }

    /// Reads what the host sends until it closes the control stream, and says whether it answered
    /// `request` before it did.
    ///
    /// `None` when the stream was still open at the end of `patience`: a caller that says the host
    /// closes it inside a given time is told so by this.
    pub async fn answered_before_closing(
        &self,
        request: kr_protocol::ids::RequestId,
        patience: Duration,
    ) -> Option<bool> {
        use kr_protocol::envelope::ControlFrame;

        let deadline = tokio::time::Instant::now() + patience;
        loop {
            match tokio::time::timeout_at(deadline, self.heard_next()).await {
                Err(_) => return None,
                Ok(Some(ControlFrame::Response(response))) if response.request_id == request => {
                    return Some(true);
                }
                Ok(Some(_)) => {}
                Ok(None) => return Some(false),
            }
        }
    }

    /// Submits one mutation under the action identity and the action window given, which is how a
    /// device presents an action again on a later connection.
    pub async fn mutate_in<P: serde::Serialize + ?Sized>(
        &self,
        action_window_id: kr_protocol::ids::ActionWindowId,
        method: Method,
        action_id: kr_protocol::ids::ActionId,
        target: kr_protocol::envelope::ActionTarget,
        params: &P,
    ) -> std::result::Result<kr_protocol::envelope::ParamsValue, ProtocolError> {
        self.try_mutate_in(action_window_id, method, action_id, target, params)
            .await
            .expect("the host answers on an open control stream")
    }

    /// As [`Self::mutate_in`], and `None` when the host ended the control stream instead.
    pub async fn try_mutate_in<P: serde::Serialize + ?Sized>(
        &self,
        action_window_id: kr_protocol::ids::ActionWindowId,
        method: Method,
        action_id: kr_protocol::ids::ActionId,
        target: kr_protocol::envelope::ActionTarget,
        params: &P,
    ) -> Option<std::result::Result<kr_protocol::envelope::ParamsValue, ProtocolError>> {
        use kr_protocol::envelope::{ControlFrame, Outcome};

        match self
            .try_answer_in(None, action_window_id, method, action_id, target, params)
            .await?
        {
            ControlFrame::Response(response) => Some(match response.outcome {
                Outcome::Ok(value) => Ok(value),
                Outcome::Error(error) => Err(error),
            }),
            other => panic!("the host answered with a frame that is not a response: {other:?}"),
        }
    }

    /// As [`Self::mutate_in`], for an action that names the grant it acts under.
    pub async fn mutate_naming_in<P: serde::Serialize + ?Sized>(
        &self,
        grant_id: kr_protocol::ids::GrantId,
        action_window_id: kr_protocol::ids::ActionWindowId,
        method: Method,
        action_id: kr_protocol::ids::ActionId,
        target: kr_protocol::envelope::ActionTarget,
        params: &P,
    ) -> std::result::Result<kr_protocol::envelope::ParamsValue, ProtocolError> {
        use kr_protocol::envelope::{ControlFrame, Outcome};

        match self
            .try_answer_in(
                Some(grant_id),
                action_window_id,
                method,
                action_id,
                target,
                params,
            )
            .await
            .expect("the host answers on an open control stream")
        {
            ControlFrame::Response(response) => match response.outcome {
                Outcome::Ok(value) => Ok(value),
                Outcome::Error(error) => Err(error),
            },
            other => panic!("the host answered with a frame that is not a response: {other:?}"),
        }
    }

    /// Submits one mutation, naming the grant it acts under when `grant_id` is given, and returns
    /// the frame the host answered it with, a receipt included, or `None` when the host ended the
    /// control stream instead.
    pub async fn try_answer_in<P: serde::Serialize + ?Sized>(
        &self,
        grant_id: Option<kr_protocol::ids::GrantId>,
        action_window_id: kr_protocol::ids::ActionWindowId,
        method: Method,
        action_id: kr_protocol::ids::ActionId,
        target: kr_protocol::envelope::ActionTarget,
        params: &P,
    ) -> Option<kr_protocol::envelope::ControlFrame> {
        use kr_client::transport::ControlTransport as _;
        use kr_protocol::envelope::ControlFrame;

        let (request_id, frame) = self.mutation_frame(
            grant_id,
            action_window_id,
            method,
            action_id,
            target,
            params,
        );
        if self.transport.send(&frame).await.is_err() {
            return None;
        }
        let deadline = tokio::time::Instant::now() + self.request_life;
        loop {
            let frame = tokio::time::timeout_at(deadline, self.heard_next())
                .await
                .expect("the host answers in time");
            let frame = frame?;
            match &frame {
                ControlFrame::Response(response) if response.request_id == request_id => {
                    return Some(frame);
                }
                ControlFrame::Receipt(response) if response.request_id == request_id => {
                    return Some(frame);
                }
                _ => self.passed_over(frame),
            }
        }
    }

    /// The frame that sends one read, and the request it is.
    fn read_frame<P: serde::Serialize + ?Sized>(
        &self,
        method: Method,
        params: &P,
    ) -> (
        kr_protocol::ids::RequestId,
        kr_protocol::envelope::ControlFrame,
    ) {
        use kr_protocol::envelope::{ControlFrame, ParamsValue, Request};

        let request_id = kr_protocol::ids::RequestId::new(
            self.next_request
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        );
        let frame = ControlFrame::Request(Request {
            request_id,
            method: method.into(),
            method_version: method.entry().version,
            params: ParamsValue::from_typed(params).expect("the parameters encode"),
        });
        (request_id, frame)
    }

    /// Sends one read and does not wait for the answer, and returns the request it is.
    pub async fn submit_read<P: serde::Serialize + ?Sized>(
        &self,
        method: Method,
        params: &P,
    ) -> kr_protocol::ids::RequestId {
        use kr_client::transport::ControlTransport as _;

        let (request_id, frame) = self.read_frame(method, params);
        self.transport
            .send(&frame)
            .await
            .expect("the frame is sent");
        request_id
    }

    /// The next frame the host sends that nothing has read, or `None` when `within` passes first or
    /// the control stream ends.
    ///
    /// A task reads the stream, so a call that gives up loses nothing: a read of the stream that is
    /// dropped part way through a frame cannot be resumed. A frame read here is gone for
    /// [`Self::read`] and [`Self::mutate`], which look for the answer to their own request. A
    /// connection that keeps what its waits pass over ([`Self::keeping_what_a_wait_passes_over`])
    /// gives those frames back first, in the order they arrived.
    pub async fn next_frame(
        &self,
        within: Duration,
    ) -> Option<kr_protocol::envelope::ControlFrame> {
        let kept = self
            .kept
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pop_front();
        if kept.is_some() {
            return kept;
        }
        tokio::time::timeout(within, self.heard_next()).await.ok()?
    }

    /// The next answer the host sends, to whichever request, or `None` when `within` passes first
    /// or the control stream ends. Anything else the host sends is passed over.
    pub async fn next_answer(
        &self,
        within: Duration,
    ) -> Option<(kr_protocol::ids::RequestId, kr_protocol::envelope::Outcome)> {
        use kr_protocol::envelope::ControlFrame;

        let deadline = tokio::time::Instant::now() + within;
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if let ControlFrame::Response(response) = self.next_frame(remaining).await? {
                return Some((response.request_id, response.outcome));
            }
        }
    }

    /// Sends one read, and returns what the host answered.
    pub async fn read<P: serde::Serialize + ?Sized>(
        &self,
        method: Method,
        params: &P,
    ) -> std::result::Result<kr_protocol::envelope::ParamsValue, ProtocolError> {
        self.try_read(method, params)
            .await
            .expect("the control stream is open")
    }

    /// Sends one read, and returns what the host answered, or `None` when the host ended the
    /// control stream instead: a connection the host withdrew may be answered or closed, and a
    /// suite that holds either to be a withdrawal asks this.
    pub async fn try_read<P: serde::Serialize + ?Sized>(
        &self,
        method: Method,
        params: &P,
    ) -> Option<std::result::Result<kr_protocol::envelope::ParamsValue, ProtocolError>> {
        use kr_client::transport::ControlTransport as _;
        use kr_protocol::envelope::{ControlFrame, Outcome};

        let (request_id, frame) = self.read_frame(method, params);
        if self.transport.send(&frame).await.is_err() {
            return None;
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
        loop {
            let frame = tokio::time::timeout_at(deadline, self.heard_next())
                .await
                .expect("the host answers in time");
            match frame? {
                ControlFrame::Response(response) if response.request_id == request_id => {
                    return Some(match response.outcome {
                        Outcome::Ok(value) => Ok(value),
                        Outcome::Error(error) => Err(error),
                    });
                }
                other => self.passed_over(other),
            }
        }
    }

    /// The frame that submits one mutation under `action_id`, to send on a stream of the suite's
    /// own choosing, and the request it is.
    pub fn mutation_frame_for<P: serde::Serialize + ?Sized>(
        &self,
        method: Method,
        action_id: kr_protocol::ids::ActionId,
        target: kr_protocol::envelope::ActionTarget,
        params: &P,
    ) -> (
        kr_protocol::ids::RequestId,
        kr_protocol::envelope::ControlFrame,
    ) {
        self.mutation_frame(
            None,
            self.action_window_id(),
            method,
            action_id,
            target,
            params,
        )
    }

    /// The frame that sends one read, to send on a stream of the suite's own choosing, and the
    /// request it is.
    pub fn read_frame_for<P: serde::Serialize + ?Sized>(
        &self,
        method: Method,
        params: &P,
    ) -> (
        kr_protocol::ids::RequestId,
        kr_protocol::envelope::ControlFrame,
    ) {
        self.read_frame(method, params)
    }

    /// The identity of the connection this device holds, which a stream's header names.
    pub fn connection_id(&self) -> kr_protocol::ids::ConnectionId {
        use kr_client::transport::ControlTransport as _;
        self.transport.connection_id()
    }

    /// Opens a data stream on this connection with `header`, which is sent first. The host takes a
    /// stream's header apart before it says anything of the stream, so a refusal of the header is
    /// first seen as the stream's end.
    ///
    /// # Panics
    ///
    /// Panics when the stream cannot be opened at all.
    pub async fn open_stream(
        &self,
        header: kr_protocol::frame::StreamHeader,
    ) -> kr_transport::streams::DataStream {
        use kr_client::transport::ControlTransport as _;
        self.transport
            .stream_opener()
            .expect("a network transport has data streams")
            .open(header)
            .await
            .expect("the stream opens")
    }

    /// Sends one read under a method name the registry may not list, and returns what the host
    /// answered: the way a device meets a host older than the method it asks for.
    ///
    /// # Panics
    ///
    /// Panics when the name is not one a method may have, or the host ends the control stream
    /// instead of answering.
    pub async fn read_named<P: serde::Serialize + ?Sized>(
        &self,
        name: &str,
        params: &P,
    ) -> std::result::Result<kr_protocol::envelope::ParamsValue, ProtocolError> {
        use kr_client::transport::ControlTransport as _;
        use kr_protocol::envelope::{ControlFrame, Outcome, ParamsValue, Request};
        use kr_protocol::method::{MethodName, MethodVersion};

        let request_id = kr_protocol::ids::RequestId::new(
            self.next_request
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        );
        let frame = ControlFrame::Request(Request {
            request_id,
            method: MethodName::new(name).expect("a method name"),
            method_version: MethodVersion::V1,
            params: ParamsValue::from_typed(params).expect("the parameters encode"),
        });
        self.transport
            .send(&frame)
            .await
            .expect("the frame is sent");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
        loop {
            let frame = tokio::time::timeout_at(deadline, self.heard_next())
                .await
                .expect("the host answers in time")
                .expect("the control stream is open");
            match frame {
                ControlFrame::Response(response) if response.request_id == request_id => {
                    return match response.outcome {
                        Outcome::Ok(value) => Ok(value),
                        Outcome::Error(error) => Err(error),
                    };
                }
                other => self.passed_over(other),
            }
        }
    }

    /// Claims the receive side, which exactly one reader may hold.
    pub fn claim(&self) {
        use kr_client::transport::ControlTransport as _;
        self.transport.claim_receiver().expect("the only reader");
    }

    /// Ends the connection.
    pub fn close(&self) {
        use kr_client::transport::ControlTransport as _;
        self.transport.close();
    }

    /// Why the host ended the connection: its close code and words, once it has.
    pub fn close_reason(&self) -> Option<iroh::endpoint::ConnectionError> {
        self.transport.close_reason()
    }

    /// Finishes the control stream's sending half and leaves the connection standing.
    pub async fn finish_control(&self) {
        self.transport
            .finish_control()
            .await
            .expect("the control stream finishes");
    }

    /// Resets the control stream's sending half and leaves the connection standing.
    pub async fn reset_control(&self) {
        self.transport.reset_control().await;
    }
}

/// Pairs one device under the rights named and connects it, in one step.
pub async fn paired_device(
    host: &Host,
    owner: &DeviceKeys,
    actions: &[ActionRight],
) -> (Device, Session) {
    let device = Device::create().await;
    let record = pair_with(host, &device, owner, proposal(actions)).await;
    let session = connect(host, &device, &record).await;
    (device, session)
}

/// Returns the refusal a call answered with.
///
/// # Panics
///
/// Panics when the call succeeded.
#[must_use]
pub fn refusal<T>(outcome: std::result::Result<T, ProtocolError>) -> ProtocolError {
    match outcome {
        Ok(_) => panic!("this call is refused"),
        Err(error) => error,
    }
}

/// A target that names this host and no session, which is what a redemption and a revocation act
/// on.
pub fn on_the_host(host: &Host) -> ActionTarget {
    ActionTarget {
        environment_id: host.environment_id,
        session_id: Nullable::null(),
        session_epoch: Nullable::null(),
        application_instance_id: Nullable::null(),
        agent_binding_revision: Nullable::null(),
    }
}

/// A target that names a session, which is what a share and a transfer of it act on.
pub fn on_the_session(host: &Host, session_id: SessionId) -> ActionTarget {
    ActionTarget {
        session_id: Nullable::some(session_id),
        session_epoch: Nullable::some(SessionEpoch::V1),
        ..on_the_host(host)
    }
}

/// A device paired under a grant that reaches no session: the way a person who was only ever asked
/// to look at one session is paired.
pub async fn recipient(host: &Host, owner: &DeviceKeys) -> (Device, DeviceRecord) {
    let device = Device::create().await;
    let mut grant = proposal(&[ActionRight::SessionView]);
    grant.session_selector = SessionSelector::None;
    let record = pair_with(host, &device, owner, grant).await;
    (device, record)
}

/// As [`recipient`], for a pairing that ends `ends_in` from now.
pub async fn recipient_ending_in(
    host: &Host,
    owner: &DeviceKeys,
    ends_in: Duration,
) -> (Device, DeviceRecord) {
    let device = Device::create().await;
    let mut grant = proposal(&[ActionRight::SessionView]);
    grant.session_selector = SessionSelector::None;
    grant.expiry = GrantExpiry::At {
        expires_at_ms: kr_protocol::scalars::TimestampMs::new(
            kr_ipc::now_ms()
                .get()
                .saturating_add(u64::try_from(ends_in.as_millis()).unwrap_or(u64::MAX)),
        ),
    };
    let record = pair_with(host, &device, owner, grant).await;
    (device, record)
}

/// Shares `session_id` with `recipient` under `selection`, as the person at this machine does, for
/// `lifetime_ms` when it names one; the host's refusal when it refuses.
pub async fn share_with(
    host: &Host,
    session_id: SessionId,
    recipient: DeviceId,
    selection: RoleSelection,
    lifetime_ms: Option<u64>,
) -> Result<GrantCreateResult, ProtocolError> {
    let listed = reach_the_worker_of(host, session_id).await;
    let answer = host
        .client()
        .await
        .mutate(
            Method::GrantCreate,
            ActionId::new(kr_ipc::new_uuid()),
            on_the_session(host, session_id),
            &GrantCreateParams {
                session_id,
                recipient_device_id: recipient,
                parent_grant_id: Nullable::null(),
                accepted_notices: AuthorityNotice::for_actions(&selection.actions()),
                selection,
                lifetime_ms: Nullable(lifetime_ms.map(kr_protocol::scalars::DurationMs::new)),
                owner_confirmation: Nullable::null(),
            },
        )
        .await
        .expect("the call reaches the daemon");
    let_the_worker_go(host, session_id, listed).await;
    answer.map(|answer| answer.to_typed().expect("decodes"))
}

/// A client session on the host's own local socket, with the operating-system user the host
/// authenticated it as: what the desktop companion and `kr` are to their own machine's host.
pub async fn local_session(host: &Host) -> (Session, u64) {
    let transport = kr_client::ipc::IpcTransport::connect(&host.endpoint, build())
        .await
        .expect("the local client connects");
    let uid = transport.context().peer.uid.get();
    (
        Session::start(transport.shared()).expect("a session on the socket"),
        uid,
    )
}

/// A session this host's registry holds as open, with no worker behind it: what a share, an offer
/// and a list of them are about. Returns the session and its number.
pub fn an_open_session(host: &Host) -> (SessionId, kr_protocol::session::DisplayNumber) {
    use kr_controller::registry::{LaunchPhase, Registry};

    let mut registry = Registry::open(host.registry_database(), host.environment_id)
        .expect("the registry opens beside the daemon's own handle");
    let admitted = registry
        .reserve(
            &kr_protocol::ids::ActorId::new("local:501").expect("an actor"),
            kr_ipc::new_uuid(),
            kr_protocol::scalars::Digest256::from_bytes([0x5e; 32]),
            &[0xa0],
            kr_protocol::scalars::TimestampMs::new(kr_ipc::now_ms().get()),
        )
        .expect("the session is reserved");
    registry
        .set_phase(admitted.reservation.reservation_id, LaunchPhase::Live)
        .expect("the session is live");
    (
        admitted.reservation.session_id,
        admitted.reservation.display_number,
    )
}

/// Lists a worker for `session_id` in the host's directory, as the worker a daemon has reached is,
/// unless the directory holds one for it already. A share is issued only for a session whose worker
/// the daemon holds, which the registry's row for an open session does not show. Nothing runs behind
/// the listed worker, so a revision waits for an acknowledgement it never gives while it is listed:
/// a case that goes on to revise lets it go again ([`let_the_worker_go`]) when this call listed it.
pub async fn reach_the_worker_of(host: &Host, session_id: SessionId) -> bool {
    host.controller().list_worker_for_tests(session_id).await
}

/// Takes the worker that [`reach_the_worker_of`] listed out of the directory again, as a closure
/// does, when `listed`.
pub async fn let_the_worker_go(host: &Host, session_id: SessionId, listed: bool) {
    if listed {
        host.controller().forget_worker_for_tests(session_id).await;
    }
}

/// Ends a session made by [`an_open_session`], as the registry records an ended one.
pub fn end_session(host: &Host, session_id: SessionId) {
    use kr_controller::registry::{LaunchPhase, Registry};

    let mut registry = Registry::open(host.registry_database(), host.environment_id)
        .expect("the registry opens beside the daemon's own handle");
    let reservation = registry
        .reservation_for_session(session_id)
        .expect("readable")
        .expect("the session is reserved");
    registry
        .set_phase(reservation.reservation_id, LaunchPhase::Closed)
        .expect("the session is closed");
}

/// Fails the launch of a session made by [`an_open_session`], as the registry records a launch that
/// never produced a running worker.
pub fn fail_session(host: &Host, session_id: SessionId) {
    use kr_controller::registry::{LaunchPhase, Registry};

    let mut registry = Registry::open(host.registry_database(), host.environment_id)
        .expect("the registry opens beside the daemon's own handle");
    let reservation = registry
        .reservation_for_session(session_id)
        .expect("readable")
        .expect("the session is reserved");
    registry
        .set_phase(reservation.reservation_id, LaunchPhase::Failed)
        .expect("the launch is failed");
}

/// Shares `session_id` with the device `record` names as an owner of it, as the person at this
/// machine does, and has that device redeem it on a connection of its own, which is returned.
pub async fn owned_by(
    host: &Host,
    session_id: SessionId,
    device: &Device,
    record: &DeviceRecord,
) -> (GrantCreateResult, RawDevice) {
    shared_as(host, session_id, device, record, SessionRole::Owner).await
}

/// Shares `session_id` with the device `record` names in `role`, as the person at this machine
/// does, and has that device redeem it on a connection of its own, which is returned.
pub async fn shared_as(
    host: &Host,
    session_id: SessionId,
    device: &Device,
    record: &DeviceRecord,
    role: SessionRole,
) -> (GrantCreateResult, RawDevice) {
    let selection = RoleSelection::plain(role);
    let listed = reach_the_worker_of(host, session_id).await;
    let created: GrantCreateResult = host
        .client()
        .await
        .mutate(
            Method::GrantCreate,
            ActionId::new(kr_ipc::new_uuid()),
            on_the_session(host, session_id),
            &GrantCreateParams {
                session_id,
                recipient_device_id: record.device_id,
                parent_grant_id: Nullable::null(),
                accepted_notices: AuthorityNotice::for_actions(&selection.actions()),
                selection,
                lifetime_ms: Nullable::null(),
                owner_confirmation: Nullable::null(),
            },
        )
        .await
        .expect("the call reaches the daemon")
        .expect("the share is written")
        .to_typed()
        .expect("decodes");
    let connection = RawDevice::connect(host, device, record).await;
    connection
        .mutate(
            Method::GrantRedeem,
            ActionId::new(kr_ipc::new_uuid()),
            on_the_host(host),
            &GrantRedeemParams {
                invitation_id: created.preview.invitation_id,
            },
        )
        .await
        .expect("the share is redeemed");
    let_the_worker_go(host, session_id, listed).await;
    (created, connection)
}

/// Whether the host holds `grant_id` as active and not revoked.
pub fn holds(host: &Host, grant_id: GrantId) -> bool {
    host.controller()
        .sharing()
        .grants()
        .record(grant_id)
        .expect("readable")
        .is_some_and(|record| record.is_active() && record.revoked_at_ms.is_none())
}

/// Delegates an owner's share of `session_id` from the grant `parent`, over the paired connection
/// of the device that holds it, to the device `record` names, and has that device redeem it on a
/// connection of its own, which is returned with the grant.
pub async fn delegated(
    host: &Host,
    session_id: SessionId,
    parent: &kr_protocol::grant::Grant,
    issuing: &RawDevice,
    device: &Device,
    record: &DeviceRecord,
) -> (kr_protocol::grant::Grant, RawDevice) {
    let selection = RoleSelection::plain(SessionRole::Owner);
    let listed = reach_the_worker_of(host, session_id).await;
    let created: GrantCreateResult = issuing
        .mutate(
            Method::GrantCreate,
            ActionId::new(kr_ipc::new_uuid()),
            on_the_session(host, session_id),
            &GrantCreateParams {
                session_id,
                recipient_device_id: record.device_id,
                parent_grant_id: Nullable::some(parent.grant_id),
                accepted_notices: AuthorityNotice::for_actions(&selection.actions()),
                selection,
                // Shorter than the grant it is delegated from, which a delegation must be.
                lifetime_ms: Nullable::some(kr_protocol::scalars::DurationMs::new(600_000)),
                owner_confirmation: Nullable::null(),
            },
        )
        .await
        .expect("the device delegates from the grant it holds")
        .to_typed()
        .expect("decodes");
    let connection = RawDevice::connect(host, device, record).await;
    connection
        .mutate(
            Method::GrantRedeem,
            ActionId::new(kr_ipc::new_uuid()),
            on_the_host(host),
            &GrantRedeemParams {
                invitation_id: created.preview.invitation_id,
            },
        )
        .await
        .expect("the delegated share is redeemed");
    let_the_worker_go(host, session_id, listed).await;
    (created.grant, connection)
}
