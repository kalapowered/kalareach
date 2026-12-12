//! Offline broker reads for the gateway and native bridge. The test packages and build records
//! are synthetic. No agent runs, and there is no paired transport or terminal in this test.

use std::io::Read;
use std::path::Path;

use aws_lc_rs::digest::{Context, SHA256};
use kr_protocol::agent::{
    AgentCommandsParams, AgentSubject, AgentTerminalCommandsParams, AgentTerminalCommandsState,
};
use kr_protocol::broker::IntegrationMode;
use kr_protocol::ids::{ApplicationInstanceId, BrokerBindingId, SessionId};
use kr_protocol::scalars::Digest256;
use kr_worker::broker::Broker;
use kr_worker::broker::binder::MatchedExecutable;
use kr_worker::broker::catalogue::{Admissions, testing};
use kr_worker::broker::connectors::{ConnectorSources, QualifiedExecutable, fixture};
use kr_worker::persistence::JournalHealth;
use serde_json::{Value, json};

fn digest(path: &Path) -> Digest256 {
    let mut file = std::fs::File::open(path).expect("fixture file");
    let mut hash = Context::new(&SHA256);
    let length = file.metadata().expect("fixture size").len();
    let mut buffer = [0; 16_384];
    for chunk in (0..length).step_by(buffer.len()) {
        let count = usize::try_from((length - chunk).min(buffer.len() as u64)).expect("chunk size");
        file.read_exact(&mut buffer[..count])
            .expect("fixture bytes");
        hash.update(&buffer[..count]);
    }
    assert_eq!(file.read(&mut buffer).expect("end of fixture"), 0);
    Digest256::from_bytes(hash.finish().as_ref().try_into().expect("SHA-256"))
}

fn check(
    shape: fixture::Shape,
    mode: IntegrationMode,
    connector: String,
    versions: [&str; 2],
    commands: Option<Value>,
) {
    let root = tempfile::tempdir().expect("test directory");
    let mut table: Value = serde_json::from_str(&connector).expect("fixture table");
    assert!(table.get("terminal_commands").is_none());
    if let Some(entries) = &commands {
        table["terminal_commands"] = entries.clone();
    }
    let mut source = fixture::package_with_connector(
        root.path(),
        Path::new(fixture::FORWARDER),
        &shape,
        table.to_string(),
    )
    .expect("test package");
    let connector_path = source.package_dir.join("connector.json");
    let written: Value =
        serde_json::from_slice(&std::fs::read(&connector_path).expect("package table"))
            .expect("table JSON");
    assert_eq!(written.get("terminal_commands"), commands.as_ref());
    let connector_digest = digest(&connector_path);
    let manifest = source
        .package_dir
        .join(kr_plugin_sdk::package::MANIFEST_FILE);
    assert_eq!(digest(&manifest), source.package_digest);

    let images = [
        env!("CARGO_BIN_EXE_agent-stand-in"),
        env!("CARGO_BIN_EXE_agent-stand-in-newer"),
    ];
    for (image, version) in images.into_iter().zip(versions) {
        source.qualified.push(QualifiedExecutable {
            digest: digest(Path::new(image)),
            version: version.to_owned(),
        });
    }
    assert_ne!(source.qualified[0].digest, source.qualified[1].digest);

    let session_id = SessionId::new(kr_ipc::new_uuid());
    let broker = Broker::open(None, session_id, JournalHealth::shared()).expect("broker");
    let sources = ConnectorSources::new();
    let admissions = Admissions::new();
    let frame = testing::admit(
        &admissions,
        &sources,
        &broker,
        vec![testing::admitted(&source)],
        1,
    );
    for (index, image) in images.into_iter().enumerate() {
        let build = &source.qualified[index];
        let program = root.path().join(index.to_string()).join(shape.executable);
        std::fs::create_dir(program.parent().expect("program directory")).expect("directory");
        std::fs::copy(image, &program).expect("local stand-in");
        let subject = AgentSubject {
            session_id,
            application_instance_id: ApplicationInstanceId::new(kr_ipc::new_uuid()),
        };
        let instance = subject.application_instance_id;
        let id = BrokerBindingId::new(kr_ipc::new_uuid());
        broker
            .register_instance(instance, mode, None, None)
            .expect("instance");
        let executable = MatchedExecutable {
            path: program.to_str().expect("program path").to_owned(),
            digest: digest(&program),
        };
        assert_eq!(executable.digest, build.digest);
        let failures = broker
            .bind(
                id,
                instance,
                source.package_digest,
                frame,
                executable,
                kr_ipc::now_ms(),
            )
            .expect("binding");
        assert!(failures.is_empty(), "{failures:?}");
        let binding = broker.binding_state(instance).expect("binding state");
        assert_eq!(binding.mode, mode);
        let unchanged = || {
            let record = broker.binding_record(id).expect("binding still present");
            assert_eq!(record.binding_id, id);
            assert_eq!(record.frame, Some(frame));
            assert_eq!(
                record.plugin_id.to_string(),
                format!("kalareach/{}", shape.plugin_name)
            );
            assert!(!record.ending && !record.revoked);
            assert_eq!(record.application_instance_id, instance);
            assert_eq!(record.package_digest, source.package_digest);
            assert_eq!(record.connector_digest, Some(connector_digest));
            let bound = record.executable.expect("bound image");
            assert_eq!(Path::new(&bound.path), program);
            assert_eq!(bound.digest, build.digest);
            assert_eq!(bound.version.as_ref(), Some(&build.version));
            assert_eq!(digest(&program), build.digest);
            assert_eq!(digest(&manifest), source.package_digest);
            assert_eq!(digest(&connector_path), connector_digest);
            assert_eq!(broker.binding_state(instance).expect("binding"), binding);
            assert!(
                broker
                    .client_requests()
                    .expect("client request ledger")
                    .is_empty()
            );
            let legacy = broker
                .agent_commands(&AgentCommandsParams { subject })
                .expect("legacy read");
            assert_eq!(legacy.binding, binding);
            assert!(legacy.commands.is_empty());
        };
        unchanged();
        let answer = broker
            .agent_terminal_commands(&AgentTerminalCommandsParams { subject })
            .expect("terminal commands");
        assert_eq!(answer.binding, binding);
        match (&commands, index) {
            (Some(expected), 0) => {
                assert_eq!(answer.state, AgentTerminalCommandsState::Listed);
                assert!(!answer.commands.is_empty());
                assert_eq!(&json!(answer.commands), expected);
            }
            (Some(_), _) => {
                assert_eq!(answer.state, AgentTerminalCommandsState::BuildNotQualified);
                assert!(answer.commands.is_empty());
            }
            (None, _) => {
                assert_eq!(answer.state, AgentTerminalCommandsState::NoneDeclared);
                assert!(answer.commands.is_empty());
            }
        }
        unchanged();
        if commands.is_some() && index == 0 {
            broker.image_refused(instance, "stand-in identity no longer confirmed");
            let held = broker
                .agent_terminal_commands(&AgentTerminalCommandsParams { subject })
                .expect("held read");
            assert_eq!(held.state, AgentTerminalCommandsState::BuildNotQualified);
            assert!(held.commands.is_empty());
            assert_eq!(held.binding.binding_revision, binding.binding_revision);
            assert!(
                broker
                    .client_requests()
                    .expect("client request ledger")
                    .is_empty()
            );
        }
    }
}

#[test]
fn gateway_commands_follow_the_bound_codex_table() {
    for commands in [
        None,
        Some(json!([
            {"name": "status", "summary": "Show the test status."},
            {"name": "help", "summary": "Show gateway shortcuts."}
        ])),
    ] {
        check(
            fixture::Shape::codex_backend(),
            IntegrationMode::Gateway,
            fixture::gateway_connector_json_for("kalareach/codex", true),
            [fixture::GATEWAY_QUALIFIED_VERSION, "0.156.1"],
            commands,
        );
    }
}

#[test]
fn bridge_commands_follow_the_bound_claude_code_table() {
    for commands in [
        None,
        Some(json!([
            {"name": "help", "summary": "Show bridge shortcuts."},
            {"name": "compact", "summary": "Shorten the test transcript."}
        ])),
    ] {
        check(
            fixture::Shape::claude_code(),
            IntegrationMode::NativeBridge,
            fixture::connector_json(),
            [fixture::QUALIFIED_VERSION, "2.1.281"],
            commands,
        );
    }
}
