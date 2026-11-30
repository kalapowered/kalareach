//! The one answer a Windows process keeps of whether the system names a socket's peer.
//!
//! A worker's ready report, the bind of a gateway's socket, the route a launch is judged by and an
//! establish all read that one answer. This case changes the process's temporary folder, so it is
//! the only case in its program: another case in it would meet the change.
#![cfg(windows)]
#![expect(
    unsafe_code,
    reason = "setting the process's temporary folder is an unsafe call in this edition, and the \
              case is the only one running in its program"
)]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use kr_protocol::ids::{EnvironmentId, PluginId, SessionId};
use kr_protocol::root::{CwdRevision, PromptGeneration};
use kr_protocol::scalars::Uuid;
use kr_protocol::session::CommandIntegration;
use kr_protocol::worker::GatewayPeerCheck;
use kr_worker::broker::Broker;
use kr_worker::broker::commands::{CommandBackends, CommandBackendsConfig, EstablishRequest};
use kr_worker::broker::connectors::{ConnectorSources, fixture};
use kr_worker::peer_check::PeerCheck;
use kr_worker::persistence::JournalHealth;
use kr_worker::windows::uds::{self, Listener};

fn session() -> SessionId {
    SessionId::new(Uuid::from_bytes([1; 16]))
}

/// The backends of a session with the Codex-shaped package installed, as the establish cases of
/// `command_backends` build them, and the path of the program that package integrates.
fn backends_of_the_codex_package(directory: &Path) -> (CommandBackends, PathBuf) {
    let stand_in = PathBuf::from(std::env::var_os("SystemRoot").expect("a system directory"))
        .join("System32")
        .join("cmd.exe");
    let bin = directory.join("bin");
    std::fs::create_dir_all(&bin).expect("a bin directory");
    let launcher = bin.join("kr-hook.exe");
    let executable = bin.join("codex.exe");
    std::fs::copy(&stand_in, &launcher).expect("a launcher stands in");
    std::fs::copy(&stand_in, &executable).expect("an executable stands in");
    let store = directory.join("store");
    std::fs::create_dir_all(&store).expect("a store");
    let sources = Arc::new(ConnectorSources::new());
    let package =
        fixture::package(&store, &launcher, &fixture::Shape::codex_backend()).expect("the package");
    let refused = sources.replace(vec![package]);
    assert!(
        refused.is_empty(),
        "the connector is installed: {refused:?}"
    );
    let broker =
        Arc::new(Broker::open(None, session(), JournalHealth::shared()).expect("the broker opens"));
    let backends = CommandBackends::new(
        broker,
        CommandBackendsConfig {
            session_id: session(),
            environment_id: EnvironmentId::new(Uuid::from_bytes([4; 16])),
            os_user: "someone".to_owned(),
            runtime_dir: directory.to_path_buf(),
            sources,
            registered_forwarder: Some(launcher.clone()),
            launcher: Some(launcher),
        },
        tokio::runtime::Handle::current(),
    );
    (backends, executable)
}

/// The report a worker states, the bind of a gateway's socket, the route a launch is judged by and
/// an establish read one answer, and no reader runs a probe of its own.
///
/// The count of probes that ran stays at one after the first read, whichever reader it was, and an
/// establish is refused by the platform's own words, which are the words of a pass. Then the
/// temporary folder, which a probe makes its folder in, is pointed where no folder can be made: a
/// probe run now would find that, so the same answers after the change, an establish's refusal
/// among them, are the kept one and not a new probe's, which the control probe below shows it
/// would have found.
#[tokio::test]
async fn a_report_and_an_establish_share_one_probe() {
    assert_eq!(uds::probe_runs(), 0, "nothing has asked yet");

    // The worker's report: the start of the check, and what the report states of it.
    assert_eq!(
        PeerCheck::start().report().await,
        Some(GatewayPeerCheck::Passed)
    );
    assert_eq!(uds::probe_runs(), 1, "the report ran the one probe");

    // The bind of a gateway's socket, in a folder of the case's own.
    let folder = std::env::temp_dir().join(format!("kr-c-{}", kr_ipc::new_uuid()));
    kr_ipc::paths::create_private_directory(&folder).expect("a private directory is made");
    let (listener, _made) = Listener::bind(&folder.join("p.sock")).expect("a socket binds");
    drop(listener);
    // The route a launch is judged by.
    uds::gateway_socket_names_its_peers().expect("the kept answer is the build's");
    assert_eq!(
        uds::probe_runs(),
        1,
        "the bind and the route read the kept answer"
    );

    // An establish: a pass leaves the platform's refusal, that it runs no gateway yet.
    // The backends' directory is a short one, as the establish cases of `command_backends` make
    // theirs, because a socket path has a small bound and the gateway's socket goes below it.
    let short: String = kr_ipc::new_uuid()
        .to_string()
        .chars()
        .filter(char::is_ascii_hexdigit)
        .take(8)
        .collect();
    let directory = std::env::temp_dir().join(format!("kcb{short}"));
    kr_ipc::paths::create_private_directory(&directory).expect("a private directory is made");
    let (backends, executable) = backends_of_the_codex_package(&directory);
    let integration = CommandIntegration {
        plugin_id: PluginId::new("kalareach/codex").expect("a plugin identifier"),
        command: "codex".to_owned(),
        flags: vec!["--remote".to_owned(), "{gateway}".to_owned()],
        enabled: true,
    };
    let typed = vec!["codex".to_owned()];
    let added = integration.flags.clone();
    let mut arguments = typed.clone();
    arguments.extend(added.iter().cloned());
    let request = EstablishRequest {
        prompt_generation: PromptGeneration::new(1),
        typed: &typed,
        arguments: &arguments,
        added: &added,
        integration: &integration,
        executable: executable.to_str().expect("a text path"),
        cwd: directory.to_str().expect("a text path"),
        cwd_revision: CwdRevision::new(1),
        root_shell: kr_ipc::identity::current_process_start_identity().expect("this process"),
    };
    let platform_refusal = "kalareach/codex declares a backend, and this platform runs none, so \
                            this invocation runs as typed";
    assert_eq!(
        backends
            .establish(&request)
            .expect_err("no gateway is run on this platform yet"),
        platform_refusal,
        "an establish after a pass is refused by the platform's words"
    );
    assert_eq!(uds::probe_runs(), 1, "the establish read the kept answer");

    // The conditions change. A probe made now makes its folder below the temporary folder.
    let nowhere = folder.join("no-such-folder").join("below");
    // SAFETY: this case is the only one in its program and no other thread reads the environment
    // while it changes: the runtime's own threads do not.
    unsafe { std::env::set_var("TMP", &nowhere) };
    assert_eq!(
        std::env::temp_dir(),
        nowhere,
        "the temporary folder is where the case put it"
    );

    assert_eq!(
        PeerCheck::start().report().await,
        Some(GatewayPeerCheck::Passed),
        "a later report is the kept answer"
    );
    uds::gateway_socket_names_its_peers().expect("a later route is the kept answer");
    assert_eq!(
        backends
            .establish(&request)
            .expect_err("no gateway is run on this platform yet"),
        platform_refusal,
        "an establish after the change is still refused by the platform's words, not a probe's"
    );
    assert_eq!(uds::probe_runs(), 1, "no later read ran a probe");

    // The control: a probe made now does find the change.
    assert_eq!(
        uds::a_fresh_probe_for_a_case(),
        GatewayPeerCheck::ProbeNotMade,
        "a probe run under these conditions could not make its folder"
    );
    assert_eq!(uds::probe_runs(), 2, "the control is the one new probe");
    let _ = backends.close();
    let _ = std::fs::remove_dir_all(&directory);
    let _ = std::fs::remove_dir_all(&folder);
}
