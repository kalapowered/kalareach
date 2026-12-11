//! The daemon on the network.
//!
//! One call puts a host on the network, and this module is the host's half of it:
//!
//! ```text
//!   kr_transport::listener::register(config, identity, transport_key, handler)
//!                                                                      |
//!                                             NetworkHost  -----------+
//!                                              |        |        |
//!                        the device directory --+        |        +-- the pairing surface
//!                        (which endpoints are paired)    |            (what an unpaired
//!                                                        |             connection reaches)
//!                                     the authorised connection
//!                                     (dispatch.rs, proxy.rs)
//! ```
//!
//! # What the host owes the transport, and where each obligation is kept
//!
//! **Admission is atomic with registration, and the registration stays revocable.** The handshake
//! re-reads the paired record as late as it can, but a revocation that lands between that check and
//! the first protected read is the host's to fence. `NetworkHost::admit` therefore reads the
//! device record and writes the connection into the daemon's authority store in one critical
//! section, in the lock order a revocation also takes, so nothing can be admitted against authority
//! that has already been replaced. A revocation recorded before the connection was registered
//! withdrew nothing of it, so the connection carries the revision the transport read before it
//! could be told it was accepted, and one that is older than the revision in force is refused. The
//! registration is the daemon's own, shared with its local callers, so one revocation fences both
//! ingresses; and every read, subscription and dispatch checks it, which is what makes it
//! revocable for the life of the session rather than only at the handshake.
//!
//! **Work that must complete is owned by something that outlives the connection.**
//! `HostHandler::serve` is dropped when the control stream ends, and dropping a future is a
//! cancellation. So a mutation's effect runs on its own task, and the release of what a connection
//! owned at the worker runs on another, after the handler has gone.
//!
//! # What a paired device is, and is not
//!
//! It is an actor with a grant. Its ingress is `paired_device`, which the authority table uses to
//! keep private-IPC methods unreachable from the network; its principal is derived from the device
//! identity this host assigned, so `(actor_id, action_id)` names one device's action; and its
//! dispatch to a worker needs a live lease from the current generation and revision, renewed only
//! after the worker has acknowledged that revision. Local input and stopping owned execution never
//! depend on that lease, because neither is remote dispatch.

/// What a call into the network door's boundary ([`crate::given::network_door`]) holds: it can be
/// made only inside this module and its descendants, so a service elsewhere in the crate cannot
/// take a copy's answer out of its provenance by the door's helpers.
#[derive(Clone, Copy, Debug)]
pub(crate) struct AtTheNetworkDoor(());

impl AtTheNetworkDoor {
    /// The token, for a place in the network door.
    const fn here() -> Self {
        Self(())
    }
}

pub(crate) mod arrivals;
pub(crate) mod chunks;
pub mod clock_trust;
pub mod config;
mod device_errors;
pub mod devices;
pub mod dispatch;
mod earlier_attention_clock;
mod heard;
mod input;
#[cfg(feature = "testing")]
pub use input::{InputStageCounts, InputStages, SerialAnswer};
pub mod invitations;
mod landing;
pub mod lifetimes;
pub mod methods;
pub mod owner;
pub mod pairing;
pub mod platform_proxy;
pub mod proxy;
pub mod proxy_login;
mod reconnects;
pub mod rendezvous;
pub mod rendezvous_https;
pub mod signers;

use std::sync::{Arc, Weak};

use heard::Heard;
use kr_crypto::connect::PairedPeer;
use kr_crypto::keys::DeviceKeys;
use kr_crypto::store::SecretStore;
use kr_pairing::host::HostIdentity;
use kr_protocol::ids::{ActorId, AuthorityRevision, ConnectionId, DeviceId, DeviceKeyRevision};
use kr_protocol::metrics::{MetricOutcome, Transport};
use kr_protocol::pairing::NetworkConfig;
use kr_protocol::scalars::EndpointKey;
use kr_transport::clock::ContinuousInstant;
use kr_transport::handshake::{HostEpochs, LocalIdentity, PairedDirectory};
use kr_transport::listener::{
    AuthorisedSession, BoxFuture, FrameHold, HostHandler, ListenerConfig,
};
use kr_transport::preauth::PairingSurface;
use kr_transport::window::AcceptedDeadline;

use crate::directory::KnownWorker;
use crate::error::{ControllerError, Result};
use crate::service::{AdmittedConnection, Asked, Controller, FeedStanding, LeaseDenied, Told};
use config::NetworkSettings;
use devices::{DeviceDirectory, DeviceRecord};
use dispatch::RemoteConnection;
pub(crate) use earlier_attention_clock::adopt_earlier_attention_clock;
use pairing::{HostPairingClock, PairingHost};
use proxy::{RELAY_DEPTH, RelayBudget, Relayed, WorkerProxy};

/// The scope this host's own network device keys are stored under.
///
/// Separate from the environment's controller identity, which signs generation tokens to its own
/// workers. These are the keys a *peer* authenticates: the transport key iroh proves and the
/// authorisation key the `kr-connect/1` transcript is signed with. One key set per purpose is the
/// rule the whole build follows, and conflating these two would make a worker's view of its daemon
/// and a device's view of its host the same secret.
#[must_use]
pub fn device_key_scope(environment_id: kr_protocol::ids::EnvironmentId) -> String {
    format!("{environment_id}/network-device")
}

/// How long the daemon waits for one worker to install an authority revision.
///
/// A worker holds its dispatch barrier for the length of one effect, so an announcement can
/// legitimately wait. What it must not do is wait for ever: a paused session would otherwise hold
/// up a device attaching to a different one.
pub const ACKNOWLEDGEMENT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Everything a daemon needs to put itself on the network.
pub struct NetworkSetup {
    /// The services this host's configuration selected.
    pub settings: NetworkSettings,
    /// Where this host's own network device keys live.
    pub secrets: Arc<dyn SecretStore>,
    /// The rendezvous service short-code invitations are offered through. A host without one
    /// offers direct invitations and answers a code invitation with `RENDEZVOUS_CONFIG_ERROR`.
    pub rendezvous: Option<Arc<dyn rendezvous::Rendezvous>>,
}

impl std::fmt::Debug for NetworkSetup {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("NetworkSetup")
            .field("settings", &self.settings)
            .field("secrets", &self.secrets.describe())
            .field("rendezvous", &self.rendezvous.is_some())
            .finish()
    }
}

impl NetworkSetup {
    /// Builds the setup a configuration document's network section selects.
    ///
    /// Returns `None` when the section does not put this host on the network. The selection is
    /// the document's alone ([`NetworkSettings::from_selection`]), and nothing here is read from
    /// this process's environment: the owner is recorded by the pairing that establishes it.
    ///
    /// The network's device keys live in `secrets`, the store the daemon opened for its own keys.
    /// One state directory has one store, so this takes the store it is handed and chooses none:
    /// a host that kept its keys in one store at one start has them in that store at the next.
    ///
    /// # Errors
    ///
    /// Returns a configuration error naming the selection that could not be used.
    pub fn from_configuration(
        network: &kr_protocol::hostinfo::configuration::NetworkSelection,
        secrets: Arc<dyn SecretStore>,
        proxy: Option<kr_transport::config::ProxyUrl>,
    ) -> Result<Option<Self>> {
        let Some(settings) = NetworkSettings::from_selection(network, proxy)? else {
            return Ok(None);
        };
        // A host whose platform cannot verify a service's certificate offers no code invitation,
        // and says so when one is asked for. The rendezvous goes through the proxy the endpoint
        // goes through, the one this document selects, or none.
        let rendezvous =
            rendezvous_https::HttpsRendezvous::new(settings.endpoint.proxy_url.clone())
                .ok()
                .map(|service| Arc::new(service) as Arc<dyn rendezvous::Rendezvous>);
        Ok(Some(Self {
            settings,
            secrets,
            rendezvous,
        }))
    }
}

/// What a daemon owns while it is on the network.
///
/// The accept loop holds the handler, so anything the handler owned would be kept alive by the
/// loop itself and nothing would ever stop either. This is the other side of that: the listener
/// and the host's own tasks live here, outside the handler, and go when the last holder of this
/// goes. The host is reachable through it, because a revocation needs the host and the daemon
/// reaches it through this.
pub struct NetworkGuard {
    host: Arc<NetworkHost>,
    /// The listener serving this host, once it is accepting.
    ///
    /// The guard is recorded on the daemon before the listener exists, because a revocation has to
    /// be able to reach a connection from the moment one can be admitted. Dropping a listener
    /// stops it accepting, ends the connections it serves and starts the close of its endpoint on a
    /// task; a shutdown also waits for the endpoint to be closed, which is the orderly end.
    listener: std::sync::Mutex<Option<kr_transport::listener::NetworkListener>>,
    /// The tasks this host runs for itself, rather than for one connection.
    tasks: std::sync::Mutex<Vec<tokio::task::AbortHandle>>,
    /// The relays the endpoint is selected to use, which the relay leases the host holds decide.
    relays: std::sync::OnceLock<Arc<crate::relay_leases::endpoint::EndpointRelays>>,
    /// The task that closes the endpoint when the proxy's login is refused, held beside the
    /// endpoint it closes. A host whose proxy holds no login has none.
    proxy_guard: std::sync::OnceLock<kr_transport::endpoint::ProxyGuard>,
}

/// The endpoint a value of this type holds prints the address its network library was given,
/// which carries the front's secret, so this says only what the value is.
impl std::fmt::Debug for NetworkGuard {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("NetworkGuard")
            .finish_non_exhaustive()
    }
}

impl NetworkGuard {
    /// Whether the endpoint's end is complete, after the proxy refused its login: the close the
    /// network library owns has returned and its front is gone. False while the close is under
    /// way and for a host whose proxy holds no login.
    #[must_use]
    pub fn proxy_closed(&self) -> bool {
        self.proxy_guard
            .get()
            .is_some_and(kr_transport::endpoint::ProxyGuard::proxy_closed)
    }

    /// Returns the host's pairing service.
    #[must_use]
    pub fn pairing(&self) -> &Arc<PairingHost> {
        &self.host.pairing
    }

    /// Returns the configuration a pairing invitation carries, with this endpoint's current hints.
    ///
    /// The selected services are this host's own configuration, except the relays: a host that
    /// holds relay leases is at the relay they are installed on, and a device is told that one. The
    /// direct addresses are the ones this endpoint reports for itself now
    /// (`Self::direct_addresses`), taken as they stand, because that is all a hint ever is.
    ///
    /// # Errors
    ///
    /// Returns an error when a selected service cannot be expressed as a network hint.
    pub fn network_config(&self) -> Result<NetworkConfig> {
        let mut config = self
            .host
            .endpoint
            .to_network_config()
            .map_err(|error| ControllerError::InvalidArgument(error.to_string()))?;
        if let Some(relays) = self.relays.get() {
            config.relay_urls = relays
                .selected()
                .iter()
                .map(|relay| kr_protocol::pairing::NetworkHint::new(relay.as_str().to_owned()))
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_err(|error| ControllerError::InvalidArgument(error.to_string()))?;
        }
        config.direct_addresses = self
            .direct_addresses()
            .into_iter()
            .filter_map(|socket| kr_protocol::pairing::NetworkHint::new(socket.to_string()).ok())
            .take(kr_protocol::pairing::MAX_NETWORK_HINTS)
            .collect();
        Ok(config)
    }

    /// Returns the direct addresses this endpoint reports for itself, which are where a peer dials
    /// it.
    ///
    /// They are not the sockets it bound. A socket bound to the unspecified address answers on the
    /// machine's own addresses, so the endpoint names those, on the port it bound, and never the
    /// unspecified address itself: `0.0.0.0` and `[::]` name no machine a peer could reach. The
    /// endpoint finds its interface addresses when it binds, before it accepts anything, and adds
    /// an address a relay observed or a gateway mapped once it learns one. An endpoint with no IP
    /// transport, one that only relays, has none.
    pub(crate) fn direct_addresses(&self) -> Vec<std::net::SocketAddr> {
        self.listener
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map(|listener| listener.endpoint().addr().ip_addrs().copied().collect())
            .unwrap_or_default()
    }

    /// Returns the configuration this host's endpoint was built from: its relay map and the
    /// discovery services it publishes to and resolves from.
    pub(crate) fn endpoint(&self) -> &kr_transport::config::EndpointConfig {
        &self.host.endpoint
    }

    /// The endpoint itself, for a suite that asks it which relays it holds.
    #[cfg(feature = "testing")]
    pub(crate) fn iroh_endpoint(&self) -> Option<iroh::Endpoint> {
        self.listener
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map(|listener| listener.endpoint().clone())
    }

    /// Returns the sockets this endpoint is bound to, one per IP transport.
    ///
    /// A peer dials [`Self::direct_addresses`] instead: a socket bound to the unspecified address
    /// is not an address anyone can reach.
    pub(crate) fn bound_sockets(&self) -> Vec<std::net::SocketAddr> {
        self.listener
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map(|listener| listener.endpoint().bound_sockets())
            .unwrap_or_default()
    }

    /// Stops accepting connections, ends this host's own tasks and closes the endpoint.
    #[cfg(any(test, feature = "testing"))]
    async fn shutdown(&self) {
        self.stop_tasks();
        let listener = self
            .listener
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(listener) = listener {
            listener.shutdown().await;
        }
    }

    /// Stops accepting and ends every connection being served, without waiting for either.
    ///
    /// The connections' tasks hold this host, and the daemon with it, for as long as their peers
    /// keep them open, and the daemon owns this guard: the listener is what ends them, so asking it
    /// to is how the daemon, when it is stopped, stops holding itself. They end at the next turn of
    /// the runtime, and each device sees its connection close. The listener stays in place, so a
    /// [`Network::shutdown`] after this still waits for the endpoint's close.
    pub(crate) fn end_connections(&self) {
        if let Some(listener) = self
            .listener
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
        {
            listener.end_connections();
        }
    }

    fn stop_tasks(&self) {
        for task in self
            .tasks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain(..)
        {
            task.abort();
        }
    }
}

impl Drop for NetworkGuard {
    fn drop(&mut self) {
        // Whichever way this goes: a shutdown that awaited the endpoint, a registration that
        // failed after the tasks had started, or a daemon that was simply dropped. Nothing here
        // can await, and dropping the listener is what stops it accepting, ends its connections
        // and starts the close of its endpoint.
        self.stop_tasks();
    }
}

/// A daemon that is on the network.
pub struct Network {
    guard: Arc<NetworkGuard>,
}

/// The endpoint a value of this type holds prints the address its network library was given,
/// which carries the front's secret, so this says only what the value is.
impl std::fmt::Debug for Network {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Network").finish_non_exhaustive()
    }
}

impl Network {
    /// Returns this host's endpoint identity, which is what a pairing invitation pins.
    #[must_use]
    pub fn endpoint_id(&self) -> EndpointKey {
        self.guard.host.endpoint_id
    }

    /// Returns the configuration a pairing invitation carries, with this endpoint's current hints.
    ///
    /// The selected services are this host's own configuration. The direct addresses are the ones
    /// this endpoint reports for itself now ([`Self::direct_addresses`]), taken as they stand,
    /// because that is all a hint ever is.
    ///
    /// # Errors
    ///
    /// Returns an error when a selected service cannot be expressed as a network hint.
    #[cfg(any(test, feature = "testing"))]
    pub fn network_config(&self) -> Result<NetworkConfig> {
        self.guard.network_config()
    }

    /// Returns the direct addresses this endpoint reports for itself, which are where a peer dials
    /// it and what a pairing invitation hints.
    ///
    /// They are not the sockets it bound: a socket bound to the unspecified address answers on the
    /// machine's own addresses, and the endpoint names those rather than the unspecified address.
    #[must_use]
    #[cfg(any(test, feature = "testing"))]
    pub fn direct_addresses(&self) -> Vec<std::net::SocketAddr> {
        self.guard.direct_addresses()
    }

    /// Returns the sockets this endpoint is bound to, one per IP transport.
    #[must_use]
    #[cfg(any(test, feature = "testing"))]
    pub fn bound_sockets(&self) -> Vec<std::net::SocketAddr> {
        self.guard.bound_sockets()
    }

    /// Returns the endpoint, for a suite that asks it which relays it holds.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn endpoint_for_tests(&self) -> Option<iroh::Endpoint> {
        self.guard.iroh_endpoint()
    }

    /// Returns how many connections of `device` the host is serving, for this host's own tests.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn connections_of(&self, device: DeviceId) -> u32 {
        self.guard.host.reconnects.serving(device)
    }

    /// Returns when the host last heard from each connection of `device`, the first counted first,
    /// in nanoseconds on the host's clock, for this host's own tests.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn heard_from_of(&self, device: DeviceId) -> Vec<u64> {
        self.guard
            .host
            .device_connections
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&device)
            .map(|connections| connections.iter().map(|held| held.heard.stamp()).collect())
            .unwrap_or_default()
    }

    /// Moves forward the time the host dates its connections' packets and chooses a connection to
    /// withdraw by, so that a connection that is silent reads as silent for `by` longer without
    /// the case waiting for it. Test builds only: the hook does not exist in the host's release
    /// build.
    #[cfg(feature = "testing")]
    pub fn advance_the_readings(&self, by: std::time::Duration) {
        self.guard.host.device_connections.1.advance(by);
    }

    /// How many connections have a periodic reading running, for this host's own tests.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn readings_running(&self) -> usize {
        self.guard.host.device_connections.1.running()
    }

    /// Makes the connections of `device` at these places, counting the first counted as the first,
    /// stand in for connections whose packets no longer arrive: all of them were heard from at one
    /// time, now, and the host hears from them no more, for this host's own tests.
    #[cfg(feature = "testing")]
    pub fn silence_connections_of(&self, device: DeviceId, places: std::ops::Range<usize>) {
        let table = self
            .guard
            .host
            .device_connections
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let silenced: Vec<_> = table
            .get(&device)
            .into_iter()
            .flatten()
            .skip(places.start)
            .take(places.len())
            .collect();
        if let Some(first) = silenced.first() {
            let at = first.heard.now();
            for held in silenced {
                held.heard.silence(at);
            }
        }
    }

    /// Lets the host date the packets of the connections of `device` at these places again, after
    /// [`Self::silence_connections_of`] stood them in for connections that hear no more from their
    /// device, for this host's own tests.
    #[cfg(feature = "testing")]
    pub fn hear_connections_of(&self, device: DeviceId, places: std::ops::Range<usize>) {
        let table = self
            .guard
            .host
            .device_connections
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for held in table
            .get(&device)
            .into_iter()
            .flatten()
            .skip(places.start)
            .take(places.len())
        {
            held.heard.unsilence();
        }
    }

    /// Holds the once-a-second readings of what each connection's transport has received, or lets
    /// them run again, so that the reading made when a connection is chosen to be withdrawn is the
    /// one that dates a packet, for this host's own tests.
    #[cfg(feature = "testing")]
    pub fn hold_the_periodic_readings(&self, held: bool) {
        self.guard.host.device_connections.1.hold(held);
    }

    /// Returns the host's pairing service.
    #[must_use]
    #[cfg(any(test, feature = "testing"))]
    pub fn pairing(&self) -> &Arc<PairingHost> {
        &self.guard.host.pairing
    }

    /// Returns the device directory this host authorises connections against.
    #[must_use]
    #[cfg(any(test, feature = "testing"))]
    pub fn devices(&self) -> &Arc<DeviceDirectory> {
        &self.guard.host.devices
    }

    /// Revokes one device, and reports which workers have not yet acknowledged it.
    ///
    /// A restrictive change in the order every one takes: its debt is written, its restriction
    /// (the record) takes effect, and the daemon's one barrier retires the debt. The device cannot
    /// be admitted once its record is withdrawn, and the barrier fences whatever was admitted under
    /// it before.
    ///
    /// A revocation is not complete when it is recorded. It is complete for a worker once that
    /// worker has acknowledged the revision and said what its fence did, or has been confirmed
    /// ended, which is what the returned barrier reports per worker.
    ///
    /// # Errors
    ///
    /// Returns an error when the record or the revision cannot be written.
    #[cfg(any(test, feature = "testing"))]
    pub async fn revoke_device(
        &self,
        device_id: DeviceId,
    ) -> Result<kr_protocol::action::RevocationBarrier> {
        self.guard.host.revoke_device(device_id).await
    }

    /// How many frames of a data stream have found the gate of their transfer held and begun to
    /// wait for it, as a count a suite can wait on to know that the frame it is holding behind
    /// another has found the gate held.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn chunk_gate_waits(&self) -> tokio::sync::watch::Receiver<u64> {
        self.guard.host.chunks.gate_waits()
    }

    /// Holds the task that reads the next ending connection's control stream after it has seen the
    /// stream end and before it declares the loss. Returns the end that says the reader has
    /// arrived, and the end that lets it go. The hold fires once.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn hold_the_declaration_of_the_loss(
        &self,
    ) -> (
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::SyncSender<()>,
    ) {
        self.guard.host.end_hold.hold_the_declaration()
    }

    /// Holds the cleanup of the next ending connection after its handler has been dropped and
    /// before it runs the host's hook. The ends are as for
    /// [`Self::hold_the_declaration_of_the_loss`].
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn hold_the_cleanup_of_a_connection(
        &self,
    ) -> (
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::SyncSender<()>,
    ) {
        self.guard.host.end_hold.hold_the_cleanup()
    }

    /// How many tasks that serve a data stream have ended, however they ended, as a count a suite
    /// can wait on to know that the task of a stream it dropped is gone.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn chunk_tasks_ended(&self) -> tokio::sync::watch::Receiver<u64> {
        self.guard.host.chunks.tasks_ended()
    }

    /// Holds the next frame of a data stream that has taken its transfer's gate, before it asks
    /// whether its stream still stands. Returns the end that says the frame has arrived, and the end
    /// that lets it go. The hold fires once.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn hold_chunks_after_the_gate(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        self.guard.host.chunks.hold_after_the_gate()
    }

    /// Holds the next answer to a chunk, once the door has given it and before it is written to
    /// the stream. Returns the end that says the answer has arrived, and the end that lets it go.
    /// The hold fires once.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn hold_chunks_after_they_are_answered(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        self.guard.host.chunks.hold_after_a_chunk_is_answered()
    }

    /// Resolves once no chunk of `transfer` is in the transfer service for `device`: the gate the
    /// blocking call that has a chunk holds is free.
    #[cfg(feature = "testing")]
    pub async fn until_no_chunk_is_in_the_service(
        &self,
        device: DeviceId,
        transfer: kr_protocol::ids::TransferId,
    ) {
        self.guard
            .host
            .chunks
            .until_the_gate_is_free(&kr_transport::listener::device_principal(&device), transfer)
            .await;
    }

    /// Where a suite stops the stages of the terminal-input door and reads what they hold.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn input_stages(&self) -> &InputStages {
        self.guard.host.input.stages()
    }

    /// Has this host connect the input lanes it opens to `endpoint`, where a suite's scripted
    /// worker lane listens, instead of to the worker's own endpoint.
    #[cfg(feature = "testing")]
    pub fn use_input_lane_at(&self, endpoint: kr_ipc::paths::Endpoint) {
        self.guard.host.input.use_lane_at(endpoint);
    }

    /// Has this host serve typing as it does for a worker that does not state the input lane,
    /// after [`Self::use_input_lane_at`] had it use a scripted lane.
    #[cfg(feature = "testing")]
    pub fn use_no_input_lane(&self) {
        self.guard.host.input.use_no_lane();
    }

    /// How many tasks that serve a terminal-input stream have started, as a count a suite can wait
    /// on to know that the host has begun to serve a stream it opened.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn input_tasks_started(&self) -> tokio::sync::watch::Receiver<u64> {
        self.guard.host.input.tasks_started()
    }

    /// How many tasks that serve a terminal-input stream have ended, however they ended, as a count
    /// a suite can wait on to know that the task of a stream it dropped is gone.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn input_tasks_ended(&self) -> tokio::sync::watch::Receiver<u64> {
        self.guard.host.input.tasks_ended()
    }

    /// Revokes every terminal-input stream of `connection`, as the release of its link to the
    /// worker does, and does nothing else: the connection, its control stream and its link stand, so
    /// a suite can show what a stream does when only the host's revocation reaches it.
    #[cfg(feature = "testing")]
    pub fn revoke_input_streams_of(&self, connection: ConnectionId) {
        self.guard.host.input.revoke_connection(connection);
    }

    /// Stops accepting connections and closes the endpoint.
    #[cfg(any(test, feature = "testing"))]
    pub async fn shutdown(self) {
        self.guard.shutdown().await;
    }
}

/// How many connections one paired device may use on this host at once.
///
/// The companion holds at most this many connections to a host at once, of every kind, each dial
/// it makes counted (its main link, a link and a terminal view for each of at most eight open
/// sessions, up to four ambient links, the connections of the owner's confirmations, the
/// revocation readings, the push registration, the inbox, a voice call and the sharing desk, and
/// the places that are left for links finishing beside a replacement). This crate cannot see that
/// count: a case in the companion's suite holds the two together, and fails when the bound below
/// is less than twice that total.
pub const DEVICE_CONNECTIONS_IN_USE: usize = 32;

/// How many live connections one paired device may hold on this host at once.
///
/// A device that loses a link opens a new connection while the host still holds the old one, for
/// as long as the transport's idle timeout, and a link that is replaced more than once in that time
/// leaves a copy for each replacement. A device that opened connections without end would hold the
/// host's memory, the streams of each connection and its lookups. The bound is twice the number in
/// use ([`DEVICE_CONNECTIONS_IN_USE`]), which is room for the copies a lossy path leaves, though
/// not for all of them.
///
/// At the first connection above the bound the host withdraws a connection of the device only if it
/// has been silent for more than `DEVICE_SILENT_FOR` at the reading the host makes then: the one
/// silent the longest and, of equal stamps, the one counted later. The new connection is never the
/// one. When no connection of the device has been silent that long the host refuses the new
/// connection for now ([`ControllerError::ConnectionsInUse`], whose code a device asks again after
/// by itself) and withdraws nothing. A connection the host heard from inside that time is therefore
/// never withdrawn, and a device that connects again after one was withdrawn starts no chain of
/// withdrawals.
///
/// A connection is heard from when the transport counts a frame received from the device on it,
/// keepalives included, and a device whose path works sends one at least every
/// [`kr_protocol::limits::KEEPALIVE_INTERVAL`]. The host dates a packet when it reads the
/// transport's counters, once a second and again when it chooses, never earlier than the packet, so
/// the silence it measures is never longer than the true one. What the rule protects is a
/// connection the host heard from lately, not a device's main link as such: a path that stops for a
/// few seconds after an idle link's last keepalive makes that link silent as long as the others
/// that were heard from just before, and it can then be withdrawn; and the host's clock counts the
/// time the host sleeps, which the transport's timers do not, so after a sleep every connection
/// reads as silent until it is heard from again. A connection silent for the transport's idle
/// timeout ends by itself. Every connection of a live device sends keepalives, a link it left and
/// that still waits for replies among them, so only the device can keep its own count below the
/// bound. An owner cannot change the bound.
pub const DEVICE_LIVE_CONNECTIONS: usize = 2 * DEVICE_CONNECTIONS_IN_USE;

/// How long a connection of a device that holds [`DEVICE_LIVE_CONNECTIONS`] must have been silent,
/// at the host's reading when another arrives, before the host may withdraw it for the new one: more
/// than a keepalive interval, one reading and an allowance for delay. See the notes on
/// [`DEVICE_LIVE_CONNECTIONS`].
#[cfg(any(test, feature = "testing"))]
pub const DEVICE_SILENT_FOR: std::time::Duration = heard::SILENT_FOR;

/// The connections this host serves for each device, in the order they were counted.
#[derive(Default)]
struct DeviceConnections(
    std::sync::Mutex<std::collections::BTreeMap<DeviceId, Vec<HeldConnection>>>,
    heard::Readings,
);

/// One connection of a device, when its device was last heard from on it, and whether the device
/// has opened more connections than the bound allows beside it.
struct HeldConnection {
    connection_id: ConnectionId,
    heard: Arc<Heard>,
    withdrawn_for_the_bound: Arc<std::sync::atomic::AtomicBool>,
}

/// A connection counted among its device's from the last check that can refuse it until it ends.
struct Counted {
    table: Arc<DeviceConnections>,
    device_id: DeviceId,
    connection_id: ConnectionId,
    withdrawn_for_the_bound: Arc<std::sync::atomic::AtomicBool>,
    /// Dates the packets of the device from the time it is counted (`heard::follow_the_device`),
    /// and ends with it, whichever way the connection ends.
    sampler: tokio::task::AbortHandle,
}

impl Counted {
    /// Whether the device opened more connections than the bound allows beside this one, so that
    /// this one, the one heard from least recently, is to end.
    fn is_withdrawn_for_the_bound(&self) -> bool {
        self.withdrawn_for_the_bound
            .load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        self.sampler.abort();
        let mut table = self
            .table
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(connections) = table.get_mut(&self.device_id) {
            connections.retain(|held| held.connection_id != self.connection_id);
            if connections.is_empty() {
                table.remove(&self.device_id);
            }
        }
    }
}

/// What the transport calls back into.
pub struct NetworkHost {
    /// The daemon this host belongs to.
    ///
    /// Weak, because the daemon owns this listener: an owning handle here would be a cycle that
    /// kept the daemon alive for as long as its own accept loop existed. A daemon that has gone is
    /// a connection that cannot be served, which is what the refusal below says.
    controller: Weak<Controller>,
    devices: Arc<DeviceDirectory>,
    pairing: Arc<PairingHost>,
    endpoint: kr_transport::config::EndpointConfig,
    /// When each device's grant runs out, under the host time contract the owner confirmations
    /// on this host are checked under as well.
    lifetimes: Arc<lifetimes::GrantLifetimes>,
    /// Every authorised connection this host is serving.
    ///
    /// A revocation needs them: withdrawing a registration stops the next request, and a device
    /// whose record has gone must also lose the write boundary it is holding and whatever it owns
    /// at its worker. Nothing else needs them, which is why they are recorded here rather than in
    /// the daemon's own authority store.
    /// Weak, and deliberately: a connection is owned by the task serving it, and it holds this
    /// daemon. An owning handle here would make the daemon, its host and every live connection one
    /// cycle that nothing could ever drop.
    live: std::sync::Mutex<std::collections::BTreeMap<ConnectionId, Weak<RemoteConnection>>>,
    /// This host's endpoint identity, which is what a pairing invitation pins.
    endpoint_id: EndpointKey,
    /// How long each paired device is without a connection to this host.
    reconnects: reconnects::Reconnects,
    /// The data streams devices send chunks on: which stream serves each transfer, the gate of
    /// each, and the places of each device principal's lookups.
    chunks: Arc<chunks::ChunkStreams>,
    /// The terminal-input streams devices send typing on.
    input: Arc<input::InputStreams>,
    /// The connections each device holds, in the order they were counted, which
    /// [`DEVICE_LIVE_CONNECTIONS`] bounds.
    device_connections: Arc<DeviceConnections>,
    /// Where a suite holds the end of a connection.
    #[cfg(feature = "testing")]
    end_hold: kr_transport::listener::EndHold,
}

impl std::fmt::Debug for NetworkHost {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("NetworkHost")
            .finish_non_exhaustive()
    }
}

impl PairedDirectory for NetworkHost {
    fn paired_peer(&self, endpoint_id: &EndpointKey) -> Option<PairedPeer> {
        self.devices.paired_peer(endpoint_id)
    }
}

impl HostHandler for NetworkHost {
    fn principal_for(&self, device_id: &DeviceId) -> ActorId {
        kr_transport::listener::device_principal(device_id)
    }

    fn authority_revision(&self) -> AuthorityRevision {
        // The lease issuer adopts a revision inside the critical section that advances it, before
        // the revocation is reported recorded, so a connection whose handshake finished before a
        // revocation was recorded reads a revision older than the one that revocation installed.
        // A daemon that has stopped registers nothing, and the zero revision is older than any.
        self.controller
            .upgrade()
            .map_or_else(AuthorityRevision::default, |controller| {
                controller.leases.authority_revision()
            })
    }

    fn pairing_surface(&self) -> Option<Arc<dyn PairingSurface>> {
        Some(Arc::new(device_errors::ForACandidate(
            Arc::clone(&self.pairing) as Arc<dyn PairingSurface>,
        )))
    }

    fn serve(self: Arc<Self>, session: AuthorisedSession) -> BoxFuture<'static, ()> {
        Box::pin(async move {
            self.serve_connection(session).await;
        })
    }

    fn frame_read(
        &self,
        device_id: &DeviceId,
        frame: &kr_protocol::envelope::ControlFrame,
    ) -> Option<FrameHold> {
        // A mutation is on this host from the moment its frame was read, although the connection's
        // handler has not reached it: it is among the calls that have not claimed the route of
        // their action ([`arrivals`]) while it waits in the connection's queue. The entry goes
        // with the frame, and leaves when the call has claimed or the frame is dropped.
        let kr_protocol::envelope::ControlFrame::Mutation(mutation) = frame else {
            return None;
        };
        let controller = self.controller.upgrade()?;
        let request = arrivals::request_of(
            &kr_transport::listener::device_principal(device_id),
            mutation,
        )?;
        Some(Box::new(controller.arrivals().arrive(request)))
    }

    fn control_stream_lost(&self, connection_id: ConnectionId) {
        // Section 23 gives the end of the control stream a consequence: the transport revokes the
        // data streams, and stopping remote lease renewal is the host's half. Withdrawing the
        // registration is what does it here, because a lease is renewed only for a connection the
        // authority store still holds. A commit that stands on a registration while the stream is
        // lost delays the withdrawal until no commit or withdrawal holds the registrations, and
        // the lease is renewed meanwhile.
        if let Some(controller) = self.controller.upgrade() {
            tokio::spawn(async move {
                #[cfg(feature = "testing")]
                controller
                    .before_a_connection_is_deregistered
                    .wait(true)
                    .await;
                controller.deregister(connection_id);
            });
        }
    }
}

impl NetworkHost {
    /// Validates the caller's record and registers the connection in one step.
    ///
    /// The two have to be one step. Validating first and registering afterwards leaves a gap in
    /// which authority can be withdrawn, and a connection registered in that gap would pass every
    /// later check. The registry lock is taken first and the table of connections registered
    /// second, which is the order a revocation uses, so neither can interleave with the other.
    async fn admit(&self, session: &AuthorisedSession) -> Result<(DeviceRecord, Arc<Controller>)> {
        let controller = self.daemon()?;
        #[cfg(feature = "testing")]
        controller.before_a_connection_is_registered.wait().await;
        let registry = controller.registry.lock().await;
        let admitted_revision = registry.authority_revision()?;
        // The transport authorised this connection under the revision it read before the peer
        // could be told it was accepted. A revocation recorded since found no registration here to
        // withdraw, and registering the connection under the revision that revocation installed
        // would give it authority nothing decided. It is refused, and the device connects again.
        if session.authorised_under < admitted_revision {
            return Err(ControllerError::PermissionDenied {
                detail: "the authority this connection was authorised under has been withdrawn; \
                         open a new connection"
                    .to_owned(),
            });
        }
        // The final validation the transport's contract names. The handshake checked the record
        // when it selected it; this checks it where the registration is written, and it checks the
        // device the handshake actually proved rather than one the peer named.
        let record = self
            .devices
            .record_for_endpoint(&session.peer_endpoint_id)?
            .filter(DeviceRecord::is_paired)
            .filter(|record| record.device_id == session.peer_device_id)
            .ok_or_else(|| ControllerError::PermissionDenied {
                detail: "this device's record was withdrawn during the handshake".to_owned(),
            })?;
        // A grant issued under authority that has since been replaced is not current authority.
        // The device pairs again, or the host advances its record; it does not act on the old one.
        if record.grant.authority_revision.get() > admitted_revision.get() {
            return Err(ControllerError::PermissionDenied {
                detail: "this device's grant names an authority revision this host has not reached"
                    .to_owned(),
            });
        }
        let mut admitted = controller.admitted_write();
        admitted.insert(
            session.connection_id,
            AdmittedConnection::new(record.principal(), admitted_revision)
                .under(record.grant.clone()),
        );
        drop(admitted);
        drop(registry);
        Ok((record, controller))
    }

    /// Counts a connection among its device's, and, when the device already holds
    /// [`DEVICE_LIVE_CONNECTIONS`], withdraws the one of them that has been silent the longest, but
    /// only one that has been silent for more than [`heard::SILENT_FOR`] at the reading the host
    /// makes now. The new connection is never the one withdrawn. A connection the host heard from
    /// inside that time is never withdrawn: when every connection of the device was, the new
    /// connection is not counted and nothing is withdrawn, and the host refuses it for now
    /// ([`ControllerError::ConnectionsInUse`]); the device asks again by itself.
    ///
    /// The one withdrawn is withdrawn as a revocation withdraws a device's connections, and it
    /// leaves the count at once, so the next connection is not counted against it. One that has
    /// not yet reached the table of connections being served is closed at its transport, and ends
    /// there as a connection whose peer closed it does: the transport drops the task serving it,
    /// which leaves the count, and its control stream's loss withdraws its registration. One that
    /// is between the two is withdrawn when it gets to the table
    /// ([`Counted::is_withdrawn_for_the_bound`]).
    ///
    /// Called once the last check that can refuse the new connection has passed, because a
    /// withdrawal cannot be taken back, and it starts dating the connection's packets, which the
    /// returned [`Counted`] ends with the connection. A connection that is refused starts nothing.
    fn count_connection(
        &self,
        device_id: DeviceId,
        connection_id: ConnectionId,
        heard: Arc<Heard>,
    ) -> Result<Counted> {
        let withdrawn_for_the_bound = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let withdrawn = {
            let mut table = self
                .device_connections
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let connections = table.entry(device_id).or_default();
            // The time is read before the connections are, so that a packet dated after it makes
            // a connection look less silent and never more. Each connection's packets are then
            // dated by a reading of their own, so that one received since the last periodic
            // reading counts.
            let withdrawn = if connections.len() >= DEVICE_LIVE_CONNECTIONS {
                let now = heard.now();
                let stamps: Vec<u64> = connections
                    .iter()
                    .map(|held| held.heard.refresh())
                    .collect();
                let Some(index) = heard::to_withdraw(&stamps, now) else {
                    return Err(ControllerError::ConnectionsInUse);
                };
                Some(connections.remove(index))
            } else {
                None
            };
            connections.push(HeldConnection {
                connection_id,
                heard: Arc::clone(&heard),
                withdrawn_for_the_bound: Arc::clone(&withdrawn_for_the_bound),
            });
            withdrawn
        };
        // The reading has its owner from the moment it starts: if anything below panics, dropping
        // `counted` ends the reading and takes the connection out of the table.
        let counted = Counted {
            table: Arc::clone(&self.device_connections),
            device_id,
            connection_id,
            withdrawn_for_the_bound,
            sampler: tokio::spawn(heard::follow_the_device(
                heard,
                Arc::clone(&self.device_connections),
            ))
            .abort_handle(),
        };
        if let Some(withdrawn) = withdrawn {
            withdrawn
                .withdrawn_for_the_bound
                .store(true, std::sync::atomic::Ordering::SeqCst);
            let live = self
                .live
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(&withdrawn.connection_id)
                .and_then(Weak::upgrade);
            if let Some(remote) = live {
                remote.output().withdraw();
                // Releasing the worker link waits for a socket, so it belongs to a task of its own.
                tokio::spawn(async move {
                    remote.release().await;
                });
            } else {
                // Not served yet, so nothing but the flag would end it, and the flag is read when
                // the connection leaves its wait for the authority feed. It is closed now, outside
                // the table's lock, so that a device cannot keep connections beyond the bound
                // while they wait.
                withdrawn.heard.connection.close(
                    kr_transport::listener::CONTROL_LOST.into(),
                    b"the device holds more connections than the host allows",
                );
            }
        }
        Ok(counted)
    }

    /// Serves one authorised connection until it ends.
    async fn serve_connection(self: Arc<Self>, mut session: AuthorisedSession) {
        let connection_id = session.connection_id;
        // What the host counts of a device that comes back: when this connection reached it, over
        // which path, and whether it ends up served. A connection the host then turns away is a
        // refused attempt, whichever of the steps below does it.
        let device_id = session.peer_device_id;
        let clock = Arc::clone(&session.clock);
        let arrived_at = clock.now();
        let transport = transport_of(&session.connection);
        let refused = || {
            self.reconnects
                .arrived(device_id, arrived_at, transport, MetricOutcome::Refused)
        };
        let (device, controller) = match self.admit(&session).await {
            Ok(admitted) => admitted,
            Err(error) => {
                refused();
                refuse(&session, &error).await;
                return;
            }
        };
        // Section 9 makes the accepted deadline the earliest of the window's expiry, receipt time
        // plus the requested lifetime and any applicable authority deadline. A grant that runs out
        // is exactly such a deadline, and it is this host's one anchor for that device.
        let grant_deadline = match self.lifetimes.deadline(&device) {
            Ok(deadline) => deadline,
            Err(error) => {
                refused();
                refuse(&session, &error).await;
                controller.deregister(connection_id);
                return;
            }
        };
        // Counted after the last check that can refuse this connection, and before the wait below,
        // which is the longest the connection spends unserved. Counting can withdraw another
        // connection of the device, and a connection refused after that would have cost it one
        // for nothing; a connection that waits uncounted would be one more than the bound allows.
        // Counted before the connection is recorded as live and before the withdrawal flag is read
        // below, which is what lets one of the two see the other.
        let heard = Arc::new(Heard::new(
            session.connection.clone(),
            self.device_connections.1.timed(Arc::clone(&clock)),
        ));
        let counted = match self.count_connection(device_id, connection_id, heard) {
            Ok(counted) => counted,
            Err(error) => {
                // Refused after the connection was admitted, so its registration goes with it; the
                // device holds as many connections as the host allows and none of them was
                // withdrawn for this one.
                refused();
                refuse(&session, &error).await;
                controller.deregister(connection_id);
                return;
            }
        };
        // Section 10: synchronise the authority feed at reconnect before affected remote access.
        // A revocation the feed holds for this device is carried out before anything it asks is
        // answered, so its first request finds its registration gone. A feed that does not answer
        // in time does not hold the connection; the status goes stale when the pass that was held
        // ends without an answer.
        if let Some(runtime) = controller.feed_runtime() {
            runtime.synchronised_before_serving().await;
        }
        let (notifications, relayed) = tokio::sync::mpsc::channel(RELAY_DEPTH);
        let remote = Arc::new(
            RemoteConnection::new(
                Arc::clone(&controller),
                self.records(),
                device,
                &session,
                notifications,
                grant_deadline,
            )
            .with_inputs(Arc::clone(&self.input)),
        );
        self.live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(connection_id, Arc::downgrade(&remote));
        // The guard is what releases this connection, and it does it from a destructor because
        // this future is *cancelled* rather than finished the moment the control stream ends: the
        // transport races the handler against the stream and against the connection, so the end of
        // the loop below is not a place cleanup can live.
        // Served from here on, so the gap before this connection is over, and it is the guard
        // that says when this one has ended: a destructor runs however the handler is dropped.
        self.reconnects
            .arrived(device_id, arrived_at, transport, MetricOutcome::Ok);
        let mut guard = ConnectionGuard {
            host: Arc::clone(&self),
            controller: Arc::clone(&controller),
            remote: Arc::clone(&remote),
            connection_id,
            device_id,
            clock,
            relay: None,
            watch: None,
            chunks: None,
        };
        // A device that opened more connections than the bound allows had this one, the one heard
        // from least recently, withdrawn while it was on its way to the table above, where the
        // withdrawal did not find it: it ends as any withdrawn connection does. Asked after the
        // table holds it, so that one of the two sees the other.
        if counted.is_withdrawn_for_the_bound() {
            remote.output().withdraw();
            return;
        }
        // The relay is its own task, because a subscription delivers whenever the session produces
        // output and the request loop below is usually waiting for the device rather than for the
        // worker. It checks the registration and the grant before each batch it writes, which is
        // what stops a fenced connection from being served a subscription it had already started.
        let mut relay = tokio::spawn(relay_loop(relayed, Arc::clone(&remote)));
        // A grant this connection stands on ends whether or not the device says anything, and
        // whatever the connection is doing when it does: a request waiting for a worker is not a
        // reason to keep serving it. Nothing more is written to it, and the connection, its link
        // to the worker and what it held there go with it.
        guard.watch = Some(
            tokio::spawn({
                let remote = Arc::clone(&remote);
                async move {
                    remote.grant_ended().await;
                    remote.output().withdraw();
                    remote.release().await;
                }
            })
            .abort_handle(),
        );
        // The guard owns the relay's abort handle, so a handler the transport drops still stops it.
        // A detached relay would hold this connection and its controller for as long as it waited.
        guard.relay = Some(relay.abort_handle());
        // The device's data streams are read from here, and not before: the connection has been
        // admitted and its guard ends this task, so a stream the device opens earlier finds nobody
        // reading it. They are read on a task of their own, never by this loop, which stays inside
        // `serve_frame` for as long as a control request waits for its effect.
        let door = Arc::new(chunks::DataDoor {
            host: Arc::clone(&self),
            remote: Arc::clone(&remote),
            connection: session.connection.clone(),
            device_id,
            deadlines: Arc::clone(&session.deadlines),
            clock: Arc::clone(&session.clock),
        });
        guard.chunks = Some(tokio::spawn(door.serve(session.data_streams)).abort_handle());
        // What the loop has read of the device's stream and not yet served, in the order sent: the
        // frames a key went ahead of that were read while a request was answered. `None` stands for
        // the end of the stream.
        let mut backlog: std::collections::VecDeque<Option<kr_transport::listener::ReceivedFrame>> =
            std::collections::VecDeque::new();
        loop {
            // The relay stopping ends this connection. It stops when its link to the worker went,
            // when the authority behind it was withdrawn, or when the device fell far enough behind
            // that holding more of the session's output for it would have become the worker's
            // problem. Either way the subscription is gone, and section 8 has the device reconnect
            // and restore its state from the cursor it holds rather than go on against a stream
            // that has stopped without saying so.
            if relay.is_finished() {
                break;
            }
            let frame = match backlog.pop_front() {
                Some(read) => read,
                None => tokio::select! {
                    frame = session.control.recv() => frame,
                    _ = &mut relay => break,
                },
            };
            let Some(frame) = frame else { break };
            if !remote
                .serve_frame(&mut session.control, &mut backlog, frame)
                .await
            {
                break;
            }
            #[cfg(feature = "testing")]
            controller.after_a_frame_is_answered.wait().await;
        }
        relay.abort();
    }

    /// Revokes one device and fences whatever it was doing.
    ///
    /// The order is the contract: the debt, then the live fence, the record and the barrier. A
    /// failure after the fence is reported with the fence standing rather than silently leaving it
    /// undone.
    #[cfg(any(test, feature = "testing"))]
    async fn revoke_device(
        &self,
        device_id: DeviceId,
    ) -> Result<kr_protocol::action::RevocationBarrier> {
        let controller = self.daemon()?;
        // The debt first, pending, so a stop after the record changes still owes a barrier.
        let debt = controller.owe_debt(
            &format!("the revocation of device {device_id}"),
            crate::service::Reach::Device(device_id),
        )?;
        // The live fence, because it is the only step that cannot fail and the only one whose
        // absence would leave a revoked device being served: its connections' write boundaries are
        // closed and what they owned at their workers is released.
        self.withdraw_device(device_id);
        // The restriction. The debt is published whether or not it landed: a barrier for a
        // revocation whose record did not change withdraws nothing more, and a failure is reported
        // with the fence standing rather than silently leaving it undone.
        let recorded = self.devices.revoke(device_id, kr_ipc::now_ms());
        let own = controller.publish_debts(&[(debt, crate::service::Reach::Device(device_id))]);
        // The barrier withdraws this device's registrations and admits every other connection at
        // the revision it advances to: nobody else's authority was withdrawn, and a local terminal
        // losing its connection because a phone was revoked would be a fence on the wrong thing.
        let barrier = controller.barrier(own).await;
        recorded?;
        controller.unbind_device(device_id);
        barrier
    }

    /// Returns the records a connection reads and writes, each of which outlives it.
    fn records(&self) -> devices::HostRecords {
        devices::HostRecords {
            devices: Arc::clone(&self.devices),
            pending: Arc::clone(self.lifetimes.pending_expiry()),
            clock: Arc::clone(self.lifetimes.clock_trust()),
        }
    }

    /// Returns the live connections this predicate selects, holding each one for the caller.
    ///
    /// The map holds weak handles, so an entry whose connection has already gone is skipped: its
    /// own guard removes it, and until then there is nothing there to fence.
    fn live_connections(
        &self,
        wanted: impl Fn(&RemoteConnection) -> bool,
    ) -> Vec<Arc<RemoteConnection>> {
        self.live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .filter_map(Weak::upgrade)
            .filter(|remote| wanted(remote))
            .collect()
    }

    /// Fences every live connection whose registration has gone.
    ///
    /// A registration is what a remote connection writes under, and a revocation that withdraws
    /// one has to reach the connection itself: a frame already waiting for its peer is stopped by
    /// the connection closing rather than by the next check, and the closing is what makes the
    /// authority check a delivery barrier. A device revocation withdraws its own device's
    /// connections directly; this is for a revocation that withdrew registrations without naming
    /// the devices holding them.
    async fn fence_withdrawn(&self) {
        for remote in self.live_connections(|_| true) {
            if remote.is_authorised().await {
                continue;
            }
            remote.output().withdraw();
            // Releasing the worker link waits for a socket, so it belongs to a task rather than
            // to the caller of a revocation.
            tokio::spawn(async move {
                remote.release().await;
            });
        }
    }

    /// Withdraws every live connection of one device.
    ///
    /// Withdrawing the registration stops the next request; this stops the writes and releases
    /// what the connection owned at its worker, which is what a revoked device's attachment and
    /// input lease would otherwise keep holding.
    #[cfg(any(test, feature = "testing"))]
    fn withdraw_device(&self, device_id: DeviceId) {
        for remote in self.live_connections(|remote| remote.device_id() == device_id) {
            remote.output().withdraw();
            // Releasing the worker link waits for a socket, so it belongs to a task rather than to
            // the critical section a revocation is holding.
            tokio::spawn(async move {
                remote.release().await;
            });
        }
    }

    /// Releases what each live connection holds at its worker, for the connections `refused`
    /// selects.
    ///
    /// A refusal the authority feed puts on a grant moves no revision, so a worker learns of it
    /// from nothing but the link ending: closing the link detaches the connection's attachments,
    /// and detaching ends the input lease and discards the input the worker holds for it. The
    /// connection's relay learns that its link is gone and ends the connection, and the device
    /// connects again once the refusal has ended.
    fn release_the_links_that(&self, refused: impl Fn(&RemoteConnection) -> bool) {
        // Asked of the connections taken out of the table, so that nothing the answer reads is
        // read under the table's lock.
        for remote in self
            .live_connections(|_| true)
            .into_iter()
            .filter(|remote| refused(remote))
        {
            // Releasing the worker link waits for a socket, so it belongs to a task rather than to
            // the critical section a refusal is raised in.
            tokio::spawn(async move {
                remote.release().await;
            });
        }
    }

    fn daemon(&self) -> Result<Arc<Controller>> {
        self.controller
            .upgrade()
            .ok_or_else(|| ControllerError::NotConfigured("this daemon has stopped".to_owned()))
    }
}

/// The time the bounded offline validity has spent, kept on the continuous clock.
///
/// Taken when the policy that holds the bound is restored, accepted or synchronised, never when a
/// device first asks: how long had passed since the synchronisation the bound is measured from, at
/// an instant on the continuous clock. Only a different synchronisation replaces it. A change to
/// the maximum keeps the time already spent, so a shorter bound never ends later than the one it
/// replaces, and a wall clock wound back gives none of it back.
///
/// The time is written down per synchronisation ([`devices::StoredOfflineAnchor`]): when the
/// anchor is taken, when a decision finds the bound run out, and by the network's record task at
/// every mark. A daemon restarted in the same boot adds the boot clock's time since the record; one
/// started in a new boot keeps the recorded time and can add only what UTC shows.
///
/// It is refusal evidence and nothing else. The time is measured from readings taken after the
/// continuous instant it is attributed to, so it can only run out early; that is right for a
/// refusal, and it is why a lapse found here is never taken as a reading of UTC.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct OfflineAnchor {
    /// The synchronisation the bound is measured from, in UTC milliseconds.
    synchronised_at_ms: u64,
    /// The instant the time below was measured at, on the continuous clock.
    at: ContinuousInstant,
    /// How long had passed since the synchronisation at that instant.
    elapsed_ms: u64,
}

impl OfflineAnchor {
    /// The synchronisation the bound is measured from, in UTC milliseconds.
    pub(crate) const fn synchronised_at_ms(&self) -> u64 {
        self.synchronised_at_ms
    }

    /// When a bound of `maximum_offline_ms` measured with this anchor runs out: the first instant
    /// outside it. `None` when that is beyond what the clock can represent.
    fn until(&self, maximum_offline_ms: u64) -> Option<ContinuousInstant> {
        let outside_ms = maximum_offline_ms.checked_add(1)?;
        self.at.checked_add(std::time::Duration::from_millis(
            outside_ms.saturating_sub(self.elapsed_ms),
        ))
    }

    /// How long has passed since the synchronisation at `now`.
    fn elapsed_at(&self, now: ContinuousInstant) -> u64 {
        let since =
            u64::try_from(now.saturating_duration_since(self.at).as_millis()).unwrap_or(u64::MAX);
        self.elapsed_ms.saturating_add(since)
    }
}

/// Publishes the bounded offline validity in its cell ([`crate::grants::policy::BoundCell`]), as
/// `offline` and the anchor this daemon holds state it: its UTC end from the synchronisation, and
/// its continuous end from the anchor taken for that synchronisation.
///
/// A bound that has synchronised with no anchor for that synchronisation is shown ended, because
/// nothing shows it holding, and one that has never synchronised is outside its bound from the
/// moment it is chosen. With no bound chosen, the cell states no end. A synchronisation made while
/// the bound held that ends it no earlier continues its run; anything else starts a new one, so a
/// response decided before a lapse is never written after a synchronisation that followed it.
/// Called under the host policy's lock, with the anchor the policy is measured from, at `now` on
/// the continuous clock and `utc_ms`, this host's reading of UTC through its floor.
pub(crate) fn publish_offline_bound(
    cell: &crate::grants::policy::BoundCell,
    offline: Option<&kr_protocol::sharing::OfflineValidityPolicy>,
    anchor: Option<OfflineAnchor>,
    now: ContinuousInstant,
    utc_ms: u64,
) {
    use crate::grants::policy::BoundIdentity;

    let current = cell.load();
    let Some(offline) = offline else {
        cell.publish(BoundIdentity::Unbounded, None, None, false, false);
        return;
    };
    let synchronised_at_ms = offline.last_synchronised_at_ms.as_ref().map(|at| at.get());
    let utc_end = crate::grants::policy::offline_utc_end(offline);
    let identity = BoundIdentity::Offline { synchronised_at_ms };
    let (continuous_end, ended) = match (synchronised_at_ms, anchor) {
        (Some(at), Some(anchor)) if anchor.synchronised_at_ms == at => {
            (anchor.until(offline.maximum_offline_ms.get()), false)
        }
        _ => (None, true),
    };
    let continues = !ended
        && matches!(current.identity, BoundIdentity::Offline { .. })
        && current.continued_by(continuous_end, utc_end, now, utc_ms);
    cell.publish(identity, continuous_end, utc_end, ended, continues);
}

/// Where an offline anchor's readings come from, and where it is written down.
pub(crate) struct AnchorSources<'a> {
    /// The suspend-aware continuous clock the bound runs on.
    pub clock: &'a dyn kr_transport::clock::ContinuousClock,
    /// The boot clock the record is written in.
    pub boot_clock: &'a dyn kr_ipc::clock::SharedClock,
    /// The wall clock, in UTC milliseconds.
    pub wall_clock: &'a dyn Fn() -> u64,
    /// The boot this host is running in.
    pub boot: &'a kr_protocol::identity::BootIdentity,
    /// Where the record is kept.
    pub devices: &'a DeviceDirectory,
    /// This host's clock floor, which the wall clock's reading raises.
    pub floor: &'a crate::grants::policy::UtcFloor,
}

impl AnchorSources<'_> {
    /// Writes down the time `anchor` has spent by now.
    ///
    /// The boot clock is read before the continuous clock, so the time recorded is never short at
    /// the boot-clock reading it is recorded against.
    ///
    /// # Errors
    ///
    /// Returns an error when the record cannot be written.
    fn record(&self, anchor: &OfflineAnchor) -> Result<()> {
        let anchored_boot_ms = self.boot_clock.boot_elapsed_ms();
        let elapsed_ms = anchor.elapsed_at(self.clock.now());
        self.devices.record_offline_anchor(
            self.boot,
            &devices::StoredOfflineAnchor {
                synchronised_at_ms: anchor.synchronised_at_ms,
                anchored_boot_ms,
                elapsed_ms,
            },
        )
    }
}

/// Returns the anchor `offline` is measured with, when the policy that holds it has just been
/// restored, accepted or synchronised.
///
/// `held` is the anchor in force, and it is kept when `offline` is measured from the
/// synchronisation it was taken for, whatever else changed. Otherwise a new one is taken and
/// written down. The time already spent is the later of what this host's reading of UTC says and
/// what this host recorded for the same synchronisation: the recorded time, advanced by the boot
/// clock since when it was recorded in this boot. Neither can shorten what the other found. The
/// reading of UTC raises the floor like any other reading, and the continuous clock is read first,
/// so the time measured after it is never short at that instant. `None` when there is no bound,
/// or one that has never synchronised, which UTC alone keeps outside itself.
///
/// # Errors
///
/// Returns an error when the record cannot be read or written. A bound whose time this host
/// cannot keep is not one it accepts.
pub(crate) fn offline_anchor(
    offline: Option<&kr_protocol::sharing::OfflineValidityPolicy>,
    held: Option<OfflineAnchor>,
    sources: &AnchorSources<'_>,
) -> Result<Option<OfflineAnchor>> {
    let Some(synchronised_at_ms) = offline
        .and_then(|offline| offline.last_synchronised_at_ms.as_ref())
        .map(|at| at.get())
    else {
        return Ok(None);
    };
    if let Some(held) = held.filter(|held| held.synchronised_at_ms == synchronised_at_ms) {
        return Ok(Some(held));
    }
    let at = sources.clock.now();
    let at_boot_ms = sources.boot_clock.boot_elapsed_ms();
    let by_utc = sources
        .floor
        .observe((sources.wall_clock)())
        .saturating_sub(synchronised_at_ms);
    let by_record = sources
        .devices
        .offline_anchor_for(synchronised_at_ms, sources.boot)?
        .map_or(0, |(recorded, this_boot)| {
            if this_boot {
                recorded
                    .elapsed_ms
                    .saturating_add(at_boot_ms.saturating_sub(recorded.anchored_boot_ms))
            } else {
                recorded.elapsed_ms
            }
        });
    let anchor = OfflineAnchor {
        synchronised_at_ms,
        at,
        elapsed_ms: by_utc.max(by_record),
    };
    sources.devices.record_offline_anchor(
        sources.boot,
        &devices::StoredOfflineAnchor {
            synchronised_at_ms,
            anchored_boot_ms: at_boot_ms,
            elapsed_ms: anchor.elapsed_ms,
        },
    )?;
    Ok(Some(anchor))
}

/// A paired device's request, as this host decided it.
///
/// The time bounds it was decided under travel inside it, each as the snapshot the decision loaded
/// with its cell: the membership lease ([`crate::grants::Permitted::lease`]) and the bounded
/// offline validity ([`crate::grants::Permitted::offline`]) and, for a request decided under a
/// share, the share's own end and the bounds the device's pairing grant stands under.
#[derive(Clone, Debug)]
pub(crate) struct DeviceDecision {
    /// The decision itself.
    pub decided: crate::config::ceilings::Decided,
    /// The bounds of the other grant a request decided under a share also stands on: the share's
    /// own end, and the lease and offline validity of the pairing grant that lets the device in at
    /// all. Empty for a request decided under the pairing grant.
    pub beside: Vec<crate::grants::policy::HeldBound>,
}

impl DeviceDecision {
    /// Every time bound the decision was taken under besides the grant's own, each as the
    /// snapshot it loaded, with its cell, and none twice.
    pub(crate) fn bounds(&self) -> Vec<crate::grants::policy::HeldBound> {
        let permitted = &self.decided.permitted;
        let mut bounds: Vec<crate::grants::policy::HeldBound> = Vec::new();
        for bound in permitted
            .lease
            .iter()
            .chain(permitted.offline.iter())
            .chain(self.beside.iter())
        {
            if !bounds.contains(bound) {
                bounds.push(bound.clone());
            }
        }
        bounds
    }
}

/// How often this host writes down what its wall clock reads.
///
/// It is the usual gap between records, and so how far a clock can usually be stepped back
/// unnoticed. A delayed task, a suspend or a failed write can leave a longer unrecorded gap.
pub const CLOCK_MARK_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);

/// Keeps this host's records of the wall clock and of expiry moving while it is on the network.
///
/// Four things it owns rather than a connection: the mark that says time has passed, the
/// tombstones a connection observed but could not write, the clock floor a refusal stood on when
/// its write failed, and the time the offline bound has spent. Each has to outlive the connection
/// that noticed it, and none can wait for the next device to arrive. It also records the highest
/// reading of the host's order counter for this boot, which only a host on the network does between
/// two starts.
async fn keep_the_record(
    controller: Weak<Controller>,
    devices: Arc<DeviceDirectory>,
    pending: Arc<devices::PendingExpiry>,
    clock: Arc<devices::ClockTrust>,
) {
    loop {
        tokio::time::sleep(CLOCK_MARK_INTERVAL).await;
        // A clock stepped backwards is the same fact whoever sees it. This task sees it between
        // connections, which is exactly when nothing else would, and it observes through the same
        // boundary every other reader and writer of that decision takes.
        if let Err(error) = clock.observe(&devices) {
            eprintln!("kr-controller: could not record the moment this host is at: {error}");
        }
        // Whatever the decision holds is written down until the write lands. A decision this host
        // has made about its own clock has to survive its own restart.
        if let Err(error) = clock.settle(&devices) {
            eprintln!(
                "kr-controller: could not record that this host's clock went backwards: {error}"
            );
        }
        pending.settle(&devices);
        if let Some(controller) = controller.upgrade() {
            controller.keep_offline_time();
            controller.settle_floor();
            // The boot's row keeps the highest reading of the order counter that any writer
            // took in this boot. This is the one writer that takes one while nothing else is
            // written, so a quiet host's high still rises.
            controller.observe_boot();
            // The stored grants' ends this host found and could not write yet.
            controller
                .lifetimes()
                .settle_stored(controller.sharing().grants());
        }
    }
}

/// The answer to a device's request, as `shown_as`'s answer is shown to the decision it is written
/// under and the history scope of the device's grant.
///
/// `shown_as` is the method whose answer the frame carries. For a retained answer that is the
/// method it was kept for, not the `action.read` it is decided under, and for an answer to
/// `action.read` itself the frame holds a receipt and the result of the method the receipt names,
/// which is opened by that method.
///
/// Two answers carry something the worker leaves for the daemon to decide, or decided under the
/// authority a request was admitted under and not the one it is written under:
///
/// * A close's answer carries the worker's description of the session, which the daemon keeps whole
///   for its own use. A device is shown it only if the decision holds `session.view` and its
///   history reaches back to the session's start, as `session.describe` decides it.
/// * An answer to a question's resolution carries the question only to a decision that holds
///   `session.view`. Where the decision no longer does, the member that would hold it is set to
///   null, not removed: it is a required member.
///
/// A third is the daemon's own. The host's diagnostics carry what the host measured about itself
/// only to a decision that holds `host.manage`; for any other the `metrics` member says they are
/// withheld, whatever decision the answer was read under.
///
/// The members are read from, taken out of, or set null in the answer's map as the worker wrote
/// it, without decoding the answer: one this build cannot decode, as one from a worker built after
/// it may be, loses what the decision withholds, and every other member goes as it came. Every
/// other answer goes as it came.
pub(crate) fn answer_shown<'a>(
    frame: &'a kr_protocol::envelope::ControlFrame,
    shown_as: kr_protocol::method::Method,
    rights: &kr_protocol::scalars::CanonicalSet<kr_protocol::rights::ActionRight>,
    history: &kr_protocol::grant::HistoryScope,
) -> std::borrow::Cow<'a, kr_protocol::envelope::ControlFrame> {
    use kr_protocol::envelope::{ControlFrame, Outcome, ParamsValue, Response};

    let ControlFrame::Response(Response {
        request_id,
        outcome: Outcome::Ok(value),
    }) = frame
    else {
        return std::borrow::Cow::Borrowed(frame);
    };
    let held = Held {
        view: rights.contains(&kr_protocol::rights::ActionRight::SessionView),
        manage: rights.contains(&kr_protocol::rights::ActionRight::HostManage),
    };
    let Some(changed) = shown_value(shown_as, value, held, history) else {
        return std::borrow::Cow::Borrowed(frame);
    };
    std::borrow::Cow::Owned(ControlFrame::Response(Response {
        request_id: *request_id,
        outcome: Outcome::Ok(ParamsValue::new(changed)),
    }))
}

/// What the decision an answer is written under holds of the rights a shown answer depends on.
#[derive(Clone, Copy)]
struct Held {
    /// `session.view`.
    view: bool,
    /// `host.manage`.
    manage: bool,
}

/// The member of `host.doctor`'s answer that holds what the host measured about itself.
const METRICS_MEMBER: &str = "metrics";

/// Returns `value` as `method`'s answer is shown, or `None` when it is shown as it is.
fn shown_value(
    method: kr_protocol::method::Method,
    value: &kr_protocol::envelope::ParamsValue,
    held: Held,
    history: &kr_protocol::grant::HistoryScope,
) -> Option<kr_cbor::CanonicalValue> {
    use kr_protocol::method::Method;
    use kr_worker::history_filter::retained::{
        DESCRIPTION_MEMBER, QUESTION_MEMBER, ResultContent, member, result_content,
        with_member_nulled, without_application_name, without_member,
    };

    let Held { view, manage } = held;

    // Older workers sent command-derived names in event snapshots. Drop this
    // check once no such worker can still answer a device.
    if method == Method::EventsSnapshot {
        return without_application_name(value);
    }

    if method == Method::ActionRead {
        // The receipt names the method that kept the result, and the result is shown as that
        // method's answer is.
        let receipt = member(value, "receipt")?;
        let kr_cbor::CanonicalValue::Map(receipt) = receipt else {
            return None;
        };
        let named = match receipt.get("method") {
            Some(kr_cbor::CanonicalValue::Text(name)) => Method::from_wire(name)?,
            _ => return None,
        };
        let kept = member(value, "result")?;
        let shown = shown_value(
            named,
            &kr_protocol::envelope::ParamsValue::new(kept.clone()),
            held,
            history,
        )?;
        let kr_cbor::CanonicalValue::Map(answer) = value.as_value() else {
            return None;
        };
        let replaced = answer
            .entries()
            .iter()
            .map(|(key, held)| {
                if key == "result" {
                    (key.clone(), shown.clone())
                } else {
                    (key.clone(), held.clone())
                }
            })
            .collect();
        return kr_cbor::CanonicalMap::from_sorted_entries(replaced)
            .ok()
            .map(kr_cbor::CanonicalValue::Map);
    }
    if method == Method::HostDoctor {
        if manage || member(value, METRICS_MEMBER).is_none() {
            return None;
        }
        // The state of a host that gives this caller no metrics, in the place of the counts. An
        // answer that cannot say it goes without the member rather than with the counts.
        let withheld = kr_protocol::envelope::ParamsValue::from_typed(
            &kr_protocol::metrics::HostMetrics::Withheld,
        );
        let kr_cbor::CanonicalValue::Map(answer) = value.as_value() else {
            return None;
        };
        let replaced = answer
            .entries()
            .iter()
            .filter_map(|(key, held)| {
                if key != METRICS_MEMBER {
                    Some((key.clone(), held.clone()))
                } else {
                    withheld
                        .as_ref()
                        .ok()
                        .map(|withheld| (key.clone(), withheld.as_value().clone()))
                }
            })
            .collect();
        return kr_cbor::CanonicalMap::from_sorted_entries(replaced)
            .ok()
            .map(kr_cbor::CanonicalValue::Map)
            .or_else(
                || match without_member(value, METRICS_MEMBER).into_value() {
                    kr_cbor::CanonicalValue::Map(members) => {
                        Some(kr_cbor::CanonicalValue::Map(members))
                    }
                    _ => None,
                },
            );
    }
    match result_content(method) {
        ResultContent::SessionDescription => {
            let shows = view
                && member(value, DESCRIPTION_MEMBER).is_some_and(|session| {
                    // The session's own start dates its description, and it is read from the
                    // member as the worker wrote it: a summary from a worker built after this
                    // one may carry members this build does not know. A description this build
                    // cannot read the start of is not one it can show.
                    let started = session
                        .as_map()
                        .and_then(|summary| summary.get("created_at_ms"))
                        .and_then(kr_cbor::CanonicalValue::as_integer)
                        .and_then(kr_cbor::Integer::as_u64)
                        .map(kr_protocol::scalars::TimestampMs::new);
                    crate::describe::history_reaches_the_session(history, None, started)
                });
            if shows {
                return without_application_name(value);
            }
            member(value, DESCRIPTION_MEMBER)?;
            match without_member(value, DESCRIPTION_MEMBER).into_value() {
                kr_cbor::CanonicalValue::Map(members) => {
                    Some(kr_cbor::CanonicalValue::Map(members))
                }
                _ => None,
            }
        }
        ResultContent::Question => {
            if view || member(value, QUESTION_MEMBER).is_none() {
                return None;
            }
            Some(with_member_nulled(value, QUESTION_MEMBER).into_value())
        }
        _ => None,
    }
}

/// What a forwarded mutation is sent beside the mutation itself: the deadline it carries and the
/// lease that bounded it ([`Controller::forwarded_deadline`]).
#[derive(Clone, Copy, Debug)]
pub(crate) struct ForwardedDeadline {
    /// The accepted deadline, bounded by the lease, on the machine's own continuous clock.
    pub deadline_boot_ms: kr_protocol::scalars::U64,
    /// The lease the daemon took for this dispatch, for a paired device's mutation.
    pub lease: Option<kr_protocol::local::ForwardedLease>,
}

/// What a remote close settled as.
#[derive(Debug)]
pub(crate) struct ClosedRemotely {
    /// The close result.
    pub value: kr_protocol::envelope::ParamsValue,
    /// Where the answer came from.
    pub retained: Retained,
}

/// What a remote close was refused with, and where the refusal came from: a worker that answers a
/// close again from a receipt it kept gives back a refusal as it gives back a result.
#[derive(Debug)]
pub(crate) struct RefusedRemotely {
    /// What the close was refused with.
    pub error: ControllerError,
    /// Where the refusal came from.
    pub retained: Retained,
}

/// Where the answer to a close came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Retained {
    /// A close performed now.
    Not,
    /// The closure this daemon recorded, when no worker holds the session any more. No worker
    /// answered, so there is no worker to hold the answer to a scope: it is the daemon's own.
    Record,
    /// The worker answered from an action it had already performed.
    Worker,
}

/// How long a close's link is held for the acceptance to reach the device that asked for it.
///
/// It bounds a hold, not the close: the close itself has already happened. A device that has gone
/// releases the link at once, because the thing that would have told this that the acceptance
/// arrived goes with the connection.
pub const CLOSE_DELIVERY: std::time::Duration = std::time::Duration::from_secs(10);

/// Relays one connection's subscribed notifications, while it is still authorised to receive them.
async fn relay_loop(
    mut relayed: tokio::sync::mpsc::Receiver<Relayed>,
    remote: Arc<RemoteConnection>,
) {
    loop {
        let item = tokio::select! {
            item = relayed.recv() => match item {
                Some(item) => item,
                None => return,
            },
            // The link to the worker has gone, so the subscription this was relaying has gone
            // with it. Ending here ends the connection, and the device restores its state on the
            // next one from the cursor it holds.
            () = remote.link_lost() => return,
        };
        // Decided before it is written, like the request that opened the subscription: the grant,
        // the policy and the ceiling as they stand now. The registration, the grant and that
        // decision are then read inside the write boundary itself, and watched for as long as the
        // write waits, so a revocation or a change of policy that lands while this frame is queued
        // stops it there. A batch they no longer allow is not written, and the connection goes
        // with it. The item holds its charge against the connection's queue until it has been
        // written or dropped.
        //
        // The write is raced against the link it is relaying, because a device that has stopped
        // consuming output would otherwise hold this frame, and the connection, for as long as it
        // liked: the link ending while a frame waits for the peer has to end the connection too.
        let written = tokio::select! {
            written = remote.relay(item.frame()) => written,
            () = remote.link_lost() => false,
        };
        if !written {
            remote.output().withdraw();
            remote.release().await;
            return;
        }
        drop(item);
    }
}

/// Releases one connection when its handler goes, however it went.
///
/// The transport races a handler against the control stream and against the connection, so the
/// handler's future is dropped rather than finished in the ordinary case. A destructor is the one
/// place that runs either way.
struct ConnectionGuard {
    host: Arc<NetworkHost>,
    controller: Arc<Controller>,
    remote: Arc<RemoteConnection>,
    connection_id: ConnectionId,
    /// The device the connection belongs to, and the clock its end is read on.
    device_id: DeviceId,
    clock: Arc<dyn kr_transport::clock::ContinuousClock>,
    relay: Option<tokio::task::AbortHandle>,
    /// Ends the connection when a grant it stands on ends ([`RemoteConnection::grant_ended`]).
    watch: Option<tokio::task::AbortHandle>,
    /// Takes the connection's data streams. Ending it ends the task of every stream with it.
    chunks: Option<tokio::task::AbortHandle>,
}

impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        if let Some(relay) = self.relay.take() {
            relay.abort();
        }
        if let Some(watch) = self.watch.take() {
            watch.abort();
        }
        if let Some(chunks) = self.chunks.take() {
            chunks.abort();
        }
        // The gap is recorded before the connection leaves the table of those being served, so a
        // reader that finds the table without it finds the gap begun.
        self.host
            .reconnects
            .departed(self.device_id, self.clock.now());
        self.host
            .live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.connection_id);
        let remote = Arc::clone(&self.remote);
        let controller = Arc::clone(&self.controller);
        let connection_id = self.connection_id;
        // Releasing the worker link and withdrawing the registration both have to complete, and
        // neither can run in a destructor, so they run on a task that outlives the connection.
        tokio::spawn(async move {
            remote.release().await;
            #[cfg(feature = "testing")]
            controller
                .before_a_connection_is_deregistered
                .wait(false)
                .await;
            controller.deregister(connection_id);
        });
    }
}

/// How a connection reached this host: over the path the connection is sending on, and where none
/// is selected yet, over the first it has, which for a connection that has only just been accepted
/// is the relay it was dialled through.
fn transport_of(connection: &iroh::endpoint::Connection) -> Transport {
    let paths = connection.paths();
    let mut first = None;
    for path in &paths {
        if path.is_selected() {
            return if path.is_relay() {
                Transport::Relay
            } else {
                Transport::Direct
            };
        }
        first.get_or_insert(path.is_relay());
    }
    if first == Some(false) {
        Transport::Direct
    } else {
        Transport::Relay
    }
}

/// What a close is answered when its worker took it and answered in a form this host cannot read.
///
/// The close happened, so the answer is not a refusal of it: this host does not know what the
/// worker said of it, and says so.
fn unreadable_close_answer() -> ControllerError {
    ControllerError::Uncertain {
        detail: "the worker took the close and answered in a form this host cannot read, so what \
                 it says of the close is unknown"
            .to_owned(),
    }
}

/// The longest the host spends telling a device why its connection is refused, the write and the
/// wait for the device to take it together. A device that does not read leaves the write waiting
/// for stream credit, and by then the connection is no longer counted among the transport's
/// unauthorised ones nor among the device's own, so without a bound it would stay open for as
/// long as the device kept it alive.
const REFUSAL_WRITE: std::time::Duration = std::time::Duration::from_secs(2);

/// Tells a device why its connection is refused, for no longer than [`REFUSAL_WRITE`]. The
/// connection ends when the caller returns, whether or not the device took the words.
async fn refuse(session: &AuthorisedSession, error: &ControllerError) {
    let tell = async {
        if session
            .control
            .send(&refusal(&error.to_protocol_error()))
            .await
            .is_ok()
        {
            session.control.finish_and_flush(REFUSAL_WRITE).await;
        }
    };
    let _ = tokio::time::timeout(REFUSAL_WRITE, tell).await;
}

/// The frame that turns a connection away, saying why as a device is told it.
fn refusal(error: &kr_protocol::error::ProtocolError) -> kr_protocol::envelope::ControlFrame {
    kr_protocol::envelope::ControlFrame::Response(kr_protocol::envelope::Response {
        request_id: kr_protocol::ids::RequestId::new(0),
        outcome: kr_protocol::envelope::Outcome::Error(
            device_errors::error_for_a_device(error).into_owned(),
        ),
    })
}

/// Puts a daemon on the network.
///
/// The listener is registered once, after the daemon has recovered its reservations and rebuilt
/// its worker directory: a paired device must not reach a host that does not yet know what it is
/// running.
///
/// # Errors
///
/// Returns a configuration failure, a key-store failure or a bind failure. Once it returns, the
/// endpoint is accepting.
pub async fn register(controller: &Arc<Controller>, setup: NetworkSetup) -> Result<Network> {
    let environment_id = controller.paths().environment_id();
    let keys = host_device_keys(setup.secrets.as_ref(), environment_id)?;
    // Beside the daemon's own handle on the directory, which writes a grant's end when its
    // lifetimes find one: what waits on the set of devices hears of a change through either.
    let devices = Arc::new(DeviceDirectory::open_beside(
        controller.paths().registry_database(),
        controller.devices(),
    )?);
    // The daemon's one record of every grant's lifetime, read by the connections this host admits
    // and by the owner confirmations it spends, on the daemon's own clocks.
    let lifetimes = Arc::clone(controller.lifetimes());
    let rows = invitations::InvitationRows::new(
        Arc::clone(&devices),
        Arc::clone(&lifetimes),
        Arc::clone(controller.remote_refusal()),
    );
    // Section 10: a host restart cancels every invitation it left unfinished, because a
    // candidate's attempt lived only in memory and nothing can resume it. What an invitation
    // consumed, and how many failed confirmations it had spent, stays on record. This runs before
    // the listener serves anything, so no candidate can reach an invitation from before the
    // restart.
    kr_pairing::host::cancel_unfinished_invitations(&rows)
        .map_err(|error| invitations::from_store_failure(&error))?;
    // The host's own device identity is derived from its environment, so it is the same identity
    // across restarts without anything else having to be stored beside the keys.
    let device_id = DeviceId::new(environment_id.get());
    let endpoint_id = *keys.transport.public();
    let mut identity = LocalIdentity::new(
        device_id,
        DeviceKeyRevision::new(1),
        endpoint_id,
        keys.authorisation.clone(),
        controller.build_id.clone(),
    );
    // A peer that declares a control frame below the least a network connection may negotiate is
    // refused at the hello, before it is admitted.
    identity.control_floor =
        usize::try_from(crate::config::ceilings::CONTROL_FRAME_FLOOR_BYTES).unwrap_or(usize::MAX);
    // The host selects the capability of the quiet item kind from what a device offers, so a
    // connection from a phone build of this release holds it. The host offers no capability for a
    // file item, so no connection holds that one.
    if let Ok(capability) =
        kr_protocol::ids::CapabilityId::new(kr_protocol::question::QUESTION_ITEMS_CAPABILITY)
    {
        identity.capabilities.insert(capability);
    }
    let identity = Arc::new(identity);
    // Every host on the network serves pairing. Whether it has an owner yet is the owner
    // record's to say, and a host without one serves exactly the first-owner ceremony.
    let pairing = PairingHost::new(
        HostIdentity {
            device_id,
            endpoint_id,
            keys: keys.public_keys(),
            device_key_revision: DeviceKeyRevision::new(1),
            network_config: NetworkConfig::empty(),
        },
        keys.authorisation.clone(),
        HostPairingClock::new(&controller.boot_identity),
        rows,
        Arc::clone(controller.owner_authority()),
        setup.rendezvous.clone(),
    );
    let host = Arc::new(NetworkHost {
        controller: Arc::downgrade(controller),
        devices,
        pairing,
        endpoint: setup.settings.endpoint.clone(),
        lifetimes,
        live: std::sync::Mutex::new(std::collections::BTreeMap::new()),
        endpoint_id,
        reconnects: reconnects::Reconnects::new(Arc::clone(controller.metrics())),
        chunks: Arc::default(),
        input: Arc::default(),
        device_connections: Arc::default(),
        #[cfg(feature = "testing")]
        end_hold: kr_transport::listener::EndHold::default(),
    });
    // The record of the wall clock moves while this host runs, whether or not anything asks it a
    // question. A mark that only advanced when a device connected would stand still through a
    // quiet night, and a clock stepped back to where it stood then would look perfectly ordinary:
    // a grant that ran out while nothing was watching would come back. This is what makes the
    // mark evidence of time having passed rather than of connections having arrived.
    let marking = tokio::spawn(keep_the_record(
        Arc::downgrade(controller),
        Arc::clone(&host.devices),
        Arc::clone(host.lifetimes.pending_expiry()),
        Arc::clone(host.lifetimes.clock_trust()),
    ));
    // The guard owns that task from here, so every way out of this function ends it: a duplicate
    // registration, an endpoint that will not bind, or a daemon that is dropped.
    let guard = Arc::new(NetworkGuard {
        host: Arc::clone(&host),
        listener: std::sync::Mutex::new(None),
        tasks: std::sync::Mutex::new(vec![marking.abort_handle()]),
        relays: std::sync::OnceLock::new(),
        proxy_guard: std::sync::OnceLock::new(),
    });
    // Before the listener serves anything. The daemon reaches these connections through this
    // handle when it withdraws their registrations, and a connection admitted before the handle
    // was there would be one a revocation could not fence. A daemon is a singleton, so it is set
    // once and never replaced: a second listener on one environment's identity is a mistake, not a
    // configuration.
    if controller.network.set(Arc::clone(&guard)).is_err() {
        return Err(ControllerError::NotConfigured(
            "this daemon is already on the network".to_owned(),
        ));
    }
    // The challenges this host's owner answers name the endpoint its listener serves.
    controller.owner_authority().rebind_endpoint(endpoint_id)?;
    // The project service's location decisions are confirmed by this host's owner devices, the
    // owner every other sensitive action here is confirmed by. There is one owner, lent once, with
    // the network that holds its devices.
    controller
        .project
        .enrol_owner(Arc::new(crate::project::HostOwner::new(Arc::clone(
            &host.pairing,
        ))))?;
    // Whether the address the endpoint binds is one the configuration document chose, so a bind
    // that fails names the key that chose it rather than only the operating system's reason.
    let chosen_address = setup.settings.endpoint.bind_addr.is_some();
    let mut config = ListenerConfig::new(
        setup.settings.endpoint,
        HostEpochs {
            boot_epoch: controller.boot_epoch,
            clock_epoch: kr_protocol::ids::ClockEpoch::new(1),
        },
        controller.generation,
    );
    config.send_limits = setup.settings.send_limits;
    config.preauth_limits = setup.settings.preauth_limits;
    // The streams this host reads from a device. `transfer.streams` tells a device these, less the
    // kind that carries a download's chunks unless its connection selected the file capability.
    config.accepted_kinds = chunks::ACCEPTED_STREAMS.to_vec();
    config.max_input_streams = host.input.max_per_connection();
    if let Some(validity) = setup.settings.action_window_validity {
        config.action_window_validity = validity.min(kr_transport::window::MAX_WINDOW_VALIDITY);
    }
    if let Some(deadlines) = setup.settings.data_stream_deadlines.clone() {
        config.deadlines = deadlines;
    }
    #[cfg(feature = "testing")]
    {
        config.end_hold = host.end_hold.clone();
    }
    let listener = kr_transport::listener::register_with_clock(
        config,
        identity,
        &keys.transport,
        Arc::clone(&host),
        // The daemon's own clock, not a second one. Deadlines from the transport's action windows
        // are compared with deadlines the daemon decided: two clocks would make those comparisons
        // meaningless rather than merely imprecise.
        Arc::clone(&controller.clock),
    )
    .await
    .map_err(|error| match error {
        kr_transport::TransportError::Bind(reason) if chosen_address => {
            ControllerError::InvalidArgument(format!(
                "{} in this host's configuration document ({}) could not be bound: {reason}",
                kr_protocol::hostinfo::configuration::NETWORK_BIND_ADDRESS.key,
                kr_protocol::hostinfo::configuration::FILE_NAME,
            ))
        }
        kr_transport::TransportError::Configuration {
            kind: "bind address",
            reason,
            ..
        } => ControllerError::InvalidArgument(format!(
            "{} in this host's configuration document ({}) is not usable: {reason}",
            kr_protocol::hostinfo::configuration::NETWORK_BIND_ADDRESS.key,
            kr_protocol::hostinfo::configuration::FILE_NAME,
        )),
        other => ControllerError::NotConfigured(other.to_string()),
    })?;
    let relays = Arc::new(crate::relay_leases::endpoint::EndpointRelays::new(
        listener.endpoint().clone(),
        &host.endpoint,
    ));
    // Set once: the daemon's network is registered once, and a second registration was refused above.
    let _ = guard.relays.set(Arc::clone(&relays));
    // A refusal of the proxy's login ends the endpoint. The guard starts after the listener, so a
    // verdict that was set while the endpoint bound closes it at once; the front refused every
    // tunnel from the bind on.
    if let Some(login) = host
        .endpoint
        .proxy_url
        .as_ref()
        .and_then(|proxy| proxy.login())
    {
        let _ = guard.proxy_guard.set(kr_transport::endpoint::guard_proxy(
            listener.closer(),
            login,
        ));
    }
    *guard
        .listener
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(listener);
    // The host is reachable now, so the devices it has paired can be given the relay lease they
    // connect through, and a device paired from here on is given one as it is paired.
    if let Some(keeper) = controller.relay_keeper() {
        keeper.run(controller, Arc::clone(&host.devices), endpoint_id, relays);
    }
    // The host is on the network at its endpoint, which is what the account's list names.
    if let Some(keeper) = controller.machine_keeper() {
        keeper.run(endpoint_id);
    }
    Ok(Network { guard })
}

/// Loads this host's network device keys, creating them on a genuine first start.
///
/// A host that lost these keys is a host every paired device would refuse to connect to, because
/// its endpoint identity is what an invitation pinned. So they are created once and loaded
/// afterwards, and a store that has them already is never given a fresh set.
pub(crate) fn host_device_keys(
    store: &dyn SecretStore,
    environment_id: kr_protocol::ids::EnvironmentId,
) -> Result<DeviceKeys> {
    let scope = device_key_scope(environment_id);
    if let Some(keys) =
        kr_crypto::store::load_device_keys(store, &scope).map_err(ControllerError::registry)?
    {
        return Ok(keys);
    }
    let keys = DeviceKeys::generate().map_err(ControllerError::registry)?;
    kr_crypto::store::store_device_keys(store, &scope, &keys).map_err(ControllerError::registry)?;
    Ok(keys)
}

impl Controller {
    /// Returns a remote connection's own link to the worker that owns one session.
    ///
    /// # Errors
    ///
    /// Returns an error when the session has no live worker, or when the worker refuses the link.
    pub(crate) async fn open_proxy(
        self: &Arc<Self>,
        session_id: kr_protocol::ids::SessionId,
        notifications: tokio::sync::mpsc::Sender<Relayed>,
        budget: Arc<RelayBudget>,
        lost: Arc<tokio::sync::Notify>,
        purpose: proxy::Purpose,
        receive: kr_protocol::hello::ReceiveLimits,
    ) -> Result<Arc<WorkerProxy>> {
        // A worker that has started answering since the last attempt rejoins the directory here,
        // so a device can attach to a session the daemon had not reached at startup.
        if self.directory.lock().await.get(session_id).is_none() {
            let _ = self.recover_workers().await;
        }
        let worker: KnownWorker = self
            .directory
            .lock()
            .await
            .get(session_id)
            .cloned()
            .ok_or_else(|| ControllerError::UnknownSession {
                session: session_id.to_string(),
            })?;
        #[cfg(test)]
        self.before_a_proxy_is_opened.wait().await;
        let proxy = WorkerProxy::open(self, &worker, notifications, budget, lost, receive).await?;
        // The worker was read from the directory before the link was opened, and its session may
        // have closed since.
        self.hold_proxy(&proxy, purpose).await?;
        // A dispatch lease is renewed only after the worker has acknowledged the authority
        // revision in force, and a worker starts having acknowledged nothing. Asking *this* worker
        // for its acknowledgement is what makes the first remote dispatch to it possible; asking
        // every worker would make one paused session everybody's wait.
        let _ = self.acknowledge_worker_revision(session_id).await;
        Ok(proxy)
    }

    /// Opens the link that carries one attachment's typing to the worker that owns `session_id`.
    ///
    /// # Errors
    ///
    /// Returns an error when the session has no live worker, or when the worker refuses the link.
    pub(crate) async fn open_input_lane(
        self: &Arc<Self>,
        session_id: kr_protocol::ids::SessionId,
        receive: kr_protocol::hello::ReceiveLimits,
    ) -> Result<(
        kr_ipc::client::LinkReader,
        kr_ipc::client::LinkWriter,
        kr_protocol::retained::Level,
    )> {
        let worker: KnownWorker = self
            .directory
            .lock()
            .await
            .get(session_id)
            .cloned()
            .ok_or_else(|| ControllerError::UnknownSession {
                session: session_id.to_string(),
            })?;
        WorkerProxy::open_input_lane(self, &worker, receive).await
    }

    /// Releases what the connections the authority feed refuses hold at their workers.
    ///
    /// Called when a refusal rises or the feed removes this host. A refused connection can have
    /// handed a worker input the worker has not yet delivered, and nothing the refusal changes
    /// reaches the worker, so the link is what carries it: the worker detaches the connection's
    /// attachments and discards the input it holds for them. Every remote attachment a refusal
    /// reaches ends, and the device attaches again once the refusal has ended.
    pub(crate) fn release_the_links_the_feed_refuses(&self) {
        if let Some(guard) = self.network.get() {
            guard.host.release_the_links_that(|remote| {
                self.feed_refusal_on(remote.connection_id()).is_some()
            });
        }
    }

    /// Fences every network connection whose registration a revocation has withdrawn.
    ///
    /// Called where registrations are withdrawn without the devices holding them being named.
    /// A host with no network has none to fence.
    pub(crate) async fn fence_network_connections(&self) {
        if let Some(guard) = self.network.get() {
            guard.host.fence_withdrawn().await;
        }
    }

    /// Closes one session over a link opened for the close, and settles what it answered.
    ///
    /// A remote close takes the journey every other remote mutation takes: a bounded link of its
    /// own, opened with a timeout and closed after the exchange, rather than the shared connection
    /// this host announces authority revisions on. A worker that stopped answering a close would
    /// otherwise hold that connection for as long as it liked, and the close is dispatched from a
    /// task that outlives the connection that asked for it.
    ///
    /// `answer` receives what the close settled as: the session is unknown, the link cannot be
    /// opened, the exchange does not complete inside the proxy's bound, or the worker refuses or
    /// accepts. `delivered` is how this learns that the acceptance reached the device, which is
    /// the moment the link may be released: section 7 has the worker hold the session's
    /// termination until its acceptance has been delivered, and closing this link is what says it
    /// has. A device that disconnects, or a hold that runs out, releases it too.
    ///
    /// `standing` is what the close stands on, taken when it was admitted: the refusal the
    /// authority feed puts on remote grants is asked of it where the close waits for the worker's
    /// link and its write half, and a connection that ended meanwhile does not lift it.
    ///
    /// `receive` is what the device the close came from said it can receive, which the link the
    /// close opens says to the worker; a close with no device behind it says the usual limits.
    ///
    /// Returns whether the close's frame was put to the worker, so that the close was carried out
    /// or may have been. A close of a session that is not running here, or whose deadline had
    /// passed, or whose link could not be opened, did nothing; nor did one whose frame the check
    /// of its standing stopped before the worker had all of it.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn close_remote_session(
        self: &Arc<Self>,
        mutation: &kr_protocol::envelope::MutationRequest,
        vouched: proxy::Vouched<'_>,
        standing: &FeedStanding,
        accepted: AcceptedDeadline,
        observer: Option<&dispatch::ExpiryObserver>,
        answer: tokio::sync::oneshot::Sender<std::result::Result<ClosedRemotely, RefusedRemotely>>,
        delivered: tokio::sync::oneshot::Receiver<()>,
        receive: kr_protocol::hello::ReceiveLimits,
    ) -> bool {
        let mut link = None;
        let mut reached_the_worker = false;
        let mut retained = Retained::Not;
        let settled = self
            .close_through(
                mutation,
                vouched,
                standing,
                accepted,
                observer,
                &mut link,
                &mut reached_the_worker,
                &mut retained,
                receive,
            )
            .await
            .map(|value| ClosedRemotely { value, retained })
            .map_err(|error| RefusedRemotely { error, retained });
        // A closure this host has accepted and not finished is a request outstanding, and section
        // 3's setting decides whether that keeps the machine awake while it finishes. The local
        // close reviews the setting where it accepts, and a close that arrived over the network is
        // the same outstanding work: without this, a remote close on a host whose owner enabled
        // inhibition would release an assertion it never took, and the machine could sleep part
        // way through a closure. The device's own answer does not wait for the review.
        self.review_power_soon();
        let _ = answer.send(settled);
        if let Some(proxy) = link {
            let _ = tokio::time::timeout(CLOSE_DELIVERY, delivered).await;
            proxy.close();
        }
        reached_the_worker
    }

    /// The answer to a close of a session that no worker holds: the closure record's, when one is
    /// recorded, and `retained` says so then. A lookup that finds no closure reads no record, and
    /// its refusal is this daemon's own word that the session is unknown.
    async fn closure_answer_to_a_close(
        &self,
        session_id: kr_protocol::ids::SessionId,
        budget: tokio::time::Instant,
        retained: &mut Retained,
    ) -> Result<kr_protocol::envelope::ParamsValue> {
        let answer = crate::given::network_door::kept(
            crate::service::net::AtTheNetworkDoor::here(),
            self.answer_from_the_closure(session_id, budget).await,
        );
        if answer.is_ok() {
            *retained = Retained::Record;
        }
        answer
    }

    /// The close itself. `link` receives the link it opened, whichever way the close ended, and
    /// `reached_the_worker` whether the close's frame was put to the worker.
    #[allow(clippy::too_many_arguments)]
    async fn close_through(
        self: &Arc<Self>,
        mutation: &kr_protocol::envelope::MutationRequest,
        vouched: proxy::Vouched<'_>,
        standing: &FeedStanding,
        accepted: AcceptedDeadline,
        observer: Option<&dispatch::ExpiryObserver>,
        link: &mut Option<Arc<WorkerProxy>>,
        reached_the_worker: &mut bool,
        retained: &mut Retained,
        receive: kr_protocol::hello::ReceiveLimits,
    ) -> Result<kr_protocol::envelope::ParamsValue> {
        let params: kr_protocol::session::SessionCloseParams =
            crate::service::parse(&mutation.params)?;
        let session_id = params.session_id;
        // What a close of this session is given to answer from a record that cannot be read.
        let budget = tokio::time::Instant::now() + crate::service::CLOSE_EXCHANGE;
        // Asked first, whatever the directory holds: a closure this daemon knows and its registry
        // has not yet recorded is written again when it is asked about, and a worker that is
        // still in the directory is not asked to close twice.
        let knows_how_it_ended = self.knows_how_it_ended(session_id);
        if knows_how_it_ended || self.directory.lock().await.get(session_id).is_none() {
            // Nothing is running under that identity, or this daemon knows how it ended. Either
            // it has already closed, and the record is the answer, or it never existed here.
            //
            // Whatever comes back here comes from a record rather than from a close performed now,
            // which is the same read the worker's own journal would have been. The caller decides
            // whether this device may be told it.
            return self
                .closure_answer_to_a_close(session_id, budget, retained)
                .await;
        }
        // The accepted deadline as it stands, and no dispatch lease behind it. Section 9 asks for
        // a live lease before a *remote dispatch*, and it exempts stopping owned execution from
        // that: a device may always stop what it is authorised to stop, and a worker that has not
        // acknowledged a revision yet is not a reason to refuse it. What still decides is the
        // worker's own check of current authority when the close arrives.
        let deadline = crate::service::remaining_deadline(
            &*self.shared_clock,
            &*self.clock,
            accepted.deadline,
            None,
        )
        .ok_or_else(|| {
            // This task outlives the connection that asked for the close, so it can be the one
            // that finds the grant's own deadline spent. Section 9 has that written down wherever
            // it is observed, and the observer here belongs to the device rather than to the
            // connection. It records nothing unless the grant itself has run out.
            if let Some(observer) = observer {
                observer.grant_expired();
            }
            ControllerError::WindowExpired {
                detail: "the deadline this close was admitted under has passed".to_owned(),
            }
        })?;
        // The link is this close's own, and it is released whichever way the exchange ends.
        let (notifications, _unread) = tokio::sync::mpsc::channel(1);
        let proxy = match self
            .open_proxy(
                session_id,
                notifications,
                Arc::new(RelayBudget::new(0)),
                Arc::new(tokio::sync::Notify::new()),
                proxy::Purpose::Close,
                receive,
            )
            .await
        {
            Ok(proxy) => proxy,
            // The worker was in the directory when this close read it and is not now: its closure
            // was recorded in between, and the record is the answer.
            Err(ControllerError::UnknownSession { .. }) => {
                return self
                    .closure_answer_to_a_close(session_id, budget, retained)
                    .await;
            }
            Err(error) => return Err(error),
        };
        *link = Some(Arc::clone(&proxy));
        // The close was admitted before the wait for the worker's link, and it waits again for the
        // link's write half. A refusal the authority feed put on remote grants meanwhile takes this
        // device's standing away whole, and a stop that went out under the standing it had would
        // be an act of a device this host no longer hears. Only the refusal is asked, not the
        // registration: another device's revocation leaves a stop alone (section 7), and the owner
        // at this machine can stop any session. It is asked of the standing the close took when it
        // was admitted, because this task outlives the connection that asked for it, and a
        // connection that has ended is in no table.
        let withdrawn = std::sync::atomic::AtomicBool::new(false);
        let forwarded = proxy
            .forward_mutation(mutation, vouched, deadline, &|| {
                let admitted = self.refuse_while_the_feed_refuses(standing);
                if admitted.is_err() {
                    withdrawn.store(true, std::sync::atomic::Ordering::Release);
                }
                admitted
            })
            .await;
        // The check stops the frame whole or part way: the worker has none of it, or a part it acts
        // on nothing of, and the close did nothing. Any other end of the exchange leaves the close
        // carried out, or possibly carried out.
        *reached_the_worker = !withdrawn.load(std::sync::atomic::Ordering::Acquire);
        let answered = forwarded?;
        // Whether this came from the worker's journal rather than from a close it performed now.
        // The connection that asked decides whether it may be told a retained result; the close
        // itself happened either way, which is what section 7 asks of a stop.
        if answered.retained {
            *retained = Retained::Worker;
        }
        let value = match answered.response.outcome {
            kr_protocol::envelope::Outcome::Ok(value) => value,
            // The worker's own code, carried through rather than flattened. A reused action
            // identifier is `ID_CONFLICT` and expired authority is `PERMISSION_DENIED`, and
            // section 9 gives the caller something to do with each of them.
            kr_protocol::envelope::Outcome::Error(error) => {
                return Err(ControllerError::refused(&error));
            }
        };
        if answered.retained {
            // The close this answers happened, and what comes back now is that action's retained
            // answer, which may be its result or its receipt. It is not read as a close result it
            // need not be. A close result is settled on the way, as one given now is: the daemon
            // that passed the close on first may not be this one, and what the answer says is then
            // this daemon's only word of the end. The answer is the worker's receipt either way,
            // so it goes whatever the settling found.
            let (answer, closed) = crate::service::close::read_close_answer(proxy.level(), &value)
                .map_err(|_| unreadable_close_answer())?;
            if let Some(reply) = closed {
                self.settle_close_answer(session_id, &reply).await;
            }
            return Ok(answer);
        }
        let reply: kr_protocol::session::SessionCloseResult = proxy
            .level()
            .decode_value(&value)
            .map_err(|_| unreadable_close_answer())?;
        // The worker's description of the session goes on in the answer as it came: what a device
        // is shown of it is decided where its answer is written.
        //
        // The worker took the close, so a closure it carries that this host cannot record leaves
        // the close made: the answer is the worker's, and the record is written on a task.
        self.settle_close_answer(session_id, &reply).await;
        crate::service::encode(&reply)
    }

    /// Forwards one voice prompt to its session's worker, and returns what the worker answered.
    ///
    /// The prompt is a remote dispatch, so it takes the dispatch lease a device's own typed prompt
    /// takes ([`Self::forwarded_deadline`]), at the moment it runs, and the lease bounds the
    /// deadline the worker is given; a close is exempt from it ([`Self::close_through`]). The
    /// typed path's other steps belong to a connection (its barrier, its route claim, its read of
    /// privacy mode and its record of a draft) and have no spoken counterpart: the voice effect
    /// was admitted by the coordinator, and its text travels inline.
    ///
    /// The link is the prompt's own, and is closed whichever way the exchange ends. A refusal that
    /// the authority feed puts on remote grants while the prompt waits for the worker's writer
    /// stops it, asked of `standing`, which the caller took when the prompt was admitted.
    ///
    /// # Errors
    ///
    /// Returns the refusal of the lease, of the link, of the feed or of the worker, and
    /// [`ControllerError::Uncertain`] for an answer that this prompt did not earn: one the worker
    /// read from the receipt of an earlier attempt. A worker's refusal keeps its code and carries
    /// words of this host's own.
    pub(crate) async fn prompt_remote_session(
        self: &Arc<Self>,
        mutation: &kr_protocol::envelope::MutationRequest,
        vouched: proxy::Vouched<'_>,
        standing: &FeedStanding,
        accepted: AcceptedDeadline,
        receive: kr_protocol::hello::ReceiveLimits,
    ) -> Result<kr_protocol::envelope::ParamsValue> {
        let session_id = mutation.target.session_id.0.ok_or_else(|| {
            ControllerError::InvalidArgument("a prompt names the session it is for".to_owned())
        })?;
        let (notifications, _unread) = tokio::sync::mpsc::channel(1);
        let link = self
            .open_proxy(
                session_id,
                notifications,
                Arc::new(RelayBudget::new(0)),
                Arc::new(tokio::sync::Notify::new()),
                proxy::Purpose::Attachment,
                receive,
            )
            .await?;
        let forwarded = async {
            let bound = self
                .forwarded_deadline(session_id, vouched.actor, accepted)
                .await?;
            link.forward_mutation(
                mutation,
                proxy::Vouched {
                    lease: bound.lease,
                    ..vouched
                },
                bound.deadline_boot_ms,
                &|| self.refuse_while_the_feed_refuses(standing),
            )
            .await
        }
        .await;
        link.close();
        let answered = forwarded?;
        if answered.retained {
            // A prompt is sent under an action identifier no earlier attempt used, so an answer
            // read from a receipt is not this prompt's: it is not told as handed over.
            return Err(ControllerError::Uncertain {
                detail: "the worker answered this prompt from the record of an earlier attempt"
                    .to_owned(),
            });
        }
        match answered.response.outcome {
            kr_protocol::envelope::Outcome::Ok(value) => Ok(value),
            // The worker's code is kept and its words are not: they are its upstream's, may quote
            // the prompt that was sent, and are retained with the refusal by a host that keeps no
            // prompt text.
            kr_protocol::envelope::Outcome::Error(error) => Err(ControllerError::Refused {
                code: error.code,
                detail: "the session's worker refused the prompt".to_owned(),
            }),
        }
    }

    /// Asks one worker to install the revision in force, as the first request that needs its lease
    /// does, for this host's own tests.
    ///
    /// # Errors
    ///
    /// Returns an error when [`Self::acknowledge_worker_revision`] does.
    #[cfg(feature = "testing")]
    pub async fn acknowledge_worker_revision_for_tests(
        self: &Arc<Self>,
        session_id: kr_protocol::ids::SessionId,
    ) -> Result<()> {
        self.acknowledge_worker_revision(session_id).await
    }

    /// Asks one worker to install this environment's authority revision.
    ///
    /// A revocation is complete for a worker once that worker has acknowledged the revision that
    /// removed the authority, or is confirmed ended; and a dispatch lease is renewed only after
    /// that acknowledgement. This is the one-worker form of both: it announces over the authority
    /// connection, records what the worker installed, and lifts the lease's fence under the same
    /// binding the announcement travelled on.
    ///
    /// # Errors
    ///
    /// Returns an error when the registry cannot be read or written, when the worker is not in
    /// the directory, or when the worker did not acknowledge the revision.
    pub(crate) async fn acknowledge_worker_revision(
        self: &Arc<Self>,
        session_id: kr_protocol::ids::SessionId,
    ) -> Result<()> {
        match self.ask_worker_revision(session_id, None).await? {
            Asked::Acknowledged | Asked::Unevidenced => Ok(()),
            Asked::Refused | Asked::Failed => Err(ControllerError::supervision(
                "this session's worker has not installed the environment's authority revision",
            )),
        }
    }

    /// Asks one worker to install this environment's authority revision, and says what came of it.
    ///
    /// The worker that is inside a dispatch transition refuses for the moment. That is a complete
    /// exchange: it has recorded what it owes, a worker that has not acknowledged cannot renew a
    /// lease, and the link is good, so it goes back and the next ask meets the worker's own
    /// attempt at its boundary on the same link instead of opening one that waits there.
    ///
    /// A caller that bounds the whole ask gives the instant its bound ends as `until`, so that no
    /// exchange of the ask begins that the bound would cut: neither the first, which the waits
    /// before it count against, nor a later notice of the same telling, which comes after a wait
    /// for the registry, nor those of the names an acknowledgement leaves
    /// ([`Self::collect_owed_evidence`]). Each begins only with an exchange's time left, and its own
    /// limit is an instant, taken as it begins, that is at or before `until`. A caller with no
    /// bound gives none: one limit covers the wait for the link and the whole telling.
    ///
    /// # Errors
    ///
    /// Returns an error when the registry cannot be read or written, or when the worker is not in
    /// the directory.
    pub(crate) async fn ask_worker_revision(
        self: &Arc<Self>,
        session_id: kr_protocol::ids::SessionId,
        until: Option<tokio::time::Instant>,
    ) -> Result<Asked> {
        // A worker that ends while this exchange is on the wire is held until it is over, so the
        // names its acknowledgement carries still have a record to go to.
        let _exchange = self.leases.begin_round();
        // The revision the worker last acknowledged, as this daemon recorded it, is where the
        // reach it is told begins.
        let (revision, held) = {
            let registry = self.registry.lock().await;
            let held = registry
                .workers()?
                .into_iter()
                .find(|worker| worker.session_id == session_id)
                .map_or_else(
                    || kr_protocol::ids::AuthorityRevision::new(0),
                    |worker| worker.acknowledged_revision,
                );
            (registry.authority_revision()?, held)
        };
        let worker = self
            .directory
            .lock()
            .await
            .get(session_id)
            .cloned()
            .ok_or_else(|| ControllerError::UnknownSession {
                session: session_id.to_string(),
            })?;
        // The binding is taken before the announcement travels, so an acknowledgement that arrives
        // over a control path this daemon has already given up on lifts nothing. A worker nothing
        // is held of yet is bound here, which a closed session is not: its worker has ended.
        let binding = self.binding_or_bind(session_id).await?.ok_or_else(|| {
            ControllerError::UnknownSession {
                session: session_id.to_string(),
            }
        })?;
        // What covers the wait for this worker's connection, which another operation may be
        // holding, and the exchange. A caller with no deadline has one limit for all of it, taken
        // here. A caller with a deadline has that deadline, which ends the wait and every wait
        // after it, and each notice has a limit of its own that is taken as the notice begins and
        // ends by the deadline ([`NoticeLimit::Before`]): the time the waits took is not taken
        // from an exchange that begins, and one that could not have a whole exchange's time does
        // not begin.
        let (limit, notices) = until.map_or_else(
            || {
                (
                    tokio::time::Instant::now() + ACKNOWLEDGEMENT_TIMEOUT,
                    super::barrier::NoticeLimit::Caller,
                )
            },
            |until| (until, super::barrier::NoticeLimit::Before(until)),
        );
        let exchange = async {
            // The link is taken out of the shared slot for the exchange and goes back only when it
            // ended in an answer. A cancelled exchange, this one running out of time, would
            // otherwise leave a connection in the slot with an acknowledgement still on the wire,
            // and the next caller would read somebody else's answer as its own.
            let mut link = self.worker_client(&worker).await?;
            // The first page of whatever its fence named: this worker has said nothing about this
            // revocation yet, so there is nothing to continue from. A telling that sent nothing
            // for want of time has given the link back itself.
            let told = self
                .tell_revisions(session_id, binding, &mut link, revision, held, notices)
                .await;
            if !matches!(told, Told::Failed) {
                link.give_back();
            }
            Ok::<_, ControllerError>(told)
        };
        let told = match tokio::time::timeout_at(limit, exchange).await {
            Ok(Ok(told)) => told,
            // A worker that did not answer, or that could not be reached, has not installed the
            // revision. Renewal stops for it until it does: the link it was reached over gave up
            // its path as it was dropped, while the slot was still held. A wait for the link that
            // ran out holds nothing and gives nothing up.
            Ok(Err(_)) | Err(_) => Told::Failed,
        };
        match told {
            Told::Acknowledged(ack) if ack.revision.get() >= revision.get() => {
                // What its fence rejected and could not take back travels with the
                // acknowledgement, because section 9 makes the acknowledgement two statements. A
                // worker that said nothing about its fence has made one of them, and the barrier
                // reports it as pending for exactly that reason.
                let evidenced = ack.fence.is_some();
                let accepted =
                    self.leases
                        .acknowledge_announced(session_id, binding, ack.revision, ack.fence);
                if accepted && evidenced {
                    self.registry
                        .lock()
                        .await
                        .record_acknowledged_revision(session_id, ack.revision)?;
                    // The names travel a page at a time, and this announcement carried the first
                    // one. The rest of what this worker owes, for this revocation and for any
                    // older one whose pages never finished arriving, is collected here as it is
                    // after the announcement every worker gets.
                    self.collect_owed_evidence(session_id, binding, revision, until)
                        .await;
                }
                // The worker is reached and answers, so nothing is asked about whether it has
                // ended. What it left out is not something an ask again changes: it has made one
                // of the two statements, and it stays pending until it makes the other.
                if evidenced {
                    Ok(Asked::Acknowledged)
                } else {
                    Ok(Asked::Unevidenced)
                }
            }
            // Refused for the moment: the worker is there and has recorded what it owes, and what
            // a worker that is not confirmed ended is owed is another ask.
            Told::Refused => Ok(Asked::Refused),
            Told::Acknowledged(_) | Told::Failed => {
                // A worker that is confirmed gone answers the question a different way: it can no
                // longer act under anything. A closure this records tells the barrier in the
                // section that records it.
                self.reconcile(session_id).await?;
                Ok(Asked::Failed)
            }
        }
    }

    /// Returns the deadline a forwarded mutation carries, bounded by the dispatch lease, and the
    /// lease it was bounded by.
    ///
    /// Section 9 requires a live worker-held authority lease from the current controller generation
    /// and revision for remote dispatch, taken at the moment the dispatch runs rather than one that
    /// was valid when the request arrived. The lease's own remaining time then bounds the deadline
    /// the worker is given, and the result is on the machine's own continuous clock, which is the
    /// clock the worker reads. The lease goes to the worker as well, with its own end on that
    /// clock, because the worker holds the dispatch to it in its serial path.
    ///
    /// This is the last thing this host decides before the mutation is forwarded, so the admission
    /// it was accepted under is asked here: before the lease is taken, so a mutation whose
    /// admission has lapsed renews nothing, and again after it, since taking the lease can wait.
    /// The connection and the revision it was admitted at are the ones `actor` carries.
    ///
    /// # Errors
    ///
    /// Returns an error when no lease can be taken, when the admission no longer stands, or when
    /// the accepted deadline has already passed: a spent deadline is never forwarded as though it
    /// had time left.
    pub(crate) async fn forwarded_deadline(
        self: &Arc<Self>,
        session_id: kr_protocol::ids::SessionId,
        actor: &kr_protocol::actor::ActorEnvelope,
        accepted: AcceptedDeadline,
    ) -> Result<ForwardedDeadline> {
        let admitted_revision =
            actor
                .grant_revision
                .0
                .ok_or_else(|| ControllerError::PermissionDenied {
                    detail: "this request carries no authority revision it was admitted at"
                        .to_owned(),
                })?;
        let admitted = crate::authority::AdmittedMutation {
            connection_id: actor.connection_id,
            admitted_revision,
            deadline: Some(accepted.deadline),
        };
        // A mutation whose admission no longer stands renews nothing. Losing a control stream
        // withdraws its connection's registration, and a mutation still on its way from that
        // connection must not extend the lease the worker holds.
        self.check_registration(&admitted)?;
        #[cfg(feature = "testing")]
        self.before_the_lease.wait().await;
        let lease: Option<kr_transport::lease::DispatchLease> =
            match self.dispatch_lease(session_id, actor).await {
                Ok(lease) => lease,
                // A worker that has not installed the revision in force has no lease to renew. Asking
                // it once, here, is what lets a dispatch to a worker this daemon has not spoken to
                // about authority succeed rather than fail on a condition the daemon itself can meet.
                // Only that: a fence this host owes, or a generation it no longer holds, is not
                // something an announcement changes, and starting one for it would have the worker
                // told a revision the barrier has not finished.
                Err(LeaseDenied::NotAcknowledged(_)) => {
                    self.acknowledge_worker_revision(session_id).await?;
                    self.dispatch_lease(session_id, actor).await?
                }
                Err(stopped @ LeaseDenied::Stopped(_)) => return Err(stopped.into()),
            };
        // Taking the lease can wait for the worker to acknowledge the revision, and the mutation
        // waited for its link before that. The check every service asks from inside its work is
        // asked after those waits: a fence this host owes and could not raise leaves the revision
        // and the lease where they were, so only this refuses the forward while it is owed; a
        // registration withdrawn or replaced meanwhile, and a deadline that has passed, refuse it
        // as well. A worker already holding a forwarded mutation decides it under its own lease.
        self.check_registration(&admitted)?;
        // The deadline and the lease's own end are converted from one pair of clock readings, so the
        // deadline is never later than the lease it is bounded by.
        let (deadline_boot_ms, lease_end) = crate::service::remaining_deadlines(
            &*self.shared_clock,
            &*self.clock,
            accepted.deadline,
            lease.map(|lease| lease.deadline),
        )
        .ok_or_else(|| ControllerError::WindowExpired {
            detail: "the deadline this action was admitted under has passed".to_owned(),
        })?;
        let lease = lease.zip(lease_end).map(|(lease, deadline_boot_ms)| {
            kr_protocol::local::ForwardedLease {
                lease_id: lease.lease_id,
                controller_generation: lease.generation,
                authority_revision: lease.authority_revision,
                deadline_boot_ms,
            }
        });
        Ok(ForwardedDeadline {
            deadline_boot_ms,
            lease,
        })
    }

    /// Decides one paired device's request through the one intersection: its grant, this host's
    /// policy and the rights ceiling this host's configuration put in force.
    ///
    /// [`crate::config::ceilings::decide_with_ceiling`] is the whole of the arithmetic; this only
    /// supplies what the daemon holds. The policy is decided against in place, so the clock floor
    /// the decision raises holds for every decision after it while the daemon runs. A refusal the
    /// clock decided is also owed the floor's record, because that is what a clock wound back
    /// before the next start could otherwise revive; a permission needs no record of its own,
    /// since a later reading can only find the same grant expired sooner. A record still owed from
    /// an earlier refusal is written by whichever decision comes next.
    ///
    /// The bounded offline validity is held on the continuous clock as well as in UTC, by the
    /// anchor taken when the policy holding it was restored, accepted or synchronised
    /// ([`offline_anchor`]). A decision that finds the anchor passed refuses, whatever a wall clock
    /// wound back since then says, and writes the time spent down, so the refusal stands after a
    /// restart or a reboot. The floor is left as the readings of UTC made it.
    ///
    /// # Errors
    ///
    /// Returns the refusal, naming the right when this host's configuration removed one the
    /// method needs.
    pub(crate) fn decide_for_device(
        &self,
        grant: &kr_protocol::grant::Grant,
        record: &crate::grants::GrantRecord,
        mut request: crate::grants::AccessRequest,
    ) -> std::result::Result<DeviceDecision, crate::config::ceilings::CeilingRefusal> {
        let ceiling = self
            .rights_ceiling
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let mut policy = self
            .policy
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // The decision stands on readings no older than the lock it is taken under: the caller's,
        // raised to what both clocks read once the lock is held, so an end that passed while this
        // waited for the lock is found.
        request.now_ms = request.now_ms.max(self.wall_now_ms());
        request.continuous_now = request.continuous_now.max(self.clock.now());
        // A floor still owed its record is written before anything is decided on it, whoever owed
        // it: an earlier refusal here, or a worker of this host whose copy's deadline passed at a
        // reading nothing had written down. The decision then stands on the record rather than
        // being refused for it.
        self.write_owed_floor(&policy);
        let decided = crate::config::ceilings::decide_with_ceiling(
            ceiling.as_ref(),
            grant,
            record,
            &mut policy,
            request,
        );
        // The offline bound the decision loaded, held to its continuous end as well: the one clock
        // that cannot be wound back. Run out there, it is refused, and the time it spent is written
        // down so the refusal stands after a restart or a reboot.
        let decided = match decided {
            Ok(decided)
                if self.lifetimes.offline_bound_ended(
                    decided.permitted.offline.as_ref(),
                    self.clock.now(),
                    &policy,
                ) =>
            {
                Err(crate::config::ceilings::CeilingRefusal::Refused(
                    crate::grants::Refusal::OfflineValidityLapsed {
                        last_synchronised_at_ms: policy
                            .offline_validity()
                            .and_then(|offline| offline.last_synchronised_at_ms.as_ref())
                            .map(|at| at.get()),
                    },
                ))
            }
            decided => decided.map(|decided| DeviceDecision {
                decided,
                beside: Vec::new(),
            }),
        };
        match decided {
            Err(crate::config::ceilings::CeilingRefusal::Refused(refusal)) => {
                Err(crate::config::ceilings::CeilingRefusal::Refused(
                    self.recorded_before_a_clock_refusal(&policy, refusal),
                ))
            }
            decided => decided,
        }
    }

    /// `refusal`, or the refusal that says the floor it stands on is not on disk yet.
    ///
    /// A refusal the clock decided (an expiry, a lapsed offline bound, a lapsed lease) is answered
    /// only once the floor it stood on is on disk, as a workflow's is: before that, a clock wound
    /// back before the next start would decide the other way, so the answer states no lapse. An
    /// expiry found here still stops the connection's frames, which records nothing
    /// ([`crate::grants::Refusal::ExpiryUnrecorded`]).
    fn recorded_before_a_clock_refusal(
        &self,
        policy: &std::sync::MutexGuard<'_, crate::grants::HostPolicy>,
        refusal: crate::grants::Refusal,
    ) -> crate::grants::Refusal {
        if !refusal.is_clock_decided() {
            return refusal;
        }
        let floor = policy.utc_floor_ms();
        self.sharing.grants().record_floor(policy);
        if self.utc_floor.written() < floor {
            return match refusal {
                crate::grants::Refusal::Expired { expired_at_ms } => {
                    crate::grants::Refusal::ExpiryUnrecorded { expired_at_ms }
                }
                _ => crate::grants::Refusal::FloorUnrecorded,
            };
        }
        refusal
    }

    /// A paired device's grant as this host lets it be used: its rights as the host's policy leaves
    /// them and as the rights ceiling its configuration put in force allows, and nothing else
    /// changed.
    ///
    /// The two narrowings [`Self::decide_for_device`] makes before it decides a request, for a
    /// reader that has no request to decide: the voice service reads the grant a spoken action runs
    /// under, and a right this host has taken away from every grant, or that an organisation's
    /// lease does not give, is not one a spoken action may use. A grant that carries an
    /// organisation requirement this host cannot meet, or whose offline bound has run out, is
    /// refused as a typed request under it would be.
    ///
    /// # Errors
    ///
    /// Returns the rule of the policy that refused.
    pub(crate) fn as_this_host_lets_it_be_used(
        &self,
        grant: kr_protocol::grant::Grant,
    ) -> std::result::Result<kr_protocol::grant::Grant, crate::grants::Refusal> {
        let ceiling = self
            .rights_ceiling
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let narrowed = ceiling.as_ref().map_or_else(
            || grant.clone(),
            |ceiling| crate::config::ceilings::narrowed_by(&grant, ceiling),
        );
        let policy = self
            .policy
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // A floor still owed its record is written before anything is decided on it, and nothing
        // that reads the clock is decided while this boot's clock continuity is lost or the floor
        // is owed its record, as a typed request's decision does ([`crate::grants::decide`]).
        self.write_owed_floor(&policy);
        let continuity_lost = policy.utc_floor().continuity_lost();
        let now_ms = policy.utc_floor().observe(self.wall_now_ms());
        if policy.stands_on_the_clock(&narrowed, kr_protocol::actor::ActorIngress::PairedDevice) {
            if continuity_lost {
                return Err(crate::grants::Refusal::ClockUnproven);
            }
            if policy.utc_floor().is_owed() {
                return Err(crate::grants::Refusal::FloorUnrecorded);
            }
        }
        let request = crate::grants::AccessRequest {
            method: kr_protocol::method::Method::VoiceDelegate,
            ingress: kr_protocol::actor::ActorIngress::PairedDevice,
            environment_id: self.paths().environment_id(),
            session_id: None,
            claims_geometry: false,
            own_subject: None,
            now_ms,
            continuous_now: self.clock.now(),
        };
        let intersection = policy
            .intersect(&narrowed, &request, now_ms)
            .map_err(|refusal| self.recorded_before_a_clock_refusal(&policy, refusal))?;
        // The offline bound is held to its continuous end as well, as a typed request's is.
        if self.lifetimes.offline_bound_ended(
            intersection.offline.as_ref(),
            self.clock.now(),
            &policy,
        ) {
            return Err(self.recorded_before_a_clock_refusal(
                &policy,
                crate::grants::Refusal::OfflineValidityLapsed {
                    last_synchronised_at_ms: policy
                        .offline_validity()
                        .and_then(|offline| offline.last_synchronised_at_ms.as_ref())
                        .map(|at| at.get()),
                },
            ));
        }
        Ok(kr_protocol::grant::Grant {
            actions: intersection.rights,
            ..narrowed
        })
    }

    /// Writes down the time the offline bound has spent, as the network's record task does at
    /// every mark.
    ///
    /// A reboot loses the time since the last write that UTC does not show: usually less than one
    /// mark, more after a delayed task, a suspend or a failed write. A new boot keeps what was
    /// recorded and adds only what UTC shows.
    pub(crate) fn keep_offline_time(&self) {
        let policy = self
            .policy
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if policy.offline_validity().is_some() {
            self.lifetimes.write_offline_time(&policy);
        }
    }

    /// Returns the authority revision this environment is at.
    ///
    /// A grant is issued at the revision in force when it is written, and the host intersects it
    /// with current policy on every request, so whoever issues one asks for this rather than
    /// assuming it.
    ///
    /// # Errors
    ///
    /// Returns an error when the registry cannot be read.
    pub async fn authority_revision(&self) -> Result<AuthorityRevision> {
        self.registry.lock().await.authority_revision()
    }

    /// Returns what this daemon owns of its network, when its environment selected one.
    #[must_use]
    ///
    /// It is `None` from the moment the proxy refuses this host's login, not only once the close has
    /// ended: the endpoint's own end comes later, and a pairing or a clock request that reached a
    /// closing endpoint would wait on a network that no longer serves.
    pub fn network_guard(&self) -> Option<&Arc<NetworkGuard>> {
        if self.proxy_login_stopped() {
            return None;
        }
        self.network.get()
    }

    /// The closure that keeps this host from its services, when the platform's proxy setting
    /// closed its route and the document selects the service `selected` says it does. A service
    /// the document does not select has nothing to be unreached, so it keeps its own sentence.
    #[must_use]
    pub(crate) fn route_closed_for(&self, selected: bool) -> Option<&platform_proxy::Closed> {
        self.started.route_closed.as_ref().filter(|_| selected)
    }

    /// What a refusal says of a closed route (clause S), when the document selects a storage
    /// service the closed route leaves unreached.
    #[must_use]
    pub(crate) fn storage_unreached_clause(&self) -> Option<String> {
        self.route_closed_for(self.started.declared.storage.origin().is_some())
            .map(platform_proxy::Closed::refusal)
    }

    /// What a refusal that needs the network says of the closed route, when it is closed (clauses
    /// S and N).
    #[must_use]
    pub(crate) fn route_closed_network_clause(&self) -> Option<String> {
        self.started.route_closed_network_clause()
    }

    /// The clause that says why the proxy's login stopped this host's requests, when it did.
    #[must_use]
    pub fn proxy_login_stop_clause(&self) -> Option<&'static str> {
        self.started
            .proxy_login
            .as_ref()
            .and_then(kr_transport::proxy::ProxyCredential::stopped)
            .map(|stop| stop.as_login_kind().clause())
    }

    /// Whether the proxy refused this host's login, or asked for a sign-in method this host does
    /// not send, so that nothing is sent through the proxy until the host starts again.
    #[must_use]
    pub fn proxy_login_stopped(&self) -> bool {
        self.started
            .proxy_login
            .as_ref()
            .is_some_and(|login| login.stopped().is_some())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Arc;

    use kr_protocol::actor::ActorIngress;
    use kr_protocol::grant::{
        EnvironmentSelector, Grant, GrantExpiry, HistoryScope, SessionSelector,
    };
    use kr_protocol::ids::{AuthorityRevision, BuildId, DeviceId, GrantId};
    use kr_protocol::method::Method;
    use kr_protocol::rights::ActionRight;
    use kr_protocol::scalars::{CanonicalSet, Nullable, TimestampMs};

    use crate::config::ceilings::CeilingRefusal;
    use crate::grants::{AccessRequest, GrantRecord, Refusal};
    use crate::service::{Controller, ControllerSetup};
    use crate::supervision::{LaunchOutcome, WorkerLaunch, WorkerSupervisor};

    /// A supervisor that starts nothing. Deciding a request needs no worker.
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

    /// Starts a daemon on an environment that may already hold an earlier daemon's records.
    pub(crate) async fn daemon(temp: &kr_ipc::testing::TempHost) -> Arc<Controller> {
        daemon_in(
            temp,
            kr_ipc::identity::boot_identity().expect("a boot identity"),
        )
        .await
    }

    /// Starts a daemon as [`daemon`] does, in the boot `boot_identity` names.
    async fn daemon_in(
        temp: &kr_ipc::testing::TempHost,
        boot_identity: kr_protocol::identity::BootIdentity,
    ) -> Arc<Controller> {
        started(|| Controller::start(setup(temp, boot_identity.clone()))).await
    }

    /// Starts a daemon as [`daemon`] does, on clocks this test moves by hand.
    pub(in crate::service) async fn daemon_on(
        temp: &kr_ipc::testing::TempHost,
        clocks: crate::service::Clocks,
    ) -> Arc<Controller> {
        started(|| {
            Controller::start_on_clocks(
                setup(
                    temp,
                    kr_ipc::identity::boot_identity().expect("a boot identity"),
                ),
                clocks.clone(),
            )
        })
        .await
    }

    /// As [`daemon_on`], once the first passes of the daemon's own tasks are over
    /// ([`until_its_first_passes_are_over`]). A test that moves its clocks by hand starts its
    /// daemon here, so that no reading of them comes after its first step.
    pub(in crate::service) async fn daemon_on_clocks_to_move(
        temp: &kr_ipc::testing::TempHost,
        clocks: crate::service::Clocks,
    ) -> Arc<Controller> {
        let controller = daemon_on(temp, clocks).await;
        until_its_first_passes_are_over(&controller).await;
        controller
    }

    /// As [`daemon`], once the first passes of the daemon's own tasks are over
    /// ([`until_its_first_passes_are_over`]). A test that arranges the host's floor, by a worker's
    /// reading or a failed write, starts its daemon here, so that no pass of the daemon writes the
    /// floor as it stands after that first step.
    pub(in crate::service) async fn daemon_after_its_first_passes(
        temp: &kr_ipc::testing::TempHost,
    ) -> Arc<Controller> {
        let controller = daemon(temp).await;
        until_its_first_passes_are_over(&controller).await;
        controller
    }

    /// Waits until the sweep the daemon makes as it starts is over, and so is the first pass of
    /// the attention store's maintenance.
    ///
    /// Each asks the host whether its clock may be trusted to let a record go. The answer reads the
    /// clocks, puts the reading into the host's floor, and writes the floor down as it then
    /// stands: a reading taken after a test has moved the continuous clock puts the moment that
    /// clock implies into the floor, and one taken after a worker has raised the floor writes that
    /// raise to the host's record. Both are bounded, so a pass that never ends fails the test with
    /// a message and does not hold it.
    async fn until_its_first_passes_are_over(controller: &Arc<Controller>) {
        tokio::time::timeout(std::time::Duration::from_secs(60), async {
            controller.transfer().until_a_sweep_has_ended().await;
            controller.attention().until_maintenance_has_waited().await;
        })
        .await
        .expect("the daemon's first sweep and first maintenance pass end");
    }

    /// Starts a daemon with `start`, and again while a daemon this test let go still holds the
    /// environment ([`crate::testing::taken_over`]). Any other failure fails the test.
    pub(crate) async fn started<F, S>(start: F) -> Arc<Controller>
    where
        F: FnMut() -> S,
        S: std::future::Future<Output = crate::error::Result<Arc<Controller>>>,
    {
        crate::testing::taken_over(start)
            .await
            .unwrap_or_else(|error| panic!("the daemon starts: {error}"))
    }

    /// Clocks this test moves by hand: a continuous clock, and a wall clock that reads what the
    /// test last set, from the machine's reading now. A bound on either passes only when the test
    /// moves it, however long the runner takes between two steps.
    pub(in crate::service) fn manual_clocks() -> (
        kr_transport::clock::ManualClock,
        Arc<std::sync::atomic::AtomicU64>,
        crate::service::Clocks,
    ) {
        let continuous = kr_transport::clock::ManualClock::new();
        let wall = Arc::new(std::sync::atomic::AtomicU64::new(kr_ipc::now_ms().get()));
        let clocks = crate::service::Clocks {
            continuous: Arc::new(continuous.clone()),
            wall: {
                let wall = Arc::clone(&wall);
                crate::service::WallClock::from_fn(move || {
                    wall.load(std::sync::atomic::Ordering::SeqCst)
                })
            },
        };
        (continuous, wall, clocks)
    }

    /// Clocks for a test that stops a daemon and starts another in the same boot, and moves
    /// neither clock: the machine's continuous clock, and a wall clock that starts at the
    /// machine's reading and passes as the machine's boot clock does.
    ///
    /// A daemon that starts again in the boot it recorded an anchor in adds the boot clock's time
    /// since to the anchor, and compares the result with the wall clock. A wall clock held still
    /// is behind that by however long the runner took between the two starts, and past the
    /// tolerance is a rollback: on a loaded machine a restart takes that long. A wall clock that
    /// passes with the boot clock is never behind it, whatever the runner takes.
    pub(in crate::service) fn clocks_that_pass_with_the_boot() -> crate::service::Clocks {
        clocks_that_pass_with_the_boot_and_a_step().1
    }

    /// As [`clocks_that_pass_with_the_boot`], with a wall clock the test also steps forward by
    /// hand: the time the returned counter holds, in milliseconds, is added to it.
    pub(in crate::service) fn clocks_that_pass_with_the_boot_and_a_step()
    -> (Arc<std::sync::atomic::AtomicU64>, crate::service::Clocks) {
        let began = kr_ipc::clock::boot_elapsed_ms();
        let start = kr_ipc::now_ms().get();
        let stepped = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let clocks = crate::service::Clocks {
            wall: crate::service::WallClock::from_fn({
                let stepped = Arc::clone(&stepped);
                move || {
                    start
                        + kr_ipc::clock::boot_elapsed_ms().saturating_sub(began)
                        + stepped.load(std::sync::atomic::Ordering::SeqCst)
                }
            }),
            ..crate::service::Clocks::system()
        };
        (stepped, clocks)
    }

    /// What a test daemon is started with, in the boot `boot_identity` names.
    pub(crate) fn setup(
        temp: &kr_ipc::testing::TempHost,
        boot_identity: kr_protocol::identity::BootIdentity,
    ) -> ControllerSetup {
        let environment = temp.environment();
        let environment_id = temp.environment_id();
        let secrets = environment.secrets_dir();
        ControllerSetup {
            paths: environment,
            environment_id,
            identity: Box::new(move || {
                let store = kr_crypto::store::open_store_in(&secrets)
                    .expect("a secret store for the test environment");
                Ok(kr_ipc::verify::ControllerIdentity::open(
                    store.store.as_ref(),
                    environment_id,
                    false,
                )
                .expect("an identity"))
            }),
            secret_store: kr_crypto::store::StoreSelection::File,
            boot_identity,
            supervisor: Box::new(NoWorkers),
            worker_program: temp.root().join("kr-worker"),
            build_id: BuildId::new("kr-test/0").expect("a build identifier"),
            release: "0".to_owned(),
            shell_packages: None,
            terminal: Box::new(crate::supervision::NoTerminal),
        }
    }

    /// A redeemed grant to one device, carrying viewing.
    pub(crate) fn granted(
        expiry: GrantExpiry,
        authority_revision: AuthorityRevision,
    ) -> (Grant, GrantRecord) {
        let device_id = DeviceId::new(kr_ipc::new_uuid());
        let grant = Grant {
            grant_id: GrantId::new(kr_ipc::new_uuid()),
            parent_grant_id: Nullable::null(),
            issuer_device_id: device_id,
            recipient_device_id: device_id,
            authority_revision,
            environment_selector: EnvironmentSelector::Any,
            session_selector: SessionSelector::Any,
            actions: [ActionRight::SessionView].into_iter().collect(),
            history: HistoryScope {
                lower_bound_ms: Nullable::null(),
                include_live_screen: false,
                named_questions: CanonicalSet::new(),
                named_approvals: CanonicalSet::new(),
            },
            expiry,
            organisation: Nullable::null(),
        };
        let record = GrantRecord {
            grant: grant.clone(),
            session_id: None,
            issued_at_ms: 1,
            activated_at_ms: Some(1),
            revoked_at_ms: None,
            revoked_by_parent: None,
        };
        (grant, record)
    }

    /// A paired device's session listing, read against the wall clock as it says `now_ms`.
    pub(super) fn listing(temp: &kr_ipc::testing::TempHost, now_ms: u64) -> AccessRequest {
        AccessRequest {
            method: Method::SessionList,
            ingress: ActorIngress::PairedDevice,
            environment_id: temp.environment_id(),
            session_id: None,
            claims_geometry: false,
            own_subject: None,
            now_ms,
            continuous_now: kr_transport::clock::ContinuousClock::now(
                &kr_transport::clock::SystemContinuousClock::new(),
            ),
        }
    }

    /// Makes every write of the host's policy fail from here, as it would on a full disk.
    pub(in crate::service) fn refuse_policy_writes(
        temp: &kr_ipc::testing::TempHost,
    ) -> rusqlite::Connection {
        let registry = rusqlite::Connection::open(temp.environment().registry_database())
            .expect("opens the registry");
        registry
            .busy_timeout(std::time::Duration::from_secs(5))
            .expect("waits for the daemon's writes");
        registry
            .execute_batch(
                "CREATE TRIGGER refuse_policy BEFORE INSERT ON host_authority
                 WHEN NEW.key = 'policy'
                 BEGIN SELECT RAISE(ABORT, 'no room'); END;",
            )
            .expect("the fault is in place");
        registry
    }

    /// Lets the host's policy be written again.
    pub(in crate::service) fn allow_policy_writes(registry: &rusqlite::Connection) {
        registry
            .execute_batch("DROP TRIGGER refuse_policy;")
            .expect("the fault is cleared");
    }

    /// The clock floor this environment has written down.
    pub(super) fn written_floor(controller: &Controller) -> u64 {
        controller
            .sharing()
            .grants()
            .stored_policy()
            .expect("reads the policy")
            .expect("the host has written its policy")
            .utc_floor_ms
            .get()
    }

    /// KR-REQ-10.44, KR-REQ-09.18: a device's request is decided at readings no older than the
    /// policy's lock it is decided under. A reading its caller took before the grant ran out does
    /// not decide it once the wall clock has passed the grant's expiry, as when the expiry passes
    /// while the decision waits for the lock. The control: with the wall clock short of the
    /// expiry, it is permitted.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_device_decision_reads_the_clocks_once_its_lock_is_held() {
        for passed in [false, true] {
            let temp = kr_ipc::testing::TempHost::create();
            let (_continuous, wall, clocks) = manual_clocks();
            let controller = daemon_on(&temp, clocks).await;
            let now = wall.load(std::sync::atomic::Ordering::SeqCst);
            let expires = now + 60_000;
            let (expiring, record) = granted(
                GrantExpiry::At {
                    expires_at_ms: TimestampMs::new(expires),
                },
                controller.policy().authority_revision(),
            );
            if passed {
                wall.store(expires, std::sync::atomic::Ordering::SeqCst);
            }
            let decided = controller.decide_for_device(&expiring, &record, listing(&temp, now));
            if passed {
                assert!(
                    matches!(
                        decided,
                        Err(CeilingRefusal::Refused(Refusal::Expired { .. }))
                    ),
                    "decided at the reading taken under the lock: {decided:?}"
                );
            } else {
                decided.expect("before the expiry the grant stands");
            }
            drop(controller);
        }
    }

    /// KR-REQ-09.17, KR-REQ-09.18: a refusal the clock decided outlives a failed write of its
    /// floor: the next decision writes the floor as soon as storage takes it, permission or not,
    /// and a daemon started afterwards with its clock wound back still refuses the grant. While
    /// the floor is not on disk the device is not told of an expiry, which a clock wound back
    /// before the next start would reverse: the answer is that the floor is unrecorded. Once it
    /// is on disk, the expiry is answered.
    ///
    /// The daemon starts once its first passes are over, so that the sweep and the maintenance pass
    /// it makes as it starts do not read the clock after the fault is in place. A pass that does
    /// fails its write and owes the floor, and the case's own decision is then answered that the
    /// floor is unrecorded, whatever the clock decided.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_clock_refusal_whose_record_failed_is_written_by_the_next_decision_and_outlives_a_restart()
     {
        let temp = kr_ipc::testing::TempHost::create();
        let controller = daemon_after_its_first_passes(&temp).await;
        let revision = controller.policy().authority_revision();
        let now = kr_ipc::now_ms().get();
        let expires = now + 60 * 60 * 1000;
        let (expiring, expiring_record) = granted(
            GrantExpiry::At {
                expires_at_ms: TimestampMs::new(expires),
            },
            revision,
        );
        let (lasting, lasting_record) = granted(GrantExpiry::Never, revision);
        controller
            .decide_for_device(&expiring, &expiring_record, listing(&temp, now))
            .expect("the grant stands before it expires");

        // From here every write of the host's policy fails, as it would on a full disk.
        let registry = refuse_policy_writes(&temp);

        // The wall clock steps past the expiry. The grant is refused, and the floor it was refused
        // on cannot be written.
        let refused = controller
            .decide_for_device(&expiring, &expiring_record, listing(&temp, expires + 1))
            .expect_err("the grant has run out by this reading");
        assert!(
            matches!(
                refused,
                CeilingRefusal::Refused(Refusal::ExpiryUnrecorded { .. })
            ),
            "the expiry is not answered while its floor is not on disk: {refused:?}"
        );
        assert_eq!(
            refused.to_protocol_error().code,
            kr_protocol::error::ErrorCode::StorageUnavailable
        );
        assert!(written_floor(&controller) < expires, "the write failed");
        // The clock is wound back. The floor in memory still refuses, and its write still fails.
        controller
            .decide_for_device(&expiring, &expiring_record, listing(&temp, now))
            .expect_err("a clock wound back does not revive the grant while this daemon runs");

        // Storage recovers. The next decision is a permission for another grant, which owes no
        // record of its own, and it writes the floor the refusal stood on before it answers.
        allow_policy_writes(&registry);
        controller
            .decide_for_device(&lasting, &lasting_record, listing(&temp, now))
            .expect("a grant that does not expire is served");
        assert!(
            written_floor(&controller) > expires,
            "the floor the refusal stood on is written down"
        );
        // The control: with the floor on disk, the expiry is answered.
        let refused = controller
            .decide_for_device(&expiring, &expiring_record, listing(&temp, now))
            .expect_err("the grant stays expired");
        assert!(
            matches!(refused, CeilingRefusal::Refused(Refusal::Expired { .. })),
            "{refused:?}"
        );

        // A daemon started afterwards, with the clock still wound back, decides from that floor.
        drop(controller);
        let controller = daemon(&temp).await;
        let refused = controller
            .decide_for_device(&expiring, &expiring_record, listing(&temp, now))
            .expect_err("the refusal outlives the daemon that made it");
        assert!(
            matches!(refused, CeilingRefusal::Refused(Refusal::Expired { .. })),
            "{refused:?}"
        );
        drop(controller);
    }

    /// The clock floor this environment maps in this boot, mapped again as a worker maps it.
    fn worker_mapping(temp: &kr_ipc::testing::TempHost) -> kr_ipc::floor::SharedFloor {
        let boot = kr_ipc::identity::boot_identity().expect("a boot identity");
        kr_ipc::floor::SharedFloor::open(
            &temp.environment().utc_floor_file(),
            temp.environment_id(),
            kr_ipc::identity::boot_epoch(&boot).expect("a boot epoch"),
        )
        .expect("the floor is this environment's, for this boot")
    }

    /// Stops `controller` once nothing else holds it, so its environment lock is released.
    pub(in crate::service) async fn stopped(controller: Arc<Controller>) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while Arc::strong_count(&controller) > 1 {
            assert!(
                std::time::Instant::now() < deadline,
                "the stopped daemon is still held"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        drop(controller);
    }

    /// Stops `controller` and starts the next daemon on the same environment, in this boot.
    async fn restarted(
        controller: Arc<Controller>,
        temp: &kr_ipc::testing::TempHost,
    ) -> Arc<Controller> {
        stopped(controller).await;
        daemon_after_its_first_passes(temp).await
    }

    /// The host's floor is one word for the boot. A daemon's floor and a worker's mapping of it
    /// read and raise the same word; a daemon started again in the same boot keeps the file, its
    /// identity and its word, and marks nothing lost; a daemon started in another boot replaces a
    /// file of the earlier one with a new floor that starts at the host's record.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_shared_floor_is_one_word_for_the_boot() {
        let temp = kr_ipc::testing::TempHost::create();
        let controller = daemon(&temp).await;
        let worker = worker_mapping(&temp);
        let identity = worker.identity().expect("a mapped floor has an identity");
        assert_eq!(controller.utc_floor().get(), worker.load());
        let ahead = kr_ipc::now_ms().get() + 60 * 60 * 1000;
        worker.raise(ahead);
        assert_eq!(
            controller.utc_floor().get(),
            ahead,
            "a worker's reading is the daemon's floor at once"
        );
        let boot = controller.boot_epoch;
        assert_eq!(
            controller
                .registry
                .lock()
                .await
                .floors_of_boot(boot)
                .expect("readable"),
            vec![crate::registry::RecordedFloor {
                identity,
                in_force: true
            }]
        );

        // The control: ordinary reopening keeps the floor as it stands.
        let controller = restarted(controller, &temp).await;
        assert!(
            worker.named(),
            "the file was opened as it stands, not replaced"
        );
        assert_eq!(worker_mapping(&temp).identity(), Some(identity));
        assert!(controller.utc_floor().get() >= ahead, "the word is kept");
        assert!(!controller.utc_floor().continuity_lost());
        assert!(
            written_floor(&controller) >= ahead,
            "the start wrote the floor it found down"
        );

        // Another boot: the earlier boot's file is replaced by a floor that starts at the record.
        // On Unix only: on Windows a file cannot be replaced while anything maps it, and in another
        // boot nothing does.
        stopped(controller).await;
        #[cfg(unix)]
        another_boot_replaces_the_floor(&temp, &worker, identity, ahead).await;
    }

    /// Starts a daemon in another boot on `temp`, whose floor `worker` maps as `identity` with its
    /// word at `ahead`: the file is replaced by a floor that starts at the host's record.
    #[cfg(unix)]
    async fn another_boot_replaces_the_floor(
        temp: &kr_ipc::testing::TempHost,
        worker: &kr_ipc::floor::SharedFloor,
        identity: kr_ipc::floor::FloorIdentity,
        ahead: u64,
    ) {
        let later_boot = kr_protocol::identity::BootIdentity {
            source: kr_protocol::identity::BootIdentitySource::MacosBootSessionUuid,
            value: kr_protocol::scalars::Bytes::new(vec![0x5b; 16]),
        };
        let later = daemon_in(temp, later_boot.clone()).await;
        assert!(
            !worker.named(),
            "the earlier boot's file no longer has the name"
        );
        let replaced = kr_ipc::floor::SharedFloor::open(
            &temp.environment().utc_floor_file(),
            temp.environment_id(),
            kr_ipc::identity::boot_epoch(&later_boot).expect("a boot epoch"),
        )
        .expect("the later boot's floor");
        assert_ne!(replaced.identity(), Some(identity));
        assert!(
            replaced.load() >= ahead,
            "a new floor starts at the host's record"
        );
        assert!(replaced.recorded() >= ahead);
        assert!(
            !later.utc_floor().continuity_lost(),
            "a boot's first floor loses nothing"
        );
        drop(later);
    }

    /// A daemon with an expiring grant whose expiry lies an hour ahead, and a worker of the host
    /// whose own wall clock reads past that expiry: the worker publishes its reading in the floor and
    /// refuses a copy of the grant as unrecorded, since nothing written down covers the expiry. That
    /// is the order a lost floor must not undo: the durable floor below the expiry, a worker's
    /// reading past it, and nothing recorded since. Returns the daemon, the expiring grant and one
    /// that never expires, the wall clock reading the daemon decides at, and the expiry.
    async fn a_worker_passed_an_expiry(
        temp: &kr_ipc::testing::TempHost,
    ) -> (
        Arc<Controller>,
        (Grant, GrantRecord),
        (Grant, GrantRecord),
        u64,
        u64,
    ) {
        use kr_worker::action::time::{ManualWallClock, TimeContract, TimeSources, UtcDeadline};

        let controller = daemon_after_its_first_passes(temp).await;
        let revision = controller.policy().authority_revision();
        let now = kr_ipc::now_ms().get();
        let expires = now + 60 * 60 * 1000;
        let expiring = granted(
            GrantExpiry::At {
                expires_at_ms: TimestampMs::new(expires),
            },
            revision,
        );
        let lasting = granted(GrantExpiry::Never, revision);
        controller
            .decide_for_device(&expiring.0, &expiring.1, listing(temp, now))
            .expect("the control: the grant stands at the daemon's own reading");
        assert!(
            written_floor(&controller) < expires,
            "the durable floor is below the expiry"
        );

        let worker = TimeContract::new(
            kr_ipc::identity::boot_identity().expect("a boot identity"),
            "",
            TimeSources {
                wall: Arc::new(ManualWallClock::new(expires + 1_000)),
                ..TimeSources::system().with_floor(Arc::new(worker_mapping(temp)))
            },
        );
        assert_eq!(
            worker.check_utc_deadline(expires),
            UtcDeadline::Unrecorded,
            "the worker refuses the copy and names no expiry"
        );
        assert!(controller.utc_floor().get() > expires);
        assert!(controller.utc_floor().is_owed());
        (controller, expiring, lasting, now, expires)
    }

    /// A floor whose file lost its name in a boot is a lost floor, not a first start. A worker had
    /// published a reading past a grant's expiry in it and refused a copy as unrecorded, and nothing
    /// written down covers that expiry. The next daemon creates a new floor at the durable floor,
    /// below the expiry, and records the boot's clock continuity as lost, so the grant is not decided
    /// again from a floor that lost that reading: every bound that can pass is refused as unproven,
    /// whatever its continuous deadline, until the owner establishes the clock, and no copy under it
    /// is cut. Authority that reads no clock is untouched. A restart in the boot keeps that state, and
    /// a lost floor moved back into place is never adopted.
    ///
    /// Unix only: on Windows every mapping holds the file open without delete sharing, so a floor
    /// loses its name only once every process of the boot has let it go, which one test process
    /// that keeps its daemon's tasks cannot arrange.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_lost_floor_leaves_every_bound_unproven_until_the_owner_establishes_the_clock() {
        let temp = kr_ipc::testing::TempHost::create();
        let (controller, (expiring, expiring_record), (lasting, lasting_record), now, expires) =
            a_worker_passed_an_expiry(&temp).await;

        let path = temp.environment().utc_floor_file();
        let lost = worker_mapping(&temp);
        let kept = temp.environment().runtime_dir().join("kept");
        std::fs::hard_link(&path, &kept).expect("a link elsewhere");
        std::fs::remove_file(&path).expect("the floor's name is removed");
        assert!(!lost.named());

        let controller = restarted(controller, &temp).await;
        assert!(controller.utc_floor().continuity_lost());
        assert_ne!(worker_mapping(&temp).identity(), lost.identity());
        assert!(
            controller.utc_floor().get() < expires,
            "the new floor starts at the durable floor, below the expiry"
        );
        let refused = controller
            .decide_for_device(&expiring, &expiring_record, listing(&temp, now))
            .expect_err("nothing proves the bound, whatever the daemon's clock says");
        assert!(
            matches!(refused, CeilingRefusal::Refused(Refusal::ClockUnproven)),
            "{refused:?}"
        );
        assert_eq!(
            refused.to_protocol_error().code,
            kr_protocol::error::ErrorCode::ClockUntrusted
        );
        controller
            .decide_for_device(&lasting, &lasting_record, listing(&temp, now))
            .expect("a grant that reads no clock is served");

        // A restart in the same boot keeps the state, and so does moving the lost file back.
        let controller = restarted(controller, &temp).await;
        assert!(controller.utc_floor().continuity_lost());
        let current = worker_mapping(&temp).identity();
        stopped(controller).await;
        std::fs::rename(&kept, &path).expect("the lost file is moved back");
        let controller = daemon(&temp).await;
        let adopted = worker_mapping(&temp).identity();
        assert_ne!(adopted, lost.identity(), "a lost floor is never adopted");
        assert_ne!(adopted, current, "it is replaced by a new one");
        assert!(controller.utc_floor().continuity_lost());

        // The owner establishes the clock: the bound is decided again, and a restart in the boot
        // keeps it established.
        crate::service::an_owner_establishes_the_clock::the_owner_establishes(&temp, &controller)
            .await;
        controller
            .decide_for_device(&expiring, &expiring_record, listing(&temp, now))
            .expect("the grant stands once the clock is established");
        let controller = restarted(controller, &temp).await;
        assert!(!controller.utc_floor().continuity_lost());
        controller
            .decide_for_device(&expiring, &expiring_record, listing(&temp, now))
            .expect("and it stays established in this boot");
        drop(controller);
    }

    /// KR-REQ-09.19: what the exemption for the owner's confirmation of the clock covers, and
    /// nothing else. While this boot's clock continuity is lost, a never-expiring personal grant
    /// that holds host management and stands on the clock (a bounded offline validity) is decided
    /// for the four methods that ask for, answer and spend the confirmation of the clock, and is
    /// refused as unproven for every other. The same four methods are refused for a grant that
    /// expires, which cannot be proven in force without the clock, and for an organisation's grant,
    /// which answers to a lease. Once the owner establishes the clock, every method is decided
    /// again.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn only_the_owners_confirmation_of_the_clock_is_decided_while_continuity_is_lost() {
        let temp = kr_ipc::testing::TempHost::create();
        let (_continuous, wall, clocks) = manual_clocks();
        let controller = daemon_on(&temp, clocks).await;
        let now = wall.load(std::sync::atomic::Ordering::SeqCst);
        choose_offline_bound(&controller, now, 86_400_000);
        let revision = controller.policy().authority_revision();
        let (lasting, lasting_record) = granted(GrantExpiry::Never, revision);
        let owner = |grant: Grant, record: GrantRecord| {
            let grant = Grant {
                actions: [ActionRight::SessionView, ActionRight::HostManage]
                    .into_iter()
                    .collect(),
                ..grant
            };
            let record = GrantRecord {
                grant: grant.clone(),
                ..record
            };
            (grant, record)
        };
        let (lasting, lasting_record) = owner(lasting, lasting_record);
        let (expiring, expiring_record) = {
            let (grant, record) = granted(
                GrantExpiry::At {
                    expires_at_ms: TimestampMs::new(now + 3_600_000),
                },
                revision,
            );
            owner(grant, record)
        };
        let (organisational, organisational_record) = {
            let (grant, record) = granted(GrantExpiry::Never, revision);
            let (grant, record) = owner(grant, record);
            let grant = Grant {
                organisation: Nullable::some(kr_protocol::grant::OrganisationRequirement {
                    organisation_id: kr_protocol::ids::OrganisationId::new(kr_ipc::new_uuid()),
                    policy_revision: revision,
                }),
                ..grant
            };
            let record = GrantRecord {
                grant: grant.clone(),
                ..record
            };
            (grant, record)
        };
        let asked = |method: Method| AccessRequest {
            method,
            ..listing(&temp, now)
        };
        let unproven = |decided: std::result::Result<super::DeviceDecision, CeilingRefusal>| {
            matches!(
                decided,
                Err(CeilingRefusal::Refused(Refusal::ClockUnproven))
            )
        };
        let confirmations = [
            Method::OwnerConfirmationRequest,
            Method::OwnerConfirmationPending,
            Method::OwnerConfirmationComplete,
            Method::HostClockEstablish,
        ];

        controller.utc_floor().lose_continuity();
        for method in confirmations {
            let decided = controller
                .decide_for_device(&lasting, &lasting_record, asked(method))
                .unwrap_or_else(|refused| {
                    panic!("{method:?} is decided for the owner device: {refused:?}")
                });
            assert!(
                decided.decided.permitted.confirms_the_clock_only,
                "{method:?} is decided for the confirmation of the clock alone"
            );
            assert!(
                unproven(controller.decide_for_device(&expiring, &expiring_record, asked(method))),
                "{method:?} is refused for a grant that expires"
            );
            assert!(
                unproven(controller.decide_for_device(
                    &organisational,
                    &organisational_record,
                    asked(method)
                )),
                "{method:?} is refused for an organisation's grant"
            );
        }
        assert!(
            unproven(controller.decide_for_device(
                &lasting,
                &lasting_record,
                asked(Method::SessionList)
            )),
            "every other method is refused as unproven"
        );

        controller.utc_floor().establish_continuity();
        let decided = controller
            .decide_for_device(&lasting, &lasting_record, asked(Method::SessionList))
            .expect("once the clock is established every method is decided again");
        assert!(!decided.decided.permitted.confirms_the_clock_only);
        drop(controller);
    }

    /// The control for the lost floor: ordinary reopening. The same worker's reading past the
    /// expiry, the same unrecorded refusal, then a restart that finds the file in place. The new
    /// daemon keeps the word, writes it down as it starts, which covers what the worker owed, and
    /// refuses the grant as expired with its own clock below the expiry: nothing was lost, so
    /// nothing is unproven.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_lapse_a_worker_owed_is_recorded_across_an_ordinary_restart() {
        let temp = kr_ipc::testing::TempHost::create();
        let (controller, (expiring, expiring_record), _, now, expires) =
            a_worker_passed_an_expiry(&temp).await;
        let controller = restarted(controller, &temp).await;
        assert!(!controller.utc_floor().continuity_lost());
        assert!(controller.utc_floor().get() > expires, "the word is kept");
        assert!(
            written_floor(&controller) > expires,
            "the start writes down the floor it found, which covers what the worker owed"
        );
        assert!(!controller.utc_floor().is_owed());
        let refused = controller
            .decide_for_device(&expiring, &expiring_record, listing(&temp, now))
            .expect_err("the worker's reading passed the expiry");
        assert!(
            matches!(refused, CeilingRefusal::Refused(Refusal::Expired { .. })),
            "{refused:?}"
        );
        assert!(
            written_floor(&controller) > expires,
            "the lapse is on record"
        );
        assert!(!controller.utc_floor().is_owed());
        drop(controller);
    }

    /// The daemon's floor keeps its record rule over the shared word. A worker's reading past an
    /// expiry is the daemon's floor, so the daemon refuses the grant whatever its own clock says,
    /// and answers the lapse only once the floor is written down, which it does before its next
    /// decision; a worker's owed lapse is owed here too; the file's record word says what is
    /// written; and a raise that decides no lapse owes and writes nothing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_shared_floor_keeps_the_record_rule_at_the_device_door() {
        let temp = kr_ipc::testing::TempHost::create();
        let controller = daemon_after_its_first_passes(&temp).await;
        let worker = worker_mapping(&temp);
        let revision = controller.policy().authority_revision();
        let now = kr_ipc::now_ms().get();
        let expires = now + 60 * 60 * 1000;
        let expiry = GrantExpiry::At {
            expires_at_ms: TimestampMs::new(expires),
        };
        let (expiring, expiring_record) = granted(expiry, revision);
        let (lasting, lasting_record) = granted(GrantExpiry::Never, revision);

        // The control: a worker's raise that stays below every expiry decides no lapse, owes
        // nothing and writes nothing.
        worker.raise(now + 10 * 60 * 1000);
        controller
            .decide_for_device(&expiring, &expiring_record, listing(&temp, now))
            .expect("the grant stands");
        assert!(!controller.utc_floor().is_owed());
        assert!(written_floor(&controller) < now + 10 * 60 * 1000);

        let registry = refuse_policy_writes(&temp);
        worker.raise(expires + 1);
        assert_eq!(controller.utc_floor().get(), worker.load(), "one floor");
        let refused = controller
            .decide_for_device(&expiring, &expiring_record, listing(&temp, now))
            .expect_err("the worker's reading passed the expiry");
        assert!(
            matches!(
                refused,
                CeilingRefusal::Refused(Refusal::ExpiryUnrecorded { .. })
            ),
            "{refused:?}"
        );
        assert!(written_floor(&controller) < expires);
        let effect = controller
            .sharing()
            .grants()
            .bound_passed(expiry, now)
            .expect_err("an effect under the grant is not decided either");
        assert_eq!(
            effect.to_protocol_error().code,
            kr_protocol::error::ErrorCode::StorageUnavailable
        );

        // A worker that refused a copy on that reading owes it its record.
        worker.owe(worker.load());
        assert!(controller.utc_floor().is_owed());

        // Storage takes the write: the next decision writes the floor before it decides, and the
        // file's record word covers the expiry.
        allow_policy_writes(&registry);
        controller
            .decide_for_device(&lasting, &lasting_record, listing(&temp, now))
            .expect("a grant that does not expire is served");
        assert!(written_floor(&controller) > expires);
        assert!(worker.recorded() > expires);
        assert!(!controller.utc_floor().is_owed());
        let refused = controller
            .decide_for_device(&expiring, &expiring_record, listing(&temp, now))
            .expect_err("the grant stays expired");
        assert!(
            matches!(refused, CeilingRefusal::Refused(Refusal::Expired { .. })),
            "{refused:?}"
        );
        assert_eq!(
            controller.sharing().grants().bound_passed(expiry, now).ok(),
            Some(true)
        );
        assert_eq!(controller.utc_floor().get(), worker.load(), "one floor");
        drop(controller);
    }

    /// The cell of the lease the member device of `grant` holds in `organisation`.
    pub(super) fn member_cell(
        controller: &Controller,
        organisation: &crate::grants::organisation::testing::TestOrganisation,
        grant: &Grant,
    ) -> Arc<crate::grants::policy::BoundCell> {
        let policy = controller.policy();
        let enrolment = policy
            .enrolment(organisation.organisation_id)
            .expect("the host is enrolled");
        let binding = enrolment
            .binding(grant.recipient_device_id)
            .expect("the device is bound");
        Arc::clone(
            enrolment
                .installed(&binding.account_id, &binding.device_key)
                .expect("its lease is installed")
                .cell(),
        )
    }

    /// A lease's snapshot reaches its cell only once the policy holding it is written down: a
    /// renewal whose policy write fails leaves the cell publishing the lease before it, and one
    /// written down publishes itself through the same cell. A withdrawal of the enrolment ends the
    /// snapshot, so a reader holding the cell finds the lease ended without anything else.
    ///
    /// The daemon starts once its first passes are over, so that the sweep and the maintenance pass
    /// it makes as it starts do not read the clock after the fault is in place. A pass that does
    /// fails its write and owes the floor, and the renewal that follows is then refused for the
    /// floor, not installed.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_lease_reaches_its_cell_only_once_its_policy_is_written_down() {
        let temp = kr_ipc::testing::TempHost::create();
        let controller = daemon_after_its_first_passes(&temp).await;
        let now = kr_ipc::now_ms().get();
        let organisation =
            crate::grants::organisation::testing::TestOrganisation::new(0x23, now - 60 * 60 * 1000);
        let (grant, _) = leased_member(&controller, &organisation, now);
        let cell = member_cell(&controller, &organisation, &grant);
        let installed = cell.load();
        assert!(!installed.ended);
        let (account, key) = {
            let policy = controller.policy();
            let binding = policy
                .enrolment(organisation.organisation_id)
                .and_then(|enrolment| enrolment.binding(grant.recipient_device_id).cloned())
                .expect("bound");
            (binding.account_id, binding.device_key)
        };
        let renew = |issued: u64| {
            let lease = organisation.lease(&account, key, issued, &[ActionRight::SessionView]);
            controller.update_policy(|policy| {
                policy.install_lease(crate::grants::organisation::LeasePresentation {
                    lease: &lease,
                    device_id: grant.recipient_device_id,
                    proven_key: &key,
                    reading: Some(super::devices::ObservedUtc {
                        now: TimestampMs::new(issued),
                        behind_ms: 0,
                    }),
                    now: controller.clock.now(),
                    generation: controller.generation(),
                })
            })
        };

        let refusing = refuse_policy_writes(&temp);
        renew(now + 1_000).expect_err("the renewal's policy cannot be written");
        assert_eq!(
            *cell.load(),
            *installed,
            "the cell still publishes the lease before it"
        );
        allow_policy_writes(&refusing);
        renew(now + 2_000)
            .expect("written down")
            .expect("the renewal installs");
        assert!(
            Arc::ptr_eq(&member_cell(&controller, &organisation, &grant), &cell),
            "through the same cell"
        );
        let renewed = cell.load();
        assert_ne!(renewed.version, installed.version);
        assert_eq!(
            renewed.utc_deadline_ms,
            Some(now + 2_000 + kr_protocol::account::MEMBERSHIP_LEASE_MAX_LIFETIME_MS)
        );

        // A reader that decided under the renewal holds the cell; the withdrawal ends it there.
        let held = crate::grants::policy::HeldBound::load(&cell);
        controller
            .update_policy(|policy| policy.withdraw(organisation.organisation_id))
            .expect("the withdrawal is written down");
        assert!(
            cell.load().ended,
            "the withdrawal ended the lease's snapshot"
        );
        assert_eq!(
            held.stands_at(controller.clock.now(), now),
            crate::grants::policy::Stands::EndedOnTheContinuousClock
        );
        drop(controller);
    }

    /// The offline bound's cell states both of its ends: UTC from the synchronisation, and the
    /// continuous clock from the anchor taken for it. A new synchronisation publishes a new
    /// snapshot, and a daemon started again in the boot publishes the bound as its anchor was
    /// reconstructed, never ending later than before.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_offline_cell_states_both_ends_of_the_bound() {
        let temp = kr_ipc::testing::TempHost::create();
        let (_continuous, wall, clocks) = manual_clocks();
        let synchronised = wall.load(std::sync::atomic::Ordering::SeqCst);
        let controller = daemon_on(&temp, clocks.clone()).await;
        let unbounded = controller.policy().offline_cell().load();
        assert!(
            !unbounded.ended
                && unbounded.continuous_deadline.is_none()
                && unbounded.utc_deadline_ms.is_none(),
            "with no bound chosen the cell states no end"
        );

        choose_offline_bound(&controller, synchronised, 60_000);
        let bound = controller.policy().offline_cell().load();
        assert_eq!(
            bound.identity,
            crate::grants::policy::BoundIdentity::Offline {
                synchronised_at_ms: Some(synchronised)
            }
        );
        assert_eq!(bound.utc_deadline_ms, Some(synchronised + 60_001));
        assert!(
            !bound.ended && bound.continuous_deadline.is_some(),
            "anchored"
        );

        choose_offline_bound(&controller, synchronised + 500, 60_000);
        let moved = controller.policy().offline_cell().load();
        assert_ne!(
            moved.version, bound.version,
            "a synchronisation publishes anew"
        );
        assert_eq!(moved.utc_deadline_ms, Some(synchronised + 60_501));

        // A daemon started again in the boot publishes the bound as its anchor stands.
        stopped(controller).await;
        let restarted = started(|| {
            Controller::start_on_clocks(
                setup(
                    &temp,
                    kr_ipc::identity::boot_identity().expect("a boot identity"),
                ),
                clocks.clone(),
            )
        })
        .await;
        let reborn = restarted.policy().offline_cell().load();
        assert_eq!(reborn.utc_deadline_ms, Some(synchronised + 60_501));
        assert!(!reborn.ended);
        assert!(
            reborn
                .continuous_deadline
                .is_some_and(|until| until <= moved.continuous_deadline.expect("anchored")),
            "the reconstruction ends no later than the anchor it replaced"
        );
        drop(restarted);
    }

    /// A synchronisation made while the offline bound holds continues its run in the cell, so a
    /// response decided before it may be written after it; one made after the bound lapsed starts
    /// a new run, so nothing decided before the lapse is written after it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_offline_cell_continues_its_run_only_while_the_bound_holds() {
        let temp = kr_ipc::testing::TempHost::create();
        let (continuous, wall, clocks) = manual_clocks();
        let synchronised = wall.load(std::sync::atomic::Ordering::SeqCst);
        let controller = daemon_on(&temp, clocks).await;
        choose_offline_bound(&controller, synchronised, 60_000);
        let first = controller.policy().offline_cell().load();

        // Synchronised again while the bound holds.
        continuous.advance(std::time::Duration::from_secs(10));
        choose_offline_bound(&controller, synchronised + 10_000, 60_000);
        let renewed = controller.policy().offline_cell().load();
        assert_ne!(renewed.version, first.version);
        assert_eq!(renewed.lineage, first.lineage, "the run continues");

        // Synchronised again only after the bound ran out on the continuous clock.
        continuous.advance(std::time::Duration::from_secs(120));
        choose_offline_bound(&controller, synchronised + 130_000, 60_000);
        let after = controller.policy().offline_cell().load();
        assert_ne!(after.lineage, renewed.lineage, "a new run starts");
        drop(controller);
    }

    /// Presents a lease granting at most `rights` for the member device of `grant` in
    /// `organisation`, issued at `issued_ms` and read at the same moment, and writes the policy
    /// holding it down.
    pub(super) fn renew_member(
        controller: &Controller,
        organisation: &crate::grants::organisation::testing::TestOrganisation,
        grant: &Grant,
        issued_ms: u64,
        rights: &[ActionRight],
    ) -> crate::error::Result<
        std::result::Result<
            crate::grants::organisation::LeaseInstalled,
            crate::grants::LeaseRefused,
        >,
    > {
        let binding = controller
            .policy()
            .enrolment(organisation.organisation_id)
            .and_then(|enrolment| enrolment.binding(grant.recipient_device_id).cloned())
            .expect("the device is bound");
        let lease = organisation.lease(&binding.account_id, binding.device_key, issued_ms, rights);
        controller.update_policy(|policy| {
            policy.install_lease(crate::grants::organisation::LeasePresentation {
                lease: &lease,
                device_id: grant.recipient_device_id,
                proven_key: &binding.device_key,
                reading: Some(super::devices::ObservedUtc {
                    now: TimestampMs::new(issued_ms),
                    behind_ms: 0,
                }),
                now: controller.clock.now(),
                generation: controller.generation(),
            })
        })
    }

    /// Enrols `controller` in `organisation` at `now` and installs a lease issued then for a member
    /// on a device of its own, which binds it. Returns that device's organisation grant.
    pub(super) fn leased_member(
        controller: &Controller,
        organisation: &crate::grants::organisation::testing::TestOrganisation,
        now: u64,
    ) -> (Grant, GrantRecord) {
        let reading = super::devices::ObservedUtc {
            now: TimestampMs::new(now),
            behind_ms: 0,
        };
        let revision = controller.policy().authority_revision();
        controller
            .update_policy(|policy| {
                let verified = policy
                    .verify_enrolment(&organisation.authority(now), Some(&reading))
                    .expect("the chain verifies");
                let revision = policy.authority_revision();
                policy.enrol(verified, revision).expect("the host enrols");
            })
            .expect("the enrolment is written down");
        let (grant, record) = granted(GrantExpiry::Never, revision);
        let grant = Grant {
            organisation: Nullable::some(kr_protocol::grant::OrganisationRequirement {
                organisation_id: organisation.organisation_id,
                policy_revision: revision,
            }),
            ..grant
        };
        let record = GrantRecord {
            grant: grant.clone(),
            ..record
        };
        let key = kr_crypto::keys::AuthorisationKeyPair::generate().expect("a device key");
        let account = kr_protocol::ids::AccountId::new("ada").expect("an account");
        let lease = organisation.lease(&account, *key.public(), now, &[ActionRight::SessionView]);
        controller
            .update_policy(|policy| {
                policy.install_lease(crate::grants::organisation::LeasePresentation {
                    lease: &lease,
                    device_id: grant.recipient_device_id,
                    proven_key: key.public(),
                    reading: Some(reading),
                    now: controller.clock.now(),
                    generation: controller.generation(),
                })
            })
            .expect("the lease is written down")
            .expect("the lease installs and binds the device");
        (grant, record)
    }

    /// A lease that lapsed by the wall clock is a refusal the clock decided, as a grant's expiry
    /// is: while the floor it was found on cannot be written, a paired device is told the floor is
    /// unrecorded rather than that the lease expired, which a clock wound back before the next
    /// start could reverse. Once the floor is on disk, the lapse is answered.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_lapsed_lease_is_answered_only_once_its_floor_is_written() {
        let temp = kr_ipc::testing::TempHost::create();
        let controller = daemon(&temp).await;
        let now = kr_ipc::now_ms().get();
        let organisation =
            crate::grants::organisation::testing::TestOrganisation::new(0x21, now - 60 * 60 * 1000);
        let (grant, record) = leased_member(&controller, &organisation, now);
        let (lasting, lasting_record) =
            granted(GrantExpiry::Never, controller.policy().authority_revision());
        controller
            .decide_for_device(&grant, &record, listing(&temp, now))
            .expect("the lease answers");

        let lapsed_at = now + crate::grants::HostPolicy::maximum_lease_lifetime_ms();
        let registry = refuse_policy_writes(&temp);
        let refused = controller
            .decide_for_device(&grant, &record, listing(&temp, lapsed_at))
            .expect_err("the lease has lapsed by this reading");
        assert!(
            matches!(refused, CeilingRefusal::Refused(Refusal::FloorUnrecorded)),
            "the lapse is not answered while its floor is not on disk: {refused:?}"
        );
        assert!(written_floor(&controller) < lapsed_at, "the write failed");

        // The control: once storage takes the floor, the lapse is answered.
        allow_policy_writes(&registry);
        controller
            .decide_for_device(&lasting, &lasting_record, listing(&temp, now))
            .expect("a grant that does not expire is served");
        assert!(written_floor(&controller) >= lapsed_at);
        let refused = controller
            .decide_for_device(&grant, &record, listing(&temp, now))
            .expect_err("the lease stays lapsed");
        assert!(
            matches!(
                refused,
                CeilingRefusal::Refused(Refusal::MembershipUnusable {
                    refusal: kr_protocol::sharing::MembershipRefusal::LeaseExpired
                })
            ),
            "{refused:?}"
        );
        drop(controller);
    }

    /// The same for a workflow's dispatch under a member device's organisation grant: while the
    /// floor a lapsed lease was found on cannot be written, authority is unavailable, and once it
    /// is written the lapse is answered.
    ///
    /// The daemon starts once its first passes are over, so that the sweep and the maintenance pass
    /// it makes as it starts do not read the clock after the fault is in place. A pass that does
    /// fails its write and owes a floor below the lapse, and the floor written once storage takes
    /// it then leaves the lease standing at the control's reading.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_workflow_under_a_lapsed_lease_is_answered_only_once_its_floor_is_written() {
        let temp = kr_ipc::testing::TempHost::create();
        let controller = daemon_after_its_first_passes(&temp).await;
        let now = kr_ipc::now_ms().get();
        let organisation =
            crate::grants::organisation::testing::TestOrganisation::new(0x22, now - 60 * 60 * 1000);
        let (_, record) = leased_member(&controller, &organisation, now);
        controller
            .decide_for_workflow(
                &record,
                ActorIngress::PairedDevice,
                now,
                controller.clock.now(),
            )
            .expect("the lease answers");

        let lapsed_at = now + crate::grants::HostPolicy::maximum_lease_lifetime_ms();
        let registry = refuse_policy_writes(&temp);
        let refused = controller
            .decide_for_workflow(
                &record,
                ActorIngress::PairedDevice,
                lapsed_at,
                controller.clock.now(),
            )
            .expect_err("the lease has lapsed by this reading");
        assert!(
            matches!(
                refused,
                kr_automation::AutomationError::AuthorityUnavailable(_)
            ),
            "the lapse is not answered while its floor is not on disk: {refused:?}"
        );

        // The control: once storage takes the floor, the lapse is answered.
        allow_policy_writes(&registry);
        let refused = controller
            .decide_for_workflow(
                &record,
                ActorIngress::PairedDevice,
                now,
                controller.clock.now(),
            )
            .expect_err("the lease stays lapsed");
        assert!(
            matches!(refused, kr_automation::AutomationError::PermissionDenied(_)),
            "{refused:?}"
        );
        drop(controller);
    }

    /// A lapsed offline bound is decided on the clock floor as well, and has no expiry record of
    /// its own: the floor is all that keeps it lapsed across a restart. With no decision after the
    /// failed write, the network's record task writes the floor once storage takes it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_lapsed_offline_bound_whose_floor_write_failed_is_written_by_the_record_task() {
        let temp = kr_ipc::testing::TempHost::create();
        let controller = daemon(&temp).await;
        let revision = controller.policy().authority_revision();
        let now = kr_ipc::now_ms().get();
        let hour = 60 * 60 * 1000;
        controller
            .update_policy(|policy| {
                policy.set_offline_validity(Some(kr_protocol::sharing::OfflineValidityPolicy {
                    maximum_offline_ms: kr_protocol::scalars::DurationMs::new(hour),
                    last_synchronised_at_ms: Nullable::some(TimestampMs::new(now)),
                }));
            })
            .expect("the owner chooses an offline bound of an hour");
        let (lasting, lasting_record) = granted(GrantExpiry::Never, revision);
        controller
            .decide_for_device(&lasting, &lasting_record, listing(&temp, now))
            .expect("inside the bound");

        let registry = refuse_policy_writes(&temp);
        let refused = controller
            .decide_for_device(&lasting, &lasting_record, listing(&temp, now + 2 * hour))
            .expect_err("the wall clock steps past the bound");
        assert!(
            matches!(refused, CeilingRefusal::Refused(Refusal::FloorUnrecorded)),
            "the lapse is not answered while its floor is not on disk: {refused:?}"
        );
        assert!(written_floor(&controller) < now + hour, "the write failed");

        // Storage recovers and nothing asks for a decision. The record task's own pass writes the
        // floor the refusal stood on.
        allow_policy_writes(&registry);
        controller.settle_floor();
        assert!(
            written_floor(&controller) >= now + 2 * hour,
            "the floor the refusal stood on is written down"
        );

        drop(controller);
        let controller = daemon(&temp).await;
        let refused = controller
            .decide_for_device(&lasting, &lasting_record, listing(&temp, now))
            .expect_err("a clock wound back before the restart does not bring the bound back");
        assert!(
            matches!(
                refused,
                CeilingRefusal::Refused(Refusal::OfflineValidityLapsed { .. })
            ),
            "{refused:?}"
        );
        drop(controller);
    }

    /// KR-REQ-26.16: a spoken action's read of a device's grant states a lapse the clock decided
    /// only once the floor it stands on is on disk, as a typed request's decision does. Until then
    /// the host cannot say the bound lapsed, because a restart with the clock set back could decide
    /// the other way; once the floor is written the lapse is stated.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_lapse_is_not_stated_to_a_spoken_action_before_its_floor_is_on_disk() {
        let temp = kr_ipc::testing::TempHost::create();
        let (continuous, wall, clocks) = manual_clocks();
        let controller = daemon_on(&temp, clocks).await;
        let revision = controller.policy().authority_revision();
        let synchronised = wall.load(std::sync::atomic::Ordering::SeqCst);
        let hour = 60 * 60 * 1000;
        choose_offline_bound(&controller, synchronised, hour);
        let (lasting, _) = granted(GrantExpiry::Never, revision);
        controller
            .as_this_host_lets_it_be_used(lasting.clone())
            .expect("inside the bound");

        let registry = refuse_policy_writes(&temp);
        continuous.advance(std::time::Duration::from_millis(2 * hour));
        wall.store(synchronised + 2 * hour, std::sync::atomic::Ordering::SeqCst);
        let refused = controller
            .as_this_host_lets_it_be_used(lasting.clone())
            .expect_err("the bound has run out");
        assert!(
            matches!(refused, Refusal::FloorUnrecorded),
            "the lapse is not stated while its floor is not on disk: {refused:?}"
        );

        allow_policy_writes(&registry);
        let refused = controller
            .as_this_host_lets_it_be_used(lasting)
            .expect_err("the bound has run out");
        assert!(
            matches!(refused, Refusal::OfflineValidityLapsed { .. }),
            "{refused:?}"
        );
        drop(controller);
    }

    /// KR-REQ-26.16 and 09.16: a spoken action's read of a grant that stands on the clock is refused
    /// while this boot's clock continuity is lost, and while the floor it would stand on is owed its
    /// record and cannot be written, as a typed request's decision is. A grant that reads no clock is
    /// read all the same.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_grant_that_stands_on_the_clock_is_not_read_while_the_clock_is_in_doubt() {
        let temp = kr_ipc::testing::TempHost::create();
        let (_continuous, wall, clocks) = manual_clocks();
        let controller = daemon_on(&temp, clocks).await;
        let revision = controller.policy().authority_revision();
        let now = wall.load(std::sync::atomic::Ordering::SeqCst);
        let (lasting, _) = granted(GrantExpiry::Never, revision);
        let (ending, _) = granted(
            GrantExpiry::At {
                expires_at_ms: TimestampMs::new(now + 3_600_000),
            },
            revision,
        );
        controller
            .as_this_host_lets_it_be_used(ending.clone())
            .expect("the clock is proven");

        // The floor is owed its record at a reading the wall clock has reached, and storage takes
        // none.
        let registry = refuse_policy_writes(&temp);
        controller
            .policy
            .lock()
            .expect("the policy")
            .utc_floor()
            .owe(now + 1);
        wall.store(now + 2, std::sync::atomic::Ordering::SeqCst);
        let refused = controller
            .as_this_host_lets_it_be_used(ending.clone())
            .expect_err("the floor it stands on is not on disk");
        assert!(matches!(refused, Refusal::FloorUnrecorded), "{refused:?}");
        controller
            .as_this_host_lets_it_be_used(lasting.clone())
            .expect("a grant that reads no clock does not wait for it");
        allow_policy_writes(&registry);
        controller
            .as_this_host_lets_it_be_used(ending.clone())
            .expect("the floor is written once storage takes it");

        // The clock's continuity is lost.
        controller
            .policy
            .lock()
            .expect("the policy")
            .utc_floor()
            .lose_continuity();
        let refused = controller
            .as_this_host_lets_it_be_used(ending)
            .expect_err("the clock is not proven");
        assert!(matches!(refused, Refusal::ClockUnproven), "{refused:?}");
        controller
            .as_this_host_lets_it_be_used(lasting)
            .expect("a grant that reads no clock does not wait for it");
        drop(controller);
    }

    /// KR-REQ-10.44, KR-REQ-24.15: the offline bound is optional, and once chosen it runs out on
    /// the continuous clock it was anchored on. With no bound chosen a device's request is decided
    /// with no offline bound; a decision taken after the wall clock was wound back reads UTC
    /// inside the chosen bound again, and is refused all the same; a synchronisation of the
    /// authority feed anchors the bound afresh. On clocks the test moves by hand, so no step
    /// depends on how much real time passes between two others.
    ///
    /// It shows the revalidation after a wake: the continuous clock counts a gap in which nothing
    /// ran, and the first decision after it is refused whatever the wall clock then reads.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_offline_bound_runs_out_on_the_clock_it_was_anchored_on() {
        let temp = kr_ipc::testing::TempHost::create();
        let (continuous, wall, clocks) = manual_clocks();
        let synchronised = wall.load(std::sync::atomic::Ordering::SeqCst);
        let controller = daemon_on_clocks_to_move(&temp, clocks).await;
        let revision = controller.policy().authority_revision();
        let (lasting, lasting_record) = granted(GrantExpiry::Never, revision);
        // The bound is the owner's option: until one is chosen the grant is decided with none, and
        // nothing waits on the authority feed.
        let unbounded = controller
            .decide_for_device(&lasting, &lasting_record, listing(&temp, synchronised))
            .expect("with no bound chosen");
        assert!(
            unbounded.decided.permitted.offline.is_none(),
            "with no bound chosen the decision carries none"
        );
        choose_offline_bound(&controller, synchronised, 200);
        let decision = controller
            .decide_for_device(&lasting, &lasting_record, listing(&temp, synchronised))
            .expect("inside the bound");
        assert!(
            decision
                .decided
                .permitted
                .offline
                .as_ref()
                .and_then(crate::grants::policy::HeldBound::continuous_deadline)
                .is_some(),
            "and the bound is anchored"
        );

        // The continuous clock passes the bound, and the wall clock is wound back five seconds.
        // With the floor this host holds, UTC is still inside the bound.
        continuous.advance(std::time::Duration::from_millis(300));
        wall.store(synchronised - 5_000, std::sync::atomic::Ordering::SeqCst);
        offline_lapsed(
            controller.decide_for_device(
                &lasting,
                &lasting_record,
                listing(&temp, synchronised - 5_000),
            ),
            "the bound ran out on the continuous clock",
        );

        // The control: a later reading alone anchors nothing, so the bound stays run out.
        let again = synchronised + 1_000;
        wall.store(again, std::sync::atomic::Ordering::SeqCst);
        offline_lapsed(
            controller.decide_for_device(&lasting, &lasting_record, listing(&temp, again)),
            "nothing anchored the bound afresh",
        );
        controller
            .update_policy(|policy| policy.note_feed_synchronised(again))
            .expect("the authority feed synchronises");
        controller
            .decide_for_device(&lasting, &lasting_record, listing(&temp, again))
            .expect("a synchronisation anchors the bound afresh");
        drop(controller);
    }

    /// The owner chooses an offline bound measured from `synchronised`, lasting `maximum_ms`.
    fn choose_offline_bound(controller: &Controller, synchronised: u64, maximum_ms: u64) {
        controller
            .update_policy(|policy| {
                policy.set_offline_validity(Some(kr_protocol::sharing::OfflineValidityPolicy {
                    maximum_offline_ms: kr_protocol::scalars::DurationMs::new(maximum_ms),
                    last_synchronised_at_ms: Nullable::some(TimestampMs::new(synchronised)),
                }));
            })
            .expect("the owner's choice is recorded");
    }

    /// Asserts that a decision was refused because the offline bound ran out.
    fn offline_lapsed(
        decided: std::result::Result<super::DeviceDecision, CeilingRefusal>,
        why: &str,
    ) {
        let refused = decided.expect_err(why);
        assert!(
            matches!(
                refused,
                CeilingRefusal::Refused(Refusal::OfflineValidityLapsed { .. })
            ),
            "{why}: {refused:?}"
        );
    }

    /// Makes every write of the offline bound's records fail from here, as a full disk would.
    fn refuse_offline_time_writes(temp: &kr_ipc::testing::TempHost) -> rusqlite::Connection {
        let registry = rusqlite::Connection::open(temp.environment().registry_database())
            .expect("opens the registry");
        registry
            .busy_timeout(std::time::Duration::from_secs(5))
            .expect("waits for the daemon's writes");
        registry
            .execute_batch(
                "CREATE TRIGGER refuse_offline_insert BEFORE INSERT ON network_offline_anchors
                 BEGIN SELECT RAISE(ABORT, 'no room'); END;
                 CREATE TRIGGER refuse_offline_update BEFORE UPDATE ON network_offline_anchors
                 BEGIN SELECT RAISE(ABORT, 'no room'); END;",
            )
            .expect("the fault is in place");
        registry
    }

    /// Lets the offline bound's records be written again.
    fn allow_offline_time_writes(registry: &rusqlite::Connection) {
        registry
            .execute_batch(
                "DROP TRIGGER refuse_offline_insert; DROP TRIGGER refuse_offline_update;",
            )
            .expect("the fault is cleared");
    }

    /// The time this environment has recorded the offline bound measured from `synchronised` as
    /// having spent.
    fn recorded_offline_time(controller: &Controller, synchronised: u64) -> u64 {
        controller
            .devices()
            .offline_anchor_for(synchronised, &controller.boot_identity)
            .expect("reads the record")
            .expect("the bound's time is recorded")
            .0
            .elapsed_ms
    }

    /// The offline bound runs from the moment the owner chose it, not from the first request a
    /// device makes under it. A bound that ran out while nothing asked is out when a device first
    /// asks, although the request's reading of the wall clock is the synchronisation itself. The
    /// lapse the continuous clock found is no reading of UTC, so the floor stays where the
    /// readings left it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_offline_bound_runs_from_when_it_was_chosen_and_not_from_its_first_use() {
        let temp = kr_ipc::testing::TempHost::create();
        // On clocks the test moves by hand: the continuous clock passes the bound while the wall
        // clock stands still, so any moment the floor held past it would be one the continuous
        // clock implied.
        let (continuous, wall, clocks) = manual_clocks();
        let controller = daemon_on_clocks_to_move(&temp, clocks).await;
        let revision = controller.policy().authority_revision();
        let synchronised = wall.load(std::sync::atomic::Ordering::SeqCst);
        choose_offline_bound(&controller, synchronised, 200);
        let (lasting, lasting_record) = granted(GrantExpiry::Never, revision);
        let floor = controller.policy().utc_floor_ms();

        continuous.advance(std::time::Duration::from_millis(300));
        offline_lapsed(
            controller.decide_for_device(&lasting, &lasting_record, listing(&temp, synchronised)),
            "the bound ran out while nothing asked",
        );
        assert_eq!(
            controller.policy().utc_floor_ms(),
            floor,
            "the floor holds no moment the continuous clock implied"
        );
        drop(controller);
    }

    /// Through the daemon: a shorter maximum, chosen after the request's reading was wound back,
    /// is refused once the time spent since the bound was chosen passes it. That the time spent is
    /// kept across the change, rather than read again from a wall clock wound back, is shown with
    /// clocks driven by hand in `a_shorter_maximum_is_measured_against_the_time_already_spent`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_shorter_offline_bound_after_a_rollback_never_ends_later() {
        let temp = kr_ipc::testing::TempHost::create();
        let (continuous, wall, clocks) = manual_clocks();
        let controller = daemon_on_clocks_to_move(&temp, clocks).await;
        let revision = controller.policy().authority_revision();
        let synchronised = wall.load(std::sync::atomic::Ordering::SeqCst);
        choose_offline_bound(&controller, synchronised, 400);
        let (lasting, lasting_record) = granted(GrantExpiry::Never, revision);
        controller
            .decide_for_device(&lasting, &lasting_record, listing(&temp, synchronised))
            .expect("inside the bound");

        continuous.advance(std::time::Duration::from_millis(300));
        // The request's reading is wound back two hundred milliseconds, and the owner shortens the
        // bound to a quarter of a second without a synchronisation. Three hundred milliseconds
        // have passed, which is more than the shorter bound allows.
        choose_offline_bound(&controller, synchronised, 250);
        offline_lapsed(
            controller.decide_for_device(
                &lasting,
                &lasting_record,
                listing(&temp, synchronised + 100),
            ),
            "the shorter bound ran out with the time already spent",
        );
        drop(controller);
    }

    /// KR-REQ-24.15: a lapse the continuous clock found is written down as the time the bound has
    /// spent, and a write of it that failed is written once storage takes it, so a daemon started
    /// afterwards with the request's reading still wound back refuses. The floor is not raised for
    /// it: the lapse is not a reading of UTC.
    ///
    /// It shows that a lapse only the continuous clock found is on record before the daemon stops,
    /// and that the daemon started again refuses; its own UTC may refuse it without the record.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_offline_lapse_the_continuous_clock_found_is_written_down_once_storage_takes_it() {
        let temp = kr_ipc::testing::TempHost::create();
        let (continuous, wall, clocks) = manual_clocks();
        let controller = daemon_on_clocks_to_move(&temp, clocks).await;
        let revision = controller.policy().authority_revision();
        let synchronised = wall.load(std::sync::atomic::Ordering::SeqCst);
        choose_offline_bound(&controller, synchronised, 200);
        let (lasting, lasting_record) = granted(GrantExpiry::Never, revision);
        controller
            .decide_for_device(&lasting, &lasting_record, listing(&temp, synchronised))
            .expect("inside the bound");

        continuous.advance(std::time::Duration::from_millis(300));
        let registry = refuse_offline_time_writes(&temp);
        let floor = controller.policy().utc_floor_ms();
        offline_lapsed(
            controller.decide_for_device(
                &lasting,
                &lasting_record,
                listing(&temp, synchronised - 5_000),
            ),
            "the bound ran out on the continuous clock",
        );
        assert!(
            recorded_offline_time(&controller, synchronised) < 200,
            "the write failed"
        );
        assert_eq!(
            controller.policy().utc_floor_ms(),
            floor,
            "the floor holds no moment the lapse implied"
        );

        allow_offline_time_writes(&registry);
        controller.settle_floor();
        assert!(
            recorded_offline_time(&controller, synchronised) > 200,
            "the time spent is written down once storage takes it"
        );

        // A daemon on the machine's own clocks reads the time spent from the record.
        stopped(controller).await;
        let controller = daemon(&temp).await;
        offline_lapsed(
            controller.decide_for_device(
                &lasting,
                &lasting_record,
                listing(&temp, synchronised - 5_000),
            ),
            "a restart with the request's reading still wound back does not bring the bound back",
        );
        drop(controller);
    }

    /// KR-REQ-10.44, KR-REQ-24.15: through the daemon, a bound that ran out while the daemon was
    /// down is refused after a restart, with the request's wall clock read at the synchronisation
    /// itself. The restart takes the time spent from the record and from UTC. The recorded anchor
    /// and the boot clock's advance suffice without the wall clock (stored elapsed term zero), see
    /// `a_restart_in_the_same_boot_adds_the_time_since_the_record`.
    ///
    /// It shows the revalidation after a restart: a bound that ran out while the daemon was down
    /// is not revived by the daemon starting again.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_offline_bound_that_ran_out_while_the_daemon_was_down_is_refused_after_a_restart() {
        let temp = kr_ipc::testing::TempHost::create();
        let controller = daemon(&temp).await;
        let revision = controller.policy().authority_revision();
        let synchronised = kr_ipc::now_ms().get();
        choose_offline_bound(&controller, synchronised, 200);
        let (lasting, lasting_record) = granted(GrantExpiry::Never, revision);

        drop(controller);
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        let controller = daemon(&temp).await;
        offline_lapsed(
            controller.decide_for_device(&lasting, &lasting_record, listing(&temp, synchronised)),
            "the bound ran out while the daemon was down",
        );
        drop(controller);
    }

    /// The network's record task writes down the time the offline bound has spent, whether or not
    /// anything asked, so a reboot loses only the time since the last write; it raises no floor.
    ///
    /// On clocks the test moves by hand: the continuous clock passes the time to be written down
    /// while the wall clock stands still, so a reading of the wall clock that anything else in the
    /// daemon takes meanwhile reads what it read before, and cannot have raised the floor.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_record_task_writes_down_the_time_an_offline_bound_has_spent() {
        let temp = kr_ipc::testing::TempHost::create();
        let (continuous, wall, clocks) = manual_clocks();
        let controller = daemon_on_clocks_to_move(&temp, clocks).await;
        let synchronised = wall.load(std::sync::atomic::Ordering::SeqCst);
        choose_offline_bound(&controller, synchronised, 200);
        let floor = controller.policy().utc_floor_ms();

        continuous.advance(std::time::Duration::from_millis(300));
        controller.keep_offline_time();
        assert!(
            recorded_offline_time(&controller, synchronised) >= 300,
            "the time spent is written down"
        );
        assert_eq!(
            controller.policy().utc_floor_ms(),
            floor,
            "and no floor is raised for it"
        );
        drop(controller);
    }

    /// KR-REQ-24.15: push holds a rule's grant to the offline bound as a device's request is held,
    /// and writes down what it finds the same way. With the wall clock still inside the bound, a
    /// rule admits nothing once the bound has run out on the continuous clock; the time the bound
    /// spent is written down at the refusal, and a write of it that failed stays owed until
    /// storage takes it. An anchor taken in another boot, where the wall clock and the floor read
    /// the synchronisation itself, takes the bound's time from that record and finds it run out.
    /// The control: inside the bound, the rule admits its recipient.
    ///
    /// It shows the revalidation after a wake, for push's rule: the first reading after the gap
    /// admits nothing. It shows the revalidation after a reboot as far as the anchor a new boot
    /// takes: that anchor is built by hand from the daemon's record, so no second daemon starts.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn push_writes_down_the_time_an_offline_bound_spent_when_it_finds_it_run_out() {
        let temp = kr_ipc::testing::TempHost::create();
        let (continuous, wall, clocks) = manual_clocks();
        let controller = daemon_on_clocks_to_move(&temp, clocks).await;
        let revision = controller.policy().authority_revision();
        let synchronised = wall.load(std::sync::atomic::Ordering::SeqCst);
        choose_offline_bound(&controller, synchronised, 200);
        let (grant, record) = granted(GrantExpiry::Never, revision);
        controller
            .sharing()
            .grants()
            .issue(&record, || Ok(()))
            .expect("the grant is written");
        // Push's own reading of this daemon's grants, under its policy and on its clocks.
        let recipients = crate::push::authority::GrantedRecipients::new(
            Arc::clone(controller.sharing()),
            Arc::clone(&controller.policy),
            temp.environment_id(),
            Arc::clone(controller.lifetimes()),
        );
        let rule = kr_delivery::destination::DeliveryRule {
            name: "on a failed command".to_owned(),
            grant_id: Some(grant.grant_id),
        };
        assert!(
            kr_delivery::producer::RecipientAuthority::scope_for(&recipients, &rule).is_some(),
            "inside the bound"
        );

        // The continuous clock passes the bound while the wall clock stays at the synchronisation,
        // and the record cannot be written.
        continuous.advance(std::time::Duration::from_millis(300));
        let registry = refuse_offline_time_writes(&temp);
        assert!(
            kr_delivery::producer::RecipientAuthority::scope_for(&recipients, &rule).is_none(),
            "the bound ran out on the continuous clock"
        );
        assert!(
            recorded_offline_time(&controller, synchronised) < 200,
            "the write failed"
        );
        allow_offline_time_writes(&registry);
        controller.settle_floor();
        assert!(
            recorded_offline_time(&controller, synchronised) > 200,
            "the time spent is written down once storage takes it"
        );

        // With storage whole, the refusal itself writes the time down.
        continuous.advance(std::time::Duration::from_millis(200));
        assert!(
            kr_delivery::producer::RecipientAuthority::scope_for(&recipients, &rule).is_none(),
            "the bound is still run out"
        );
        assert!(
            recorded_offline_time(&controller, synchronised) >= 500,
            "the time spent is written down at the refusal"
        );

        // Another boot: its boot clock starts again, and its wall clock and floor read the
        // synchronisation. The anchor it takes when it starts is the time on record, so the bound
        // its offline cell states has already run out.
        let rebooted = ByHand {
            clock: kr_transport::clock::ManualClock::new(),
            boot_clock: kr_ipc::clock::ManualSharedClock::new(),
            wall_ms: std::sync::atomic::AtomicU64::new(synchronised),
            paused_while_reading: std::time::Duration::ZERO,
            boot: kr_protocol::identity::BootIdentity {
                value: kr_protocol::scalars::Bytes::new(vec![0x5a; 16]),
                ..controller.boot_identity.clone()
            },
            devices: Arc::clone(controller.devices()),
            floor: crate::grants::policy::UtcFloor::at(synchronised),
        };
        let restored = rebooted.anchor(&offline_bound(synchronised, 200), None);
        assert!(
            rebooted.run_out(&restored, 200),
            "the time recorded at the refusal still counts in another boot"
        );
        drop(recipients);
        drop(controller);
    }

    /// The clocks and the record an offline anchor is taken from, every one driven by hand.
    struct ByHand {
        clock: kr_transport::clock::ManualClock,
        boot_clock: kr_ipc::clock::ManualSharedClock,
        wall_ms: std::sync::atomic::AtomicU64,
        /// Continuous time that passes while the wall clock is read, as a machine asleep between
        /// two readings would have it.
        paused_while_reading: std::time::Duration,
        boot: kr_protocol::identity::BootIdentity,
        devices: Arc<super::DeviceDirectory>,
        floor: crate::grants::policy::UtcFloor,
    }

    impl ByHand {
        /// A host in this boot whose wall clock reads `wall_ms` and whose floor is there too.
        fn at(wall_ms: u64) -> Self {
            Self {
                clock: kr_transport::clock::ManualClock::new(),
                boot_clock: kr_ipc::clock::ManualSharedClock::new(),
                wall_ms: std::sync::atomic::AtomicU64::new(wall_ms),
                paused_while_reading: std::time::Duration::ZERO,
                boot: kr_ipc::identity::boot_identity().expect("a boot identity"),
                devices: Arc::new(super::DeviceDirectory::in_memory().expect("a directory")),
                floor: crate::grants::policy::UtcFloor::at(wall_ms),
            }
        }

        /// The same host started again in the same boot, with a continuous clock of its own and a
        /// floor read back at `floor_ms`, keeping its boot clock and its record.
        fn restarted(&self, wall_ms: u64, floor_ms: u64) -> Self {
            Self {
                clock: kr_transport::clock::ManualClock::new(),
                boot_clock: self.boot_clock.clone(),
                wall_ms: std::sync::atomic::AtomicU64::new(wall_ms),
                paused_while_reading: std::time::Duration::ZERO,
                boot: self.boot.clone(),
                devices: Arc::clone(&self.devices),
                floor: crate::grants::policy::UtcFloor::at(floor_ms),
            }
        }

        /// The same host started in a new boot, whose boot clock starts again, keeping its record.
        fn rebooted(&self, wall_ms: u64, floor_ms: u64) -> Self {
            Self {
                boot_clock: kr_ipc::clock::ManualSharedClock::new(),
                boot: kr_protocol::identity::BootIdentity {
                    value: kr_protocol::scalars::Bytes::new(vec![0x5a; 16]),
                    ..self.boot.clone()
                },
                ..self.restarted(wall_ms, floor_ms)
            }
        }

        fn with_sources<T>(&self, body: impl FnOnce(&super::AnchorSources<'_>) -> T) -> T {
            let wall = || {
                self.clock.advance(self.paused_while_reading);
                self.boot_clock.advance(self.paused_while_reading);
                self.wall_ms.load(std::sync::atomic::Ordering::SeqCst)
            };
            body(&super::AnchorSources {
                clock: &self.clock,
                boot_clock: &self.boot_clock,
                wall_clock: &wall,
                boot: &self.boot,
                devices: &self.devices,
                floor: &self.floor,
            })
        }

        fn anchor(
            &self,
            offline: &kr_protocol::sharing::OfflineValidityPolicy,
            held: Option<super::OfflineAnchor>,
        ) -> super::OfflineAnchor {
            self.with_sources(|sources| super::offline_anchor(Some(offline), held, sources))
                .expect("the anchor is taken")
                .expect("a bound that has synchronised is anchored")
        }

        fn advance(&self, milliseconds: u64) {
            let elapsed = std::time::Duration::from_millis(milliseconds);
            self.clock.advance(elapsed);
            self.boot_clock.advance(elapsed);
        }

        /// Whether a bound of `maximum_ms` measured with `anchor` has run out now.
        fn run_out(&self, anchor: &super::OfflineAnchor, maximum_ms: u64) -> bool {
            anchor.until(maximum_ms).is_some_and(|until| {
                kr_transport::clock::ContinuousClock::now(&self.clock) >= until
            })
        }
    }

    /// A bound of `maximum_ms` measured from `synchronised`.
    fn offline_bound(
        synchronised: u64,
        maximum_ms: u64,
    ) -> kr_protocol::sharing::OfflineValidityPolicy {
        kr_protocol::sharing::OfflineValidityPolicy {
            maximum_offline_ms: kr_protocol::scalars::DurationMs::new(maximum_ms),
            last_synchronised_at_ms: Nullable::some(TimestampMs::new(synchronised)),
        }
    }

    /// The time an offline bound has spent survives a shorter maximum chosen after the wall clock
    /// was wound back: the new maximum is measured against the time already spent on the
    /// continuous clock, not against what the wall clock now says.
    #[test]
    fn a_shorter_maximum_is_measured_against_the_time_already_spent() {
        let synchronised = 1_000_000;
        let host = ByHand::at(synchronised);
        let anchor = host.anchor(&offline_bound(synchronised, 400), None);
        host.advance(300);
        host.wall_ms
            .store(synchronised + 100, std::sync::atomic::Ordering::SeqCst);

        let kept = host.anchor(&offline_bound(synchronised, 250), Some(anchor));
        assert!(
            host.run_out(&kept, 250),
            "three hundred milliseconds spent is past a bound of two hundred and fifty"
        );
        assert!(
            !host.run_out(&kept, 400),
            "and the longer bound it replaced has time left"
        );
    }

    /// KR-REQ-24.15: a daemon restarted in the same boot adds the boot clock's time since the
    /// record, although its wall clock and its floor read the synchronisation itself.
    ///
    /// It shows the revalidation after a restart by the boot clock's term alone: the wall clock
    /// adds no time and the record holds none, so only that term finds the bound run out.
    #[test]
    fn a_restart_in_the_same_boot_adds_the_time_since_the_record() {
        let synchronised = 1_000_000;
        let first = ByHand::at(synchronised);
        first.anchor(&offline_bound(synchronised, 200), None);
        first.advance(300);

        let restarted = first.restarted(synchronised, synchronised);
        let restored = restarted.anchor(&offline_bound(synchronised, 200), None);
        assert!(
            restarted.run_out(&restored, 200),
            "the bound ran out while the daemon was down"
        );
    }

    /// KR-REQ-24.15: the time a boot recorded outlives a reboot. The new boot's clock says nothing
    /// about the old one, but the time spent since the synchronisation is still spent: a restart
    /// in the old boot that recorded three hundred milliseconds leaves them on record for the next
    /// boot, whose wall clock and floor read the synchronisation itself.
    ///
    /// It shows the revalidation after a reboot: a bound that spent its time in the old boot is
    /// found run out in the new one, and the new boot does not start it again.
    #[test]
    fn a_reboot_keeps_the_time_a_boot_recorded() {
        let synchronised = 1_000_000;
        let first = ByHand::at(synchronised);
        first.anchor(&offline_bound(synchronised, 200), None);
        first.advance(300);
        first
            .restarted(synchronised, synchronised)
            .anchor(&offline_bound(synchronised, 200), None);

        let rebooted = first.rebooted(synchronised, synchronised);
        let restored = rebooted.anchor(&offline_bound(synchronised, 200), None);
        assert!(
            rebooted.run_out(&restored, 200),
            "the time recorded in the old boot still counts"
        );
    }

    /// A stop between writing a new synchronisation's record and writing the policy that names
    /// it leaves the record the policy on disk is measured from as it was: each synchronisation has
    /// a record of its own.
    #[test]
    fn a_stop_between_the_record_and_the_policy_keeps_the_record_the_policy_is_measured_from() {
        let synchronised = 1_000_000;
        let first = ByHand::at(synchronised);
        first.anchor(&offline_bound(synchronised, 200), None);
        first.advance(300);
        // The authority feed synchronises: the new synchronisation's record is written, and the
        // daemon stops before the policy naming it is.
        let later = synchronised + 300;
        first
            .wall_ms
            .store(later, std::sync::atomic::Ordering::SeqCst);
        first.anchor(&offline_bound(later, 200), None);

        let restarted = first.restarted(synchronised, synchronised);
        let restored = restarted.anchor(&offline_bound(synchronised, 200), None);
        assert!(
            restarted.run_out(&restored, 200),
            "the policy on disk is still measured from its own record"
        );
    }

    /// A pause between the continuous clock's reading and the wall clock's makes the bound run out
    /// early, which is the safe side for a refusal, and the floor holds only what the wall clock
    /// read: nothing the early end implies is taken as a reading of UTC.
    #[test]
    fn a_pause_between_the_readings_ends_the_bound_early_and_raises_the_floor_only_to_the_reading()
    {
        let synchronised = 1_000_000;
        let mut host = ByHand::at(synchronised);
        host.paused_while_reading = std::time::Duration::from_secs(6);
        host.wall_ms
            .store(synchronised + 6_000, std::sync::atomic::Ordering::SeqCst);
        let anchor = host.anchor(&offline_bound(synchronised, 10_000), None);
        assert!(
            host.run_out(&anchor, 10_000),
            "six seconds counted twice is past a ten-second bound"
        );
        assert_eq!(host.floor.get(), synchronised + 6_000);
    }

    /// KR-REQ-23.18: the host's half of a lost control stream. The transport reports the loss
    /// through the handler's `control_stream_lost`, and this host withdraws that connection's
    /// registration: a mutation admitted on it is no longer forwarded to a worker and renews no
    /// dispatch lease, while one admitted on a connection whose control stream stands is still
    /// forwarded, and renews the same worker's lease. The control: before the loss, both are
    /// forwarded.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn losing_a_control_stream_stops_the_leases_its_mutations_are_forwarded_under() {
        use kr_protocol::actor::ActorEnvelope;
        use kr_protocol::ids::{ActorId, ConnectionId, SessionId};
        use kr_transport::listener::HostHandler as _;
        use kr_transport::window::{AcceptedDeadline, DeadlineBound};

        let temp = kr_ipc::testing::TempHost::create();
        let controller = daemon(&temp).await;
        let network = super::register(
            &controller,
            super::NetworkSetup {
                settings: super::config::NetworkSettings {
                    endpoint: kr_transport::config::EndpointConfig {
                        bind_addr: Some("127.0.0.1:0".parse().expect("a loopback address")),
                        ..kr_transport::config::EndpointConfig::default()
                    },
                    ..super::config::NetworkSettings::default()
                },
                secrets: Arc::new(kr_crypto::store::MemoryStore::new()),
                rendezvous: None,
            },
        )
        .await
        .expect("the daemon joins the network");

        // Two connections admitted as the listener admits them, at this environment's revision.
        let revision = controller.leases.authority_revision();
        let lost = ConnectionId::new(kr_ipc::new_uuid());
        let kept = ConnectionId::new(kr_ipc::new_uuid());
        let principal = || ActorId::new("device:test").expect("a principal");
        for connection_id in [lost, kept] {
            controller.admitted_write().insert(
                connection_id,
                crate::service::AdmittedConnection::new(principal(), revision),
            );
        }
        // A worker whose control path acknowledged that revision, so a lease to it renews.
        let session_id = SessionId::new(kr_ipc::new_uuid());
        let binding = controller.leases.bind(session_id);
        controller
            .leases
            .acknowledge(session_id, binding, revision, None);
        let actor = |connection_id| ActorEnvelope {
            actor_id: principal(),
            ingress: ActorIngress::PairedDevice,
            device_id: Nullable::null(),
            grant_id: Nullable::null(),
            grant_revision: Nullable::some(revision),
            controller_generation: controller.generation,
            connection_id,
        };
        let accepted = AcceptedDeadline {
            deadline: controller
                .clock
                .now()
                .checked_add(std::time::Duration::from_secs(60))
                .expect("a deadline"),
            bound: DeadlineBound::RequestedTtl,
        };
        for connection_id in [lost, kept] {
            controller
                .forwarded_deadline(session_id, &actor(connection_id), accepted)
                .await
                .expect("forwarded while its control stream stands");
        }

        network.guard.host.control_stream_lost(lost);
        // The withdrawal runs on a task of its own.
        let waited = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while controller.admitted_read().contains_key(&lost) {
            assert!(
                std::time::Instant::now() < waited,
                "the lost connection's registration is withdrawn"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        // The lease as the kept connection's forward left it. The clock moves on, so a renewal from
        // here would give the lease a later deadline.
        let held = controller
            .leases
            .current_lease(session_id)
            .expect("the forwards above left the worker a lease");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        let refused = controller
            .forwarded_deadline(session_id, &actor(lost), accepted)
            .await
            .expect_err("nothing admitted on a lost control stream is forwarded");
        assert!(
            matches!(
                refused,
                crate::error::ControllerError::PermissionDenied { .. }
            ),
            "{refused}"
        );
        assert_eq!(
            controller.leases.current_lease(session_id),
            Some(held),
            "a mutation from a lost control stream renewed the worker's lease"
        );
        controller
            .forwarded_deadline(session_id, &actor(kept), accepted)
            .await
            .expect("a connection whose control stream stands is still forwarded");
        let renewed = controller
            .leases
            .current_lease(session_id)
            .expect("the kept connection's forward holds a lease");
        assert!(
            renewed.deadline > held.deadline,
            "and it renews the lease: {held:?} then {renewed:?}"
        );
        network.shutdown().await;
    }

    /// A connection the daemon turns away is told why, and what names the host is not part of why.
    #[test]
    fn a_refusal_of_a_connection_does_not_name_the_host() {
        use kr_protocol::envelope::{ControlFrame, Outcome};
        use kr_protocol::error::{ErrorCode, ProtocolError};

        let told = |error: &ProtocolError| match super::refusal(error) {
            ControlFrame::Response(response) => match response.outcome {
                Outcome::Error(error) => error,
                Outcome::Ok(_) => panic!("a refusal"),
            },
            other => panic!("a response: {other:?}"),
        };
        let whole = ProtocolError::new(ErrorCode::PermissionDenied, "this device was revoked");
        assert_eq!(told(&whole), whole);

        let naming = ProtocolError::new(
            ErrorCode::StorageUnavailable,
            "the registry is unavailable: open /Users/marguerite/.local/state/kr/registry.sqlite3",
        );
        let shown = told(&naming);
        assert_eq!(shown.code, ErrorCode::StorageUnavailable);
        assert!(!shown.message.contains("marguerite"), "{shown:?}");
        assert!(
            shown.message.starts_with("the registry is unavailable;"),
            "{shown:?}"
        );
    }

    /// The pairing surface the host's handler gives the transport is the one held to the rule for a
    /// candidate: a storage failure is told to it as a sentence of this host's, whatever the store
    /// said.
    ///
    /// The store the invitations are read from stops answering, which a candidate meets as a
    /// storage failure. Without the rule the candidate is told the sentence the pairing service
    /// makes of it, so the case holds the handler's wrapper and not the words of the store.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_pairing_surface_the_host_hands_the_transport_holds_a_storage_failure_to_the_rule()
    {
        use kr_protocol::envelope::ParamsValue;
        use kr_protocol::error::ErrorCode;
        use kr_protocol::ids::{ConnectionId, InvitationId};
        use kr_protocol::preauth::PairRedeemParams;
        use kr_protocol::scalars::EndpointKey;
        use kr_transport::listener::HostHandler as _;
        use kr_transport::preauth::{ConnectionPeer, PairingMethod};

        let temp = kr_ipc::testing::TempHost::create();
        let controller = daemon(&temp).await;
        let network = super::register(
            &controller,
            super::NetworkSetup {
                settings: super::config::NetworkSettings {
                    endpoint: kr_transport::config::EndpointConfig {
                        bind_addr: Some("127.0.0.1:0".parse().expect("a loopback address")),
                        ..kr_transport::config::EndpointConfig::default()
                    },
                    ..super::config::NetworkSettings::default()
                },
                secrets: Arc::new(kr_crypto::store::MemoryStore::new()),
                rendezvous: None,
            },
        )
        .await
        .expect("the daemon joins the network");

        network
            .guard
            .host
            .devices
            .with(|connection| {
                connection.execute_batch(
                    "ALTER TABLE pairing_invitations RENAME TO pairing_invitations_gone",
                )
            })
            .expect("the invitations are put out of reach");
        let surface = network
            .guard
            .host
            .pairing_surface()
            .expect("this host serves pairing");
        let peer = ConnectionPeer::new(
            EndpointKey::from_bytes([1; 32]),
            false,
            ConnectionId::new(kr_ipc::new_uuid()),
        );
        let params = ParamsValue::from_typed(&PairRedeemParams::Challenge {
            invitation_id: InvitationId::new(kr_ipc::new_uuid()),
        })
        .expect("encodes");
        let told = surface
            .call(PairingMethod::Redeem, &peer, &params)
            .expect_err("the store does not answer");
        assert_eq!(told.code, ErrorCode::StorageUnavailable, "{told:?}");
        assert!(
            told.message.contains("not sent to a candidate"),
            "a storage failure is told to a candidate by the rule for a candidate: {told:?}"
        );
        network.shutdown().await;
    }

    /// KR-REQ-23.45: a host on the network raises its boot's high in each turn of
    /// the regular loop, with nothing else written. The high is put back to zero after the start,
    /// and a turn of the loop, on time this test moves, raises it to a reading of the order
    /// counter; a host that is off the network has no such turn.
    #[tokio::test(start_paused = true)]
    async fn a_turn_of_the_regular_loop_raises_the_high_of_the_boot() {
        let temp = kr_ipc::testing::TempHost::create();
        let controller = daemon(&temp).await;
        let network = super::register(
            &controller,
            super::NetworkSetup {
                settings: super::config::NetworkSettings {
                    endpoint: kr_transport::config::EndpointConfig {
                        bind_addr: Some("127.0.0.1:0".parse().expect("a loopback address")),
                        ..kr_transport::config::EndpointConfig::default()
                    },
                    ..super::config::NetworkSettings::default()
                },
                secrets: Arc::new(kr_crypto::store::MemoryStore::new()),
                rendezvous: None,
            },
        )
        .await
        .expect("the daemon joins the network");
        let database = temp.environment().registry_database();
        let high = || -> i64 {
            rusqlite::Connection::open(&database)
                .expect("the registry opens")
                .query_row(
                    "SELECT high_ms FROM boots ORDER BY ordinal DESC LIMIT 1",
                    [],
                    |row| row.get(0),
                )
                .expect("the boot's row")
        };
        assert!(high() > 0, "the start read a counter that is not zero");
        rusqlite::Connection::open(&database)
            .expect("the registry opens")
            .execute_batch("UPDATE boots SET high_ms = 0")
            .expect("the high goes back");
        assert_eq!(high(), 0);
        // The test's own sleep ends one second after the loop's, on the time this test moves: the
        // runtime moves the time to the earliest sleep, so the loop's turn is over when this
        // returns, and nothing here waits for it by a count or a bound.
        tokio::time::sleep(super::CLOCK_MARK_INTERVAL + std::time::Duration::from_secs(1)).await;
        assert!(
            high() > 0,
            "a turn of the loop raised the high that the test had put back"
        );
        network.shutdown().await;
    }
}
