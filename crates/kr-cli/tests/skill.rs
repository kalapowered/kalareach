//! `kr skill install`, `kr skill status` and `kr skill remove`, run the way a person runs them.
//!
//! The command is the real `kr`, copied to the internal disk and run with this test's own runtime
//! and state directories against a control daemon of this test's own. A user-scope installation
//! writes into the daemon's home directory, so the daemon has to be a process of its own with a
//! home directory the test made: it is this test binary, copied beside `kr` and started again for
//! the ignored test below, which hosts the daemon until it is killed. Because the daemon finds `kr`
//! beside itself, the entry an installation writes names that copy.
//!
//! Nothing outside the test's temporary tree is read or written, and the daemon keeps its keys in
//! that tree's own secrets directory.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Arc;

use kr_controller::service::{Controller, ControllerSetup};
use kr_controller::supervision::{LaunchOutcome, WorkerLaunch, WorkerSupervisor};
use kr_crypto::store::{StoreSelection, open_store_in};
use kr_ipc::client::LocalClient;
use kr_ipc::endpoint::Listener;
use kr_ipc::paths::HostPaths;
use kr_ipc::verify::ControllerIdentity;
use kr_protocol::ids::BuildId;
use kr_protocol::local::LocalClientKind;
use serde_json::Value;

/// Names the tree the daemon half of this suite hosts, when this binary is started as that half.
const DAEMON_ROOT: &str = "KR_SKILL_TEST_DAEMON_ROOT";

/// The test that hosts the daemon, by the name the harness runs it under.
const DAEMON_TEST: &str = "a_daemon_for_the_command_tests";

fn build() -> BuildId {
    BuildId::new("kr-test/0").expect("a build identifier")
}

/// An older controller knows status but refuses the new installation method.
/// A denial for another reason must reach the caller unchanged.
#[tokio::test]
async fn an_old_host_gets_only_a_user_install_and_a_status_probe() {
    use kr_protocol::envelope::{ActionTarget, ControlFrame, Outcome, ParamsValue, Response};
    use kr_protocol::error::{ErrorCode, ProtocolError};
    use kr_protocol::ids::{ActionWindowId, BootEpoch, ConnectionId};
    use kr_protocol::method::Method;
    use kr_protocol::scalars::{CanonicalSet, DurationMs, Nullable, TimestampMs};
    use kr_protocol::skill::{
        AgentToolsInstallUserParams, AgentToolsParams, AgentToolsStatusResult, InstallIntent,
    };

    let host = kr_ipc::testing::TempHost::create();
    let environment_id = host.environment_id();
    let endpoint = host.environment().controller_endpoint().expect("endpoint");
    let listener = Listener::bind(&endpoint).expect("listen");
    let params = kr_cli::skill::parse("codex", "user", None).expect("user installation");
    for (reason, code) in [
        (
            "the method is not in the registry",
            ErrorCode::UnsupportedCapability,
        ),
        ("the owner changed this file", ErrorCode::PermissionDenied),
    ] {
        let daemon = async {
            let (connection, peer) = listener.accept().await.expect("connect");
            let (mut reader, mut writer) =
                kr_ipc::framed::split(connection, kr_protocol::frame::StreamKind::Control);
            let ControlFrame::Hello(hello) = reader.read_message().await.expect("hello") else {
                panic!("expected hello");
            };
            let connection_id = ConnectionId::new(kr_ipc::new_uuid());
            let ack = kr_protocol::local::LocalHelloAck {
                selected_version: kr_protocol::hello::PROTOCOL_VERSION,
                role: kr_protocol::local::LocalRole::Controller,
                connection_id,
                environment_id,
                boot_identity: kr_ipc::identity::boot_identity().expect("boot"),
                peer: peer.to_wire(),
                action_window: kr_protocol::hello::ActionWindow {
                    action_window_id: ActionWindowId::new("window-1").expect("window"),
                    connection_id,
                    boot_epoch: BootEpoch::new(1),
                    issued_at_ms: TimestampMs::new(kr_ipc::now_ms().get()),
                    valid_for_ms: DurationMs::new(60_000),
                },
                capabilities: CanonicalSet::new(),
                max_receive: hello.max_receive,
                build: None,
            };
            writer
                .write_message(&ControlFrame::HelloAck(Box::new(ack)))
                .await
                .expect("ack");
            let ControlFrame::Mutation(request) = reader.read_message().await.expect("install")
            else {
                panic!("expected install");
            };
            assert_eq!(request.method.method(), Some(Method::AgentToolsInstallUser));
            assert_eq!(request.target, ActionTarget::environment(environment_id));
            let install: AgentToolsInstallUserParams =
                request.params.to_typed().expect("parameters");
            assert_eq!(install.agent, params.agent);
            assert_eq!(install.intent, InstallIntent::Setup);
            writer
                .write_message(&ControlFrame::Response(Response {
                    request_id: request.request_id,
                    outcome: Outcome::Error(ProtocolError::new(
                        ErrorCode::PermissionDenied,
                        reason,
                    )),
                }))
                .await
                .expect("denial");
            let ControlFrame::Request(probe) = reader.read_message().await.expect("probe") else {
                panic!("expected only the status probe after a denial");
            };
            assert_eq!(probe.method.method(), Some(Method::AgentToolsStatus));
            assert_eq!(
                probe.params.to_typed::<AgentToolsParams>().expect("scope"),
                params
            );
            let status = AgentToolsStatusResult {
                agent: params.agent,
                scope: params.scope,
                root: String::new(),
                installed: false,
                skill_version: Nullable::null(),
                files: vec![],
                drift: vec![],
                removal: vec![],
            };
            writer
                .write_message(&ControlFrame::Response(Response {
                    request_id: probe.request_id,
                    outcome: Outcome::Ok(ParamsValue::from_typed(&status).expect("status")),
                }))
                .await
                .expect("status answer");
            assert!(
                reader.read_message::<ControlFrame>().await.is_err(),
                "retried the install"
            );
        };
        let client = async {
            let mut client = LocalClient::connect(&endpoint, LocalClientKind::Cli, build())
                .await
                .expect("connect");
            let error =
                kr_cli::skill::install(&mut client, environment_id, &params, InstallIntent::Setup)
                    .await
                    .expect_err("refused");
            assert_eq!(error.code(), code);
            let message = error.machine_message().to_string().to_lowercase();
            if code == ErrorCode::UnsupportedCapability {
                assert!(
                    message.contains("restart") && message.contains("update"),
                    "{message}"
                );
            } else {
                assert!(!message.contains("restart"), "{message}");
            }
        };
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            tokio::join!(client, daemon);
        })
        .await
        .expect("the host closes after the probe");
    }
}

/// A supervisor that starts nothing. Installing a skill needs no worker.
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

/// Hosts a control daemon on the tree [`DAEMON_ROOT`] names, until this process is killed.
///
/// It runs only when the test below starts this binary for it, with the daemon's home directory
/// in `HOME`; run any other way, it has no tree to host and returns.
#[test]
#[ignore = "the daemon half of the command tests, started by them in a process of its own"]
fn a_daemon_for_the_command_tests() {
    let Some(root) = std::env::var_os(DAEMON_ROOT).map(PathBuf::from) else {
        return;
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("a runtime");
    runtime.block_on(async move {
        let paths = HostPaths::new(root.join("r"), root.join("s")).expect("absolute roots");
        let environment_id = paths.open_environment_id().expect("the tree's environment");
        let environment = paths.environment(environment_id);
        let secrets = environment.secrets_dir();
        let controller = Controller::start(ControllerSetup {
            paths: environment.clone(),
            environment_id,
            identity: Box::new(move || {
                let store = open_store_in(&secrets).expect("a secret store in the test tree");
                Ok(
                    ControllerIdentity::open(store.store.as_ref(), environment_id, false)
                        .expect("an identity"),
                )
            }),
            secret_store: StoreSelection::File,
            boot_identity: kr_ipc::identity::boot_identity().expect("a boot identity"),
            supervisor: Box::new(NoWorkers),
            worker_program: root.join("no-such-worker"),
            build_id: build(),
            release: "0".to_owned(),
            shell_packages: None,
            terminal: Box::new(kr_controller::supervision::NoTerminal),
        })
        .await
        .expect("the daemon starts");
        let endpoint = environment.controller_endpoint().expect("an endpoint");
        let listener = Listener::bind(&endpoint).expect("binds the endpoint");
        tokio::spawn(Arc::clone(&controller).serve_clients(listener));
        std::future::pending::<()>().await;
    });
}

/// The daemon half, killed where it stands when the test ends.
struct Daemon(std::process::Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The tree, the copied commands and the daemon one test runs against.
struct Setup {
    kr: PathBuf,
    home: PathBuf,
    project: PathBuf,
    _daemon: Daemon,
    // Declared last: the directory is removed after every field above has let go of its files.
    host: kr_ipc::testing::TempHost,
}

enum Placement {
    Loose,
    Store,
}

impl Setup {
    async fn start(placement: Placement) -> Self {
        use std::os::unix::fs::DirBuilderExt as _;

        let host = kr_ipc::testing::TempHost::create();
        let home = host.root().join("home");
        std::fs::create_dir_all(&home).expect("a home directory");
        let commands = match placement {
            Placement::Loose => host.root().join("bin"),
            Placement::Store => {
                let store = home.join(".kr-test-store");
                std::fs::DirBuilder::new()
                    .mode(0o700)
                    .create(&store)
                    .expect("a store");
                std::fs::write(store.join("install.json"), "{}\n").expect("a store record");
                store.join("current/bin")
            }
        };
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&commands)
            .expect("a directory for the commands");
        let kr = commands.join("kr");
        kr_ipc::testing::place_program(Path::new(env!("CARGO_BIN_EXE_kr")), &kr);
        let hosting = commands.join("daemon-host");
        kr_ipc::testing::place_program(
            &std::env::current_exe().expect("this test binary"),
            &hosting,
        );
        let project = host.root().join("project");
        std::fs::create_dir_all(project.join(".codex")).expect("a project directory");
        let log = std::fs::File::create(host.root().join("daemon.log")).expect("a log");
        let daemon = Daemon(
            Command::new(&hosting)
                .args(["--exact", DAEMON_TEST, "--ignored", "--nocapture"])
                .env(DAEMON_ROOT, host.root())
                .env("HOME", &home)
                .env("KR_RUNTIME_DIR", host.root().join("r"))
                .env("KR_STATE_DIR", host.root().join("s"))
                .current_dir(host.root())
                .stdin(Stdio::null())
                .stdout(log.try_clone().expect("duplicates the log"))
                .stderr(log)
                .spawn()
                .expect("the daemon half starts"),
        );
        let setup = Self {
            host,
            kr,
            home,
            project,
            _daemon: daemon,
        };
        setup.wait_for_the_daemon().await;
        setup
    }

    async fn wait_for_the_daemon(&self) {
        let endpoint = self
            .host
            .environment()
            .controller_endpoint()
            .expect("an endpoint");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        while LocalClient::connect(&endpoint, LocalClientKind::Cli, build())
            .await
            .is_err()
        {
            assert!(
                std::time::Instant::now() < deadline,
                "the daemon did not answer within two minutes; its log says: {}",
                std::fs::read_to_string(self.host.root().join("daemon.log"))
                    .unwrap_or_else(|error| format!("<unreadable: {error}>"))
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }

    /// Runs `kr` with these arguments against this tree's daemon.
    fn kr(&self, arguments: &[&str]) -> Output {
        Command::new(&self.kr)
            .args(arguments)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &self.home)
            .env("KR_RUNTIME_DIR", self.host.root().join("r"))
            .env("KR_STATE_DIR", self.host.root().join("s"))
            .current_dir("/")
            .stdin(Stdio::null())
            .output()
            .expect("the command runs")
    }

    /// Runs `kr --json skill <arguments>` and returns its document, whatever it says about `ok`.
    fn skill_document(&self, arguments: &[&str]) -> Value {
        let mut all = vec!["--json", "skill"];
        all.extend_from_slice(arguments);
        let output = self.kr(&all);
        serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
            panic!(
                "kr {} printed a JSON document ({error}): {}{}",
                all.join(" "),
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )
        })
    }

    /// Runs `kr --json skill <arguments>` and returns its document, which must say it succeeded.
    fn skill(&self, arguments: &[&str]) -> Value {
        let document = self.skill_document(arguments);
        assert_eq!(document["ok"], true, "{document}");
        document
    }
}

fn json_document(path: &Path) -> Value {
    serde_json::from_str(
        &std::fs::read_to_string(path)
            .unwrap_or_else(|error| panic!("{}: {error}", path.display())),
    )
    .expect("JSON")
}

/// The operations a document lists, in an order that does not depend on the order they ran in.
fn operations(listed: &Value) -> Vec<String> {
    let mut rendered: Vec<String> = listed
        .as_array()
        .expect("a list of operations")
        .iter()
        .map(Value::to_string)
        .collect();
    rendered.sort();
    rendered
}

/// KR-REQ-11.50: `kr skill install`, `kr skill status` and `kr skill remove` work end to end at
/// user scope and at project scope. The installation writes the skill package and the
/// `kr agent-tools --stdio` entry beside the settings already there and prints the operations it
/// recorded; the status prints the removal record, operation for operation; and the removal runs
/// that record and nothing else, so every other setting is as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_commands_install_report_and_remove_the_skill_at_both_scopes() {
    let setup = Setup::start(Placement::Loose).await;
    // Somebody's own settings, which neither the installation nor the removal may disturb.
    std::fs::write(
        setup.home.join(".claude.json"),
        r#"{"mcpServers":{"theirs":{"command":"their-server"}},"theme":"dark"}"#,
    )
    .expect("writes the user's configuration");
    // And a hook of their own in the agent's settings, written the way a person writes one.
    let own_settings = "{\n  \"model\": \"theirs\",\n  \"hooks\": {\n    \"Stop\": [\n      {\"hooks\": [{\"type\": \"command\", \"command\": \"their-hook\"}]}\n    ]\n  }\n}\n";
    std::fs::create_dir_all(setup.home.join(".claude")).expect("a directory");
    std::fs::write(setup.home.join(".claude/settings.json"), own_settings)
        .expect("writes the user's settings");
    std::fs::write(
        setup.project.join(".codex/config.toml"),
        "# a comment somebody wrote\nmodel = \"theirs\"\n\n[mcp_servers.theirs]\ncommand = \"their-server\"\n",
    )
    .expect("writes the project's configuration");
    let project = setup.project.display().to_string();
    let user: [&str; 4] = ["--agent", "claude-code", "--scope", "user"];
    let in_project: [&str; 6] = [
        "--agent",
        "codex",
        "--scope",
        "project",
        "--project-dir",
        &project,
    ];
    let installed_user = setup.skill(&[&["install"][..], &user[..]].concat());
    let installed_project = setup.skill(&[&["install"][..], &in_project[..]].concat());
    // The copy of `kr` this test runs is not a release of an install store, so no hook line can
    // name it for good: the install writes no hook element and says so in words about the hooks,
    // which is why the user-scope installation is not finished. A project scope has no hook.
    assert_eq!(installed_user["install"]["finished"], false);
    let hook_notes = installed_user["install"]["unresolved"]
        .as_array()
        .expect("unresolved");
    assert_eq!(hook_notes.len(), 1, "{installed_user}");
    let hook_note = hook_notes[0].as_str().expect("a sentence");
    assert!(
        hook_note.contains("not an installed release of a store")
            && hook_note.contains("no hook element is written"),
        "{hook_note}"
    );
    assert_eq!(installed_project["install"]["finished"], true);
    for installed in [&installed_user["install"], &installed_project["install"]] {
        assert_eq!(installed["already_installed"], false, "{installed}");
        assert!(
            installed["operations"]
                .as_array()
                .expect("operations")
                .iter()
                .any(|operation| operation["operation"] == "write_file"
                    && operation["sha256"]
                        .as_str()
                        .is_some_and(|hex| hex.len() == 64)),
            "the installation lists each file it wrote with its digest: {installed}"
        );
    }
    let user_skill = setup.home.join(".claude/skills/kalareach-contact");
    let project_skill = setup.project.join(".agents/skills/kalareach-contact");
    for skill in [&user_skill, &project_skill] {
        for file in ["SKILL.md", "TOOLS.md", "manifest.json"] {
            assert!(
                skill.join(file).is_file(),
                "{} is installed",
                skill.join(file).display()
            );
        }
    }
    let configuration = json_document(&setup.home.join(".claude.json"));
    // The daemon names the `kr` beside it from the image the system reports for it, and macOS
    // reports `/private/var/...` for a program run from `/var/...`: the same file, so the test
    // resolves the path it made before it compares.
    assert_eq!(
        configuration["mcpServers"]["kalareach"]["command"],
        std::fs::canonicalize(&setup.kr)
            .expect("the copied kr is there")
            .display()
            .to_string(),
        "the entry runs the kr beside the daemon"
    );
    assert_eq!(
        configuration["mcpServers"]["kalareach"]["args"],
        serde_json::json!(["agent-tools", "--stdio"])
    );
    assert_eq!(
        configuration["mcpServers"]["theirs"]["command"],
        "their-server"
    );
    assert_eq!(configuration["theme"], "dark");
    let codex = std::fs::read_to_string(setup.project.join(".codex/config.toml")).expect("reads");
    assert!(codex.contains("[mcp_servers.kalareach]"), "{codex}");
    assert!(codex.contains("# a comment somebody wrote"), "{codex}");
    // The agent's settings are as the person wrote them, every byte: no element names this copy.
    assert_eq!(
        std::fs::read_to_string(setup.home.join(".claude/settings.json")).expect("reads"),
        own_settings,
        "a build outside a store writes no hook element"
    );

    // The status prints the removal record, which is exactly what each installation did, and it
    // reads the user-scope installation as not complete for want of its hooks.
    let status_user = setup.skill_document(&[&["status"][..], &user[..]].concat());
    let status_project = setup.skill(&[&["status"][..], &in_project[..]].concat());
    assert_eq!(status_user["ok"], false, "{status_user}");
    let user_drift = status_user["status"]["drift"].as_array().expect("drift");
    assert_eq!(user_drift.len(), 1, "{status_user}");
    assert!(
        user_drift[0]
            .as_str()
            .is_some_and(|note| note.contains("not an installed release of a store")
                && note.contains("no hook element is written")),
        "{status_user}"
    );
    for (status, installed) in [
        (&status_user["status"], &installed_user["install"]),
        (&status_project["status"], &installed_project["install"]),
    ] {
        assert_eq!(status["installed"], true, "{status}");
        assert!(
            status["files"]
                .as_array()
                .expect("files")
                .iter()
                .all(|file| file["intact"] == true),
            "{status}"
        );
        assert!(!operations(&status["removal"]).is_empty());
        assert_eq!(
            operations(&status["removal"]),
            operations(&installed["operations"]),
            "the removal record undoes exactly what the installation did"
        );
    }
    let lines = setup.kr(&[
        "skill",
        "status",
        "--agent",
        "claude-code",
        "--scope",
        "user",
    ]);
    assert!(lines.status.success());
    let lines = String::from_utf8_lossy(&lines.stdout);
    assert!(
        lines.contains("kalareach-contact") && lines.contains("is installed for claude-code"),
        "{lines}"
    );

    // Removal runs the record: everything it installed goes, and nothing else does.
    let removed_user = setup.skill(&[&["remove"][..], &user[..]].concat());
    let removed_project = setup.skill(&[&["remove"][..], &in_project[..]].concat());
    for (removed, status) in [
        (&removed_user["remove"], &status_user["status"]),
        (&removed_project["remove"], &status_project["status"]),
    ] {
        assert_eq!(
            operations(&removed["removed"]),
            operations(&status["removal"]),
            "the removal ran the record it reported"
        );
        assert!(
            removed["retained"].as_array().expect("retained").is_empty(),
            "{removed}"
        );
    }
    assert!(!user_skill.exists());
    assert!(!project_skill.exists());
    let configuration = json_document(&setup.home.join(".claude.json"));
    assert!(
        configuration["mcpServers"].get("kalareach").is_none(),
        "{configuration}"
    );
    assert_eq!(
        configuration["mcpServers"]["theirs"]["command"],
        "their-server"
    );
    assert_eq!(configuration["theme"], "dark");
    let codex = std::fs::read_to_string(setup.project.join(".codex/config.toml")).expect("reads");
    assert!(!codex.contains("kalareach"), "{codex}");
    assert!(codex.contains("# a comment somebody wrote"), "{codex}");
    assert!(codex.contains("[mcp_servers.theirs]"), "{codex}");
    assert_eq!(
        std::fs::read_to_string(setup.home.join(".claude/settings.json")).expect("reads"),
        own_settings,
        "the agent's settings are as they were, every byte"
    );

    // Nothing is recorded any more, so a status says so and fails as a check.
    for arguments in [&user[..], &in_project[..]] {
        let output = setup.kr(&[&["--json", "skill", "status"][..], arguments].concat());
        let document: Value = serde_json::from_slice(&output.stdout).expect("a JSON document");
        assert_eq!(document["status"]["installed"], false, "{document}");
        assert_eq!(document["ok"], false, "{document}");
    }
}

/// A copy of `kr` outside an install store writes no hook element beside the person's own hook
/// that runs `kr agent hook`, which stays as it is, while the installation still writes the skill
/// and the tool server entry: the hooks alone stop, with words, and the removal leaves the
/// person's element where it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_build_outside_a_store_stops_the_hooks_alone_and_leaves_the_persons_hook() {
    let setup = Setup::start(Placement::Loose).await;
    let foreign = "{\"hooks\":{\"Stop\":[{\"hooks\":[{\"type\":\"command\",\"command\":\"/usr/local/bin/kr agent hook claude-code\"}]}]}}";
    std::fs::create_dir_all(setup.home.join(".claude")).expect("a directory");
    std::fs::write(setup.home.join(".claude/settings.json"), foreign).expect("writes");
    let installed = setup.skill(&["install", "--agent", "claude-code", "--scope", "user"]);
    let notes = installed["install"]["unresolved"]
        .as_array()
        .expect("unresolved");
    assert_eq!(notes.len(), 1, "{installed}");
    assert!(
        notes[0]
            .as_str()
            .is_some_and(|note| note.contains("no hook element is written")),
        "{installed}"
    );
    assert_eq!(
        std::fs::read_to_string(setup.home.join(".claude/settings.json")).expect("reads"),
        foreign,
        "the person's element stays, byte for byte, and none is written beside it"
    );
    assert!(
        setup
            .home
            .join(".claude/skills/kalareach-contact/SKILL.md")
            .is_file(),
        "the skill is installed"
    );
    let configuration = json_document(&setup.home.join(".claude.json"));
    assert_eq!(
        configuration["mcpServers"]["kalareach"]["args"],
        serde_json::json!(["agent-tools", "--stdio"]),
        "the tool server entry is written"
    );

    // The removal takes the rest away and leaves the person's element where it is.
    let removed = setup.skill(&["remove", "--agent", "claude-code", "--scope", "user"]);
    let notes = removed["remove"]["retained"].as_array().expect("retained");
    assert!(
        notes.iter().any(|note| note
            .as_str()
            .is_some_and(|text| text.contains("may still run") && text.contains("settings.json"))),
        "first Claude Code command omitted the foreign hook"
    );
    let after = setup.skill_document(&["status", "--agent", "claude-code", "--scope", "user"]);
    assert_eq!(removed["remove"]["retained"], after["status"]["drift"]);
    assert!(!setup.home.join(".claude/skills/kalareach-contact").exists());
    assert_eq!(
        std::fs::read_to_string(setup.home.join(".claude/settings.json")).expect("reads"),
        foreign
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_remaining_hook_is_visible_in_both_removal_and_status() {
    let setup = Setup::start(Placement::Loose).await;
    let remove = ["remove", "--agent", "codex", "--scope", "user"];
    let status = ["status", "--agent", "codex", "--scope", "user"];
    setup.skill(&remove);
    let path = setup.home.join(".codex/hooks.json");
    std::fs::create_dir_all(path.parent().expect("parent")).expect("settings");
    let bytes = r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"/secret/kr agent hook codex"}]}]}}"#;
    std::fs::write(&path, bytes).expect("hook");
    let report = setup.skill(&remove);
    let after = setup.skill_document(&status);
    assert_eq!(after["ok"], false);
    assert_eq!(after["status"]["installed"], false);
    assert_eq!(after["status"]["removal"], serde_json::json!([]));
    assert_eq!(report["remove"]["removed"], serde_json::json!([]));
    assert_eq!(report["remove"]["retained"], after["status"]["drift"]);
    let notes = after["status"]["drift"].as_array().expect("warnings");
    assert_eq!(notes.len(), 1);
    let note = notes[0].as_str().expect("hook warning");
    assert!(note.contains("hooks.json") && note.contains("may still run"));
    assert!(!note.contains("/secret/"));
    for (verb, heading) in [
        ("remove", "removal report for"),
        ("status", "has no confirmed installation"),
    ] {
        let output = setup.kr(&["skill", verb, "--agent", "codex", "--scope", "user"]);
        let text = String::from_utf8(output.stdout).expect("text");
        assert!(
            text.lines()
                .next()
                .is_some_and(|line| line.contains(heading)),
            "the command claimed a clean result"
        );
        assert!(text.contains("may still run") && text.contains("hooks.json"));
        assert!(!text.contains("/secret/"));
    }
    assert_eq!(std::fs::read_to_string(path).expect("unchanged"), bytes);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_removal_does_not_report_an_undo_for_a_pending_write() {
    let setup = Setup::start(Placement::Loose).await;
    let verb = |name: &str| setup.skill(&[name, "--agent", "codex", "--scope", "user"]);
    verb("install");
    let path = setup
        .host
        .environment()
        .state_dir()
        .join("agent-tools/codex-user.json");
    let mut record = json_document(&path);
    let operations = record["manifest"]["operations"]
        .as_array_mut()
        .expect("operations");
    let index = operations
        .iter()
        .position(|op| {
            op["path"]
                .as_str()
                .is_some_and(|s| s.ends_with("/SKILL.md"))
        })
        .expect("skill");
    let note = operations.remove(index);
    let skill = PathBuf::from(note["path"].as_str().expect("path"));
    let before = std::fs::read(&skill).expect("skill file");
    record["pending"] = serde_json::json!([note]);
    record["version"] = 3.into();
    record["state"] = "removing".into();
    record
        .as_object_mut()
        .expect("record")
        .remove("superseded_removals");
    std::fs::write(&path, serde_json::to_vec(&record).expect("journal"))
        .expect("interrupted removal");

    let result = verb("remove");
    let report = &result["remove"];
    let notes = report["retained"].as_array().expect("warnings");
    assert!(
        !notes
            .iter()
            .any(|line| line.as_str().is_some_and(|s| s.contains("undone"))),
        "the CLI claimed an undo"
    );
    assert!(notes.iter().any(|line| {
        line.as_str()
            .is_some_and(|s| s.contains("may or may not have been written"))
    }));
    assert!(notes.iter().any(|line| {
        line.as_str()
            .is_some_and(|s| s.contains("matching skill file"))
    }));
    let removed = report["removed"].as_array().expect("undone operations");
    assert!(
        !removed.is_empty()
            && !removed
                .iter()
                .any(|op| op["path"] == skill.to_string_lossy().as_ref())
    );
    assert_eq!(std::fs::read(skill).expect("untouched"), before);
}

async fn first_hook_report(install: bool, json: bool) {
    let setup = Setup::start(if install {
        Placement::Store
    } else {
        Placement::Loose
    })
    .await;
    let path = setup.home.join(".codex/hooks.json");
    std::fs::create_dir_all(path.parent().expect("parent")).expect("settings");
    let original = r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"echo mine"}]}]}}"#;
    let command = "/private-fixture/kr agent hook codex";
    let expected = original.replace("echo mine", command);
    std::fs::write(&path, original).expect("foreign hook");
    if install {
        let installed = setup.skill(&["install", "--agent", "codex", "--scope", "user"]);
        assert_eq!(installed["install"]["unresolved"], serde_json::json!([]));
    }
    let before = std::fs::read_to_string(&path).expect("read settings");
    assert!(before.contains("echo mine"));
    if install {
        assert_eq!(before.matches(" agent hook codex").count(), 5);
    }
    std::fs::write(&path, before.replace("echo mine", command)).expect("edit the other hook");
    let mut args = vec!["skill", "remove", "--agent", "codex", "--scope", "user"];
    if json {
        args.insert(0, "--json");
    }
    let first = setup.kr(&args);
    assert!(first.status.success());
    let text = String::from_utf8(first.stdout).expect("report");
    assert_eq!(std::fs::read_to_string(&path).expect("untouched"), expected);
    let status = setup.skill_document(&["status", "--agent", "codex", "--scope", "user"]);
    assert_eq!(status["ok"], false);
    assert_eq!(status["status"]["installed"], false);
    assert_eq!(status["status"]["removal"], serde_json::json!([]));
    let warnings = status["status"]["drift"].as_array().expect("warnings");
    let warning = warnings
        .iter()
        .find_map(|note| {
            note.as_str()
                .filter(|message| message.contains("may still run"))
        })
        .expect("status sees the hook");
    assert!(warning.contains("hooks.json") && !warning.contains("private-fixture"));
    assert!(!text.contains("private-fixture"));
    assert!(
        text.contains("may still run") && text.contains("hooks.json"),
        "first CLI removal omitted the remaining hook"
    );
    if json {
        let report: Value = serde_json::from_str(&text).expect("JSON");
        assert_eq!(report["ok"], true);
        let notes = report["remove"]["retained"]
            .as_array()
            .expect("report warnings");
        assert_eq!(
            notes
                .iter()
                .filter(|note| note.as_str() == Some(warning))
                .count(),
            1
        );
        assert_eq!(
            report["remove"]["removed"]
                .as_array()
                .expect("removed")
                .is_empty(),
            !install
        );
    } else {
        assert!(text.starts_with("removal report for"));
        assert_eq!(text.matches("may still run").count(), 1);
        let later = setup.kr(&["skill", "status", "--agent", "codex", "--scope", "user"]);
        let status = String::from_utf8(later.stdout).expect("status");
        assert!(status.contains("may still run") && status.contains("hooks.json"));
        assert!(!status.contains("private-fixture"));
    }
    assert_eq!(std::fs::read_to_string(path).expect("unchanged"), expected);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_first_text_removal_reports_a_hook_without_a_journal() {
    first_hook_report(false, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_first_json_removal_reports_a_hook_without_a_journal() {
    first_hook_report(false, true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_first_text_removal_reports_an_edited_extra_hook() {
    first_hook_report(true, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_first_json_removal_reports_an_edited_extra_hook() {
    first_hook_report(true, true).await;
}
