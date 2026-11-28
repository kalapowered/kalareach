//! A host follows the proxy its own machine's settings name, when its document asks it to, and a
//! setting it cannot follow closes its route: nothing goes direct.
//!
//! The settings are scripted here as the plain data a real store gives, so every case reaches the
//! interpretation, the refusal and the closure that a daemon on a machine that holds them reaches.

mod net_support;

#[path = "../../kr-client/src/services/http/connect_proxy.rs"]
mod connect_proxy;

use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use connect_proxy::ConnectProxy;
use kr_controller::config::Outbound;
use kr_controller::service::net::platform_proxy::{MacOsSettings, Raw, Reason, Source};
use kr_protocol::hostinfo::configuration::ConfigurationDocument;
use kr_protocol::scalars::Nullable;
use kr_protocol::service::GatewayOrigin;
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
    heard_nothing(&hook);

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
    heard_nothing(&repository_listener);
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
        (
            "a store that cannot be read",
            Raw::Unreadable(Source::MacOs),
            Reason::Unreadable,
        ),
        ("no reader", Raw::NoReader, Reason::NoReader),
    ];
    for (what, raw, reason) in rows {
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
        document.storage.origin = Nullable::some(services[0].0.clone());
        document.authority.origin = Nullable::some(services[1].0.clone());
        document.mailbox.origin = Nullable::some(services[2].0.clone());
        document.relay.origin = Nullable::some(services[3].0.clone());
        document.voice.broker_origin = Nullable::some(services[4].0.clone());
        let machine = TempHost::create();
        write_document(&machine.environment(), &document);
        let settings = ScriptedSettings::of(raw);
        let controller = start_following(&machine, &settings).await;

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
        heard_nothing(&repository_listener);
        for listener in [&relay, &publisher, &resolver] {
            heard_nothing(listener);
        }
        for (_, _, listener) in &services {
            heard_nothing(listener);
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
    kr_controller::testing::with_platform_settings(
        std::sync::Arc::clone(settings) as _,
        start_controller(&host.environment(), host.environment_id()),
    )
    .await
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

/// Asserts that nothing connected to `listener`.
///
/// It is asked once the request has ended. A connection the client opened for it is complete by
/// then and waits to be accepted, so nothing is left to arrive.
fn heard_nothing(listener: &std::net::TcpListener) {
    match listener.accept() {
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
        heard => panic!("a request reached its destination without the proxy: {heard:?}"),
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

/// Starts a daemon in-process on `environment`, launching no worker. A daemon dropped a moment ago
/// holds the environment until its tasks have ended, so the start is made again while it does.
async fn start_controller(
    environment: &kr_ipc::paths::EnvironmentPaths,
    environment_id: kr_protocol::ids::EnvironmentId,
) -> std::sync::Arc<kr_controller::service::Controller> {
    kr_controller::testing::taken_over(|| start_controller_once(environment, environment_id))
        .await
        .expect("the daemon starts")
}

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
