//! The worker takes a connector from its installed package, and from nothing else.
//!
//! Each case writes a Claude Code shaped connector package the way the catalogue's store extracts
//! one, under its hash, and hands the worker what an installation hands it. What the worker reads
//! is checked against that hash, so a package that is not the installed one, or a file that is not
//! the bytes its manifest names, is refused rather than read.

use std::path::{Path, PathBuf};

use kr_plugin_sdk::capability::PluginCapability;
use kr_plugin_sdk::connector::MethodClass;
use kr_plugin_sdk::ids::MethodName;
use kr_protocol::broker::IntegrationMode;
use kr_protocol::gateway::NativeMethodClass;
use kr_protocol::identity::{ProcessStartIdentity, ProcessStartSource};
use kr_protocol::ids::{ApplicationInstanceId, SessionId, UpstreamRequestId};
use kr_protocol::scalars::{Digest256, TimestampMs, Uuid};
use kr_worker::broker::bridge::{BridgeDeclaration, BridgeSurface, InstalledBridge};
use kr_worker::broker::connectors::{
    ConnectorSource, ConnectorSources, InstalledConnector, QualifiedExecutable, fixture,
};
use kr_worker::broker::{Broker, BrokerTransport, Credential, ManagedProcess, TransportHandle};
use kr_worker::persistence::JournalHealth;

/// A directory of the test's own, removed when it is dropped.
struct Store {
    root: PathBuf,
}

impl Store {
    fn new(name: &str) -> Self {
        let root =
            std::env::temp_dir().join(format!("kr-connectors-{name}-{}", kr_ipc::new_uuid()));
        std::fs::create_dir_all(&root).expect("a store directory");
        Self { root }
    }

    fn package(&self) -> ConnectorSource {
        fixture::claude_code_package(&self.root, Path::new(fixture::FORWARDER))
            .expect("the package is written")
    }

    fn shaped(&self, shape: &fixture::Shape) -> ConnectorSource {
        fixture::package(&self.root, Path::new(fixture::FORWARDER), shape)
            .expect("the package is written")
    }

    /// A file standing in for an installation's forwarder, at `relative` inside the store.
    fn forwarder(&self, relative: &str) -> PathBuf {
        let path = self.root.join(relative);
        std::fs::create_dir_all(path.parent().expect("a directory")).expect("the directory");
        std::fs::write(&path, b"forwarder").expect("the forwarder stands in");
        path
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// KR-REQ-12.07, KR-REQ-11.34, KR-REQ-11.44: the installed package's table, its command and its
/// bridge.
#[test]
fn kr_req_12_07_an_installed_connector_is_read_from_its_package() {
    let store = Store::new("read");
    let source = store.package();
    let connector =
        InstalledConnector::read(source.clone()).expect("the installed package is read");
    assert_eq!(connector.plugin_id().as_str(), "kalareach/claude-code");
    assert_eq!(connector.package_digest(), source.package_digest);
    let integration = connector
        .integration()
        .expect("the manifest declares the integration");
    assert_eq!(integration.command, fixture::COMMAND);
    assert_eq!(integration.flags, fixture::FLAGS);
    assert!(integration.variables.is_empty());
    assert!(
        connector.table().decision_destination.as_ref().is_some(),
        "the table says how a relayed approval is answered"
    );
    let bridge = connector
        .installed_bridge()
        .expect("the installation put a bridge in place");
    assert_eq!(bridge.plugin_id, connector.plugin_id());
    assert_eq!(bridge.application, "claude-code");
    assert!(bridge.surfaces.contains(&BridgeSurface::Channel));
    assert!(bridge.surfaces.contains(&BridgeSurface::Hook));
    assert!(connector.granted(PluginCapability::ApprovalRespond));
    assert!(connector.matches_executable("/usr/local/bin/claude"));
    assert!(!connector.matches_executable("/usr/local/bin/codex"));

    let sources = ConnectorSources::new();
    assert!(sources.replace(vec![source]).is_empty());
    assert!(sources.for_command("claude").is_some());
    assert!(sources.for_command("codex").is_none());
    assert!(
        sources.replace(Vec::new()).is_empty(),
        "an installation that hands over nothing leaves nothing integrated"
    );
    assert!(sources.for_command("claude").is_none());
}

/// A file in the package that is not the bytes its manifest names is refused, and nothing is
/// integrated from it.
///
/// KR-REQ-12.07, the part about the verified manifest: only a connector whose files are the bytes
/// its manifest names is integrated.
#[test]
fn a_table_changed_after_installation_is_refused() {
    let store = Store::new("changed");
    let source = store.package();
    let table = source.package_dir.join("connector.json");
    let mut bytes = std::fs::read(&table).expect("the table is read");
    let at = bytes
        .windows(6)
        .position(|window| window == b"\"deny\"")
        .expect("the table maps deny");
    bytes[at + 1] = b'D';
    std::fs::write(&table, &bytes).expect("the table is changed");
    let refusal = InstalledConnector::read(source.clone()).expect_err("a changed table is refused");
    assert!(
        refusal.detail.contains("package check"),
        "{}",
        refusal.detail
    );
    let sources = ConnectorSources::new();
    let refused = sources.replace(vec![source]);
    assert_eq!(refused.len(), 1);
    assert!(sources.for_command("claude").is_none());
}

/// A package directory whose manifest is not the installed hash is another package, whatever it
/// says, and is refused.
///
/// KR-REQ-12.07, the part about the installed package: a connector is read only from the package
/// whose manifest is the installed hash.
#[test]
fn a_package_that_is_not_the_installed_one_is_refused() {
    let store = Store::new("foreign");
    let mut source = store.package();
    source.package_digest = Digest256::from_bytes([7; 32]);
    let refusal = InstalledConnector::read(source).expect_err("a foreign hash is refused");
    assert!(
        refusal.detail.contains("not the installed one"),
        "{}",
        refusal.detail
    );
}

/// A table that names another package is not this package's table.
///
/// KR-REQ-12.07, the part about the verified manifest: a table that names another package is
/// refused by the package check even when every digest of the rewritten package holds.
#[test]
fn a_table_that_names_another_package_is_refused() {
    let store = Store::new("another");
    let source = store.package();
    let table_path = source.package_dir.join("connector.json");
    let table = std::fs::read_to_string(&table_path)
        .expect("the table is read")
        .replace("kalareach/claude-code", "kalareach/codex");
    // The package is written again whole, so every digest in it holds and only the table's
    // plugin differs.
    let files: Vec<(&str, &str, Vec<u8>)> = vec![
        ("connector", "connector.json", table.clone().into_bytes()),
        (
            "presentation",
            "presentation.json",
            fixture::presentation_json().into_bytes(),
        ),
        (
            "native_bridge",
            "bridge/hooks.json",
            std::fs::read(source.package_dir.join("bridge/hooks.json")).expect("read"),
        ),
        (
            "native_bridge",
            "bridge/mcp-servers.json",
            std::fs::read(source.package_dir.join("bridge/mcp-servers.json")).expect("read"),
        ),
        (
            "native_bridge",
            "bridge/plugin-manifest.json",
            std::fs::read(source.package_dir.join("bridge/plugin-manifest.json")).expect("read"),
        ),
    ];
    let manifest = fixture::manifest_json(&files);
    std::fs::write(&table_path, table.as_bytes()).expect("the table is written");
    std::fs::write(source.package_dir.join("plugin.json"), manifest.as_bytes())
        .expect("the manifest is written");
    let digest = kr_plugin_sdk::digest::PayloadDigest::of(manifest.as_bytes());
    let source = ConnectorSource {
        package_digest: Digest256::from_bytes(*digest.as_bytes()),
        ..source
    };
    let refusal = InstalledConnector::read(source).expect_err("another package's table");
    assert!(
        refusal.detail.contains("package check"),
        "{}",
        refusal.detail
    );
}

/// An installation that describes a native bridge it was not granted is refused.
///
/// KR-ACC-016, the part about native bridge grants: a bridge is read only from an installation
/// that was granted the native bridge install capability, and the refusal names it.
#[test]
fn a_bridge_the_installation_was_not_granted_is_refused() {
    let store = Store::new("ungranted");
    let mut source = store.package();
    source
        .granted
        .remove(&PluginCapability::NativeBridgeInstall);
    let refusal = InstalledConnector::read(source).expect_err("an ungranted bridge is refused");
    assert!(
        refusal.detail.contains("native_bridge.install"),
        "{}",
        refusal.detail
    );
}

/// Two packages that integrate one command name are both left out.
///
/// KR-REQ-12.07, the part about a command two packages integrate: it resolves to no connector.
#[test]
fn a_command_two_packages_integrate_resolves_to_neither() {
    let first = Store::new("first");
    let second = Store::new("second");
    let sources = ConnectorSources::new();
    let refused = sources.replace(vec![first.package(), second.package()]);
    assert_eq!(refused.len(), 2);
    assert!(sources.for_command("claude").is_none());
}

/// KR-REQ-12.07: a package recognises the file a shell found only for its own command: a file its
/// rule names, found for another name, is not the command's.
#[cfg(unix)]
#[test]
fn kr_req_12_07_a_rule_recognises_a_file_found_for_its_own_command_only() {
    let store = Store::new("recognise");
    let connector = InstalledConnector::read(store.package()).expect("the package is read");
    assert!(connector.recognises("claude", "/usr/local/bin/claude"));
    assert!(
        !connector.recognises("other", "/usr/local/bin/claude"),
        "a program the rule names, found for another name"
    );
}

/// A manifest's integration names a command one of the package's match rules recognises: the
/// package check refuses a path, another application's name and no name at all, and nothing is
/// integrated from such a package.
///
/// KR-REQ-12.07, the part about the command an integration names: a command no match rule of the
/// package recognises integrates nothing.
#[test]
fn a_command_the_package_does_not_recognise_is_refused() {
    let store = Store::new("command");
    InstalledConnector::read(store.package()).expect("the package as installed is read");
    for command in ["bin/claude", "/usr/local/bin/claude", "codex", ""] {
        let source = fixture::package(
            &store.root,
            Path::new(fixture::FORWARDER),
            &fixture::Shape {
                integration: Some(fixture::declaration(command, &fixture::FLAGS, &[])),
                ..fixture::Shape::claude_code()
            },
        )
        .expect("the package is written");
        let refusal = InstalledConnector::read(source.clone()).expect_err("refused");
        assert!(
            refusal.detail.contains("package check")
                && refusal.detail.contains("integration_invalid"),
            "{command:?}: {}",
            refusal.detail
        );
        let sources = ConnectorSources::new();
        assert_eq!(sources.replace(vec![source]).len(), 1, "{command:?}");
        assert!(sources.for_command(command).is_none(), "{command:?}");
    }
}

/// The inline hooks of a `--settings` flag that start the forwarder with `arguments`.
fn hooks_starting(arguments: &[&str]) -> String {
    hooks_running(&serde_json::json!({
        "type": "command", "command": "kr-hook", "args": arguments, "timeout": 5
    }))
}

/// The inline hooks of a `--settings` flag whose one hook is `hook`.
fn hooks_running(hook: &serde_json::Value) -> String {
    serde_json::json!({ "hooks": { "SessionStart": [{ "hooks": [hook] }] } }).to_string()
}

/// KR-REQ-12.22: Qoder CLI's launch flags register the forwarder's hook for Qoder CLI, so the
/// launch admits a hook that says it is Qoder CLI's and runs this installation's own forwarder,
/// and refuses one that says it is another application's, a channel, or that runs another copy.
#[test]
fn kr_req_12_22_qoder_cli_s_flags_give_its_launch_a_hook_bridge_on_this_installation_s_forwarder() {
    let store = Store::new("qoder");
    let forwarder = store.forwarder("bin/kr-hook");
    let connector = InstalledConnector::read(store.shaped(&fixture::Shape::qoder_cli()))
        .expect("the installed package is read");
    assert!(
        connector.installed_bridge().is_none(),
        "the installation put no bridge in place"
    );
    let integration = connector
        .integration()
        .expect("the manifest declares the integration");
    assert_eq!(integration.command, "qodercli");
    assert_eq!(integration.flags, fixture::qoder_flags());
    let bridge = connector
        .launch_bridge(&forwarder)
        .expect("the flags register the forwarder's hook");
    assert_eq!(
        bridge,
        InstalledBridge {
            plugin_id: connector.plugin_id(),
            application: "qoder-cli".to_owned(),
            surfaces: [BridgeSurface::Hook].into_iter().collect(),
            forwarder: forwarder.clone(),
        }
    );
    let declared = |application: &str, surface: BridgeSurface| BridgeDeclaration {
        application: application.to_owned(),
        surface,
    };
    bridge
        .validate(
            &declared("qoder-cli", BridgeSurface::Hook),
            Some(&forwarder),
        )
        .expect("Qoder CLI's hook, running this installation's forwarder");
    bridge
        .validate(
            &declared("claude-code", BridgeSurface::Hook),
            Some(&forwarder),
        )
        .expect_err("another application's hook");
    bridge
        .validate(
            &declared("qoder-cli", BridgeSurface::Channel),
            Some(&forwarder),
        )
        .expect_err("a channel the flags do not register");
    let other = store.forwarder("elsewhere/kr-hook");
    bridge
        .validate(&declared("qoder-cli", BridgeSurface::Hook), Some(&other))
        .expect_err("another copy of the forwarder");
}

/// A launch's bridge is decided without reading the integration's flags, so whatever they say, in
/// whatever form they start the forwarder, the launch admits only the package's own bridge: for a
/// package that installs none, its own hook on this installation's forwarder, and for one that
/// installs a native bridge, the bridge its installation put in place. A hook that says it is
/// another application's, or a channel, is refused.
#[test]
fn whatever_the_flags_say_a_launch_admits_only_the_package_s_own_bridge() {
    let store = Store::new("flags");
    let forwarder = store.forwarder("bin/kr-hook");
    let declared = |application: &str, surface: BridgeSurface| BridgeDeclaration {
        application: application.to_owned(),
        surface,
    };
    let shell_form = hooks_running(&serde_json::json!({
        "type": "command", "command": "kr-''hook qoder-cli hook", "timeout": 5
    }));
    for flags in [
        vec![
            "--settings".to_owned(),
            hooks_starting(&["claude-code", "hook"]),
        ],
        vec![
            "--settings".to_owned(),
            hooks_starting(&["qoder-cli", "channel"]),
        ],
        vec!["--settings".to_owned(), shell_form.clone()],
        vec!["--hook-command=kr-hook claude-code hook".to_owned()],
    ] {
        let flags: Vec<&str> = flags.iter().map(String::as_str).collect();
        let connector = InstalledConnector::read(store.shaped(&fixture::Shape {
            integration: Some(fixture::declaration("qodercli", &flags, &[])),
            ..fixture::Shape::qoder_cli()
        }))
        .expect("the installed package is read");
        let bridge = connector
            .launch_bridge(&forwarder)
            .expect("a package that installs no bridge gets its own hook");
        assert_eq!(bridge.application, "qoder-cli", "{flags:?}");
        assert_eq!(
            bridge.surfaces,
            [BridgeSurface::Hook].into_iter().collect(),
            "{flags:?}"
        );
        assert_eq!(bridge.forwarder, forwarder, "{flags:?}");
        bridge
            .validate(
                &declared("qoder-cli", BridgeSurface::Hook),
                Some(&forwarder),
            )
            .expect("the package's own hook");
        bridge
            .validate(
                &declared("claude-code", BridgeSurface::Hook),
                Some(&forwarder),
            )
            .expect_err("another application's hook");
        bridge
            .validate(
                &declared("qoder-cli", BridgeSurface::Channel),
                Some(&forwarder),
            )
            .expect_err("a channel");
    }

    // A package that installs a native bridge gets that bridge, whatever its flags start.
    let connector = InstalledConnector::read(store.shaped(&fixture::Shape {
        integration: Some(fixture::declaration(
            "claude",
            &["--settings", &shell_form],
            &[],
        )),
        ..fixture::Shape::claude_code()
    }))
    .expect("the installed package is read");
    assert_eq!(
        connector.launch_bridge(&forwarder),
        connector.installed_bridge()
    );
    assert_ne!(
        connector
            .launch_bridge(&forwarder)
            .map(|bridge| bridge.forwarder),
        Some(forwarder.clone()),
        "the installation's bridge, not one made for the launch"
    );

    // Without the integration's grant, a package that installs no bridge gets none.
    let mut source = store.shaped(&fixture::Shape::qoder_cli());
    source
        .granted
        .remove(&PluginCapability::CommandIntegrationLaunch);
    let connector = InstalledConnector::read(source).expect("the installed package is read");
    assert!(connector.launch_bridge(&forwarder).is_none());
}

/// KR-REQ-11.44: a native bridge the installation put in place is admitted for the application name
/// its own registration recorded, whichever application the package's recipe is for, and the launch
/// takes that bridge.
#[test]
fn kr_req_11_44_the_application_a_bridge_is_admitted_for_is_the_word_its_installation_recorded() {
    for word in ["amp", "gemini-cli"] {
        let store = Store::new("recorded");
        let mut source = store.package();
        source
            .bridge
            .as_mut()
            .expect("the installation put the bridge in place")
            .application = word.to_owned();
        let connector = match InstalledConnector::read(source) {
            Ok(connector) => connector,
            Err(refusal) => panic!(
                "{word}: the installed package is refused: {}",
                refusal.detail
            ),
        };
        let installed = connector.installed_bridge();
        assert_eq!(
            installed.as_ref().map(|bridge| bridge.application.as_str()),
            Some(word),
            "the installed bridge names the recorded word"
        );
        assert_eq!(
            connector
                .launch_bridge(&store.forwarder("bin/kr-hook"))
                .map(|bridge| bridge.application),
            Some(word.to_owned()),
            "the launch takes that bridge"
        );
    }
}

/// A native bridge the package declares and the installation did not put in place leaves its
/// launch with no bridge, so none is admitted.
#[test]
fn a_declared_bridge_the_installation_did_not_apply_leaves_the_launch_with_none() {
    let store = Store::new("unapplied");
    let forwarder = store.forwarder("bin/kr-hook");
    let mut source = store.package();
    source.bridge = None;
    let connector = InstalledConnector::read(source).expect("the installed package is read");
    assert!(connector.integration().is_some());
    assert!(connector.launch_bridge(&forwarder).is_none());
}

/// KR-REQ-12.07: an integration applies only while the installation holds
/// `command_integration.launch`. Without it the connector is still read and matched, and resolves
/// no command.
#[test]
fn kr_req_12_07_a_withdrawn_integration_grant_keeps_the_connector_and_integrates_nothing() {
    let store = Store::new("withdrawn");
    let mut source = store.package();
    source
        .granted
        .remove(&PluginCapability::CommandIntegrationLaunch);
    let connector =
        InstalledConnector::read(source.clone()).expect("the installed package is read");
    assert!(connector.integration().is_none());
    let sources = ConnectorSources::new();
    assert!(sources.replace(vec![source]).is_empty());
    assert!(sources.for_command(fixture::COMMAND).is_none());
    assert!(!sources.is_empty(), "the connector is still held");
}

/// KR-REQ-07.64: a launch probe is the verified manifest's, and runs only while the installation
/// holds `launch.probe`. Without it the connector is still read and matched, and a launch of it
/// reads no mode.
#[test]
fn kr_req_07_64_a_launch_probe_runs_only_while_launch_probe_is_granted() {
    let store = Store::new("probing");
    let source = store.shaped(&fixture::probing(fixture::codex_probe(&[
        "doctor", "--json",
    ])));
    let connector =
        InstalledConnector::read(source.clone()).expect("the installed package is read");
    let probe = connector.launch_probe().expect("the probe is granted");
    assert_eq!(probe.arguments, ["doctor", "--json"]);
    assert_eq!(
        probe.carried_options,
        ["-c", "--config", "--enable", "--disable"]
    );
    assert!(
        connector.integration().is_none(),
        "a probe is not a command integration"
    );

    let mut withdrawn = source;
    withdrawn.granted.remove(&PluginCapability::LaunchProbe);
    let connector = InstalledConnector::read(withdrawn).expect("the installed package is read");
    assert!(connector.launch_probe().is_none());
    assert!(
        connector.manifest().launch_probe.is_some(),
        "the declaration is still the manifest's, so a doctor can say it is not granted"
    );
}

/// Connectors that declare no command integration are held, however many there are,
/// and resolve no command.
///
/// KR-REQ-12.07, the part about connectors that declare no integration: they resolve no command.
#[test]
fn connectors_that_declare_no_integration_are_held_and_resolve_no_command() {
    let store = Store::new("undeclared");
    let claude = store.shaped(&fixture::Shape {
        integration: None,
        ..fixture::Shape::claude_code()
    });
    let codex = store.shaped(&fixture::Shape {
        plugin_name: "codex",
        display_name: "Codex CLI",
        executable: "codex",
        integration: None,
        native_bridge: false,
        ..fixture::Shape::claude_code()
    });
    let sources = ConnectorSources::new();
    assert!(sources.replace(vec![claude, codex]).is_empty());
    assert!(!sources.is_empty());
    assert!(sources.for_command("claude").is_none());
    assert!(sources.for_command("codex").is_none());
}

/// KR-REQ-12.07: a manifest altered to declare other flags is not the installed package, whatever
/// its flags say, and nothing is integrated from it.
#[test]
fn kr_req_12_07_a_manifest_altered_to_declare_other_flags_is_refused() {
    let store = Store::new("altered");
    let source = store.package();
    let manifest = source.package_dir.join("plugin.json");
    let text = std::fs::read_to_string(&manifest)
        .expect("the manifest is read")
        .replace(fixture::FLAGS[1], "plugin:elsewhere@skills-dir");
    std::fs::write(&manifest, text).expect("the manifest is changed");
    let refusal = InstalledConnector::read(source.clone())
        .map(|connector| connector.plugin_id())
        .expect_err("an altered manifest");
    assert!(
        refusal.detail.contains("not the installed one"),
        "{}",
        refusal.detail
    );
    let sources = ConnectorSources::new();
    assert_eq!(sources.replace(vec![source]).len(), 1);
    assert!(sources.for_command(fixture::COMMAND).is_none());
}

/// The manifest of a released package, as core pins it.
fn released(package: &str) -> serde_json::Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/plugins/released/kalareach")
        .join(package)
        .join("0.5.0/plugin.json");
    let bytes = std::fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    serde_json::from_slice(&bytes).expect("the released manifest is JSON")
}

/// KR-REQ-12.18, KR-REQ-12.20, KR-REQ-12.22: the packages these tests install declare exactly the
/// command integrations the released packages declare, grant statement included, so every launch
/// these suites make adds what a release adds.
#[test]
fn the_test_packages_declare_the_released_integrations() {
    for (shape, package) in [
        (fixture::Shape::claude_code(), "claude-code"),
        (fixture::Shape::gemini_cli(&[]), "gemini-cli"),
        (fixture::Shape::qoder_cli(), "qoder-cli"),
    ] {
        assert_eq!(
            shape.integration.as_ref(),
            Some(&released(package)["command_integration"]),
            "{package}"
        );
    }
    let claude = &released("claude-code")["command_integration"];
    assert_eq!(claude["command"], fixture::COMMAND);
    assert_eq!(claude["flags"], serde_json::json!(fixture::FLAGS));
}

// -- the table the gateway interprets -------------------------------------------------------

/// The digest a signed record names for the executable these cases run.
fn executable() -> Digest256 {
    Digest256::from_bytes([7; 32])
}

/// The Codex-shaped package, read from its installation, with a signed record that names `version`
/// for the executable when there is one.
fn codex_connector(store: &Store, version: Option<&str>) -> InstalledConnector {
    let mut source = store.shaped(&fixture::Shape::codex_backend());
    if let Some(version) = version {
        source.qualified.push(QualifiedExecutable {
            digest: executable(),
            version: version.to_owned(),
        });
    }
    InstalledConnector::read(source).expect("the installed package is read")
}

/// KR-REQ-11.30, KR-REQ-11.44: the table an installed package carries compiles to the table the
/// gateway interprets. The golden file is that table as the compile writes it; a change to what the
/// compile makes of a package shows up as a change to it.
#[test]
fn kr_req_11_30_the_installed_table_compiles_to_the_golden_core_table() {
    let store = Store::new("compile");
    let connector = codex_connector(&store, Some(fixture::GATEWAY_QUALIFIED_VERSION));
    let tables = connector
        .native_tables(&executable())
        .expect("the table compiles");
    let compiled = serde_json::to_value(&tables.table).expect("a table encodes");
    let golden: serde_json::Value =
        serde_json::from_str(include_str!("golden/native-tables/codex-backend.json"))
            .expect("the golden file is JSON");
    assert_eq!(
        compiled,
        golden,
        "the compiled table is not the golden one:\n{}",
        serde_json::to_string_pretty(&compiled).expect("a table prints")
    );
    tables
        .table
        .qualify(&tables.protocol_version)
        .expect("the compiled table qualifies against the version the record names");
    // A package that declares no rich method of its own has a rich table with none, and it is valid.
    assert!(tables.rich.entries.is_empty());
    tables
        .rich
        .qualify(&tables.protocol_version)
        .expect("an empty rich table qualifies");
    // The package declares a frame bound above the host's, and the host's holds.
    assert_eq!(
        tables.framing.limit(),
        kr_worker::broker::gateway::MAX_NATIVE_FRAME_BYTES
    );
}

fn managed(instance: ApplicationInstanceId) -> ManagedProcess {
    let process = ProcessStartIdentity::new(41, ProcessStartSource::MacosProcBsdInfo, 900);
    ManagedProcess::new(
        instance,
        process.clone(),
        TransportHandle {
            transport: BrokerTransport::PrivateSocket,
            application_instance_id: instance,
            executable_digest: executable(),
            process,
        },
        Credential::from_bytes([9; 32]),
        TimestampMs::new(1),
    )
}

fn core_class(class: MethodClass) -> NativeMethodClass {
    match class {
        MethodClass::Observation => NativeMethodClass::Observation,
        MethodClass::Mutation => NativeMethodClass::Mutation,
        MethodClass::Credential => NativeMethodClass::CredentialOrConfiguration,
        MethodClass::Unsupported => NativeMethodClass::Unsupported,
    }
}

/// KR-REQ-11.30, KR-REQ-11.44: a broker pins the compiled table and reads the frames a session
/// carries as the installed table classifies them. The frames are the pinned build's own shapes:
/// its first exchange, a login, a thread, a turn and a command; and one method the table does not
/// list.
#[test]
fn kr_req_11_30_the_broker_reads_a_session_s_frames_as_the_installed_table_classifies_them() {
    let store = Store::new("admit");
    let connector = codex_connector(&store, Some(fixture::GATEWAY_QUALIFIED_VERSION));
    let broker = Broker::open(
        None,
        SessionId::new(Uuid::from_bytes([1; 16])),
        JournalHealth::shared(),
    )
    .expect("the broker opens");
    let instance = ApplicationInstanceId::new(Uuid::from_bytes([2; 16]));
    let process = ProcessStartIdentity::new(41, ProcessStartSource::MacosProcBsdInfo, 900);
    broker
        .register_instance(
            instance,
            IntegrationMode::Gateway,
            None,
            Some(managed(instance)),
        )
        .expect("the instance is registered");
    let tables = broker
        .pin_compiled(instance, &connector, &executable())
        .expect("the compiled tables are pinned");
    let connection = broker
        .open_native_connection(
            instance,
            &[9; 32],
            &process,
            &connector.plugin_id(),
            &tables.protocol_version,
        )
        .expect("a native connection opens on the compiled tables");

    // (the method on the wire, a frame that names it)
    let corpus: [(&str, &str); 7] = [
        (
            "initialize",
            r#"{"id":"initialize","method":"initialize","params":{"clientInfo":{"name":"kr-probe","version":"0"},"capabilities":{"experimentalApi":true}}}"#,
        ),
        ("initialized", r#"{"method":"initialized"}"#),
        (
            "account/read",
            r#"{"id":1,"method":"account/read","params":{}}"#,
        ),
        (
            "account/login/start",
            r#"{"id":2,"method":"account/login/start","params":{"type":"apiKey","apiKey":"not-a-key"}}"#,
        ),
        (
            "thread/list",
            r#"{"id":3,"method":"thread/list","params":{}}"#,
        ),
        (
            "turn/start",
            r#"{"id":4,"method":"turn/start","params":{"threadId":"t","input":[]}}"#,
        ),
        (
            "command/exec",
            r#"{"id":5,"method":"command/exec","params":{"command":["ls"]}}"#,
        ),
    ];
    let installed = connector.table();
    for (wire, frame) in corpus {
        let route = installed
            .route_for_wire_name(wire)
            .unwrap_or_else(|| panic!("the installed table routes {wire}"));
        let wanted = core_class(installed.classify(&route.method));
        let identifier = serde_json::from_str::<serde_json::Value>(frame)
            .expect("a frame")
            .get("id")
            .map(|_| UpstreamRequestId::new("\"kr-1\"").expect("an identifier"));
        let admitted = broker
            .admit_client_request(
                connection,
                frame.as_bytes(),
                identifier.as_ref(),
                TimestampMs::new(2),
            )
            .unwrap_or_else(|error| panic!("{wire} is admitted: {error}"));
        assert_eq!(
            admitted.classification.class, wanted,
            "{wire} is classified as the installed table classifies it"
        );
        assert!(admitted.classification.declared, "{wire} is listed");
    }

    // A method the table does not list is presumed a mutation, as the package's own table presumes.
    assert_eq!(
        installed.classify(&MethodName::new("thread.start").expect("a method name")),
        MethodClass::Mutation
    );
    let unlisted = broker
        .admit_client_request(
            connection,
            br#"{"id":6,"method":"thread/start","params":{}}"#,
            Some(&UpstreamRequestId::new("\"kr-2\"").expect("an identifier")),
            TimestampMs::new(2),
        )
        .expect("an unlisted method is admitted and presumed");
    assert_eq!(unlisted.classification.class, NativeMethodClass::Mutation);
    assert!(!unlisted.classification.declared);
}

/// KR-REQ-11.30: no table is compiled for an executable that no signed record names, or whose
/// version the table is not qualified for, and nothing is pinned for it.
///
/// KR-REQ-12.24: an executable that no signed record names, and a version outside the table's
/// qualified range, each get no compiled table; nothing is pinned for the launched instance, and it
/// opens no native connection. This is shown for a fixture connector, not for a shipped table.
#[test]
fn kr_req_11_30_no_table_is_compiled_for_an_executable_the_signed_records_do_not_qualify() {
    for (what, version, expected) in [
        ("an executable no signed record names", None, "no signed"),
        (
            "a version the table is not qualified for",
            Some("0.160.1"),
            "0.160.1",
        ),
    ] {
        let store = Store::new("refuse");
        let connector = codex_connector(&store, version);
        let refusal = connector
            .native_tables(&executable())
            .expect_err("no table is compiled");
        assert!(
            refusal.detail.contains(expected),
            "{what}: {}",
            refusal.detail
        );

        let broker = Broker::open(
            None,
            SessionId::new(Uuid::from_bytes([1; 16])),
            JournalHealth::shared(),
        )
        .expect("the broker opens");
        let instance = ApplicationInstanceId::new(Uuid::from_bytes([2; 16]));
        broker
            .register_instance(
                instance,
                IntegrationMode::Gateway,
                None,
                Some(managed(instance)),
            )
            .expect("the instance is registered");
        broker
            .pin_compiled(instance, &connector, &executable())
            .expect_err("nothing is pinned for it");
        broker
            .open_native_connection(
                instance,
                &[9; 32],
                &ProcessStartIdentity::new(41, ProcessStartSource::MacosProcBsdInfo, 900),
                &connector.plugin_id(),
                "0.155.1",
            )
            .expect_err("so no native connection opens on it");
    }
}

/// KR-REQ-11.30: a connector whose table is a channel's, which reaches its application some other
/// way than over a backend's standard streams, is not one the gateway compiles anything from.
#[test]
fn kr_req_11_30_a_channel_s_table_is_not_compiled() {
    let store = Store::new("channel");
    let mut source = store.package();
    source.qualified.push(QualifiedExecutable {
        digest: executable(),
        version: fixture::QUALIFIED_VERSION.to_owned(),
    });
    let connector = InstalledConnector::read(source).expect("the installed package is read");
    let refusal = connector
        .native_tables(&executable())
        .expect_err("a channel's table is not a gateway's");
    assert!(
        refusal.detail.contains("standard streams"),
        "{}",
        refusal.detail
    );
}

/// The hook events a package declares, written the way a table states them.
fn declared_events() -> serde_json::Value {
    let place = |names: &[&str]| {
        serde_json::json!({"segments": names.iter()
            .map(|name| serde_json::json!({"type": "member", "name": name}))
            .collect::<Vec<_>>()})
    };
    serde_json::json!({
        "event": place(&["event", "name"]),
        "thread": place(&["thread", "id"]),
        "events": [{"name": "session_open", "report": "session_started"}],
    })
}

/// KR-REQ-11.44: a package that declares hook events has them held by the connector the worker
/// assembles, and one that declares none holds none.
#[test]
fn an_installed_connector_holds_the_hook_events_its_package_declares() {
    let store = Store::new("events-held");
    let declared = declared_events();
    let source = store.shaped(&fixture::Shape {
        hook_events: Some(declared.clone()),
        ..fixture::Shape::claude_code()
    });
    let connector = InstalledConnector::read(source).expect("the package is read");
    let expected: kr_plugin_sdk::hook_events::HookEvents =
        serde_json::from_value(declared).expect("the declared events read");
    assert_eq!(connector.hook_events(), Some(&expected));
    let plain = InstalledConnector::read(Store::new("events-none").package()).expect("read");
    assert!(plain.hook_events().is_none());
}

/// KR-REQ-11.44: the worker checks the hook events again when it assembles a connector, with the
/// function the package check uses, so a package value that the check would refuse is refused.
#[test]
fn an_installed_connector_refuses_a_map_the_package_check_would_refuse() {
    let store = Store::new("events-refused");
    let source = store.shaped(&fixture::Shape {
        hook_events: Some(declared_events()),
        ..fixture::Shape::claude_code()
    });
    let mut package = kr_plugin_sdk::validate::validate_package_directory(&source.package_dir)
        .package
        .expect("the package passes the check");
    package
        .connector
        .as_mut()
        .and_then(|table| table.hook_events.as_mut())
        .expect("declared events")
        .events
        .clear();
    let refusal = InstalledConnector::assemble(source, package).expect_err("refused");
    assert!(
        refusal.detail.contains("hook_events.no_events"),
        "{}",
        refusal.detail
    );
}
