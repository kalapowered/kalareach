//! The Codex package the plugins repository publishes, read by the worker as an installation hands
//! it over.
//!
//! The package under `fixtures/plugins/released/kalareach/codex/0.3.0/` is a byte copy of every file
//! of that release. These cases read it through the package check the host runs, pin its identity,
//! and show what the worker makes of it: a table the gateway interprets, a reading that names the
//! thread, the turn and the cleared request, the four decisions the package's answer action
//! labels, and a rich table that lists exactly the operations the package declares.
//!
//! The package the host ships is a later release, read from `bundled-plugins/` itself: the last
//! case shows that the index shipped with it lists the build its table is qualified for, and what
//! the table compiler does with that build's digest and with others.
//!
//! Not claimed: Windows, where no gateway runs.

#![cfg(unix)]

use std::path::{Path, PathBuf};

use kr_plugin_sdk::capability::PluginCapability;
use kr_plugin_sdk::catalogue::CatalogueIndex;
use kr_plugin_sdk::matching::{Architecture, OperatingSystem};
use kr_plugin_sdk::validate::validate_package_directory;
use kr_protocol::gateway::RichOperation;
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::Digest256;
use kr_worker::broker::connectors::{
    ConnectorSource, InstalledConnector, QualifiedExecutable, fixture,
};

/// The directory of the copied package.
fn package_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/plugins/released/kalareach/codex/0.3.0")
}

fn digest_of(path: &Path) -> Digest256 {
    Digest256::from_bytes(kr_cbor::sha256(
        &std::fs::read(path).unwrap_or_else(|error| panic!("{}: {error}", path.display())),
    ))
}

/// The digest the build record names for the executable the tables are compiled for.
fn executable() -> Digest256 {
    Digest256::from_bytes([3; 32])
}

/// What an installation hands the worker for the package: every capability it asks for, and the
/// build a signed record names.
fn source() -> ConnectorSource {
    ConnectorSource {
        package_digest: digest_of(&package_dir().join("plugin.json")),
        package_dir: package_dir(),
        bridge: None,
        granted: [
            PluginCapability::MetadataMatch,
            PluginCapability::DeclarativePresentation,
            PluginCapability::BrokerSemanticEvents,
            PluginCapability::UpstreamAction,
            PluginCapability::CommandIntegrationLaunch,
            PluginCapability::ApprovalDecode,
            PluginCapability::ApprovalRespond,
        ]
        .into_iter()
        .collect(),
        qualified: vec![QualifiedExecutable {
            digest: executable(),
            version: fixture::GATEWAY_QUALIFIED_VERSION.to_owned(),
        }],
    }
}

/// The package is the one the plugins repository publishes: its manifest has the identity this
/// suite pins, and every other file is the bytes the manifest names, which the package check
/// refuses a copy of otherwise. Where the plugins repository is checked out (`KR_PLUGINS_CHECKOUT`,
/// or beside this checkout), each file is also compared with the repository's.
#[test]
fn the_copy_is_the_package_the_plugins_repository_publishes() {
    let hash: String = kr_cbor::sha256(&std::fs::read(package_dir().join("plugin.json")).unwrap())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert_eq!(
        hash, "5e252bd9f93856fd03c5ff4d3a2a4359dd1f4a1d663ab9d0b18479441dc0cd4b",
        "the package hash an owner confirms at installation"
    );
    let checked = validate_package_directory(&package_dir());
    assert!(
        checked.report.is_valid(),
        "the package check refuses the copy: {:?}",
        checked.report.findings
    );
    // Where the plugins repository is checked out: `KR_PLUGINS_CHECKOUT` names it, and a checkout
    // beside this one is found without it.
    let checkouts: Vec<PathBuf> = std::env::var_os("KR_PLUGINS_CHECKOUT")
        .map(PathBuf::from)
        .into_iter()
        .chain(std::iter::once(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../kalareach-plugins"),
        ))
        .collect();
    for checkout in checkouts {
        let repository = checkout.join("plugins/kalareach/codex");
        if !repository.join("plugin.json").is_file() {
            continue;
        }
        // The checkout may be at another release; only a checkout of this one is compared. The
        // manifest names every other file by digest, so a difference here means a checkout whose
        // files do not match its own manifest.
        let same_release = std::fs::read(repository.join("plugin.json"))
            .is_ok_and(|bytes| bytes == std::fs::read(package_dir().join("plugin.json")).unwrap());
        if !same_release {
            continue;
        }
        for file in [
            "plugin.json",
            "connector.json",
            "presentation.json",
            "README.md",
            "fixtures/conformance.json",
            "fixtures/frames.json",
        ] {
            assert_eq!(
                std::fs::read(repository.join(file)).expect("the repository's file"),
                std::fs::read(package_dir().join(file)).expect("the copy's file"),
                "{file} differs from the plugins repository's"
            );
        }
    }
}

/// KR-REQ-11.30, KR-REQ-11.33 and KR-REQ-12.12: the worker compiles the released table, and what
/// it compiles is what the package declares.
#[test]
fn the_released_table_compiles_to_what_the_package_declares() {
    let connector = InstalledConnector::read(source()).expect("the worker reads the package");
    let tables = connector
        .native_tables(&executable())
        .expect("the table compiles for the executable a record names");

    // Every stable method of the pinned schema is classified, so no frame of a session suspends
    // rich mutations for being unlisted.
    assert!(
        tables.table.entries.len() >= 195,
        "{} methods are classified",
        tables.table.entries.len()
    );

    // The two approvals the package answers are answered in the member the table names, and
    // nothing else is.
    let answered: Vec<&str> = tables
        .table
        .entries
        .iter()
        .filter(|entry| entry.approval_option_field.is_present())
        .map(|entry| entry.method.as_str())
        .collect();
    assert_eq!(
        answered,
        [
            "item/commandExecution/requestApproval",
            "item/fileChange/requestApproval"
        ]
    );
    let answers = tables
        .reading
        .answers
        .as_ref()
        .expect("a decision response");
    assert_eq!(answers.result_member, "decision");
    assert_eq!(
        answers
            .offered
            .iter()
            .map(|decision| (decision.option_id.as_str(), decision.label.as_str()))
            .collect::<Vec<_>>(),
        [
            ("accept", "Allow once"),
            ("accept-for-session", "Allow for the session"),
            ("decline", "Decline"),
            ("decline-and-stop", "Decline and stop"),
        ]
    );
    assert_eq!(
        answers.values.get("accept-for-session").map(String::as_str),
        Some("acceptForSession"),
        "each decision is the value Codex reads"
    );
    assert_eq!(
        answers.values.get("decline-and-stop").map(String::as_str),
        Some("cancel")
    );

    // The places the stream names the thread, the turn and the cleared request.
    let reading = &tables.reading;
    let selecting: Vec<&str> = reading
        .selections
        .keys()
        .map(|method| method.as_str())
        .collect();
    assert_eq!(selecting, ["thread/fork", "thread/resume", "thread/start"]);
    let leaving: Vec<&str> = reading
        .leaves
        .keys()
        .map(|method| method.as_str())
        .collect();
    assert_eq!(
        leaving,
        [
            "thread/archived",
            "thread/closed",
            "thread/deleted",
            "thread/unsubscribe"
        ]
    );
    assert!(reading.turn_started.is_some() && reading.turn_ended.is_some());
    assert!(reading.request_resolved.is_some());

    // The rich table lists prompt, steer and cancel, and no queue.
    let operations: Vec<RichOperation> = tables
        .rich
        .entries
        .iter()
        .filter_map(|entry| entry.operation.as_ref().copied())
        .collect();
    assert_eq!(operations.len(), 3, "{operations:?}");
    // Each is a mutation, and needs the right of its own: a prompt or a steer the right to
    // prompt, a cancellation the right to cancel.
    for entry in &tables.rich.entries {
        assert_eq!(
            entry.class,
            kr_protocol::gateway::NativeMethodClass::Mutation
        );
        let wanted = match entry.operation.as_ref().copied() {
            Some(RichOperation::PromptSubmit | RichOperation::TurnSteer) => {
                ActionRight::AgentPrompt
            }
            Some(RichOperation::TurnCancel) => ActionRight::AgentCancel,
            other => panic!("the table declares {other:?}"),
        };
        assert_eq!(entry.required_right, wanted, "{}", entry.method);
    }
    for wanted in [
        RichOperation::PromptSubmit,
        RichOperation::TurnSteer,
        RichOperation::TurnCancel,
    ] {
        assert!(operations.contains(&wanted), "{wanted} is declared");
    }
    assert!(!operations.contains(&RichOperation::PromptQueue));
    assert_eq!(
        reading.operations[&RichOperation::TurnCancel]
            .method
            .as_str(),
        "turn/interrupt"
    );
}

/// The bytes of the catalogue this repository ships, which the host compiles in.
fn bundle() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../bundled-plugins")
}

/// KR-REQ-11.30, KR-REQ-11.33 and KR-REQ-12.12: the Codex package the host ships serves the gateway
/// for the one build its shipped index lists, and for no other executable.
///
/// Everything is read from `bundled-plugins/`: the index that lists the build, the package it lists
/// the build for, and the table that package declares. The index lists one Codex build, for macOS on
/// arm64 and for no other system or architecture. The package declares the application server the
/// gateway serves the terminal through, and its table's qualified range admits that build's version.
/// The table compiler then takes the build's digest, and refuses a digest that no listed build has,
/// the digest of an interpreter's script (the launcher npm puts on the path, which the worker never
/// reads an identity for), and the listed digest under a version the range does not admit.
#[test]
fn the_shipped_codex_package_serves_the_gateway_for_the_build_its_index_lists_and_no_other() {
    let bundle = bundle();
    let index: CatalogueIndex = serde_json::from_slice(
        &std::fs::read(bundle.join("targets/index.json")).expect("the shipped index"),
    )
    .expect("an index");
    let entries: Vec<_> = index
        .entries
        .iter()
        .filter(|entry| entry.plugin_id.as_str() == "kalareach/codex")
        .collect();
    assert_eq!(entries.len(), 1, "one release of the Codex package ships");
    let entry = entries[0];

    // One build is listed, and it is the one this system and architecture finds: no other system
    // or architecture has a build to be served.
    assert_eq!(entry.builds.len(), 1, "builds listed: {:?}", entry.builds);
    for (os, architecture) in [
        (OperatingSystem::Linux, Architecture::X86_64),
        (OperatingSystem::Linux, Architecture::Aarch64),
        (OperatingSystem::MacOs, Architecture::X86_64),
        (OperatingSystem::Windows, Architecture::X86_64),
        (OperatingSystem::Windows, Architecture::Aarch64),
    ] {
        assert_eq!(
            entry.builds_for(os, architecture).count(),
            0,
            "a build is listed for {os:?} on {architecture:?}"
        );
    }
    let listed: Vec<_> = entry
        .builds_for(OperatingSystem::MacOs, Architecture::Aarch64)
        .collect();
    assert_eq!(listed.len(), 1, "builds listed for macOS on arm64");
    let build = listed[0];
    assert_eq!(build.application.as_str(), "codex");
    let digest = Digest256::from_bytes(*build.executable_digest.as_bytes());
    let version = build.version.to_string();

    // The package is the one the index lists: the directory its version names holds the manifest
    // whose digest the index records, and the package check accepts it.
    let directory = bundle
        .join("targets/packages/kalareach/codex")
        .join(entry.version.to_string());
    let package_digest = digest_of(&directory.join("plugin.json"));
    assert_eq!(
        package_digest,
        Digest256::from_bytes(*entry.manifest_digest.as_bytes()),
        "the package in the bundle is the one the index names"
    );
    let checked = validate_package_directory(&directory);
    assert!(
        checked.report.is_valid(),
        "the package check refuses the shipped package: {:?}",
        checked.report.findings
    );

    // What an installation hands the worker for it: every capability it asks for, and the builds
    // the signed index lists for this system and architecture.
    let source = |qualified: Vec<QualifiedExecutable>| ConnectorSource {
        package_digest,
        package_dir: directory.clone(),
        bridge: None,
        granted: entry
            .capabilities
            .iter()
            .map(|request| request.capability)
            .collect(),
        qualified,
    };
    let connector = InstalledConnector::read(source(vec![QualifiedExecutable {
        digest,
        version: version.clone(),
    }]))
    .expect("the worker reads the shipped package");

    // The package declares the server the gateway serves the terminal through and a tested
    // volatile forwarding mode, and its table's range admits the listed build's version.
    let declared = connector
        .manifest()
        .command_integration
        .as_ref()
        .expect("the package declares a command integration");
    assert_eq!(declared.command, "codex");
    let backend = declared
        .backend
        .as_ref()
        .expect("the integration declares a backend");
    assert_eq!(backend.arguments, ["app-server", "--listen", "stdio://"]);
    assert!(
        connector.volatile_forwarding_refusal().is_none(),
        "the table declares a tested volatile forwarding mode"
    );
    let range = &connector.table().protocol.qualified_range;
    assert!(
        range.admits(&build.version),
        "the table's qualified range {range:?} admits {version}"
    );
    assert_eq!(connector.qualified_version(&digest), Some(version.as_str()));

    // The listed digest is served.
    let tables = match connector.native_tables(&digest) {
        Ok(tables) => tables,
        Err(refusal) => panic!(
            "the table is not compiled for the listed build: {}",
            refusal.detail
        ),
    };
    assert!(
        tables.table.entries.len() >= 195,
        "{} methods are classified",
        tables.table.entries.len()
    );

    // A digest that no listed build has runs as typed.
    let other = Digest256::from_bytes([3; 32]);
    assert_ne!(other, digest);
    let refused = match connector.native_tables(&other) {
        Err(refusal) => refusal,
        Ok(_) => panic!("a table is compiled for a digest no listed build has"),
    };
    assert!(
        refused
            .detail
            .contains("no signed qualification record names the executable running"),
        "{}",
        refused.detail
    );

    // So does the launcher npm puts on the path: a script, whose own bytes no listed build names.
    let scratch = tempfile::tempdir().expect("a folder");
    let launcher = scratch.path().join("codex");
    std::fs::write(
        &launcher,
        b"#!/usr/bin/env node\nrequire('./vendor/codex');\n",
    )
    .expect("a launcher script");
    let launcher_digest = digest_of(&launcher);
    assert_ne!(launcher_digest, digest);
    let refused = match connector.native_tables(&launcher_digest) {
        Err(refusal) => refusal,
        Ok(_) => panic!("a table is compiled for the digest of a script"),
    };
    assert!(
        refused
            .detail
            .contains("no signed qualification record names the executable running"),
        "{}",
        refused.detail
    );

    // The listed digest under a version the table's range excludes is refused too: the table is
    // qualified for the listed version alone.
    let newer = InstalledConnector::read(source(vec![QualifiedExecutable {
        digest,
        version: "0.156.1".to_owned(),
    }]))
    .expect("the worker reads the shipped package");
    let refused = match newer.native_tables(&digest) {
        Err(refusal) => refusal,
        Ok(_) => panic!("a table is compiled for a version its range excludes"),
    };
    assert!(
        refused.detail.contains("not qualified for version 0.156.1"),
        "{}",
        refused.detail
    );
}
