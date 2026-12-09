//! What a table of an application server says the host reads and writes: how its approvals are
//! answered, which conversation and turn its stream names, and how its protocol spells the core's
//! own operations.
//!
//! A table of a server a native terminal speaks to answers an approval as the response to the
//! request itself, tells the host the places in its messages that name a thread, a turn and a
//! cleared request, and gives the request the host writes for a prompt, a steer and a
//! cancellation. The package validator every host, publisher and pipeline runs decides whether
//! a table says that completely and in a way the host can read. These cases build the example
//! connector package around each declaration and break it one way at a time.

use kr_plugin_sdk::capability::PluginCapability;
use kr_plugin_sdk::connector::{
    AgentMessageRoute, AttachmentRoute, ConditionValue, ConnectorManifest, DecisionResponse,
    DecisionValue, FieldPath, FieldSegment, LeaveRoute, MAX_REQUEST_CONDITIONS, MessageMembers,
    MethodClass, MethodClassification, Observation, OperationRoute, Operations, RequestCondition,
    ResolvedRoute, ResponseCorrelation, Route, RouteDirection, SelectionRoute, TurnRoute,
};
use kr_plugin_sdk::effect::{AttachmentContribution, AttachmentInsertion, EffectClass};
use kr_plugin_sdk::example;
use kr_plugin_sdk::ids::{ActionName, MethodName, ParameterName};
use kr_plugin_sdk::package::{CONNECTOR_FILE, MANIFEST_FILE, PRESENTATION_FILE};
use kr_plugin_sdk::plugin::{PayloadRole, PluginManifest};
use kr_plugin_sdk::scalars::{Count, U64};
use kr_plugin_sdk::text::Summary;
use kr_plugin_sdk::validate::{FindingCode, Report, validate_package_directory};
use kr_plugin_sdk::version::VersionRange;
use kr_protocol::scalars::Nullable;

fn method(text: &str) -> MethodName {
    MethodName::new(text).expect("a valid method name")
}

fn decision(text: &str) -> ParameterName {
    ParameterName::new(text).expect("a valid decision")
}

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

fn route(name: &str, wire: &str, direction: RouteDirection) -> Route {
    Route {
        method: method(name),
        wire_name: wire.to_owned(),
        direction,
    }
}

fn classified(name: &str, class: MethodClass) -> MethodClassification {
    MethodClassification {
        method: method(name),
        class,
        evidence: Summary::new("Read from the application's own protocol").expect("a summary"),
    }
}

/// The example table, shaped like a server's: it names its message members, answers its approval
/// as the response to the request, and routes the methods an observation reads.
fn server_table() -> ConnectorManifest {
    let mut table = example::example_connector_table();
    table.messages = Some(MessageMembers {
        params: "params".to_owned(),
        result: "result".to_owned(),
        error: "error".to_owned(),
    });
    table.decision_destination = Nullable::null();
    // The answer is the response to the request, so the example's own answer method is not one.
    table
        .routes
        .retain(|route| route.method.as_str() != "approval.answer");
    table
        .methods
        .retain(|entry| entry.method.as_str() != "approval.answer");
    table.decision_response = Some(DecisionResponse {
        answers: vec![method("approval.request")],
        result_member: "decision".to_owned(),
        decisions: vec![
            DecisionValue {
                decision: decision("allow"),
                value: "accept".to_owned(),
            },
            DecisionValue {
                decision: decision("deny"),
                value: "decline".to_owned(),
            },
        ],
    });
    for (name, wire, direction, class) in [
        (
            "thread.start",
            "thread/start",
            RouteDirection::HostToUpstream,
            MethodClass::Mutation,
        ),
        (
            "thread.closed",
            "thread/closed",
            RouteDirection::UpstreamToHost,
            MethodClass::Observation,
        ),
        (
            "turn.started",
            "turn/started",
            RouteDirection::UpstreamToHost,
            MethodClass::Observation,
        ),
        (
            "turn.completed",
            "turn/completed",
            RouteDirection::UpstreamToHost,
            MethodClass::Observation,
        ),
        (
            "request.resolved",
            "serverRequest/resolved",
            RouteDirection::UpstreamToHost,
            MethodClass::Observation,
        ),
        (
            "turn.steer",
            "turn/steer",
            RouteDirection::HostToUpstream,
            MethodClass::Mutation,
        ),
    ] {
        table.routes.push(route(name, wire, direction));
        table.methods.push(classified(name, class));
    }
    table.observation = Some(Observation {
        selections: vec![SelectionRoute {
            method: method("thread.start"),
            thread: path(&["result", "thread", "id"]),
            hidden_when: Vec::new(),
        }],
        leaves: vec![LeaveRoute {
            method: method("thread.closed"),
            thread: path(&["params", "threadId"]),
        }],
        turn_started: Some(TurnRoute {
            method: method("turn.started"),
            thread: path(&["params", "threadId"]),
            turn: path(&["params", "turn", "id"]),
        }),
        turn_ended: Some(TurnRoute {
            method: method("turn.completed"),
            thread: path(&["params", "threadId"]),
            turn: path(&["params", "turn", "id"]),
        }),
        request_resolved: Some(ResolvedRoute {
            method: method("request.resolved"),
            request_id: path(&["params", "requestId"]),
        }),
        agent_message: None,
    });
    table.operations = Some(Operations {
        prompt_submit: Some(OperationRoute {
            method: method("turn.start"),
            params: serde_json::json!({
                "threadId": { "$": "thread_id" },
                "input": [{ "type": "text", "text": { "$": "text" } }],
            }),
            reply_turn: Some(path(&["result", "turn", "id"])),
            attachments: None,
        }),
        prompt_queue: None,
        turn_steer: Some(OperationRoute {
            method: method("turn.steer"),
            params: serde_json::json!({
                "threadId": { "$": "thread_id" },
                "expectedTurnId": { "$": "turn_id" },
                "input": [{ "type": "text", "text": { "$": "text" } }],
            }),
            reply_turn: Some(path(&["result", "turnId"])),
            attachments: None,
        }),
        turn_cancel: Some(OperationRoute {
            method: method("turn.cancel"),
            params: serde_json::json!({
                "threadId": { "$": "thread_id" },
                "turnId": { "$": "turn_id" },
            }),
            reply_turn: None,
            attachments: None,
        }),
    });
    table
}

/// Writes the example connector package around `table`, edits its manifest, and validates it.
fn validate_with(table: &ConnectorManifest, edit: impl FnOnce(&mut PluginManifest)) -> Report {
    let connector = serde_json::to_vec_pretty(table).expect("the table serialises");
    let document = example::example_connector_presentation_json().into_bytes();
    let mut manifest = example::example_connector_manifest(&document, &connector);
    edit(&mut manifest);
    let temporary = tempfile::tempdir().expect("a temporary directory");
    let package = temporary.path().join("package");
    std::fs::create_dir_all(&package).expect("the package directory");
    std::fs::write(
        package.join(MANIFEST_FILE),
        serde_json::to_vec_pretty(&manifest).expect("the manifest serialises"),
    )
    .expect("the manifest writes");
    std::fs::write(package.join(PRESENTATION_FILE), &document).expect("the document writes");
    if manifest.payload(PayloadRole::Connector).is_some() {
        std::fs::write(package.join(CONNECTOR_FILE), &connector).expect("the table writes");
    }
    validate_package_directory(&package).report
}

fn validated(table: &ConnectorManifest) -> Report {
    validate_with(table, |_| {})
}

/// Whether a finding of `code` says `says`.
fn includes(report: &Report, code: FindingCode, says: &str) -> bool {
    report
        .findings
        .iter()
        .any(|finding| finding.code == code && finding.detail.contains(says))
}

fn refused(table: &ConnectorManifest, says: &str) {
    let report = validated(table);
    assert!(
        includes(&report, FindingCode::ConnectorTableInvalid, says),
        "no table finding says {says:?}: {:?}",
        report.findings
    );
}

fn response(table: &mut ConnectorManifest) -> &mut DecisionResponse {
    table
        .decision_response
        .as_mut()
        .expect("the table declares a response")
}

fn operations(table: &mut ConnectorManifest) -> &mut Operations {
    table
        .operations
        .as_mut()
        .expect("the table declares operations")
}

fn observation(table: &mut ConnectorManifest) -> &mut Observation {
    table
        .observation
        .as_mut()
        .expect("the table declares an observation")
}

#[test]
fn a_table_that_answers_as_a_response_and_reads_the_stream_validates() {
    let report = validated(&server_table());
    assert!(report.is_valid(), "{:?}", report.findings);
    // And it is the bytes the package hash names: the members read back as written.
    let written = serde_json::to_value(server_table()).expect("the table serialises");
    let back: ConnectorManifest = serde_json::from_value(written).expect("it reads back");
    assert_eq!(back, server_table());
}

/// KR-REQ-11.33: the response a table answers with is read the way the application reads it, so
/// each decision has its own value, the requests it answers are ones the application asks, and the
/// package that declares it asks for both approval grants.
#[test]
fn kr_req_11_33_a_response_that_answers_an_approval_is_declared_completely() {
    // One way to answer, not two.
    let mut both = server_table();
    both.decision_destination = example::example_connector_table().decision_destination;
    refused(&both, "answers one way");

    let mut no_messages = server_table();
    no_messages.messages = None;
    no_messages.observation = None;
    refused(&no_messages, "names no message members");

    let mut by_order = server_table();
    by_order.response_correlation = ResponseCorrelation::Ordered {};
    refused(&by_order, "matches responses by order");

    let mut asked_by_the_host = server_table();
    response(&mut asked_by_the_host).answers = vec![method("turn.start")];
    refused(&asked_by_the_host, "the application never asks it");

    let mut unrouted = server_table();
    response(&mut unrouted).answers = vec![method("approval.unrouted")];
    refused(&unrouted, "which the table does not route");

    let mut unsupported = server_table();
    for entry in &mut unsupported.methods {
        if entry.method.as_str() == "approval.request" {
            entry.class = MethodClass::Unsupported;
        }
    }
    refused(&unsupported, "classifies as unsupported");

    let mut twice = server_table();
    response(&mut twice).answers = vec![method("approval.request"), method("approval.request")];
    refused(&twice, "more than once");

    let mut same_value = server_table();
    response(&mut same_value).decisions[1].value = "accept".to_owned();
    refused(&same_value, "cannot tell them apart");

    let mut reserved = server_table();
    response(&mut reserved).result_member = "result".to_owned();
    refused(&reserved, "is the table's result member");

    let mut nameless = server_table();
    response(&mut nameless).result_member = String::new();
    refused(&nameless, "result_member is empty");

    let mut none = server_table();
    response(&mut none).decisions.clear();
    refused(&none, "maps 0 decisions");

    // A choice the action offers that the table does not map is a decision a person could make
    // and the host could not send.
    let mut unmapped = server_table();
    response(&mut unmapped).decisions.pop();
    includes(
        &validated(&unmapped),
        FindingCode::ImplementationUnsatisfied,
        "which the decision response does not map",
    );

    // Interpreting a request and answering it are the two grants section 11 keeps apart.
    let without_grants = validate_with(&server_table(), |manifest| {
        manifest.capabilities.retain(|request| {
            !matches!(
                request.capability,
                PluginCapability::ApprovalDecode | PluginCapability::ApprovalRespond
            )
        });
    });
    includes(
        &without_grants,
        FindingCode::EffectWithoutCapability,
        "interprets approval requests and answers them",
    );
}

/// KR-REQ-12.06: the places the host reads a conversation and a turn out of a stream are checked
/// against the table that routes the messages.
#[test]
fn kr_req_12_06_an_observation_names_places_inside_messages_the_table_routes() {
    let mut no_messages = server_table();
    no_messages.messages = None;
    no_messages.decision_response = None;
    refused(&no_messages, "names no message members");

    let mut unrouted = server_table();
    observation(&mut unrouted).selections[0].method = method("thread.resume");
    refused(&unrouted, "which the table does not route");

    // A selection is a request of the terminal's, and a turn is a notification of the application's.
    let mut backwards = server_table();
    observation(&mut backwards).selections[0].method = method("turn.started");
    refused(&backwards, "the table routes it the other way");
    let mut also_backwards = server_table();
    observation(&mut also_backwards)
        .turn_started
        .as_mut()
        .expect("a start")
        .method = method("thread.start");
    refused(&also_backwards, "the table routes it the other way");

    // The reply is read inside the table's result member, a message's parameters inside its own.
    let mut reply_in_params = server_table();
    observation(&mut reply_in_params).selections[0].thread = path(&["params", "thread", "id"]);
    refused(&reply_in_params, "not inside the table's result member");
    let mut turn_in_result = server_table();
    observation(&mut turn_in_result)
        .turn_ended
        .as_mut()
        .expect("an end")
        .turn = path(&["result", "turn", "id"]);
    refused(&turn_in_result, "not inside the table's params member");

    // A method the table classifies as unsupported is one the host does not carry, so it cannot be
    // read as the place a conversation is named.
    let mut unsupported = server_table();
    for entry in &mut unsupported.methods {
        if entry.method.as_str() == "thread.start" {
            entry.class = MethodClass::Unsupported;
        }
    }
    refused(&unsupported, "classifies as unsupported");

    let mut two_roles = server_table();
    observation(&mut two_roles).leaves[0].method = method("turn.started");
    refused(&two_roles, "a method has one role");

    let mut one_place = server_table();
    observation(&mut one_place)
        .turn_started
        .as_mut()
        .expect("a start")
        .turn = path(&["params", "threadId"]);
    refused(&one_place, "overlapping places");

    let mut start_and_end = server_table();
    let ended = observation(&mut start_and_end)
        .turn_ended
        .as_mut()
        .expect("an end");
    ended.method = method("turn.started");
    refused(&start_and_end, "both the start and the end of a turn");
}

/// KR-REQ-12.06: the conditions under which a selection route's request starts a thread the
/// terminal never shows are checked when the table is read. A list of conditions, a place and a list
/// of values are bounded, and a table that breaks a bound is refused with a message of its own: it
/// is not read as one that states no condition, which would make every request of the route a
/// selection, and not as one whose condition can never be met.
#[test]
fn kr_req_12_06_the_conditions_of_a_hidden_request_are_checked_when_the_table_is_read() {
    let condition = |names: &[&str], values: Vec<ConditionValue>| RequestCondition {
        place: path(names),
        values,
    };
    let text = |value: &str| ConditionValue::Text(value.to_owned());
    let with = |conditions: Vec<RequestCondition>| {
        let mut table = server_table();
        observation(&mut table).selections[0].hidden_when = conditions;
        table
    };

    let fits = with(vec![
        condition(
            &["params", "ephemeral"],
            vec![ConditionValue::Boolean(true)],
        ),
        condition(&["params", "threadSource"], vec![text("system")]),
        condition(
            &["params", "depth"],
            vec![ConditionValue::Integer(
                kr_plugin_sdk::scalars::SafeInt::new(1).expect("an integer"),
            )],
        ),
    ]);
    // A table that states the member needs a range that starts at the version it arrived in.
    let report = validate_with(&fits, |manifest| {
        manifest.sdk_range = ">=0.1.7, <0.2.0".parse().expect("a range");
    });
    assert!(report.is_valid(), "{:?}", report.findings);

    let many = with(
        (0..=MAX_REQUEST_CONDITIONS)
            .map(|n| condition(&["params", &format!("member{n}")], vec![text("x")]))
            .collect(),
    );
    refused(&many, "conditions for the requests of thread.start");

    let none = with(vec![condition(&["params", "threadSource"], Vec::new())]);
    refused(&none, "lists 0 values");

    let crowded = with(vec![condition(
        &["params", "threadSource"],
        (0..=MAX_REQUEST_CONDITIONS)
            .map(|n| text(&format!("source{n}")))
            .collect(),
    )]);
    refused(&crowded, "lists 9 values");

    // A place is read in the request's parameters: one in the reply never matches a request, and a
    // condition on the request's own method would hide every request of the route.
    let in_reply = with(vec![condition(
        &["result", "thread", "ephemeral"],
        vec![ConditionValue::Boolean(true)],
    )]);
    refused(
        &in_reply,
        "not inside the table's params member of the request",
    );
    let on_method = with(vec![condition(&["method"], vec![text("thread/start")])]);
    refused(
        &on_method,
        "not inside the table's params member of the request",
    );

    // A place of the parameters alone holds an object, which no string, boolean or integer equals.
    let whole = with(vec![condition(&["params"], vec![text("system")])]);
    refused(&whole, "reads the whole params member");

    let nowhere = with(vec![condition(&[], vec![text("system")])]);
    refused(&nowhere, "a field path with 0 segments");

    let deep = with(vec![condition(
        &["params", "a", "b", "c", "d", "e", "f", "g", "h"],
        vec![text("system")],
    )]);
    refused(&deep, "a field path with 9 segments");
}

/// KR-REQ-12.12: the core's operations a table spells are the only requests the host writes of its
/// own, so each is a routed mutation to the application with a template that holds exactly the
/// values the core has for it.
#[test]
fn kr_req_12_12_an_operation_is_a_routed_mutation_with_a_template_that_fits_it() {
    let hole = |name: &str| serde_json::json!({ "$": name });

    let mut unrouted = server_table();
    operations(&mut unrouted)
        .turn_cancel
        .as_mut()
        .expect("a cancel")
        .method = method("turn.unrouted");
    refused(&unrouted, "which the table does not route");

    let mut backwards = server_table();
    operations(&mut backwards)
        .turn_cancel
        .as_mut()
        .expect("a cancel")
        .method = method("turn.started");
    refused(&backwards, "routes from the application to the host");

    let mut not_a_mutation = server_table();
    operations(&mut not_a_mutation)
        .turn_cancel
        .as_mut()
        .expect("a cancel")
        .method = method("status.read");
    refused(&not_a_mutation, "does not classify as a mutation");

    let mut one_method = server_table();
    let submit = operations(&mut one_method)
        .prompt_submit
        .clone()
        .expect("a submit");
    operations(&mut one_method).prompt_queue = Some(submit);
    refused(&one_method, "could not tell which it sends");

    let mut none = server_table();
    *operations(&mut none) = Operations::default();
    refused(&none, "declares none");

    let mut not_an_object = server_table();
    operations(&mut not_an_object)
        .turn_cancel
        .as_mut()
        .expect("a cancel")
        .params = serde_json::json!([]);
    refused(&not_an_object, "are not an object");

    // A hole is a whole value naming one of three things, and nothing else.
    let mut unknown_hole = server_table();
    operations(&mut unknown_hole)
        .turn_cancel
        .as_mut()
        .expect("a cancel")
        .params = serde_json::json!({ "threadId": hole("thread_id"), "turnId": hole("turn") });
    refused(&unknown_hole, "is a hole");
    let mut hole_with_more = server_table();
    operations(&mut hole_with_more)
        .turn_cancel
        .as_mut()
        .expect("a cancel")
        .params = serde_json::json!({
        "threadId": hole("thread_id"),
        "turnId": { "$": "turn_id", "extra": 1 },
    });
    refused(&hole_with_more, "is a hole");

    let mut no_thread = server_table();
    operations(&mut no_thread)
        .turn_cancel
        .as_mut()
        .expect("a cancel")
        .params = serde_json::json!({ "turnId": hole("turn_id") });
    refused(&no_thread, "does not fill in thread_id");
    let mut no_turn = server_table();
    operations(&mut no_turn)
        .turn_cancel
        .as_mut()
        .expect("a cancel")
        .params = serde_json::json!({ "threadId": hole("thread_id") });
    refused(&no_turn, "does not fill in turn_id");
    let mut no_text = server_table();
    operations(&mut no_text)
        .prompt_submit
        .as_mut()
        .expect("a submit")
        .params = serde_json::json!({ "threadId": hole("thread_id") });
    refused(&no_text, "does not fill in text");
    let mut surplus_text = server_table();
    operations(&mut surplus_text)
        .turn_cancel
        .as_mut()
        .expect("a cancel")
        .params = serde_json::json!({
        "threadId": hole("thread_id"),
        "turnId": hole("turn_id"),
        "reason": hole("text"),
    });
    refused(&surplus_text, "fills in text, which it has no value for");
    let mut surplus_turn = server_table();
    operations(&mut surplus_turn)
        .prompt_submit
        .as_mut()
        .expect("a submit")
        .params = serde_json::json!({
        "threadId": hole("thread_id"),
        "turnId": hole("turn_id"),
        "text": hole("text"),
    });
    refused(&surplus_turn, "fills in turn_id, which it has no value for");

    // The template is bounded.
    let mut deep = server_table();
    let mut nested =
        serde_json::json!({ "threadId": hole("thread_id"), "turnId": hole("turn_id") });
    for _ in 0..9 {
        nested = serde_json::json!({ "inner": nested });
    }
    operations(&mut deep)
        .turn_cancel
        .as_mut()
        .expect("a cancel")
        .params = nested;
    refused(&deep, "nests deeper than 8 levels");
    let mut wide = server_table();
    operations(&mut wide)
        .turn_cancel
        .as_mut()
        .expect("a cancel")
        .params = serde_json::json!({
        "threadId": hole("thread_id"),
        "turnId": hole("turn_id"),
        "pad": vec![0_u8; 70],
    });
    refused(&wide, "the most is 64");
    let mut long = server_table();
    operations(&mut long)
        .turn_cancel
        .as_mut()
        .expect("a cancel")
        .params = serde_json::json!({
        "threadId": hole("thread_id"),
        "turnId": hole("turn_id"),
        "pad": "x".repeat(300),
    });
    refused(&long, "over 256 bytes");
    let mut control = server_table();
    operations(&mut control)
        .turn_cancel
        .as_mut()
        .expect("a cancel")
        .params = serde_json::json!({
        "threadId": hole("thread_id"),
        "turnId": hole("turn_id"),
        "pad": "a\nb",
    });
    refused(&control, "holds a control character");
    // The name of a member is a literal of the frame like any text in it.
    let mut long_name = server_table();
    operations(&mut long_name)
        .turn_cancel
        .as_mut()
        .expect("a cancel")
        .params = serde_json::json!({
        "threadId": hole("thread_id"),
        "turnId": hole("turn_id"),
        "x".repeat(300): null,
    });
    refused(&long_name, "over 256 bytes");
    let mut control_name = server_table();
    operations(&mut control_name)
        .turn_cancel
        .as_mut()
        .expect("a cancel")
        .params = serde_json::json!({
        "threadId": hole("thread_id"),
        "turnId": hole("turn_id"),
        "a\nb": null,
    });
    refused(&control_name, "holds a control character");

    // A reply names its turn inside the result member the table names.
    let mut reply_in_params = server_table();
    operations(&mut reply_in_params)
        .prompt_submit
        .as_mut()
        .expect("a submit")
        .reply_turn = Some(path(&["params", "turn", "id"]));
    refused(&reply_in_params, "not inside the table's result member");

    // The members the template and the reply are read by come from the table.
    let mut no_messages = server_table();
    no_messages.messages = None;
    no_messages.decision_response = None;
    no_messages.observation = None;
    refused(&no_messages, "operations are written as requests");
}

/// The range a package states when it contributes files, which is the first SDK that sends them.
const SENDS_FILES: &str = ">=0.1.12, <0.2.0";

fn hole(name: &str) -> serde_json::Value {
    serde_json::json!({ "$": name })
}

/// What one file is written as in a prompt's `input`.
fn image_item() -> serde_json::Value {
    serde_json::json!({ "type": "localImage", "path": hole("attachment_path") })
}

fn files_into(names: &[&str]) -> AttachmentRoute {
    AttachmentRoute {
        into: path(names),
        item: image_item(),
    }
}

fn submit(table: &mut ConnectorManifest) -> &mut OperationRoute {
    operations(table)
        .prompt_submit
        .as_mut()
        .expect("a submission")
}

/// The server table with a prompt submission that appends the prompt's files to its `input`.
fn attaching_table() -> ConnectorManifest {
    let mut table = server_table();
    submit(&mut table).attachments = Some(files_into(&["input"]));
    table
}

/// A table that routes the queue as well, so every operation that could carry files is declared.
fn queueing_table() -> ConnectorManifest {
    let mut table = server_table();
    table.routes.push(route(
        "turn.queue",
        "turn/queue",
        RouteDirection::HostToUpstream,
    ));
    table
        .methods
        .push(classified("turn.queue", MethodClass::Mutation));
    let queued = OperationRoute {
        method: method("turn.queue"),
        ..submit(&mut table).clone()
    };
    operations(&mut table).prompt_queue = Some(queued);
    table
}

fn contribution(insertion: AttachmentInsertion) -> AttachmentContribution {
    AttachmentContribution {
        accepted_media_types: vec!["image/png".to_owned()],
        max_bytes: U64::new(1024 * 1024),
        max_count: Count::new(4),
        insertion,
        external_destination: Nullable::null(),
    }
}

/// Validates `table` in a package whose range is `range`, with the manifest's contribution of
/// files as given.
fn validated_in(
    table: &ConnectorManifest,
    range: &str,
    contributes: Option<AttachmentInsertion>,
) -> Report {
    validate_with(table, |manifest| {
        manifest.sdk_range = VersionRange::parse(range).expect("a range");
        manifest.attachments = contributes
            .map(contribution)
            .map_or_else(Nullable::null, Nullable::some);
    })
}

/// A table in a package that states the range that sends files and contributes none.
fn attached(table: &ConnectorManifest) -> Report {
    validated_in(table, SENDS_FILES, None)
}

/// Whether a table in that package is refused with a finding that says `says`. The case asserts it,
/// so that a failure is reported at the case's own assertion.
fn attached_refused(table: &ConnectorManifest, says: &str) -> bool {
    includes(&attached(table), FindingCode::ConnectorTableInvalid, says)
}

/// KR-REQ-12.29: a table says where the files of a prompt go, as an array of the prompt's own
/// parameters and one value to write for each file, and a table that says it validates and reads
/// back as written.
#[test]
fn kr_req_12_29_a_table_that_routes_a_prompts_files_validates_and_reads_back_as_written() {
    let table = attaching_table();
    let report = attached(&table);
    assert!(report.is_valid(), "{:?}", report.findings);
    let written = serde_json::to_value(&table).expect("the table serialises");
    assert_eq!(
        written["operations"]["prompt_submit"]["attachments"]["item"],
        image_item()
    );
    let back: ConnectorManifest = serde_json::from_value(written).expect("it reads back");
    assert_eq!(back, table);
    // A route that carries no files is written with the bytes it had before the member existed.
    assert!(
        serde_json::to_value(server_table()).expect("the table serialises")["operations"]
            ["prompt_submit"]
            .get("attachments")
            .is_none(),
        "the member is left out when absent"
    );
    assert_eq!(
        serde_json::to_value(&*submit(&mut server_table())).expect("the route serialises"),
        serde_json::json!({
            "method": "turn.start",
            "params": {
                "threadId": { "$": "thread_id" },
                "input": [{ "type": "text", "text": { "$": "text" } }],
            },
            "reply_turn": { "segments": [
                { "type": "member", "name": "result" },
                { "type": "member", "name": "turn" },
                { "type": "member", "name": "id" },
            ] },
        })
    );
}

/// KR-REQ-12.29: the array the files go into is one the operation's parameters hold, named by
/// member names from their root and by no index.
#[test]
fn kr_req_12_29_the_files_go_into_an_array_the_parameters_hold() {
    let mut absent = attaching_table();
    submit(&mut absent).attachments = Some(files_into(&["files"]));
    assert!(attached_refused(
        &absent,
        "which its parameters do not hold"
    ));

    let mut a_hole = attaching_table();
    submit(&mut a_hole).attachments = Some(files_into(&["threadId"]));
    assert!(attached_refused(&a_hole, "which is not an array"));

    let mut an_object = attaching_table();
    submit(&mut an_object).params = serde_json::json!({
        "threadId": hole("thread_id"),
        "text": hole("text"),
        "input": {},
    });
    assert!(attached_refused(&an_object, "which is not an array"));

    let mut indexed = attaching_table();
    submit(&mut indexed).attachments = Some(AttachmentRoute {
        into: FieldPath {
            segments: vec![
                FieldSegment::Member {
                    name: "input".to_owned(),
                },
                FieldSegment::Index { index: 0 },
            ],
        },
        item: image_item(),
    });
    assert!(attached_refused(&indexed, "an index segment"));

    // A member without a name is not one, even where the parameters hold an array under that name.
    let mut unnamed = attaching_table();
    submit(&mut unnamed).params = serde_json::json!({
        "threadId": hole("thread_id"),
        "text": hole("text"),
        "": [],
    });
    submit(&mut unnamed).attachments = Some(files_into(&[""]));
    assert!(attached_refused(&unnamed, "an unnamed member"));

    let mut none = attaching_table();
    submit(&mut none).attachments = Some(files_into(&[]));
    assert!(attached_refused(&none, "the range is 1 to 8"));
    let mut too_long = attaching_table();
    submit(&mut too_long).attachments = Some(files_into(&["a"; 9]));
    assert!(attached_refused(&too_long, "the range is 1 to 8"));
}

/// KR-REQ-12.29: what one file is written as is an object that holds the path hole once and no
/// other hole.
#[test]
fn kr_req_12_29_a_file_is_written_as_an_object_with_the_path_hole_once() {
    let mut no_hole = attaching_table();
    submit(&mut no_hole)
        .attachments
        .as_mut()
        .expect("files")
        .item = serde_json::json!({ "type": "localImage" });
    assert!(attached_refused(&no_hole, "holds attachment_path 0 times"));

    let mut two_holes = attaching_table();
    submit(&mut two_holes)
        .attachments
        .as_mut()
        .expect("files")
        .item =
        serde_json::json!({ "path": hole("attachment_path"), "again": hole("attachment_path") });
    assert!(attached_refused(
        &two_holes,
        "holds attachment_path 2 times"
    ));

    let mut another_hole = attaching_table();
    submit(&mut another_hole)
        .attachments
        .as_mut()
        .expect("files")
        .item = serde_json::json!({ "path": hole("attachment_path"), "thread": hole("thread_id") });
    assert!(attached_refused(&another_hole, "no other hole"));

    // A list that holds exactly one valid hole is still not an object.
    let mut a_list = attaching_table();
    submit(&mut a_list)
        .attachments
        .as_mut()
        .expect("files")
        .item = serde_json::json!([hole("attachment_path")]);
    assert!(attached_refused(
        &a_list,
        "attachments item is not an object"
    ));
    let mut a_text = attaching_table();
    submit(&mut a_text)
        .attachments
        .as_mut()
        .expect("files")
        .item = serde_json::json!("x");
    assert!(attached_refused(
        &a_text,
        "attachments item is not an object"
    ));

    // The hole is not the item: the item is an object that holds it.
    let mut the_hole = attaching_table();
    submit(&mut the_hole)
        .attachments
        .as_mut()
        .expect("files")
        .item = hole("attachment_path");
    assert!(attached_refused(
        &the_hole,
        "attachments item is the hole itself"
    ));
}

/// KR-REQ-12.29: the path hole belongs to the item of a file and nowhere else, so it is not one
/// a template needs and a template that holds it elsewhere has no value to write there.
#[test]
fn kr_req_12_29_the_path_hole_is_the_items_alone() {
    let mut in_the_parameters = attaching_table();
    submit(&mut in_the_parameters).params = serde_json::json!({
        "threadId": hole("thread_id"),
        "input": [{ "type": "text", "text": { "$": "text" } }, hole("attachment_path")],
    });
    assert!(attached_refused(
        &in_the_parameters,
        "fills in attachment_path, which it has no value for",
    ));

    let mut in_a_cancellation = attaching_table();
    operations(&mut in_a_cancellation)
        .turn_cancel
        .as_mut()
        .expect("a cancel")
        .params = serde_json::json!({
        "threadId": hole("thread_id"),
        "turnId": hole("turn_id"),
        "path": hole("attachment_path"),
    });
    assert!(attached_refused(
        &in_a_cancellation,
        "fills in attachment_path, which it has no value for",
    ));

    // Without the member a template that holds the hole is refused the same way.
    let mut without_a_route = server_table();
    submit(&mut without_a_route).params = serde_json::json!({
        "threadId": hole("thread_id"),
        "input": [{ "type": "text", "text": { "$": "text" } }, hole("attachment_path")],
    });
    assert!(includes(
        &validated(&without_a_route),
        FindingCode::ConnectorTableInvalid,
        "fills in attachment_path, which it has no value for",
    ));
}

/// KR-REQ-12.29: a file's value is counted where it lands: one level below the array it is
/// appended to, so the path to the array and the value together stay inside the template's depth.
#[test]
fn kr_req_12_29_a_file_is_counted_at_the_depth_where_it_lands() {
    let nested = |levels: usize| {
        let mut array = serde_json::json!([]);
        for _ in 0..levels {
            array = serde_json::json!({ "m": array });
        }
        let mut table = server_table();
        submit(&mut table).params = serde_json::json!({
            "threadId": hole("thread_id"),
            "text": hole("text"),
            "m": array["m"],
        });
        submit(&mut table).attachments = Some(files_into(&vec!["m"; levels]));
        table
    };
    // Six members to the array: the array is at depth 6, the value at 7, and its path at 8.
    let report = attached(&nested(6));
    assert!(report.is_valid(), "{:?}", report.findings);
    // Seven: the value is at 8 and what it holds at 9, which the template does not reach.
    assert!(attached_refused(
        &nested(7),
        "attachments item: the template nests deeper than 8 levels",
    ));
}

/// KR-REQ-12.29: what a file is written as counts toward the template's size with the rest of
/// the operation's template.
#[test]
fn kr_req_12_29_a_file_counts_toward_the_templates_values() {
    let padded = |zeros: usize| {
        let mut table = attaching_table();
        submit(&mut table).params = serde_json::json!({
            "threadId": hole("thread_id"),
            "input": [{ "type": "text", "text": { "$": "text" } }],
            "pad": vec![0_u8; zeros],
        });
        table
    };
    // The template holds 6 values and the padding's list and its zeros; the file's value adds 3.
    let report = attached(&padded(54));
    assert!(report.is_valid(), "{:?}", report.findings);
    assert!(attached_refused(
        &padded(55),
        "with its attachments item holds"
    ));
    // The padding alone is within the bound at that size, so the file's value is what tips it.
    let mut alone = server_table();
    submit(&mut alone).params = serde_json::json!({
        "threadId": hole("thread_id"),
        "input": [{ "type": "text", "text": { "$": "text" } }],
        "pad": vec![0_u8; 55],
    });
    assert!(attached(&alone).is_valid());
    // Its literals are bounded like the rest of the template's.
    let mut long = attaching_table();
    submit(&mut long).attachments.as_mut().expect("files").item = serde_json::json!({
        "type": "x".repeat(300),
        "path": hole("attachment_path"),
    });
    assert!(attached_refused(&long, "over 256 bytes"));
}

/// KR-REQ-12.29: only the prompt's submission carries files; a queue, a steer and a cancellation
/// are refused a route for them.
#[test]
fn kr_req_12_29_only_a_prompt_submission_routes_files() {
    let mut queue = queueing_table();
    operations(&mut queue)
        .prompt_queue
        .as_mut()
        .expect("a queue")
        .attachments = Some(files_into(&["input"]));
    assert!(attached_refused(&queue, "which only prompt_submit carries"));

    let mut steer = server_table();
    operations(&mut steer)
        .turn_steer
        .as_mut()
        .expect("a steer")
        .attachments = Some(files_into(&["input"]));
    assert!(attached_refused(&steer, "which only prompt_submit carries"));

    let mut cancel = server_table();
    let cancelling = operations(&mut cancel)
        .turn_cancel
        .as_mut()
        .expect("a cancel");
    cancelling.params = serde_json::json!({
        "threadId": hole("thread_id"),
        "turnId": hole("turn_id"),
        "input": [],
    });
    cancelling.attachments = Some(files_into(&["input"]));
    assert!(attached_refused(
        &cancel,
        "which only prompt_submit carries"
    ));
}

/// KR-REQ-12.29: a package that contributes files states a range that starts at the first SDK that
/// sends them. The manifest is held to it whether or not its table routes them, so a table without
/// the route is what shows this check and not the table's.
#[test]
fn kr_req_12_29_a_package_that_contributes_files_needs_an_sdk_that_sends_them() {
    let table = server_table();
    for contributes in [
        AttachmentInsertion::NativeComposer,
        AttachmentInsertion::TerminalDraftPath,
    ] {
        for range in [
            ">=0.1.1, <0.2.0",
            ">=0.1.7, <0.2.0",
            ">=0.1.10, <0.2.0",
            ">=0.1.11, <0.2.0",
        ] {
            let report = validated_in(&table, range, Some(contributes));
            assert!(includes(
                &report,
                FindingCode::AttachmentWithoutCapability,
                "admits an SDK version below it",
            ));
        }
        let prerelease = validated_in(&table, ">=0.1.12-alpha, <0.2.0", Some(contributes));
        assert!(includes(
            &prerelease,
            FindingCode::AttachmentWithoutCapability,
            "has a prerelease part",
        ));
        let report = validated_in(&table, SENDS_FILES, Some(contributes));
        assert!(!holds_the_range_finding(&report), "{:?}", report.findings);
    }
    // A package that contributes no files is not held to it.
    let none = validated_in(&table, ">=0.1.7, <0.2.0", None);
    assert!(!holds_the_range_finding(&none), "{:?}", none.findings);
}

/// Whether a report holds the finding about the range of a package that contributes files.
fn holds_the_range_finding(report: &Report) -> bool {
    report.findings.iter().any(|finding| {
        finding.code == FindingCode::AttachmentWithoutCapability
            && finding.detail.contains("sdk_range")
    })
}

/// KR-REQ-12.29: a table that routes files is held to the same range on its own, whether or not
/// the manifest contributes any.
#[test]
fn kr_req_12_29_a_table_that_routes_files_needs_an_sdk_that_sends_them() {
    let table = attaching_table();
    for range in [
        ">=0.1.1, <0.2.0",
        ">=0.1.7, <0.2.0",
        ">=0.1.10, <0.2.0",
        ">=0.1.11, <0.2.0",
    ] {
        assert!(includes(
            &validated_in(&table, range, None),
            FindingCode::ConnectorTableInvalid,
            "OperationRoute.attachments, which arrived at SDK 0.1.12",
        ));
    }
    assert!(includes(
        &validated_in(&table, ">=0.1.12-alpha, <0.2.0", None),
        FindingCode::ConnectorTableInvalid,
        "has a prerelease part",
    ));
    assert!(validated_in(&table, SENDS_FILES, None).is_valid());
    // A table that routes none is not held to it.
    assert!(
        !validated_in(&server_table(), ">=0.1.7, <0.2.0", None)
            .findings
            .iter()
            .any(|finding| finding.detail.contains("OperationRoute.attachments"))
    );
}

/// KR-REQ-12.29: a manifest that declares an upload to the upstream has a table whose prompt
/// carries the files, since the host sends no other route. An action of the attachment class is
/// not one: the host refuses a declarative action's attachment.
#[test]
fn kr_req_12_29_an_upload_to_the_upstream_has_a_route_in_the_table() {
    let says = "routes none";
    let upload = Some(AttachmentInsertion::UpstreamUpload);
    assert!(includes(
        &validated_in(&server_table(), SENDS_FILES, upload),
        FindingCode::ConnectorTableInvalid,
        says,
    ));
    // The table that routes the files satisfies it.
    let routed = validated_in(&attaching_table(), SENDS_FILES, upload);
    assert!(routed.is_valid(), "{:?}", routed.findings);
    // An action of the attachment class does not.
    let with_action = validate_with(&server_table(), |manifest| {
        manifest.sdk_range = VersionRange::parse(SENDS_FILES).expect("a range");
        manifest.attachments = Nullable::some(contribution(AttachmentInsertion::UpstreamUpload));
        let mut action = manifest.actions[0].clone();
        action.id = ActionName::new("draft.attach").expect("an action name");
        action.effect = EffectClass::UpstreamAttachment;
        manifest.actions.push(action);
    });
    assert!(includes(
        &with_action,
        FindingCode::ConnectorTableInvalid,
        says
    ));
    // The other two ways to reach a draft state no route here.
    for other in [
        AttachmentInsertion::NativeComposer,
        AttachmentInsertion::TerminalDraftPath,
    ] {
        assert!(
            !validated_in(&server_table(), SENDS_FILES, Some(other))
                .findings
                .iter()
                .any(|finding| finding.detail.contains(says))
        );
    }
}

/// The range a package states when its table routes the agent's own words, which is the first SDK
/// that reads them.
const READS_WORDS: &str = ">=0.1.13, <0.2.0";

/// The server table with a route that reports a completed item with its whole text, picked as the
/// agent's message by the item's type.
fn speaking_table() -> ConnectorManifest {
    let mut table = server_table();
    table.routes.push(route(
        "item.completed",
        "item/completed",
        RouteDirection::UpstreamToHost,
    ));
    table
        .methods
        .push(classified("item.completed", MethodClass::Observation));
    observation(&mut table).agent_message = Some(AgentMessageRoute {
        method: method("item.completed"),
        when: vec![RequestCondition {
            place: path(&["params", "item", "type"]),
            values: vec![ConditionValue::Text("agentMessage".to_owned())],
        }],
        thread: path(&["params", "threadId"]),
        message: path(&["params", "item", "id"]),
        text: path(&["params", "item", "text"]),
    });
    table
}

fn speaking(table: &mut ConnectorManifest) -> &mut AgentMessageRoute {
    observation(table)
        .agent_message
        .as_mut()
        .expect("a route for the agent's words")
}

/// Asserts that a table in a package of the right range is refused with a finding that says
/// `says`.
fn words_refused(table: &ConnectorManifest, says: &str) {
    let report = validated_in(table, READS_WORDS, None);
    assert!(
        includes(&report, FindingCode::ConnectorTableInvalid, says),
        "no table finding says {says:?}: {:?}",
        report.findings
    );
}

/// Whether a table in a package of the right range is refused with a finding that says `says`, for
/// a case that asserts it in its own body.
fn words_are_refused(table: &ConnectorManifest, says: &str) -> bool {
    includes(
        &validated_in(table, READS_WORDS, None),
        FindingCode::ConnectorTableInvalid,
        says,
    )
}

#[test]
fn a_table_that_routes_the_agents_words_validates_and_reads_back_as_written() {
    let report = validated_in(&speaking_table(), READS_WORDS, None);
    assert!(report.is_valid(), "{:?}", report.findings);
    let written = serde_json::to_value(speaking_table()).expect("the table serialises");
    let back: ConnectorManifest = serde_json::from_value(written).expect("it reads back");
    assert_eq!(back, speaking_table());
    // A table that states none is written with the same bytes as before.
    let plain = serde_json::to_value(server_table()).expect("the table serialises");
    assert!(plain["observation"].get("agent_message").is_none());
}

/// The words are the application's own report of a completed item, so the route is held to a
/// method that travels from the application alone and reports without changing anything, and the
/// three places it reads each hold a string inside the notification's parameters.
#[test]
fn the_route_of_the_agents_words_is_an_inbound_observation_with_places_that_hold_strings() {
    for direction in [
        RouteDirection::HostToUpstream,
        RouteDirection::Bidirectional,
    ] {
        let mut table = speaking_table();
        table
            .routes
            .iter_mut()
            .find(|route| route.method == method("item.completed"))
            .expect("the method is routed")
            .direction = direction;
        assert!(
            words_are_refused(
                &table,
                "as an agent's message, and the table routes it the other way",
            ),
            "a route that goes {direction:?} is refused for the agent's message"
        );
    }
    for class in [
        MethodClass::Mutation,
        MethodClass::Credential,
        MethodClass::Unsupported,
    ] {
        let mut table = speaking_table();
        table
            .methods
            .iter_mut()
            .find(|entry| entry.method == method("item.completed"))
            .expect("the method is classified")
            .class = class;
        assert!(
            words_are_refused(&table, "does not classify it as an observation"),
            "a method of the class {class:?} is refused for the agent's message"
        );
    }
    let mut unclassified = speaking_table();
    unclassified
        .methods
        .retain(|entry| entry.method != method("item.completed"));
    assert!(
        words_are_refused(&unclassified, "does not classify it as an observation"),
        "a method the table does not classify is refused for the agent's message"
    );

    let mut unrouted = speaking_table();
    speaking(&mut unrouted).method = method("item.elsewhere");
    words_refused(&unrouted, "which the table does not route");

    let mut shared = speaking_table();
    speaking(&mut shared).method = method("turn.completed");
    words_refused(&shared, "a method has one role");

    let mut outside = speaking_table();
    speaking(&mut outside).text = path(&["result", "text"]);
    words_refused(&outside, "which is not inside the table's params member");

    let mut whole = speaking_table();
    speaking(&mut whole).thread = path(&["params"]);
    words_refused(&whole, "at the whole params member");

    let mut overlapping = speaking_table();
    let thread = speaking(&mut overlapping).thread.clone();
    speaking(&mut overlapping).message = thread;
    words_refused(&overlapping, "at overlapping places");
}

#[test]
fn the_conditions_that_pick_the_agents_message_are_bounded_and_can_be_met() {
    let condition = |names: &[&str], values: Vec<ConditionValue>| RequestCondition {
        place: path(names),
        values,
    };
    let text = |value: &str| ConditionValue::Text(value.to_owned());

    let mut many = speaking_table();
    speaking(&mut many).when = (0..=MAX_REQUEST_CONDITIONS)
        .map(|_| condition(&["params", "item", "type"], vec![text("agentMessage")]))
        .collect();
    words_refused(&many, "the most is");

    let mut outside = speaking_table();
    speaking(&mut outside).when = vec![condition(&["result", "type"], vec![text("agentMessage")])];
    words_refused(&outside, "which is not inside the table's params member");

    let mut whole = speaking_table();
    speaking(&mut whole).when = vec![condition(&["params"], vec![text("agentMessage")])];
    words_refused(&whole, "so it can never be met");

    let mut empty = speaking_table();
    speaking(&mut empty).when = vec![condition(&["params", "item", "type"], Vec::new())];
    words_refused(&empty, "lists 0 values");

    // No condition picks every item the method reports, which the table states on purpose.
    let mut none = speaking_table();
    speaking(&mut none).when = Vec::new();
    assert!(validated_in(&none, READS_WORDS, None).is_valid());
}

/// A table that selects no thread, or routes no start or end of a turn, binds no thread to read the
/// words of and takes no privacy mark where a turn starts, so it states no route for them.
#[test]
fn the_route_of_the_agents_words_needs_a_selection_and_both_ends_of_a_turn() {
    let mut no_selection = speaking_table();
    observation(&mut no_selection).selections.clear();
    words_refused(&no_selection, "no thread is bound to read the words of");

    let mut no_start = speaking_table();
    observation(&mut no_start).turn_started = None;
    words_refused(&no_start, "no thread is bound to read the words of");

    let mut no_end = speaking_table();
    observation(&mut no_end).turn_ended = None;
    words_refused(&no_end, "no thread is bound to read the words of");
}

#[test]
fn a_table_that_routes_the_agents_words_needs_an_sdk_that_reads_them() {
    let table = speaking_table();
    for range in [">=0.1.1, <0.2.0", ">=0.1.7, <0.2.0", ">=0.1.12, <0.2.0"] {
        assert!(includes(
            &validated_in(&table, range, None),
            FindingCode::ConnectorTableInvalid,
            "Observation.agent_message, which arrived at SDK 0.1.13",
        ));
    }
    assert!(includes(
        &validated_in(&table, ">=0.1.13-alpha, <0.2.0", None),
        FindingCode::ConnectorTableInvalid,
        "has a prerelease part",
    ));
    assert!(validated_in(&table, READS_WORDS, None).is_valid());
    // A table that routes none is not held to it.
    assert!(
        !validated_in(&server_table(), ">=0.1.7, <0.2.0", None)
            .findings
            .iter()
            .any(|finding| finding.detail.contains("Observation.agent_message"))
    );
}
