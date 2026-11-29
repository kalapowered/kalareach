//! Building an iroh endpoint from an explicit selection, and dialling from it.
//!
//! The whole of this module exists to make one guarantee visible: an endpoint reaches exactly the
//! services its [`EndpointConfig`] names. It starts from `presets::Minimal`, which sets the
//! cryptographic provider and nothing else, and then adds each selected service by hand. It never
//! uses `presets::N0`, `RelayMode::Default` or `RelayMode::Staging`, so no public default can
//! arrive by inheritance.
//!
//! The same holds for the way out. With a proxy named, the relay connection, iroh's relay latency
//! probe and captive-portal check, and the Pkarr publisher and resolver all go through it. With
//! none, all of them go directly, and no proxy variable of the environment moves any of them: iroh
//! builds the two relay probes with no proxy when it is given none, and the Pkarr clients and the
//! resolver are this crate's own. Name lookups go directly either way, over plain DNS or DNS over
//! TLS: the resolver is this module's, and it has no DNS-over-HTTPS client, which would follow
//! those variables.
//!
//! The device's one endpoint is built with no service named and takes them one host at a time: a
//! host's relays and address lookups are added when the device first dials that host, and a lookup
//! is asked only about the identity of the host that owns it. The device contacts a relay only on
//! account of a host that it has dialled: one that the host's configuration names, which enters
//! the relay map, or one that the host's own record names, where the device opens a client for that
//! host. A relay in the map can receive the net report's probes: an HTTPS request, which carries
//! no endpoint identity; a QUIC address probe, which goes to at most five of the relays in the
//! map; and, in a full report, the captive-portal check, a plain HTTP GET with no endpoint
//! identity to one relay. A report runs when the map changes and about every 20 to 26 seconds.
//! Among other causes, more than 300 seconds since the last full report makes a report a full one,
//! which plans an HTTPS probe for every relay in the map; the library checks that when a report
//! starts. The relay that the report prefers as home relay also keeps the device's endpoint
//! identity registered while the endpoint is open. A relay client that is not the home relay ends,
//! while it is connected, when the device has written no datagram to it for 60 seconds: that is
//! its idle-close threshold, not a lifetime that a registration is promised, and the close itself
//! waits without a bound in the released library and for at most 3 seconds in the fork's. While a
//! client dials again, each
//! 3-second flush of undeliverable datagrams restarts that timer and one dial can wait 10
//! seconds, so a client whose dials take 3 seconds or more never ends on idleness: it dials
//! again, without a limit on the tries. A change of the relay map does not stop it, since
//! removing a relay only starts a net report, so a forgotten host's relay can get dial attempts
//! until the endpoint closes; the flush gives no bound on the whole recovery. See
//! [`crate::dialler`].
//!
//! [`connect`] is the dialling half: it opens a connection and, when a relay the connection needed
//! turned this endpoint away, or the network refused the relay's WebSocket upgrade, says so rather
//! than reporting a peer that did not answer.

use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::task::{Context, Poll};
use std::time::Duration;

use iroh::endpoint::{
    Builder, ConnectOptions, ConnectingError, Connection, ConnectionError, QuicTransportConfig,
    RelayStatus, VarInt, presets,
};
use iroh::{
    Endpoint, EndpointAddr, EndpointId, NetReportConfig, RelayMap, RelayMode, RelayUrl, SecretKey,
    TransportAddr, Watcher,
};
use iroh_mainline_address_lookup::DhtAddressLookup;
use iroh_mdns_address_lookup::MdnsAddressLookup;
use iroh_relay::tls::CaTlsConfig;
use kr_crypto::keys::TransportIdentityKeyPair;
use kr_protocol::hello::ALPN;
use kr_protocol::limits::{INACTIVITY_THRESHOLD, KEEPALIVE_INTERVAL, MAX_SEND_QUEUE_BYTES};
use rustls_pki_types::CertificateDer;

use crate::config::{EndpointConfig, PublishedAddresses};
use crate::error::{RelayRefusal, Result, TransportError};
use crate::front::RelayFront;
use crate::proxy::ProxyCredential;
use crate::streams::MAX_PENDING_HEADERS;

/// How often an idle connection sends a QUIC keepalive.
///
/// Section 23: ten seconds while active.
pub const KEEPALIVE: Duration = Duration::from_millis(KEEPALIVE_INTERVAL.get());

/// How long a connection may be silent before the transport is declared unavailable.
///
/// Section 23: a 30-second inactivity threshold. A mobile suspension that trips it is a normal
/// disconnect, not a failure.
pub const IDLE_TIMEOUT: Duration = Duration::from_millis(INACTIVITY_THRESHOLD.get());

/// Builds an endpoint that listens for KalaReach connections.
///
/// The endpoint advertises the stable ALPN, so a peer that negotiates anything else never reaches
/// the handshake.
///
/// # Errors
///
/// Returns [`TransportError::Configuration`] when a selected service cannot be constructed, and
/// [`TransportError::Bind`] when the socket cannot be bound.
#[cfg(any(test, feature = "testing"))]
pub async fn bind_listener(
    config: &EndpointConfig,
    identity: &TransportIdentityKeyPair,
) -> Result<Endpoint> {
    bind(config, identity, true, None).await
}

/// Builds an endpoint that listens, as [`bind_listener`] does, and looks every name up through the
/// one name server `name_server` and through no other: not the system's, and not the public ones.
///
/// For this crate's own tests, which stand a name server of their own on loopback so that what an
/// endpoint asks, and what it is told, is theirs to decide.
///
/// # Errors
///
/// As [`bind_listener`].
#[cfg(feature = "testing")]
pub async fn bind_listener_asking(
    config: &EndpointConfig,
    identity: &TransportIdentityKeyPair,
    name_server: std::net::SocketAddr,
) -> Result<Endpoint> {
    bind(config, identity, true, Some(name_server)).await
}

/// Builds an endpoint that only dials.
///
/// It is configured identically except that it advertises no ALPN, so nothing can open a
/// connection to it. A client that never accepts connections cannot be reached by an unpaired
/// peer at all.
///
/// # Errors
///
/// As [`bind_listener`].
#[cfg(any(test, feature = "testing"))]
pub async fn bind_dialer(
    config: &EndpointConfig,
    identity: &TransportIdentityKeyPair,
) -> Result<Endpoint> {
    bind(config, identity, false, None).await
}

/// Builds an endpoint that only dials, as [`bind_dialer`] does, and looks every name up through the
/// one name server `name_server` and through no other. See [`bind_listener_asking`].
///
/// # Errors
///
/// As [`bind_listener`].
#[cfg(feature = "testing")]
pub async fn bind_dialer_asking(
    config: &EndpointConfig,
    identity: &TransportIdentityKeyPair,
    name_server: std::net::SocketAddr,
) -> Result<Endpoint> {
    bind(config, identity, false, Some(name_server)).await
}

/// Builds the endpoint. `name_server` names the one name server it asks, where a test names one;
/// a shipped build never does, and the endpoint then asks the system's and the public ones.
#[cfg(any(test, feature = "testing"))]
async fn bind(
    config: &EndpointConfig,
    identity: &TransportIdentityKeyPair,
    accept: bool,
    name_server: Option<std::net::SocketAddr>,
) -> Result<Endpoint> {
    bind_sharing_map(config, identity, accept, name_server)
        .await
        .map(|(endpoint, _)| endpoint)
}

/// Builds the endpoint, as [`bind`] does, and returns with it the relay map that it was given.
///
/// A relay map is a shared handle: the endpoint holds the very map that this returns, so an entry
/// put into it or taken out of it is what the endpoint's relay transport sees, and the endpoint's
/// own `insert_relay` and `remove_relay` write to it. The library has no accessor that returns the
/// map of a bound endpoint, so this is how the device endpoint reads the map that it manages.
pub(crate) async fn bind_sharing_map(
    config: &EndpointConfig,
    identity: &TransportIdentityKeyPair,
    accept: bool,
    name_server: Option<std::net::SocketAddr>,
) -> Result<(Endpoint, RelayMap)> {
    // Only the network endpoint takes a login, and it has an owner for the front that serves it.
    refuse_a_login(config)?;
    bind_with_front(config, identity, accept, name_server)
        .await
        .map(|(endpoint, map, _)| (endpoint, map))
}

/// Refuses a configuration whose proxy holds a login, for a caller that has no owner for the front
/// a login needs.
fn refuse_a_login(config: &EndpointConfig) -> Result<()> {
    if config
        .proxy_url
        .as_ref()
        .is_some_and(|proxy| proxy.login().is_some())
    {
        return Err(TransportError::Configuration {
            what: "proxy_url".to_owned(),
            kind: "proxy",
            reason: "this endpoint does not take a proxy that holds a login".to_owned(),
        });
    }
    Ok(())
}

/// Builds the endpoint that serves the host's network, and the closer that owns its end.
///
/// A proxy that holds a login is reached through a loopback front that the closer holds; see
/// [`crate::front`]. The endpoint listens for KalaReach connections, as the test-only
/// `bind_listener` does.
///
/// # Errors
///
/// As the test-only `bind_listener`, and [`TransportError::Configuration`] when the proxy holds a
/// login and the configuration names no opener for the front.
pub async fn bind_network(
    config: &EndpointConfig,
    identity: &TransportIdentityKeyPair,
) -> Result<(Endpoint, EndpointCloser)> {
    let (endpoint, _, front) = bind_with_front(config, identity, true, None).await?;
    let closer = EndpointCloser::new(endpoint.clone(), front);
    Ok((endpoint, closer))
}

/// Builds the endpoint, and with it the front that a proxy's login needs, which the caller owns.
async fn bind_with_front(
    config: &EndpointConfig,
    identity: &TransportIdentityKeyPair,
    accept: bool,
    name_server: Option<std::net::SocketAddr>,
) -> Result<(Endpoint, RelayMap, Option<RelayFront>)> {
    let seed = identity.export_endpoint_seed();
    let secret_key = SecretKey::from_bytes(seed.expose());
    let mode = relay_mode(config);
    let relay_map = mode.relay_map();
    let mut builder = Endpoint::builder(presets::Minimal)
        .secret_key(secret_key)
        .transport_config(transport_config(if accept {
            UNAUTHORISED_BIDI_STREAMS
        } else {
            0
        }))
        .relay_mode(mode)
        // This endpoint keeps no TLS session tickets, so it never offers QUIC 0-RTT to anyone.
        // Version 1 accepts no application mutation in 0-RTT, and the simplest way not to send
        // early data is to have nothing to resume from.
        .max_tls_tickets(0);

    if accept {
        builder = builder.alpns(vec![ALPN.to_vec()]);
    }
    // An endpoint with no relay selected and no IP transport could reach nothing at all, so that
    // combination is a configuration error rather than a silent no-op. It is checked here, before
    // anything is bound.
    if config.relay_only && config.relays_disabled() {
        return Err(TransportError::Configuration {
            what: "relay_only".to_owned(),
            kind: "endpoint transports",
            reason: "an endpoint with no relay and no direct path can reach nothing".to_owned(),
        });
    }
    let ca_tls = CaTlsConfig::default().with_extra_roots(
        config
            .relay_ca_roots
            .iter()
            .map(|der| CertificateDer::from(der.clone())),
    );
    let resolver = match name_server {
        Some(address) => only_asking(address),
        None => dns_resolver(&ca_tls)?,
    };
    builder = builder.dns_resolver(resolver).ca_tls_config(ca_tls);
    // The relay client tunnels through the proxy with CONNECT, and the net report sends its relay
    // latency probe and captive-portal check through it. Nothing falls back to a direct connection
    // when the proxy cannot be reached: the owner chose to go through it. With none named, the
    // net report's probes go direct. `proxy_from_env` is never called, because the proxy is this
    // configuration's to name.
    //
    // A proxy that holds a login is never given to the library. It gets the address of a front on
    // the loopback instead, which opens each tunnel through the host's own writer, so the library
    // never holds the login and writes it from no task of its own. The front serves no forwarded
    // request, so the captive-portal check, which is one, is off for it.
    let mut front = None;
    if let Some(proxy) = &config.proxy_url {
        match proxy.login() {
            None => builder = builder.proxy_url(proxy.as_url().clone()),
            Some(login) => {
                let opener =
                    config
                        .login_front
                        .as_ref()
                        .ok_or_else(|| TransportError::Configuration {
                            what: "proxy_url".to_owned(),
                            kind: "proxy",
                            reason:
                                "a proxy that holds a login needs the front that opens its tunnels"
                                    .to_owned(),
                        })?;
                let started = RelayFront::start(
                    std::sync::Arc::clone(&opener.0),
                    relay_map.clone(),
                    login.verdict(),
                )
                .await
                .map_err(|error| TransportError::Bind(error.to_string()))?;
                let mut report = NetReportConfig::default();
                report.captive_portal_check = false;
                builder = builder
                    .proxy_url(started.proxy_url())
                    .net_report_config(report);
                front = Some(started);
            }
        }
    }
    builder = apply_discovery(builder, config)?;

    if let Some(addr) = config.bind_addr {
        // The bind address is the endpoint's one IP socket. iroh starts from an unspecified socket
        // for each address family, and naming an address replaces only the default of its own
        // family, so the defaults go first: an endpoint bound to the IPv4 loopback would otherwise
        // also listen on every IPv6 interface.
        builder = builder
            .clear_ip_transports()
            .bind_addr(addr)
            .map_err(|error| TransportError::Configuration {
                what: addr.to_string(),
                kind: "bind address",
                reason: error.to_string(),
            })?;
    }
    if config.relay_only {
        // Last, after every bind-address operation: naming a bind address adds an IP transport, so
        // clearing them earlier would leave one behind and the endpoint would still have a direct
        // path. Every packet then goes through the selected relay, because there is nothing else.
        builder = builder.clear_ip_transports();
    }
    // A failed bind drops the front with this call: its tasks end with it.
    let endpoint = builder
        .bind()
        .await
        .map_err(|error| TransportError::Bind(error.to_string()))?;
    Ok((endpoint, relay_map, front))
}

/// What a closer runs in place of its endpoint's own close, for a case that has no endpoint.
#[cfg(any(test, feature = "testing"))]
type CloseFn = Box<dyn FnOnce() -> futures::future::BoxFuture<'static, ()> + Send>;

/// What the closer owns until its owner task takes it.
struct CloserParts {
    endpoint: Option<Endpoint>,
    front: Option<RelayFront>,
    #[cfg(any(test, feature = "testing"))]
    gate: Option<CloseFn>,
    #[cfg(any(test, feature = "testing"))]
    replacement: Option<CloseFn>,
}

struct CloserInner {
    #[cfg(any(test, feature = "testing"))]
    front_address: Option<std::net::SocketAddr>,
    #[cfg(any(test, feature = "testing"))]
    front_probe: Option<crate::front::FrontProbe>,
    started: std::sync::atomic::AtomicBool,
    parts: std::sync::Mutex<Option<CloserParts>>,
    done: tokio::sync::watch::Sender<bool>,
    #[cfg(any(test, feature = "testing"))]
    steps: std::sync::Mutex<Vec<&'static str>>,
}

/// The one owner of the network endpoint's end, and of the front that serves its proxy.
///
/// Every caller of [`EndpointCloser::close`] waits for the same completion. The first caller
/// starts one task that owns the whole end, so no caller's cancellation can interrupt it: it runs
/// the endpoint's own close with the front still serving, so that the close frames to peers
/// travel through the tunnels that are open and every redial in the drain is refused at the front,
/// and then it shuts the front down, and only then does it publish that the end is complete.
/// [`EndpointCloser::closed`] therefore reads true only when the endpoint's close has returned and
/// the front holds no task and no open port.
#[derive(Clone)]
pub struct EndpointCloser(std::sync::Arc<CloserInner>);

impl std::fmt::Debug for EndpointCloser {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("EndpointCloser")
    }
}

impl EndpointCloser {
    pub(crate) fn new(endpoint: Endpoint, front: Option<RelayFront>) -> Self {
        Self::of(CloserParts {
            endpoint: Some(endpoint),
            front,
            #[cfg(any(test, feature = "testing"))]
            gate: None,
            #[cfg(any(test, feature = "testing"))]
            replacement: None,
        })
    }

    fn of(parts: CloserParts) -> Self {
        let (done, _) = tokio::sync::watch::channel(false);
        Self(std::sync::Arc::new(CloserInner {
            #[cfg(any(test, feature = "testing"))]
            front_address: parts.front.as_ref().map(RelayFront::address),
            #[cfg(any(test, feature = "testing"))]
            front_probe: parts.front.as_ref().map(RelayFront::probe),
            started: std::sync::atomic::AtomicBool::new(false),
            parts: std::sync::Mutex::new(Some(parts)),
            done,
            #[cfg(any(test, feature = "testing"))]
            steps: std::sync::Mutex::new(Vec::new()),
        }))
    }

    /// A closer with no endpoint, whose close is `close`, for a case that holds the close.
    #[cfg(any(test, feature = "testing"))]
    #[must_use]
    pub fn for_test(close: CloseFn) -> Self {
        Self::of(CloserParts {
            endpoint: None,
            front: None,
            gate: None,
            replacement: Some(close),
        })
    }

    /// Holds this closer's real close at `gate`: the owner awaits the gate, then calls the
    /// endpoint's own close, then shuts the front down, then publishes. For a case that has to see
    /// the endpoint while its close is held.
    #[cfg(any(test, feature = "testing"))]
    #[must_use]
    pub fn with_gate(self, gate: CloseFn) -> Self {
        if let Some(parts) = self
            .0
            .parts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_mut()
        {
            parts.gate = Some(gate);
        }
        self
    }

    /// The address of the front this closer owns, if it owns one.
    #[cfg(any(test, feature = "testing"))]
    #[must_use]
    pub fn front_address(&self) -> Option<std::net::SocketAddr> {
        self.0.front_address
    }

    /// The counters and the secret of the front this closer owns, if it owns one.
    #[cfg(any(test, feature = "testing"))]
    #[must_use]
    pub fn front_probe(&self) -> Option<crate::front::FrontProbe> {
        self.0.front_probe.clone()
    }

    /// The steps the owner took, in order, for a case that checks the order.
    #[cfg(any(test, feature = "testing"))]
    #[must_use]
    pub fn steps(&self) -> Vec<&'static str> {
        self.0
            .steps
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Whether the end is complete: the endpoint's close has returned and the front is gone.
    #[must_use]
    pub fn closed(&self) -> bool {
        *self.0.done.borrow()
    }

    /// Whether the end has started.
    #[must_use]
    #[cfg(any(test, feature = "testing"))]
    pub fn closing(&self) -> bool {
        self.0.started.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Starts the end if it has not started, and does not wait for it. The one owner task is
    /// spawned here, so a caller that is cancelled, or that does not wait, leaves the end to
    /// finish.
    fn begin(&self) {
        if self
            .0
            .started
            .compare_exchange(
                false,
                true,
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
            )
            .is_ok()
        {
            let parts = self
                .0
                .parts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            let inner = std::sync::Arc::clone(&self.0);
            tokio::spawn(async move {
                if let Some(parts) = parts {
                    own_the_end(&inner, parts).await;
                }
                inner.done.send_replace(true);
            });
        }
    }

    /// Ends the endpoint, and waits until the end is complete. Every caller waits for the same
    /// end, and a caller that is cancelled leaves it to finish.
    pub async fn close(&self) {
        self.begin();
        let mut done = self.0.done.subscribe();
        // The sender lives in the shared state this very call holds.
        let _ = done.wait_for(|complete| *complete).await;
    }
}

/// The owner's steps, in order: the gate of a case, the endpoint's close with the front still
/// serving, and the front's shutdown.
async fn own_the_end(inner: &CloserInner, parts: CloserParts) {
    #[cfg(any(test, feature = "testing"))]
    let note = |step: &'static str| {
        inner
            .steps
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(step);
    };
    #[cfg(not(any(test, feature = "testing")))]
    let _ = inner;
    #[cfg(any(test, feature = "testing"))]
    {
        if let Some(gate) = parts.gate {
            gate().await;
            note("gate");
        }
        if let Some(replacement) = parts.replacement {
            replacement().await;
            note("close");
        }
    }
    if let Some(endpoint) = parts.endpoint {
        endpoint.close().await;
        #[cfg(any(test, feature = "testing"))]
        note("close");
    }
    if let Some(front) = parts.front {
        front.shutdown().await;
        #[cfg(any(test, feature = "testing"))]
        note("front");
    }
}

/// Watches a login's verdict and ends the network endpoint when it is set.
///
/// One task, held beside the endpoint and aborted when the guard drops; the abort does not reach
/// the close, which has one owner of its own. A refusal reaches the verdict through the host's
/// writer, which a front tunnel's `407` or any other client's sets, so this task reads no error of
/// the network library.
pub struct ProxyGuard {
    closer: EndpointCloser,
    task: tokio::task::JoinHandle<()>,
}

impl std::fmt::Debug for ProxyGuard {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ProxyGuard")
    }
}

impl ProxyGuard {
    /// Whether the endpoint's end is complete.
    #[must_use]
    pub fn proxy_closed(&self) -> bool {
        self.closer.closed()
    }
}

impl Drop for ProxyGuard {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Starts the guard of `login`'s verdict over `closer`. A verdict that was set before the guard
/// started has started the end before this returns, so `closing` reads true at once and nothing
/// waits for the guard's task to run.
#[must_use]
pub fn guard_proxy(closer: &EndpointCloser, login: &ProxyCredential) -> ProxyGuard {
    if login.stopped().is_some() {
        closer.begin();
    }
    let watched = closer.clone();
    let login = login.clone();
    let task = tokio::spawn(async move {
        login.stopped_wait().await;
        watched.close().await;
    });
    ProxyGuard {
        closer: closer.clone(),
        task,
    }
}

/// Opens a connection to `peer`, and names the relay that could not be used when that is why no
/// path opened: one that turned this endpoint away, or one whose WebSocket upgrade the network
/// refused.
///
/// iroh keeps the reason a relay gave for refusing this endpoint, but only for this endpoint's home
/// relay, and only until it dials that relay again. So the relay status is followed for the whole
/// attempt, and a refusal counts only while the status shows it, and only when it came from a relay
/// on this connection's route: a relay the address names, or one this endpoint already holds for
/// the peer, both of which iroh tries. The status reports the latest state and can pass over the
/// states between two readings, so a relay seen refusing and then seen being dialled again may have
/// admitted this endpoint in between; what it said before is not reported. A home relay that
/// refused but is not on the route says nothing about this connection. A relay on the route that is
/// not this endpoint's home relay leaves no reason to read, so a failure through it is reported as
/// any other failure is.
///
/// A refusal is reported only for an attempt that was made and did not connect: one that timed out
/// before any connection was established, or one that an endpoint with no IP transport ends early,
/// as below. A request this endpoint could not make, a peer that closed, reset or refused the
/// handshake and an endpoint that was closing are each their own reason, whatever a relay said at
/// the time. The timeout alone does not prove the refusal caused it: a peer that began the
/// handshake and fell silent times out the same way. What a timeout's failure reports is that the
/// status showed a relay on the route turning this endpoint away when the attempt ran out.
///
/// A network that blocks WebSocket upgrades lets the relay's HTTPS through and answers the upgrade
/// the relay connection starts with something other than `101 Switching Protocols`, such as `403`.
/// The relay itself never answered, so that is not the relay's refusal: it is a connection that
/// could not be established, reported under the same rules as a refusal, naming the relay and the
/// status the upgrade was refused with. The status is read from the error the relay status keeps
/// for the latest attempt to reach the relay, which is the only place iroh reports it. When the
/// route holds both, a relay's own refusal is reported first, because it says what may still work.
///
/// An endpoint with no IP transport of its own has nothing but relays to try, so once the status
/// shows every relay on its route refusing it, or refusing its upgrade, the attempt ends there
/// rather than at its deadline: only a change outside this endpoint can open a path, iroh goes on
/// dialling the relays on its own, and an attempt made once they admit it succeeds. An endpoint
/// that can take a direct path lets the attempt run, because an address hint or local discovery can
/// still open one, and the refusal is the reason only if none does and the status still shows it
/// when the attempt ends. At that moment iroh may be dialling the relay again, which shows no
/// refusal, and the failure is then a timeout.
///
/// # Errors
///
/// Returns [`TransportError::RelayRefused`] when a relay on the route had refused this endpoint as
/// described, and [`TransportError::Connect`] for any other failure, a refused upgrade included.
pub async fn connect(
    endpoint: &Endpoint,
    peer: impl Into<EndpointAddr>,
    alpn: &[u8],
) -> Result<Connection> {
    let peer: EndpointAddr = peer.into();
    let peer_id = peer.id;
    let named: BTreeSet<RelayUrl> = peer.relay_urls().cloned().collect();
    let direct = !endpoint.bound_sockets().is_empty();
    // The request is made first, and a request that cannot be made fails as itself: no relay has
    // anything to do with an address this endpoint cannot dial or a protocol it cannot name.
    let connecting = endpoint
        .connect_with_opts(peer, alpn, ConnectOptions::default())
        .await
        .map_err(|error| TransportError::Connect(error.to_string()))?;
    through_relays(
        connecting,
        HomeRelays(endpoint.home_relay_status()),
        direct,
        || route(endpoint, peer_id, &named),
    )
    .await
}

/// Runs one attempt that has been made while following what this endpoint's relays say, and
/// decides what a failure of it is.
///
/// A refusal counts only while the status shows it, so the status is read afresh wherever a
/// decision rests on it: before a relay-only endpoint gives up, after the route is read, because
/// reading it waits, and when the attempt has failed. A change in the status wakes a relay-only
/// endpoint to read it and decide again. An endpoint that can take a direct path decides nothing
/// until its attempt ends, so it does not watch.
async fn through_relays<T, S, F, R>(
    attempt: impl Future<Output = std::result::Result<T, ConnectingError>>,
    statuses: S,
    direct: bool,
    mut route: F,
) -> Result<T>
where
    S: RelayStatuses,
    F: FnMut() -> R,
    R: Future<Output = BTreeSet<RelayUrl>>,
{
    let mut followed = Followed::new(statuses);
    let mut watching = !direct;
    tokio::pin!(attempt);
    loop {
        if !direct {
            let relays = route().await;
            followed.refresh();
            // The attempt ran while the route was read, and an attempt that has ended is decided by
            // how it ended: a relay-only endpoint gives up on refusals only while its attempt is
            // still waiting on them.
            let ended =
                std::future::poll_fn(|context| Poll::Ready(attempt.as_mut().poll(context))).await;
            if let Poll::Ready(outcome) = ended {
                return decided(outcome, &mut followed, &mut route, direct).await;
            }
            if let Some((relay, refusal)) = followed.refusals().throughout(&relays) {
                return Err(refused(relay, refusal, direct));
            }
        }
        tokio::select! {
            biased;
            changed = std::future::poll_fn(|context| followed.poll_changed(context)), if watching => {
                // A status whose endpoint has gone will change no more, and the attempt ends on its
                // own.
                if !changed {
                    watching = false;
                }
            }
            outcome = &mut attempt => {
                return decided(outcome, &mut followed, &mut route, direct).await;
            }
        }
    }
}

/// Decides what an ended attempt comes to.
///
/// A connection is a connection. A failure is a relay's refusal, or a refused upgrade, only when
/// the attempt timed out before connecting and the status, as it stands now, shows a relay on its
/// route refusing this endpoint or its upgrade.
async fn decided<T, S, F, R>(
    outcome: std::result::Result<T, ConnectingError>,
    followed: &mut Followed<S>,
    route: &mut F,
    direct: bool,
) -> Result<T>
where
    S: RelayStatuses,
    F: FnMut() -> R,
    R: Future<Output = BTreeSet<RelayUrl>>,
{
    let error = match outcome {
        Ok(connected) => return Ok(connected),
        Err(error) => error,
    };
    if !timed_out_unconnected(&error) {
        return Err(TransportError::Connect(error.to_string()));
    }
    let relays = route().await;
    followed.refresh();
    Err(match followed.refusals().on(&relays) {
        Some((relay, refusal)) => refused(relay, refusal, direct),
        None => TransportError::Connect(error.to_string()),
    })
}

/// Whether an attempt that was made failed by timing out before any connection was established.
///
/// That is the only failure a relay's refusal may be reported for. Every other one says something
/// answered or something here ended the attempt: a peer that closed or reset it, a handshake that
/// failed, an endpoint that was closing.
fn timed_out_unconnected(error: &ConnectingError) -> bool {
    matches!(
        error,
        ConnectingError::ConnectionError {
            source: ConnectionError::TimedOut,
            ..
        }
    )
}

/// Returns the relays a connection to `peer` can go through: the ones its address names and the
/// ones this endpoint already holds for the peer.
async fn route(
    endpoint: &Endpoint,
    peer: EndpointId,
    named: &BTreeSet<RelayUrl>,
) -> BTreeSet<RelayUrl> {
    let mut relays = named.clone();
    if let Some(known) = endpoint.remote_info(peer).await {
        relays.extend(known.addrs().filter_map(|address| match address.addr() {
            TransportAddr::Relay(relay) => Some(relay.clone()),
            _ => None,
        }));
    }
    relays
}

/// Returns the failure `refusal`, met at `relay`, is.
///
/// A refused upgrade stays a connection that could not be established, which is what it is on the
/// wire as well: the relay never answered, so it did not refuse anything.
fn refused(relay: &RelayUrl, refusal: &Refusal, direct: bool) -> TransportError {
    match refusal {
        Refusal::Relay(reason) => {
            TransportError::RelayRefused(RelayRefusal::from_reason(relay.clone(), reason, direct))
        }
        Refusal::Upgrade(status) => TransportError::Connect(format!(
            "the network refused the WebSocket upgrade to the relay {relay} with HTTP status \
             {status}"
        )),
    }
}

/// What one relay's status shows about whether it can be used.
///
/// iroh reports a refusal only while the latest attempt to reach the relay is the one that was
/// refused. A relay it is connected to, one it is dialling again and one it last failed to reach
/// for another cause show no refusal of either kind.
#[derive(Clone, Debug, PartialEq, Eq)]
struct RelayObservation {
    relay: RelayUrl,
    /// The reason the relay gave, when it refused the endpoint's latest attempt to reach it.
    refused: Option<String>,
    /// The HTTP status the relay's WebSocket upgrade was refused with, when that is how the latest
    /// attempt to reach it ended.
    upgrade_refused: Option<u16>,
}

impl RelayObservation {
    fn of(status: &RelayStatus) -> Self {
        Self {
            relay: status.url().clone(),
            refused: status.auth_denied_reason().map(ToOwned::to_owned),
            upgrade_refused: status.last_error().and_then(|error| upgrade_refusal(error)),
        }
    }
}

/// Returns the HTTP status a relay's WebSocket upgrade was refused with, when `error` says that is
/// how an attempt to reach the relay ended.
///
/// iroh reports why an attempt failed only as a chain of errors meant to be displayed, so the chain
/// is searched for the two public types a refused upgrade appears as with the pinned iroh-relay and
/// tokio-websockets: tokio-websockets' refusal of any answer but `101 Switching Protocols`, which
/// is what an answer such as `403` produces, and iroh-relay's own unexpected-status error, which it
/// keeps for an answer that got past that check. The blocked-upgrade test reads a real refusal
/// through this, so a release that reports it differently fails there rather than here.
fn upgrade_refusal(error: &(dyn std::error::Error + 'static)) -> Option<u16> {
    use tokio_websockets::upgrade::Error as UpgradeError;

    let mut current = Some(error);
    while let Some(error) = current {
        if let Some(iroh_relay::client::ConnectError::UnexpectedUpgradeStatus { code, .. }) =
            error.downcast_ref()
        {
            return Some(code.as_u16());
        }
        if let Some(tokio_websockets::Error::Upgrade(UpgradeError::DidNotSwitchProtocols(code))) =
            error.downcast_ref()
        {
            return Some(*code);
        }
        if let Some(UpgradeError::DidNotSwitchProtocols(code)) = error.downcast_ref() {
            return Some(*code);
        }
        current = error.source();
    }
    None
}

/// Where the relay status is read from while an attempt runs.
trait RelayStatuses {
    /// Returns the status as it stands now, which is every relay it reports on.
    fn now(&mut self) -> Vec<RelayObservation>;

    /// Returns whether the status changed since it was last read, and arranges to be woken when
    /// it changes. `Ready(false)` means it never will again.
    fn poll_changed(&mut self, context: &mut Context<'_>) -> Poll<bool>;
}

/// This endpoint's home relays, as iroh reports them.
struct HomeRelays<W>(W);

impl<W: Watcher<Value = Vec<RelayStatus>>> RelayStatuses for HomeRelays<W> {
    fn now(&mut self) -> Vec<RelayObservation> {
        self.0.get().iter().map(RelayObservation::of).collect()
    }

    fn poll_changed(&mut self, context: &mut Context<'_>) -> Poll<bool> {
        self.0.poll_updated(context).map(|updated| updated.is_ok())
    }
}

/// The relay status as one attempt follows it.
///
/// The status is read only through this. A refusal counts only while the status shows it, so every
/// decision is made on a reading taken for it, and what that reading shows replaces what the
/// reading before it showed. A change in the status only wakes the attempt to read it again.
struct Followed<S> {
    statuses: S,
    refusals: Refusals,
}

impl<S: RelayStatuses> Followed<S> {
    fn new(statuses: S) -> Self {
        Self {
            statuses,
            refusals: Refusals::default(),
        }
    }

    /// Reads the status as it stands now and takes it in.
    fn refresh(&mut self) {
        let now = self.statuses.now();
        self.refusals.observe(now);
    }

    /// Waits for the status to change. `Ready(false)` means it never will again.
    fn poll_changed(&mut self, context: &mut Context<'_>) -> Poll<bool> {
        self.statuses.poll_changed(context)
    }

    /// Returns the refusals the latest reading showed.
    fn refusals(&self) -> &Refusals {
        &self.refusals
    }
}

/// Why a relay cannot be used, as its status shows.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Refusal {
    /// The relay turned this endpoint away, giving this reason.
    Relay(String),
    /// The network refused the relay's WebSocket upgrade with this HTTP status.
    Upgrade(u16),
}

/// The refusals the relay status showed when it was last read, by relay.
#[derive(Debug, Default)]
struct Refusals(BTreeMap<RelayUrl, Refusal>);

impl Refusals {
    /// Takes in the relay status as one reading shows it, which is every relay iroh reports on.
    ///
    /// A refusal counts only while the status shows it, whether the relay turned this endpoint away
    /// or the network refused the upgrade, so what this reading shows replaces whatever an earlier
    /// one showed. The status reports the latest state and can pass over the states between two
    /// readings: a relay seen refusing and then seen being dialled again may have admitted the
    /// endpoint in between, and the network may have let an upgrade through. A relay that is being
    /// dialled again, is connected, last failed for another cause or has left the status shows no
    /// refusal. A relay's own refusal is kept over a refused upgrade in the same status, because
    /// the relay answered.
    fn observe(&mut self, snapshot: impl IntoIterator<Item = RelayObservation>) {
        self.0 = snapshot
            .into_iter()
            .filter_map(|observation| {
                let refusal = match (observation.refused, observation.upgrade_refused) {
                    (Some(reason), _) => Refusal::Relay(reason),
                    (None, Some(status)) => Refusal::Upgrade(status),
                    (None, None) => return None,
                };
                Some((observation.relay, refusal))
            })
            .collect();
    }

    /// Returns the refusal to report for `route`: the first relay on it that turned this endpoint
    /// away, or else the first whose upgrade the network refused. A relay's own refusal comes first
    /// because it says what may still work.
    fn on<'a>(&'a self, route: &'a BTreeSet<RelayUrl>) -> Option<(&'a RelayUrl, &'a Refusal)> {
        let first = |kind: fn(&Refusal) -> bool| {
            route.iter().find_map(|relay| {
                self.0
                    .get(relay)
                    .filter(|refusal| kind(refusal))
                    .map(|refusal| (relay, refusal))
            })
        };
        first(|refusal| matches!(refusal, Refusal::Relay(_)))
            .or_else(|| first(|refusal| matches!(refusal, Refusal::Upgrade(_))))
    }

    /// Returns the refusal to report when the status shows every relay on `route` refusing, which
    /// leaves an endpoint with no direct transport nothing else to try.
    fn throughout<'a>(
        &'a self,
        route: &'a BTreeSet<RelayUrl>,
    ) -> Option<(&'a RelayUrl, &'a Refusal)> {
        if route.is_empty() || !route.iter().all(|relay| self.0.contains_key(relay)) {
            return None;
        }
        self.on(route)
    }
}

/// Returns the relay selection.
///
/// An empty relay list is [`RelayMode::Disabled`], not a fallback to the public map. A deployment
/// that wants no relay gets no relay. The one exception is an endpoint whose configuration says
/// that relays are added when it dials: its map starts empty and is custom, so the relays it is
/// given later are used and no public one is.
fn relay_mode(config: &EndpointConfig) -> RelayMode {
    if config.relays_disabled() {
        RelayMode::Disabled
    } else {
        RelayMode::Custom(config.relay_map())
    }
}

/// Returns the filter that decides what goes into this endpoint's public discovery record.
///
/// It is applied to the publisher rather than to the endpoint, because an endpoint-wide filter
/// would also strip the direct addresses that local network discovery exists to advertise.
fn published_addresses(config: &EndpointConfig) -> iroh::address_lookup::AddrFilter {
    use iroh::address_lookup::AddrFilter;
    match config.discovery.publisher.published_addresses {
        PublishedAddresses::RelayOnly => AddrFilter::relay_only(),
        PublishedAddresses::RelayAndDirect => AddrFilter::unfiltered(),
    }
}

fn apply_discovery(mut builder: Builder, config: &EndpointConfig) -> Result<Builder> {
    let discovery = &config.discovery;

    // This crate's own Pkarr services rather than iroh's, whose HTTP client takes the endpoint's
    // proxy but, given none, follows the environment's: these take the configuration's proxy, or
    // none.
    if let Some(url) = &discovery.pkarr_publisher_url {
        builder = builder.address_lookup(crate::pkarr::Publisher {
            server: url.clone(),
            ttl_seconds: discovery.publisher.ttl_seconds,
            republish_interval: discovery.publisher.republish_interval,
            filter: published_addresses(config),
            proxy: config.proxy_url.clone(),
        });
    }
    if let Some(url) = &discovery.pkarr_resolver_url {
        builder = builder.address_lookup(crate::pkarr::Resolver {
            server: url.clone(),
            proxy: config.proxy_url.clone(),
        });
    }
    if let Some(origin) = &discovery.dns_origin {
        builder = builder.address_lookup(iroh::address_lookup::DnsAddressLookup::builder(
            origin.clone(),
        ));
    }
    if discovery.local_discovery {
        // A local network advertisement is direct addresses by definition, and the local network is
        // not the public record the relay-only default protects.
        builder = builder.address_lookup(
            MdnsAddressLookup::builder()
                .addr_filter(iroh::address_lookup::AddrFilter::unfiltered()),
        );
    }
    if discovery.mainline_dht {
        builder = builder.address_lookup(
            DhtAddressLookup::builder()
                .ttl(discovery.publisher.ttl_seconds)
                .republish_delay(discovery.publisher.republish_interval)
                .addr_filter(published_addresses(config)),
        );
    }
    Ok(builder)
}

/// Returns the resolver of an endpoint that asks `address` and no other name server: not the
/// system's, and not the public ones its lookups fall back to.
fn only_asking(address: std::net::SocketAddr) -> iroh::dns::DnsResolver {
    iroh::dns::DnsResolver::builder()
        .add_nameserver_config(
            iroh::dns::NameserverConfig::udp(address.ip()).with_port(address.port()),
        )
        .disable_fallback()
        .build()
}

/// The public resolvers this endpoint's lookups fall back to, each as its IPv4 and IPv6 primary
/// addresses and then its secondary ones.
///
/// They are the three iroh falls back to (n0-dns-resolver 0.1.0's `public_resolvers`: Cloudflare,
/// Google and Quad9), whose certificates name these addresses, so DNS over TLS verifies without a
/// server name.
const PUBLIC_RESOLVERS: [[IpAddr; 4]; 3] = [
    [
        IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)),
        IpAddr::V6(Ipv6Addr::new(0x2606, 0x4700, 0x4700, 0, 0, 0, 0, 0x1111)),
        IpAddr::V4(Ipv4Addr::new(1, 0, 0, 1)),
        IpAddr::V6(Ipv6Addr::new(0x2606, 0x4700, 0x4700, 0, 0, 0, 0, 0x1001)),
    ],
    [
        IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)),
        IpAddr::V6(Ipv6Addr::new(0x2001, 0x4860, 0x4860, 0, 0, 0, 0, 0x8888)),
        IpAddr::V4(Ipv4Addr::new(8, 8, 4, 4)),
        IpAddr::V6(Ipv6Addr::new(0x2001, 0x4860, 0x4860, 0, 0, 0, 0, 0x8844)),
    ],
    [
        IpAddr::V4(Ipv4Addr::new(9, 9, 9, 9)),
        IpAddr::V6(Ipv6Addr::new(0x2620, 0x00fe, 0, 0, 0, 0, 0, 0x00fe)),
        IpAddr::V4(Ipv4Addr::new(149, 112, 112, 112)),
        IpAddr::V6(Ipv6Addr::new(0x2620, 0x00fe, 0, 0, 0, 0, 0, 0x0009)),
    ],
];

/// Returns the resolver this endpoint looks names up with: the system's configuration, and behind
/// it the public resolvers over plain DNS and DNS over TLS.
///
/// iroh's own resolver has the same two tiers, but its fallback also asks over DNS over HTTPS, and
/// that client follows `HTTPS_PROXY` and `ALL_PROXY` whether or not a proxy is selected. This one
/// speaks no HTTP, so no proxy variable moves a lookup. (On Windows the system's configuration
/// includes the hosts file, which the resolver reads under `SystemRoot`.) DNS over TLS verifies
/// against the same anchors as the relay, and like the rest of the lookup it goes directly.
fn dns_resolver(ca_tls: &CaTlsConfig) -> Result<iroh::dns::DnsResolver> {
    let tls = ca_tls
        .client_config(iroh_relay::tls::default_provider())
        .map_err(|error| TransportError::Configuration {
            what: "dns".to_owned(),
            kind: "DNS resolver",
            reason: error.to_string(),
        })?;
    Ok(iroh::dns::DnsResolver::builder()
        .with_system_defaults()
        .fallback_nameserver_configs(fallback_nameservers())
        .tls_client_config(tls)
        .build())
}

/// Returns the fallback tier in iroh's own order, with DNS over TLS where iroh has DNS over HTTPS.
///
/// Plain entries go round the providers, primary addresses first, and one encrypted entry per
/// provider sits after the first two, inside the first wave of queries, so on a network that
/// filters port 53 the encrypted ones are already racing. A plain entry asks over UDP and asks
/// again over TCP when an answer is truncated or does not come.
fn fallback_nameservers() -> Vec<iroh::dns::NameserverConfig> {
    use iroh::dns::NameserverConfig;

    let mut servers: Vec<NameserverConfig> = (0..4)
        .flat_map(|index| {
            PUBLIC_RESOLVERS
                .iter()
                .map(move |provider| NameserverConfig::udp(provider[index]))
        })
        .collect();
    servers.splice(
        2..2,
        PUBLIC_RESOLVERS
            .iter()
            .map(|provider| NameserverConfig::tls(provider[0])),
    );
    servers
}

/// The bidirectional streams a peer may open on a connection that is not authorised yet: the one
/// the handshake runs on, which is the control stream once the connection is authorised.
const UNAUTHORISED_BIDI_STREAMS: u32 = 1;

/// How many bidirectional streams a peer may have open on one authorised connection to a host that
/// lets it hold `max_bulk_streams` bulk streams and `max_input_streams` input streams: the control
/// stream, the bulk streams, the input streams, the streams whose headers are being read
/// ([`MAX_PENDING_HEADERS`]) and one more, so that a stream the peer opens as another ends is not
/// refused for the moment the old one's end takes to reach it. An input stream lives as long as
/// the attachment it types into, so it holds a place for good where a header's place is for a
/// moment; the places for headers are therefore not shared with it.
const fn max_peer_bidi_streams(max_bulk_streams: usize, max_input_streams: usize) -> u32 {
    let streams = (max_bulk_streams as u64)
        .saturating_add(max_input_streams as u64)
        .saturating_add(1 + MAX_PENDING_HEADERS as u64 + 1);
    if streams > u32::MAX as u64 {
        u32::MAX
    } else {
        streams as u32
    }
}

/// Lets the peer of a connection open the streams a device's transfers and typing need.
///
/// A connection starts with room for one bidirectional stream ([`transport_config`]); this raises
/// it to [`max_peer_bidi_streams`]; a host that takes no input stream passes none. The listener
/// calls it when the host first reads its data streams, which is not when the connection is
/// authorised: the listener cannot know when the host has finished its own check of the device, so
/// where that first read falls relative to the check is the host's to arrange. The library grants
/// the difference at once, and a stream the peer tried to open in the meantime waits for that
/// credit and is opened when it arrives.
pub(crate) fn allow_data_streams(
    connection: &Connection,
    max_bulk_streams: usize,
    max_input_streams: usize,
) {
    connection.set_max_concurrent_bi_streams(VarInt::from_u32(max_peer_bidi_streams(
        max_bulk_streams,
        max_input_streams,
    )));
}

/// Takes the peer's stream limit back to the control stream's one.
///
/// The credit the library has already allocated to the peer stays with it, and any of it not yet
/// sent is still sent. The library gives no new credit for a stream that ends while the number of
/// the peer's streams is at or above the limit: the peer can use what was allocated to it and no
/// more. The listener calls it when the host drops its receiver of data streams.
pub(crate) fn withdraw_data_streams(connection: &Connection) {
    connection.set_max_concurrent_bi_streams(VarInt::from_u32(UNAUTHORISED_BIDI_STREAMS));
}

/// Returns the transport configuration every KalaReach peer connection uses, for an endpoint whose
/// peers may open `incoming_bidi_streams` bidirectional streams on a connection.
///
/// The keepalive and the idle timeout are the section 23 values. Setting them here rather than per
/// connection means a connection cannot be opened without them.
///
/// The streams a peer may open are bounded here too, because the library's default is a hundred of
/// each kind and a connection that has not been authorised yet can hold them, up to 64 such
/// connections at once. The product uses no unidirectional stream, so a peer may open none. A
/// listening endpoint starts every connection with one bidirectional stream
/// ([`UNAUTHORISED_BIDI_STREAMS`]) and raises it when a host that takes data streams first reads
/// them ([`allow_data_streams`]). A host that reads only after its own check of the device, as its
/// documentation asks, leaves a peer that is not yet admitted holding one stream's buffer and not
/// ten, or fourteen for a host that takes input streams; a host that reads sooner gives the peer
/// that many from that read. An endpoint that only dials starts at none: a host opens no stream
/// to a client. What an authorised connection can hold is then at most [`max_peer_bidi_streams`]
/// streams, each up to the library's per-stream receive window of 1.25 MB, and one decoded frame
/// for each stream whose frame is being read. A finite connection-wide receive window, if one is
/// ever set, has to stay above that product, or a stalled data stream could take the credit the
/// control stream needs.
fn transport_config(incoming_bidi_streams: u32) -> QuicTransportConfig {
    let idle_timeout = IDLE_TIMEOUT
        .try_into()
        .expect("the 30-second inactivity threshold fits an idle timeout");
    QuicTransportConfig::builder()
        .keep_alive_interval(KEEPALIVE)
        .max_idle_timeout(Some(idle_timeout))
        .max_concurrent_uni_streams(VarInt::from_u32(0))
        .max_concurrent_bidi_streams(VarInt::from_u32(incoming_bidi_streams))
        // The product sends and reads no QUIC datagram, and neither does iroh 1.4.1 on a
        // connection: its own datagrams are relay packets, which are not QUIC datagrams, and the
        // library's datagram frames are only sent by a caller of `send_datagram`. Left on, the
        // library keeps the datagrams a peer sends, up to a stream's receive window, for as long as
        // the connection stands, and nothing reads them. With no buffer the endpoint does not
        // tell its peer that it takes datagrams, so a peer finds no size one may have, and a
        // datagram it sends anyway ends the connection.
        .datagram_receive_buffer_size(None)
        // Section 9's 8 MiB bounded send queue per peer, enforced by the connection itself rather
        // than only by the application's own accounting: past this, a write waits instead of
        // handing more bytes to a queue nothing can drain.
        .send_window(MAX_SEND_QUEUE_BYTES as u64)
        // One datagram per send. Some kernels refuse a segmented send on some devices and routes,
        // for example Linux before 6.11 on a device without transmit checksum offload (the Android
        // emulator's Wi-Fi, some phones' cellular and Wi-Fi drivers, some Linux NICs), Linux on an
        // IPsec policy route, and some older Windows versions, which report segmentation support
        // and then refuse a segmented send. The socket layer then stops batching, but iroh 1.4.1
        // reads its limit once, when a connection is created, so a connection already open keeps
        // asking for batches that are all refused: whenever it has more than one datagram to send
        // at a time its stream data can stall for tens of seconds, or for good, while single
        // datagrams still pass (iroh issues 4555 and 4647).
        //
        // Removal condition: when an iroh release this project takes reads the segmentation limit
        // after a refused send, turn offload back on, keep `tests/segmentation.rs` with its product
        // assertion changed to expect the batches its control connection shows, and update the
        // transport guide's "Datagrams" bullet.
        .enable_segmentation_offload(false)
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scheduler::DEFAULT_MAX_BULK_STREAMS;

    /// KR-REQ-26.14: the endpoint's lookups fall back to the public resolvers over plain DNS and DNS
    /// over TLS, in iroh's order, and to nothing that speaks HTTP.
    #[test]
    fn the_dns_fallback_is_the_public_resolvers_without_http() {
        use iroh::dns::NameserverConfig;

        let servers = fallback_nameservers();
        assert_eq!(
            servers.len(),
            15,
            "twelve plain entries and three encrypted"
        );
        for server in &servers {
            let described = format!("{server:?}");
            assert!(!described.contains("Https"), "{described}");
        }
        let v4 = |a, b, c, d| IpAddr::V4(Ipv4Addr::new(a, b, c, d));
        assert_eq!(
            servers[..6],
            [
                NameserverConfig::udp(v4(1, 1, 1, 1)),
                NameserverConfig::udp(v4(8, 8, 8, 8)),
                NameserverConfig::tls(v4(1, 1, 1, 1)),
                NameserverConfig::tls(v4(8, 8, 8, 8)),
                NameserverConfig::tls(v4(9, 9, 9, 9)),
                NameserverConfig::udp(v4(9, 9, 9, 9)),
            ]
        );
    }

    /// KR-REQ-26.14: an endpoint looks names up with that resolver. Its fallback asks the public
    /// resolvers over DNS over TLS, and never over HTTPS, whose client would follow the
    /// environment's proxy variables.
    #[tokio::test]
    async fn an_endpoint_looks_names_up_with_no_http_client() {
        let identity = TransportIdentityKeyPair::generate().expect("a transport identity");
        let endpoint = bind_listener(&EndpointConfig::default(), &identity)
            .await
            .expect("an endpoint");
        let described = format!("{:?}", endpoint.dns_resolver().expect("a resolver"));
        endpoint.close().await;
        assert!(
            described.contains("protocol: Tls"),
            "the fallback asks the public resolvers over DNS over TLS"
        );
        assert!(
            !described.contains("protocol: Https"),
            "the fallback asks a resolver over HTTPS"
        );
    }

    /// KR-REQ-23.09: the transport ALPN is the stable `kalareach`.
    #[test]
    fn the_alpn_is_the_stable_one() {
        assert_eq!(ALPN, b"kalareach");
    }

    /// A peer may open the control stream, the bulk streams and input streams the endpoint allows,
    /// the streams whose headers are being read and one more, and a bound near the largest `usize`
    /// does not wrap to a small one, which would leave the peer unable to open the control stream.
    #[test]
    fn the_stream_limit_is_the_control_stream_the_bulk_streams_and_the_header_places() {
        assert_eq!(max_peer_bidi_streams(DEFAULT_MAX_BULK_STREAMS, 0), 10);
        assert_eq!(max_peer_bidi_streams(8, 0), 14);
        assert_eq!(max_peer_bidi_streams(DEFAULT_MAX_BULK_STREAMS, 4), 14);
        assert_eq!(max_peer_bidi_streams(usize::MAX, 0), u32::MAX);
        assert_eq!(max_peer_bidi_streams(usize::MAX - 3, 0), u32::MAX);
        assert_eq!(max_peer_bidi_streams(4, usize::MAX), u32::MAX);
        assert_eq!(max_peer_bidi_streams(usize::MAX, usize::MAX), u32::MAX);
    }

    /// KR-REQ-23.22: the transport configuration every connection is opened with carries the
    /// ten-second keepalive and the thirty-second inactivity threshold.
    #[test]
    fn the_keepalive_and_idle_timeout_are_the_specified_values() {
        assert_eq!(KEEPALIVE, Duration::from_secs(10));
        assert_eq!(IDLE_TIMEOUT, Duration::from_secs(30));
    }

    /// KR-REQ-10.02: without a selected relay the endpoint relays nothing.
    #[test]
    fn an_unselected_relay_map_disables_relaying() {
        let config = EndpointConfig::default();
        assert_eq!(relay_mode(&config), RelayMode::Disabled);
    }

    /// KR-REQ-10.02: the relay map holds the selected relays and nothing else.
    #[test]
    fn a_selected_relay_map_is_custom_and_holds_only_what_was_selected() {
        let config = EndpointConfig {
            relay_urls: vec!["https://relay.kala.to".parse().expect("a relay URL")],
            ..EndpointConfig::default()
        };
        let RelayMode::Custom(map) = relay_mode(&config) else {
            panic!("a selected relay map is custom");
        };
        assert_eq!(map.len(), 1);
    }

    /// KR-REQ-10.02: an endpoint that adds relays when it dials starts with a custom map that holds
    /// none, which is not the disabled mode, and it may take the relay-only form that a disabled
    /// map refuses.
    #[tokio::test]
    async fn an_empty_map_that_relays_are_added_to_is_custom_and_not_disabled() {
        let config = EndpointConfig {
            relays_added_on_dial: true,
            ..EndpointConfig::default()
        };
        assert!(!config.relays_disabled());
        let RelayMode::Custom(map) = relay_mode(&config) else {
            panic!("an empty map that relays are added to is custom");
        };
        assert!(map.is_empty());

        let identity = TransportIdentityKeyPair::generate().expect("a transport identity");
        let relay_only = EndpointConfig {
            relay_only: true,
            ..config
        };
        let endpoint = bind_dialer(&relay_only, &identity)
            .await
            .expect("a relay-only endpoint with an empty map");
        endpoint.close().await;
    }

    /// KR-REQ-17.43: the relay mode an endpoint is built with is a custom map of exactly the
    /// selected relays: every one of them, nothing else, and never the public default or staging
    /// map.
    #[test]
    fn the_relay_mode_is_a_custom_map_of_exactly_the_selected_relays() {
        let selected: Vec<iroh::RelayUrl> = [
            "https://relay-1.reach.kala.to",
            "https://relay-2.reach.kala.to",
        ]
        .into_iter()
        .map(|url| url.parse().expect("a relay URL"))
        .collect();
        let config = EndpointConfig {
            relay_urls: selected.clone(),
            ..EndpointConfig::default()
        };
        let mode = relay_mode(&config);
        assert_ne!(mode, RelayMode::Default);
        assert_ne!(mode, RelayMode::Staging);
        let RelayMode::Custom(map) = mode else {
            panic!("a selected relay map is custom");
        };
        assert_eq!(
            map.urls::<std::collections::BTreeSet<_>>(),
            selected
                .into_iter()
                .collect::<std::collections::BTreeSet<_>>()
        );
    }

    /// Whether this machine can bind a socket on `addr` at all.
    ///
    /// An IPv6 loopback bind needs IPv6, which a host can have switched off. Such a host has no
    /// IPv6 socket to leave open either, so the family it lacks is the one leg with nothing to show.
    fn bindable(addr: std::net::SocketAddr) -> bool {
        std::net::UdpSocket::bind(addr).is_ok()
    }

    /// An endpoint given a loopback bind address listens on the loopback and nowhere else, in
    /// either address family. Every socket it binds is a loopback socket: the unspecified
    /// socket iroh binds by default for the *other* family is not left listening on every
    /// interface beside the one that was asked for.
    #[tokio::test]
    async fn a_loopback_bind_address_binds_only_loopback_sockets() {
        let identity = TransportIdentityKeyPair::generate().expect("a transport identity");
        for loopback in ["127.0.0.1:0", "[::1]:0"] {
            let addr: std::net::SocketAddr = loopback.parse().expect("a loopback address");
            if !bindable(addr) {
                eprintln!(
                    "not exercised: {loopback} cannot be bound on this machine, so that leg did not run"
                );
                continue;
            }
            let config = EndpointConfig {
                bind_addr: Some(addr),
                ..EndpointConfig::default()
            };
            for accept in [true, false] {
                let endpoint = bind(&config, &identity, accept, None)
                    .await
                    .expect("an endpoint");
                let sockets = endpoint.bound_sockets();
                assert!(
                    !sockets.is_empty(),
                    "an endpoint bound to {loopback} has a socket"
                );
                assert!(
                    sockets.iter().all(|socket| socket.ip().is_loopback()),
                    "every socket an endpoint bound to {loopback} holds is a loopback socket: \
                     {sockets:?}"
                );
                eprintln!("{loopback}: bound {sockets:?}");
                endpoint.close().await;
            }
        }
    }

    /// A relay-only endpoint holds no IP socket at all, even when a bind address is named, because
    /// the bind address is applied before the IP transports are removed.
    #[tokio::test]
    async fn a_relay_only_endpoint_binds_no_ip_socket_even_with_a_bind_address() {
        let identity = TransportIdentityKeyPair::generate().expect("a transport identity");
        let config = EndpointConfig {
            relay_urls: vec![
                "https://relay.example.invalid"
                    .parse()
                    .expect("a relay URL"),
            ],
            bind_addr: Some("127.0.0.1:0".parse().expect("a loopback address")),
            relay_only: true,
            ..EndpointConfig::default()
        };
        let endpoint = bind_dialer(&config, &identity).await.expect("an endpoint");
        assert_eq!(endpoint.bound_sockets(), Vec::<std::net::SocketAddr>::new());
        endpoint.close().await;
    }

    fn relay(name: &str) -> RelayUrl {
        format!("https://{name}.reach.kala.to")
            .parse()
            .expect("a relay URL")
    }

    /// A relay that turned the endpoint away with `reason` on the latest attempt.
    fn refusing(name: &str, reason: &str) -> RelayObservation {
        RelayObservation {
            relay: relay(name),
            refused: Some(reason.to_owned()),
            upgrade_refused: None,
        }
    }

    /// A relay whose WebSocket upgrade the network refused with `status` on the latest attempt.
    fn blocked(name: &str, status: u16) -> RelayObservation {
        RelayObservation {
            relay: relay(name),
            refused: None,
            upgrade_refused: Some(status),
        }
    }

    /// The refusal a relay gives when the allowance is spent, as [`refusing`] observes it.
    fn spent() -> Refusal {
        Refusal::Relay("allowance_spent: spent".to_owned())
    }

    fn relays(names: &[&str]) -> BTreeSet<RelayUrl> {
        names.iter().map(|name| relay(name)).collect()
    }

    /// An error that wraps another, as the chain iroh keeps for a failed attempt does.
    #[derive(Debug)]
    struct Wrapping(Box<dyn std::error::Error + Send + Sync + 'static>);

    impl std::fmt::Display for Wrapping {
        fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("the attempt failed")
        }
    }

    impl std::error::Error for Wrapping {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            Some(self.0.as_ref())
        }
    }

    /// KR-REQ-10.02: the status a refused upgrade was answered with is found wherever the chain of
    /// errors that ended the attempt holds it, in either form the pinned libraries report it in,
    /// and nothing else in a chain is read as one.
    #[test]
    fn a_refused_upgrade_is_found_in_the_chain_that_ended_the_attempt() {
        let websocket = || {
            tokio_websockets::Error::Upgrade(
                tokio_websockets::upgrade::Error::DidNotSwitchProtocols(403),
            )
        };
        assert_eq!(upgrade_refusal(&websocket()), Some(403));
        assert_eq!(
            upgrade_refusal(&Wrapping(Box::new(Wrapping(Box::new(websocket()))))),
            Some(403)
        );
        assert_eq!(
            upgrade_refusal(&Wrapping(Box::new(
                tokio_websockets::upgrade::Error::DidNotSwitchProtocols(407)
            ))),
            Some(407)
        );
        for other in [
            Wrapping(Box::new(std::io::Error::from(
                std::io::ErrorKind::ConnectionRefused,
            ))),
            Wrapping(Box::new(tokio_websockets::Error::Upgrade(
                tokio_websockets::upgrade::Error::WrongWebSocketAccept,
            ))),
        ] {
            assert_eq!(upgrade_refusal(&other), None, "{other:?}");
        }
    }

    /// KR-REQ-10.02: a refused upgrade is a connection's reason under the rules a refusal is, and
    /// it stays a connection that could not be established, naming the relay and the status: the
    /// relay never answered, so it is not the relay's refusal.
    #[tokio::test]
    async fn a_refused_upgrade_is_the_reason_a_timed_out_attempt_names() {
        let status = Scripted::default();
        status.set(vec![blocked("relay-1", 403)]);
        let error = through_relays(
            async { Err::<(), _>(timed_out()) },
            status.reader(),
            true,
            || async { relays(&["relay-1"]) },
        )
        .await
        .expect_err("the attempt failed");
        let TransportError::Connect(message) = &error else {
            panic!("a refused upgrade is a connection that could not be established: {error}");
        };
        assert_eq!(
            message,
            "the network refused the WebSocket upgrade to the relay \
             https://relay-1.reach.kala.to/ with HTTP status 403"
        );
        assert_eq!(
            error.to_protocol_error().code,
            kr_protocol::error::ErrorCode::ResourceUnavailable
        );
    }

    /// KR-REQ-10.02: an endpoint with no direct transport stops at once when no relay on its route
    /// can be used, whether the relay refused it or the network refused the upgrade. A relay's own
    /// refusal is the one reported when the route holds both, and a route whose only relays could
    /// not be upgraded to is reported as that.
    #[tokio::test]
    async fn a_relay_only_endpoint_whose_route_cannot_be_used_stops_at_once() {
        let status = Scripted::default();
        status.set(vec![blocked("relay-1", 403)]);
        let error = through_relays(
            std::future::pending::<std::result::Result<(), ConnectingError>>(),
            status.reader(),
            false,
            || async { relays(&["relay-1"]) },
        )
        .await
        .expect_err("a route that cannot be used");
        assert!(
            matches!(&error, TransportError::Connect(message) if message.contains("403")),
            "{error}"
        );

        let status = Scripted::default();
        status.set(vec![
            blocked("relay-1", 403),
            refusing("relay-2", "stopping: this relay is stopping"),
        ]);
        let error = through_relays(
            std::future::pending::<std::result::Result<(), ConnectingError>>(),
            status.reader(),
            false,
            || async { relays(&["relay-1", "relay-2"]) },
        )
        .await
        .expect_err("a route that cannot be used");
        assert!(
            matches!(&error, TransportError::RelayRefused(refusal)
                if refusal.relay == relay("relay-2")),
            "{error}"
        );
    }

    /// KR-REQ-10.02: a refused upgrade counts only while the status shows it. It ends when the
    /// relay is dialled again, when the relay admits the endpoint and when the latest attempt
    /// failed for another cause. A relay that cannot be upgraded to is still waited for while
    /// another relay on the route might carry the attempt.
    #[test]
    fn a_refused_upgrade_counts_only_while_the_status_shows_it() {
        let only = relays(&["relay-1"]);
        let upgrade = Refusal::Upgrade(403);
        let mut refusals = Refusals::default();
        refusals.observe([blocked("relay-1", 403)]);
        assert_eq!(refusals.on(&only), Some((&relay("relay-1"), &upgrade)));
        assert_eq!(refusals.throughout(&relays(&["relay-1", "relay-2"])), None);

        refusals.observe([redialling("relay-1")]);
        assert_eq!(refusals.on(&only), None, "the relay is being dialled again");

        refusals.observe([blocked("relay-1", 403)]);
        refusals.observe([RelayObservation {
            upgrade_refused: None,
            ..blocked("relay-1", 403)
        }]);
        assert_eq!(refusals.on(&only), None, "it failed for another cause");

        refusals.observe([blocked("relay-1", 403)]);
        refusals.observe([admitted("relay-1")]);
        assert_eq!(refusals.on(&only), None, "the relay was reached");
    }

    /// KR-REQ-10.02: a refused upgrade the status has moved past is not the reason an attempt
    /// failed. The status can pass over a successful attempt and the failure after it, so a relay
    /// seen refused and then seen being dialled again is not reported as refusing when the
    /// attempt times out.
    #[tokio::test]
    async fn a_refused_upgrade_the_status_moved_past_is_not_the_reason() {
        let status = Scripted::default();
        status.set(vec![blocked("relay-1", 403)]);
        let setter = status.clone();
        let error = through_relays(
            async move {
                setter.set(vec![redialling("relay-1")]);
                tokio::task::yield_now().await;
                Err::<(), _>(timed_out())
            },
            status.reader(),
            true,
            || async { relays(&["relay-1"]) },
        )
        .await
        .expect_err("the attempt failed");
        assert!(
            matches!(&error, TransportError::Connect(message) if !message.contains("upgrade")),
            "{error}"
        );
    }

    /// KR-REQ-10.02: an endpoint that can take a direct path is not cut off by a refused upgrade.
    /// Its attempt runs on while every relay on the route refuses the upgrade, and a connection it
    /// makes, as a direct path makes one, is a connection.
    #[tokio::test]
    async fn a_refused_upgrade_leaves_an_endpoint_with_a_direct_path_trying() {
        let status = Scripted::default();
        status.set(vec![blocked("relay-1", 403)]);
        let connected = through_relays(
            async {
                for _ in 0..8 {
                    tokio::task::yield_now().await;
                }
                Ok::<_, ConnectingError>("a connection")
            },
            status.reader(),
            true,
            || async { relays(&["relay-1"]) },
        )
        .await;
        assert_eq!(connected.ok(), Some("a connection"));
    }

    /// KR-REQ-17.40: a refusal is a connection's reason only when the relay that gave it is on
    /// that connection's route. A home relay that refused this endpoint says nothing about a route
    /// through another relay, and a route with a relay left that did not refuse is not refused
    /// throughout, so an endpoint with no direct transport still waits for that relay.
    #[test]
    fn a_refusal_counts_only_for_a_relay_on_the_route() {
        let mut refusals = Refusals::default();
        refusals.observe([refusing("relay-1", "allowance_spent: spent")]);

        assert_eq!(refusals.on(&relays(&["relay-2"])), None);
        assert_eq!(refusals.throughout(&relays(&["relay-2"])), None);
        assert_eq!(refusals.throughout(&relays(&[])), None);

        let only = relays(&["relay-1"]);
        assert_eq!(refusals.on(&only), Some((&relay("relay-1"), &spent())));
        assert_eq!(
            refusals.throughout(&only),
            Some((&relay("relay-1"), &spent()))
        );

        let both = relays(&["relay-1", "relay-2"]);
        assert_eq!(
            refusals.on(&both),
            Some((&relay("relay-1"), &spent())),
            "a failed attempt through both is reported as the refusal it met"
        );
        assert_eq!(
            refusals.throughout(&both),
            None,
            "the relay that did not refuse can still carry the attempt"
        );

        refusals.observe([
            refusing("relay-1", "allowance_spent: spent"),
            refusing("relay-2", "stopping: this relay is stopping"),
        ]);
        assert_eq!(
            refusals.throughout(&both),
            Some((&relay("relay-1"), &spent()))
        );
    }

    /// KR-REQ-17.40: a relay's own refusal counts only while the status shows it, as a refused
    /// upgrade does. The status reports the latest state and can pass over an admission between two
    /// readings, so a relay seen refusing and then seen being dialled again may have admitted the
    /// endpoint in between. The refusal ends when the relay is dialled again, when the latest
    /// attempt failed for another cause and when the relay admits the endpoint.
    #[test]
    fn a_refusal_counts_only_while_the_status_shows_it() {
        let only = relays(&["relay-1"]);
        let mut refusals = Refusals::default();
        refusals.observe([refusing("relay-1", "allowance_spent: spent")]);
        assert_eq!(refusals.on(&only), Some((&relay("relay-1"), &spent())));

        refusals.observe([redialling("relay-1")]);
        assert_eq!(
            refusals.on(&only),
            None,
            "a relay being dialled again may have admitted the endpoint since it refused"
        );

        refusals.observe([refusing("relay-1", "allowance_spent: spent")]);
        refusals.observe([RelayObservation {
            refused: None,
            ..refusing("relay-1", "allowance_spent: spent")
        }]);
        assert_eq!(
            refusals.on(&only),
            None,
            "a relay that cannot be reached is not refusing"
        );

        refusals.observe([refusing("relay-1", "allowance_spent: spent")]);
        refusals.observe([admitted("relay-1")]);
        assert_eq!(
            refusals.on(&only),
            None,
            "a relay that admits the endpoint is not refusing"
        );
    }

    /// KR-REQ-17.40: a refusal ends once its relay leaves the status. iroh reports on the home
    /// relays it has now, so once another relay is home nothing the first one says is shown.
    #[test]
    fn a_refusal_is_forgotten_once_its_relay_leaves_the_status() {
        let first = relays(&["relay-1"]);
        let mut refusals = Refusals::default();
        refusals.observe([refusing("relay-1", "allowance_spent: spent")]);
        refusals.observe([redialling("relay-2")]);
        assert_eq!(refusals.on(&first), None, "another relay became home");

        refusals.observe([refusing("relay-1", "allowance_spent: spent")]);
        refusals.observe([]);
        assert_eq!(refusals.on(&first), None, "no relay is home");
    }

    /// A relay the endpoint is connected to, whose status shows no refusal.
    fn admitted(name: &str) -> RelayObservation {
        RelayObservation {
            relay: relay(name),
            refused: None,
            upgrade_refused: None,
        }
    }

    fn timed_out() -> ConnectingError {
        ConnectingError::from(ConnectionError::TimedOut)
    }

    /// A relay the endpoint is dialling again, whose status shows no refusal whatever the relay
    /// said before.
    fn redialling(name: &str) -> RelayObservation {
        RelayObservation {
            relay: relay(name),
            refused: None,
            upgrade_refused: None,
        }
    }

    /// A relay status a test changes at the moment it chooses.
    ///
    /// Each change wakes the reader, as iroh's watcher does. A read of the status as it stands
    /// passes over every change made since the last one, so a test that changes the status twice
    /// before it is read makes the first value one no reading sees.
    #[derive(Clone, Default)]
    struct Scripted(std::sync::Arc<std::sync::Mutex<ScriptedState>>);

    #[derive(Default)]
    struct ScriptedState {
        current: Vec<RelayObservation>,
        changes: std::collections::VecDeque<Vec<RelayObservation>>,
        waker: Option<std::task::Waker>,
    }

    impl Scripted {
        /// Changes the status to `value`.
        fn set(&self, value: Vec<RelayObservation>) {
            let mut state = self.0.lock().expect("the scripted status");
            state.changes.push_back(value);
            if let Some(waker) = state.waker.take() {
                waker.wake();
            }
        }

        fn reader(&self) -> ScriptedReader {
            ScriptedReader(self.clone())
        }
    }

    /// The reading end of a scripted status.
    struct ScriptedReader(Scripted);

    impl RelayStatuses for ScriptedReader {
        fn now(&mut self) -> Vec<RelayObservation> {
            let mut state = self.0.0.lock().expect("the scripted status");
            while let Some(value) = state.changes.pop_front() {
                state.current = value;
            }
            state.current.clone()
        }

        fn poll_changed(&mut self, context: &mut Context<'_>) -> Poll<bool> {
            let mut state = self.0.0.lock().expect("the scripted status");
            match state.changes.pop_front() {
                Some(value) => {
                    state.current = value;
                    Poll::Ready(true)
                }
                None => {
                    state.waker = Some(context.waker().clone());
                    Poll::Pending
                }
            }
        }
    }

    /// KR-REQ-17.40: a relay's own refusal the status has moved past is not the reason an attempt
    /// failed. The status reports only the latest state and can pass over an admission between two
    /// readings, so a relay seen refusing and then seen being dialled again may have admitted this
    /// endpoint in between, and its refusal is not reported when the attempt times out.
    #[tokio::test]
    async fn a_refusal_the_status_moved_past_is_not_the_reason() {
        let status = Scripted::default();
        status.set(vec![refusing("relay-1", "allowance_spent: spent")]);
        let setter = status.clone();
        let error = through_relays(
            async move {
                // The relay admitted the endpoint and the connection ended again, and no reading
                // saw either: the next one sees the relay being dialled again.
                setter.set(vec![redialling("relay-1")]);
                tokio::task::yield_now().await;
                Err::<(), _>(timed_out())
            },
            status.reader(),
            true,
            || async { relays(&["relay-1"]) },
        )
        .await
        .expect_err("the attempt failed");
        assert!(matches!(error, TransportError::Connect(_)), "{error}");
    }

    /// KR-REQ-17.40: a relay-only endpoint gives up only when one reading shows every relay on its
    /// route refusing it. The first relay refused and was then seen being dialled again, and the
    /// second began refusing, so the first one's earlier refusal does not stop the endpoint: its
    /// attempt runs to its end, and the failure is the refusal the status shows then.
    #[tokio::test]
    async fn a_relay_only_endpoint_stops_only_on_refusals_one_reading_shows() {
        let status = Scripted::default();
        status.set(vec![
            refusing("relay-1", "allowance_spent: spent"),
            admitted("relay-2"),
        ]);
        let setter = status.clone();
        let error = through_relays(
            async move {
                setter.set(vec![
                    redialling("relay-1"),
                    refusing("relay-2", "stopping: this relay is stopping"),
                ]);
                // Waiting twice keeps the attempt going while the endpoint reads the status again.
                tokio::task::yield_now().await;
                tokio::task::yield_now().await;
                Err::<(), _>(timed_out())
            },
            status.reader(),
            false,
            || async { relays(&["relay-1", "relay-2"]) },
        )
        .await
        .expect_err("the attempt failed");
        assert!(
            matches!(&error, TransportError::RelayRefused(refusal)
                if refusal.relay == relay("relay-2")
                    && refusal.kind == crate::error::RelayRefusalKind::Stopping),
            "{error}"
        );
    }

    /// KR-REQ-17.40: a refusal the status reports at the moment the attempt fails is still the
    /// failure's reason. The attempt and the change it waited on can finish together, and the
    /// status is read again when the failure is decided rather than only when it is seen to change.
    #[tokio::test]
    async fn a_refusal_that_arrives_with_the_failure_is_still_its_reason() {
        let status = Scripted::default();
        let setter = status.clone();
        let error = through_relays(
            async move {
                setter.set(vec![refusing("relay-1", "allowance_spent: spent")]);
                Err::<(), _>(timed_out())
            },
            status.reader(),
            true,
            || async { relays(&["relay-1"]) },
        )
        .await
        .expect_err("the attempt failed");
        assert!(
            matches!(&error, TransportError::RelayRefused(refusal)
                if refusal.relay == relay("relay-1")
                    && refusal.kind == crate::error::RelayRefusalKind::AllowanceSpent),
            "{error}"
        );
    }

    /// KR-REQ-17.40: a relay that admits the endpoint by the time the attempt fails is not the
    /// failure's reason, although it refused earlier.
    #[tokio::test]
    async fn a_relay_that_admits_the_endpoint_by_the_failure_is_not_its_reason() {
        let status = Scripted::default();
        status.set(vec![refusing("relay-1", "allowance_spent: spent")]);
        let setter = status.clone();
        let error = through_relays(
            async move {
                setter.set(vec![admitted("relay-1")]);
                Err::<(), _>(timed_out())
            },
            status.reader(),
            true,
            || async { relays(&["relay-1"]) },
        )
        .await
        .expect_err("the attempt failed");
        assert!(matches!(error, TransportError::Connect(_)), "{error}");
    }

    /// KR-REQ-17.40: an endpoint with no direct transport gives up on a refusal only as the status
    /// stands after its route was read. A relay that admitted it while the route was being read is
    /// not a reason to stop.
    #[tokio::test]
    async fn a_relay_only_endpoint_reads_the_status_again_after_its_route() {
        let status = Scripted::default();
        status.set(vec![refusing("relay-1", "allowance_spent: spent")]);
        let error = through_relays(
            async { Err::<(), _>(timed_out()) },
            status.reader(),
            false,
            || {
                let setter = status.clone();
                async move {
                    setter.set(vec![admitted("relay-1")]);
                    relays(&["relay-1"])
                }
            },
        )
        .await
        .expect_err("the attempt failed");
        assert!(matches!(error, TransportError::Connect(_)), "{error}");
    }

    /// KR-REQ-17.40: an endpoint with no direct transport stops at once when every relay on its
    /// route refused it, without waiting for the attempt.
    #[tokio::test]
    async fn a_relay_only_endpoint_refused_throughout_stops_at_once() {
        let status = Scripted::default();
        status.set(vec![refusing(
            "relay-1",
            "stopping: this relay is stopping",
        )]);
        let error = through_relays(
            std::future::pending::<std::result::Result<(), ConnectingError>>(),
            status.reader(),
            false,
            || async { relays(&["relay-1"]) },
        )
        .await
        .expect_err("a refused route");
        assert!(
            matches!(&error, TransportError::RelayRefused(refusal)
                if refusal.kind == crate::error::RelayRefusalKind::Stopping),
            "{error}"
        );
    }

    /// KR-REQ-17.40: an attempt that ends while a relay-only endpoint reads its route is decided by
    /// how it ended. A connection made then is a connection, and a failure in which something
    /// answered is its own reason, although every relay on the route had refused the endpoint.
    #[tokio::test]
    async fn an_attempt_that_ends_while_the_route_is_read_is_decided_by_how_it_ended() {
        let status = Scripted::default();
        status.set(vec![refusing("relay-1", "allowance_spent: spent")]);
        let (ended, ending) = tokio::sync::oneshot::channel::<()>();
        let mut ended = Some(ended);
        let connected = through_relays(
            async move {
                let _ = ending.await;
                Ok::<_, ConnectingError>("a connection")
            },
            status.reader(),
            false,
            || {
                if let Some(ended) = ended.take() {
                    let _ = ended.send(());
                }
                async { relays(&["relay-1"]) }
            },
        )
        .await;
        assert_eq!(connected.ok(), Some("a connection"));

        let status = Scripted::default();
        status.set(vec![refusing("relay-1", "allowance_spent: spent")]);
        let (ended, ending) = tokio::sync::oneshot::channel::<()>();
        let mut ended = Some(ended);
        let error = through_relays(
            async move {
                let _ = ending.await;
                Err::<(), _>(ConnectingError::from(ConnectionError::Reset))
            },
            status.reader(),
            false,
            || {
                if let Some(ended) = ended.take() {
                    let _ = ended.send(());
                }
                async { relays(&["relay-1"]) }
            },
        )
        .await
        .expect_err("the attempt was reset");
        assert!(matches!(error, TransportError::Connect(_)), "{error}");
    }

    /// KR-REQ-17.40: a failure in which something answered is its own reason, whatever a relay on
    /// the route said. A peer that reset the attempt reached this endpoint.
    #[tokio::test]
    async fn a_failure_something_answered_is_its_own_reason() {
        let status = Scripted::default();
        status.set(vec![refusing("relay-1", "allowance_spent: spent")]);
        let error = through_relays(
            async { Err::<(), _>(ConnectingError::from(ConnectionError::Reset)) },
            status.reader(),
            true,
            || async { relays(&["relay-1"]) },
        )
        .await
        .expect_err("the attempt failed");
        assert!(matches!(error, TransportError::Connect(_)), "{error}");
    }

    /// KR-REQ-10.02: discovery is configured only when selected, apart from the relay choice.
    #[tokio::test]
    async fn a_minimal_endpoint_reaches_no_service_it_was_not_given() {
        let identity = TransportIdentityKeyPair::generate().expect("a transport identity");
        let endpoint = bind_listener(&EndpointConfig::default(), &identity)
            .await
            .expect("an endpoint");
        assert!(
            endpoint
                .address_lookup()
                .expect("address lookup services")
                .is_empty(),
            "no discovery service is configured unless one is selected"
        );
        assert_eq!(endpoint.id().as_bytes(), identity.public().as_bytes());
        endpoint.close().await;
    }

    /// An opener that opens nothing: the front is up, and no tunnel is made.
    struct NoTunnels;

    impl crate::front::TunnelOpener for NoTunnels {
        fn open<'a>(
            &'a self,
            _host: &'a str,
            _port: u16,
        ) -> futures::future::BoxFuture<
            'a,
            std::result::Result<crate::front::Tunnel, crate::front::TunnelRefusal>,
        > {
            Box::pin(async { Err(crate::front::TunnelRefusal::Failed) })
        }
    }

    /// A closer whose close waits on a gate, with the events of that close.
    struct HeldClose {
        closer: EndpointCloser,
        gate: std::sync::Arc<tokio::sync::Notify>,
        calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        /// Resolves when the close has started.
        entered: tokio::sync::oneshot::Receiver<()>,
        /// Resolves with `Ok` when the close returns, and with an error when the close's future is
        /// dropped before it returns.
        completed: tokio::sync::oneshot::Receiver<()>,
    }

    fn held_closer() -> HeldClose {
        let gate = std::sync::Arc::new(tokio::sync::Notify::new());
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (held, counted) = (std::sync::Arc::clone(&gate), std::sync::Arc::clone(&calls));
        let (started, entered) = tokio::sync::oneshot::channel();
        let (returned, completed) = tokio::sync::oneshot::channel();
        let closer = EndpointCloser::for_test(Box::new(move || {
            Box::pin(async move {
                counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let _ = started.send(());
                held.notified().await;
                let _ = returned.send(());
            })
        }));
        HeldClose {
            closer,
            gate,
            calls,
            entered,
            completed,
        }
    }

    /// KR-REQ-10.02: two callers of the close wait for the same end: the close runs once, and while
    /// it is held neither caller has returned and `closed()` reads false.
    #[tokio::test]
    async fn two_callers_of_the_close_wait_for_the_same_end() {
        let HeldClose {
            closer,
            gate,
            calls,
            entered,
            ..
        } = held_closer();
        let mut first = std::pin::pin!(closer.close());
        assert!(futures::poll!(first.as_mut()).is_pending());
        entered.await.expect("the held close starts");
        let mut second = std::pin::pin!(closer.close());
        assert!(futures::poll!(second.as_mut()).is_pending());
        // A task spawned now runs after every task the second call spawned, since the runtime runs
        // its tasks in the order they were spawned; so when it has returned, the second call's end,
        // if it started one, has been published.
        tokio::spawn(async {}).await.expect("the marker task");
        assert!(
            !closer.closed(),
            "no caller publishes an end while the held close is under way"
        );
        assert!(
            futures::poll!(first.as_mut()).is_pending()
                && futures::poll!(second.as_mut()).is_pending(),
            "neither caller has returned while the close is held"
        );
        gate.notify_one();
        first.await;
        second.await;
        assert!(closer.closed());
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the close ran once"
        );
        closer.close().await;
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "a later caller closes nothing"
        );
    }

    /// KR-REQ-10.02: a guard that is cancelled while the drain is under way leaves the close to
    /// finish, and the end is published only once the close returns.
    #[tokio::test]
    async fn a_guard_cancelled_during_the_drain_leaves_the_close_to_finish() {
        let HeldClose {
            closer,
            gate,
            entered,
            completed,
            ..
        } = held_closer();
        let login = crate::proxy::ProxyCredential::new(
            kr_crypto::secret::SecretVec::new(b"user".to_vec()),
            kr_crypto::secret::SecretVec::new(b"password".to_vec()),
        )
        .expect("a login");
        let guard = guard_proxy(&closer, &login);
        login.refuse(crate::proxy::StopKind::Refused);
        entered.await.expect("the verdict starts the close");
        drop(guard);
        tokio::task::yield_now().await;
        assert!(!closer.closed(), "the guard's end does not end the drain");
        gate.notify_one();
        // The close's future sends when the close returns, and its sender is gone when the future
        // is dropped first: the receiver answers either way, with no wait of a set length.
        let finished = completed.await.is_ok();
        assert!(finished, "the close finishes although its guard is gone");
        closer.close().await;
        assert!(closer.closed());
    }

    /// KR-REQ-10.02: a guard that is built after the verdict has started the close before it
    /// returns, with no further event and no close of the case's own: the end has started when the
    /// guard is in the caller's hands, and it completes by itself.
    #[tokio::test]
    async fn a_guard_built_after_the_verdict_starts_the_close_before_it_returns() {
        let HeldClose {
            closer,
            gate,
            calls,
            ..
        } = held_closer();
        gate.notify_one();
        let login = crate::proxy::ProxyCredential::new(
            kr_crypto::secret::SecretVec::new(b"user".to_vec()),
            kr_crypto::secret::SecretVec::new(b"password".to_vec()),
        )
        .expect("a login");
        login.refuse(crate::proxy::StopKind::Unsupported);
        let guard = guard_proxy(&closer, &login);
        assert!(
            closer.closing(),
            "the end has started when the guard is returned"
        );
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while !guard.proxy_closed() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the end completes with no close of the case's own");
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    /// KR-REQ-10.02: the endpoint takes no proxy that holds a login unless a front opens its
    /// tunnels, and the public bind functions have no owner for a front, so they take none.
    #[tokio::test]
    async fn an_endpoint_is_never_given_a_login_in_its_proxy_url() {
        let identity = TransportIdentityKeyPair::generate().expect("a transport identity");
        let login = crate::proxy::ProxyCredential::new(
            kr_crypto::secret::SecretVec::new(b"user".to_vec()),
            kr_crypto::secret::SecretVec::new(b"pw0rd-secret".to_vec()),
        )
        .expect("a login");
        let proxy: crate::config::ProxyUrl = "https://proxy.example:3128".parse().expect("a proxy");
        let config = EndpointConfig {
            proxy_url: Some(proxy.with_login(login)),
            ..EndpointConfig::default()
        };
        for refused in [
            bind_listener(&config, &identity).await.err(),
            bind_dialer(&config, &identity).await.err(),
            bind_network(&config, &identity).await.err(),
        ] {
            let refused = refused.expect("the bind is refused");
            assert!(
                matches!(refused, TransportError::Configuration { .. }),
                "{refused:?}"
            );
            assert!(!format!("{refused} {refused:?}").contains("pw0rd-secret"));
        }
    }

    /// An opener that opens one tunnel when it is armed, over an in-memory pipe whose far end it
    /// hands to the case, and refuses every other request.
    struct OneTunnel {
        armed: std::sync::atomic::AtomicBool,
        ends: tokio::sync::mpsc::UnboundedSender<tokio::io::DuplexStream>,
    }

    impl crate::front::TunnelOpener for OneTunnel {
        fn open<'a>(
            &'a self,
            _host: &'a str,
            _port: u16,
        ) -> futures::future::BoxFuture<
            'a,
            std::result::Result<crate::front::Tunnel, crate::front::TunnelRefusal>,
        > {
            Box::pin(async move {
                if !self.armed.swap(false, std::sync::atomic::Ordering::SeqCst) {
                    return Err(crate::front::TunnelRefusal::Failed);
                }
                let (near, far) = tokio::io::duplex(1024);
                let _ = self.ends.send(far);
                Ok(crate::front::Tunnel::new(near))
            })
        }
    }

    /// KR-REQ-10.02: the closer ends the front after the endpoint's own close. With the real close
    /// held at the gate the endpoint is open, the front still serves and a tunnel through it still
    /// carries bytes; after the release, at the first instant the end reads complete, the endpoint
    /// is closed, the tunnel's task is gone (its far end reads the end of the stream) and a connect
    /// to the front's port is refused by the system, and the steps ran in order. The endpoint
    /// dials nothing through the front, so the one tunnel the opener gives is the case's.
    #[tokio::test]
    async fn the_closer_ends_the_front_after_iroh_closes() {
        use futures::FutureExt as _;
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let identity = TransportIdentityKeyPair::generate().expect("a transport identity");
        let login = crate::proxy::ProxyCredential::new(
            kr_crypto::secret::SecretVec::new(b"user".to_vec()),
            kr_crypto::secret::SecretVec::new(b"password".to_vec()),
        )
        .expect("a login");
        let (ends_in, mut ends) = tokio::sync::mpsc::unbounded_channel();
        let opener = std::sync::Arc::new(OneTunnel {
            armed: std::sync::atomic::AtomicBool::new(false),
            ends: ends_in,
        });
        // The real endpoint is bound with no relay and no proxy, so nothing but this case dials the
        // front, and its one tunnel is the case's own. The front is started apart, and the closer
        // joins the two.
        let endpoint = bind_listener(&EndpointConfig::default(), &identity)
            .await
            .expect("an endpoint");
        let relays = iroh::RelayMap::from(
            "https://relay.example./"
                .parse::<iroh::RelayUrl>()
                .expect("a relay"),
        );
        let front = crate::front::RelayFront::start(opener.clone(), relays, login.verdict())
            .await
            .expect("a front");
        let closer = EndpointCloser::new(endpoint.clone(), Some(front));
        let gate = std::sync::Arc::new(tokio::sync::Notify::new());
        let entered = std::sync::Arc::new(tokio::sync::Notify::new());
        let closer = closer.with_gate({
            let (gate, entered) = (
                std::sync::Arc::clone(&gate),
                std::sync::Arc::clone(&entered),
            );
            Box::new(move || {
                Box::pin(async move {
                    entered.notify_one();
                    gate.notified().await;
                })
            })
        });
        let address = closer.front_address().expect("a front");
        let secret = closer.front_probe().expect("a front").secret();

        // One tunnel through the front, opened before the close begins.
        opener
            .armed
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let mut client = tokio::net::TcpStream::connect(address)
            .await
            .expect("the front");
        {
            use base64::Engine as _;
            let basic = base64::engine::general_purpose::STANDARD.encode(format!("kr:{secret}"));
            client
                .write_all(
                    format!(
                        "CONNECT relay.example.:443 HTTP/1.1\r\nHost: relay.example.:443\r\nProxy-Authorization: Basic {basic}\r\n\r\n"
                    )
                    .as_bytes(),
                )
                .await
                .expect("a request");
        }
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            head.push(client.read_u8().await.expect("the front's answer"));
        }
        assert!(
            String::from_utf8_lossy(&head).starts_with("HTTP/1.1 200"),
            "the front opened the tunnel: {}",
            String::from_utf8_lossy(&head)
        );
        let mut far = ends.recv().await.expect("the tunnel's far end");

        // The closing task reads the steps itself, the moment the end is published: the case's
        // body runs only after the whole chain on this runtime, so it could not see an end that
        // was published before the front was gone.
        let closing = tokio::spawn({
            let closer = closer.clone();
            async move {
                closer.close().await;
                closer.steps()
            }
        });
        entered.notified().await;
        assert!(!closer.closed() && !endpoint.is_closed());
        assert!(
            tokio::net::TcpStream::connect(address).await.is_ok(),
            "the front still serves while the close is held"
        );
        client
            .write_all(b"held")
            .await
            .expect("bytes into the tunnel");
        let mut carried = [0_u8; 4];
        far.read_exact(&mut carried)
            .await
            .expect("bytes out of the tunnel");
        assert_eq!(
            &carried, b"held",
            "the tunnel is open while the close is held"
        );

        gate.notify_one();
        assert_eq!(
            closing.await.expect("the close"),
            ["gate", "close", "front"],
            "the end is published only once the front is gone"
        );
        assert!(closer.closed() && endpoint.is_closed());
        let mut rest = [0_u8; 1];
        assert!(
            matches!(far.read(&mut rest).now_or_never(), Some(Ok(0))),
            "the tunnel's task is gone: its far end reads the end of the stream"
        );
        assert!(
            tokio::net::TcpStream::connect(address).await.is_err(),
            "a connect to the port is refused by the system"
        );
        assert_eq!(closer.steps(), ["gate", "close", "front"]);
    }

    /// KR-REQ-10.02: once the proxy stops taking the login, the guard closes the endpoint, and
    /// nothing is sent after: with the real close held at the gate the endpoint is open but the
    /// verdict already refuses every request at admission, and after the release the end is
    /// complete and the front is gone.
    #[tokio::test]
    async fn a_login_the_proxy_stops_taking_closes_the_endpoint_and_nothing_is_sent_after() {
        let identity = TransportIdentityKeyPair::generate().expect("a transport identity");
        let login = crate::proxy::ProxyCredential::new(
            kr_crypto::secret::SecretVec::new(b"user".to_vec()),
            kr_crypto::secret::SecretVec::new(b"password".to_vec()),
        )
        .expect("a login");
        let proxy: crate::config::ProxyUrl = "https://proxy.example:3128".parse().expect("a proxy");
        let proxy = proxy.with_login(login.clone());
        let config = EndpointConfig {
            relay_urls: vec!["https://relay.example./".parse().expect("a relay")],
            proxy_url: Some(proxy.clone()),
            login_front: Some(crate::front::FrontOpener(std::sync::Arc::new(NoTunnels))),
            ..EndpointConfig::default()
        };
        let (endpoint, closer) = bind_network(&config, &identity)
            .await
            .expect("a network endpoint");
        let gate = std::sync::Arc::new(tokio::sync::Notify::new());
        let entered = std::sync::Arc::new(tokio::sync::Notify::new());
        let closer = closer.with_gate({
            let (gate, entered) = (
                std::sync::Arc::clone(&gate),
                std::sync::Arc::clone(&entered),
            );
            Box::new(move || {
                Box::pin(async move {
                    entered.notify_one();
                    gate.notified().await;
                })
            })
        });
        let address = closer.front_address().expect("a front");
        let guard = guard_proxy(&closer, &login);
        let target: url::Url = "https://pkarr.example/".parse().expect("an address");
        assert!(crate::proxy::admit(Some(&proxy), &target).is_ok());

        login.refuse(crate::proxy::StopKind::Refused);
        entered.notified().await;
        assert!(
            !guard.proxy_closed() && !endpoint.is_closed(),
            "the end is not complete while the close is held"
        );
        assert_eq!(
            crate::proxy::admit(Some(&proxy), &target),
            Err(crate::proxy::ProxyLoginKind::Refused),
            "a request is refused at admission while the close is held"
        );
        gate.notify_one();
        closer.close().await;
        assert!(guard.proxy_closed() && endpoint.is_closed());
        assert!(
            tokio::net::TcpStream::connect(address).await.is_err(),
            "the front is gone once the end is complete"
        );
        assert_eq!(closer.steps(), ["gate", "close", "front"]);
    }

    /// KR-REQ-10.02: the login is printed nowhere: not the user name, not the password, not their
    /// Basic form, in no `Debug` or `Display` of the credential, the proxy address that holds it,
    /// the endpoint's configuration, the closer, the guard or the errors a refused bind gives.
    #[tokio::test]
    async fn a_login_is_printed_nowhere() {
        use base64::Engine as _;

        let identity = TransportIdentityKeyPair::generate().expect("a transport identity");
        let login = crate::proxy::ProxyCredential::new(
            kr_crypto::secret::SecretVec::new(b"us3r-planted".to_vec()),
            kr_crypto::secret::SecretVec::new(b"pw0rd-planted".to_vec()),
        )
        .expect("a login");
        let needles = [
            "us3r-planted".to_owned(),
            "pw0rd-planted".to_owned(),
            base64::engine::general_purpose::STANDARD.encode("us3r-planted:pw0rd-planted"),
        ];
        let proxy: crate::config::ProxyUrl = "https://proxy.example:3128".parse().expect("a proxy");
        let proxy = proxy.with_login(login.clone());
        let config = EndpointConfig {
            relay_urls: vec!["https://relay.example./".parse().expect("a relay")],
            proxy_url: Some(proxy.clone()),
            login_front: Some(crate::front::FrontOpener(std::sync::Arc::new(NoTunnels))),
            ..EndpointConfig::default()
        };
        let refused = bind_listener(&config, &identity)
            .await
            .expect_err("a listener takes no proxy that holds a login");
        let (endpoint, closer) = bind_network(&config, &identity)
            .await
            .expect("a network endpoint");
        let guard = guard_proxy(&closer, &login);
        let printed = [
            format!("{login:?}"),
            format!("{proxy:?} {proxy}"),
            format!("{config:?}"),
            format!("{closer:?}"),
            format!("{guard:?}"),
            format!("{refused} {refused:?}"),
        ];
        for text in &printed {
            for needle in &needles {
                assert!(!text.contains(needle.as_str()), "{text}");
            }
        }
        closer.close().await;
        assert!(endpoint.is_closed());
    }
}
