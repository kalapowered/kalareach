//! The Codex package the plugins repository publishes, read by the worker as an installation hands
//! it over.
//!
//! The package under `fixtures/plugins/released/kalareach/codex/0.3.0/` is a byte copy of every file
//! of that release. These cases read it through the package check the host runs, pin its identity,
//! and show what the worker makes of it: a table the gateway interprets, a reading that names the
//! thread, the turn and the cleared request, the four decisions the package's answer action
//! labels, and a rich table that lists exactly the operations the package declares.
//!
//! The package the host ships is a later release, read from `bundled-plugins/` itself. One case
//! shows that the index shipped with it lists the build its table is qualified for, and what the
//! table compiler does with that build's digest and with others. Three more read what that package
//! declares, after the checks that their helper `shipped` makes and names: the operations of its
//! rich table, its answer and the places its stream names, and its manifest.
//!
//! Not claimed: Windows, where no gateway runs.

#![cfg(unix)]

use std::path::{Path, PathBuf};

use kr_plugin_sdk::capability::PluginCapability;
use kr_plugin_sdk::catalogue::{CatalogueIndex, IndexEntry};
use kr_plugin_sdk::connector::{FieldPath, FieldSegment};
use kr_plugin_sdk::effect::{ActionImplementation, EffectClass};
use kr_plugin_sdk::matching::{Architecture, DistributionMatch, MatchConfidence, OperatingSystem};
use kr_plugin_sdk::plugin::PayloadRole;
use kr_plugin_sdk::validate::validate_package_directory;
use kr_protocol::gateway::{NativeMethodClass, RichOperation};
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::Digest256;
use kr_worker::broker::connectors::{
    ConnectorSource, InstalledConnector, NativeTables, QualifiedExecutable, fixture,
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

/// KR-REQ-11.30, KR-REQ-11.33 and KR-REQ-12.12: the table of the Codex package the host ships
/// compiles for the one build its shipped index lists, and for no other digest or version tried
/// here.
///
/// Everything is read from `bundled-plugins/`: the index that lists the build, the package it lists
/// the build for, and the table that package declares. The index lists one Codex build, for macOS
/// on arm64 and for none of the five other systems and architectures tried. The package declares
/// the application server the gateway serves the terminal through, and its table's qualified range
/// admits that build's version. The table compiler then takes the build's digest and compiles the
/// table, and it refuses a digest that no listed build has, a second digest that no listed build
/// has (the bytes of an interpreter's script, which stands for the launcher npm puts on the path),
/// and the listed digest under a version the range does not admit.
///
/// What it does not show: it starts no gateway and runs no launch, it reads no executable (the
/// connector source is built here, by hand, from the builds the index lists for macOS on arm64),
/// and it does not reach the doctor's `Gateway` answer. That a script is refused before it is
/// hashed belongs to the executable readers, shown by
/// `a_script_is_not_an_executable_this_host_holds` in the worker's `image` module.
///
/// KR-REQ-12.24: this shows the shipped Codex table alone: it compiles for the one listed build and
/// is refused for another digest and for a version outside its range. It says nothing of the other
/// seven shipped tables; the case in `bundled_agents.rs` whose name begins
/// `kr_req_12_24_the_gateway_compiles` shows each of those.
#[test]
fn the_shipped_codex_table_compiles_for_the_listed_build_and_refuses_other_digests_and_versions() {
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

    // One build is listed, and it is the one macOS on arm64 finds: none of the five other systems
    // and architectures tried has a build.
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

    // A source built here by hand, in the shape an installation hands the worker: every capability
    // the entry asks for, and the builds the index lists for macOS on arm64. The catalogue crate's
    // `an_admitted_package_carries_the_builds_named_for_this_hosts_platform` shows the builds that
    // an admission carries, not the whole hand-off.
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

    // The listed digest gets a compiled table.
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

    // A digest that no listed build has gets no table.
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

    // The digest of a launcher script, such as the one npm puts on the path, is one more digest no
    // listed build has. This shows no more than that: both readers refuse a script before they
    // hash it (`the_doctor_says_why_a_script_runs_as_typed` in the controller and
    // `a_script_is_not_an_executable_this_host_holds` in the worker).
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

/// The Codex package the host ships, read from `bundled-plugins/` through the worker's loader, and
/// its table compiled for the one build the shipped index lists for macOS on arm64.
///
/// The source the worker is handed is built here by hand from the index: every capability the
/// entry asks for, and that build. Every check that comes before what a case asserts runs here, so
/// a copy that fails one of them stops in this function and not in a case: the index names the
/// manifest by its digest; the index entry equals what the catalogue derives from the manifest and
/// its length (`IndexEntry::from_manifest`), except the builds, the qualification and the
/// revocation, which a manifest does not hold; the package check accepts the package; the worker
/// reads it; and its table compiles for the build. It does not run the catalogue's admission or
/// check the bundle's lock or signatures, so a copy that is consistent in all of the above and is
/// not what was published passes here.
struct Shipped {
    connector: InstalledConnector,
    tables: NativeTables,
}

fn shipped() -> Shipped {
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
    let listed: Vec<_> = entry
        .builds_for(OperatingSystem::MacOs, Architecture::Aarch64)
        .collect();
    assert_eq!(listed.len(), 1, "builds listed for macOS on arm64");
    let digest = Digest256::from_bytes(*listed[0].executable_digest.as_bytes());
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
    // The index entry is the one the manifest gives: the catalogue derives the payloads, the sizes,
    // the match rules and the rest of an entry from the manifest, except the builds, the
    // qualification and the revocation, which the manifest does not hold.
    let package = checked
        .package
        .expect("the package check reads the package");
    let manifest_length = std::fs::metadata(directory.join("plugin.json"))
        .expect("the manifest")
        .len();
    let mut derived =
        IndexEntry::from_manifest(&package.manifest, entry.manifest_digest, manifest_length);
    derived.qualification.clone_from(&entry.qualification);
    derived.builds.clone_from(&entry.builds);
    derived.revocation = entry.revocation.clone();
    assert_eq!(
        &derived, entry,
        "the index entry is not the one the manifest gives"
    );
    let connector = InstalledConnector::read(ConnectorSource {
        package_digest,
        package_dir: directory,
        bridge: None,
        granted: entry
            .capabilities
            .iter()
            .map(|request| request.capability)
            .collect(),
        qualified: vec![QualifiedExecutable {
            digest,
            version: listed[0].version.to_string(),
        }],
    })
    .expect("the worker reads the shipped package");
    let tables = connector.native_tables(&digest).unwrap_or_else(|refusal| {
        panic!(
            "the table is not compiled for the listed build: {}",
            refusal.detail
        )
    });
    Shipped { connector, tables }
}

/// The field path of the members named one after another, each a member of its own: a member whose
/// name holds a dot is not two members.
fn path(members: &[&str]) -> FieldPath {
    FieldPath {
        segments: members
            .iter()
            .map(|name| FieldSegment::Member {
                name: (*name).to_owned(),
            })
            .collect(),
    }
}

/// KR-REQ-12.12: the rich table of the Codex package the host ships is closed at a prompt, a steer
/// and a cancel, with no queue and no other operation, and its cancel is the upstream's
/// `turn/interrupt`; the case shows the table the worker compiles from the shipped bytes, not that
/// a request for another operation is refused. KR-REQ-12.08: each of the three operations is a
/// mutation, a prompt and a steer needing the right to prompt and a cancel the right to cancel;
/// the case shows the rights of the compiled table, not that a connection's capability map
/// follows them or what a live Codex does with the operations. It runs on Unix only, like the
/// file.
#[test]
fn the_shipped_table_declares_a_prompt_a_steer_and_a_cancel_and_no_queue() {
    let Shipped { tables, .. } = shipped();
    let operations: Vec<RichOperation> = tables
        .rich
        .entries
        .iter()
        .filter_map(|entry| entry.operation.as_ref().copied())
        .collect();
    // The queue is asserted before the count, so that a table that adds one fails for the queue.
    assert!(
        !operations.contains(&RichOperation::PromptQueue),
        "the table declares a queue: {operations:?}"
    );
    assert_eq!(operations.len(), 3, "{operations:?}");
    for wanted in [
        RichOperation::PromptSubmit,
        RichOperation::TurnSteer,
        RichOperation::TurnCancel,
    ] {
        assert!(operations.contains(&wanted), "{wanted} is declared");
    }
    for entry in &tables.rich.entries {
        assert_eq!(entry.class, NativeMethodClass::Mutation, "{}", entry.method);
        let wanted = match entry.operation.as_ref().copied() {
            Some(RichOperation::PromptSubmit | RichOperation::TurnSteer) => {
                ActionRight::AgentPrompt
            }
            Some(RichOperation::TurnCancel) => ActionRight::AgentCancel,
            other => panic!("the table declares {other:?}"),
        };
        assert_eq!(entry.required_right, wanted, "{}", entry.method);
    }
    for (operation, method) in [
        (RichOperation::PromptSubmit, "turn/start"),
        (RichOperation::TurnSteer, "turn/steer"),
        (RichOperation::TurnCancel, "turn/interrupt"),
    ] {
        assert_eq!(
            tables
                .reading
                .operations
                .get(&operation)
                .map(|template| template.method.as_str()),
            Some(method),
            "the method of {operation}"
        );
    }
}

/// KR-REQ-12.04: the shipped table names, member by member, where the stream names the thread in
/// the replies to `thread/start`, `thread/resume` and `thread/fork`, where it names the thread in
/// the four notices that a thread is unsubscribed, closed, archived or deleted, and the thread and
/// the turn that a turn starts and ends under; the case shows those places as the worker compiles
/// them, not that an observation is bound to them, and the place that names a resolved request,
/// which it also asserts, belongs to no key here. KR-REQ-11.21: the shipped table answers the two
/// approvals Codex asks for, in the answer's member `decision` that the table itself declares,
/// with the four decisions it offers and the value Codex reads for each, so the answer is shaped
/// by the declaration; the case shows the shape, not that a live Codex accepts it or that no
/// component takes part, which the manifest case shows for the package. It runs on Unix only,
/// like the file.
#[test]
fn the_shipped_table_shapes_the_answer_and_names_where_the_stream_names_the_thread_and_the_turn() {
    let Shipped { tables, .. } = shipped();

    let Some(answers) = tables.reading.answers.as_ref() else {
        panic!("the table declares no decision response");
    };
    assert_eq!(answers.result_member, "decision");
    // The decision response answers the two approvals Codex asks for, and the compiled table
    // names the member of each answer in the same two entries and in no other.
    let approvals = [
        "item/commandExecution/requestApproval",
        "item/fileChange/requestApproval",
    ];
    assert_eq!(
        answers
            .methods
            .iter()
            .map(|method| method.as_str())
            .collect::<Vec<_>>(),
        approvals
    );
    let answered: Vec<(&str, Option<&str>)> = tables
        .table
        .entries
        .iter()
        .filter(|entry| entry.approval_option_field.is_present())
        .map(|entry| {
            (
                entry.method.as_str(),
                entry.approval_option_field.as_ref().map(String::as_str),
            )
        })
        .collect();
    assert_eq!(
        answered,
        [
            (approvals[0], Some("decision")),
            (approvals[1], Some("decision"))
        ]
    );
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
    for (option, value) in [
        ("accept", "accept"),
        ("accept-for-session", "acceptForSession"),
        ("decline", "decline"),
        ("decline-and-stop", "cancel"),
    ] {
        assert_eq!(
            answers.values.get(option).map(String::as_str),
            Some(value),
            "the value Codex reads for {option}"
        );
    }

    // Each place is compared as the members it names, one by one: a path of one member whose name
    // holds a dot is not the path of two.
    let reading = &tables.reading;
    let started = path(&["result", "thread", "id"]);
    let selecting: Vec<(&str, FieldPath)> = reading
        .selections
        .iter()
        .map(|(method, places)| (method.as_str(), places.thread.clone()))
        .collect();
    assert_eq!(
        selecting,
        [
            ("thread/fork", started.clone()),
            ("thread/resume", started.clone()),
            ("thread/start", started),
        ]
    );
    let thread = path(&["params", "threadId"]);
    let leaving: Vec<(&str, FieldPath)> = reading
        .leaves
        .iter()
        .map(|(method, places)| (method.as_str(), places.clone()))
        .collect();
    assert_eq!(
        leaving,
        [
            ("thread/archived", thread.clone()),
            ("thread/closed", thread.clone()),
            ("thread/deleted", thread.clone()),
            ("thread/unsubscribe", thread.clone()),
        ]
    );
    let turn = path(&["params", "turn", "id"]);
    for (declared, method) in [
        (reading.turn_started.as_ref(), "turn/started"),
        (reading.turn_ended.as_ref(), "turn/completed"),
    ] {
        let Some(places) = declared else {
            panic!("the table declares no place for {method}");
        };
        assert_eq!(
            (places.method.as_str(), &places.thread, &places.turn),
            (method, &thread, &turn)
        );
    }
    let Some((resolved, request)) = reading.request_resolved.as_ref() else {
        panic!("the table declares no place for a resolved request");
    };
    assert_eq!(
        (resolved.as_str(), request),
        ("serverRequest/resolved", &path(&["params", "requestId"]))
    );
}

/// KR-REQ-12.05 and KR-REQ-02.10: the shipped manifest declares the words that launch the
/// server, `resume` and `fork`, and with them the saved conversation a launch names: the bare
/// word after a launching word, not an option, and none after any other word or after none; the
/// case shows the declaration and the production reading of it, not that a second launch against
/// the same conversation is refused. KR-REQ-11.01: the manifest declares, and the case checks, the
/// identifier, file stem, npm package and confidence of its two match rules, the command `codex`
/// and its launching words, and the identifier, effect and implementation form of its three
/// actions, and it declares no native bridge and no attachment; the case checks none of the launch
/// flags, the backend's arguments, the rules' path suffixes or version ranges, and shows no
/// installation, no binding and no control reaching the agent. KR-REQ-11.21: the manifest answers
/// approvals through a decision destination whose choice parameter `decision` carries the decision,
/// declares no component payload, and implements none of its three actions by a component (the
/// form of each is asserted); the case shows the package's declarations, not the route a live
/// approval takes. It runs on Unix only, like the file.
#[test]
fn the_shipped_manifest_declares_the_launching_words_three_actions_and_no_component() {
    let Shipped { connector, .. } = shipped();
    let manifest = connector.manifest();

    let rules: Vec<(&str, &str, Option<&str>, MatchConfidence)> = manifest
        .match_rules
        .iter()
        .map(|rule| {
            let package = match rule.distribution.as_ref() {
                Some(DistributionMatch::Npm { package }) => Some(package.as_str()),
                Some(other) => panic!("a rule names {other:?}"),
                None => None,
            };
            (
                rule.id.as_str(),
                rule.executable.file_stem.as_str(),
                package,
                rule.confidence,
            )
        })
        .collect();
    assert_eq!(
        rules,
        [
            (
                "codex-npm",
                "codex",
                Some("@openai/codex"),
                MatchConfidence::Exact
            ),
            ("codex-executable", "codex", None, MatchConfidence::Inferred),
        ]
    );

    let Some(integration) = manifest.command_integration.as_ref() else {
        panic!("the package declares no command integration");
    };
    assert_eq!(integration.command, "codex");
    let Some(backend) = integration.backend.as_ref() else {
        panic!("the integration declares no backend");
    };
    assert_eq!(backend.launching_words, ["resume", "fork"]);
    for (words, named) in [
        (["codex", "resume", "thread-9"].as_slice(), Some("thread-9")),
        (["codex", "fork", "thread-9"].as_slice(), Some("thread-9")),
        (["codex", "resume", "--last"].as_slice(), None),
        (["codex", "exec", "thread-9"].as_slice(), None),
        (["codex"].as_slice(), None),
    ] {
        let typed: Vec<String> = words.iter().map(|word| (*word).to_owned()).collect();
        assert_eq!(backend.saved_conversation(&typed), named, "{typed:?}");
    }

    let actions: Vec<(&str, EffectClass, &str)> = manifest
        .actions
        .iter()
        .map(|action| {
            (
                action.id.as_str(),
                action.effect,
                action.implementation.kind(),
            )
        })
        .collect();
    assert_eq!(
        actions,
        [
            (
                "turn.cancel",
                EffectClass::UpstreamCancel,
                "upstream_cancel"
            ),
            ("thread.refresh", EffectClass::Observe, "presentation"),
            (
                "approval.answer",
                EffectClass::ApprovalRespond,
                "decision_destination"
            ),
        ]
    );
    assert!(
        matches!(
            manifest
                .actions
                .iter()
                .find(|action| action.id.as_str() == "approval.answer")
                .map(|action| &action.implementation),
            Some(ActionImplementation::DecisionDestination { decision })
                if decision.as_str() == "decision"
        ),
        "the approval action is a decision destination whose choice parameter is `decision`"
    );

    assert!(
        manifest
            .payloads
            .iter()
            .all(|payload| payload.role != PayloadRole::Component),
        "the package ships a component"
    );
    assert_eq!(
        manifest
            .payloads
            .iter()
            .filter(|payload| payload.role == PayloadRole::Connector)
            .count(),
        1,
        "the package ships one connector table"
    );
    assert!(!manifest.attachments.is_present(), "attachments");
    assert!(!manifest.native_bridge.is_present(), "a native bridge");
}
