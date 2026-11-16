//! The host's connections to services go through the proxy its configuration document selects, and
//! no other.
//!
//! The daemon reads the selection once, when it starts, and every client takes that one reading:
//! the rendezvous it reserves locators at and opens its room at, and delivery, which carries
//! notifications to the gateway and webhook messages to the addresses an owner configured. With
//! none selected they go directly, and never through a proxy the environment names. Mail
//! submission follows the same route, as a `CONNECT` tunnel to the mail server.

mod net_support;

#[path = "../../kr-client/src/services/http/connect_proxy.rs"]
mod connect_proxy;

use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use connect_proxy::ConnectProxy;
use kr_client::services::account::{AccountToken, IssuedGrant, RefreshToken};
use kr_controller::config::Outbound;
use kr_controller::push::transport::{DeliveryTransports, ManagedTransports};
use kr_controller::service::net::NetworkSetup;
use kr_controller::service::net::rendezvous::{Bound, Rendezvous};
use kr_controller::service::net::rendezvous_https::{HttpsRendezvous, RETRY_BUDGET};
use kr_crypto::secret::SymmetricKey;
use kr_delivery::destination::{DestinationKind, ExternalDestination, Idempotency};
use kr_delivery::external::{ExternalOutcome, ExternalSender as _};
use kr_protocol::delivery::{DestinationSecret, MailAccount, MailSecurity, SecretText};
use kr_protocol::error::ErrorCode;
use kr_protocol::hostinfo::configuration::ConfigurationDocument;
use kr_protocol::ids::InvitationId;
use kr_protocol::pairing::{Locator, RendezvousOrigin};
use kr_protocol::scalars::{Digest256, Nullable, TimestampMs, Uuid};
use kr_protocol::service::GatewayOrigin;
use kr_transport::config::ProxyUrl;

/// How long an exchange may take before the test gives up on it.
const WATCHDOG: Duration = Duration::from_secs(20);

/// A proxy address no test connects to: the daemon only reads it.
const NAMED_PROXY: &str = "http://proxy.example.com:3128";

/// KR-REQ-26.14: the proxy a daemon goes through is the one its document selected when it started,
/// none when the document names none, and an edit made while it runs applies at the next start.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_daemon_goes_through_the_proxy_its_document_selected_when_it_started() {
    let unselected = kr_ipc::testing::TempHost::create();
    let controller = start_controller(&unselected.environment(), unselected.environment_id()).await;
    assert_eq!(
        controller.started_outbound().expect("a usable selection"),
        Outbound::Direct,
        "a document that names no proxy selects none, whatever the environment says"
    );
    drop(controller);

    let selected = kr_ipc::testing::TempHost::create();
    let environment = selected.environment();
    let mut document = ConfigurationDocument::empty();
    document.revision = 1;
    document.network.proxy_url = Nullable::some(NAMED_PROXY.to_owned());
    write_document(&environment, &document);
    let controller = start_controller(&environment, selected.environment_id()).await;
    let named: ProxyUrl = NAMED_PROXY.parse().expect("a proxy address");
    assert_eq!(
        controller.started_outbound().expect("a usable selection"),
        Outbound::Through(named.clone())
    );

    document.revision = 2;
    document.network.proxy_url = Nullable::null();
    write_document(&environment, &document);
    assert_eq!(
        controller.started_outbound().expect("a usable selection"),
        Outbound::Through(named),
        "an edit made while the daemon runs applies at its next start"
    );
    drop(controller);
}

/// KR-REQ-26.14: a host that selects a proxy reserves its locator through it and opens its room
/// through it, as a `CONNECT` tunnel to the rendezvous; a proxy that refuses the tunnel leaves the
/// rendezvous unavailable rather than reached around it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_host_reaches_its_rendezvous_through_the_proxy_it_selected() {
    let proxy = ConnectProxy::refusing(403).await;
    let rendezvous = HttpsRendezvous::new(Some(proxy.url.parse().expect("a proxy address")))
        .expect("the rendezvous client");
    let (origin, authority, service) = unreached();
    let origin = RendezvousOrigin::new(origin).expect("an origin");
    let locator = Locator::new("abcd").expect("a locator");

    let refused = tokio::time::timeout(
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
        refused.code(),
        ErrorCode::RendezvousUnavailable,
        "{refused}"
    );

    let attached = tokio::time::timeout(
        WATCHDOG,
        rendezvous.attach(&origin, &locator, &SymmetricKey::from_bytes([3; 32])),
    )
    .await
    .expect("the attachment ends");
    let refused = attached.expect_err("the proxy refuses the tunnel").error;
    assert_eq!(
        refused.code(),
        ErrorCode::RendezvousUnavailable,
        "{refused}"
    );

    let tunnel = format!("CONNECT {authority} HTTP/1.1");
    assert_eq!(proxy.asked(), vec![tunnel.clone(), tunnel]);
    heard_nothing(&service);
}

/// KR-REQ-26.14: the rendezvous client a host's network setup builds from its document goes through
/// the proxy that document selects, as the endpoint does: its reservations, and its room.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_network_setup_reaches_its_rendezvous_through_the_proxy_its_document_selects() {
    let proxy = ConnectProxy::refusing(403).await;
    let mut network = ConfigurationDocument::empty().network;
    network.enabled = Nullable::some(true);
    network.proxy_url = Nullable::some(proxy.url.clone());
    let setup = NetworkSetup::from_configuration(
        &network,
        std::sync::Arc::new(kr_crypto::store::MemoryStore::new()),
        Some(proxy.url.parse().expect("a proxy address")),
    )
    .expect("a usable selection")
    .expect("a host on the network");
    let rendezvous = setup.rendezvous.expect("a rendezvous client");
    let (origin, authority, service) = unreached();
    let origin = RendezvousOrigin::new(origin).expect("an origin");
    let locator = Locator::new("abcd").expect("a locator");

    // A reservation blocks on the rendezvous client's own runtime, so it is made off this one.
    let reserving = std::sync::Arc::clone(&rendezvous);
    let (at, named) = (origin.clone(), locator.clone());
    let reserved = tokio::time::timeout(
        WATCHDOG,
        tokio::task::spawn_blocking(move || {
            reserving.reserve_within(
                &at,
                &named,
                InvitationId::new(Uuid::from_bytes([1; 16])),
                TimestampMs::new(1_764_003_600_000),
                Digest256::from_bytes([2; 32]),
                &Bound::by_time(RETRY_BUDGET),
            )
        }),
    )
    .await
    .expect("the reservation ends")
    .expect("the reservation's thread");
    let refused = reserved.expect_err("the proxy refuses the tunnel");
    assert_eq!(
        refused.code(),
        ErrorCode::RendezvousUnavailable,
        "{refused}"
    );

    let attached = tokio::time::timeout(
        WATCHDOG,
        rendezvous.attach(&origin, &locator, &SymmetricKey::from_bytes([3; 32])),
    )
    .await
    .expect("the attachment ends");
    let refused = attached.expect_err("the proxy refuses the tunnel").error;
    assert_eq!(
        refused.code(),
        ErrorCode::RendezvousUnavailable,
        "{refused}"
    );

    let tunnel = format!("CONNECT {authority} HTTP/1.1");
    assert_eq!(proxy.asked(), vec![tunnel.clone(), tunnel]);
    heard_nothing(&service);
}

/// KR-REQ-26.14: delivery goes through the proxy the daemon started with. A webhook message to an
/// owner's address reaches the proxy, and the address hears nothing around it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delivery_goes_through_the_proxy_the_daemon_started_with() {
    let proxy = ConnectProxy::refusing(502).await;
    let transports = ManagedTransports::new(Outbound::Through(
        proxy.url.parse().expect("a proxy address"),
    ));
    let hook = listening();
    let port = hook.local_addr().expect("an address").port();
    let origin = format!("http://127.0.0.1:{port}");
    let transport = transports
        .to(&GatewayOrigin::new(origin.clone()).expect("a loopback origin"))
        .expect("a transport");
    let address = format!("{origin}/hook");
    let _ = tokio::time::timeout(WATCHDOG, transport.post_json(&address, b"{}", &[]))
        .await
        .expect("the message ends");
    assert_eq!(proxy.asked(), vec![format!("POST {address} HTTP/1.1")]);
    heard_nothing(&hook);
}

/// KR-REQ-26.13, KR-REQ-26.14: a daemon that starts over a configuration document it cannot use
/// leaves no route out. The proxy the document may have named is not known, and nothing goes
/// around it: the delivery the daemon attaches makes no transport, so a webhook address, which a
/// direct route would reach, hears nothing, and neither does the proxy named before. A document put
/// right afterwards changes nothing until the daemon starts again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_daemon_started_over_a_document_it_cannot_use_leaves_no_route_out() {
    let documents: Vec<(&str, Vec<u8>, u32)> = vec![
        (
            "a version it does not know",
            br#"{"version": 99}"#.to_vec(),
            0o600,
        ),
        (
            "a member the schema lacks",
            br#"{"version": 2, "not_a_member": 1}"#.to_vec(),
            0o600,
        ),
        ("a document too large", vec![b' '; 70_000], 0o600),
    ];
    for (what, bytes, mode) in documents.into_iter().chain(wider_than_owner_only()) {
        let proxy = ConnectProxy::refusing(502).await;
        let host = kr_ipc::testing::TempHost::create();
        let environment = host.environment();
        let mut accepted = ConfigurationDocument::empty();
        accepted.revision = 1;
        accepted.network.proxy_url = Nullable::some(proxy.url.clone());
        // A daemon accepts the document that names the proxy, and stops.
        write_document(&environment, &accepted);
        let accepting = start_controller(&environment, host.environment_id()).await;
        assert_eq!(
            accepting.started_outbound().expect("a route"),
            Outbound::Through(proxy.url.parse().expect("a proxy address")),
            "{what}: the control: the document names the proxy"
        );
        drop(accepting);
        // The next daemon starts over a document it cannot use.
        write_bytes(&environment, &bytes, mode);
        let controller = start_controller(&environment, host.environment_id()).await;
        let Outbound::Closed(refusal) = controller.started_outbound().expect("a route") else {
            panic!("{what}: a document the daemon cannot use leaves a route");
        };
        assert!(
            refusal.contains("config.json") && refusal.contains("could not use"),
            "{what}: the refusal names the document: {refusal}"
        );
        assert!(
            controller
                .attach_managed_delivery()
                .expect("the shipped daemon attaches its delivery by this route"),
            "{what}: one transport is attached"
        );

        // The transport the catalogue fetches repositories through, asked for an address a direct
        // route would reach: it fetches nothing, and says why.
        let (repository, repository_authority, repository_listener) = unreached();
        let catalogue_transport = controller.catalogue().transport().clone();
        let refused = fetch_error(&catalogue_transport, &format!("{repository}/1.root.json"))
            .await
            .expect_err("the closed route fetches nothing");
        assert!(refused.contains("config.json"), "{what}: {refused}");
        heard_nothing(&repository_listener);

        // The transport the daemon attached, and not one the test builds: asked for an address a
        // direct route would reach, it makes none.
        let hook = listening();
        let origin = format!(
            "http://127.0.0.1:{}",
            hook.local_addr().expect("an address").port()
        );
        let attached = controller
            .delivery_runtime()
            .transports()
            .expect("the daemon attached a transport");
        let Err(refused) =
            attached.to(&GatewayOrigin::new(origin.clone()).expect("a loopback origin"))
        else {
            panic!("{what}: a transport reaches the address");
        };
        assert!(refused.contains("config.json"), "{what}: {refused}");
        heard_nothing(&hook);
        assert!(
            proxy.asked().is_empty(),
            "{what}: and the proxy named before hears nothing"
        );

        // Put right, the document changes nothing until the daemon starts again.
        write_document(&environment, &accepted);
        assert!(
            matches!(controller.started_outbound(), Ok(Outbound::Closed(_))),
            "{what}: a daemon takes its route when it starts"
        );
        drop(controller);
        let restarted = start_controller(&environment, host.environment_id()).await;
        assert_eq!(
            restarted.started_outbound().expect("a route"),
            Outbound::Through(proxy.url.parse().expect("a proxy address")),
            "{what}: and the next start takes the document's proxy"
        );
        // The control, through the transport the restarted daemon attached: the message goes to the
        // proxy and not around it.
        assert!(restarted.attach_managed_delivery().expect("attaches"));
        let transport = restarted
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
        // And the catalogue's repositories, through the restarted daemon's own transport: the
        // proxy is asked to open a tunnel to the repository, as often as the transport tries.
        let _ = fetch_error(
            restarted.catalogue().transport(),
            &format!("{repository}/1.root.json"),
        )
        .await;
        let asked = proxy.asked();
        let tunnel = format!("CONNECT {repository_authority} HTTP/1.1");
        assert_eq!(asked.first(), Some(&format!("POST {address} HTTP/1.1")));
        assert!(
            asked.len() >= 2 && asked[1..].iter().all(|line| *line == tunnel),
            "{what}: the repository is asked for only through the proxy: {asked:?}"
        );
        heard_nothing(&repository_listener);
    }
}

/// KR-REQ-26.13, KR-REQ-26.14: a daemon that starts over a configuration document it cannot use
/// submits no mail. The mail server's address, which a direct route would reach, hears nothing, and
/// the outcome is the refusal the document gives every other route.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_daemon_started_over_a_document_it_cannot_use_submits_no_mail() {
    let host = kr_ipc::testing::TempHost::create();
    let environment = host.environment();
    write_bytes(&environment, br#"{"version": 99}"#, 0o600);
    let controller = start_controller(&environment, host.environment_id()).await;
    assert!(matches!(
        controller.started_outbound(),
        Ok(Outbound::Closed(_))
    ));
    assert!(controller.attach_managed_delivery().expect("attaches"));

    let server = listening();
    let outcome = submit_mail(&controller, port_of(&server)).await;
    let ExternalOutcome::NotDispatched { detail } = outcome else {
        panic!("mail was submitted over a route the document closed: {outcome:?}");
    };
    assert!(
        detail.contains("config.json") && detail.contains("could not use"),
        "the refusal names the document: {detail}"
    );
    heard_nothing(&server);
}

/// KR-REQ-26.14: a daemon that selects a proxy submits mail through it, as a `CONNECT` tunnel to the
/// mail server. A proxy that refuses the tunnel leaves the message unsent and the server unreached,
/// and one that opens it is asked for the server and nothing else.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_daemon_submits_mail_through_the_proxy_it_started_with() {
    let host = kr_ipc::testing::TempHost::create();
    let environment = host.environment();
    let mut document = ConfigurationDocument::empty();
    document.revision = 1;

    let refusing = ConnectProxy::refusing(403).await;
    document.network.proxy_url = Nullable::some(refusing.url.clone());
    write_document(&environment, &document);
    let controller = start_controller(&environment, host.environment_id()).await;
    assert!(controller.attach_managed_delivery().expect("attaches"));
    let server = listening();
    let port = port_of(&server);
    let outcome = submit_mail(&controller, port).await;
    let ExternalOutcome::NotDispatched { detail } = outcome else {
        panic!("mail was submitted around a proxy that refused the tunnel: {outcome:?}");
    };
    assert!(
        detail.contains("refused the tunnel with status 403"),
        "the proxy's refusal is the outcome: {detail}"
    );
    assert_eq!(
        refusing.asked(),
        vec![format!("CONNECT 127.0.0.1:{port} HTTP/1.1")]
    );
    heard_nothing(&server);
    drop(controller);

    // The control: a proxy that opens the tunnel is asked for the server, and the server is reached
    // through it.
    let tunnelling = ConnectProxy::tunnelling().await;
    document.revision = 2;
    document.network.proxy_url = Nullable::some(tunnelling.url.clone());
    write_document(&environment, &document);
    let controller = start_controller(&environment, host.environment_id()).await;
    assert!(controller.attach_managed_delivery().expect("attaches"));
    let (port, accepted) = accepting_and_dropping().await;
    let _ = submit_mail(&controller, port).await;
    assert_eq!(
        tunnelling.asked(),
        vec![format!("CONNECT 127.0.0.1:{port} HTTP/1.1")]
    );
    assert_eq!(
        accepted.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the proxy opened the tunnel to the mail server"
    );
}

/// KR-REQ-26.13, KR-REQ-26.14: a daemon that starts over a configuration document it cannot use
/// reaches the managed account service no more than it reaches the other routes, and keeps the
/// account local. The sign-in an earlier daemon kept still shows, signing in again is refused
/// naming the document, and signing out removes the grant and sends nothing: its revocation waits,
/// and goes to the service when a daemon next starts over a document it can use.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_daemon_started_over_a_document_it_cannot_use_keeps_the_account_local() {
    use kr_protocol::host_account::{AccountState, SignInUnavailable};

    let (service_origin, _, service) = unreached();
    let host = kr_ipc::testing::TempHost::create();
    let environment = host.environment();
    let mut usable = ConfigurationDocument::empty();
    usable.revision = 1;
    write_document(&environment, &usable);

    // A daemon over a usable document keeps a sign-in at the service, and stops.
    let signed_in =
        start_with_account_at(&service_origin, &environment, host.environment_id()).await;
    signed_in
        .host_account()
        .keep_for_test(IssuedGrant {
            access_token: AccountToken::new("access").expect("a token"),
            expires_in_seconds: 3600,
            refresh_token: RefreshToken::new("refresh").expect("a token"),
            scopes: vec!["openid".to_owned()],
            subject: "account-1".to_owned(),
        })
        .await;
    drop(signed_in);

    // The next one starts over a document it cannot use.
    write_bytes(&environment, br#"{"version": 99}"#, 0o600);
    let controller =
        start_with_account_at(&service_origin, &environment, host.environment_id()).await;
    let account = controller.host_account();
    let report = account.report();
    assert!(
        matches!(report.state, AccountState::SignedIn { .. }),
        "the grant the host keeps still shows: {report:?}"
    );
    assert_eq!(
        report.unavailable.as_ref().copied(),
        Some(SignInUnavailable::NotUsable)
    );
    let refused = account
        .sign_in(
            &|| Ok(()),
            std::sync::Arc::new(|| Ok(kr_controller::account::Guard::new(()))),
        )
        .await
        .expect_err("a sign-in is refused over a document the host cannot use");
    assert!(
        matches!(&refused, kr_controller::ControllerError::NotConfigured(text)
            if text.contains("config.json")),
        "the refusal names the document: {refused:?}"
    );
    let done = tokio::time::timeout(WATCHDOG, account.sign_out(&|| Ok(())))
        .await
        .expect("the sign-out ends")
        .expect("the grant is removed here");
    assert!(done.was_signed_in, "the grant the host kept is removed");
    assert!(
        !done.service_told,
        "and its revocation waits: the service is not told"
    );
    assert!(
        matches!(account.report().state, AccountState::SignedOut),
        "the account is gone from this host"
    );
    heard_nothing(&service);
    drop(controller);

    // The control: over the document put right, the next daemon sends the revocation that waited.
    write_document(&environment, &usable);
    let restarted =
        start_with_account_at(&service_origin, &environment, host.environment_id()).await;
    service
        .set_nonblocking(true)
        .expect("a listener to wait on");
    let service = tokio::net::TcpListener::from_std(service).expect("a listener");
    tokio::time::timeout(WATCHDOG, service.accept())
        .await
        .expect("the revocation that waited reaches the service")
        .expect("a connection");
    drop(restarted);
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

/// Submits one message by the sender the daemon attached for email destinations, to a mail server
/// on loopback at `port`, the way a pass hands one over.
async fn submit_mail(
    controller: &std::sync::Arc<kr_controller::service::Controller>,
    port: u16,
) -> ExternalOutcome {
    let senders = controller
        .delivery_runtime()
        .external_senders()
        .expect("the daemon attached its senders")
        .clone();
    let destination = ExternalDestination {
        kind: DestinationKind::Email,
        endpoint: "person@example.com".to_owned(),
        idempotency: Idempotency::Unsupported,
        credential: None,
    };
    let secret = DestinationSecret::Email {
        account: MailAccount {
            server: "127.0.0.1".to_owned(),
            port: kr_protocol::scalars::U64::new(u64::from(port)),
            security: MailSecurity::ImplicitTls,
            username: SecretText::new("alerts@example.com").expect("a user name"),
            password: SecretText::new("a-password").expect("a password"),
            from_address: "alerts@example.com".to_owned(),
        },
    };
    let message = kr_delivery::external::compose(
        DestinationKind::Email,
        kr_protocol::push::PushAlert::ApprovalWaiting,
        vec![kr_delivery::external::ContentLine {
            session_id: None,
            produced_at_ms: Some(kr_ipc::now_ms().get()),
            text: "A session is waiting.".to_owned(),
        }],
        &kr_worker::history_filter::HistoryFilter::new(
            kr_worker::history_filter::ViewerScope::owner(),
        ),
        &kr_protocol::grant::SessionSelector::Any,
        None,
    )
    .expect("a message");
    // The sender blocks on the daemon's runtime, as a pass does from its own thread.
    tokio::time::timeout(
        WATCHDOG,
        tokio::task::spawn_blocking(move || senders.send(&destination, Some(&secret), &message)),
    )
    .await
    .expect("the submission ends")
    .expect("the submission's thread")
}

/// The port a loopback listener is on.
fn port_of(listener: &std::net::TcpListener) -> u16 {
    listener.local_addr().expect("an address").port()
}

/// A loopback server that accepts every connection and closes it, and how many it accepted.
async fn accepting_and_dropping() -> (u16, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    let listener = tokio::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .expect("a loopback port");
    let port = listener.local_addr().expect("an address").port();
    let accepted = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = std::sync::Arc::clone(&accepted);
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            drop(stream);
        }
    });
    (port, accepted)
}

/// A document that others can read, where there are modes to read it by.
fn wider_than_owner_only() -> Option<(&'static str, Vec<u8>, u32)> {
    cfg!(unix).then(|| {
        (
            "permissions wider than owner-only",
            br#"{"version": 2}"#.to_vec(),
            0o644,
        )
    })
}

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

/// Replaces the configuration document with `bytes` of `mode` where there are modes, whatever they
/// are.
fn write_bytes(environment: &kr_ipc::paths::EnvironmentPaths, bytes: &[u8], mode: u32) {
    let path = kr_worker::config::document_path(environment);
    let _ = std::fs::remove_file(&path);
    std::fs::write(&path, bytes).expect("the document");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;

        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).expect("its mode");
    }
    #[cfg(not(unix))]
    let _ = mode;
}

/// Starts a daemon with the managed account service stood at `origin`.
async fn start_with_account_at(
    origin: &str,
    environment: &kr_ipc::paths::EnvironmentPaths,
    environment_id: kr_protocol::ids::EnvironmentId,
) -> std::sync::Arc<kr_controller::service::Controller> {
    kr_controller::testing::with_account_origin(
        Some(origin.to_owned()),
        start_controller(environment, environment_id),
    )
    .await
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
