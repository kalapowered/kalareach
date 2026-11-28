//! `kr host network` follows the proxy its machine's own settings name when the host's document
//! asks it to, and stops before any request when it cannot follow them.
//!
//! The settings are scripted as the plain data a real store gives, and the command runs in this
//! process, so the choice of the proxy is the one the binary makes with the real reader.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use clap::Parser as _;
use kr_cli::cli::NetworkArguments;
use kr_controller::service::net::platform_proxy::{MacOsSettings, PlatformSettings, Raw, Reading};
use kr_ipc::paths::HostPaths;
use kr_protocol::hostinfo::configuration::{ConfigurationDocument, contents};
use kr_protocol::scalars::Nullable;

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

/// A listener that counts the connections it is given and answers none.
struct Hearing {
    port: u16,
    accepted: Arc<AtomicUsize>,
}

impl Hearing {
    fn start() -> Self {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("a listener");
        let port = listener.local_addr().expect("an address").port();
        let accepted = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&accepted);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                counter.fetch_add(1, Ordering::SeqCst);
                drop(stream);
            }
        });
        Self { port, accepted }
    }

    fn accepted(&self) -> usize {
        self.accepted.load(Ordering::SeqCst)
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

/// Runs `kr host network` with `arguments` over a host whose document follows the platform
/// (`following`) or follows nothing, on `machine`, and gives what the command says when it ends.
async fn run(following: bool, arguments: &[&str], machine: &Machine) -> String {
    let temp = kr_ipc::testing::TempHost::create();
    let paths = HostPaths::new(temp.root().join("r"), temp.root().join("s")).expect("roots");
    let environment = paths.environment(paths.open_environment_id().expect("an environment"));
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
    std::fs::write(&credentials, b"user:p4ss-planted-2e8a\n").expect("a login file");
    let credentials = credentials.to_string_lossy().into_owned();
    let mut command = vec!["kr".to_owned()];
    command.extend(
        arguments
            .iter()
            .map(|argument| (*argument).replace("<login>", &credentials)),
    );
    let wrapper = Wrapper::try_parse_from(command).expect("the arguments");
    let error = kr_cli::network::run(&paths, &wrapper.arguments, true, machine)
        .await
        .expect_err("the command ends with an error: no service or daemon is there");
    error.to_string()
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
