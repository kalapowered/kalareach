//! A host follows the proxy its own machine's settings name, when its document asks it to, and a
//! setting it cannot follow closes its route: nothing goes direct.
//!
//! The settings are scripted here as the plain data a real store gives, so every case reaches the
//! interpretation, the refusal and the closure that a daemon on a machine that holds them reaches.

mod mail_support;
mod net_support;

#[path = "../../kr-client/src/services/http/connect_proxy.rs"]
mod connect_proxy;

use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;
use std::time::Duration;

use connect_proxy::ConnectProxy;
use kr_controller::config::Outbound;
use kr_controller::service::net::NetworkSetup;
use kr_controller::service::net::platform_proxy::{
    MacOsSettings, PlatformSettings, Raw, Reason, Source,
};
use kr_controller::service::net::rendezvous::{Bound, Rendezvous};
use kr_controller::service::net::rendezvous_https::{HttpsRendezvous, RETRY_BUDGET};
use kr_crypto::secret::SymmetricKey;
use kr_ipc::client::LocalClient;
use kr_ipc::testing::started_environment::StartedEnvironment;
use kr_protocol::envelope::ActionTarget;
use kr_protocol::error::ErrorCode;
use kr_protocol::hostinfo::DoctorStatus;
use kr_protocol::hostinfo::configuration::ConfigurationDocument;
use kr_protocol::identity::WorkerProfile;
use kr_protocol::ids::{ActionId, InvitationId};
use kr_protocol::local::LocalClientKind;
use kr_protocol::method::Method;
use kr_protocol::pairing::{Locator, RendezvousOrigin};
use kr_protocol::scalars::{Digest256, Nullable, TimestampMs, Uuid};
use kr_protocol::service::GatewayOrigin;
use kr_protocol::session::{LaunchProfile, Presentation, SessionCreateParams, ShellMode};
use net_support::ScriptedSettings;

/// How long an exchange may take before the test gives up on it.
const WATCHDOG: Duration = Duration::from_secs(20);

/// A document that follows the platform's proxy settings and names no proxy of its own.
fn following() -> ConfigurationDocument {
    let mut document = ConfigurationDocument::empty();
    document.revision = 1;
    document.network.platform_proxy = Nullable::some(true);
    document
}

/// KR-REQ-10.02: a document that follows the platform sends every action through the proxy the
/// machine names, and none around it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_daemon_follows_the_proxy_its_machine_names() {
    let proxy = ConnectProxy::refusing(502).await;
    let named: kr_transport::config::ProxyUrl = proxy.url.parse().expect("a proxy address");
    let port = i64::from(named.as_url().port().expect("the proxy has a port"));
    let host = named.as_url().host_str().expect("a host").to_owned();
    let (repository, repository_authority, repository_listener) = unreached();

    let machine = TempHost::create();
    let environment = machine.environment();
    write_document(&environment, &following());
    let settings = ScriptedSettings::https_proxy(&host, port);
    let controller = start_following(&machine, &settings).await;
    assert_eq!(
        controller.started_outbound().expect("a route"),
        Outbound::Through(named),
        "the route is the machine's proxy"
    );
    assert_eq!(settings.reads(), 1, "the machine's settings were read once");

    // The transport the daemon attached: the message goes to the proxy and not around it.
    assert!(controller.attach_managed_delivery().expect("attaches"));
    let hook = listening();
    let origin = format!("http://127.0.0.1:{}", port_of(&hook));
    let transport = controller
        .delivery_runtime()
        .transports()
        .expect("attached")
        .to(&GatewayOrigin::new(origin.clone()).expect("a loopback origin"))
        .expect("a transport through the proxy");
    let address = format!("{origin}/hook");
    let _ = tokio::time::timeout(WATCHDOG, transport.post_json(&address, b"{}", &[]))
        .await
        .expect("the message ends");
    assert_eq!(proxy.asked(), vec![format!("POST {address} HTTP/1.1")]);
    assert!(nothing_reached(&hook), "the message went around the proxy");

    // And the catalogue's repositories, through the daemon's own transport.
    let _ = fetch_error(
        controller.catalogue().transport(),
        &format!("{repository}/1.root.json"),
    )
    .await;
    let asked = proxy.asked();
    let tunnel = format!("CONNECT {repository_authority} HTTP/1.1");
    assert_eq!(asked.first(), Some(&format!("POST {address} HTTP/1.1")));
    assert!(
        asked.len() >= 2 && asked[1..].iter().all(|line| *line == tunnel),
        "the repository is asked for only through the proxy: {asked:?}"
    );
    assert!(
        nothing_reached(&repository_listener),
        "the repository was reached around the proxy"
    );
}

/// KR-REQ-10.02: a daemon that follows the machine's proxy reserves its locators and opens its room
/// through it, as `CONNECT` tunnels to the rendezvous, and submits its mail through it, as a
/// tunnel to the mail server. A proxy that refuses the tunnel leaves each unavailable, and the
/// server it was asked to reach hears nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_daemon_reaches_its_rendezvous_and_its_mail_server_through_the_proxy_its_machine_names() {
    let proxy = ConnectProxy::refusing(403).await;
    let named: kr_transport::config::ProxyUrl = proxy.url.parse().expect("a proxy address");
    let port = i64::from(named.as_url().port().expect("the proxy has a port"));
    let host = named.as_url().host_str().expect("a host").to_owned();
    let machine = TempHost::create();
    write_document(&machine.environment(), &following());
    let controller = start_following(&machine, &ScriptedSettings::https_proxy(&host, port)).await;
    assert_eq!(
        controller.started_outbound().expect("a route"),
        Outbound::Through(named.clone()),
        "the route is the machine's proxy"
    );

    // The rendezvous client a daemon builds from the route: its reservation and its room.
    let rendezvous = HttpsRendezvous::new(Some(named.clone())).expect("the rendezvous client");
    let (origin, authority, service) = unreached();
    let origin = RendezvousOrigin::new(origin).expect("an origin");
    let locator = Locator::new("abcd").expect("a locator");
    let reserved = tokio::time::timeout(
        WATCHDOG,
        rendezvous.reserve(
            &origin,
            &locator,
            InvitationId::new(Uuid::from_bytes([1; 16])),
            TimestampMs::new(1_764_003_600_000),
            Digest256::from_bytes([2; 32]),
            &Bound::by_time(RETRY_BUDGET),
        ),
    )
    .await
    .expect("the reservation ends")
    .expect_err("the proxy refuses the tunnel");
    assert_eq!(
        reserved.code(),
        ErrorCode::RendezvousUnavailable,
        "{reserved}"
    );
    let attached = tokio::time::timeout(
        WATCHDOG,
        rendezvous.attach(&origin, &locator, &SymmetricKey::from_bytes([3; 32])),
    )
    .await
    .expect("the attachment ends")
    .expect_err("the proxy refuses the tunnel")
    .error;
    assert_eq!(
        attached.code(),
        ErrorCode::RendezvousUnavailable,
        "{attached}"
    );

    // And the one the network setup builds from the document and that route.
    let mut network = ConfigurationDocument::empty().network;
    network.enabled = Nullable::some(true);
    let setup = NetworkSetup::from_configuration(
        &network,
        std::sync::Arc::new(kr_crypto::store::MemoryStore::new()),
        Some(named),
    )
    .expect("a usable selection")
    .expect("a host on the network");
    let rendezvous = setup.rendezvous.expect("a rendezvous client");
    let (at, named_locator) = (origin.clone(), locator.clone());
    let reserving = std::sync::Arc::clone(&rendezvous);
    let reserved = tokio::time::timeout(
        WATCHDOG,
        tokio::task::spawn_blocking(move || {
            reserving.reserve_within(
                &at,
                &named_locator,
                InvitationId::new(Uuid::from_bytes([1; 16])),
                TimestampMs::new(1_764_003_600_000),
                Digest256::from_bytes([2; 32]),
                &Bound::by_time(RETRY_BUDGET),
            )
        }),
    )
    .await
    .expect("the reservation ends")
    .expect("the reservation's thread")
    .expect_err("the proxy refuses the tunnel");
    assert_eq!(
        reserved.code(),
        ErrorCode::RendezvousUnavailable,
        "{reserved}"
    );
    let tunnel = format!("CONNECT {authority} HTTP/1.1");
    assert_eq!(
        proxy.asked(),
        vec![tunnel.clone(), tunnel.clone(), tunnel],
        "each reached the rendezvous only through the proxy"
    );
    assert!(nothing_reached(&service), "the rendezvous was reached");

    // Mail, by the sender the daemon attached.
    assert!(controller.attach_managed_delivery().expect("attaches"));
    let server = listening();
    let server_port = port_of(&server);
    let outcome = mail_support::submit_mail(&controller, server_port).await;
    let kr_delivery::external::ExternalOutcome::NotDispatched { detail } = outcome else {
        panic!("mail was submitted around a proxy that refused the tunnel: {outcome:?}");
    };
    assert!(
        detail.contains("refused the tunnel with status 403"),
        "the proxy's refusal is the outcome: {detail}"
    );
    assert_eq!(
        proxy.asked().last(),
        Some(&format!("CONNECT 127.0.0.1:{server_port} HTTP/1.1")),
        "the mail server was asked for through the proxy"
    );
    assert!(nothing_reached(&server), "the mail server was reached");
}

/// KR-REQ-10.02: the document's own proxy comes first, and a key that is not true reads nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_documents_proxy_comes_first_and_a_key_that_is_off_reads_nothing() {
    let machine_proxy = ScriptedSettings::https_proxy("machine.example.com", 3128);
    let named = "http://document.example.com:3128";

    // A proxy in the document and the key on: the document's wins and nothing is read.
    let both = TempHost::create();
    let mut document = following();
    document.network.proxy_url = Nullable::some(named.to_owned());
    write_document(&both.environment(), &document);
    let controller = start_following(&both, &machine_proxy).await;
    assert_eq!(
        controller.started_outbound().expect("a route"),
        Outbound::Through(named.parse().expect("a proxy address"))
    );
    assert_eq!(
        machine_proxy.reads(),
        0,
        "a document proxy reads no platform"
    );
    drop(controller);

    // The key off with a proxy on the machine: direct, and no read.
    let off = TempHost::create();
    let mut document = ConfigurationDocument::empty();
    document.revision = 1;
    write_document(&off.environment(), &document);
    let controller = start_following(&off, &machine_proxy).await;
    assert_eq!(
        controller.started_outbound().expect("a route"),
        Outbound::Direct
    );
    assert_eq!(
        machine_proxy.reads(),
        0,
        "a key that is off reads no platform"
    );
}

/// KR-REQ-10.02: a setting this host cannot follow, or cannot read, closes the route and nothing
/// goes direct: the daemon starts, selects and sends nothing to any service, and every address
/// that a direct route would reach hears nothing. The control follows a machine that names no
/// proxy.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_setting_the_host_cannot_follow_closes_the_route_and_nothing_goes_direct() {
    let mac = |settings: MacOsSettings| Raw::MacOs(settings);
    let proxy_at = |host: &str| MacOsSettings {
        https_enable: Some(1),
        https_host: Some(host.to_owned()),
        https_port: Some(3128),
        ..MacOsSettings::default()
    };
    let rows: Vec<(&str, Raw, Reason)> = vec![
        (
            "a script",
            mac(MacOsSettings {
                pac_enable: Some(1),
                ..MacOsSettings::default()
            }),
            Reason::Pac,
        ),
        (
            "SOCKS only",
            mac(MacOsSettings {
                socks_enable: Some(1),
                ..MacOsSettings::default()
            }),
            Reason::Socks,
        ),
        (
            "an address with a path",
            mac(proxy_at("proxy.example.com/path")),
            Reason::Address,
        ),
        (
            "user information",
            mac(proxy_at("user:secret@proxy.example.com")),
            Reason::Credentials,
        ),
        // No colon, so the reader does not take the host for an IPv6 literal: the address reaches
        // the parse with its user name and the route closes for the credential.
        (
            "a user name without a password",
            mac(proxy_at("user@proxy.example.com")),
            Reason::Credentials,
        ),
        (
            "a store that cannot be read",
            Raw::Unreadable(Source::MacOs),
            Reason::Unreadable,
        ),
        ("no reader", Raw::NoReader, Reason::NoReader),
    ];
    // R1 selects the network and the four services; R2 selects the network alone, so that the start
    // reaches the network step with no service in front of it.
    for (what, raw, reason, with_services) in rows.into_iter().flat_map(|(what, raw, reason)| {
        [true, false].map(|with_services| (what, raw.clone(), reason, with_services))
    }) {
        let what = format!("{what}, {}", if with_services { "R1" } else { "R2" });
        // Every address a direct route would reach is listened on, and none is answered.
        let relay = listening();
        let publisher = listening();
        let resolver = listening();
        let services = [
            unreached(),
            unreached(),
            unreached(),
            unreached(),
            unreached(),
        ];
        let mut document = following();
        document.network.enabled = Nullable::some(true);
        document.network.relay_urls =
            Nullable::some(vec![format!("https://127.0.0.1:{}", port_of(&relay))]);
        document.network.pkarr_publisher_url =
            Nullable::some(format!("https://127.0.0.1:{}", port_of(&publisher)));
        document.network.pkarr_resolver_url =
            Nullable::some(format!("https://127.0.0.1:{}", port_of(&resolver)));
        if with_services {
            document.storage.origin = Nullable::some(services[0].0.clone());
            document.authority.origin = Nullable::some(services[1].0.clone());
            document.mailbox.origin = Nullable::some(services[2].0.clone());
            document.relay.origin = Nullable::some(services[3].0.clone());
            document.voice.broker_origin = Nullable::some(services[4].0.clone());
        }
        let machine = TempHost::create();
        write_document(&machine.environment(), &document);
        let settings = ScriptedSettings::of(raw);
        let started = start_following_result(&machine, &settings).await;
        assert!(
            started.is_ok(),
            "{what}: the daemon starts: {:?}",
            started.as_ref().err()
        );
        let controller = started.expect("started");
        let started = controller.startup();
        assert_eq!(
            started.route_closed.map(|closed| closed.reason),
            Some(reason),
            "{what}: the route is closed for its reason"
        );
        assert!(started.unusable.is_none(), "{what}: the document is usable");
        let Outbound::Closed(refusal) = controller.started_outbound().expect("a route") else {
            panic!("{what}: a setting that is not followed leaves a route");
        };
        assert!(
            refusal.contains("route to services closed"),
            "{what}: the refusal says so: {refusal}"
        );
        assert!(
            controller.network_guard().is_none(),
            "{what}: no network endpoint is built"
        );
        assert!(
            controller.proxy_login_stop_clause().is_none(),
            "{what}: and no login stopped it"
        );
        // A session is not refused for a document: the request reaches the supervisor, which
        // starts no worker in this suite, and is refused for want of one. A host that cannot open
        // another terminal refuses the same request first, with the same code.
        let (mut client, _serving) = local_client(&controller, &machine).await;
        let refused = client
            .mutate(
                Method::SessionCreate,
                ActionId::new(kr_ipc::new_uuid()),
                target(machine.environment_id()),
                &session_params(machine.environment_id(), machine.root()),
            )
            .await
            .expect("the request reaches the daemon")
            .expect_err("the supervisor starts no worker");
        assert_eq!(
            refused.code,
            ErrorCode::ResourceUnavailable,
            "{what}: the session create is refused for want of a worker and not for the closed \
             route: {refused:?}"
        );
        assert!(
            controller.attach_managed_delivery().expect("attaches"),
            "{what}: one transport is attached"
        );
        let attached = controller
            .delivery_runtime()
            .transports()
            .expect("the daemon attached a transport");
        let reached = format!("http://127.0.0.1:{}", port_of(&listening()));
        let Err(refused) = attached.to(&GatewayOrigin::new(reached).expect("a loopback origin"))
        else {
            panic!("{what}: a transport reaches the address");
        };
        assert!(
            refused.contains("route to services closed"),
            "{what}: {refused}"
        );
        let (repository, _, repository_listener) = unreached();
        let refused = fetch_error(
            controller.catalogue().transport(),
            &format!("{repository}/1.root.json"),
        )
        .await
        .expect_err("the closed route fetches nothing");
        assert!(
            refused.contains("route to services closed"),
            "{what}: {refused}"
        );
        assert_unreached(&repository_listener, "repository", &what);
        for (name, listener) in [
            ("relay", &relay),
            ("publisher", &publisher),
            ("resolver", &resolver),
        ] {
            assert_unreached(listener, name, &what);
        }
        for (_, _, listener) in &services {
            assert_unreached(listener, "service", &what);
        }
        drop(controller);
    }

    // The control: a machine that names no proxy gives a direct route.
    let machine = TempHost::create();
    write_document(&machine.environment(), &following());
    let settings = ScriptedSettings::of(Raw::MacOs(MacOsSettings::default()));
    let controller = start_following(&machine, &settings).await;
    assert_eq!(
        controller.started_outbound().expect("a route"),
        Outbound::Direct
    );
    assert!(controller.startup().route_closed.is_none());
}

/// Starts a daemon over the document of `host` on a machine whose proxy settings are `settings`.
async fn start_following(
    host: &TempHost,
    settings: &std::sync::Arc<ScriptedSettings>,
) -> std::sync::Arc<kr_controller::service::Controller> {
    start_following_result(host, settings)
        .await
        .expect("the daemon starts")
}

/// Starts a daemon as `start_following` does, and gives the outcome of the start.
async fn start_following_result(
    host: &TempHost,
    settings: &std::sync::Arc<ScriptedSettings>,
) -> kr_controller::Result<std::sync::Arc<kr_controller::service::Controller>> {
    start_reading(host, std::sync::Arc::clone(settings) as _).await
}

/// Starts a daemon over the document of `host` on a machine whose proxy settings are read from
/// `settings`, whatever kind of store they are.
async fn start_reading(
    host: &TempHost,
    settings: std::sync::Arc<dyn PlatformSettings>,
) -> kr_controller::Result<std::sync::Arc<kr_controller::service::Controller>> {
    let environment = host.environment();
    let environment = &environment;
    let environment_id = host.environment_id();
    kr_controller::testing::with_platform_settings(
        settings,
        kr_controller::testing::taken_over(|| start_controller_once(environment, environment_id)),
    )
    .await
}

/// Serves the daemon's local socket as the binary does, and connects one client to it. The
/// serving ends with the guard.
async fn local_client(
    controller: &std::sync::Arc<kr_controller::service::Controller>,
    host: &TempHost,
) -> (LocalClient, kr_ipc::testing::Serving) {
    let endpoint = host
        .environment()
        .controller_endpoint()
        .expect("an endpoint");
    let listener = kr_ipc::endpoint::Listener::bind(&endpoint).expect("binds the client endpoint");
    let serving = tokio::spawn(std::sync::Arc::clone(controller).serve_clients(listener));
    let guard = kr_ipc::testing::Serving::guarding(&serving);
    let client = LocalClient::connect(&endpoint, LocalClientKind::Cli, net_support::build())
        .await
        .expect("connects to the control endpoint");
    (client, guard)
}

/// A request for a session in no particular shell, with the creator's own snapshot, which holds the
/// home of the case's own tree. It attaches: a session nobody sees takes the host's environment
/// and a request that carries variables is refused as an invalid one before any other refusal is
/// reached, so the request would never come to the check of the closed route.
fn session_params(
    environment_id: kr_protocol::ids::EnvironmentId,
    root: &Path,
) -> SessionCreateParams {
    SessionCreateParams {
        environment_id,
        presentation: Presentation::Attach,
        shell: Nullable::null(),
        shell_mode: ShellMode::NativeCompat,
        cwd: Nullable::some("/".to_owned()),
        dimensions: Nullable::null(),
        worker_profile: WorkerProfile::HeadlessUser,
        environment_snapshot: StartedEnvironment::within(root).snapshot_home(),
        palette: Nullable::null(),
        launch_profile: LaunchProfile::default(),
        terminal: Nullable::null(),
    }
}

fn target(environment_id: kr_protocol::ids::EnvironmentId) -> ActionTarget {
    ActionTarget {
        environment_id,
        session_id: Nullable::null(),
        session_epoch: Nullable::null(),
        application_instance_id: Nullable::null(),
        agent_binding_revision: Nullable::null(),
    }
}

fn port_of(listener: &std::net::TcpListener) -> u16 {
    listener.local_addr().expect("an address").port()
}

type TempHost = kr_ipc::testing::TempHost;

/// A loopback address that is listened on and never answered: its origin, its authority, and the
/// listener that says whether anything reached it.
fn unreached() -> (String, String, std::net::TcpListener) {
    let listener = listening();
    let authority = format!(
        "127.0.0.1:{}",
        listener.local_addr().expect("an address").port()
    );
    (format!("https://{authority}"), authority, listener)
}

/// A loopback listener that is asked for what has connected to it, and waits for nothing.
fn listening() -> std::net::TcpListener {
    let listener = std::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .expect("a loopback port");
    listener.set_nonblocking(true).expect("a listener to ask");
    listener
}

/// Whether nothing connected to `listener`.
///
/// It is asked once the request has ended. A connection the client opened for it is complete by
/// then and waits to be accepted, so nothing is left to arrive.
fn nothing_reached(listener: &std::net::TcpListener) -> bool {
    reached(listener).is_none()
}

/// What `accept` says of a listener that nothing should have reached: nothing when it would
/// block, the peer's address when a connection stands in its queue, and the error kind (with
/// the operating system's words) when `accept` fails with no connection, which is not a
/// connection and is told apart from one.
fn reached(listener: &std::net::TcpListener) -> Option<String> {
    match listener.accept() {
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => None,
        Ok((_, peer)) => Some(format!("a connection from {peer}")),
        Err(error) => Some(format!(
            "an accept error and no connection: {:?} ({error})",
            error.kind()
        )),
    }
}

/// Fails the case `what` when anything reached `listener`, and says which listener (`name`),
/// its port and what `accept` said (see [`reached`]).
#[track_caller]
fn assert_unreached(listener: &std::net::TcpListener, name: &str, what: &str) {
    if let Some(said) = reached(listener) {
        panic!(
            "{what}: the {name} listener at port {} was reached: {said}",
            port_of(listener)
        );
    }
}

/// Writes the configuration document the daemon reads when it starts.
fn write_document(environment: &kr_ipc::paths::EnvironmentPaths, document: &ConfigurationDocument) {
    let path = kr_worker::config::document_path(environment);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("the state directory");
    }
    kr_ipc::paths::write_owner_only_file(
        &path,
        kr_protocol::hostinfo::configuration::contents(document).as_bytes(),
    )
    .expect("the document");
}

/// Starts a daemon in-process on `environment`, launching no worker.
async fn start_controller_once(
    environment: &kr_ipc::paths::EnvironmentPaths,
    environment_id: kr_protocol::ids::EnvironmentId,
) -> kr_controller::Result<std::sync::Arc<kr_controller::service::Controller>> {
    let secrets = environment.secrets_dir();
    kr_controller::service::Controller::start(kr_controller::service::ControllerSetup {
        paths: environment.clone(),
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
        boot_identity: kr_ipc::identity::boot_identity().expect("a boot identity"),
        supervisor: Box::new(net_support::RefusingSupervisor),
        worker_program: std::path::PathBuf::from("/nonexistent/kr-worker"),
        build_id: net_support::build(),
        release: "0".to_owned(),
        shell_packages: None,
        terminal: Box::new(kr_controller::supervision::NoTerminal),
    })
    .await
}

/// Fetches `address` through `transport` and reads the whole answer: the stream the transport always
/// returns carries every failure, so a fetch that fails is an error at the end of it.
async fn fetch_error(
    transport: &std::sync::Arc<kr_plugin_catalogue::transport::RepositoryTransport>,
    address: &str,
) -> Result<(), String> {
    use futures_util::TryStreamExt as _;

    let opened = tokio::time::timeout(
        WATCHDOG,
        tough::Transport::fetch(&**transport, address.parse().expect("an address")),
    )
    .await
    .map_err(|_| "the fetch did not end".to_owned())?
    .map_err(|error| error.to_string())?;
    tokio::time::timeout(WATCHDOG, opened.try_collect::<Vec<tough::Bytes>>())
        .await
        .map_err(|_| "the answer did not end".to_owned())?
        .map(|_| ())
        .map_err(|error| error.to_string())
}

/// The reason a script gives, as every closed sentence of a Mac host that selected one says it.
const PAC_REASON: &str = "a proxy auto-configuration script is set in this Mac's network \
                          settings, which this host does not run";

/// The tail of a doctor check that a closed route explains.
fn closed_tail() -> String {
    format!("because this host's route to its services is closed ({PAC_REASON})")
}

/// The remedy every closed form of a doctor check gives.
const CLOSED_REMEDY: &str = "Follow the remedy of the configuration-proxy check, then run `kr \
                             host stop`; the daemon uses what it changes from its next start.";

/// What `kr doctor` says of a host that follows a script it does not run, over `document`, with
/// the account service standing at `managed` when it is given.
async fn the_doctor_of_a_closed_host(
    document: &ConfigurationDocument,
    managed: Option<&str>,
) -> Vec<kr_protocol::hostinfo::DoctorCheck> {
    let machine = TempHost::create();
    write_document(&machine.environment(), document);
    let settings = ScriptedSettings::pac();
    let controller = kr_controller::testing::with_account_origin(
        managed.map(str::to_owned),
        start_following(&machine, &settings),
    )
    .await;
    assert!(
        controller.startup().route_closed.is_some() && controller.startup().unusable.is_none(),
        "the route is closed over a document the host can use"
    );
    let (mut client, _serving) = local_client(&controller, &machine).await;
    let doctor: kr_protocol::hostinfo::HostDoctorResult =
        net_support::pairing::read(&mut client, Method::HostDoctor, &())
            .await
            .expect("the host's diagnostics");
    doctor.checks
}

/// The check `id` among `checks`, or a check that says it is missing.
fn check_named<'a>(
    checks: &'a [kr_protocol::hostinfo::DoctorCheck],
    id: &str,
) -> &'a kr_protocol::hostinfo::DoctorCheck {
    checks
        .iter()
        .find(|check| check.id() == id)
        .unwrap_or_else(|| panic!("the doctor has no check {id}"))
}

/// KR-REQ-10.02: every doctor check that explains a service the document selects and a closed
/// route leaves unreached says so, with the reason; a check of a service the document does not
/// select keeps its own sentence, and what a selection names is read from the document and not
/// from what the closed daemon serves.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_closed_route_is_the_reason_the_doctor_gives_for_a_service_it_does_not_reach() {
    let tail = closed_tail();
    let (storage, ..) = unreached();
    let (feed, ..) = unreached();
    let (mailbox, ..) = unreached();
    let (broker, ..) = unreached();
    let (managed, ..) = unreached();
    let (other_relay, ..) = unreached();

    // (a) Every selection, the relay at the managed origin.
    let mut document = following();
    document.storage.origin = Nullable::some(storage.clone());
    document.authority.origin = Nullable::some(feed.clone());
    document.mailbox.origin = Nullable::some(mailbox.clone());
    document.voice.broker_origin = Nullable::some(broker.clone());
    document.relay.origin = Nullable::some(managed.clone());
    let checks = the_doctor_of_a_closed_host(&document, Some(&managed)).await;
    for (id, before, after) in [
        (
            "managed-storage",
            "the managed storage service this host's configuration selects is not reached, ",
            ", so this host uploads nothing until it starts again with a setting it can use",
        ),
        (
            "backup-production",
            "the managed storage service this host's configuration selects is not reached, ",
            ", so this host makes no backup until it starts again with a setting it can use",
        ),
        (
            "relay-leases",
            "the relay lease service this host's configuration selects is not reached, ",
            ", so this host asks for no lease, and the leases it holds run out",
        ),
        (
            "mailbox-reader",
            "the mailbox this host's configuration reads through its authority feed is not read, ",
            ", so nothing is announced to it, and it learns no remote revocation until it starts \
             again with a setting it can use",
        ),
        (
            "release-matrix",
            "the release matrix this host's configuration selects is not read, ",
            ", so it asks no tier of this build until it starts again with a setting it can use",
        ),
    ] {
        let check = check_named(&checks, id);
        assert_eq!(
            check.detail(),
            format!("{before}{tail}{after}"),
            "(a) {id} says its closed form"
        );
        assert_eq!(check.status, DoctorStatus::Warning, "(a) {id}");
        assert_eq!(check.remedy(), Some(CLOSED_REMEDY), "(a) {id}");
    }
    let feed_check = check_named(&checks, "authority-feed");
    assert_eq!(
        feed_check.detail(),
        format!(
            "the authority feed this host's configuration selects is not read, because this \
             host's route to its services is closed ({PAC_REASON}); `kr doctor` says how to \
             open it"
        ),
        "(a) the authority feed says its closed form"
    );
    let services = check_named(&checks, "managed-services");
    assert!(
        services
            .detail()
            .contains("relay leases: selected, not reached")
            && services
                .detail()
                .contains("sync and backup: selected, not reached")
            && services
                .detail()
                .contains("managed inference: selected, not reached")
            && services.detail().contains(&format!(
                ", {tail}. Each is optional: this host does the rest without it."
            ))
            && !services.detail().contains("relay leases: not configured")
            && !services
                .detail()
                .contains("sync and backup: not configured")
            && !services
                .detail()
                .contains("managed inference: not configured"),
        "(a) every selected service is not reached: {}",
        services.detail()
    );
    assert_eq!(
        services.status,
        DoctorStatus::Warning,
        "(a) managed-services"
    );

    // (b) and (e): storage alone, and no relay.
    let mut document = following();
    document.storage.origin = Nullable::some(storage.clone());
    let checks = the_doctor_of_a_closed_host(&document, None).await;
    assert_eq!(
        check_named(&checks, "managed-storage").detail(),
        format!(
            "the managed storage service this host's configuration selects is not reached, \
             {tail}, so this host uploads nothing until it starts again with a setting it can use"
        ),
        "(b) storage is declared"
    );
    for (id, own) in [
        ("authority-feed", "no authority feed is selected"),
        ("mailbox-reader", "no authority feed is selected"),
        (
            "release-matrix",
            "relay.origin does not name the managed service",
        ),
    ] {
        assert!(
            check_named(&checks, id).detail().contains(own),
            "(b) {id} keeps its own sentence: {}",
            check_named(&checks, id).detail()
        );
    }
    let leases = check_named(&checks, "relay-leases");
    assert_eq!(
        leases.detail(),
        format!(
            "no relay lease service is selected, so this host asks for no lease; no device \
             reaches this host, {tail}"
        ),
        "(e) no device reaches a host that is not on the network"
    );
    assert_eq!(leases.status, DoctorStatus::NotApplicable, "(e)");

    // (c) and (d): everything but storage, the relay at an origin that is not the managed one.
    let mut document = following();
    document.authority.origin = Nullable::some(feed.clone());
    document.mailbox.origin = Nullable::some(mailbox.clone());
    document.voice.broker_origin = Nullable::some(broker);
    document.relay.origin = Nullable::some(other_relay);
    let checks = the_doctor_of_a_closed_host(&document, Some(&managed)).await;
    assert!(
        check_named(&checks, "managed-storage")
            .detail()
            .contains("no managed storage service is selected")
            && check_named(&checks, "backup-production")
                .detail()
                .contains("no managed storage service is selected"),
        "(c) storage is not declared, so it keeps its own sentences"
    );
    assert!(
        check_named(&checks, "release-matrix")
            .detail()
            .contains("does not name the managed service"),
        "(d) a relay that is not the managed one keeps the release matrix's own sentence"
    );
    assert!(
        check_named(&checks, "relay-leases")
            .detail()
            .contains("the relay lease service this host's configuration selects is not reached"),
        "(d) the relay is declared"
    );
    let services = check_named(&checks, "managed-services");
    assert!(
        services
            .detail()
            .contains("sync and backup: not configured, you can")
            && services
                .detail()
                .contains("relay leases: selected, not reached"),
        "(c) the service no selection names keeps its own words: {}",
        services.detail()
    );

    // (f): the feed alone names a mailbox reader.
    let mut document = following();
    document.authority.origin = Nullable::some(feed);
    let checks = the_doctor_of_a_closed_host(&document, None).await;
    assert!(
        check_named(&checks, "mailbox-reader")
            .detail()
            .contains("is not read, because this host's route to its services is closed"),
        "(f) the mailbox reader is built from the feed: {}",
        check_named(&checks, "mailbox-reader").detail()
    );

    // (g): `mailbox.origin` alone selects no reader.
    let mut document = following();
    document.mailbox.origin = Nullable::some(mailbox);
    let checks = the_doctor_of_a_closed_host(&document, None).await;
    assert!(
        check_named(&checks, "mailbox-reader")
            .detail()
            .contains("no authority feed is selected"),
        "(g) a mailbox origin alone keeps the reader's own sentence: {}",
        check_named(&checks, "mailbox-reader").detail()
    );
}

/// Clause S of the sentences a person reads, for the script `PAC_REASON` names.
fn closed_clause() -> String {
    format!(
        "this host's daemon started with its route to services closed ({PAC_REASON}), so it sends \
         nothing to a service until it starts again with a setting it can use; `kr doctor` says \
         how"
    )
}

/// Clause N, which the network sites add when the configuration selects no network.
const NO_NETWORK_EITHER: &str = "; this host's configuration selects no network either";

/// What a host that is not on the network says to the three requests that need an owner device and
/// that a client at this machine can make: the owner's clock request (the host has an owner), a
/// pairing invitation, and a catalogue enrolment. The daemon starts over `document` on a machine
/// whose proxy settings are `settings`.
async fn what_a_host_off_the_network_refuses(
    document: &ConfigurationDocument,
    settings: &std::sync::Arc<ScriptedSettings>,
) -> (String, String, String) {
    use base64::Engine as _;
    use kr_protocol::catalogue as wire;
    use kr_protocol::confirmation::ConfirmationSubject;
    use kr_protocol::invitation::{
        InviteGrantKind, InviteMode, PairInviteParams, PairInviteResult,
    };
    use kr_protocol::rights::ActionRight;

    let machine = TempHost::create();
    write_document(&machine.environment(), document);
    let controller = start_following(&machine, settings).await;
    assert!(
        controller.network_guard().is_none(),
        "the host is not on the network"
    );
    let (mut client, _serving) = local_client(&controller, &machine).await;
    let environment_id = machine.environment_id();

    let pairing = net_support::pairing::mutate::<_, PairInviteResult>(
        environment_id,
        &mut client,
        Method::PairInvite,
        &PairInviteParams {
            mode: InviteMode::Direct,
            grant_kind: InviteGrantKind::SessionInvitation,
            proposed_grant: net_support::proposal(&[ActionRight::SessionView]),
        },
    )
    .await
    .expect_err("a host that is not on the network pairs nothing");
    assert_eq!(pairing.code, ErrorCode::HostNotConfigured, "{pairing:?}");

    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/plugins/catalogue/development");
    let directory = |name: &str| {
        url::Url::from_directory_path(
            std::fs::canonicalize(fixture.join(name)).expect("the fixture's directory"),
        )
        .expect("an absolute path")
        .to_string()
    };
    let defaults = kr_plugin_sdk::limits::RepositoryBudgets::defaults();
    let enrolment = wire::CatalogueAddParams {
        environment_id,
        catalogue_id: "development".to_owned(),
        kind: wire::CatalogueKind::Local,
        metadata_url: directory("metadata"),
        targets_url: directory("targets"),
        root: base64::engine::general_purpose::STANDARD
            .encode(std::fs::read(fixture.join("root.json")).expect("a trust root")),
        budgets: wire::CatalogueBudgets {
            metadata_bytes: defaults.metadata_bytes,
            metadata_entries: defaults.metadata_entries,
            retained_generations: defaults.retained_generations,
            retained_metadata_bytes: defaults.retained_metadata_bytes,
            payload_cache_bytes: defaults.payload_cache_bytes,
            full_offline_mirror: false,
        },
        ceiling: Vec::new(),
        owner_confirmation: Nullable::null(),
    };
    let catalogue = client
        .mutate(
            Method::CatalogueAdd,
            ActionId::new(kr_ipc::new_uuid()),
            target(environment_id),
            &enrolment,
        )
        .await
        .expect("the request reaches the daemon")
        .expect_err("a host that is not on the network adopts no root");
    assert_eq!(
        catalogue.code,
        ErrorCode::HostNotConfigured,
        "{catalogue:?}"
    );

    // The host has an owner, whose device would be the only one to confirm its clock.
    let registry = rusqlite::Connection::open(machine.environment().registry_database())
        .expect("opens the registry");
    registry
        .busy_timeout(Duration::from_secs(10))
        .expect("waits for the daemon's own use");
    registry
        .execute(
            "INSERT INTO host_owner (id, how, established_at_ms) VALUES (0, 'migrated', 1)",
            [],
        )
        .expect("the host has an owner");
    let clock = net_support::pairing::request(
        environment_id,
        &mut client,
        ConfirmationSubject::EstablishClock,
    )
    .await
    .expect_err("a host that is not on the network asks for no confirmation");
    assert_eq!(clock.code, ErrorCode::HostNotConfigured, "{clock:?}");
    (clock.message, pairing.message, catalogue.message)
}

/// KR-REQ-10.02: a request that needs an owner device, made to a host whose route is closed, is
/// refused with the reason of the closure, and with a word on the configuration when that selects
/// no network either; a host that is open and selects no network keeps its own sentence.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_closed_route_is_the_reason_a_request_that_needs_an_owner_device_is_refused() {
    let clause = closed_clause();
    let sentences = |closed: &str| {
        [
            (
                "the owner's clock request",
                format!(
                    "this host has an owner, whose device is the only thing that can confirm \
                     its clock, and this host is not on the network: {closed}"
                ),
            ),
            (
                "a pairing",
                format!("this host is not on the network, so it pairs nothing: {closed}"),
            ),
            (
                "a confirmed method",
                format!(
                    "this enrolment needs an owner device's confirmation, and this host is not \
                     on the network, so it has none to ask: {closed}"
                ),
            ),
        ]
    };

    // A closed route over a configuration that selects the network: S alone.
    let mut document = following();
    document.network.enabled = Nullable::some(true);
    let (clock, pairing, catalogue) =
        what_a_host_off_the_network_refuses(&document, &ScriptedSettings::pac()).await;
    for ((site, expected), said) in sentences(&clause)
        .into_iter()
        .zip([clock, pairing, catalogue])
    {
        assert_eq!(said, expected, "{site}, closed with the network selected");
    }

    // A closed route over a configuration that selects no network: S and N.
    let (clock, pairing, catalogue) =
        what_a_host_off_the_network_refuses(&following(), &ScriptedSettings::pac()).await;
    for ((site, expected), said) in sentences(&format!("{clause}{NO_NETWORK_EITHER}"))
        .into_iter()
        .zip([clock, pairing, catalogue])
    {
        assert_eq!(said, expected, "{site}, closed with no network selected");
    }

    // An open route over a configuration that selects no network keeps the sentences of today.
    let direct = ScriptedSettings::of(Raw::MacOs(MacOsSettings::default()));
    let (clock, pairing, catalogue) =
        what_a_host_off_the_network_refuses(&following(), &direct).await;
    for (said, own) in [
        (&clock, "select a network and restart it"),
        (&pairing, "select a network and restart it"),
        (&catalogue, "select a network and restart it"),
    ] {
        assert!(
            said.ends_with(own) && !said.contains("route to services closed"),
            "an open host says its own: {said}"
        );
    }
}

/// What a host says to the five requests that need a service it may not reach: its own sign-in,
/// the sign-in to a storage service its owner runs, `backup.read`, `backup.bundle.write` and
/// `backup.status`, which `backup.enable` shares its refusal with.
struct ServiceRefusals {
    sign_in: String,
    storage_sign_in: String,
    read: String,
    write: String,
    status: String,
}

/// The refusals of a daemon that starts over `document`, or over one it cannot use when `unusable`
/// is true, on a machine whose proxy settings are `settings`, with the managed account
/// service standing at `https://account.example`.
async fn what_a_host_says_to_a_request_for_a_service(
    document: &ConfigurationDocument,
    unusable: bool,
    settings: &std::sync::Arc<ScriptedSettings>,
) -> ServiceRefusals {
    use kr_protocol::backup_bundle::{BackupBundlePlace, BackupBundleWriteParams};
    use kr_protocol::backup_read::BackupReadParams;
    use kr_protocol::backup_setup::BackupStatusParams;
    use kr_protocol::host_account::AccountSignInParams;
    use kr_protocol::scalars::{Bytes, U64};

    let machine = TempHost::create();
    if unusable {
        let path = kr_worker::config::document_path(&machine.environment());
        std::fs::create_dir_all(path.parent().expect("the state directory")).expect("created");
        kr_ipc::paths::write_owner_only_file(&path, b"{ this is not a configuration document")
            .expect("the document");
    } else {
        write_document(&machine.environment(), document);
    }
    let controller = kr_controller::testing::with_account_origin(
        Some("https://account.example".to_owned()),
        start_following(&machine, settings),
    )
    .await;
    let (mut client, _serving) = local_client(&controller, &machine).await;
    let environment_id = machine.environment_id();
    let refusal = |answer: Result<_, kr_protocol::error::ProtocolError>| -> String {
        let error = answer.expect_err("the host is refused the request");
        assert_eq!(error.code, ErrorCode::HostNotConfigured, "{error:?}");
        error.message
    };

    let sign_in = client
        .mutate(
            Method::AccountSignIn,
            ActionId::new(kr_ipc::new_uuid()),
            target(environment_id),
            &AccountSignInParams {},
        )
        .await
        .expect("the request reaches the daemon");
    let storage_sign_in = client
        .mutate(
            Method::AccountStorageSignIn,
            ActionId::new(kr_ipc::new_uuid()),
            target(environment_id),
            &AccountSignInParams {},
        )
        .await
        .expect("the request reaches the daemon");
    let read = client
        .request(
            Method::BackupRead,
            &BackupReadParams::Bundle {
                locator: Uuid::from_bytes([0x61; 16]),
            },
        )
        .await
        .expect("the request reaches the daemon");
    let write = client
        .mutate(
            Method::BackupBundleWrite,
            ActionId::new(kr_ipc::new_uuid()),
            target(environment_id),
            &BackupBundleWriteParams {
                locator: Uuid::from_bytes([0x61; 16]),
                expected: BackupBundlePlace {
                    write_sequence: U64::new(1),
                    revision: Nullable::null(),
                    recovery: Nullable::null(),
                },
                request_id: Uuid::from_bytes([0x62; 16]),
                signed_at_ms: TimestampMs::new(1),
                sealed_bundle: Bytes::new(vec![0; 2048]),
            },
        )
        .await
        .expect("the request reaches the daemon");
    let status = client
        .request(Method::BackupStatus, &BackupStatusParams {})
        .await
        .expect("the request reaches the daemon");
    ServiceRefusals {
        sign_in: refusal(sign_in),
        storage_sign_in: refusal(storage_sign_in),
        read: refusal(read),
        write: refusal(write),
        status: refusal(status),
    }
}

/// KR-REQ-10.02: the requests that need a service the configuration selects, made to a host whose
/// route is closed, are refused with the reason of the closure, whatever the network section says;
/// a service the configuration does not select keeps its own sentence, on a closed host and on an
/// open one; a document the host could not use ends its sign-in refusal with the document's words.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_closed_route_is_the_reason_a_request_that_needs_a_service_is_refused() {
    use kr_protocol::hostinfo::configuration::{FILE_NAME, STORAGE_ORIGIN};

    let key = STORAGE_ORIGIN.key;
    let closed_form = |ending: &str| {
        format!(
            "{key} in this host's configuration document ({FILE_NAME}) selects a storage service, \
             and this host does not reach it, {}, so {ending} until it starts again with a \
             setting it can use",
            closed_tail()
        )
    };
    let open_form = |ending: &str| {
        format!(
            "{key} in this host's configuration document ({FILE_NAME}) selects no storage \
             service, so {ending}"
        )
    };
    let read = "there is nothing to read a backup from";
    let write = "there is no bundle to write";
    let status = "there is nothing to set backups up at";
    let no_managed_service = "this host names no managed service: set voice.broker_origin, \
                              storage.origin or relay.origin in its configuration document to the \
                              managed account service's origin";

    // The managed account service is the storage service, and the network is not selected.
    let mut document = following();
    document.network.enabled = Nullable::some(false);
    document.storage.origin = Nullable::some("https://account.example".to_owned());
    let said =
        what_a_host_says_to_a_request_for_a_service(&document, false, &ScriptedSettings::pac())
            .await;
    assert_eq!(
        said.sign_in,
        closed_clause(),
        "a refused setting is the whole of the sign-in refusal"
    );
    assert_eq!(said.read, closed_form(read));
    assert_eq!(said.write, closed_form(write));
    assert_eq!(said.status, closed_form(status));

    // A storage service its owner runs: its own sign-in is refused for the closure too, and the
    // managed account, which nothing selects, keeps its own sentence.
    let mut document = following();
    document.network.enabled = Nullable::some(false);
    document.storage.origin = Nullable::some("https://storage.example".to_owned());
    let said =
        what_a_host_says_to_a_request_for_a_service(&document, false, &ScriptedSettings::pac())
            .await;
    assert_eq!(
        said.sign_in,
        "this host names no managed service. Its storage.origin names https://storage.example, a \
         service you run, and `kr account sign-in --storage` signs this host in there. To use \
         managed voice or relay leases, set voice.broker_origin or relay.origin to the managed \
         account service's origin",
        "no managed service is named, and the sentence of a host that is not closed stands"
    );
    assert_eq!(said.storage_sign_in, closed_clause());
    assert_eq!(said.read, closed_form(read));

    // No service selected: every sentence is the one of a host that selects none, on a closed host
    // and on an open one.
    for (settings, document) in [
        (ScriptedSettings::pac(), following()),
        (
            ScriptedSettings::of(Raw::MacOs(MacOsSettings::default())),
            following(),
        ),
    ] {
        let said = what_a_host_says_to_a_request_for_a_service(&document, false, &settings).await;
        assert_eq!(said.sign_in, no_managed_service);
        assert_eq!(said.read, open_form(read));
        assert_eq!(said.write, open_form(write));
        assert_eq!(said.status, open_form(status));
    }

    // A document the host could not use: the sign-in refusal says the document's words, and ends
    // by saying what a start does, which is not the promise that it reaches the service again.
    let said = what_a_host_says_to_a_request_for_a_service(
        &ConfigurationDocument::empty(),
        true,
        &ScriptedSettings::pac(),
    )
    .await;
    assert!(
        said.sign_in.contains("could not use")
            && said.sign_in.ends_with(
                "; this host's daemon reads its configuration document again when it starts, and \
                 the configuration-proxy check of `kr doctor` says what its proxy setting does \
                 then"
            ),
        "{}",
        said.sign_in
    );
}

/// What `kr doctor` says of a daemon that starts over `document` on a machine whose proxy
/// settings are `settings`.
async fn the_doctor_of_a_host_following(
    document: &ConfigurationDocument,
    settings: &std::sync::Arc<ScriptedSettings>,
) -> Vec<kr_protocol::hostinfo::DoctorCheck> {
    let machine = TempHost::create();
    write_document(&machine.environment(), document);
    let controller = start_following(&machine, settings).await;
    let (mut client, _serving) = local_client(&controller, &machine).await;
    the_doctor_now(&mut client).await
}

/// What `kr doctor` says now, to a client of the daemon.
async fn the_doctor_now(client: &mut LocalClient) -> Vec<kr_protocol::hostinfo::DoctorCheck> {
    let doctor: kr_protocol::hostinfo::HostDoctorResult =
        net_support::pairing::read(client, Method::HostDoctor, &())
            .await
            .expect("the host's diagnostics");
    doctor.checks
}

/// KR-REQ-10.02: `kr doctor` says which proxy a host follows and whether its route is closed, as
/// two checks of their own: a closed route is a warning with its reason in both and the network
/// check does not blame a document; an open route says what it follows and warns of nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_doctor_says_which_proxy_a_host_follows_and_whether_its_route_is_closed() {
    use kr_controller::config::{PROXY_CHECK_ID, ROUTE_CHECK_ID};

    let checks = the_doctor_of_a_host_following(&following(), &ScriptedSettings::pac()).await;
    let route = check_named(&checks, ROUTE_CHECK_ID);
    assert_eq!(route.status, DoctorStatus::Warning, "{route:?}");
    assert!(
        route.detail().contains(PAC_REASON)
            && route.detail().contains("was closed when it started"),
        "{route:?}"
    );
    let proxy = check_named(&checks, PROXY_CHECK_ID);
    assert_eq!(proxy.status, DoctorStatus::Warning, "{proxy:?}");
    assert!(
        proxy.detail().contains(PAC_REASON)
            && proxy
                .detail()
                .contains("it sends no request to a service until it starts again"),
        "{proxy:?}"
    );
    let network = check_named(&checks, "configuration-network");
    assert!(
        network
            .detail()
            .contains("this host's route to its services is closed (see the check of the proxy)")
            && !network.detail().contains("a document it could not use"),
        "{network:?}"
    );

    let direct = ScriptedSettings::of(Raw::MacOs(MacOsSettings::default()));
    let checks = the_doctor_of_a_host_following(&following(), &direct).await;
    assert_eq!(
        check_named(&checks, ROUTE_CHECK_ID).status,
        DoctorStatus::Ok
    );
    let proxy = check_named(&checks, PROXY_CHECK_ID);
    assert_eq!(proxy.status, DoctorStatus::Ok, "{proxy:?}");
    assert!(
        proxy
            .detail()
            .contains("so this host reaches its services directly"),
        "{proxy:?}"
    );

    let through = ScriptedSettings::https_proxy("127.0.0.1", 3128);
    let checks = the_doctor_of_a_host_following(&following(), &through).await;
    let proxy = check_named(&checks, PROXY_CHECK_ID);
    assert_eq!(proxy.status, DoctorStatus::Ok, "{proxy:?}");
    assert!(
        proxy.detail().contains(
            "this host reaches its services through the proxy set in this Mac's network settings"
        ),
        "{proxy:?}"
    );
}

/// A document that follows the platform, as `revision` of the owner's file.
fn following_at(revision: u64) -> ConfigurationDocument {
    let mut document = following();
    document.revision = revision;
    document
}

/// A document that selects nothing about a proxy, as `revision` of the owner's file.
fn silent_at(revision: u64) -> ConfigurationDocument {
    let mut document = ConfigurationDocument::empty();
    document.revision = revision;
    document
}

/// The status and detail of the check `id`, for an assertion that names both.
fn status_and_detail(
    checks: &[kr_protocol::hostinfo::DoctorCheck],
    id: &str,
) -> (DoctorStatus, String) {
    let check = check_named(checks, id);
    (check.status, check.detail().to_owned())
}

/// KR-REQ-10.02: a machine's proxy setting that changes after the daemon started changes nothing
/// the daemon does; `kr doctor` reads it again, tells the route in force first and what the next
/// start would do after it, and warns where the next start would close or open every route; a
/// change of the setting alone never makes the network check warn.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_change_of_the_machines_setting_after_the_start_is_told_against_the_route_in_force() {
    use kr_controller::config::{PROXY_CHECK_ID, ROUTE_CHECK_ID};

    let named: kr_transport::config::ProxyUrl = "http://127.0.0.1:3128".parse().expect("a proxy");
    let machine = TempHost::create();
    write_document(&machine.environment(), &following());
    let settings = ScriptedSettings::https_proxy("127.0.0.1", 3128);
    let controller = start_following(&machine, &settings).await;
    let (mut client, _serving) = local_client(&controller, &machine).await;
    let in_force = "this host reaches its services through the proxy set in this Mac's network \
                    settings, because network.platform_proxy is true and network.proxy_url names \
                    none";

    // The setting is what it was at the start.
    let checks = the_doctor_now(&mut client).await;
    assert_eq!(settings.reads(), 2, "the doctor reads the machine again");
    let (status, detail) = status_and_detail(&checks, PROXY_CHECK_ID);
    assert_eq!((status, detail.as_str()), (DoctorStatus::Ok, in_force));
    assert_eq!(
        status_and_detail(&checks, "configuration-network").0,
        DoctorStatus::Ok
    );

    // A script is set now, a setting the next start would refuse.
    settings.set(ScriptedSettings::pac_raw());
    let checks = the_doctor_now(&mut client).await;
    let (status, detail) = status_and_detail(&checks, PROXY_CHECK_ID);
    assert_eq!(status, DoctorStatus::Warning, "{detail}");
    assert!(
        detail.starts_with(in_force)
            && detail.contains(&format!(
                "; {PAC_REASON}; the next start closes every route to a service until the \
                 setting changes, and this host keeps the route above until then"
            )),
        "{detail}"
    );
    assert_eq!(
        status_and_detail(&checks, ROUTE_CHECK_ID).0,
        DoctorStatus::Ok,
        "the route in force is open"
    );
    let (status, detail) = status_and_detail(&checks, "configuration-network");
    assert_eq!(
        status,
        DoctorStatus::Ok,
        "a platform-only change is no document change: {detail}"
    );
    assert_eq!(
        controller.started_outbound().expect("a route"),
        Outbound::Through(named.clone()),
        "the route in force does not move"
    );

    // The machine cannot be read just now.
    settings.set(Raw::Unreadable(Source::MacOs));
    let checks = the_doctor_now(&mut client).await;
    let (status, detail) = status_and_detail(&checks, PROXY_CHECK_ID);
    assert_eq!(status, DoctorStatus::Warning, "{detail}");
    assert!(
        detail.starts_with(in_force)
            && detail.ends_with(
                "; this host could not read this Mac's network settings just now; it keeps the \
                 route above"
            ),
        "{detail}"
    );
    assert_eq!(
        status_and_detail(&checks, "configuration-network").0,
        DoctorStatus::Ok
    );

    // The proxy is another one, then none.
    for raw in [
        ScriptedSettings::https_proxy_raw("127.0.0.1", 3129),
        ScriptedSettings::direct_raw(),
    ] {
        settings.set(raw);
        let checks = the_doctor_now(&mut client).await;
        let (status, detail) = status_and_detail(&checks, PROXY_CHECK_ID);
        assert_eq!(status, DoctorStatus::Warning, "{detail}");
        assert!(
            detail.starts_with(in_force)
                && detail.ends_with(
                    "; what is now set in this Mac's network settings differs from what was set \
                     when this host started; this host keeps the route above until it starts \
                     again"
                ),
            "{detail}"
        );
        assert_eq!(
            status_and_detail(&checks, "configuration-network").0,
            DoctorStatus::Ok
        );
    }

    // The setting is what it was at the start again: nothing to tell.
    settings.set(ScriptedSettings::https_proxy_raw("127.0.0.1", 3128));
    let checks = the_doctor_now(&mut client).await;
    let (status, detail) = status_and_detail(&checks, PROXY_CHECK_ID);
    assert_eq!((status, detail.as_str()), (DoctorStatus::Ok, in_force));
    assert_eq!(settings.reads(), 7, "every doctor answer reads it once");
}

/// KR-REQ-10.02: a host whose route is closed says, when the setting is put right on the machine,
/// that the next start opens every route, and that the route in force stays closed until then.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_closed_route_stays_closed_when_the_machines_setting_is_put_right_until_the_next_start() {
    use kr_controller::config::{PROXY_CHECK_ID, ROUTE_CHECK_ID};

    let machine = TempHost::create();
    write_document(&machine.environment(), &following());
    let settings = ScriptedSettings::pac();
    let controller = start_following(&machine, &settings).await;
    let (mut client, _serving) = local_client(&controller, &machine).await;
    let closed_in_force = format!(
        "this host's route to its services was closed when it started: {PAC_REASON}; it sends no \
         request to a service until it starts again with a setting it can use"
    );

    for raw in [
        ScriptedSettings::direct_raw(),
        ScriptedSettings::https_proxy_raw("127.0.0.1", 3128),
    ] {
        settings.set(raw);
        let checks = the_doctor_now(&mut client).await;
        let (status, detail) = status_and_detail(&checks, PROXY_CHECK_ID);
        assert_eq!(status, DoctorStatus::Warning, "{detail}");
        assert!(
            detail.starts_with(&closed_in_force)
                && detail.ends_with(
                    "; what is now set in this Mac's network settings can be followed; every \
                     route to a service opens at the next start"
                ),
            "{detail}"
        );
        assert_eq!(
            status_and_detail(&checks, ROUTE_CHECK_ID).0,
            DoctorStatus::Warning,
            "the route in force is still closed"
        );
        assert_eq!(
            status_and_detail(&checks, "configuration-network").0,
            DoctorStatus::Ok,
            "a platform-only change is no document change"
        );
        assert!(
            matches!(
                controller.started_outbound().expect("a route"),
                Outbound::Closed(_)
            ),
            "the route in force does not move"
        );
    }

    // The machine cannot be read just now.
    settings.set(Raw::Unreadable(Source::MacOs));
    let checks = the_doctor_now(&mut client).await;
    let (status, detail) = status_and_detail(&checks, PROXY_CHECK_ID);
    assert_eq!(status, DoctorStatus::Warning, "{detail}");
    assert!(
        detail.starts_with(&closed_in_force)
            && detail.ends_with(
                "; this host could not read this Mac's network settings just now; it keeps the \
                 route above"
            ),
        "{detail}"
    );
}

/// KR-REQ-10.02: an edit of the document's proxy inputs after the start is told as what the next
/// start does with the document and the machine's setting now, and the machine is not blamed for
/// the edit; an edit puts the document change in the network check.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_edit_of_the_proxy_inputs_after_the_start_is_told_as_what_the_next_start_does() {
    use kr_controller::config::PROXY_CHECK_ID;

    // Started over a document that follows no proxy, on a machine that names one.
    let machine = TempHost::create();
    write_document(&machine.environment(), &silent_at(1));
    let settings = ScriptedSettings::https_proxy("127.0.0.1", 3128);
    let controller = start_following(&machine, &settings).await;
    let (mut client, _serving) = local_client(&controller, &machine).await;
    assert_eq!(
        settings.reads(),
        0,
        "a key that is off reads nothing for the route"
    );

    let checks = the_doctor_now(&mut client).await;
    let (status, detail) = status_and_detail(&checks, PROXY_CHECK_ID);
    assert_eq!(status, DoctorStatus::Ok, "{detail}");
    assert!(
        detail.ends_with(
            "a proxy is set in this Mac's network settings, and this host does not use it, \
             because network.platform_proxy is not true"
        ),
        "{detail}"
    );
    assert_eq!(
        status_and_detail(&checks, "configuration-network").0,
        DoctorStatus::Ok
    );

    // The owner turns the key on: the next start goes through the proxy; not a platform change.
    write_document(&machine.environment(), &following_at(2));
    let checks = the_doctor_now(&mut client).await;
    let (status, detail) = status_and_detail(&checks, PROXY_CHECK_ID);
    assert_eq!(status, DoctorStatus::Ok, "{detail}");
    assert!(
        detail.contains(
            "the configuration document now makes this host follow this Mac's network settings, \
             so the next start sends its requests to a service through the proxy set there"
        ) && !detail.contains("differs"),
        "{detail}"
    );
    assert_eq!(
        status_and_detail(&checks, "configuration-network").0,
        DoctorStatus::Warning,
        "an edit is a document change"
    );

    // The machine now names a script: the next start closes, and the edit is the cause told.
    settings.set(ScriptedSettings::pac_raw());
    let checks = the_doctor_now(&mut client).await;
    let (status, detail) = status_and_detail(&checks, PROXY_CHECK_ID);
    assert_eq!(status, DoctorStatus::Warning, "{detail}");
    assert!(
        detail.contains(&format!(
            "the configuration document now makes this host follow this Mac's network \
             settings, and {PAC_REASON}, so the next start closes every route to a service until \
             the setting or the document changes"
        )) && !detail.contains("differs"),
        "{detail}"
    );
}

/// KR-REQ-10.02: a host that started over a document it could not use and finds it usable now says
/// that what the document selects is read again at the next start, and, where the document now
/// follows the platform, that whether every route opens depends on the setting it follows, which
/// only the proxy check can say; where the document follows nothing, every route opens.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_that_started_over_an_unusable_document_does_not_promise_what_a_setting_may_close() {
    use kr_controller::config::{PROXY_CHECK_ID, ROUTE_CHECK_ID};

    let machine = TempHost::create();
    net_support::write_unusable_document(&machine);
    let settings = ScriptedSettings::pac();
    let controller = start_following(&machine, &settings).await;
    let (mut client, _serving) = local_client(&controller, &machine).await;
    assert!(
        controller.startup().unusable.is_some(),
        "the host started over a document it could not use"
    );

    // Still unusable: the host says so and promises nothing.
    let checks = the_doctor_now(&mut client).await;
    assert_eq!(
        status_and_detail(&checks, ROUTE_CHECK_ID).0,
        DoctorStatus::Warning
    );
    let (_, detail) = status_and_detail(&checks, "configuration-network");
    assert!(
        detail.contains("this host started over a configuration document it could not use")
            && !detail.contains("can be used now")
            && !detail.contains("now lets every route"),
        "{detail}"
    );

    // Put right with the key on: what it selects is read again, and the setting decides the rest.
    for raw in [
        ScriptedSettings::pac_raw(),
        Raw::Unreadable(Source::MacOs),
        ScriptedSettings::direct_raw(),
        ScriptedSettings::https_proxy_raw("127.0.0.1", 3128),
    ] {
        settings.set(raw);
        write_document(&machine.environment(), &following_at(2));
        let checks = the_doctor_now(&mut client).await;
        let (status, detail) = status_and_detail(&checks, "configuration-network");
        assert_eq!(status, DoctorStatus::Warning, "{detail}");
        assert!(
            detail.contains(
                "the configuration document can be used now, so what it selects is read again at \
                 the next start; whether every route a proxy governs opens then depends on the \
                 proxy setting it follows, which the configuration-proxy check says"
            ) && !detail.contains("every route a proxy governs open at the next start")
                && !detail.contains("now lets every route"),
            "{detail}"
        );
        assert_eq!(
            status_and_detail(&checks, ROUTE_CHECK_ID).0,
            DoctorStatus::Warning,
            "the route in force is still closed"
        );
    }
    let proxy = status_and_detail(&the_doctor_now(&mut client).await, PROXY_CHECK_ID);
    assert!(
        proxy.1.contains("the configuration document now makes this host follow this Mac's network settings, so the next start sends"),
        "{proxy:?}"
    );

    // Put right with the key off: every route a proxy governs opens, as before.
    write_document(&machine.environment(), &silent_at(3));
    let checks = the_doctor_now(&mut client).await;
    let (status, detail) = status_and_detail(&checks, "configuration-network");
    assert_eq!(status, DoctorStatus::Warning, "{detail}");
    assert!(
        detail.contains(
            "the configuration document can be used now, so what it selects and every route a \
             proxy governs open at the next start"
        ) && !detail.contains("depends on the proxy setting"),
        "{detail}"
    );
}

/// The row `network.platform_proxy.origin` of what the daemon reports, when it has one.
async fn origin_row(
    controller: &std::sync::Arc<kr_controller::service::Controller>,
) -> Option<kr_protocol::hostinfo::EffectiveValue> {
    controller
        .effective_configuration()
        .await
        .values
        .into_iter()
        .find(|row| row.key == "network.platform_proxy.origin")
}

/// The row `network.platform_proxy` of what the daemon reports.
async fn key_row(
    controller: &std::sync::Arc<kr_controller::service::Controller>,
) -> kr_protocol::hostinfo::EffectiveValue {
    controller
        .effective_configuration()
        .await
        .values
        .into_iter()
        .find(|row| row.key == "network.platform_proxy")
        .expect("the key's own row")
}

/// KR-REQ-10.02: the proxy a host follows from its machine's settings is a row of its own in the
/// report, which says what is in force and not what the document or the machine say now: it keeps
/// the proxy of the start when the key is taken out of the document and when the machine's setting
/// changes, it is absent where nothing is followed, and its address is a location.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_report_names_the_proxy_a_host_follows_as_it_stood_when_the_host_started() {
    use kr_protocol::hostinfo::configuration::{ValueEffect, ValueSource};
    use kr_protocol::hostinfo::export::ContentClass;

    let named: kr_transport::config::ProxyUrl = "http://127.0.0.1:3128".parse().expect("a proxy");
    let machine = TempHost::create();
    write_document(&machine.environment(), &following_at(1));
    let settings = ScriptedSettings::https_proxy("127.0.0.1", 3128);
    let controller = start_following(&machine, &settings).await;

    let row = origin_row(&controller).await;
    assert!(row.is_some(), "a followed proxy has its row");
    let row = row.expect("the row");
    assert_eq!(row.value(), named.to_string());
    assert_eq!(row.class(), ContentClass::Location);
    assert_eq!(row.source, ValueSource::HostConfiguration);
    assert_eq!(row.origin.0.as_deref(), Some("this Mac's network settings"));
    assert_eq!(row.effect, ValueEffect::NextStart);
    assert!(
        row.about()
            .contains("the configuration document has no such member"),
        "{}",
        row.about()
    );

    // The key is taken out of the document and the machine names another proxy: no restart.
    write_document(&machine.environment(), &silent_at(2));
    settings.set(ScriptedSettings::https_proxy_raw("127.0.0.1", 3129));
    let row = origin_row(&controller).await;
    assert!(row.is_some(), "the row stays");
    let row = row.expect("the row");
    assert_eq!(row.value(), named.to_string(), "the proxy in force");
    assert_eq!(row.source, ValueSource::HostConfiguration);
    let key = key_row(&controller).await;
    assert_eq!((key.value(), key.source), ("false", ValueSource::Default));

    // Nothing is followed: the key is off, the document names a proxy, the setting is closed or direct.
    let mut proxied = following_at(1);
    proxied.network.proxy_url = Nullable::some("http://127.0.0.1:3199".to_owned());
    for (document, raw) in [
        (
            silent_at(1),
            ScriptedSettings::https_proxy_raw("127.0.0.1", 3128),
        ),
        (
            proxied,
            ScriptedSettings::https_proxy_raw("127.0.0.1", 3128),
        ),
        (following_at(1), ScriptedSettings::pac_raw()),
        (following_at(1), ScriptedSettings::direct_raw()),
    ] {
        let machine = TempHost::create();
        write_document(&machine.environment(), &document);
        let settings = ScriptedSettings::of(raw);
        let controller = start_following(&machine, &settings).await;
        let row = origin_row(&controller).await;
        assert!(row.is_none(), "{row:?}");
    }

    // A paired device reads the report in its withheld form: the origin row is held to its class and
    // its length, no word of the report carries the proxy's address, and the checks say where the
    // proxy was read from.
    let owner = kr_crypto::keys::DeviceKeys::generate().expect("owner keys");
    let host = kr_controller::testing::with_platform_settings(
        ScriptedSettings::https_proxy("127.0.0.1", 31287),
        net_support::Host::start_with_document(&owner, &following_at(1)),
    )
    .await;
    let (_device, session) = net_support::paired_device(
        &host,
        &owner,
        &[kr_protocol::rights::ActionRight::SessionView],
    )
    .await;
    let doctor: kr_protocol::hostinfo::HostDoctorResult = session
        .read(Method::HostDoctor, &())
        .await
        .expect("host.doctor is served to the device");
    let proxy: kr_transport::config::ProxyUrl = "http://127.0.0.1:31287".parse().expect("a proxy");
    let remote = doctor
        .configuration
        .values
        .iter()
        .find(|row| row.key == "network.platform_proxy.origin")
        .expect("a paired device reads the row of the followed proxy");
    assert_eq!(remote.class(), ContentClass::Location);
    assert_eq!(
        remote.value(),
        kr_protocol::hostinfo::export::withheld(ContentClass::Location, &proxy.to_string())
    );
    let sent = serde_json::to_string(&doctor).expect("the answer serialises");
    assert!(
        !sent.contains("31287"),
        "the proxy's address reached a paired device: {sent}"
    );
    let check = check_named(&doctor.checks, kr_controller::config::PROXY_CHECK_ID);
    assert!(
        check.detail().contains("this Mac's network settings"),
        "{}",
        check.detail()
    );
    session.close();
    host.stop().await;
}

/// What a daemon that follows a proxy its machine names, over a document that selects a storage
/// service at `origin`, finds of the login stored for it, and what the proxy heard at the start.
struct LoginHeard {
    /// What reading the stored login found.
    item: kr_controller::config::ProxyItem,
    /// Whether the route holds a login.
    held: bool,
    /// What the proxy's own record says each request carried.
    logins: Vec<connect_proxy::Login>,
    /// The status of the network check.
    status: DoctorStatus,
    /// The detail of the network check.
    detail: String,
    /// The daemon that started, which a request can be made through afterwards.
    controller: std::sync::Arc<kr_controller::service::Controller>,
    /// The listener of the storage service's address, held until the case ends so that no later
    /// listener of another case takes its port while the daemon may still be asked for it.
    _storage_listener: std::net::TcpListener,
    // Declared last: the directory is removed after the daemon has let go of its files.
    _machine: TempHost,
}

/// Starts a daemon that follows the proxy `proxy`, with a login for `password` stored for the proxy
/// at `stored_for` when it is given, and says what it found.
async fn what_a_followed_proxy_hears(
    proxy: &ConnectProxy,
    stored_for: Option<(&str, &str)>,
) -> LoginHeard {
    let named: kr_transport::config::ProxyUrl = proxy.url.parse().expect("a proxy address");
    let port = i64::from(named.as_url().port().expect("the proxy has a port"));
    let host = named.as_url().host_str().expect("a host").to_owned();
    // The storage service gives the start check an address to ask the proxy for.
    let (origin, _authority, storage_listener) = unreached();
    let mut document = following();
    document.storage.origin = Nullable::some(origin);
    let machine = TempHost::create();
    write_document(&machine.environment(), &document);
    if let Some((origin, password)) = stored_for {
        let store = kr_crypto::store::open_store_in(&machine.environment().secrets_dir())
            .expect("the store the daemon keeps its secrets in")
            .store;
        let name = kr_controller::service::net::proxy_login::item_name(machine.environment_id())
            .expect("the item's name");
        store
            .set(
                &name,
                kr_controller::service::net::proxy_login::item_bytes(
                    origin,
                    format!("user:{password}").as_bytes(),
                )
                .expose(),
            )
            .expect("the item is kept");
    }
    let settings = ScriptedSettings::https_proxy(&host, port);
    let controller = start_following(&machine, &settings).await;
    let (mut client, _serving) = local_client(&controller, &machine).await;
    let checks = the_doctor_now(&mut client).await;
    let network = check_named(&checks, "configuration-network");
    LoginHeard {
        item: controller.startup().proxy_item,
        held: controller.startup().proxy_login.is_some(),
        logins: proxy.logins(),
        status: network.status,
        detail: network.detail().to_owned(),
        controller,
        _storage_listener: storage_listener,
        _machine: machine,
    }
}

/// KR-REQ-10.02: a login stored for the proxy a machine names is sent to that proxy and to no other.
/// It is sent when the origin it was stored for is the proxy's own, and not when it was stored for
/// another port, another scheme or another host: the check of the proxy at the start carries none,
/// and the diagnostics say that the login was made for another proxy. A proxy that refuses the login
/// stops the host's requests through it. A login sent to a followed `http` proxy is said to be sent
/// in clear.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_login_stored_for_the_proxy_a_machine_names_is_sent_to_that_proxy_and_no_other() {
    use connect_proxy::Login;
    use kr_controller::config::ProxyItem;

    const PASSWORD: &str = "p4ss-planted-5c1e";
    let a_proxy = || ConnectProxy::authenticating("user", PASSWORD, "Basic realm=\"proxy\"");
    let another_proxy_said = "the stored proxy login was made for another proxy";

    // (a) The origin it was stored for is the followed proxy's own: the login is sent, and the
    // check says (d) that it is sent in clear, as the address of the proxy the host follows is an
    // http one.
    let proxy = a_proxy().await;
    let heard = what_a_followed_proxy_hears(&proxy, Some((&proxy.url, PASSWORD))).await;
    assert_eq!(heard.item, ProxyItem::Held, "{}", heard.detail);
    assert!(heard.held, "the route holds the login");
    assert_eq!(heard.logins, vec![Login::Right], "the check carries it");
    assert!(
        heard.detail.contains(
            "the login is sent in clear to the proxy, because the proxy's address is an http one"
        ),
        "the followed proxy is an http one: {}",
        heard.detail
    );
    assert!(!heard.detail.contains(PASSWORD), "{}", heard.detail);

    // (a') Another port, then another scheme: not the proxy this host follows, so none is sent.
    for (scheme, step) in [("http", 1), ("https", 0)] {
        let proxy = a_proxy().await;
        let other = format!("{scheme}://127.0.0.1:{}", proxy_port(&proxy) + step);
        let heard = what_a_followed_proxy_hears(&proxy, Some((&other, PASSWORD))).await;
        assert_eq!(
            heard.item,
            ProxyItem::ForAnotherProxy,
            "{other}: {}",
            heard.detail
        );
        assert!(!heard.held, "{other}: the route holds no login");
        assert_eq!(heard.logins, vec![Login::Absent], "{other}: none is sent");
        assert!(
            heard.detail.contains(another_proxy_said),
            "{other}: {}",
            heard.detail
        );
        assert_eq!(
            heard.status,
            DoctorStatus::Warning,
            "{other}: the check warns of a login made for another proxy: {}",
            heard.detail
        );
    }

    // (b) Another host's proxy: none is sent.
    let proxy = a_proxy().await;
    let heard =
        what_a_followed_proxy_hears(&proxy, Some(("http://proxy.example:3128", PASSWORD))).await;
    assert_eq!(heard.item, ProxyItem::ForAnotherProxy, "{}", heard.detail);
    assert!(!heard.held, "the route holds no login");
    assert_eq!(heard.logins, vec![Login::Absent], "none is sent");
    assert!(
        heard.detail.contains(another_proxy_said),
        "{}",
        heard.detail
    );
    assert_eq!(
        heard.status,
        DoctorStatus::Warning,
        "the check warns of a login made for another proxy: {}",
        heard.detail
    );

    // (c) A proxy that refuses the login: the host stops its requests through the proxy.
    let proxy = a_proxy().await;
    let heard = what_a_followed_proxy_hears(&proxy, Some((&proxy.url, "not-the-password"))).await;
    assert_eq!(heard.item, ProxyItem::Held, "{}", heard.detail);
    assert_eq!(
        heard.logins,
        vec![Login::Wrong],
        "the check's own request, and no other"
    );
    assert!(
        heard.detail.contains(
            "the proxy refused the login this host holds, so this host starts no new request through the proxy"
        ),
        "{}",
        heard.detail
    );
    assert_eq!(
        heard.status,
        DoctorStatus::Warning,
        "the check warns of a login the proxy refused: {}",
        heard.detail
    );

    // The refusal stands: a request made after it is stopped by the host with the refusal's words,
    // and neither the proxy nor the address the request was for hears of it.
    let before = (proxy.logins(), proxy.accepted(), proxy.calls().len());
    let (repository, _, repository_listener) = unreached();
    let stopped = fetch_error(
        heard.controller.catalogue().transport(),
        &format!("{repository}/1.root.json"),
    )
    .await
    .expect_err("a proxy that refused the login is sent nothing more");
    let clause = heard
        .controller
        .proxy_login_stop_clause()
        .expect("the host kept the refusal");
    assert!(stopped.contains(clause), "{stopped}");
    assert!(
        nothing_reached(&repository_listener),
        "the request went round the proxy"
    );
    assert_eq!(
        (proxy.logins(), proxy.accepted(), proxy.calls().len()),
        before,
        "the proxy heard nothing more after it refused the login"
    );
}

/// KR-REQ-10.02, on a host whose platform has no proxy reader: a daemon that follows the platform's
/// proxy reads its machine's own store, finds no reader, and closes the route with the platform's
/// reason. Nothing is scripted. The proxy check and the route check say so, and nothing goes direct.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_whose_platform_has_no_reader_closes_its_route_for_a_key_that_follows_the_platform()
{
    use kr_controller::config::{PROXY_CHECK_ID, ROUTE_CHECK_ID};

    const NO_READER: &str =
        "this host reads no proxy setting on this platform, though network.platform_proxy is true";

    // Every address a direct route would reach is listened on, and none is answered.
    let relay = listening();
    let (storage, _, storage_listener) = unreached();
    let (repository, _, repository_listener) = unreached();
    let mut document = following();
    document.network.enabled = Nullable::some(true);
    document.network.relay_urls =
        Nullable::some(vec![format!("https://127.0.0.1:{}", port_of(&relay))]);
    document.storage.origin = Nullable::some(storage);
    let machine = TempHost::create();
    write_document(&machine.environment(), &document);
    let environment = machine.environment();
    let environment = &environment;
    let environment_id = machine.environment_id();
    // No settings are given to the start: the daemon reads what this platform holds.
    let controller =
        kr_controller::testing::taken_over(|| start_controller_once(environment, environment_id))
            .await
            .expect("the daemon starts");

    let started = controller.startup();
    assert_eq!(
        started.route_closed.map(|closed| closed.reason),
        Some(Reason::NoReader),
        "a platform with no reader closes the route for its own reason"
    );
    assert!(started.unusable.is_none(), "the document is usable");
    let Outbound::Closed(refusal) = controller.started_outbound().expect("a route") else {
        panic!("a platform with no reader leaves a route");
    };
    assert!(
        refusal.contains("route to services closed") && refusal.contains(NO_READER),
        "the refusal says so: {refusal}"
    );
    assert!(
        controller.network_guard().is_none(),
        "no network endpoint is built"
    );
    let refused = fetch_error(
        controller.catalogue().transport(),
        &format!("{repository}/1.root.json"),
    )
    .await
    .expect_err("the closed route fetches nothing");
    assert!(refused.contains("route to services closed"), "{refused}");
    for listener in [&relay, &storage_listener, &repository_listener] {
        assert!(nothing_reached(listener), "an address was reached");
    }

    let (mut client, _serving) = local_client(&controller, &machine).await;
    let checks = the_doctor_now(&mut client).await;
    let remedy = |check: &kr_protocol::hostinfo::DoctorCheck| {
        check.remedy().is_some_and(|remedy| {
            remedy.contains("network.proxy_url")
                && remedy.contains("network.platform_proxy to false")
        })
    };
    let route = check_named(&checks, ROUTE_CHECK_ID);
    assert_eq!(route.status, DoctorStatus::Warning, "{route:?}");
    assert!(
        route.detail().contains(NO_READER) && route.detail().contains("was closed when it started"),
        "{route:?}"
    );
    assert!(remedy(route), "{route:?}");
    let proxy = check_named(&checks, PROXY_CHECK_ID);
    assert_eq!(proxy.status, DoctorStatus::Warning, "{proxy:?}");
    assert!(
        proxy.detail().contains(NO_READER)
            && proxy
                .detail()
                .contains("it sends no request to a service until it starts again"),
        "{proxy:?}"
    );
    assert!(remedy(proxy), "{proxy:?}");
    let network = check_named(&checks, "configuration-network");
    assert!(
        network
            .detail()
            .contains("this host's route to its services is closed (see the check of the proxy)"),
        "{network:?}"
    );
}

/// The port of the proxy `proxy`.
fn proxy_port(proxy: &ConnectProxy) -> u16 {
    proxy
        .url
        .rsplit(':')
        .next()
        .and_then(|port| port.parse().ok())
        .expect("the proxy's port")
}

/// A file that the compiler reads as source of a package, by its path from the package's root.
struct Input {
    path: std::path::PathBuf,
    text: String,
    tokens: proc_macro2::TokenStream,
}

/// Why the scan cannot cover `what`.
fn cannot_cover(what: &Path, why: impl std::fmt::Display) -> String {
    format!("the scan cannot cover {}: {why}", what.display())
}

/// The files whose names end in `.rs` below `folder`. A symbolic link is an input that the scan
/// does not follow, so it is refused.
fn rust_files_below(folder: &Path, found: &mut Vec<std::path::PathBuf>) -> Result<(), String> {
    for entry in std::fs::read_dir(folder).map_err(|error| cannot_cover(folder, error))? {
        let entry = entry.map_err(|error| cannot_cover(folder, error))?;
        let path = entry.path();
        let kind = entry
            .file_type()
            .map_err(|error| cannot_cover(&path, error))?;
        if kind.is_symlink() {
            return Err(cannot_cover(&path, "a symbolic link"));
        } else if kind.is_dir() {
            rust_files_below(&path, found)?;
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            found.push(path);
        }
    }
    Ok(())
}

/// The files that the manifest of the package at `root` names as targets (the library, the
/// binaries, the tests, the benches, the examples, the build script), each joined to the root.
fn manifest_targets(root: &Path) -> Result<Vec<std::path::PathBuf>, String> {
    let manifest = root.join("Cargo.toml");
    let text =
        std::fs::read_to_string(&manifest).map_err(|error| cannot_cover(&manifest, error))?;
    let document: toml_edit::DocumentMut = text
        .parse()
        .map_err(|error| cannot_cover(&manifest, error))?;
    let mut named = Vec::new();
    let mut take = |item: Option<&toml_edit::Item>| {
        if let Some(path) = item.and_then(toml_edit::Item::as_str) {
            named.push(path.to_owned());
        }
    };
    take(document.get("lib").and_then(|lib| lib.get("path")));
    take(
        document
            .get("package")
            .and_then(|package| package.get("build")),
    );
    for kind in ["bin", "test", "bench", "example"] {
        let tables = document
            .get(kind)
            .and_then(toml_edit::Item::as_array_of_tables);
        for table in tables.into_iter().flatten() {
            take(table.get("path"));
        }
    }
    Ok(named.into_iter().map(|name| root.join(name)).collect())
}

/// The text of a plain string literal, or the reason that it is no such literal.
fn string_of(literal: &proc_macro2::Literal) -> Result<String, String> {
    let shown = literal.to_string();
    match shown
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
    {
        Some(text) if !text.contains('\\') => Ok(text.to_owned()),
        _ => Err(format!("a path that is not a plain string: {shown}")),
    }
}

/// The files that `stream` names for the compiler to read: those of `include!("...")` and of
/// `#[path = "..."]`, also inside a macro's body. An include that does not name its file by a
/// plain string is an input that the scan cannot cover.
fn named_files(stream: proc_macro2::TokenStream, named: &mut Vec<String>) -> Result<(), String> {
    use proc_macro2::{Delimiter, TokenTree};
    let trees: Vec<TokenTree> = stream.into_iter().collect();
    for (at, tree) in trees.iter().enumerate() {
        match tree {
            TokenTree::Ident(name) if name == "include" => {
                if let (Some(TokenTree::Punct(bang)), Some(TokenTree::Group(group))) =
                    (trees.get(at + 1), trees.get(at + 2))
                    && bang.as_char() == '!'
                {
                    let argument: Vec<TokenTree> = group.stream().into_iter().collect();
                    let [TokenTree::Literal(path)] = argument.as_slice() else {
                        return Err("an include that does not name its file by a string".to_owned());
                    };
                    named.push(string_of(path)?);
                }
            }
            TokenTree::Punct(hash) if hash.as_char() == '#' => {
                // An attribute, outer or inner: `#[...]` or `#![...]`.
                let rest = &trees[at + 1..];
                let rest = match rest {
                    [TokenTree::Punct(bang), rest @ ..] if bang.as_char() == '!' => rest,
                    rest => rest,
                };
                if let Some(TokenTree::Group(attribute)) = rest.first()
                    && attribute.delimiter() == Delimiter::Bracket
                {
                    paths_of_attribute(attribute.stream(), named)?;
                }
            }
            TokenTree::Group(group) => named_files(group.stream(), named)?,
            _ => {}
        }
    }
    Ok(())
}

/// The files that an attribute names by `path = "..."`, also inside `cfg_attr(...)`.
fn paths_of_attribute(
    stream: proc_macro2::TokenStream,
    named: &mut Vec<String>,
) -> Result<(), String> {
    use proc_macro2::TokenTree;
    let trees: Vec<TokenTree> = stream.into_iter().collect();
    for (at, tree) in trees.iter().enumerate() {
        match tree {
            TokenTree::Ident(name) if name == "path" => {
                if let (Some(TokenTree::Punct(equals)), Some(TokenTree::Literal(path))) =
                    (trees.get(at + 1), trees.get(at + 2))
                    && equals.as_char() == '='
                {
                    named.push(string_of(path)?);
                }
            }
            TokenTree::Group(group) => paths_of_attribute(group.stream(), named)?,
            _ => {}
        }
    }
    Ok(())
}

/// Every source input of the package at `root`, by its path from the root (a file outside the
/// package, which the package reads, by its full path): each `.rs` file below the root (the
/// sources, the test files, the build script, examples and benches), each target that the manifest
/// names, and each file that one of them includes or names as a module's path, wherever it stands.
/// The reason that the scan cannot cover an input is an error: a symbolic link, a file that is no
/// text or no Rust tokens, a file that is named and not there, an include that names its file by
/// anything but a string.
fn inputs(root: &Path) -> Result<Vec<Input>, String> {
    let root = root
        .canonicalize()
        .map_err(|error| cannot_cover(root, error))?;
    let mut queue = manifest_targets(&root)?;
    rust_files_below(&root, &mut queue)?;
    let mut found: Vec<Input> = Vec::new();
    while let Some(path) = queue.pop() {
        let path = path
            .canonicalize()
            .map_err(|error| cannot_cover(&path, error))?;
        let relative = path.strip_prefix(&root).unwrap_or(&path).to_owned();
        if found.iter().any(|input| input.path == relative) {
            continue;
        }
        let text = std::fs::read_to_string(&path).map_err(|error| cannot_cover(&path, error))?;
        let tokens = <proc_macro2::TokenStream as std::str::FromStr>::from_str(&text)
            .map_err(|error| cannot_cover(&path, error))?;
        let mut named = Vec::new();
        named_files(tokens.clone(), &mut named).map_err(|why| cannot_cover(&path, why))?;
        for name in named {
            let target = path
                .parent()
                .expect("a file stands in a folder")
                .join(&name);
            let target = target
                .canonicalize()
                .map_err(|error| cannot_cover(&path, format!("it names {name}: {error}")))?;
            queue.push(target);
        }
        found.push(Input {
            path: relative,
            text,
            tokens,
        });
    }
    found.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(found)
}

/// How often `stream` holds the identifier `name`, in a group or out of one. The name in a
/// comment or in a string is no token of it.
fn count_ident(stream: &proc_macro2::TokenStream, name: &str) -> usize {
    use proc_macro2::TokenTree;
    stream
        .clone()
        .into_iter()
        .map(|tree| match tree {
            TokenTree::Ident(ident) => {
                usize::from(ident.to_string().trim_start_matches("r#") == name)
            }
            TokenTree::Group(group) => count_ident(&group.stream(), name),
            _ => 0,
        })
        .sum()
}

/// The files of the package at `root` that name the lint for unsafe code as a token, in an
/// attribute, a conditional attribute or a macro's body, by their paths from the root, or the
/// reason that the scan cannot cover an input.
fn unsafe_code_holders(root: &Path) -> Result<Vec<std::path::PathBuf>, String> {
    Ok(inputs(root)?
        .into_iter()
        .filter(|input| count_ident(&input.tokens, "unsafe_code") > 0)
        .map(|input| input.path)
        .collect())
}

/// The module that holds the one query of a registry value, by its path from the crate's root.
fn query_module() -> std::path::PathBuf {
    ["src", "net", "platform_proxy", "windows", "query.rs"]
        .iter()
        .collect()
}

/// The scan's own assertion: the package at `root` holds one file that names the lint for unsafe
/// code, the module of the one query, and every input of the package is covered by the scan. The
/// case of the real tree writes the same assertion in its own body.
fn assert_sole_exemption(root: &Path) {
    assert_eq!(
        unsafe_code_holders(root),
        Ok(vec![query_module()]),
        "the files of the package that name the lint for unsafe code"
    );
}

/// A small package in a scratch folder: a manifest, an empty library and the one module that
/// relaxes the rule, with the `planted` files beside them (a path that starts with `../` lands
/// beside the package). The scan takes the package's root, so a case plants in a copy and never
/// in the real tree.
fn scratch_package(planted: &[(&str, &str)]) -> (tempfile::TempDir, std::path::PathBuf) {
    let folder = tempfile::tempdir().expect("a scratch folder");
    let root = folder.path().join("package");
    let write = |path: &str, text: &str| {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().expect("a folder")).expect("makes the folders");
        std::fs::write(path, text).expect("writes a file");
    };
    write(
        "Cargo.toml",
        "[package]\nname = \"scratch\"\nversion = \"0.0.0\"\n",
    );
    write("src/lib.rs", "");
    write(
        &query_module().to_string_lossy(),
        "#![expect(unsafe_code, reason = \"the one query\")]\n",
    );
    for (path, text) in planted {
        write(path, text);
    }
    (folder, root)
}

/// The message that the scan's own assertion fails with on a scratch package with the `planted`
/// files. When the assertion holds, the message says so, and a case that looks for the planted
/// file's name in it fails in its own body.
fn failure_of_the_assertion(planted: &[(&str, &str)]) -> String {
    let (_folder, root) = scratch_package(planted);
    let caught = std::panic::catch_unwind(|| assert_sole_exemption(&root));
    let Err(payload) = caught else {
        return "the assertion held for a package with a planted exemption".to_owned();
    };
    payload
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| {
            payload
                .downcast_ref::<&str>()
                .map(|text| (*text).to_owned())
        })
        .unwrap_or_default()
}

/// KR-REQ-10.02: the crate denies unsafe code, and exactly one module of it relaxes the rule: the
/// one that holds the single query of a registry value. No other source input of the package
/// names the lint: not a file of `src`, not a test file, not the build script.
#[test]
fn only_the_registry_query_module_relaxes_the_crates_unsafe_code_rule() {
    // The assertion of `assert_sole_exemption`, in the body of the case that holds the real tree.
    assert_eq!(
        unsafe_code_holders(Path::new(env!("CARGO_MANIFEST_DIR"))),
        Ok(vec![query_module()]),
        "the files of the package that name the lint for unsafe code"
    );
}

/// KR-REQ-10.02: the scan's baseline. The scratch package passes the assertion, and so does one
/// with files that only mention the lint in a comment, in a string and in the middle of a name.
#[test]
fn a_file_that_only_mentions_the_lint_in_text_is_no_exemption() {
    let (_folder, root) = scratch_package(&[]);
    assert_eq!(
        unsafe_code_holders(&root),
        Ok(vec![query_module()]),
        "the scratch package alone"
    );
    let (_folder, root) = scratch_package(&[(
        "src/decoys.rs",
        "//! unsafe_code\n/// unsafe_code\nconst A: &str = \"unsafe_code\";\n\
         fn the_unsafe_code_case() {}\n/* #![allow(unsafe_code)] */\n",
    )]);
    assert_eq!(
        unsafe_code_holders(&root),
        Ok(vec![query_module()]),
        "a file that mentions the lint in text only"
    );
}

/// KR-REQ-10.02: an inner attribute in another file fails the scan's assertion.
#[test]
fn an_inner_attribute_in_another_file_fails_the_assertion() {
    let message = failure_of_the_assertion(&[("src/inner.rs", "#![allow(unsafe_code)]\n")]);
    assert!(message.contains("inner.rs"), "{message}");
}

/// KR-REQ-10.02: a conditional attribute fails it.
#[test]
fn a_conditional_attribute_fails_the_assertion() {
    let message = failure_of_the_assertion(&[(
        "src/conditional.rs",
        "#![cfg_attr(test, allow(unsafe_code))]\n",
    )]);
    assert!(message.contains("conditional.rs"), "{message}");
}

/// KR-REQ-10.02: an expectation fails it.
#[test]
fn an_expectation_fails_the_assertion() {
    let message = failure_of_the_assertion(&[("src/expecting.rs", "#![expect(unsafe_code)]\n")]);
    assert!(message.contains("expecting.rs"), "{message}");
}

/// KR-REQ-10.02: an attribute inside a macro fails it.
#[test]
fn an_attribute_inside_a_macro_fails_the_assertion() {
    let message = failure_of_the_assertion(&[(
        "src/in_a_macro.rs",
        "macro_rules! relaxed { () => { #[allow(unsafe_code)] fn relaxed() {} }; }\n",
    )]);
    assert!(message.contains("in_a_macro.rs"), "{message}");
}

/// KR-REQ-10.02: a file that another file includes fails it, whatever its name ends in.
#[test]
fn an_included_file_fails_the_assertion() {
    let message = failure_of_the_assertion(&[
        ("src/lib.rs", "include!(\"included.inc\");\n"),
        ("src/included.inc", "#![allow(unsafe_code)]\n"),
    ]);
    assert!(message.contains("included.inc"), "{message}");
}

/// KR-REQ-10.02: a test file fails it. The path is one of the two test files that the library
/// itself compiles.
#[test]
fn a_test_file_fails_the_assertion() {
    let message = failure_of_the_assertion(&[(
        "tests/net_support/pooled_origin.rs",
        "#![allow(unsafe_code)]\n",
    )]);
    assert!(message.contains("pooled_origin.rs"), "{message}");
}

/// KR-REQ-10.02: a build script fails it.
#[test]
fn a_build_script_fails_the_assertion() {
    let message = failure_of_the_assertion(&[("build.rs", "#![allow(unsafe_code)]\n")]);
    assert!(message.contains("build.rs"), "{message}");
}

/// KR-REQ-10.02: a file outside the package that the package reads is scanned: an include, a path
/// module and a target of the manifest each name a file beside the package, and the assertion
/// fails naming it.
#[test]
fn a_file_outside_the_package_that_it_reads_fails_the_assertion() {
    for planted in [
        &[
            ("src/lib.rs", "include!(\"../../outside.rs\");\n"),
            ("../outside.rs", "#![allow(unsafe_code)]\n"),
        ],
        &[
            (
                "src/lib.rs",
                "#[path = \"../../outside.rs\"]\nmod outside;\n",
            ),
            ("../outside.rs", "#![allow(unsafe_code)]\n"),
        ],
        &[
            (
                "Cargo.toml",
                "[package]\nname = \"scratch\"\nversion = \"0.0.0\"\n[lib]\npath = \"../outside.rs\"\n",
            ),
            ("../outside.rs", "#![allow(unsafe_code)]\n"),
        ],
    ] {
        let message = failure_of_the_assertion(planted);
        assert!(message.contains("outside.rs"), "{planted:?}: {message}");
    }
}

/// KR-REQ-10.02: an input that the scan cannot cover fails the assertion and says so: an include
/// that names its file by anything but a string, an include and a manifest target that name a
/// file that is not there, a file that is no Rust, and a symbolic link.
#[test]
fn an_input_the_scan_cannot_cover_fails_the_assertion() {
    for planted in [
        &[(
            "src/lib.rs",
            "include!(concat!(env!(\"OUT_DIR\"), \"/generated.rs\"));\n",
        )][..],
        &[("src/lib.rs", "include!(\"missing.rs\");\n")],
        &[(
            "Cargo.toml",
            "[package]\nname = \"scratch\"\nversion = \"0.0.0\"\n[lib]\npath = \"missing.rs\"\n",
        )],
        &[("src/not_rust.rs", "fn broken( {\n")],
    ] {
        let message = failure_of_the_assertion(planted);
        assert!(message.contains("cannot cover"), "{planted:?}: {message}");
    }
}

/// KR-REQ-10.02: a symbolic link below the package is an input that the scan does not follow, so
/// it fails the assertion and says so.
#[cfg(unix)]
#[test]
fn a_symbolic_link_fails_the_assertion() {
    let (_folder, root) = scratch_package(&[("../outside.rs", "#![allow(unsafe_code)]\n")]);
    std::os::unix::fs::symlink(root.join("../outside.rs"), root.join("src/linked.rs"))
        .expect("makes the link");
    let message = std::panic::catch_unwind(|| assert_sole_exemption(&root))
        .expect_err("the assertion held for a package with a link");
    let message = message
        .downcast_ref::<String>()
        .cloned()
        .unwrap_or_default();
    assert!(
        message.contains("cannot cover") && message.contains("linked.rs"),
        "{message}"
    );
}

/// KR-REQ-10.02: the crate's own lint table holds every lint of the workspace's table, each at the
/// same level, and differs from it in one entry: unsafe code is denied here and forbidden there,
/// so that one module can relax the rule. A lint added to or changed in the workspace's table
/// fails here until the crate's table follows.
#[test]
fn the_crates_lints_are_the_workspaces_but_for_unsafe_code_denied_in_place_of_forbidden() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let manifest = |path: std::path::PathBuf| -> toml_edit::DocumentMut {
        std::fs::read_to_string(&path)
            .expect("reads a manifest")
            .parse()
            .expect("a manifest")
    };
    let own = manifest(root.join("Cargo.toml"));
    let workspace = manifest(root.join("..").join("..").join("Cargo.toml"));
    let own = own["lints"].as_table().expect("the crate's lint table");
    let workspace = workspace["workspace"]["lints"]
        .as_table()
        .expect("the workspace's lint table");
    assert!(
        !own.contains_key("workspace"),
        "the crate's lints are a table of its own, not the workspace's"
    );
    let groups = |lints: &toml_edit::Table| -> std::collections::BTreeSet<String> {
        lints.iter().map(|(group, _)| group.to_owned()).collect()
    };
    assert_eq!(groups(own), groups(workspace), "the groups of lints");
    // The entries of a group, each as its text without spaces, but for the one for unsafe code.
    let entries = |lints: &toml_edit::Table, group: &str| -> std::collections::BTreeMap<_, _> {
        lints[group]
            .as_table()
            .unwrap_or_else(|| panic!("the group {group} is a table"))
            .iter()
            .filter(|(lint, _)| !(group == "rust" && *lint == "unsafe_code"))
            .map(|(lint, level)| {
                let level: String = level.to_string().split_whitespace().collect();
                (lint.to_owned(), level)
            })
            .collect()
    };
    for group in groups(own) {
        assert_eq!(
            entries(own, &group),
            entries(workspace, &group),
            "[lints.{group}] against [workspace.lints.{group}]"
        );
    }
    // The one difference, each value by itself: a removal or a change of either fails here.
    assert_eq!(
        workspace["rust"]
            .get("unsafe_code")
            .and_then(toml_edit::Item::as_str),
        Some("forbid"),
        "the workspace's level for unsafe code"
    );
    assert_eq!(
        own["rust"]
            .get("unsafe_code")
            .and_then(toml_edit::Item::as_str),
        Some("deny"),
        "the crate's level for unsafe code"
    );
}

/// KR-REQ-10.02: the reader takes no size from the registry. None of the calls of the registry
/// crate that ask for the size of a value before they read it, or that read a value on their own,
/// is named in the reader's code, and the raw query that takes a buffer of the reader's own is
/// named once in the crate, in the module that holds it.
#[test]
fn the_reader_names_no_call_that_takes_its_size_from_the_registry() {
    let folder: std::path::PathBuf = ["src", "net", "platform_proxy"].iter().collect();
    let reader = [
        folder.join("windows.rs"),
        folder.join("windows").join("query.rs"),
    ];
    let sources = inputs(Path::new(env!("CARGO_MANIFEST_DIR"))).expect("the package's inputs");
    for path in &reader {
        let text = &sources
            .iter()
            .find(|found| &found.path == path)
            .expect("a file of the reader")
            .text;
        // The cases below the reader's code read scratch keys through the crate's own calls.
        let code = text.split("#[cfg(test)]").next().expect("the code");
        for call in [
            "get_value",
            "get_string",
            "get_hstring",
            "get_multi_string",
            "get_u32",
            "get_u64",
            "get_type",
            "raw_get_info",
            "values",
        ] {
            for form in [format!(".{call}("), format!("::{call}(")] {
                assert!(
                    !code.contains(&form),
                    "{} names `{form}`, which takes its size from the registry",
                    path.display()
                );
            }
        }
    }
    assert_eq!(
        raw_queries(Path::new(env!("CARGO_MANIFEST_DIR"))),
        Ok(vec![(query_module(), 1)]),
        "the files that name the raw query, and how often"
    );
}

/// The files of the package at `root` that name the raw query of the registry crate, each with
/// the number of times, or the reason that the scan cannot cover an input.
fn raw_queries(root: &Path) -> Result<Vec<(std::path::PathBuf, usize)>, String> {
    Ok(inputs(root)?
        .into_iter()
        .map(|input| (input.path, count_ident(&input.tokens, "raw_get_bytes")))
        .filter(|(_, named)| *named > 0)
        .collect())
}

/// KR-REQ-10.02: the count of the raw query reads every source input of the package: a call in a
/// test file or in the build script is counted beside the one of the query module, and a mention
/// in a comment or a string is not.
#[test]
fn a_raw_query_in_another_input_is_counted() {
    let call = "fn call(key: &Key) { key.raw_get_bytes(name, slot); }\n";
    let (_folder, root) = scratch_package(&[
        ("tests/other.rs", call),
        ("build.rs", call),
        (
            "src/mentions.rs",
            "// key.raw_get_bytes(name, slot)\nconst A: &str = \".raw_get_bytes(\";\n",
        ),
    ]);
    assert_eq!(
        raw_queries(&root),
        Ok(vec![
            (std::path::PathBuf::from("build.rs"), 1),
            (["tests", "other.rs"].iter().collect(), 1),
        ])
    );
}

/// The chain of the Mac cases `a_daemon_follows_the_proxy_its_machine_names` and
/// `a_setting_the_host_cannot_follow_closes_the_route_and_nothing_goes_direct` with the real
/// Windows reader, on a scratch registry key. It runs on Windows only: the key stands in the
/// registry of the account that runs the suite.
#[cfg(windows)]
mod windows_registry_chain {
    use super::*;
    use kr_controller::service::net::platform_proxy::{Hive, Locations, Place, Registry};
    use windows_registry::{CURRENT_USER, Key, Type};

    /// A scratch key under `HKCU\Software\KalaReachTests\<unique id>`, removed with its subkeys
    /// when the guard is dropped, whatever the case did. It holds the three places the reader is
    /// given: the user's settings, the policy and the machine's settings.
    struct Scratch {
        path: String,
    }

    impl Scratch {
        fn new() -> Self {
            static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let path = format!(
                r"Software\KalaReachTests\chain-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            );
            // A key that a run killed before its guard was dropped left under this name is removed
            // first, so that a case starts from nothing.
            if CURRENT_USER.open(&path).is_ok() {
                CURRENT_USER
                    .remove_tree(&path)
                    .expect("removes the key an earlier run left");
            }
            CURRENT_USER.create(&path).expect("a scratch key");
            Self { path }
        }

        /// The key `name` below the scratch key, created.
        fn key(&self, name: &str) -> Key {
            CURRENT_USER
                .create(format!(r"{}\{name}", self.path))
                .expect("a scratch subkey")
        }

        fn place(&self, name: &str) -> Place {
            Place {
                hive: Hive::CurrentUser,
                path: format!(r"{}\{name}", self.path),
            }
        }

        /// The reader of this scratch key, the one a daemon reads its machine's settings with.
        fn reader(&self) -> std::sync::Arc<dyn PlatformSettings> {
            std::sync::Arc::new(Registry::at(Locations {
                user: self.place("user"),
                policy: self.place("policy"),
                machine: self.place("machine"),
            }))
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = CURRENT_USER.remove_tree(&self.path);
        }
    }

    /// KR-REQ-10.02: a daemon whose machine names its proxy in the registry follows it, as
    /// `a_daemon_follows_the_proxy_its_machine_names` shows for a Mac: the route is the registry's
    /// proxy, a message through the attached transport reaches that proxy and no other address,
    /// and the catalogue's repositories are asked for through it only.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_daemon_follows_the_proxy_the_windows_registry_names() {
        let proxy = ConnectProxy::refusing(502).await;
        let named: kr_transport::config::ProxyUrl = proxy.url.parse().expect("a proxy address");
        let authority = format!("127.0.0.1:{}", proxy_port(&proxy));
        let (repository, repository_authority, repository_listener) = unreached();

        let scratch = Scratch::new();
        let user = scratch.key("user");
        user.set_u32("ProxyEnable", 1).expect("sets");
        user.set_string("ProxyServer", &authority).expect("sets");
        let machine = TempHost::create();
        write_document(&machine.environment(), &following());
        let controller = start_reading(&machine, scratch.reader())
            .await
            .expect("the daemon starts");
        assert!(
            controller.startup().route_closed.is_none(),
            "a proxy the registry names is followed"
        );
        assert_eq!(
            controller.started_outbound().expect("a route"),
            Outbound::Through(named),
            "the route is the registry's proxy"
        );

        // The transport the daemon attached: the message goes to the proxy and not around it.
        assert!(controller.attach_managed_delivery().expect("attaches"));
        let hook = listening();
        let origin = format!("http://127.0.0.1:{}", port_of(&hook));
        let transport = controller
            .delivery_runtime()
            .transports()
            .expect("attached")
            .to(&GatewayOrigin::new(origin.clone()).expect("a loopback origin"))
            .expect("a transport through the proxy");
        let address = format!("{origin}/hook");
        let _ = tokio::time::timeout(WATCHDOG, transport.post_json(&address, b"{}", &[]))
            .await
            .expect("the message ends");
        assert_eq!(proxy.asked(), vec![format!("POST {address} HTTP/1.1")]);
        assert!(nothing_reached(&hook), "the message went around the proxy");

        // And the catalogue's repositories, through the daemon's own transport.
        let _ = fetch_error(
            controller.catalogue().transport(),
            &format!("{repository}/1.root.json"),
        )
        .await;
        let asked = proxy.asked();
        let tunnel = format!("CONNECT {repository_authority} HTTP/1.1");
        assert!(
            asked.len() >= 2 && asked[1..].iter().all(|line| *line == tunnel),
            "the repository is asked for only through the proxy: {asked:?}"
        );
        assert!(
            nothing_reached(&repository_listener),
            "the repository was reached around the proxy"
        );
    }

    /// KR-REQ-10.02: a registry that holds a setting the host cannot follow closes the route, and
    /// nothing goes direct nor to a proxy the registry also holds, as
    /// `a_setting_the_host_cannot_follow_closes_the_route_and_nothing_goes_direct` shows for a
    /// Mac. Each row is a state of the key. The row of the policy shows that the machine's key is
    /// the one read where the policy says so, and says so in its sentences.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_registry_setting_the_host_cannot_follow_closes_the_route_and_nothing_goes_direct() {
        type Prepare = fn(&Scratch, &str);
        let rows: Vec<(&str, Prepare, Reason, Source)> = vec![
            (
                "a script beside a manual proxy",
                |scratch, proxy| {
                    let user = scratch.key("user");
                    user.set_u32("ProxyEnable", 1).expect("sets");
                    user.set_string("ProxyServer", proxy).expect("sets");
                    user.set_string("AutoConfigURL", "http://127.0.0.1:9/proxy.pac")
                        .expect("sets");
                },
                Reason::Pac,
                Source::WindowsUser,
            ),
            (
                "SOCKS only",
                |scratch, _| {
                    let user = scratch.key("user");
                    user.set_u32("ProxyEnable", 1).expect("sets");
                    user.set_string("ProxyServer", "socks=127.0.0.1:9")
                        .expect("sets");
                },
                Reason::Socks,
                Source::WindowsUser,
            ),
            (
                "a connection settings blob with nothing named",
                |scratch, _| {
                    scratch.key("user");
                    scratch
                        .key(r"user\Connections")
                        .set_bytes(
                            "DefaultConnectionSettings",
                            Type::Bytes,
                            &[0x46, 0, 0, 0, 7, 0, 0, 0, 1, 0, 0, 0],
                        )
                        .expect("sets");
                },
                Reason::Unreadable,
                Source::WindowsUser,
            ),
            (
                "a proxy switch of the wrong type",
                |scratch, proxy| {
                    let user = scratch.key("user");
                    user.set_string("ProxyEnable", "1").expect("sets");
                    user.set_string("ProxyServer", proxy).expect("sets");
                },
                Reason::Unreadable,
                Source::WindowsUser,
            ),
            (
                "a policy of the wrong type",
                |scratch, proxy| {
                    let user = scratch.key("user");
                    user.set_u32("ProxyEnable", 1).expect("sets");
                    user.set_string("ProxyServer", proxy).expect("sets");
                    scratch
                        .key("policy")
                        .set_string("ProxySettingsPerUser", "0")
                        .expect("sets");
                },
                Reason::Unreadable,
                Source::WindowsMachine,
            ),
            (
                "the machine's settings by policy, a script in them and a proxy in the user's",
                |scratch, proxy| {
                    let user = scratch.key("user");
                    user.set_u32("ProxyEnable", 1).expect("sets");
                    user.set_string("ProxyServer", proxy).expect("sets");
                    scratch
                        .key("policy")
                        .set_u32("ProxySettingsPerUser", 0)
                        .expect("sets");
                    scratch
                        .key("machine")
                        .set_string("AutoConfigURL", "http://127.0.0.1:9/proxy.pac")
                        .expect("sets");
                },
                Reason::Pac,
                Source::WindowsMachine,
            ),
        ];
        for (what, prepare, reason, source) in rows {
            let proxy = ConnectProxy::refusing(502).await;
            // Every address a direct route would reach is listened on, and none is answered.
            let relay = listening();
            let publisher = listening();
            let resolver = listening();
            let services = [unreached(), unreached(), unreached()];
            let mut document = following();
            document.network.enabled = Nullable::some(true);
            document.network.relay_urls =
                Nullable::some(vec![format!("https://127.0.0.1:{}", port_of(&relay))]);
            document.network.pkarr_publisher_url =
                Nullable::some(format!("https://127.0.0.1:{}", port_of(&publisher)));
            document.network.pkarr_resolver_url =
                Nullable::some(format!("https://127.0.0.1:{}", port_of(&resolver)));
            document.storage.origin = Nullable::some(services[0].0.clone());
            document.authority.origin = Nullable::some(services[1].0.clone());
            document.mailbox.origin = Nullable::some(services[2].0.clone());

            let scratch = Scratch::new();
            prepare(&scratch, &format!("127.0.0.1:{}", proxy_port(&proxy)));
            let machine = TempHost::create();
            write_document(&machine.environment(), &document);
            let controller = start_reading(&machine, scratch.reader())
                .await
                .unwrap_or_else(|error| panic!("{what}: the daemon starts: {error:?}"));
            let started = controller.startup();
            assert_eq!(
                started
                    .route_closed
                    .map(|closed| (closed.reason, closed.from)),
                Some((reason, source)),
                "{what}: the route is closed for its reason, read from its place"
            );
            assert!(started.unusable.is_none(), "{what}: the document is usable");
            let Outbound::Closed(refusal) = controller.started_outbound().expect("a route") else {
                panic!("{what}: a setting that is not followed leaves a route");
            };
            assert!(
                refusal.contains("route to services closed") && refusal.contains(source.label()),
                "{what}: the refusal says so, and where it read: {refusal}"
            );
            assert!(
                controller.network_guard().is_none(),
                "{what}: no network endpoint is built"
            );

            assert!(
                controller.attach_managed_delivery().expect("attaches"),
                "{what}: one transport is attached"
            );
            let attached = controller
                .delivery_runtime()
                .transports()
                .expect("the daemon attached a transport");
            let reached = format!("http://127.0.0.1:{}", port_of(&listening()));
            let Err(refused) =
                attached.to(&GatewayOrigin::new(reached).expect("a loopback origin"))
            else {
                panic!("{what}: a transport reaches the address");
            };
            assert!(
                refused.contains("route to services closed"),
                "{what}: {refused}"
            );
            let (repository, _, repository_listener) = unreached();
            let refused = fetch_error(
                controller.catalogue().transport(),
                &format!("{repository}/1.root.json"),
            )
            .await
            .expect_err("the closed route fetches nothing");
            assert!(
                refused.contains("route to services closed"),
                "{what}: {refused}"
            );
            assert_unreached(&repository_listener, "repository", what);
            for (name, listener) in [
                ("relay", &relay),
                ("publisher", &publisher),
                ("resolver", &resolver),
            ] {
                assert_unreached(listener, name, what);
            }
            for (_, _, listener) in &services {
                assert_unreached(listener, "service", what);
            }
            assert!(
                proxy.asked().is_empty(),
                "{what}: a proxy the registry also names heard something: {:?}",
                proxy.asked()
            );
            drop(controller);
        }
    }
}
