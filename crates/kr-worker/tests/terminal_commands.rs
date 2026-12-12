//! The terminal commands of a bound agent: the list a package declares, and who gets it.
//!
//! A package declares the commands that its agent takes at its own terminal in its connector
//! table. The broker derives the list at each read from the instance's current binding, and only
//! where the agent's installed build is one the package is qualified for: a signed build record
//! names the executable's digest, and the version it gives is inside the table's qualified range.
//! The standing read, `agent.commands`, keeps no writer and stays empty. These cases bind a real
//! package to a real instance and read both.

use std::path::Path;

use kr_plugin_sdk::terminal_commands::TerminalCommand;
use kr_protocol::admission::{AdmittedPackage, FrameId};
use kr_protocol::agent::{
    AgentCommandsParams, AgentSubject, AgentTerminalCommand, AgentTerminalCommandsParams,
    AgentTerminalCommandsResult, AgentTerminalCommandsState,
};
use kr_protocol::broker::IntegrationMode;
use kr_protocol::ids::{ApplicationInstanceId, BrokerBindingId, SessionId};
use kr_protocol::scalars::{Digest256, Uuid};
use kr_worker::broker::Broker;
use kr_worker::broker::binder::MatchedExecutable;
use kr_worker::broker::catalogue::Admissions;
use kr_worker::broker::catalogue::testing::{self, Snapshot};
use kr_worker::broker::connectors::{
    ConnectorSource, ConnectorSources, QualifiedExecutable, fixture, qualified_build,
};
use serde_json::{Value, json};

mod common;

fn session() -> SessionId {
    SessionId::new(Uuid::from_bytes([1; 16]))
}

fn instance(number: u8) -> ApplicationInstanceId {
    ApplicationInstanceId::new(Uuid::from_bytes([number; 16]))
}

fn binding(number: u8) -> BrokerBindingId {
    BrokerBindingId::new(Uuid::from_bytes([100 + number; 16]))
}

fn subject(number: u8) -> AgentSubject {
    AgentSubject {
        session_id: session(),
        application_instance_id: instance(number),
    }
}

/// The program the package recognises, at the build its signed record names.
fn qualified_program() -> MatchedExecutable {
    MatchedExecutable {
        path: "/usr/local/bin/claude".to_owned(),
        digest: Digest256::from_bytes(fixture::QUALIFIED_DIGEST),
    }
}

/// A build of the same program that the package's table is not qualified for.
fn newer_program() -> MatchedExecutable {
    MatchedExecutable {
        path: "/usr/local/bin/claude".to_owned(),
        digest: Digest256::from_bytes([0x7b; 32]),
    }
}

/// A build that no signed record names.
fn unknown_program() -> MatchedExecutable {
    MatchedExecutable {
        path: "/usr/local/bin/claude".to_owned(),
        digest: Digest256::from_bytes([0x5a; 32]),
    }
}

/// The signed records of the package: the qualified build, and a newer one.
fn builds() -> Vec<QualifiedExecutable> {
    vec![
        QualifiedExecutable {
            digest: Digest256::from_bytes(fixture::QUALIFIED_DIGEST),
            version: fixture::QUALIFIED_VERSION.to_owned(),
        },
        QualifiedExecutable {
            digest: Digest256::from_bytes([0x7b; 32]),
            version: "99.0.0".to_owned(),
        },
    ]
}

/// The list the package declares.
fn declared() -> Value {
    json!([
        { "name": "help", "summary": "Shows the shortcuts the agent takes." },
        { "name": "compact", "summary": "Shortens the conversation so far." },
    ])
}

/// The entries of [`declared`], as the read gives them.
fn entries() -> Vec<AgentTerminalCommand> {
    vec![
        AgentTerminalCommand {
            name: "help".to_owned(),
            summary: "Shows the shortcuts the agent takes.".to_owned(),
        },
        AgentTerminalCommand {
            name: "compact".to_owned(),
            summary: "Shortens the conversation so far.".to_owned(),
        },
    ]
}

/// A worker's broker on a session's store, and the admissions and connector sources it holds.
struct Worker {
    broker: Broker,
    _store: common::SharedStore,
    packages: tempfile::TempDir,
    admissions: Admissions,
    sources: ConnectorSources,
}

impl Worker {
    fn open() -> Self {
        let store = common::SharedStore::open();
        let broker =
            Broker::open(Some(&store.path), session(), store.health()).expect("the broker opens");
        Self {
            broker,
            _store: store,
            packages: tempfile::tempdir().expect("a directory on the internal disk"),
            admissions: Admissions::new(),
            sources: ConnectorSources::new(),
        }
    }

    /// Claude Code's package, with `commands` as its table's `terminal_commands` member where it
    /// has any, and the signed records [`builds`] names.
    fn package(&self, commands: Option<Value>) -> ConnectorSource {
        let mut table: Value =
            serde_json::from_str(&fixture::connector_json()).expect("the table decodes");
        if let Some(commands) = commands {
            table["terminal_commands"] = commands;
        }
        let mut source = fixture::package_with_connector(
            self.packages.path(),
            Path::new(fixture::FORWARDER),
            &fixture::Shape::claude_code(),
            serde_json::to_string_pretty(&table).expect("the table encodes"),
        )
        .expect("the package is written");
        source.qualified = builds();
        source
    }

    fn admit(&self, source: &ConnectorSource) -> FrameId {
        let packages: Vec<AdmittedPackage> = vec![testing::admitted(source)];
        testing::hand_over(
            &self.admissions,
            &self.sources,
            &self.broker,
            Snapshot::admitting(1, packages),
        )
    }

    fn register(&self, number: u8) {
        self.broker
            .register_instance(instance(number), IntegrationMode::NativeBridge, None, None)
            .expect("the instance is registered");
    }

    /// Admits `source`, and binds each of `programs` to an instance of its own, numbered from 2.
    fn bind(&self, source: &ConnectorSource, programs: Vec<MatchedExecutable>) {
        let frame = self.admit(source);
        for (offset, program) in programs.into_iter().enumerate() {
            let number = 2 + u8::try_from(offset).expect("a few programs");
            self.register(number);
            self.broker
                .bind(
                    binding(number),
                    instance(number),
                    source.package_digest,
                    frame,
                    program,
                    kr_ipc::now_ms(),
                )
                .expect("the program is bound");
        }
    }

    /// The new read for the instance numbered `number`.
    fn terminal_commands(&self, number: u8) -> AgentTerminalCommandsResult {
        self.broker
            .agent_terminal_commands(
                &AgentTerminalCommandsParams {
                    subject: subject(number),
                },
                &self.sources,
            )
            .expect("the read is answered")
    }

    /// What the standing read gives for the instance numbered `number`.
    fn standing_commands(&self, number: u8) -> usize {
        self.broker
            .agent_commands(&AgentCommandsParams {
                subject: subject(number),
            })
            .expect("the standing read is answered")
            .commands
            .len()
    }
}

/// A build the package is qualified for gets the list, in the order the package declares it, and
/// the standing read stays empty.
#[test]
fn a_qualified_build_gets_the_list() {
    let worker = Worker::open();
    let source = worker.package(Some(declared()));
    worker.bind(&source, vec![qualified_program()]);
    let answer = worker.terminal_commands(2);
    assert_eq!(answer.state, AgentTerminalCommandsState::Listed);
    assert_eq!(answer.commands, entries());
    assert_eq!(
        worker.standing_commands(2),
        0,
        "the standing read has no writer"
    );
}

/// A build outside the package's qualified range gets no list and the state that says so, and the
/// standing read stays empty.
#[test]
fn a_build_outside_the_range_gets_none_and_the_reason() {
    let worker = Worker::open();
    let source = worker.package(Some(declared()));
    worker.bind(&source, vec![newer_program()]);
    let answer = worker.terminal_commands(2);
    assert_eq!(answer.state, AgentTerminalCommandsState::BuildNotQualified);
    assert!(answer.commands.is_empty(), "no list for a newer build");
    assert_eq!(worker.standing_commands(2), 0);
}

/// A build that no signed record names has no version, gets no list, and is told the same state.
#[test]
fn an_unknown_digest_gets_none() {
    let worker = Worker::open();
    let source = worker.package(Some(declared()));
    worker.bind(&source, vec![unknown_program()]);
    let answer = worker.terminal_commands(2);
    assert_eq!(answer.state, AgentTerminalCommandsState::BuildNotQualified);
    assert!(answer.commands.is_empty(), "no list for an unknown build");
    assert_eq!(worker.standing_commands(2), 0);
}

/// A package whose table does not state the member declares none, for a qualified build and for
/// one that is not, and the read says so rather than that the build is not qualified.
#[test]
fn a_table_without_the_member_declares_none() {
    let worker = Worker::open();
    let source = worker.package(None);
    worker.bind(&source, vec![qualified_program(), newer_program()]);
    for number in [2, 3] {
        let answer = worker.terminal_commands(number);
        assert_eq!(
            answer.state,
            AgentTerminalCommandsState::NoneDeclared,
            "instance {number}"
        );
        assert!(answer.commands.is_empty());
        assert_eq!(worker.standing_commands(number), 0);
    }
}

/// An instance with no package bound has declared nothing, and an instance the worker does not
/// serve is refused as the standing read refuses it.
#[test]
fn an_instance_with_no_package_bound_declares_none() {
    let worker = Worker::open();
    worker.register(2);
    let answer = worker.terminal_commands(2);
    assert_eq!(answer.state, AgentTerminalCommandsState::NoneDeclared);
    assert!(answer.commands.is_empty());
    assert_eq!(worker.standing_commands(2), 0);

    let params = AgentTerminalCommandsParams {
        subject: subject(9),
    };
    let refused = worker
        .broker
        .agent_terminal_commands(&params, &worker.sources)
        .expect_err("no such instance");
    let standing = worker
        .broker
        .agent_commands(&AgentCommandsParams {
            subject: subject(9),
        })
        .expect_err("no such instance");
    assert_eq!(
        std::mem::discriminant(&refused),
        std::mem::discriminant(&standing),
        "{refused:?} and {standing:?}"
    );
}

/// The one function that decides whether a table is qualified for a build says each of the three
/// things, in the words the two places that make the test have always used.
#[test]
fn the_one_test_of_a_qualified_build_says_each_of_its_three_answers() {
    let worker = Worker::open();
    let source = worker.package(Some(declared()));
    worker.bind(&source, vec![qualified_program()]);
    let connector = worker
        .sources
        .for_command(fixture::COMMAND)
        .expect("the admitted connector");
    let table = connector.table();
    assert_eq!(
        qualified_build(table, Some(fixture::QUALIFIED_VERSION)).expect("qualified"),
        fixture::QUALIFIED_VERSION
    );
    let unknown = qualified_build(table, None).expect_err("no record names the build");
    assert!(
        unknown
            .to_string()
            .contains("no signed qualification record names the executable running"),
        "{unknown}"
    );
    let outside = qualified_build(table, Some("99.0.0")).expect_err("outside the range");
    assert_eq!(
        outside.to_string(),
        format!(
            "the connector's table is not qualified for version 99.0.0 of {}",
            table.protocol.name
        )
    );
    // The command the package declares are the ones the format checks.
    let declared: Vec<TerminalCommand> = table.terminal_commands.clone().expect("declared");
    assert_eq!(declared.len(), 2);
}

/// One document for each of the three states, made by the worker's own function and read back by
/// the protocol's own reader. Where `KR_TERMINAL_COMMANDS_FIXTURE` names a file, the three are
/// written there as one JSON object, which the page's reader of the result is fed.
#[test]
fn the_worker_makes_a_document_for_each_state_and_writes_them_for_the_page() {
    let worker = Worker::open();
    let source = worker.package(Some(declared()));
    worker.bind(&source, vec![qualified_program(), newer_program()]);
    worker.register(4);

    let listed = worker.terminal_commands(2);
    let not_qualified = worker.terminal_commands(3);
    let none_declared = worker.terminal_commands(4);
    assert_eq!(listed.state, AgentTerminalCommandsState::Listed);
    assert_eq!(listed.commands, entries());
    assert_eq!(
        not_qualified.state,
        AgentTerminalCommandsState::BuildNotQualified
    );
    assert!(not_qualified.commands.is_empty());
    assert_eq!(
        none_declared.state,
        AgentTerminalCommandsState::NoneDeclared
    );
    assert!(none_declared.commands.is_empty());

    let documents = json!({
        "listed": serde_json::to_value(&listed).expect("the document serialises"),
        "build_not_qualified": serde_json::to_value(&not_qualified).expect("the document serialises"),
        "none_declared": serde_json::to_value(&none_declared).expect("the document serialises"),
    });
    for (name, made) in [
        ("listed", &listed),
        ("build_not_qualified", &not_qualified),
        ("none_declared", &none_declared),
    ] {
        let read: AgentTerminalCommandsResult =
            serde_json::from_value(documents[name].clone()).expect("the reader reads it");
        assert_eq!(&read, made, "{name}");
        assert_eq!(documents[name]["state"], json!(name));
    }
    if let Some(file) = std::env::var_os("KR_TERMINAL_COMMANDS_FIXTURE") {
        std::fs::write(
            file,
            serde_json::to_string_pretty(&documents).expect("the documents serialise"),
        )
        .expect("the fixture is written");
    }
}
