//! Closed mutation schemas, read-only metadata that may carry optional fields, and extensions
//! negotiated by identifier and schema hash.

use std::collections::BTreeMap;

use kr_cbor::{CanonicalMap, CanonicalValue};
use kr_protocol::envelope::ParamsValue;
use kr_protocol::extension::{
    self, ExtensionDefinition, ExtensionError, ExtensionId, ExtensionOffers, MemberBlock,
    NegotiatedExtensions,
};
use kr_protocol::hostinfo::{EnvironmentListResult, EnvironmentSummary, HostInfoResult};
use kr_protocol::question::QuestionAnswerParams;
use kr_protocol::scalars::{Digest256, Nullable, TimestampMs, U64, Uuid};
use kr_protocol::wire::{self, READ_ONLY_METADATA};
use serde_json::{Value, json};

fn host_info() -> HostInfoResult {
    HostInfoResult {
        build_id: kr_protocol::ids::BuildId::new("kr/0.1.0+test").expect("a build identifier"),
        protocol_version: kr_protocol::hello::ProtocolVersion::new(1, 0),
        environment_id: kr_protocol::ids::EnvironmentId::new(Uuid::from_bytes([3; 16])),
        generation: kr_protocol::ids::ControllerGeneration::new(1),
        boot_identity: kr_protocol::identity::BootIdentity {
            source: kr_protocol::identity::BootIdentitySource::BootTime,
            value: kr_protocol::scalars::Bytes::new(vec![1, 2, 3, 4]),
        },
        started_at_ms: TimestampMs::new(1_700_000_000_000),
        live_sessions: U64::new(0),
        session_limit: U64::new(8),
        default_worker_profile: kr_protocol::identity::WorkerProfile::HeadlessUser,
        power: kr_protocol::desktop::SleepInhibitionState {
            holder: Nullable::null(),
            ..kr_protocol::desktop::SleepInhibitionState::off(
                kr_protocol::desktop::InhibitionMechanism::None,
                kr_protocol::desktop::PowerSource::Unknown,
            )
        },
        machine: None,
        privacy: Some(kr_protocol::hostinfo::HostPrivacyState {
            enabled: false,
            generation: U64::new(2),
            changing: false,
        }),
        default_shell_mode: None,
        worker_program: None,
        package_version: None,
    }
}

/// `value` with `entries` added to its top-level map.
fn with(value: &impl serde::Serialize, entries: &[(&str, CanonicalValue)]) -> CanonicalValue {
    let CanonicalValue::Map(map) = kr_cbor::to_canonical_value(value).expect("a value") else {
        unreachable!("a map");
    };
    let mut all = map.into_entries();
    all.extend(
        entries
            .iter()
            .map(|(key, value)| ((*key).to_owned(), value.clone())),
    );
    CanonicalValue::Map(CanonicalMap::from_entries(all).expect("distinct keys"))
}

fn level(value: i128) -> CanonicalValue {
    CanonicalValue::Map(
        CanonicalMap::from_entries([(
            "level".to_owned(),
            CanonicalValue::integer(value).expect("in range"),
        )])
        .expect("one key"),
    )
}

/// The member the test extension adds: a level, never negative.
#[derive(Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Thermal {
    level: u64,
}

/// The same member with another schema: a level in words.
#[derive(Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct ThermalInWords {
    level: String,
}

fn thermal_id() -> ExtensionId {
    ExtensionId::new("org.example.thermal").expect("an identifier")
}

fn thermal() -> ExtensionDefinition {
    ExtensionDefinition::new(thermal_id(), [MemberBlock::of::<Thermal>("HostInfoResult")])
        .expect("a definition")
}

/// KR-REQ-23.14: a mutation's parameter schema is closed for the negotiated version. A field the
/// schema does not declare is refused before typed decoding, never stripped.
#[test]
fn a_mutation_schema_refuses_a_field_it_does_not_declare() {
    let params: QuestionAnswerParams = serde_json::from_value(json!({
        "session_id": "b4a1bc38-157d-4e84-bf52-1137b15b462b",
        "question_id": "3de5e6cb-bf21-49c1-8d34-b9a8729539da",
        "expected_revision": "2",
        "answer": {"kind": "choice", "choice_id": "yes"}
    }))
    .expect("parameters");
    let widened = with(&params, &[("urgency", CanonicalValue::text("high"))]);
    let error = ParamsValue::new(widened)
        .to_typed::<QuestionAnswerParams>()
        .expect_err("refused");
    assert_eq!(error.rule(), "unknown_field", "{error}");
    assert_eq!(wire::refusal_code(&error).as_str(), "UNSUPPORTED_SCHEMA");

    let plain = ParamsValue::from_typed(&params).expect("a value");
    assert_eq!(
        plain.to_typed::<QuestionAnswerParams>().expect("declared"),
        params
    );
}

/// KR-REQ-23.14: read-only metadata may carry an explicitly optional field that a receiver does not
/// know. A `host.info` or `environment.list` result with a field a newer host added is read, and the
/// field is not delivered; a closed object inside the metadata still refuses one.
#[test]
fn read_only_metadata_may_carry_an_optional_field_a_receiver_does_not_know() {
    let info = host_info();
    let newer = with(&info, &[("thermal_state", CanonicalValue::text("nominal"))]);
    let read: HostInfoResult = wire::from_value(&newer).expect("an ignored field");
    assert_eq!(read, info);

    let summary = EnvironmentSummary {
        environment_id: kr_protocol::ids::EnvironmentId::new(Uuid::from_bytes([3; 16])),
        label: "laptop".to_owned(),
        os: "macos".to_owned(),
        arch: "aarch64".to_owned(),
        os_user: "person".to_owned(),
        runtime_directory: "/run/kr".to_owned(),
        state_directory: "/var/kr".to_owned(),
        live_sessions: U64::new(1),
        machine: None,
    };
    let listing = CanonicalValue::Map(
        CanonicalMap::from_entries([(
            "environments".to_owned(),
            CanonicalValue::Array(vec![with(
                &summary,
                &[("zone", CanonicalValue::text("eu"))],
            )]),
        )])
        .expect("one key"),
    );
    let read: EnvironmentListResult = wire::from_value(&listing).expect("an ignored field");
    assert_eq!(read.environments, vec![summary]);

    let CanonicalValue::Map(fields) = kr_cbor::to_canonical_value(&info).expect("a value") else {
        unreachable!("a map");
    };
    let entries = fields.into_entries().into_iter().map(|(key, value)| {
        if key == "boot_identity" {
            let CanonicalValue::Map(boot) = value else {
                unreachable!("a map");
            };
            let mut boot = boot.into_entries();
            boot.push(("zz".to_owned(), CanonicalValue::Bool(true)));
            (
                key,
                CanonicalValue::Map(CanonicalMap::from_entries(boot).expect("distinct")),
            )
        } else {
            (key, value)
        }
    });
    let inner = CanonicalValue::Map(CanonicalMap::from_entries(entries).expect("distinct"));
    let error = wire::from_value::<HostInfoResult>(&inner).expect_err("refused");
    assert_eq!(error.rule(), "unknown_field", "{error}");
}

/// KR-REQ-03.28: `worker_program` is an optional member of `host.info`, read through the wire
/// decoder as every answer is. An answer of a host of an earlier release has none and reads as
/// naming no worker, an answer that names one is read with it, and a stated null is refused as a
/// second form of the same answer, as the other optional members of the answer are.
///
/// The member is looked at in the value the decoder returns, serialised again, so that the case
/// holds the decoder to the schema and not to a field's name.
#[test]
fn an_answer_names_its_worker_program_or_names_none_and_never_states_null() {
    let info = host_info();
    // The answer's own refusal comes back as a value, so that a decoder that refuses an answer
    // fails the comparison below and is not taken for a case that could not be set up.
    let member = |value: &CanonicalValue| -> Result<Option<Value>, String> {
        let read: HostInfoResult = wire::from_value(value).map_err(|error| error.to_string())?;
        Ok(serde_json::to_value(read)
            .map_err(|error| error.to_string())?
            .get("worker_program")
            .cloned())
    };

    let silent = kr_cbor::to_canonical_value(&info).expect("a value");
    assert_eq!(member(&silent), Ok(None), "an earlier host names no worker");

    let named = with(
        &info,
        &[(
            "worker_program",
            CanonicalValue::text("/opt/kalareach/versions/1/bin/kr-worker"),
        )],
    );
    assert_eq!(
        member(&named),
        Ok(Some(json!("/opt/kalareach/versions/1/bin/kr-worker"))),
        "a path the host names is read, not dropped as an unknown member"
    );

    let stated_null = with(&info, &[("worker_program", CanonicalValue::Null)]);
    let error = wire::from_value::<HostInfoResult>(&stated_null)
        .expect_err("a null that stands for an absent member is refused");
    assert_eq!(error.rule(), "non_canonical", "{error}");
}

/// KR-REQ-23.14: only a read method's result is ever read-only metadata. No parameter schema,
/// envelope, handshake message, signed object, event or write result reaches an object that may
/// carry fields a receiver ignores, so a mutation schema stays closed by construction.
#[test]
fn read_only_metadata_is_reachable_only_from_read_results() {
    let bundle = kr_protocol::schema::protocol_schema();
    let definitions = bundle["$defs"].as_object().expect("definitions");
    let marked: Vec<&String> = definitions
        .iter()
        .filter(|(_, schema)| schema.get(READ_ONLY_METADATA) == Some(&Value::Bool(true)))
        .map(|(name, _)| name)
        .collect();
    assert_eq!(
        marked,
        [
            "AgentConversationResult",
            "DefaultShellMode",
            "EnvironmentListResult",
            "EnvironmentSummary",
            "HostAgentProgramsListResult",
            "HostInfoResult",
            "HostPrivacyState",
            "LaunchOffer",
            "SessionGlanceEntry",
            "SessionGlanceResult",
            "SessionImage",
            "SessionImagesResult",
            "ShellLaunchCommandsListResult",
            "ShellLaunchSurfaceResult"
        ],
        "the read-only metadata types"
    );

    let references = |schema: &Value| -> Vec<String> {
        let text = schema.to_string();
        text.match_indices("\"#/$defs/")
            .map(|(start, _)| {
                let rest = &text[start + 9..];
                rest[..rest.find('"').expect("a closing quote")].to_owned()
            })
            .collect()
    };
    let reaches = |root: &Value| -> bool {
        let mut pending = references(root);
        let mut seen = std::collections::BTreeSet::new();
        while let Some(next) = pending.pop() {
            if marked.contains(&&next) {
                return true;
            }
            if seen.insert(next.clone()) {
                pending.extend(references(&definitions[&next]));
            }
        }
        false
    };
    let read_results: Vec<String> = kr_protocol::method::REGISTRY
        .iter()
        .filter(|entry| entry.effect == kr_protocol::authority::EffectClass::Read)
        .map(|entry| format!("{}_result", entry.name.replace('.', "_")))
        .collect();
    for (root, schema) in bundle["properties"].as_object().expect("roots") {
        if root == "identifiers" || !reaches(schema) {
            continue;
        }
        assert!(
            read_results.contains(root),
            "{root} reaches read-only metadata but is not a read method's result"
        );
    }
}

/// A launch surface of a session whose bridge does not state the check.
fn a_launch_surface() -> kr_protocol::root::ShellLaunchSurfaceResult {
    use kr_protocol::root::{LaunchEditor, LaunchInput, LaunchShell, LaunchUnverified};

    kr_protocol::root::ShellLaunchSurfaceResult {
        session_id: kr_protocol::ids::SessionId::new(Uuid::from_bytes([5; 16])),
        editor: LaunchEditor::Unverified {
            reason: LaunchUnverified::StockShell,
        },
        input: LaunchInput::Free,
        shell: Nullable::some(LaunchShell::Zsh),
        offers: Vec::new(),
        refuses_shadowed_command: false,
    }
}

/// The launch surface as the 0.78 package defined it: five members and the read-only metadata
/// marker, which makes its reader leave out a member it does not know.
#[derive(Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[schemars(extend("x-kalareach-read-only-metadata" = true))]
struct EarlierLaunchSurface {
    session_id: kr_protocol::ids::SessionId,
    editor: kr_protocol::root::LaunchEditor,
    input: kr_protocol::root::LaunchInput,
    shell: Nullable<kr_protocol::root::LaunchShell>,
    offers: Vec<kr_protocol::root::LaunchOffer>,
}

/// KR-REQ-13.11: a reader built from the 0.78 package reads the answer of a worker that states the
/// check, as it read an answer before, and a reader built with the statement reads the answer of a
/// worker built before it as one that states nothing.
#[test]
fn a_reader_before_the_launch_surface_statement_and_a_worker_before_it_still_agree() {
    let mut stated = a_launch_surface();
    stated.refuses_shadowed_command = true;
    let answer = ParamsValue::from_typed(&stated).expect("an answer");
    let earlier: EarlierLaunchSurface = answer
        .to_typed()
        .expect("a reader built before the statement reads the answer");
    assert_eq!(earlier.session_id, stated.session_id);
    assert_eq!(earlier.editor, stated.editor);
    assert_eq!(earlier.input, stated.input);
    assert_eq!(earlier.shell, stated.shell);
    assert_eq!(earlier.offers, stated.offers);

    let answer = ParamsValue::from_typed(&earlier).expect("an answer of a worker built before");
    let read: kr_protocol::root::ShellLaunchSurfaceResult = answer
        .to_typed()
        .expect("a reader built with the statement reads an answer without it");
    assert_eq!(read, a_launch_surface());
    assert!(!read.refuses_shadowed_command);
}

/// KR-REQ-13.11: the statement that a shell bridge refuses a launch of `command` that its shell's
/// own tables would change is an optional member of the launch surface, an object that stays open
/// to readers built before it: it is not required, a false statement is left out of the answer, and
/// an answer without it reads as false.
#[test]
fn the_launch_surface_statement_is_optional_and_left_out_when_false() {
    use kr_protocol::root::ShellLaunchSurfaceResult;

    let bundle = kr_protocol::schema::protocol_schema();
    let surface = &bundle["$defs"]["ShellLaunchSurfaceResult"];
    assert!(
        surface["properties"]["refuses_shadowed_command"].is_object(),
        "the schema names the member"
    );
    let required: Vec<&str> = surface["required"]
        .as_array()
        .expect("required members")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        !required.contains(&"refuses_shadowed_command"),
        "an answer of a worker built before the member is still whole: {required:?}"
    );
    assert_ne!(
        surface["additionalProperties"],
        Value::Bool(false),
        "a reader built before the member is not closed against it"
    );
    assert_eq!(surface[READ_ONLY_METADATA], Value::Bool(true));

    let mut result = a_launch_surface();
    let without = serde_json::to_value(&result).expect("encodes");
    assert!(
        without.get("refuses_shadowed_command").is_none(),
        "a false statement is not written: {without}"
    );
    let read: ShellLaunchSurfaceResult =
        serde_json::from_value(without).expect("an answer without the member reads");
    assert_eq!(read, result);

    result.refuses_shadowed_command = true;
    let stated = serde_json::to_value(&result).expect("encodes");
    assert_eq!(stated["refuses_shadowed_command"], Value::Bool(true));
    let read: ShellLaunchSurfaceResult =
        serde_json::from_value(stated).expect("an answer with the member reads");
    assert!(read.refuses_shadowed_command);
}

/// KR-REQ-23.14: an extension identifier is two or more dot-separated lower-case segments, which is
/// what tells its member from a field.
#[test]
fn an_extension_identifier_is_dotted_lower_case() {
    for good in ["org.example.thermal", "a.b", "kr.voice-2.v1_0"] {
        ExtensionId::new(good).expect(good);
    }
    let too_long = format!("{}.b", "a".repeat(63));
    for bad in [
        "thermal",
        "Org.example",
        ".a",
        "a.",
        "a..b",
        "a.b c",
        too_long.as_str(),
    ] {
        assert_eq!(
            ExtensionId::new(bad),
            Err(ExtensionError::InvalidId),
            "{bad}"
        );
    }
    ExtensionId::new(format!("{}.b", "a".repeat(62))).expect("64 bytes");
}

/// KR-REQ-23.14: the schema hash covers the identifier, every type the extension extends and the
/// exact published schema of each member, and nothing else.
#[test]
fn the_schema_hash_covers_the_identifier_the_types_and_the_exact_schema() {
    let base = thermal();
    let schemas = base.schemas();
    let published = kr_protocol::schema::schema_for::<Thermal>();
    assert_eq!(
        schemas,
        [("HostInfoResult".to_owned(), published.clone())]
            .into_iter()
            .collect::<BTreeMap<_, _>>()
    );

    // The hash is SHA-256 of KR-CBOR-1 ["kr-extension/1", identifier, {type: schema}].
    let mut map = CanonicalMap::new();
    map.insert(
        "HostInfoResult".to_owned(),
        kr_cbor::to_canonical_value(&published).expect("a schema"),
    )
    .expect("one key");
    let input = kr_cbor::signing_input(
        extension::SCHEMA_DOMAIN,
        vec![
            CanonicalValue::text("org.example.thermal"),
            CanonicalValue::Map(map),
        ],
    )
    .expect("an input");
    assert_eq!(
        base.schema_hash(),
        Digest256::from_bytes(kr_cbor::sha256(&input))
    );

    let other_id = ExtensionDefinition::new(
        ExtensionId::new("org.example.thermal2").expect("an identifier"),
        [MemberBlock::of::<Thermal>("HostInfoResult")],
    )
    .expect("a definition");
    let other_schema = ExtensionDefinition::new(
        thermal_id(),
        [MemberBlock::of::<ThermalInWords>("HostInfoResult")],
    )
    .expect("a definition");
    let more_types = ExtensionDefinition::new(
        thermal_id(),
        [
            MemberBlock::of::<Thermal>("HostInfoResult"),
            MemberBlock::of::<Thermal>("EnvironmentSummary"),
        ],
    )
    .expect("a definition");
    for (what, definition) in [
        ("identifier", other_id),
        ("schema", other_schema),
        ("types", more_types),
    ] {
        assert_ne!(
            definition.schema_hash(),
            base.schema_hash(),
            "the hash does not cover the {what}"
        );
    }
    assert_eq!(
        extension::schema_hash(&thermal_id(), &schemas).expect("a hash"),
        base.schema_hash(),
        "the same schema hashes the same"
    );

    // A schema that KR-CBOR-1 cannot carry has no hash.
    let mut fraction = schemas;
    fraction.insert("EnvironmentSummary".to_owned(), json!({"maximum": 0.5}));
    assert!(matches!(
        extension::schema_hash(&thermal_id(), &fraction),
        Err(ExtensionError::UnrepresentableSchema { .. })
    ));
}

/// KR-REQ-23.14: an extension extends read-only metadata only, so a member taken out before typed
/// decoding is never one a signature or a digest covers, and it adds one member to each type.
#[test]
fn an_extension_may_extend_read_only_metadata_only() {
    for target in [
        "MutationRequest",
        "Grant",
        "SessionReadResult",
        "NoSuchType",
    ] {
        assert_eq!(
            ExtensionDefinition::new(thermal_id(), [MemberBlock::of::<Thermal>(target)]),
            Err(ExtensionError::NotReadOnlyMetadata {
                target: target.to_owned()
            })
        );
    }
    assert_eq!(
        ExtensionDefinition::new(
            thermal_id(),
            [
                MemberBlock::of::<Thermal>("HostInfoResult"),
                MemberBlock::of::<ThermalInWords>("HostInfoResult"),
            ]
        ),
        Err(ExtensionError::DuplicateTarget {
            target: "HostInfoResult".to_owned()
        })
    );
}

/// KR-REQ-23.14: the host selects exactly the offered extensions it holds with the identical hash.
/// A host without an extension, or with another schema for it, leaves it out rather than refusing
/// the offer, and a client refuses a selection that names one it did not offer with that hash.
#[test]
fn an_extension_is_selected_only_by_identifier_and_identical_hash() {
    let ours = thermal();
    let offered = extension::offer(std::slice::from_ref(&ours));
    assert_eq!(offered.get(&thermal_id()), Some(&ours.schema_hash()));

    assert_eq!(
        extension::select(&offered, std::slice::from_ref(&ours)),
        offered
    );
    assert!(
        extension::select(&offered, &[]).is_empty(),
        "a host without it"
    );
    let theirs = ExtensionDefinition::new(
        thermal_id(),
        [MemberBlock::of::<ThermalInWords>("HostInfoResult")],
    )
    .expect("a definition");
    assert!(
        extension::select(&offered, std::slice::from_ref(&theirs)).is_empty(),
        "a host with another schema"
    );
    assert!(extension::select(&ExtensionOffers::new(), std::slice::from_ref(&ours)).is_empty());

    extension::check_selection(&offered, &offered).expect("the offered extension");
    extension::check_selection(&offered, &ExtensionOffers::new()).expect("none selected");
    let unoffered: ExtensionOffers = [(theirs.id().clone(), theirs.schema_hash())]
        .into_iter()
        .collect();
    assert_eq!(
        extension::check_selection(&offered, &unoffered),
        Err(ExtensionError::NotOffered {
            extension: "org.example.thermal".to_owned()
        })
    );
    assert!(extension::check_selection(&ExtensionOffers::new(), &offered).is_err());

    // This build implements none, so it offers none and every selection it makes is empty.
    assert!(extension::implemented().is_empty());
    assert!(extension::offer(&extension::implemented()).is_empty());
}

/// KR-REQ-23.14: a message that uses an extension the connection did not negotiate is refused
/// before typed decoding. On a connection that negotiated it, the member is checked against the
/// extension's schema, taken out before typed decoding and returned beside the message.
#[test]
fn a_message_may_use_only_an_extension_its_connection_negotiated() {
    let ours = thermal();
    let selected = extension::offer(std::slice::from_ref(&ours));
    let negotiated = NegotiatedExtensions::from_selection(&selected, std::slice::from_ref(&ours));
    assert!(!negotiated.is_empty());

    let info = host_info();
    let extended = with(&info, &[("org.example.thermal", level(2))]);

    let read = wire::from_value_extended::<HostInfoResult>(&extended, &negotiated)
        .expect("a negotiated member");
    assert_eq!(read.message, info);
    assert_eq!(read.members.len(), 1);
    assert_eq!(read.members[0].key, "org.example.thermal");
    assert_eq!(read.members[0].object.as_deref(), Some("HostInfoResult"));
    assert_eq!(read.members[0].path, "");
    assert_eq!(read.members[0].value, level(2));

    for (what, extensions) in [
        ("no extension", NegotiatedExtensions::none()),
        (
            "another selection",
            NegotiatedExtensions::from_selection(&BTreeMap::new(), std::slice::from_ref(&ours)),
        ),
    ] {
        let error =
            wire::from_value_extended::<HostInfoResult>(&extended, &extensions).expect_err(what);
        assert_eq!(error.rule(), "unnegotiated_extension", "{what}: {error}");
        assert_eq!(wire::refusal_code(&error).as_str(), "UNSUPPORTED_SCHEMA");
    }
    let error = wire::from_value::<HostInfoResult>(&extended).expect_err("no extension");
    assert_eq!(error.rule(), "unnegotiated_extension");

    // The member's own schema is closed.
    let widened = with(
        &info,
        &[(
            "org.example.thermal",
            CanonicalValue::Map(
                CanonicalMap::from_entries([
                    (
                        "level".to_owned(),
                        CanonicalValue::integer(2).expect("in range"),
                    ),
                    ("zz".to_owned(), CanonicalValue::Bool(true)),
                ])
                .expect("distinct"),
            ),
        )],
    );
    let error =
        wire::from_value_extended::<HostInfoResult>(&widened, &negotiated).expect_err("refused");
    assert_eq!(error.rule(), "unknown_field", "{error}");

    // A negotiated extension extends only the types it names: the same member in an object it does
    // not extend is refused, and so is any member in a closed object.
    let summary = EnvironmentSummary {
        environment_id: kr_protocol::ids::EnvironmentId::new(Uuid::from_bytes([3; 16])),
        label: "laptop".to_owned(),
        os: "macos".to_owned(),
        arch: "aarch64".to_owned(),
        os_user: "person".to_owned(),
        runtime_directory: "/run/kr".to_owned(),
        state_directory: "/var/kr".to_owned(),
        live_sessions: U64::new(1),
        machine: None,
    };
    let elsewhere = with(&summary, &[("org.example.thermal", level(2))]);
    let error = wire::from_value_extended::<EnvironmentSummary>(&elsewhere, &negotiated)
        .expect_err("not extended here");
    assert_eq!(error.rule(), "unnegotiated_extension");

    let boot = with(&info.boot_identity, &[("org.example.thermal", level(2))]);
    let error =
        wire::from_value_extended::<kr_protocol::identity::BootIdentity>(&boot, &negotiated)
            .expect_err("a closed object");
    assert_eq!(error.rule(), "unnegotiated_extension");
}

/// KR-REQ-23.14: a negotiated extension's member is read into its own type before the message is
/// returned, so a member that is not an object, lacks a field, carries a field of the wrong kind or
/// a value out of range is refused like any message, and a valid one is returned typed-checked.
#[test]
fn a_negotiated_member_is_read_into_its_own_type_before_it_is_returned() {
    let ours = thermal();
    let negotiated = NegotiatedExtensions::from_selection(
        &extension::offer(std::slice::from_ref(&ours)),
        std::slice::from_ref(&ours),
    );
    let info = host_info();
    let empty = CanonicalValue::Map(CanonicalMap::new());
    let in_words = CanonicalValue::Map(
        CanonicalMap::from_entries([("level".to_owned(), CanonicalValue::text("hot"))])
            .expect("one key"),
    );
    for (what, member) in [
        ("null", CanonicalValue::Null),
        ("no level", empty),
        ("a level in words", in_words),
        ("a negative level", level(-1)),
    ] {
        let message = with(&info, &[("org.example.thermal", member)]);
        let error =
            wire::from_value_extended::<HostInfoResult>(&message, &negotiated).expect_err(what);
        assert_eq!(error.rule(), "deserialize_failed", "{what}: {error}");
        assert_eq!(wire::refusal_code(&error).as_str(), "INVALID_ARGUMENT");
    }

    let message = with(&info, &[("org.example.thermal", level(0))]);
    let read =
        wire::from_value_extended::<HostInfoResult>(&message, &negotiated).expect("a valid member");
    let member: Thermal = wire::from_value(&read.members[0].value).expect("its own type");
    assert_eq!(member, Thermal { level: 0 });
}

/// A group an environment records is read where an answer carries one, an answer that carries none
/// reads as it did before groups existed, and the group itself is a closed object: a member it does
/// not know is refused rather than ignored, because a step's result carries the same object.
#[test]
fn an_answer_may_carry_a_machine_group_and_the_group_is_closed() {
    use kr_protocol::machine::{MachineChange, MachineGroup};

    let group = MachineGroup {
        machine_id: kr_protocol::ids::MachineId::new(Uuid::from_bytes([9; 16])),
        revision: U64::new(2),
        change: MachineChange::Split,
        previous: Nullable::some(kr_protocol::ids::MachineId::new(Uuid::from_bytes([8; 16]))),
    };
    let mut info = host_info();
    let without: HostInfoResult =
        wire::from_value(&with(&info, &[])).expect("an answer with no group");
    assert_eq!(without.machine, None);
    assert!(
        !serde_json::to_string(&info)
            .expect("the answer serialises")
            .contains("machine"),
        "an answer with no group carries no member for one"
    );

    info.machine = Some(group.clone());
    let read: HostInfoResult = wire::from_value(&with(&info, &[])).expect("an answer with a group");
    assert_eq!(read.machine, Some(group.clone()));

    let widened = with(&group, &[("host_name", CanonicalValue::text("laptop"))]);
    let error = wire::from_value::<MachineGroup>(&widened).expect_err("a closed object");
    assert_eq!(error.rule(), "unknown_field", "{error}");
}

#[test]
fn agent_setup_is_optional_and_its_entries_are_closed() {
    use kr_protocol::agent_programs::HostAgentProgramsListResult;
    let mut wire = json!({"search_path":null,"trusts_a_signing_root":true,"packages":[]});
    let old: HostAgentProgramsListResult =
        serde_json::from_value(wire.clone()).expect("older host");
    assert_eq!(serde_json::to_value(old).expect("encode"), wire);
    wire["setup"] =
        json!([{"plugin_id":"k/one","prior":"untouched_seed","grant":["terminal.input"]}]);
    let read: HostAgentProgramsListResult = serde_json::from_value(wire.clone()).expect("setup");
    #[derive(Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
    #[schemars(extend("x-kalareach-read-only-metadata" = true))]
    struct EarlierPrograms {
        search_path: Nullable<kr_protocol::agent_programs::SearchPathRecord>,
        trusts_a_signing_root: bool,
        packages: Vec<kr_protocol::agent_programs::AgentProgram>,
    }
    let canonical = ParamsValue::from_typed(&read).expect("canonical reply");
    assert_eq!(
        canonical
            .to_typed::<HostAgentProgramsListResult>()
            .expect("new reader"),
        read
    );
    let earlier = canonical.to_typed::<EarlierPrograms>().expect("old reader");
    assert!(earlier.trusts_a_signing_root);
    let absent = ParamsValue::from_typed(&earlier)
        .expect("older reply")
        .to_typed::<HostAgentProgramsListResult>()
        .expect("new reader");
    assert!(absent.setup.is_empty());
    assert_eq!(serde_json::to_value(read).expect("encode"), wire);
    wire["setup"][0]["path"] = json!("private");
    assert!(serde_json::from_value::<HostAgentProgramsListResult>(wire).is_err());
}
