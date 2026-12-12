//! The members that arrived in the schema inside a level: the table that lists them, and the first
//! of them, the conditions under which a selection starts a thread the terminal never shows.

use std::path::{Path, PathBuf};

use kr_plugin_sdk::arrivals::ARRIVALS;
use kr_plugin_sdk::connector::{
    ConditionValue, ConnectorManifest, FieldPath, FieldSegment, RequestCondition, SelectionRoute,
};
use kr_plugin_sdk::ids::MethodName;
use kr_plugin_sdk::scalars::SafeInt;
use kr_plugin_sdk::schema::{package_contract, sdk_schema};
use kr_plugin_sdk::version::{PackageVersion, SDK_VERSION};
use serde_json::{Value, json};

fn path(names: &[&str]) -> FieldPath {
    FieldPath {
        segments: names
            .iter()
            .map(|name| FieldSegment::Member {
                name: (*name).to_owned(),
            })
            .collect(),
    }
}

fn selection(hidden_when: Vec<RequestCondition>) -> SelectionRoute {
    SelectionRoute {
        method: MethodName::new("thread.start").expect("a method name"),
        thread: path(&["result", "thread", "id"]),
        hidden_when,
    }
}

fn fixtures_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/plugins")
}

/// The contract names every member that arrived inside a level, with the definition it is in and
/// the SDK version it arrived at, and the first is the conditions on a selection.
#[test]
fn the_contract_lists_the_members_that_arrived_inside_a_level() {
    let contract = package_contract();
    assert_eq!(contract["sdk_version"], SDK_VERSION);
    assert_eq!(SDK_VERSION, "0.1.14");
    assert_eq!(
        contract["arrivals"],
        json!([
            {
                "definition": "SelectionRoute",
                "member": "hidden_when",
                "sdk_version": "0.1.7",
            },
            {
                "definition": "ConnectorManifest",
                "member": "hook_events",
                "sdk_version": "0.1.8",
            },
            {
                "definition": "ConnectorManifest",
                "member": "placement",
                "sdk_version": "0.1.9",
            },
            {
                "definition": "ConnectorManifest",
                "member": "launch_variables",
                "sdk_version": "0.1.10",
            },
            {
                "definition": "ConnectorManifest",
                "member": "acp",
                "sdk_version": "0.1.11",
            },
            {
                "definition": "OperationRoute",
                "member": "attachments",
                "sdk_version": "0.1.12",
            },
            {
                "definition": "Observation",
                "member": "agent_message",
                "sdk_version": "0.1.13",
            },
            {
                "definition": "ConnectorManifest",
                "member": "terminal_commands",
                "sdk_version": "0.1.14",
            },
        ])
    );
}

/// The route of the agent's own words arrives at the SDK that added it, and a table carries the
/// member when its observation states it.
#[test]
fn the_route_of_the_agents_words_arrives_at_the_sdk_that_added_it() {
    let entry = ARRIVALS
        .iter()
        .find(|arrival| arrival.definition == "Observation" && arrival.member == "agent_message")
        .expect("Observation.agent_message is in the arrival table");
    assert_eq!(entry.sdk_version, "0.1.13");
    let route = json!({
        "method": "item.completed",
        "thread": { "segments": [{ "type": "member", "name": "params" }] },
        "message": { "segments": [{ "type": "member", "name": "params" }] },
        "text": { "segments": [{ "type": "member", "name": "params" }] },
    });
    assert!((entry.carried_by)(
        &json!({ "observation": { "agent_message": route } })
    ));
    assert!(!(entry.carried_by)(
        &json!({ "observation": { "selections": [] } })
    ));
    assert!(!(entry.carried_by)(&json!({})));
}

/// The ACP launch of `plugin.json` is no entry of the table, so its arrival is tied to a literal
/// here: the launch arrived at SDK `"0.1.11"`, and a later SDK version that adds another member
/// leaves it there. The package contract states it.
#[test]
fn the_launch_arrived_at_the_sdk_version_and_the_contract_states_it() {
    assert_eq!(kr_plugin_sdk::acp_launch::ARRIVAL, "0.1.11");
    assert_eq!(package_contract()["acp_launch"]["sdk_version"], "0.1.11");
}

/// The files of a prompt arrive above the launch variables, at the SDK that added them, and a
/// table carries the member when any of its operations states it.
#[test]
fn the_route_of_a_prompts_files_arrives_at_the_sdk_that_added_it() {
    let entry = ARRIVALS
        .iter()
        .find(|arrival| arrival.definition == "OperationRoute" && arrival.member == "attachments")
        .expect("OperationRoute.attachments is in the arrival table");
    assert_eq!(entry.sdk_version, "0.1.12");
    let item = json!({ "type": "localImage", "path": { "$": "attachment_path" } });
    let route = |attachments: Option<Value>| {
        let mut route = json!({ "method": "turn.start", "params": { "input": [] } });
        if let Some(attachments) = attachments {
            route["attachments"] = attachments;
        }
        route
    };
    let files = json!({
        "into": { "segments": [{ "type": "member", "name": "input" }] },
        "item": item,
    });
    let carried = json!({ "operations": { "prompt_submit": route(Some(files.clone())) } });
    assert!((entry.carried_by)(&carried), "a prompt that routes files");
    // Any operation that states it carries the member, so the range is held to it wherever it is.
    let elsewhere = json!({ "operations": {
        "prompt_submit": route(None),
        "turn_steer": route(Some(files)),
    } });
    assert!((entry.carried_by)(&elsewhere), "any operation");
    let without = json!({ "operations": { "prompt_submit": route(None) } });
    assert!(!(entry.carried_by)(&without), "a route with none");
    assert!(
        !(entry.carried_by)(&json!({})),
        "a table with no operations"
    );
}

/// The `acp` member of a connector table arrives with the launch it belongs to: a package that has
/// an ACP launch and a table with the member states one `sdk_range`, and the table lists the member
/// at the version the launch arrived at.
#[test]
fn the_acp_member_arrived_with_the_launch() {
    assert_eq!(
        kr_plugin_sdk::acp::ARRIVAL,
        kr_plugin_sdk::acp_launch::ARRIVAL
    );
    let listed = ARRIVALS
        .iter()
        .find(|arrival| arrival.definition == "ConnectorManifest" && arrival.member == "acp")
        .expect("ConnectorManifest.acp is in the arrival table");
    assert_eq!(listed.sdk_version, kr_plugin_sdk::acp::ARRIVAL);
}

/// The member arrives at an SDK version above the one before it in the table, and not above the
/// SDK this crate implements. The entry is found by the member's name, so the case reads the
/// arrival the table states and holds no version of its own.
#[test]
fn the_arrival_table_lists_launch_variables_above_placement_and_not_above_the_sdk() {
    let find = |member: &str| {
        ARRIVALS
            .iter()
            .find(|arrival| arrival.definition == "ConnectorManifest" && arrival.member == member)
    };
    let (launch_variables, placement) = (find("launch_variables"), find("placement"));
    assert!(
        launch_variables.is_some(),
        "ConnectorManifest.launch_variables is not in the arrival table"
    );
    assert!(
        placement.is_some(),
        "ConnectorManifest.placement is not in the arrival table"
    );
    let (Some(launch_variables), Some(placement)) = (launch_variables, placement) else {
        return;
    };
    let arrives = PackageVersion::parse(launch_variables.sdk_version).expect("an exact version");
    let before = PackageVersion::parse(placement.sdk_version).expect("an exact version");
    let host = PackageVersion::parse(SDK_VERSION).expect("a version");
    assert!(arrives > before, "it arrives above placement's version");
    assert!(arrives <= host, "it arrives after this SDK");
}

/// An entry that names no optional member of a definition only the SDK has, or that arrived at a
/// version the SDK has not reached, could never pass the check of a level, and would read as a
/// promise nobody keeps.
#[test]
fn every_arrival_names_an_optional_member_of_a_definition_only_the_sdk_has() {
    let schema = sdk_schema();
    let protocol = kr_protocol::schema::protocol_schema();
    let host = PackageVersion::parse(SDK_VERSION).expect("a version");
    let mut seen = Vec::new();
    for arrival in ARRIVALS {
        let definition = &schema["$defs"][arrival.definition];
        assert!(
            definition["properties"].get(arrival.member).is_some(),
            "{}.{} is not a member of the SDK's schema",
            arrival.definition,
            arrival.member
        );
        let required = definition["required"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert!(
            !required
                .iter()
                .any(|name| name.as_str() == Some(arrival.member)),
            "{}.{} is required",
            arrival.definition,
            arrival.member
        );
        assert!(
            protocol["$defs"].get(arrival.definition).is_none(),
            "{} is a definition the protocol schema has, which the check of a level compares \
             under the protocol's own rule",
            arrival.definition
        );
        let at = PackageVersion::parse(arrival.sdk_version).expect("an exact version");
        assert!(at <= host, "{} arrives after this SDK", arrival.member);
        let key = (arrival.definition, arrival.member);
        assert!(!seen.contains(&key), "{key:?} is listed twice");
        seen.push(key);
    }
}

/// A host reads some documents before it can test a package's range: the package manifest, whose
/// members every host has to parse to read the range at all, and the catalogue index and the
/// publisher record, which a host parses whole when it takes a generation. A member that arrives in
/// a definition one of them reaches is a member an earlier host cannot parse, and no range
/// refusal comes first, so no arrival is listed in such a definition.
#[test]
fn no_arrival_is_in_a_definition_a_host_reads_before_it_tests_the_range() {
    fn reach(schema: &Value, name: &str, seen: &mut std::collections::BTreeSet<String>) {
        if !seen.insert(name.to_owned()) {
            return;
        }
        fn references(node: &Value, found: &mut Vec<String>) {
            match node {
                Value::Object(members) => {
                    for (key, member) in members {
                        match (key.as_str(), member.as_str()) {
                            ("$ref", Some(target)) => {
                                if let Some(name) = target.strip_prefix("#/$defs/") {
                                    found.push(name.to_owned());
                                }
                            }
                            _ => references(member, found),
                        }
                    }
                }
                Value::Array(items) => items.iter().for_each(|item| references(item, found)),
                _ => {}
            }
        }
        let mut found = Vec::new();
        references(&schema["$defs"][name], &mut found);
        for next in found {
            reach(schema, &next, seen);
        }
    }
    let schema = sdk_schema();
    let mut before_the_range = std::collections::BTreeSet::new();
    for root in [
        "PluginManifest",
        "CatalogueIndex",
        "IndexEntry",
        "PublisherRecord",
    ] {
        reach(&schema, root, &mut before_the_range);
    }
    assert!(before_the_range.contains("PluginManifest"));
    for arrival in ARRIVALS {
        assert!(
            !before_the_range.contains(arrival.definition),
            "{} is reached from a document a host parses before it tests the range",
            arrival.definition
        );
    }
}

/// A selection that states no conditions is written as it was before the member existed: the
/// bytes of a package that never heard of it do not change.
#[test]
fn a_table_with_no_conditions_serialises_to_the_bytes_it_had_before() {
    let bytes = serde_json::to_string(&selection(Vec::new())).expect("writes");
    assert_eq!(
        bytes,
        r#"{"method":"thread.start","thread":{"segments":[{"type":"member","name":"result"},{"type":"member","name":"thread"},{"type":"member","name":"id"}]}}"#
    );

    // A released table that predates the member reads and writes back to the same document.
    let released = fixtures_root().join("released/kalareach/codex/0.3.0/connector.json");
    let text = std::fs::read_to_string(&released).expect("the released connector table");
    let table: ConnectorManifest = serde_json::from_str(&text).expect("it reads");
    let written = serde_json::to_value(&table).expect("it writes");
    let original: Value = serde_json::from_str(&text).expect("a document");
    assert_eq!(written, original);
    assert!(
        !text.contains("hidden_when") && !written.to_string().contains("hidden_when"),
        "the member appears nowhere"
    );
}

/// Conditions are a list of places, each with the scalar values it may hold: a string, a boolean
/// or an integer, and nothing else.
#[test]
fn conditions_hold_a_place_and_scalar_values() {
    let conditions = vec![RequestCondition {
        place: path(&["params", "source"]),
        values: vec![
            ConditionValue::Text("clear".to_owned()),
            ConditionValue::Boolean(true),
            ConditionValue::Integer(SafeInt::new(3).expect("in range")),
        ],
    }];
    let written = serde_json::to_value(selection(conditions.clone())).expect("writes");
    assert_eq!(
        written["hidden_when"],
        json!([{
            "place": {"segments": [{"type": "member", "name": "params"}, {"type": "member", "name": "source"}]},
            "values": ["clear", true, 3],
        }])
    );
    let read: SelectionRoute = serde_json::from_value(written).expect("reads");
    assert_eq!(read.hidden_when, conditions);

    for not_a_scalar in [json!(1.5), json!(null), json!({"a": 1}), json!(["x"])] {
        let document = json!({
            "method": "thread.start",
            "thread": {"segments": []},
            "hidden_when": [{"place": {"segments": []}, "values": [not_a_scalar]}],
        });
        assert!(
            serde_json::from_value::<SelectionRoute>(document).is_err(),
            "a condition's value is a string, a boolean or an integer"
        );
    }
}
