//! `kr host network` follows the proxy its machine's own settings name when the host's document
//! asks it to, and stops before any request when it cannot follow them.
//!
//! The settings are scripted as the plain data a real store gives, and the command runs in this
//! process, so the choice of the proxy is the one the binary makes with the real reader.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use clap::Parser as _;
use kr_cli::cli::NetworkArguments;
use kr_controller::service::net::platform_proxy::{MacOsSettings, PlatformSettings, Raw, Reading};
use kr_ipc::endpoint::Listener;
use kr_ipc::paths::{EnvironmentPaths, HostPaths};
use kr_protocol::envelope::{ControlFrame, Outcome, ParamsValue, Response};
use kr_protocol::error::{ErrorCode, ProtocolError};
use kr_protocol::hostinfo::configuration::{ConfigurationDocument, contents};
use kr_protocol::ids::EnvironmentId;
use kr_protocol::network_proxy::{NetworkProxyLoginResult, NetworkProxyLoginSetParams};
use kr_protocol::scalars::{CanonicalSet, Nullable, TimestampMs};
use kr_transport::config::ProxyUrl;

/// A machine whose proxy settings are the plain data it was given.
struct Machine(Reading);

impl PlatformSettings for Machine {
    fn read(&self) -> Reading {
        self.0.clone()
    }
}

/// The words of a command that needs the daemon when none runs.
const NO_DAEMON: &str = "no KalaReach host is running for this environment";

/// What the command line says for a script it cannot follow.
const PAC_SENTENCE: &str = "A proxy auto-configuration script is set in this Mac's network \
                            settings, which this host does not run; name the proxy in \
                            network.proxy_url or set network.platform_proxy to false first";

#[derive(clap::Parser)]
struct Wrapper {
    #[command(flatten)]
    arguments: NetworkArguments,
}

/// A listener that counts the connections it is given and answers none. Its thread ends, and is
/// joined, when the listener is dropped.
struct Hearing {
    port: u16,
    accepted: Arc<AtomicUsize>,
    ended: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Hearing {
    fn start() -> Self {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("a listener");
        let port = listener.local_addr().expect("an address").port();
        let accepted = Arc::new(AtomicUsize::new(0));
        let ended = Arc::new(AtomicBool::new(false));
        let counter = Arc::clone(&accepted);
        let stop = Arc::clone(&ended);
        let thread = std::thread::spawn(move || {
            for stream in listener.incoming() {
                // Looked at before the count: the connection that wakes the thread to end it is
                // not one a case's command made.
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(stream) = stream else { break };
                counter.fetch_add(1, Ordering::SeqCst);
                drop(stream);
            }
        });
        Self {
            port,
            accepted,
            ended,
            thread: Some(thread),
        }
    }

    fn accepted(&self) -> usize {
        self.accepted.load(Ordering::SeqCst)
    }
}

impl Drop for Hearing {
    fn drop(&mut self) {
        self.ended.store(true, Ordering::SeqCst);
        // One connection wakes the accept that waits, so the thread sees the flag and ends.
        drop(std::net::TcpStream::connect(("127.0.0.1", self.port)));
        if let Some(thread) = self.thread.take() {
            // A thread that panicked has nothing more to join, and a panic here would end a test
            // that is already failing.
            let _ = thread.join();
        }
    }
}

/// The machine of a Mac whose network settings name an https proxy at `port`.
fn through(port: u16) -> Machine {
    Machine(Reading::Read(Raw::MacOs(MacOsSettings {
        https_enable: Some(1),
        https_host: Some("127.0.0.1".to_owned()),
        https_port: Some(i64::from(port)),
        ..Default::default()
    })))
}

/// The machine of a Mac with a proxy auto-configuration script set.
fn script() -> Machine {
    Machine(Reading::Read(Raw::MacOs(MacOsSettings {
        pac_enable: Some(1),
        ..Default::default()
    })))
}

/// The machine of a Mac that sets no proxy.
fn direct() -> Machine {
    Machine(Reading::Read(Raw::MacOs(MacOsSettings::default())))
}

/// The login the file of a tree holds, as the command reads it and the daemon is given it.
const LOGIN_LINE: &str = "user:p4ss-planted-2e8a";

/// A host's tree: the document the command reads, the paths it reads it by, and a file that holds
/// [`LOGIN_LINE`].
struct Tree {
    paths: HostPaths,
    environment: EnvironmentPaths,
    environment_id: EnvironmentId,
    credentials: String,
    // Declared last: the directory is removed after the fields above have let go of it.
    _temp: kr_ipc::testing::TempHost,
}

impl Tree {
    /// A tree whose document follows the platform (`following`) or follows nothing.
    fn with(following: bool) -> Self {
        let temp = kr_ipc::testing::TempHost::create();
        let paths = HostPaths::new(temp.root().join("r"), temp.root().join("s")).expect("roots");
        let environment_id = paths.open_environment_id().expect("an environment");
        let environment = paths.environment(environment_id);
        let mut document = ConfigurationDocument::empty();
        document.revision = 1;
        if following {
            document.network.platform_proxy = Nullable::some(true);
        }
        let path = kr_cli::doctor::configuration::document_path(&environment);
        std::fs::create_dir_all(path.parent().expect("a directory")).expect("the state directory");
        kr_ipc::paths::write_owner_only_file(&path, contents(&document).as_bytes())
            .expect("the document");
        let credentials = temp.root().join("login");
        std::fs::write(&credentials, format!("{LOGIN_LINE}\n")).expect("a login file");
        Self {
            paths,
            environment,
            environment_id,
            credentials: credentials.to_string_lossy().into_owned(),
            _temp: temp,
        }
    }

    /// Runs `kr host network` with `arguments` on `machine`, and gives what the command says when
    /// it ends with an error.
    async fn command(&self, arguments: &[&str], machine: &Machine) -> Result<(), String> {
        let mut command = vec!["kr".to_owned()];
        command.extend(
            arguments
                .iter()
                .map(|argument| (*argument).replace("<login>", &self.credentials)),
        );
        let wrapper = Wrapper::try_parse_from(command).expect("the arguments");
        kr_cli::network::run(&self.paths, &wrapper.arguments, true, machine)
            .await
            .map_err(|error| error.to_string())
    }
}

/// Runs `kr host network` with `arguments` over a host whose document follows the platform
/// (`following`) or follows nothing, on `machine`, and gives what the command says when it ends.
async fn run(following: bool, arguments: &[&str], machine: &Machine) -> String {
    Tree::with(following)
        .command(arguments, machine)
        .await
        .expect_err("the command ends with an error: no service or daemon is there")
}

/// A daemon on a tree's endpoint that stores a proxy login as the host does, and keeps what it was
/// asked to store. It refuses every other method, as a daemon refuses one it does not list.
struct LoginDaemon {
    asked: Arc<Mutex<Vec<NetworkProxyLoginSetParams>>>,
    serving: tokio::task::JoinHandle<()>,
}

impl LoginDaemon {
    fn on(tree: &Tree) -> Self {
        let endpoint = tree.environment.controller_endpoint().expect("an endpoint");
        let listener = Listener::bind(&endpoint).expect("binds the endpoint");
        let environment_id = tree.environment_id;
        let asked = Arc::new(Mutex::new(Vec::new()));
        let kept = Arc::clone(&asked);
        let serving = tokio::spawn(async move {
            while let Ok((connection, peer)) = listener.accept().await {
                let (mut reader, mut writer) =
                    kr_ipc::framed::split(connection, kr_protocol::frame::StreamKind::Control);
                let Ok(ControlFrame::Hello(hello)) = reader.read_message::<ControlFrame>().await
                else {
                    continue;
                };
                let connection_id = kr_protocol::ids::ConnectionId::new(kr_ipc::new_uuid());
                let acknowledgement = kr_protocol::local::LocalHelloAck {
                    selected_version: kr_protocol::hello::PROTOCOL_VERSION,
                    role: kr_protocol::local::LocalRole::Controller,
                    connection_id,
                    environment_id,
                    boot_identity: kr_ipc::identity::boot_identity().expect("a boot identity"),
                    peer: kr_protocol::local::LocalPeer {
                        uid: kr_protocol::scalars::U64::new(u64::from(peer.uid)),
                        gid: kr_protocol::scalars::U64::new(u64::from(peer.gid)),
                        pid: Nullable::null(),
                    },
                    action_window: kr_protocol::hello::ActionWindow {
                        action_window_id: kr_protocol::ids::ActionWindowId::new("window-1")
                            .expect("a window identifier"),
                        connection_id,
                        boot_epoch: kr_protocol::ids::BootEpoch::new(1),
                        issued_at_ms: TimestampMs::new(kr_ipc::now_ms().get()),
                        valid_for_ms: kr_protocol::scalars::DurationMs::new(60_000),
                    },
                    capabilities: CanonicalSet::new(),
                    max_receive: hello.max_receive,
                    build: None,
                };
                if writer
                    .write_message(&ControlFrame::HelloAck(Box::new(acknowledgement)))
                    .await
                    .is_err()
                {
                    continue;
                }
                while let Ok(frame) = reader.read_message::<ControlFrame>().await {
                    let ControlFrame::Mutation(mutation) = &frame else {
                        continue;
                    };
                    let stored = (mutation.method.as_str() == "network.proxy_login.set")
                        .then(|| mutation.params.to_typed::<NetworkProxyLoginSetParams>())
                        .and_then(Result::ok);
                    let outcome = if let Some(params) = stored {
                        kept.lock().expect("the list").push(params);
                        Outcome::Ok(
                            ParamsValue::from_typed(&NetworkProxyLoginResult {
                                applies_at_next_start: true,
                            })
                            .expect("a result"),
                        )
                    } else {
                        Outcome::Error(ProtocolError::new(
                            ErrorCode::PermissionDenied,
                            "this daemon lists no such method",
                        ))
                    };
                    let response = ControlFrame::Response(Response {
                        request_id: mutation.request_id,
                        outcome,
                    });
                    if writer.write_message(&response).await.is_err() {
                        break;
                    }
                }
            }
        });
        Self { asked, serving }
    }

    /// What the daemon was asked to store, in order.
    fn asked(&self) -> Vec<NetworkProxyLoginSetParams> {
        self.asked.lock().expect("the list").clone()
    }
}

impl Drop for LoginDaemon {
    fn drop(&mut self) {
        self.serving.abort();
    }
}

/// KR-REQ-10.02: a join sends its request through the proxy the machine names, and to the service
/// itself when the machine names none; a setting it cannot follow stops it with the reason before
/// any request, so neither the proxy nor the service hears anything.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_join_goes_through_the_proxy_the_machine_names_and_stops_for_a_setting_it_cannot_follow()
{
    let proxy = Hearing::start();
    let service = Hearing::start();
    let origin = format!("https://127.0.0.1:{}", service.port);
    let join = ["--join", "--service", &origin, "--unsigned"];

    // Through the proxy: the proxy is asked and the service is not reached around it.
    run(true, &join, &through(proxy.port)).await;
    assert!(proxy.accepted() >= 1, "the request goes to the proxy");
    assert_eq!(service.accepted(), 0, "and not round it");

    // A script cannot be followed: the command ends with the sentence, and nothing is asked.
    let asked = (proxy.accepted(), service.accepted());
    let said = run(true, &join, &script()).await;
    assert!(said.contains(PAC_SENTENCE), "{said}");
    assert_eq!(
        (proxy.accepted(), service.accepted()),
        asked,
        "a refused setting is told before any request"
    );

    // The machine sets no proxy: the service is reached itself.
    run(true, &join, &direct()).await;
    assert!(
        service.accepted() >= 1,
        "with no proxy the service is asked"
    );

    // The key is off: the machine's proxy is not used.
    let before = proxy.accepted();
    run(false, &join, &through(proxy.port)).await;
    assert_eq!(
        proxy.accepted(),
        before,
        "a key that is off follows nothing"
    );
}

/// KR-REQ-10.02: a stored proxy login is taken for the proxy the machine names, and a setting the
/// host cannot follow ends the command with the reason before the daemon is asked; with no proxy
/// anywhere the command names `network.proxy_url`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stored_login_is_for_the_proxy_the_machine_names_and_a_refused_setting_is_told_first() {
    let login = ["--proxy-login", "--proxy-credential-file", "<login>"];

    let said = run(true, &login, &through(3128)).await;
    assert!(said.contains(NO_DAEMON), "the proxy was found: {said}");
    assert!(!said.contains("p4ss-planted-2e8a"), "{said}");

    let said = run(true, &login, &script()).await;
    assert!(said.contains(PAC_SENTENCE), "{said}");
    assert!(
        !said.contains(NO_DAEMON),
        "the daemon was not asked: {said}"
    );

    let said = run(true, &login, &direct()).await;
    assert!(
        said.contains("name the proxy in network.proxy_url first"),
        "{said}"
    );

    let said = run(false, &login, &through(3128)).await;
    assert!(
        said.contains("name the proxy in network.proxy_url first"),
        "a key that is off names no proxy: {said}"
    );
}

/// KR-REQ-10.02: the login the command stores is given to the daemon for the exact proxy the
/// machine names, whichever port it names, with the line the file holds and no other, and the
/// daemon is asked once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stored_login_is_given_to_the_daemon_for_the_exact_proxy_the_machine_names() {
    let login = ["--proxy-login", "--proxy-credential-file", "<login>"];

    for port in [3128_u16, 8443] {
        let tree = Tree::with(true);
        let daemon = LoginDaemon::on(&tree);
        tree.command(&login, &through(port))
            .await
            .expect("the daemon stores the login");

        let asked = daemon.asked();
        assert_eq!(asked.len(), 1, "the daemon is asked once: {asked:?}");
        let named: ProxyUrl = format!("http://127.0.0.1:{port}")
            .parse()
            .expect("the proxy the machine names");
        assert_eq!(
            asked[0].proxy.parse::<ProxyUrl>().expect("an address"),
            named,
            "the login is for the proxy at port {port} and no other"
        );
        assert_eq!(asked[0].login.expose(), LOGIN_LINE);
    }
}
