//! The method groups: agent state, the five agent mutations, the plugin action call and the
//! adapter checkpoint.

use kr_plugin_sdk::effect::ActionDeclaration;
use kr_protocol::actor::ActorIngress;
use kr_protocol::agent::{
    AgentApprovalRespondParams, AgentCancelParams, AgentCapabilitiesParams, AgentCommandsParams,
    AgentMutationTarget, AgentPromptParams, AgentSnapshotParams, AgentSteerParams,
    PluginActionInvokeParams, PromptText,
};
use kr_protocol::authority::{AuthorityDecision, EffectClass};
use kr_protocol::broker::{
    ActionName, ActionProvenance, BrokerGrant, BrokerGrants, DecodedProjection, DecodingTrust,
    InstanceCapabilityIdentity, InstanceCapabilityRecord, InstanceCapabilityState,
    InstanceEvidenceSource, InstanceInvalidation, IntegrationMode, OfferedDecision,
};
use kr_protocol::error::ErrorCode;
use kr_protocol::gateway::{
    DeclarativeEntry, DeclarativeTable, NativeFraming, NativeMethodClass, PendingState,
    RichMethodTable, RichOperation,
};
use kr_protocol::identity::{ProcessStartIdentity, ProcessStartSource};
use kr_protocol::ids::{
    ActorId, AgentBindingRevision, AgentTurnId, ApplicationInstanceId, BrokerBindingId,
    CapabilityId, CapabilityRevision, GatewayConnectionId, GrantId, MethodTableVersion, PluginId,
    PublisherId, SessionId, StreamCursor, UpstreamMethod, UpstreamRequestId,
};
use kr_protocol::method::{Method, MethodVersion, decide};
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::{Bytes, Digest256, Nullable, TimestampMs, U64, Uuid};
use kr_protocol::semantic::MAX_SEMANTIC_SNAPSHOT_BYTES;
use kr_worker::persistence::JournalHealth;

mod common;
use kr_worker::broker::{
    Broker, BrokerError, BrokerTransport, Caller, Credential, GrantLowerBound, HistoryKind,
    ManagedProcess, PendingTransmission, TransportHandle, UpstreamBody, UpstreamDispatch,
    UpstreamOutcome, UpstreamRequest, command, subject,
};

const CREDENTIAL: [u8; 32] = [9; 32];

/// What `plugin.action.invoke` does once the draft has been read and the component has prepared
/// its effect: the admission, the validation of the effect against it, and the transmission.
async fn invoke_prepared(
    broker: &Broker,
    params: &PluginActionInvokeParams,
    draft: Option<kr_worker::broker::DraftSnapshot>,
    effect: &kr_protocol::broker::PreparedEffect,
    now: TimestampMs,
) -> Result<kr_protocol::agent::PluginActionInvokeResult, BrokerError> {
    let admitted = broker.admit_plugin_action(&caller(), binding(), params, draft, now)?;
    broker.validate_effect(&admitted, effect)?;
    record_plugin_action(broker, &admitted)?.settled().await
}

/// Carries one admitted plugin action to its transport, as the worker's service does once the
/// session boundary is over.
fn record_plugin_action(
    broker: &Broker,
    admitted: &kr_worker::broker::MutationAdmission,
) -> Result<kr_worker::broker::ActionInFlight, BrokerError> {
    let taken = broker.take_plugin_action(admitted)?;
    let (dispatch, request) = taken.transmission();
    Ok(taken.submitted(dispatch.submit(&request)?))
}

fn session() -> SessionId {
    SessionId::new(Uuid::from_bytes([1; 16]))
}

fn instance() -> ApplicationInstanceId {
    ApplicationInstanceId::new(Uuid::from_bytes([2; 16]))
}

fn binding() -> BrokerBindingId {
    BrokerBindingId::new(Uuid::from_bytes([9; 16]))
}

fn caller() -> Caller {
    Caller {
        actor_id: ActorId::new("device-1").expect("valid"),
        grant_id: Some(GrantId::new(Uuid::from_bytes([7; 16]))),
        ingress: kr_protocol::actor::ActorIngress::LocalIpc,
        device_id: None,
    }
}

fn method(name: &str) -> UpstreamMethod {
    UpstreamMethod::new(name).expect("valid")
}

fn capability(name: &str) -> CapabilityId {
    CapabilityId::new(name).expect("valid")
}

fn process_identity() -> ProcessStartIdentity {
    ProcessStartIdentity::new(41, ProcessStartSource::MacosProcBsdInfo, 900)
}

fn managed() -> ManagedProcess {
    ManagedProcess::new(
        instance(),
        process_identity(),
        TransportHandle {
            transport: BrokerTransport::PrivateSocket,
            application_instance_id: instance(),
            executable_digest: Digest256::from_bytes([3; 32]),
            process: process_identity(),
        },
        Credential::from_bytes(CREDENTIAL),
        TimestampMs::new(1),
    )
}

fn trust() -> DecodingTrust {
    DecodingTrust {
        plugin_id: PluginId::new("kalareach.codex").expect("valid"),
        publisher_id: PublisherId::new("kalareach").expect("valid"),
        package_digest: Digest256::from_bytes([5; 32]),
        methods: [method("session/request_permission")].into_iter().collect(),
        schema_versions: ["kr-approval/1".to_owned()].into_iter().collect(),
        max_decisions: U64::new(4),
        may_encode_response: true,
        granted_at: TimestampMs::new(1),
    }
}

fn projection() -> DecodedProjection {
    DecodedProjection {
        schema_version: "kr-approval/1".to_owned(),
        summary: "the agent wants to write a file".to_owned(),
        decisions: vec![
            OfferedDecision {
                option_id: "allow".to_owned(),
                label: "Allow".to_owned(),
            },
            OfferedDecision {
                option_id: "deny".to_owned(),
                label: "Deny".to_owned(),
            },
        ],
    }
}

fn package() -> PluginId {
    PluginId::new("kalareach.codex").expect("valid")
}

/// The installed package this suite's tables are pinned with and its bindings run.
fn installed() -> kr_worker::broker::PackageIdentity {
    kr_worker::broker::PackageIdentity {
        plugin_id: PluginId::new("kalareach.codex").expect("valid"),
        publisher_id: PublisherId::new("kalareach").expect("valid"),
        package_digest: Digest256::from_bytes([5; 32]),
    }
}

fn table() -> DeclarativeTable {
    let mut table = DeclarativeTable {
        plugin_id: PluginId::new("kalareach.codex").expect("valid"),
        publisher_id: PublisherId::new("kalareach").expect("valid"),
        table_version: MethodTableVersion::new(1),
        upstream_protocol_version: "1".to_owned(),
        digest: Digest256::from_bytes([1; 32]),
        framing: NativeFraming::JsonLines,
        request_id_field: "id".to_owned(),
        response_id_field: "id".to_owned(),
        method_field: "method".to_owned(),
        params_field: "params".to_owned(),
        result_field: "result".to_owned(),
        error_field: "error".to_owned(),
        entries: vec![DeclarativeEntry {
            method: method("session/request_permission"),
            class: NativeMethodClass::Mutation,
            expects_response: true,
            approval_option_field: Nullable::some("option_id".to_owned()),
            reverse: Nullable::null(),
        }],
    };
    table.digest = table.canonical_digest().expect("encodable");
    table
}

fn rich() -> RichMethodTable {
    RichMethodTable {
        table_version: MethodTableVersion::new(1),
        upstream_protocol_version: "1".to_owned(),
        entries: vec![kr_protocol::gateway::RichMethodEntry {
            method: method("session/cancel"),
            class: NativeMethodClass::Mutation,
            required_right: ActionRight::AgentCancel,
            operation: Nullable::some(RichOperation::TurnCancel),
            provenance: ActionProvenance::UpstreamTypedRpc,
        }],
    }
}

fn evidence(name: &str, state: InstanceCapabilityState) -> InstanceCapabilityRecord {
    InstanceCapabilityRecord {
        capability_id: capability(name),
        capability_version: "1".to_owned(),
        application_instance_id: instance(),
        identity: InstanceCapabilityIdentity::default(),
        revision: CapabilityRevision::new(1),
        state,
        source: InstanceEvidenceSource::HostProbe,
        invalidated_by: [InstanceInvalidation::BindingChanged].into_iter().collect(),
        disabled_reason: if state.is_usable() {
            Nullable::null()
        } else {
            Nullable::some("this installation cannot do it".to_owned())
        },
        observed_at: TimestampMs::new(1),
    }
}

fn target(revision: u64) -> AgentMutationTarget {
    AgentMutationTarget {
        subject: subject(session(), instance()),
        binding_revision: AgentBindingRevision::new(revision),
    }
}

/// A transport that records what it was asked to carry, and answers as an upstream would.
///
/// It is what a connector supplies in the product: section 12's bundled adapters are the plugins
/// repository's, and each drives its own upstream. What this establishes here is that the broker
/// actually hands the operation over rather than reporting it as applied.
#[derive(Debug, Default)]
struct RecordingUpstream {
    submitted: std::sync::Mutex<Vec<UpstreamRequest>>,
    refuse: bool,
}

impl RecordingUpstream {
    fn submitted(&self) -> Vec<UpstreamRequest> {
        self.submitted
            .lock()
            .expect("the record is not poisoned")
            .clone()
    }
}

impl UpstreamDispatch for RecordingUpstream {
    fn admit(&self, _request: &kr_worker::broker::UpstreamRequest) -> Result<(), BrokerError> {
        Ok(())
    }

    fn submit(&self, request: &UpstreamRequest) -> Result<PendingTransmission, BrokerError> {
        self.submitted
            .lock()
            .expect("the record is not poisoned")
            .push(request.clone());
        if self.refuse {
            return Err(BrokerError::UpstreamUnavailable {
                detail: "the framing connection ended".to_owned(),
            });
        }
        Ok(PendingTransmission::settled(Ok(UpstreamOutcome {
            upstream_request_id: Some(UpstreamRequestId::new("upstream-1").expect("valid")),
            turn_id: request.turn_id.clone(),
            provenance: ActionProvenance::UpstreamTypedRpc,
        })))
    }
}

/// The digest of the parameters every invocation in this suite is made with.
///
/// A plan is checked against the arguments that will execute, so a test that supplies a hash of
/// its own is testing nothing: this is what the host itself computes.
fn arguments_digest() -> Digest256 {
    Digest256::from_bytes(kr_cbor::sha256(b"{}"))
}

/// A transport that will not admit the operation it is offered.
///
/// A connector whose qualified tables name no method for an operation is this: the refusal
/// belongs to admission, before anything is claimed or marked.
#[derive(Debug, Default)]
struct RefusingUpstream;

impl UpstreamDispatch for RefusingUpstream {
    fn admit(&self, _request: &kr_worker::broker::UpstreamRequest) -> Result<(), BrokerError> {
        Err(BrokerError::UnsupportedCapability {
            detail: "this upstream names no method for it".to_owned(),
        })
    }

    fn submit(
        &self,
        _request: &kr_worker::broker::UpstreamRequest,
    ) -> Result<kr_worker::broker::PendingTransmission, BrokerError> {
        panic!("a transport that admits nothing is never asked to carry anything")
    }
}

/// A broker with every capability the agent mutations need, and a transport that records.
fn agent_broker_with(upstream: std::sync::Arc<RecordingUpstream>) -> Broker {
    agent_broker_sharing(upstream, JournalHealth::shared())
}

/// The same, reading a session's journal condition.
fn agent_broker_sharing(
    upstream: std::sync::Arc<RecordingUpstream>,
    health: std::sync::Arc<JournalHealth>,
) -> Broker {
    let broker = agent_broker_on(health);
    broker
        .bind_dispatch(instance(), std::sync::Arc::clone(&upstream) as _)
        .expect("the transport is bound");
    // An answer goes out on the connection whose resource it resolves, so the connection has its
    // own transport as well as the instance.
    broker.bind_connection_dispatch(GatewayConnectionId::new(1), upstream);
    broker
}

/// A broker with every capability the agent mutations need.
fn agent_broker() -> Broker {
    agent_broker_on(JournalHealth::shared())
}

/// The same, reading a given journal condition.
fn agent_broker_on(health: std::sync::Arc<JournalHealth>) -> Broker {
    let broker = Broker::open(None, session(), health).expect("the broker opens");
    broker
        .register_instance(instance(), IntegrationMode::Gateway, None, Some(managed()))
        .expect("the instance is registered");
    broker
        .bind_descriptor(
            binding(),
            instance(),
            PluginId::new("kalareach.codex").expect("valid"),
            PublisherId::new("kalareach").expect("valid"),
            Digest256::from_bytes([5; 32]),
            BrokerGrants::granted([
                BrokerGrant::UpstreamAction,
                BrokerGrant::ApprovalInterpreter,
            ]),
            Some(trust()),
            TimestampMs::new(1),
        )
        .expect("the binding is recorded");
    broker
        .pin_table(instance(), installed(), table(), rich())
        .expect("the installed tables are pinned");
    broker
        .open_native_connection(
            instance(),
            &CREDENTIAL,
            &process_identity(),
            &package(),
            "1",
        )
        .expect("the native connection is authenticated");
    for name in RECORDED_CAPABILITIES {
        broker
            .record_capability(evidence(name, InstanceCapabilityState::QualifiedAvailable))
            .expect("recorded");
    }
    broker
}

/// The capabilities [`agent_broker_with`] records as available.
const RECORDED_CAPABILITIES: [&str; 5] = [
    "agent.prompt",
    "agent.prompt.queue",
    "agent.steer",
    "agent.cancel",
    "agent.approval",
];

/// Records every capability [`agent_broker_with`] recorded as not usable, at the next revision, so
/// that an action which names one is refused by the record's own recheck.
fn make_every_capability_unusable(broker: &Broker) {
    for name in RECORDED_CAPABILITIES {
        let mut withdrawn = evidence(name, InstanceCapabilityState::NotTested);
        withdrawn.revision = CapabilityRevision::new(2);
        broker.record_capability(withdrawn).expect("recorded");
    }
}

/// KR-REQ-23.39: an agent read names the exact instance, carries the capability evidence it was
/// answered under, and says what the history filter withheld and whether a range was evicted.
///
/// The `session.view` half is the method registry's, and the assertion below reads it from there
/// rather than restating it.
#[test]
fn kr_req_23_39_an_agent_read_names_the_instance_carries_its_evidence_and_reports_what_was_withheld()
 {
    let broker = agent_broker();
    broker
        .set_commands(
            instance(),
            vec![command("/new", "start a new conversation", "none")],
        )
        .expect("the commands are recorded");
    for index in 1..=5 {
        broker
            .observe(
                instance(),
                HistoryKind::Notification,
                &format!("entry {index}"),
                TimestampMs::new(index),
            )
            .expect("observed");
    }

    // Every agent-state method requires `session.view` and names the exact instance.
    for method in [
        Method::AgentCapabilities,
        Method::AgentSnapshot,
        Method::AgentCommands,
    ] {
        let AuthorityDecision::Listed(entry) = decide(
            method.as_str(),
            MethodVersion::V1,
            ActorIngress::PairedDevice,
        ) else {
            panic!("{} is listed", method.as_str());
        };
        assert_eq!(entry.effect, EffectClass::Read);
        assert!(
            entry.required_rights.iter().any(|required| matches!(
                required.authority,
                kr_protocol::authority::RequiredAuthority::Right {
                    right: ActionRight::SessionView
                }
            )),
            "{} requires session.view",
            method.as_str()
        );
        assert!(
            entry
                .resource_selectors
                .contains(&kr_protocol::authority::ResourceSelectorKind::ApplicationInstance),
            "{} names the exact instance",
            method.as_str()
        );
        assert_eq!(
            entry.history_filter,
            kr_protocol::authority::HistoryFilter::GrantLowerBound,
            "{} applies the shared history filter",
            method.as_str()
        );
    }

    let capabilities = broker
        .agent_capabilities(&AgentCapabilitiesParams {
            subject: subject(session(), instance()),
        })
        .expect("the read succeeds");
    assert_eq!(
        capabilities
            .capabilities
            .record(&capability("agent.prompt"))
            .expect("the evidence is carried with the answer")
            .state,
        InstanceCapabilityState::QualifiedAvailable
    );
    assert_eq!(
        capabilities.binding.binding_revision,
        AgentBindingRevision::new(1)
    );

    let commands = broker
        .agent_commands(&AgentCommandsParams {
            subject: subject(session(), instance()),
        })
        .expect("the read succeeds");
    assert_eq!(commands.commands.len(), 1);
    assert_eq!(commands.commands[0].name, "/new");

    // The filter's lower bound is applied, and the answer says how much it withheld.
    let filtered = broker
        .agent_snapshot(
            &AgentSnapshotParams {
                subject: subject(session(), instance()),
                from_node: Nullable::null(),
            },
            &GrantLowerBound {
                from: StreamCursor::new(4),
            },
            kr_protocol::limits::MAX_CONTROL_FRAME_LEN,
        )
        .expect("the read succeeds");
    assert_eq!(filtered.entries.len(), 2);
    assert_eq!(filtered.withheld_entries.get(), 3);
    assert!(!filtered.history_gap);

    // A read of another session's instance is refused rather than answered.
    let elsewhere = broker.agent_capabilities(&AgentCapabilitiesParams {
        subject: subject(SessionId::new(Uuid::from_bytes([9; 16])), instance()),
    });
    assert!(elsewhere.is_err());
}

/// The history scope of a grant that reaches back to `bound_ms`, or reaches no retained history
/// when that is `None`.
fn history_from(bound_ms: Option<u64>, live_screen: bool) -> kr_protocol::grant::HistoryScope {
    kr_protocol::grant::HistoryScope {
        lower_bound_ms: Nullable(bound_ms.map(TimestampMs::new)),
        include_live_screen: live_screen,
        named_questions: kr_protocol::scalars::CanonicalSet::from_iter([]),
        named_approvals: kr_protocol::scalars::CanonicalSet::from_iter([]),
    }
}

/// How many entries an `agent.snapshot` read under `scope` says it withheld, over a history that
/// holds one entry at each of `observed_ms`.
fn told_as_withheld(
    scope: kr_worker::history_filter::ViewerScope,
    observed_ms: &[u64],
) -> (usize, u64) {
    let broker = agent_broker();
    for (index, at_ms) in observed_ms.iter().enumerate() {
        broker
            .observe(
                instance(),
                HistoryKind::Notification,
                &format!("entry {index}"),
                TimestampMs::new(*at_ms),
            )
            .expect("observed");
    }
    let answer = broker
        .agent_snapshot(
            &AgentSnapshotParams {
                subject: subject(session(), instance()),
                from_node: Nullable::null(),
            },
            &kr_worker::history_filter::HistoryFilter::new(scope),
            kr_protocol::limits::MAX_CONTROL_FRAME_LEN,
        )
        .expect("the read succeeds");
    (answer.entries.len(), answer.withheld_entries.get())
}

/// A device whose history is bounded is told how many entries the policy withheld
/// inside its history, and not how many the bound withheld, which would say how much history
/// there is from before the bound. The grant here carries no `session.view`, so the policy
/// withholds what lies inside the bound: one entry is told of, and the two before the bound are
/// not. The control is the owner, who reaches every entry and is told none were withheld.
#[test]
fn a_bounded_device_is_told_only_what_the_policy_withheld_inside_its_history() {
    let without_session_view = kr_worker::history_filter::ViewerScope::from_history(
        &history_from(Some(300), false),
        false,
    );
    assert_eq!(
        told_as_withheld(without_session_view, &[100, 200, 400]),
        (0, 1),
        "two entries from before the bound are not told, the one inside it is"
    );
    assert_eq!(
        told_as_withheld(
            kr_worker::history_filter::ViewerScope::owner(),
            &[100, 200, 400]
        ),
        (3, 0),
        "the owner reaches every entry"
    );
}

/// An entry from before the bound is the bound's whether or not the grant carries
/// `session.view`, so it is withheld for the bound and is not counted. A device that reads
/// with `session.view` and one without are told the same of what came before their history.
#[test]
fn an_entry_from_before_the_bound_is_not_counted_with_or_without_session_view() {
    for session_view in [true, false] {
        let scope = kr_worker::history_filter::ViewerScope::from_history(
            &history_from(Some(300), false),
            session_view,
        );
        assert_eq!(
            told_as_withheld(scope, &[100, 200]),
            (0, 0),
            "session view {session_view}: what came before the bound is not told"
        );
    }
}

/// A grant that reaches no retained history is told no count
/// of the entries off its visible screen, because the worker holds no start for it and cannot tell
/// the entries from before the grant's start from those after it.
#[test]
fn a_grant_with_no_retained_history_is_told_no_count_of_what_is_off_its_screen() {
    for live_screen in [true, false] {
        let scope = kr_worker::history_filter::ViewerScope::from_history(
            &history_from(None, live_screen),
            true,
        );
        assert_eq!(
            told_as_withheld(scope, &[100, 200, 400]),
            (0, 0),
            "live screen {live_screen}: nothing is admitted and none of it is counted"
        );
    }
}

/// KR-REQ-23.40 and KR-REQ-12.06: the five agent mutations carry the rights the method registry
/// names for them, and every one of them refuses a revision that is not the one in force.
#[tokio::test]
async fn kr_req_23_40_the_five_mutations_carry_the_registrys_rights_and_check_their_binding() {
    let upstream = std::sync::Arc::new(RecordingUpstream::default());
    let broker = agent_broker_with(std::sync::Arc::clone(&upstream));

    // Five methods, and the rights the registry requires of them are not one right repeated.
    let rights: Vec<ActionRight> = [
        Method::AgentPromptSubmit,
        Method::AgentPromptQueue,
        Method::AgentTurnSteer,
        Method::AgentTurnCancel,
        Method::AgentApprovalRespond,
    ]
    .into_iter()
    .map(|method| {
        let AuthorityDecision::Listed(entry) = decide(
            method.as_str(),
            MethodVersion::V1,
            ActorIngress::PairedDevice,
        ) else {
            panic!("{} is listed", method.as_str());
        };
        assert_eq!(entry.effect, EffectClass::Write);
        match entry.required_rights[0].authority {
            kr_protocol::authority::RequiredAuthority::Right { right } => right,
            ref other => panic!("{} requires a named right, not {other:?}", method.as_str()),
        }
    })
    .collect();
    assert_eq!(
        rights,
        vec![
            ActionRight::AgentPrompt,
            ActionRight::AgentPrompt,
            ActionRight::AgentPrompt,
            ActionRight::AgentCancel,
            ActionRight::AgentApprovalRespond,
        ]
    );
    let distinct: std::collections::BTreeSet<ActionRight> = rights.iter().copied().collect();
    assert_eq!(
        distinct.len(),
        3,
        "prompt, cancel and approval are distinct"
    );

    // Each one applies at the revision in force.
    let prompt = AgentPromptParams {
        target: target(1),
        draft_id: Nullable::null(),
        text: Nullable::some(PromptText::new("hello").expect("valid")),
    };
    let applied = broker
        .agent_prompt(&caller(), &prompt, None, false, TimestampMs::new(20))
        .await
        .expect("the prompt applies");
    assert_eq!(applied.binding_revision, AgentBindingRevision::new(1));
    assert_eq!(applied.provenance, ActionProvenance::UpstreamTypedRpc);
    assert_eq!(
        applied.upstream_request_id.as_ref().map(|id| id.as_str()),
        Some("upstream-1"),
        "the answer names what the upstream called it"
    );
    // A turn starts, which a prompt submitted now would not queue behind: the rest act on it.
    broker
        .set_turn(instance(), Some(AgentTurnId::new("turn-1").expect("valid")))
        .expect("a turn is running");
    broker
        .agent_prompt(&caller(), &prompt, None, true, TimestampMs::new(21))
        .await
        .expect("and so does a queued one");
    broker
        .agent_steer(
            &caller(),
            &AgentSteerParams {
                target: target(1),
                turn_id: AgentTurnId::new("turn-1").expect("valid"),
                text: PromptText::new("try the other file").expect("valid"),
            },
            TimestampMs::new(22),
        )
        .await
        .expect("the steer applies to the turn that is running");
    broker
        .agent_cancel(
            &caller(),
            &AgentCancelParams {
                target: target(1),
                turn_id: AgentTurnId::new("turn-1").expect("valid"),
            },
            TimestampMs::new(23),
        )
        .await
        .expect("the cancellation applies");

    // Each of those reached the upstream, with the operation it was for.
    let submitted: Vec<kr_protocol::gateway::RichOperation> = upstream
        .submitted()
        .into_iter()
        .map(|request| request.operation)
        .collect();
    assert_eq!(
        submitted,
        vec![
            kr_protocol::gateway::RichOperation::PromptSubmit,
            kr_protocol::gateway::RichOperation::PromptQueue,
            kr_protocol::gateway::RichOperation::TurnSteer,
            kr_protocol::gateway::RichOperation::TurnCancel,
        ],
        "a mutation that reports success is one that reached the upstream"
    );

    // An instance with nothing bound to carry its operations refuses rather than reporting them
    // as applied.
    let unreachable = agent_broker();
    assert!(
        unreachable
            .agent_prompt(&caller(), &prompt, None, false, TimestampMs::new(20))
            .await
            .is_err(),
        "a prompt with no transport is refused, not applied"
    );

    // A turn that is not the one running is refused rather than redirected.
    assert!(
        broker
            .agent_cancel(
                &caller(),
                &AgentCancelParams {
                    target: target(1),
                    turn_id: AgentTurnId::new("turn-9").expect("valid"),
                },
                TimestampMs::new(23),
            )
            .await
            .is_err()
    );

    // The conversation changes. Everything prepared against the old revision is stale.
    broker
        .advance_binding(instance(), None, TimestampMs::new(10))
        .expect("the selected thread changed");
    let stale = broker
        .agent_prompt(&caller(), &prompt, None, false, TimestampMs::new(20))
        .await
        .expect_err("a prompt prepared against the old conversation is stale");
    assert_eq!(stale.code(), ErrorCode::StaleSession);

    // And a prompt that names neither a draft nor text, or both, is an argument failure.
    assert!(
        broker
            .agent_prompt(
                &caller(),
                &AgentPromptParams {
                    target: target(2),
                    draft_id: Nullable::null(),
                    text: Nullable::null(),
                },
                None,
                false,
                TimestampMs::new(24),
            )
            .await
            .is_err()
    );
}

/// KR-REQ-12.04: what the broker observes of an agent is read back only for its own instance and
/// session, and every read and operation is bound to the upstream execution that owns the instance
/// and to the turn it runs.
///
/// * The instance: two instances in one session each read back only what was observed of them,
///   and an instance this worker does not hold is neither observed nor read.
/// * The session: a read or a mutation naming the same instance under another session is refused.
/// * The execution owner: a conversation one instance owns cannot be selected by another, and a
///   request observed before the owner changed is not interpreted after it, while one observed
///   after it is, in the new source generation.
/// * The turn: the binding reports the turn the upstream said is running, an operation naming
///   another turn is refused, the one naming it carries it to the upstream, and a change of owner
///   leaves no turn running for a later operation to name.
///
/// Every snapshot names the binding it was read under: the owner's revision, its thread and its
/// turn, each as it stood at the read, and one instance's change leaves the other's as it was.
///
/// KR-REQ-12.24: a second instance that selects a conversation the first owns is refused with
/// `ConversationAlreadyLive`, and a request observed before the owner changed is not interpreted
/// afterwards. Both instances belong to one session and run against a recording stand-in for the
/// upstream; no other process and no other backend is shown.
#[tokio::test]
async fn kr_req_12_04_an_observation_is_bound_to_its_instance_owner_session_and_turn() {
    let upstream = std::sync::Arc::new(RecordingUpstream::default());
    let broker = agent_broker_with(std::sync::Arc::clone(&upstream));
    let other = ApplicationInstanceId::new(Uuid::from_bytes([4; 16]));
    broker
        .register_instance(other, IntegrationMode::Gateway, None, None)
        .expect("a second instance in the same session");
    let snapshot = |session_id: SessionId, application_instance_id: ApplicationInstanceId| {
        broker.agent_snapshot(
            &AgentSnapshotParams {
                subject: subject(session_id, application_instance_id),
                from_node: Nullable::null(),
            },
            &GrantLowerBound {
                from: StreamCursor::new(1),
            },
            kr_protocol::limits::MAX_CONTROL_FRAME_LEN,
        )
    };
    let texts = |application_instance_id: ApplicationInstanceId| -> Vec<String> {
        snapshot(session(), application_instance_id)
            .expect("the read succeeds")
            .entries
            .into_iter()
            .map(|entry| entry.text)
            .collect()
    };
    // The binding a snapshot of one instance names: the owner's revision, its thread and its turn.
    let read_under = |application_instance_id: ApplicationInstanceId| {
        let binding = snapshot(session(), application_instance_id)
            .expect("the read succeeds")
            .binding;
        (
            binding.binding_revision,
            binding.thread_id.0,
            binding.turn_id.0,
        )
    };

    // The instance.
    broker
        .observe(
            instance(),
            HistoryKind::Notification,
            "said by the first",
            TimestampMs::new(2),
        )
        .expect("observed");
    broker
        .observe(
            other,
            HistoryKind::Notification,
            "said by the second",
            TimestampMs::new(3),
        )
        .expect("observed");
    assert_eq!(texts(instance()), ["said by the first"]);
    assert_eq!(texts(other), ["said by the second"]);
    for each in [instance(), other] {
        assert_eq!(read_under(each), (AgentBindingRevision::new(1), None, None));
    }
    let absent = ApplicationInstanceId::new(Uuid::from_bytes([6; 16]));
    assert!(matches!(
        broker.observe(
            absent,
            HistoryKind::Notification,
            "said by nobody here",
            TimestampMs::new(4)
        ),
        Err(BrokerError::UnknownSubject { .. })
    ));
    assert!(matches!(
        snapshot(session(), absent),
        Err(BrokerError::UnknownSubject { .. })
    ));

    // The session.
    let elsewhere = SessionId::new(Uuid::from_bytes([8; 16]));
    assert!(snapshot(elsewhere, instance()).is_err());
    assert!(
        broker
            .agent_capabilities(&AgentCapabilitiesParams {
                subject: subject(elsewhere, instance()),
            })
            .is_err()
    );
    let foreign = broker
        .agent_prompt(
            &caller(),
            &AgentPromptParams {
                target: AgentMutationTarget {
                    subject: subject(elsewhere, instance()),
                    binding_revision: AgentBindingRevision::new(1),
                },
                draft_id: Nullable::null(),
                text: Nullable::some(PromptText::new("hello").expect("valid")),
            },
            None,
            false,
            TimestampMs::new(5),
        )
        .await
        .expect_err("a mutation naming another session is refused");
    assert_eq!(foreign.code(), ErrorCode::StaleSession);

    // The turn.
    let running = AgentTurnId::new("turn-1").expect("valid");
    broker
        .set_turn(instance(), Some(running.clone()))
        .expect("the upstream said a turn is running");
    let bound = broker
        .agent_capabilities(&AgentCapabilitiesParams {
            subject: subject(session(), instance()),
        })
        .expect("the read succeeds")
        .binding;
    assert_eq!(bound.turn_id, Nullable::some(running.clone()));
    assert_eq!(
        read_under(instance()),
        (AgentBindingRevision::new(1), None, Some(running.clone())),
        "a snapshot read in the turn names it"
    );
    assert_eq!(
        read_under(other),
        (AgentBindingRevision::new(1), None, None),
        "and the other instance runs no turn"
    );
    let steer = |turn_id: &AgentTurnId, revision: u64| AgentSteerParams {
        target: target(revision),
        turn_id: turn_id.clone(),
        text: PromptText::new("try the other file").expect("valid"),
    };
    let another = AgentTurnId::new("turn-2").expect("valid");
    let refused = broker
        .agent_steer(&caller(), &steer(&another, 1), TimestampMs::new(6))
        .await
        .expect_err("a turn that is not running is refused");
    assert_eq!(refused.code(), ErrorCode::DraftConflict);
    assert!(
        upstream.submitted().is_empty(),
        "nothing was carried for it"
    );
    broker
        .agent_steer(&caller(), &steer(&running, 1), TimestampMs::new(7))
        .await
        .expect("the steer applies to the turn that is running");
    let carried = upstream.submitted();
    assert_eq!(carried.len(), 1);
    assert_eq!(carried[0].application_instance_id, instance());
    assert_eq!(
        carried[0].turn_id.as_ref(),
        Some(&running),
        "the turn travels with the operation"
    );

    // The execution owner.
    let conversation = kr_protocol::ids::AgentThreadId::new("conversation-1").expect("valid");
    let before = broker
        .forward_native(
            GatewayConnectionId::new(1),
            br#"{"id":21,"method":"session/request_permission"}"#,
            TimestampMs::new(8),
        )
        .expect("forwarded")
        .1
        .expect("it expects a response");
    let revision = broker
        .advance_binding(instance(), Some(conversation.clone()), TimestampMs::new(9))
        .expect("the instance selects a conversation");
    assert_eq!(revision, AgentBindingRevision::new(2));
    assert!(matches!(
        broker.advance_binding(other, Some(conversation.clone()), TimestampMs::new(10)),
        Err(BrokerError::Launch(
            kr_protocol::broker::LaunchRefusal::ConversationAlreadyLive {
                application_instance_id
            }
        )) if application_instance_id == instance()
    ));
    assert!(matches!(
        broker.interpret(
            binding(),
            before.resource_id,
            projection(),
            None,
            TimestampMs::new(11),
        ),
        Err(BrokerError::PreconditionFailed { .. })
    ));
    let after = offered(&broker, "22", 12);
    assert!(after.source_generation.get() > 1, "{after:?}");
    assert_eq!(after.application_instance_id, instance());

    // The owner changed, so no turn is running: one named from before is refused at the new
    // revision rather than sent.
    let moved = broker
        .agent_capabilities(&AgentCapabilitiesParams {
            subject: subject(session(), instance()),
        })
        .expect("the read succeeds")
        .binding;
    assert_eq!(moved.binding_revision, AgentBindingRevision::new(2));
    assert_eq!(moved.thread_id, Nullable::some(conversation.clone()));
    assert_eq!(moved.turn_id, Nullable::null());
    assert_eq!(
        read_under(instance()),
        (AgentBindingRevision::new(2), Some(conversation), None),
        "a snapshot read after the owner changed names the new owner and no turn"
    );
    assert_eq!(
        read_under(other),
        (AgentBindingRevision::new(1), None, None),
        "and the other instance's binding is as it was"
    );
    let late = broker
        .agent_steer(&caller(), &steer(&running, 2), TimestampMs::new(13))
        .await
        .expect_err("the turn ended with the owner");
    assert_eq!(late.code(), ErrorCode::DraftConflict);
    assert_eq!(upstream.submitted().len(), 1, "nothing more was carried");
}

/// KR-REQ-12.04: an observation names the execution owner and the turn it was made under, so what
/// was observed under one owner or in one turn is never read as another's.
#[tokio::test]
async fn an_observation_names_the_owner_and_the_turn_it_was_made_under() {
    let broker = agent_broker();
    broker
        .set_turn(instance(), Some(AgentTurnId::new("turn-1").expect("valid")))
        .expect("a turn is running");
    broker
        .observe(
            instance(),
            HistoryKind::Notification,
            "said in the first owner's turn",
            TimestampMs::new(2),
        )
        .expect("observed");
    broker
        .advance_binding(instance(), None, TimestampMs::new(3))
        .expect("the owner changed");
    broker
        .observe(
            instance(),
            HistoryKind::Notification,
            "said under the second owner",
            TimestampMs::new(4),
        )
        .expect("observed");
    let read = broker
        .agent_snapshot(
            &AgentSnapshotParams {
                subject: subject(session(), instance()),
                from_node: Nullable::null(),
            },
            &GrantLowerBound {
                from: StreamCursor::new(1),
            },
            kr_protocol::limits::MAX_CONTROL_FRAME_LEN,
        )
        .expect("the read succeeds");
    for entry in &read.entries {
        let entry = serde_json::to_value(entry).expect("an entry");
        assert!(
            entry.get("binding_revision").is_some() && entry.get("turn_id").is_some(),
            "an entry names neither the owner nor the turn it was observed under, and is read under \
             {:?}: {entry}",
            read.binding
        );
    }
    // Each names the one it was observed under, not the one the read is made under.
    let observed: Vec<_> = read
        .entries
        .iter()
        .map(|entry| (entry.binding_revision, entry.turn_id.0.clone()))
        .collect();
    let turn = Some(AgentTurnId::new("turn-1").expect("valid"));
    assert_eq!(
        observed,
        [
            (AgentBindingRevision::new(1), turn.clone()),
            // The turn the owner was leaving is recorded as dropped, under the owner it ran in.
            (AgentBindingRevision::new(1), turn),
            (AgentBindingRevision::new(2), None),
        ],
        "the first was said in the first owner's turn, and the second under the owner that followed"
    );
    assert_eq!(read.binding.binding_revision, AgentBindingRevision::new(2));
}

/// KR-REQ-23.40: `agent.approval.respond` answers the exact pending resource, with a decision the
/// request actually offered, once.
#[tokio::test]
async fn kr_req_23_40_an_approval_answer_is_one_of_the_decisions_the_request_offered() {
    let upstream = std::sync::Arc::new(RecordingUpstream::default());
    let broker = agent_broker_with(std::sync::Arc::clone(&upstream));
    let body = r#"{"id":11,"method":"session/request_permission"}"#;
    let opaque = broker
        .forward_native(
            GatewayConnectionId::new(1),
            body.as_bytes(),
            TimestampMs::new(2),
        )
        .expect("forwarded")
        .1
        .expect("it expects a response");
    let resource = broker
        .interpret(
            binding(),
            opaque.resource_id,
            projection(),
            None,
            TimestampMs::new(3),
        )
        .expect("interpreted");

    let invented = broker
        .agent_approval_respond(
            &caller(),
            &AgentApprovalRespondParams {
                target: target(1),
                resource_id: resource.resource_id,
                option_id: "allow_always".to_owned(),
            },
            TimestampMs::new(4),
        )
        .await;
    assert!(
        invented.is_err(),
        "a decision the request never offered is not an answer this host encodes"
    );

    let (answered, admission) = broker
        .agent_approval_respond(
            &caller(),
            &AgentApprovalRespondParams {
                target: target(1),
                resource_id: resource.resource_id,
                option_id: "allow".to_owned(),
            },
            TimestampMs::new(5),
        )
        .await
        .expect("the answer is applied");
    assert_eq!(answered.state, PendingState::Resolved);
    assert_eq!(answered.resource_id, resource.resource_id);
    assert_eq!(
        answered.mutation.provenance,
        ActionProvenance::UpstreamTypedRpc
    );
    assert_eq!(
        admission.resource_id(),
        Some(resource.resource_id),
        "the admission names the resource it answered"
    );

    // And once.
    assert!(
        broker
            .agent_approval_respond(
                &caller(),
                &AgentApprovalRespondParams {
                    target: target(1),
                    resource_id: resource.resource_id,
                    option_id: "allow".to_owned(),
                },
                TimestampMs::new(6),
            )
            .await
            .is_err()
    );
}

/// KR-REQ-23.40 and KR-REQ-11.27: an approval answer that cannot be dispatched is refused by the
/// broker's own admission, which is what the service asks before it writes a receipt marker.
///
/// What this establishes is the broker's half. The receipt a refused answer leaves is the
/// service's, and `agent_service.rs` is where that is asserted.
#[test]
fn kr_req_23_40_an_approval_that_cannot_be_answered_is_refused_at_admission() {
    let upstream = std::sync::Arc::new(RecordingUpstream::default());
    let broker = agent_broker_with(std::sync::Arc::clone(&upstream));

    // One request with a deadline the upstream stated.
    let opaque = broker
        .forward_native(
            GatewayConnectionId::new(1),
            r#"{"id":11,"method":"session/request_permission"}"#.as_bytes(),
            TimestampMs::new(2),
        )
        .expect("forwarded")
        .1
        .expect("it expects a response");
    let resource = broker
        .interpret(
            binding(),
            opaque.resource_id,
            projection(),
            Some(TimestampMs::new(50)),
            TimestampMs::new(3),
        )
        .expect("interpreted");

    // A decision the interpretation never offered.
    assert!(
        broker
            .check_answerable(
                &target(1),
                resource.resource_id,
                "allow_always",
                TimestampMs::new(4)
            )
            .is_err()
    );
    // Past the upstream's own deadline, an answer would reach nothing.
    assert!(
        broker
            .check_answerable(
                &target(1),
                resource.resource_id,
                "allow",
                TimestampMs::new(51)
            )
            .is_err(),
        "an answer after the upstream's deadline is refused here, not discovered at dispatch"
    );
    // Inside it, the same answer is admissible.
    broker
        .check_answerable(
            &target(1),
            resource.resource_id,
            "allow",
            TimestampMs::new(5),
        )
        .expect("the decision was offered and the deadline has not passed");

    // The interpretation is only worth acting on while its decoder still holds the grant.
    broker
        .withdraw_grant(binding(), BrokerGrant::ApprovalInterpreter)
        .expect("the grant is withdrawn");
    assert!(
        broker
            .check_answerable(
                &target(1),
                resource.resource_id,
                "allow",
                TimestampMs::new(6)
            )
            .is_err(),
        "a withdrawn interpreter grant leaves nothing to act on"
    );
}

/// KR-REQ-23.30 and KR-REQ-12.08: `plugin.action.invoke` validates the registered action, the
/// grant, the effect class and the preconditions, and an action's capability is separate from the
/// observation beside it.
#[tokio::test]
async fn kr_req_23_30_a_plugin_action_validates_its_action_grant_effect_and_preconditions() {
    let upstream = std::sync::Arc::new(RecordingUpstream::default());
    let broker = agent_broker_with(std::sync::Arc::clone(&upstream));
    broker
        .register_actions(
            binding(),
            &[
                declared("prompt.submit", "upstream.prompt"),
                declared("draft.attach", "upstream.attachment"),
                declared("conversation.read", "observe"),
            ],
        )
        .expect("the actions are registered");

    // The effect a component would return for one action, as the broker receives it.
    let prepared = |action: &str, draft: Nullable<kr_protocol::ids::DraftId>| {
        kr_protocol::broker::PreparedEffect {
            action: ActionName::new(action).expect("valid"),
            class: EffectClass::Write,
            operation: if action == "draft.attach" {
                kr_protocol::broker::PreparedOperation::UpstreamAttachment
            } else {
                kr_protocol::broker::PreparedOperation::UpstreamSubmit
            },
            draft_id: draft,
            argument_hash: arguments_digest(),
        }
    };
    // The draft is read from the control daemon before the invocation is admitted, so what the
    // broker is given is the snapshot of it, or none.
    let invoke_with = |action: &str,
                       draft: Nullable<kr_protocol::ids::DraftId>,
                       snapshot: Option<kr_worker::broker::DraftSnapshot>| {
        let params = PluginActionInvokeParams {
            target: target(1),
            plugin_id: PluginId::new("kalareach.codex").expect("valid"),
            action: ActionName::new(action).expect("valid"),
            draft_id: draft,
            resource_id: Nullable::null(),
            parameters: Bytes::from(b"{}".to_vec()),
        };
        let effect = prepared(action, draft);
        let broker = &broker;
        async move { invoke_prepared(broker, &params, snapshot, &effect, TimestampMs::new(4)).await }
    };
    let invoke = |action: &str, draft: Nullable<kr_protocol::ids::DraftId>| {
        let snapshot = draft.0.map(|draft_id| kr_worker::broker::DraftSnapshot {
            attachment: None,
            draft_id,
            revision: kr_protocol::scalars::U64::new(1),
        });
        invoke_with(action, draft, snapshot)
    };

    let applied = invoke("prompt.submit", Nullable::null())
        .await
        .expect("a registered action runs");
    assert_eq!(applied.action.as_str(), "prompt.submit");

    // An action the package never registered.
    assert!(invoke("prompt.inject", Nullable::null()).await.is_err());

    // An action declared as a read, arriving on the write path.
    assert!(invoke("conversation.read", Nullable::null()).await.is_err());

    // An action that acts on a draft, with no draft named.
    let missing_draft = invoke("draft.attach", Nullable::null())
        .await
        .expect_err("a precondition the action declares is checked");
    assert_eq!(missing_draft.code(), ErrorCode::DraftConflict);

    // Naming one is not enough either: a draft nobody read is a precondition nobody has
    // established, and the action waits for it rather than being sent hopefully.
    let draft = kr_protocol::ids::DraftId::new(Uuid::from_bytes([4; 16]));
    let unread = invoke_with("draft.attach", Nullable::some(draft), None)
        .await
        .expect_err("a draft that was not read is not one to act on");
    assert_eq!(unread.code(), ErrorCode::DraftConflict);
    invoke("draft.attach", Nullable::some(draft))
        .await
        .expect("and it runs once the draft was read");
    // And what goes to the upstream names the revision the draft stood at when it was admitted,
    // not only the identifier: the identifier alone would denote whatever the draft holds by the
    // time the frame lands.
    let carried = upstream.submitted();
    let UpstreamBody::PluginAction {
        draft_id: carried_draft,
        draft_revision,
        ..
    } = &carried.last().expect("the action was carried").body
    else {
        panic!("a plugin action was carried");
    };
    assert_eq!(*carried_draft, Some(draft));
    assert_eq!(*draft_revision, Some(kr_protocol::scalars::U64::new(1)));

    // The grant is the binding's, not the action's wish: withdrawing it refuses the action.
    broker
        .withdraw_grant(binding(), BrokerGrant::UpstreamAction)
        .expect("the grant is withdrawn");
    let refusal = invoke("prompt.submit", Nullable::null())
        .await
        .expect_err("an action needs the grant it declares");
    assert!(matches!(refusal, BrokerError::Grant(_)));
    // And the same refusal is reachable before anything is marked, so it is a rejection rather
    // than an outcome nobody can establish.
    assert!(
        matches!(
            broker
                .check_invocable(
                    &caller(),
                    binding(),
                    &PluginActionInvokeParams {
                        target: target(1),
                        plugin_id: PluginId::new("kalareach.codex").expect("valid"),
                        action: ActionName::new("prompt.submit").expect("valid"),
                        draft_id: Nullable::null(),
                        resource_id: Nullable::null(),
                        parameters: Bytes::from(b"{}".to_vec()),
                    },
                    TimestampMs::new(25),
                )
                .expect_err("the withdrawn grant is found before the marker"),
            BrokerError::Grant(_)
        ),
        "the invocation's own authority is checked before the receipt marker"
    );

    // And the capability an action needs is separate from the observation beside it: withdrawing
    // the evidence refuses the action while the read still answers.
    let broker = agent_broker_with(std::sync::Arc::new(RecordingUpstream::default()));
    broker
        .register_actions(binding(), &[declared("prompt.submit", "upstream.prompt")])
        .expect("the actions are registered");
    make_every_capability_unusable(&broker);
    assert!(
        invoke_prepared(
            &broker,
            &PluginActionInvokeParams {
                target: target(1),
                plugin_id: PluginId::new("kalareach.codex").expect("valid"),
                action: ActionName::new("prompt.submit").expect("valid"),
                draft_id: Nullable::null(),
                resource_id: Nullable::null(),
                parameters: Bytes::from(b"{}".to_vec()),
            },
            None,
            &kr_protocol::broker::PreparedEffect {
                action: ActionName::new("prompt.submit").expect("valid"),
                class: EffectClass::Write,
                operation: kr_protocol::broker::PreparedOperation::UpstreamSubmit,
                draft_id: Nullable::null(),
                argument_hash: Digest256::from_bytes([8; 32]),
            },
            TimestampMs::new(6),
        )
        .await
        .is_err()
    );
    broker
        .agent_capabilities(&AgentCapabilitiesParams {
            subject: subject(session(), instance()),
        })
        .expect("the observation beside it still answers");
}

/// KR-REQ-24.24: a reader replays from the cursor it consumed and is given what came after it, and
/// an evicted range rebuilds from what is retained with a visible history gap. The cursor is the
/// reader's own: it asks for the node after the last it read.
#[test]
fn kr_req_24_24_a_replay_starts_after_the_consumed_cursor_and_an_eviction_shows_a_gap() {
    let broker = Broker::open(None, session(), JournalHealth::shared()).expect("the broker opens");
    broker
        .register_instance(instance(), IntegrationMode::Gateway, None, None)
        .expect("the instance is registered");
    let read = |from_node: Option<u64>| {
        broker
            .agent_snapshot(
                &AgentSnapshotParams {
                    subject: subject(session(), instance()),
                    from_node: from_node
                        .map_or_else(Nullable::null, |node| Nullable::some(U64::new(node))),
                },
                &GrantLowerBound {
                    from: StreamCursor::new(1),
                },
                1 << 20,
            )
            .expect("the snapshot is read")
    };
    for index in 1..=5 {
        broker
            .observe(
                instance(),
                HistoryKind::Notification,
                &format!("entry {index}"),
                TimestampMs::new(index),
            )
            .expect("observed");
    }
    let first = read(None);
    assert_eq!(first.entries.len(), 5);
    assert!(!first.history_gap);
    let consumed = first.entries.last().expect("an entry").node.get();

    // More is observed, and a reader that holds the cursor it consumed is given what came after it
    // and nothing before it.
    for index in 6..=8 {
        broker
            .observe(
                instance(),
                HistoryKind::Notification,
                &format!("entry {index}"),
                TimestampMs::new(index),
            )
            .expect("observed");
    }
    let next = read(Some(consumed + 1));
    let texts: Vec<&str> = next
        .entries
        .iter()
        .map(|entry| entry.text.as_str())
        .collect();
    assert_eq!(texts, ["entry 6", "entry 7", "entry 8"]);
    assert!(!next.history_gap);

    // An evicted range rebuilds from what is verifiably retained, and says there is a gap.
    for index in 9..=(kr_worker::broker::semantic::MAX_RETAINED_ENTRIES as u64 + 10) {
        broker
            .observe(
                instance(),
                HistoryKind::Notification,
                &format!("entry {index}"),
                TimestampMs::new(index),
            )
            .expect("observed");
    }
    let rebuilt = read(Some(consumed + 1));
    assert!(
        rebuilt.history_gap,
        "a range that was evicted is a visible gap, not a shorter answer"
    );
    assert!(!rebuilt.entries.is_empty());
}

/// KR-REQ-24.24: the history keeps a bounded text for each entry, so the entries it retains are
/// bounded in bytes by their number. An entry whose text is longer is kept cut at a character
/// boundary and says how many bytes it left out, so a cut text is never read as the whole of what
/// was said.
#[test]
fn kr_req_24_24_the_text_of_a_retained_entry_is_bounded_and_says_what_it_left_out() {
    let broker = Broker::open(None, session(), JournalHealth::shared()).expect("the broker opens");
    broker
        .register_instance(instance(), IntegrationMode::Gateway, None, None)
        .expect("the instance is registered");
    // Multi-byte text, so the cut has a character boundary to respect.
    let said = format!("a{}", "\u{e9}".repeat(400_000));
    broker
        .observe(
            instance(),
            HistoryKind::Notification,
            &said,
            TimestampMs::new(1),
        )
        .expect("observed");
    broker
        .observe(
            instance(),
            HistoryKind::Notification,
            "short",
            TimestampMs::new(2),
        )
        .expect("observed");
    let replay = broker
        .replay(
            instance(),
            None,
            &GrantLowerBound {
                from: StreamCursor::new(1),
            },
            MAX_SEMANTIC_SNAPSHOT_BYTES,
        )
        .expect("the replay succeeds");
    let [long, short] = replay.entries.as_slice() else {
        panic!("two entries were observed: {:?}", replay.entries.len());
    };
    let bound = kr_worker::broker::semantic::MAX_ENTRY_TEXT_BYTES;
    // The first byte is one, and every character after it is two, so the bound falls inside one.
    assert_eq!(
        long.text.len(),
        bound - 1,
        "the retained text stops at the last whole character within {bound}"
    );
    assert!(
        said.starts_with(&long.text),
        "what is kept is the start of it"
    );
    assert_eq!(
        long.omitted_text_bytes.get(),
        (said.len() - long.text.len()) as u64,
        "the entry says how much it left out"
    );
    assert_eq!(short.text, "short");
    assert_eq!(short.omitted_text_bytes.get(), 0);
}

/// KR-REQ-11.22 and KR-REQ-12.06: one broker admission carries every check a mutation depends on,
/// so nothing it checked can move before the answer is transmitted.
///
/// The admission is the only authority `dispatch_mutation` takes, and only the broker makes one.
/// What this establishes is that every refusal happens at the admission rather than during the
/// dispatch, and that the transport is taken there too: an admission is authority over a specific
/// upstream rather than permission to go and find one afterwards.
#[test]
fn kr_req_11_22_one_admission_carries_every_check_and_the_transport_it_will_use() {
    let upstream = std::sync::Arc::new(RecordingUpstream::default());
    let broker = agent_broker_with(std::sync::Arc::clone(&upstream));
    let prompt = AgentPromptParams {
        target: target(1),
        draft_id: Nullable::null(),
        text: Nullable::some(PromptText::new("hello").expect("valid")),
    };

    // The admission carries the prepared operation, the revision it was taken at and the
    // capability it was rechecked against.
    let admitted = broker
        .admit_prompt(&caller(), &prompt, None, false, TimestampMs::new(2))
        .expect("the prompt is admitted");
    assert_eq!(admitted.binding_revision(), AgentBindingRevision::new(1));
    assert_eq!(
        admitted.capability(),
        Some(&capability("agent.prompt")),
        "the admission names what it rechecked"
    );
    assert_eq!(
        admitted.operation(),
        kr_protocol::gateway::RichOperation::PromptSubmit
    );
    assert!(
        upstream.submitted().is_empty(),
        "admitting reaches no upstream"
    );

    // Nothing was transmitted until the admission was spent, and spending it is what reaches the
    // upstream.
    broker
        .dispatch_mutation(&admitted, TimestampMs::new(3))
        .expect("the admitted operation is carried");
    assert_eq!(upstream.submitted().len(), 1);

    // Every one of these is refused at the admission. A mutation that reaches `dispatch_mutation`
    // has already passed all of them, under one lock, at one moment.
    broker
        .suspend_rich_mutations(instance(), "a native selection could not be observed")
        .expect("suspended");
    let suspended = broker
        .admit_prompt(&caller(), &prompt, None, false, TimestampMs::new(4))
        .expect_err("a suspended instance admits nothing");
    assert_eq!(suspended.code(), ErrorCode::DraftConflict);
    broker.resume_rich_mutations(instance()).expect("resumed");

    let wrong_turn = broker
        .admit_steer(
            &caller(),
            &AgentSteerParams {
                target: target(1),
                turn_id: AgentTurnId::new("turn-9").expect("valid"),
                text: PromptText::new("try the other file").expect("valid"),
            },
            TimestampMs::new(5),
        )
        .expect_err("a turn that is not running is refused at the admission");
    assert_eq!(wrong_turn.code(), ErrorCode::DraftConflict);

    make_every_capability_unusable(&broker);
    let unusable = broker
        .admit_prompt(&caller(), &prompt, None, false, TimestampMs::new(7))
        .expect_err("an invalidated capability is refused at the admission");
    assert_eq!(unusable.code(), ErrorCode::UnsupportedCapability);

    // And an instance with nothing bound to carry its operations is refused before anything is
    // admitted, rather than discovered when the dispatch goes looking for a transport.
    let unreachable = agent_broker();
    let nothing = unreachable
        .admit_prompt(&caller(), &prompt, None, false, TimestampMs::new(8))
        .expect_err("no transport is bound");
    assert_eq!(nothing.code(), ErrorCode::UnsupportedCapability);

    // A stale revision is the admission's refusal too.
    let broker = agent_broker_with(std::sync::Arc::new(RecordingUpstream::default()));
    broker
        .advance_binding(instance(), None, TimestampMs::new(9))
        .expect("the selected thread changed");
    let stale = broker
        .admit_prompt(&caller(), &prompt, None, false, TimestampMs::new(10))
        .expect_err("a prompt prepared against the old conversation is stale");
    assert_eq!(stale.code(), ErrorCode::StaleSession);
}

/// A prompt the worker admits for submission is the session's intent, as its description facts
/// record it, clipped; a prompt that is refused at the admission, and one that names a draft
/// instead of carrying text, record none.
#[test]
fn a_prompt_the_worker_admits_is_the_sessions_intent_and_a_refused_one_is_not() {
    let broker = agent_broker_with(std::sync::Arc::new(RecordingUpstream::default()));
    let facts = kr_worker::description_facts::DescriptionFacts::new(
        false,
        kr_worker::privacy::PrivacyGeneration::new(0),
    );
    broker.set_description_facts(facts.clone());
    let intent = || {
        facts
            .read(0, Some(0))
            .facts
            .and_then(|facts| facts.intent.0)
    };
    let text = |text: &str| AgentPromptParams {
        target: target(1),
        draft_id: Nullable::null(),
        text: Nullable::some(PromptText::new(text).expect("valid")),
    };

    // A prompt that is refused changes nothing: the instance is suspended.
    broker
        .suspend_rich_mutations(instance(), "a native selection could not be observed")
        .expect("suspended");
    broker
        .admit_prompt(
            &caller(),
            &text("never admitted"),
            None,
            false,
            TimestampMs::new(2),
        )
        .expect_err("a suspended instance admits nothing");
    assert_eq!(intent(), None);
    broker.resume_rich_mutations(instance()).expect("resumed");

    broker
        .admit_prompt(
            &caller(),
            &text(&format!("check the pairing flow {}", "x".repeat(300))),
            None,
            false,
            TimestampMs::new(3),
        )
        .expect("the prompt is admitted");
    let recorded = intent().expect("the admitted prompt is the intent");
    assert!(recorded.starts_with("check the pairing flow"));
    assert_eq!(recorded.chars().count(), 120, "clipped to the fact bound");

    // A draft names no text, so there is nothing to record and the intent stands.
    let draft = AgentPromptParams {
        target: target(1),
        draft_id: Nullable::some(kr_protocol::ids::DraftId::new(kr_ipc::new_uuid())),
        text: Nullable::null(),
    };
    let revision = kr_protocol::ids::DraftRevision::new(7);
    for (params, expected) in [(&draft, None), (&text("inline"), Some(revision))] {
        let error = broker
            .admit_prompt(&caller(), params, expected, false, TimestampMs::new(4))
            .expect_err("a draft and its revision travel together");
        assert_eq!(error.code(), kr_protocol::error::ErrorCode::InvalidArgument);
    }
    broker
        .admit_prompt(
            &caller(),
            &draft,
            Some(revision),
            false,
            TimestampMs::new(4),
        )
        .expect("the draft and its revision match");
    assert_eq!(intent().as_deref(), Some(recorded.as_str()));
}

/// KR-REQ-11.31: a dispatch is refused by the component answerable for it, not by the set of
/// components the instance happens to have.
///
/// This is the per-binding half of the fence. A second component that is working cannot admit an
/// action through the one whose rich capabilities a fault disabled.
#[test]
fn kr_req_11_31_a_disabled_provider_refuses_its_own_dispatch_beside_a_working_one() {
    let upstream = std::sync::Arc::new(RecordingUpstream::default());
    let broker = agent_broker_with(std::sync::Arc::clone(&upstream));
    broker
        .register_actions(binding(), &[declared("prompt.submit", "upstream.prompt")])
        .expect("the actions are registered");
    // A second component, bound to the same instance and working perfectly.
    let other = BrokerBindingId::new(Uuid::from_bytes([11; 16]));
    broker
        .bind_descriptor(
            other,
            instance(),
            PluginId::new("kalareach.other").expect("valid"),
            PublisherId::new("kalareach").expect("valid"),
            Digest256::from_bytes([6; 32]),
            BrokerGrants::granted([BrokerGrant::Observation]),
            None,
            TimestampMs::new(1),
        )
        .expect("the second binding is recorded");

    let invoke = PluginActionInvokeParams {
        target: target(1),
        plugin_id: PluginId::new("kalareach.codex").expect("valid"),
        action: ActionName::new("prompt.submit").expect("valid"),
        draft_id: Nullable::null(),
        resource_id: Nullable::null(),
        parameters: Bytes::from(b"{}".to_vec()),
    };
    broker
        .admit_plugin_action(&caller(), binding(), &invoke, None, TimestampMs::new(2))
        .expect("the action is admitted while its own component works");

    // The component that would run the action faults. The other one is untouched, and under the
    // old rule that was enough to let this action through.
    broker.disable_rich(binding(), "the component trapped");
    let refusal = broker
        .admit_plugin_action(&caller(), binding(), &invoke, None, TimestampMs::new(3))
        .expect_err("the component answerable for this action is disabled");
    assert_eq!(refusal.code(), ErrorCode::UnsupportedCapability);
    assert!(
        broker
            .check_invocable(&caller(), binding(), &invoke, TimestampMs::new(4))
            .is_err(),
        "and the same refusal is reachable before anything is marked"
    );
    assert_eq!(
        upstream.submitted().len(),
        0,
        "nothing reached the upstream through a disabled provider"
    );
}

/// KR-REQ-11.28: a returned effect plan may use only what the invocation it was prepared under
/// permits.
///
/// Proposing is not doing. Four ways a component could ask for something it was not invited to do
/// are refused here: another action's name, an operation whose grant the binding does not hold, a
/// class that disagrees with what the operation does, and a draft other than the invocation's own.
#[test]
fn kr_req_11_28_a_prepared_effect_may_use_only_what_its_invocation_permits() {
    let upstream = std::sync::Arc::new(RecordingUpstream::default());
    let broker = agent_broker_with(std::sync::Arc::clone(&upstream));
    let draft = kr_protocol::ids::DraftId::new(Uuid::from_bytes([4; 16]));
    broker
        .register_actions(
            binding(),
            &[declared("draft.attach", "upstream.attachment")],
        )
        .expect("the actions are registered");
    let admitted = broker
        .admit_plugin_action(
            &caller(),
            binding(),
            &PluginActionInvokeParams {
                target: target(1),
                plugin_id: PluginId::new("kalareach.codex").expect("valid"),
                action: ActionName::new("draft.attach").expect("valid"),
                draft_id: Nullable::some(draft),
                resource_id: Nullable::null(),
                parameters: Bytes::from(b"{}".to_vec()),
            },
            Some(kr_worker::broker::DraftSnapshot {
                draft_id: draft,
                revision: kr_protocol::scalars::U64::new(1),
                attachment: None,
            }),
            TimestampMs::new(2),
        )
        .expect("the invocation is admitted");
    assert!(
        !admitted.carries_a_validated_plan(),
        "nothing is validated until a plan arrives"
    );

    let plan = |action: &str,
                class: EffectClass,
                operation: kr_protocol::broker::PreparedOperation,
                draft_id: Nullable<kr_protocol::ids::DraftId>| {
        kr_protocol::broker::PreparedEffect {
            action: ActionName::new(action).expect("valid"),
            class,
            operation,
            draft_id,
            argument_hash: arguments_digest(),
        }
    };
    let attachment = kr_protocol::broker::PreparedOperation::UpstreamAttachment;

    broker
        .validate_effect(
            &admitted,
            &plan(
                "draft.attach",
                EffectClass::Write,
                attachment,
                Nullable::some(draft),
            ),
        )
        .expect("the plan is the invocation's own");

    // Another action's name.
    assert!(matches!(
        broker
            .validate_effect(
                &admitted,
                &plan(
                    "prompt.submit",
                    EffectClass::Write,
                    attachment,
                    Nullable::some(draft),
                ),
            )
            .expect_err("a plan belongs to the invocation it was prepared under"),
        BrokerError::Token(_)
    ));

    // A class that disagrees with what the operation does.
    assert!(
        broker
            .validate_effect(
                &admitted,
                &plan(
                    "draft.attach",
                    EffectClass::Read,
                    attachment,
                    Nullable::some(draft),
                ),
            )
            .is_err()
    );

    // A draft other than the one the invocation named.
    let elsewhere = kr_protocol::ids::DraftId::new(Uuid::from_bytes([6; 16]));
    assert_eq!(
        broker
            .validate_effect(
                &admitted,
                &plan(
                    "draft.attach",
                    EffectClass::Write,
                    attachment,
                    Nullable::some(elsewhere),
                ),
            )
            .expect_err("a plan acts on the invocation's own draft")
            .code(),
        ErrorCode::DraftConflict
    );

    // And an operation whose grant the binding no longer holds.
    broker
        .withdraw_grant(binding(), BrokerGrant::UpstreamAction)
        .expect("the grant is withdrawn");
    assert!(matches!(
        broker
            .validate_effect(
                &admitted,
                &plan(
                    "draft.attach",
                    EffectClass::Write,
                    attachment,
                    Nullable::some(draft),
                ),
            )
            .expect_err("a grant withdrawn while the component worked is not a grant"),
        BrokerError::Grant(_)
    ));
}

/// KR-REQ-11.27 and KR-REQ-11.33: one admission carries one transmission, and a caller that
/// reaches it after the winner transmits nothing and settles nothing.
///
/// The two calls here are sequential, which is the shape a losing concurrent caller ends up in:
/// the permit is taken atomically, so whichever caller loses the race arrives at exactly this
/// state.
#[tokio::test]
async fn kr_req_11_27_a_later_caller_on_one_admission_transmits_nothing_and_settles_nothing() {
    let upstream = std::sync::Arc::new(RecordingUpstream::default());
    let broker = agent_broker_with(std::sync::Arc::clone(&upstream));
    let opaque = broker
        .forward_native(
            GatewayConnectionId::new(1),
            br#"{"id":11,"method":"session/request_permission"}"#,
            TimestampMs::new(2),
        )
        .expect("forwarded")
        .1
        .expect("it expects a response");
    let resource = broker
        .interpret(
            binding(),
            opaque.resource_id,
            projection(),
            None,
            TimestampMs::new(3),
        )
        .expect("interpreted");

    let admitted = broker
        .admit_approval(
            &caller(),
            &AgentApprovalRespondParams {
                target: target(1),
                resource_id: resource.resource_id,
                option_id: "allow".to_owned(),
            },
            TimestampMs::new(4),
        )
        .expect("the answer is admitted");
    let answered = broker
        .record_approval(&admitted, TimestampMs::new(5))
        .expect("the winner holds the permit")
        .settled(TimestampMs::new(5))
        .await
        .expect("the winner transmits");
    assert_eq!(answered.state, PendingState::Resolved);
    assert_eq!(upstream.submitted().len(), 1);

    // The loser finds the permit gone. It does not transmit, and it does not reach the
    // arbitration at all, so the answer the winner settled stays settled.
    let loser = broker
        .record_approval(&admitted, TimestampMs::new(6))
        .expect_err("one admission carries one answer");
    assert!(matches!(loser, BrokerError::AlreadyTransmitted));
    assert_eq!(upstream.submitted().len(), 1, "and it wrote nothing");
    assert_eq!(
        broker
            .recorded(resource.resource_id)
            .expect("readable")
            .expect("retained")
            .state,
        PendingState::Resolved,
        "the winner's resolution is untouched"
    );
    assert!(!admitted.executable());
}

/// KR-REQ-11.28 and KR-REQ-23.30: an invocation whose prepared effect was never validated
/// transmits nothing on either of the broker's dispatch routes, and a plan whose arguments are
/// not the ones that will execute is not this invocation's plan.
#[test]
fn kr_req_11_28_an_unvalidated_effect_transmits_on_neither_dispatch_route() {
    let upstream = std::sync::Arc::new(RecordingUpstream::default());
    let broker = agent_broker_with(std::sync::Arc::clone(&upstream));
    broker
        .register_actions(binding(), &[declared("prompt.submit", "upstream.prompt")])
        .expect("the actions are registered");
    let invoke = || PluginActionInvokeParams {
        target: target(1),
        plugin_id: PluginId::new("kalareach.codex").expect("valid"),
        action: ActionName::new("prompt.submit").expect("valid"),
        draft_id: Nullable::null(),
        resource_id: Nullable::null(),
        parameters: Bytes::from(b"{}".to_vec()),
    };

    // The generic dispatch route, which any consumer of the broker can reach.
    let admitted = broker
        .admit_plugin_action(&caller(), binding(), &invoke(), None, TimestampMs::new(2))
        .expect("the invocation is admitted");
    assert!(
        broker
            .dispatch_mutation(&admitted, TimestampMs::new(3))
            .is_err(),
        "a plugin action with no validated plan is not a mutation to dispatch"
    );

    // And the plugin route.
    let admitted = broker
        .admit_plugin_action(&caller(), binding(), &invoke(), None, TimestampMs::new(4))
        .expect("the invocation is admitted");
    assert!(
        record_plugin_action(&broker, &admitted).is_err(),
        "nor is it one to record"
    );
    assert!(upstream.submitted().is_empty(), "and nothing was written");

    // A plan whose arguments are not the ones that will execute is not this invocation's plan,
    // whatever hash it carries.
    let admitted = broker
        .admit_plugin_action(&caller(), binding(), &invoke(), None, TimestampMs::new(6))
        .expect("the invocation is admitted");
    assert!(
        broker
            .validate_effect(
                &admitted,
                &kr_protocol::broker::PreparedEffect {
                    action: ActionName::new("prompt.submit").expect("valid"),
                    class: EffectClass::Write,
                    operation: kr_protocol::broker::PreparedOperation::UpstreamSubmit,
                    draft_id: Nullable::null(),
                    argument_hash: Digest256::from_bytes([8; 32]),
                },
            )
            .is_err(),
        "a hash a component wrote is not evidence about the arguments"
    );
    assert!(record_plugin_action(&broker, &admitted).is_err());
    assert!(upstream.submitted().is_empty());
}

/// KR-REQ-23.30: the declaration an admission checks is the one in force when it admits, and a
/// registration that replaces it afterwards refuses both the next admission and the plan the
/// admitted invocation returns.
#[test]
fn kr_req_23_30_a_replaced_declaration_refuses_the_plan_of_the_invocation_it_replaced() {
    let upstream = std::sync::Arc::new(RecordingUpstream::default());
    let broker = agent_broker_with(std::sync::Arc::clone(&upstream));
    broker
        .register_actions(binding(), &[declared("prompt.submit", "upstream.prompt")])
        .expect("the actions are registered");
    let invoke = PluginActionInvokeParams {
        target: target(1),
        plugin_id: PluginId::new("kalareach.codex").expect("valid"),
        action: ActionName::new("prompt.submit").expect("valid"),
        draft_id: Nullable::null(),
        resource_id: Nullable::null(),
        parameters: Bytes::from(b"{}".to_vec()),
    };
    let admitted = broker
        .admit_plugin_action(&caller(), binding(), &invoke, None, TimestampMs::new(2))
        .expect("the invocation is admitted");

    // The package re-registers the same action as a read. The invocation already admitted is not
    // re-decided by it, and the plan it prepares is still checked against a declaration.
    broker
        .register_actions(binding(), &[declared("prompt.submit", "observe")])
        .expect("the package registers its actions");
    assert!(
        broker
            .admit_plugin_action(&caller(), binding(), &invoke, None, TimestampMs::new(3))
            .is_err(),
        "the declaration in force now is a read, and this is the write path"
    );
    assert!(
        broker
            .validate_effect(
                &admitted,
                &kr_protocol::broker::PreparedEffect {
                    action: ActionName::new("prompt.submit").expect("valid"),
                    class: EffectClass::Write,
                    operation: kr_protocol::broker::PreparedOperation::UpstreamSubmit,
                    draft_id: Nullable::null(),
                    argument_hash: arguments_digest(),
                },
            )
            .is_err(),
        "and a plan is checked against the declaration, not against the admission's memory of it"
    );
}

/// KR-REQ-11.33 and KR-REQ-12.13: an answer goes out on the connection whose resource it
/// resolves, and one instance's two connections never answer each other's.
#[tokio::test]
async fn kr_req_12_13_each_connection_answers_its_own_resource() {
    let first = std::sync::Arc::new(RecordingUpstream::default());
    let second = std::sync::Arc::new(RecordingUpstream::default());
    let broker = agent_broker_with(std::sync::Arc::clone(&first));
    let other = broker
        .open_native_connection(
            instance(),
            &CREDENTIAL,
            &process_identity(),
            &package(),
            "1",
        )
        .expect("a second native connection is authenticated");
    broker.bind_connection_dispatch(other, std::sync::Arc::clone(&second) as _);

    let answer = |connection: GatewayConnectionId, id: &str, at: u64| {
        let opaque = broker
            .forward_native(
                connection,
                format!(r#"{{"id":{id},"method":"session/request_permission"}}"#).as_bytes(),
                TimestampMs::new(at),
            )
            .expect("forwarded")
            .1
            .expect("it expects a response");
        let resource = broker
            .interpret(
                binding(),
                opaque.resource_id,
                projection(),
                None,
                TimestampMs::new(at + 1),
            )
            .expect("interpreted");
        let params = AgentApprovalRespondParams {
            target: target(1),
            resource_id: resource.resource_id,
            option_id: "allow".to_owned(),
        };
        let broker = &broker;
        async move {
            broker
                .agent_approval_respond(&caller(), &params, TimestampMs::new(at + 2))
                .await
                .expect("the answer is applied")
        }
    };

    answer(GatewayConnectionId::new(1), "11", 2).await;
    assert_eq!(first.submitted().len(), 1);
    assert!(
        second.submitted().is_empty(),
        "the other connection was not written to"
    );

    answer(other, "12", 10).await;
    assert_eq!(second.submitted().len(), 1, "its own connection carries it");
    assert_eq!(first.submitted().len(), 1, "and the first is untouched");
}

/// KR-REQ-11.33: a native answer that has already resolved the resource leaves the rich answer
/// nothing to admit, so the rich path writes no frame and takes no claim.
#[test]
fn kr_req_11_33_a_resolved_resource_leaves_the_rich_answer_nothing_to_admit() {
    let upstream = std::sync::Arc::new(RecordingUpstream::default());
    let broker = agent_broker_with(std::sync::Arc::clone(&upstream));
    let opaque = broker
        .forward_native(
            GatewayConnectionId::new(1),
            br#"{"id":11,"method":"session/request_permission"}"#,
            TimestampMs::new(2),
        )
        .expect("forwarded")
        .1
        .expect("it expects a response");
    let resource = broker
        .interpret(
            binding(),
            opaque.resource_id,
            projection(),
            None,
            TimestampMs::new(3),
        )
        .expect("interpreted");

    // The person answers in the terminal first. Its answer takes the resource's one transmission
    // admission, commits the marker and goes.
    let mut carried = Vec::new();
    broker
        .native_answer_through(
            GatewayConnectionId::new(1),
            br#"{"id":11,"result":{"outcome":"allow"}}"#,
            TimestampMs::new(4),
            |bytes| {
                carried.push(bytes.to_vec());
                Ok(())
            },
        )
        .expect("the native answer is arbitrated");
    assert_eq!(carried.len(), 1);

    // The rich answer arrives a moment later. It is refused at admission, before a claim, before
    // a marker and before any byte, and what the upstream already has is what stands.
    let refusal = broker
        .admit_approval(
            &caller(),
            &AgentApprovalRespondParams {
                target: target(1),
                resource_id: resource.resource_id,
                option_id: "allow".to_owned(),
            },
            TimestampMs::new(5),
        )
        .expect_err("one resource takes one answer");
    assert_eq!(refusal.code(), ErrorCode::QuestionResolved);
    assert!(
        upstream.submitted().is_empty(),
        "the rich path wrote no frame"
    );
    assert_eq!(
        broker
            .recorded(resource.resource_id)
            .expect("readable")
            .expect("retained")
            .state,
        PendingState::Resolved,
        "and the resolution the native answer made is the one that stands"
    );
}

/// KR-REQ-11.27 and KR-REQ-24.24: an admission that is abandoned before its bytes leaves the
/// resource answerable, because the reservation and the dispatch marker are two moments.
#[tokio::test]
async fn kr_req_11_27_an_abandoned_answer_leaves_the_resource_answerable() {
    let upstream = std::sync::Arc::new(RecordingUpstream::default());
    let broker = agent_broker_with(std::sync::Arc::clone(&upstream));
    let opaque = broker
        .forward_native(
            GatewayConnectionId::new(1),
            br#"{"id":11,"method":"session/request_permission"}"#,
            TimestampMs::new(2),
        )
        .expect("forwarded")
        .1
        .expect("it expects a response");
    let resource = broker
        .interpret(
            binding(),
            opaque.resource_id,
            projection(),
            None,
            TimestampMs::new(3),
        )
        .expect("interpreted");
    let params = AgentApprovalRespondParams {
        target: target(1),
        resource_id: resource.resource_id,
        option_id: "allow".to_owned(),
    };

    let admitted = broker
        .admit_approval(&caller(), &params, TimestampMs::new(4))
        .expect("the answer is admitted");
    broker.abandon(&admitted);
    assert!(!admitted.executable(), "the permit is gone");
    assert!(
        upstream.submitted().is_empty(),
        "an abandoned admission sent nothing"
    );
    assert_eq!(
        broker
            .pending(resource.resource_id)
            .expect("retained")
            .state,
        PendingState::Pending,
        "and the resource is answerable again"
    );

    // Which the next answer proves: it admits, transmits and settles.
    let answered = broker
        .agent_approval_respond(&caller(), &params, TimestampMs::new(5))
        .await
        .expect("the next answer is applied")
        .0;
    assert_eq!(answered.state, PendingState::Resolved);
    assert_eq!(upstream.submitted().len(), 1);
}

/// KR-REQ-11.28 and KR-REQ-23.30: a plan is carried only while the invocation's own authority
/// still holds, and an admission handed to the wrong dispatch route comes back unspent.
#[test]
fn kr_req_11_28_a_plan_is_refused_when_the_invocations_authority_has_moved() {
    let upstream = std::sync::Arc::new(RecordingUpstream::default());
    let broker = agent_broker_with(std::sync::Arc::clone(&upstream));
    broker
        .register_actions(binding(), &[declared("prompt.submit", "upstream.prompt")])
        .expect("the actions are registered");
    let invoke = PluginActionInvokeParams {
        target: target(1),
        plugin_id: PluginId::new("kalareach.codex").expect("valid"),
        action: ActionName::new("prompt.submit").expect("valid"),
        draft_id: Nullable::null(),
        resource_id: Nullable::null(),
        parameters: Bytes::from(b"{}".to_vec()),
    };
    let plan = kr_protocol::broker::PreparedEffect {
        action: ActionName::new("prompt.submit").expect("valid"),
        class: EffectClass::Write,
        operation: kr_protocol::broker::PreparedOperation::UpstreamSubmit,
        draft_id: Nullable::null(),
        argument_hash: arguments_digest(),
    };

    // An admission whose approval route is asked for it keeps its permit: the mistake is refused
    // before anything is consumed, and the right route still works.
    let admitted = broker
        .admit_plugin_action(&caller(), binding(), &invoke, None, TimestampMs::new(2))
        .expect("the invocation is admitted");
    assert!(
        broker
            .record_approval(&admitted, TimestampMs::new(3))
            .is_err(),
        "a plugin action is not an approval to settle"
    );
    assert!(admitted.executable(), "and its permit is still there");
    broker
        .validate_effect(&admitted, &plan)
        .expect("the plan is the invocation's own");
    record_plugin_action(&broker, &admitted).expect("and the right route carries it");
    assert_eq!(upstream.submitted().len(), 1);

    // The thread selection moves while the component is preparing its plan. The token was spent
    // to invite that work, so what refuses the plan is the authority as it stands now.
    let admitted = broker
        .admit_plugin_action(&caller(), binding(), &invoke, None, TimestampMs::new(5))
        .expect("the invocation is admitted");
    broker
        .advance_binding(instance(), None, TimestampMs::new(6))
        .expect("the binding advances");
    let refusal = broker
        .validate_effect(&admitted, &plan)
        .expect_err("the invocation's revision is not the one in force");
    assert_eq!(refusal.code(), kr_protocol::error::ErrorCode::StaleSession);
    assert!(
        record_plugin_action(&broker, &admitted).is_err(),
        "and nothing carries a plan this host did not validate"
    );
    assert_eq!(upstream.submitted().len(), 1, "nothing more was written");
}

/// KR-REQ-12.06 and KR-REQ-11.27: a transport that cannot carry an answer refuses it at
/// admission, gives the resource back, and lets the next answer through.
#[tokio::test]
async fn kr_req_12_06_a_transport_that_cannot_carry_an_answer_gives_the_resource_back() {
    let upstream = std::sync::Arc::new(RecordingUpstream::default());
    let broker = agent_broker_with(std::sync::Arc::clone(&upstream));
    let opaque = broker
        .forward_native(
            GatewayConnectionId::new(1),
            br#"{"id":11,"method":"session/request_permission"}"#,
            TimestampMs::new(2),
        )
        .expect("forwarded")
        .1
        .expect("it expects a response");
    let resource = broker
        .interpret(
            binding(),
            opaque.resource_id,
            projection(),
            None,
            TimestampMs::new(3),
        )
        .expect("interpreted");
    let params = AgentApprovalRespondParams {
        target: target(1),
        resource_id: resource.resource_id,
        option_id: "allow".to_owned(),
    };

    // The connection's transport cannot carry this answer.
    broker.bind_connection_dispatch(
        GatewayConnectionId::new(1),
        std::sync::Arc::new(RefusingUpstream) as _,
    );
    let refusal = broker
        .admit_approval(&caller(), &params, TimestampMs::new(4))
        .expect_err("nothing carries this answer");
    assert_eq!(refusal.code(), ErrorCode::UnsupportedCapability);
    assert_eq!(
        broker
            .pending(resource.resource_id)
            .expect("retained")
            .state,
        PendingState::Pending,
        "and the resource is still answerable"
    );

    // A transport that can carry it answers it, which is what proves the claim went back.
    broker.bind_connection_dispatch(
        GatewayConnectionId::new(1),
        std::sync::Arc::clone(&upstream) as _,
    );
    let answered = broker
        .agent_approval_respond(&caller(), &params, TimestampMs::new(5))
        .await
        .expect("the next answer is applied")
        .0;
    assert_eq!(answered.state, PendingState::Resolved);
    assert_eq!(upstream.submitted().len(), 1);
}

/// KR-REQ-12.25: the fence does not take away a reason an instance holds for itself, such as a
/// request its connector's table does not classify. The binding keeps that reason while the
/// gateway is fenced and while it recovers, and the fence's own words are for instances that have
/// none.
#[test]
fn kr_req_12_25_a_fenced_binding_keeps_the_reason_the_instance_holds_for_itself() {
    const OWN: &str = "thread/x is not a request this connector classifies";
    let mut store = common::SharedStore::open();
    let upstream = std::sync::Arc::new(RecordingUpstream::default());
    let broker = agent_broker_sharing(upstream, store.health());
    broker
        .suspend_rich_mutations(instance(), OWN)
        .expect("the instance is suspended for its own reason");

    store.fault_acceptance();
    let fenced = broker
        .binding_state(instance())
        .expect("the binding is read");
    assert!(fenced.rich_mutations_suspended);
    assert_eq!(fenced.suspension_reason.0.as_deref(), Some(OWN));

    store.recover_journal(4);
    broker
        .recover(TimestampMs::new(4))
        .expect("the gap is committed");
    assert_eq!(broker.mode(), kr_protocol::gateway::GatewayMode::Recovering);
    let recovering = broker
        .binding_state(instance())
        .expect("the binding is read");
    assert!(recovering.rich_mutations_suspended);
    assert_eq!(recovering.suspension_reason.0.as_deref(), Some(OWN));
}

/// KR-REQ-11.35 and KR-REQ-11.28: a plan that arrives while rich work is fenced is refused, and
/// nothing carries it.
///
/// Both halves of the fence are here. `native_only_volatile` is the storage failure itself, and
/// `recovering` is the spell after the gap has been committed and before the upstreams have said
/// what they still hold; rich work is not back until the second one ends either.
#[test]
fn kr_req_11_35_a_fence_refuses_a_plan_that_arrives_after_it() {
    for recovered in [false, true] {
        a_fence_refuses_a_plan_that_arrives_after_it(recovered);
    }
}

/// KR-REQ-12.25: while the gateway is behind the fence, the binding says that rich mutations are
/// suspended and gives the reason a person reads, so a client does not offer an approval, a
/// message or a steer that the host would refuse; the reason says what waits, and when storage is
/// back it says so and says what waits until the records are written.
#[test]
fn kr_req_12_25_a_fenced_gateway_suspends_the_binding_with_a_reason_a_person_can_read() {
    let mut store = common::SharedStore::open();
    let upstream = std::sync::Arc::new(RecordingUpstream::default());
    let broker = agent_broker_sharing(upstream, store.health());
    let open = broker
        .binding_state(instance())
        .expect("the binding is read");
    assert!(!open.rich_mutations_suspended, "nothing is fenced yet");
    assert_eq!(open.suspension_reason.0, None);

    // The receipt journal faults: approvals cannot be recorded, and the native terminal goes on.
    store.fault_acceptance();
    let fenced = broker
        .binding_state(instance())
        .expect("the binding is read");
    assert!(fenced.rich_mutations_suspended);
    assert_eq!(
        fenced.suspension_reason.0.as_deref(),
        Some(
            "the record store has a fault, so messages, steering, interrupts and approvals wait \
             until it works again; the terminal goes on working"
        )
    );

    // Storage is back and the gap is committed, and rich work waits for the reconciliation.
    store.recover_journal(4);
    broker
        .recover(TimestampMs::new(4))
        .expect("the gap is committed");
    assert_eq!(broker.mode(), kr_protocol::gateway::GatewayMode::Recovering);
    let recovering = broker
        .binding_state(instance())
        .expect("the binding is read");
    assert!(recovering.rich_mutations_suspended);
    assert_eq!(
        recovering.suspension_reason.0.as_deref(),
        Some(
            "storage is back and the records it missed are being written; messages, steering, \
             interrupts and approvals wait until that is done; the terminal goes on working"
        )
    );
}

fn a_fence_refuses_a_plan_that_arrives_after_it(recovered: bool) {
    let mut store = common::SharedStore::open();
    let upstream = std::sync::Arc::new(RecordingUpstream::default());
    let broker = agent_broker_sharing(std::sync::Arc::clone(&upstream), store.health());
    broker
        .register_actions(binding(), &[declared("prompt.submit", "upstream.prompt")])
        .expect("the actions are registered");
    let admitted = broker
        .admit_plugin_action(
            &caller(),
            binding(),
            &PluginActionInvokeParams {
                target: target(1),
                plugin_id: PluginId::new("kalareach.codex").expect("valid"),
                action: ActionName::new("prompt.submit").expect("valid"),
                draft_id: Nullable::null(),
                resource_id: Nullable::null(),
                parameters: Bytes::from(b"{}".to_vec()),
            },
            None,
            TimestampMs::new(2),
        )
        .expect("the invocation is admitted");

    // The receipt journal faults while the component is preparing its plan. The broker is behind
    // the fence at its next decision.
    store.fault_acceptance();
    assert_eq!(
        broker.mode(),
        kr_protocol::gateway::GatewayMode::NativeOnlyVolatile
    );
    if recovered {
        // Storage came back and the gap was committed. Rich work is still fenced: the upstreams
        // have not said what they still hold, so an answer or an effect could be a second one.
        store.recover_journal(4);
        broker
            .recover(TimestampMs::new(4))
            .expect("the gap is committed");
        assert_eq!(broker.mode(), kr_protocol::gateway::GatewayMode::Recovering);
    }
    let refusal = broker
        .validate_effect(
            &admitted,
            &kr_protocol::broker::PreparedEffect {
                action: ActionName::new("prompt.submit").expect("valid"),
                class: EffectClass::Write,
                operation: kr_protocol::broker::PreparedOperation::UpstreamSubmit,
                draft_id: Nullable::null(),
                argument_hash: arguments_digest(),
            },
        )
        .expect_err("rich work is fenced");
    assert_eq!(refusal.code(), ErrorCode::UpstreamUnavailable);
    assert!(
        record_plugin_action(&broker, &admitted).is_err(),
        "and nothing carries a plan this host did not validate"
    );
    assert!(upstream.submitted().is_empty());
}

/// Forwards one request and interprets it, the way a live gateway does.
fn offered(broker: &Broker, id: &str, at: u64) -> kr_protocol::gateway::PendingResource {
    let opaque = broker
        .forward_native(
            GatewayConnectionId::new(1),
            format!(r#"{{"id":{id},"method":"session/request_permission"}}"#).as_bytes(),
            TimestampMs::new(at),
        )
        .expect("forwarded")
        .1
        .expect("it expects a response");
    broker
        .interpret(
            binding(),
            opaque.resource_id,
            projection(),
            None,
            TimestampMs::new(at + 1),
        )
        .expect("interpreted")
}

/// A transport that stops inside `submit` until it is let go, so a test can hold one answer open.
#[derive(Debug)]
struct GatedUpstream {
    inside: std::sync::mpsc::SyncSender<()>,
    go: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
    submitted: std::sync::Mutex<Vec<UpstreamRequest>>,
}

impl UpstreamDispatch for GatedUpstream {
    fn admit(&self, _request: &UpstreamRequest) -> Result<(), BrokerError> {
        Ok(())
    }

    fn submit(&self, request: &UpstreamRequest) -> Result<PendingTransmission, BrokerError> {
        self.inside.send(()).expect("the test is watching");
        self.go
            .lock()
            .expect("the gate is not poisoned")
            .recv()
            .expect("the test lets it go");
        self.submitted
            .lock()
            .expect("the record is not poisoned")
            .push(request.clone());
        Ok(PendingTransmission::settled(Ok(UpstreamOutcome {
            upstream_request_id: Some(UpstreamRequestId::new("upstream-1").expect("valid")),
            turn_id: request.turn_id.clone(),
            provenance: ActionProvenance::UpstreamTypedRpc,
        })))
    }
}

/// KR-REQ-11.27: a second caller runs while the first one's answer is still going, and loses.
///
/// The exclusion is not "the second caller arrives after the resource has settled". The winner is
/// held inside `submit`, with the marker committed and the bytes not yet acknowledged, and the
/// loser runs the whole of `record_approval` in that window. It transmits nothing, and it leaves
/// the resource exactly as the winner left it rather than recording the winner's answer as
/// uncertain.
#[tokio::test]
async fn kr_req_11_27_a_second_caller_inside_the_first_ones_transmission_settles_nothing() {
    let (entered, inside) = std::sync::mpsc::sync_channel(1);
    let (release, go) = std::sync::mpsc::sync_channel(1);
    let upstream = std::sync::Arc::new(GatedUpstream {
        inside: entered,
        go: std::sync::Mutex::new(go),
        submitted: std::sync::Mutex::new(Vec::new()),
    });
    let broker = agent_broker();
    broker
        .bind_dispatch(instance(), std::sync::Arc::clone(&upstream) as _)
        .expect("the transport is bound");
    broker.bind_connection_dispatch(
        GatewayConnectionId::new(1),
        std::sync::Arc::clone(&upstream) as _,
    );
    let resource = offered(&broker, "11", 2);
    let admitted = broker
        .admit_approval(
            &caller(),
            &AgentApprovalRespondParams {
                target: target(1),
                resource_id: resource.resource_id,
                option_id: "allow".to_owned(),
            },
            TimestampMs::new(4),
        )
        .expect("the answer is admitted once");

    let (winner, refused, during) = std::thread::scope(|scope| {
        let one = scope.spawn(|| broker.record_approval(&admitted, TimestampMs::new(5)));
        // The winner is inside its transmission now: the marker is in and nothing has confirmed
        // the bytes. This is the window the loser used to be able to settle.
        inside.recv().expect("the winner reached its transport");
        let refused = broker
            .record_approval(&admitted, TimestampMs::new(5))
            .expect_err("one admission carries one answer");
        let during = broker
            .pending(resource.resource_id)
            .expect("retained")
            .state;
        release.send(()).expect("the winner is let go");
        (one.join().expect("the thread finished"), refused, during)
    });

    assert!(
        matches!(refused, BrokerError::AlreadyTransmitted),
        "the loser is told the answer has gone: {refused:?}"
    );
    assert_eq!(
        during,
        PendingState::Claimed,
        "and it left the resource as the winner had it, rather than making it uncertain"
    );
    assert_eq!(
        winner
            .expect("the winner held the permit")
            .settled(TimestampMs::new(5))
            .await
            .expect("the winner's answer is applied")
            .state,
        PendingState::Resolved
    );
    assert_eq!(
        upstream
            .submitted
            .lock()
            .expect("the record is not poisoned")
            .len(),
        1,
        "one answer reached the upstream"
    );
    assert_eq!(
        broker
            .recorded(resource.resource_id)
            .expect("readable")
            .expect("retained")
            .state,
        PendingState::Resolved,
        "and the winner's resolution is what stands"
    );
}

/// KR-REQ-11.28: arguments that name a member twice are refused before anything is marked.
///
/// The parse keeps the last member and another reader of the same bytes may keep the first, so
/// what this host hashed would not be what the upstream acted on. The refusal is at admission,
/// where it is a rejection rather than an outcome nobody can establish.
#[test]
fn kr_req_11_28_arguments_that_name_a_member_twice_are_refused_before_the_marker() {
    let upstream = std::sync::Arc::new(RecordingUpstream::default());
    let broker = agent_broker_with(std::sync::Arc::clone(&upstream));
    broker
        .register_actions(binding(), &[declared("prompt.submit", "upstream.prompt")])
        .expect("the action is registered");
    let invoke = |parameters: &[u8]| {
        broker.admit_plugin_action(
            &caller(),
            binding(),
            &PluginActionInvokeParams {
                target: target(1),
                plugin_id: PluginId::new("kalareach.codex").expect("valid"),
                action: ActionName::new("prompt.submit").expect("valid"),
                draft_id: Nullable::null(),
                resource_id: Nullable::null(),
                parameters: Bytes::from(parameters.to_vec()),
            },
            None,
            TimestampMs::new(4),
        )
    };

    let refusal = invoke(br#"{"text":"first","text":"second"}"#)
        .expect_err("two members of one name are two readings of the same bytes");
    assert_eq!(refusal.code(), ErrorCode::InvalidArgument);
    assert!(
        upstream.submitted().is_empty(),
        "nothing went for arguments this host would not carry"
    );
    invoke(br#"{"text":"first"}"#).expect("one member of each name is carried");
}

/// KR-REQ-11.27 and KR-REQ-11.33: the two answer paths race for one resource and one wins.
///
/// The rich answer and the person's own answer in the terminal are started at the same moment.
/// Whichever takes the resource's one transmission admission is the one that writes; the other
/// writes nothing, and the resource carries one resolution either way.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kr_req_11_27_the_native_and_rich_answers_race_and_one_of_them_writes() {
    for attempt in 0..16u64 {
        let upstream = std::sync::Arc::new(RecordingUpstream::default());
        let broker = std::sync::Arc::new(agent_broker_with(std::sync::Arc::clone(&upstream)));
        let resource = offered(&broker, "11", 2);
        let carried = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let start = std::sync::Arc::new(tokio::sync::Barrier::new(2));

        let one = {
            let broker = std::sync::Arc::clone(&broker);
            let start = std::sync::Arc::clone(&start);
            let params = AgentApprovalRespondParams {
                target: target(1),
                resource_id: resource.resource_id,
                option_id: "allow".to_owned(),
            };
            tokio::spawn(async move {
                start.wait().await;
                broker
                    .agent_approval_respond(&caller(), &params, TimestampMs::new(4))
                    .await
                    .map(|(result, _)| result)
            })
        };
        let two = {
            let broker = std::sync::Arc::clone(&broker);
            let start = std::sync::Arc::clone(&start);
            let carried = std::sync::Arc::clone(&carried);
            tokio::spawn(async move {
                start.wait().await;
                broker.native_answer_through(
                    GatewayConnectionId::new(1),
                    br#"{"id":11,"result":{"outcome":"allow"}}"#,
                    TimestampMs::new(4),
                    |bytes| {
                        carried
                            .lock()
                            .expect("the record is not poisoned")
                            .push(bytes.to_vec());
                        Ok(())
                    },
                )
            })
        };
        let (rich, native) = (
            one.await.expect("the task finished"),
            two.await.expect("the task finished"),
        );

        let native_frames = carried.lock().expect("the record is not poisoned").len();
        let rich_frames = upstream.submitted().len();
        assert_eq!(
            usize::from(rich.is_ok()) + usize::from(native.is_ok()),
            1,
            "attempt {attempt}: one of the two answers takes the admission"
        );
        assert_eq!(
            rich_frames + native_frames,
            1,
            "attempt {attempt}: exactly one answer reached the upstream"
        );
        assert_eq!(
            usize::from(rich.is_ok()),
            rich_frames,
            "attempt {attempt}: the loser wrote nothing"
        );
        let recorded = broker
            .recorded(resource.resource_id)
            .expect("readable")
            .expect("retained");
        assert_eq!(
            recorded.state,
            PendingState::Resolved,
            "attempt {attempt}: one resolution, whichever writer made it"
        );
    }
}

/// One action as the package's manifest declares it: an `observe` read is the package's own
/// presentation, and every other class is prepared by its component.
fn declared(id: &str, effect: &str) -> ActionDeclaration {
    let implementation = if effect == "observe" {
        serde_json::json!({ "type": "presentation" })
    } else {
        serde_json::json!({ "type": "component" })
    };
    serde_json::from_value(serde_json::json!({
        "id": id,
        "label": id,
        "effect": effect,
        "implementation": implementation,
        "parameters": { "parameters": [] },
        "description": format!("{id}, as the package declares it"),
        "confirmation_required": false,
    }))
    .expect("a declaration the manifest format reads")
}

/// A plugin host that answers the handshake and the challenge and then answers nothing, and
/// records what each preparation it is asked for was given to work within.
struct SilentHost {
    asked: std::sync::Arc<std::sync::Mutex<Vec<AskedToPrepare>>>,
    _serving: tokio::task::JoinHandle<()>,
    // Declared last: the directory is removed after every field above has let go of its files.
    _temp: kr_ipc::testing::TempHost,
}

/// What a preparation request carried: the call's deadline and when its token expires.
struct AskedToPrepare {
    deadline_ms: u64,
    expires_at_ms: u64,
}

impl SilentHost {
    async fn start() -> (
        Self,
        std::sync::Arc<kr_plugin_service::client::PluginClient>,
    ) {
        use kr_plugin_service::launcher::{HostIdentity, host_endpoint};
        use kr_plugin_service::protocol::HostProtocol;
        use kr_plugin_service::protocol::{
            Frame, HostDescriptor, Request, RequestBody, ResponseBody,
        };
        let temp = kr_ipc::testing::TempHost::create();
        let identity = HostIdentity::generate(temp.environment_id()).expect("an identity");
        let endpoint = host_endpoint(&temp.environment(), &HostProtocol::V3).expect("an endpoint");
        let descriptor = HostDescriptor {
            protocol: HostProtocol::V3.name.to_owned(),
            environment_id: temp.environment_id(),
            reservation_id: kr_protocol::worker::ReservationId::new(kr_ipc::new_uuid()),
            endpoint: endpoint.as_text(),
            boot_identity: identity.boot_identity().clone(),
            process_start_identity: identity.process_start_identity().clone(),
            host_public_key: *identity.public_key(),
        };
        let listener = kr_ipc::endpoint::Listener::bind(&endpoint).expect("a listener");
        let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let serving = tokio::spawn({
            let descriptor = descriptor.clone();
            let asked = std::sync::Arc::clone(&asked);
            async move {
                let (connection, _peer) = listener.accept().await.expect("a connection");
                let (mut reader, mut writer) =
                    kr_ipc::framed::split(connection, kr_protocol::frame::StreamKind::Control);
                while let Ok(request) = reader.read_message_without_schema::<Request>().await {
                    let body = match request.body {
                        RequestBody::Hello { .. } => ResponseBody::Hello {
                            protocol: HostProtocol::V3.name.to_owned(),
                            descriptor: Box::new(descriptor.clone()),
                        },
                        RequestBody::Verify { nonce } => ResponseBody::Verified(Box::new(
                            identity
                                .answer(&nonce, &descriptor.endpoint)
                                .expect("an answer"),
                        )),
                        RequestBody::PrepareAction(call) => {
                            asked.lock().expect("not poisoned").push(AskedToPrepare {
                                deadline_ms: call.deadline_ms,
                                expires_at_ms: call.token.expires_at_ms,
                            });
                            // Asked and never answered.
                            continue;
                        }
                        _ => continue,
                    };
                    writer
                        .write_message(&Frame::Response {
                            reply_to: request.request_id,
                            body,
                        })
                        .await
                        .expect("the answer is written");
                }
            }
        });
        let connection = kr_ipc::endpoint::Connection::connect(&endpoint)
            .await
            .expect("connects");
        let client = std::sync::Arc::new(
            kr_plugin_service::client::PluginClient::over(connection, descriptor)
                .await
                .expect("the handshake and the challenge"),
        );
        (
            Self {
                asked,
                _temp: temp,
                _serving: serving,
            },
            client,
        )
    }

    fn count(&self) -> usize {
        self.asked.lock().expect("not poisoned").len()
    }

    /// Waits until the host has been asked `count` times.
    async fn until_asked(&self, count: usize) {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(60);
        while self.count() < count {
            assert!(
                tokio::time::Instant::now() < deadline,
                "waited for {count} preparations to reach the host"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }
}

/// KR-REQ-23.30: one bound covers a preparation from the wait for a place among those in progress
/// to the component's answer. The component is given what is left of the bound less the round trip
/// to the runtime, and its token expires with the bound; with no more than the round trip left
/// the component is not asked at all, and a preparation that waits for a place and does not reach
/// one asks nothing. A place is given back when its preparation ends, whatever the component did.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_23_30_a_preparation_spends_one_bound_from_the_wait_for_a_place_to_the_answer() {
    use std::sync::Arc;
    use std::time::Duration;

    let (host, client) = SilentHost::start().await;
    let broker = Arc::new(agent_broker());
    broker
        .register_actions(binding(), &[declared("turn.cancel", "upstream.cancel")])
        .expect("the action is registered");
    broker.set_component_state(
        binding(),
        kr_protocol::admission::ComponentState::Registered,
        None,
    );
    broker.component_calls().set(Some(client));
    let invocation = PluginActionInvokeParams {
        target: target(1),
        plugin_id: PluginId::new("kalareach.codex").expect("valid"),
        action: ActionName::new("turn.cancel").expect("valid"),
        draft_id: Nullable::null(),
        resource_id: Nullable::null(),
        parameters: Bytes::from(b"{}".to_vec()),
    };
    let request = Arc::new(
        broker
            .prepare_request(
                &caller(),
                kr_protocol::ids::ActionId::new(Uuid::from_bytes([1; 16])),
                binding(),
                &invocation,
            )
            .expect("the first pass finds it fit to prepare"),
    );
    let unavailable =
        |preparation: kr_worker::broker::prepare::Preparation| match preparation.effect {
            Err(BrokerError::ResourceUnavailable { .. }) => (),
            other => panic!("the preparation was not given up on as unavailable: {other:?}"),
        };

    // The component is given less than the bound: its deadline and the round trip fit inside it,
    // and its token does not outlive it.
    let started = kr_ipc::now_ms().get();
    let within = Duration::from_millis(2_000);
    unavailable(broker.prepare(&request, within, &|| true).await);
    host.until_asked(1).await;
    {
        let asked = host.asked.lock().expect("not poisoned");
        let first = &asked[0];
        assert!(
            first.deadline_ms + 500 <= 2_000,
            "the component was given {} ms of a 2000 ms bound, and the round trip is 500 ms",
            first.deadline_ms
        );
        assert!(
            first.expires_at_ms <= started + 2_000 + 100,
            "the token expires at {} and the bound ends at {}",
            first.expires_at_ms,
            started + 2_000
        );
    }

    // With no more than the round trip left, nothing is asked.
    unavailable(
        broker
            .prepare(&request, Duration::from_millis(400), &|| true)
            .await,
    );
    assert_eq!(
        host.count(),
        1,
        "a component was asked with no time to answer"
    );

    // Eight preparations hold the places for a while, and a ninth with a longer bound waits for
    // one. It is asked when a place comes free, with what is left of its own bound and not with
    // the bound it began with, and its token expires with that bound.
    let holders: Vec<_> = (0..8)
        .map(|_| {
            let broker = Arc::clone(&broker);
            let request = Arc::clone(&request);
            tokio::spawn(async move {
                broker
                    .prepare(&request, Duration::from_millis(1_500), &|| true)
                    .await
            })
        })
        .collect();
    host.until_asked(9).await;
    let queued_at = kr_ipc::now_ms().get();
    unavailable(
        broker
            .prepare(&request, Duration::from_millis(2_500), &|| true)
            .await,
    );
    for holder in holders {
        unavailable(holder.await.expect("the preparation ends"));
    }
    assert_eq!(host.count(), 10, "the queued preparation was never asked");
    {
        let asked = host.asked.lock().expect("not poisoned");
        let queued = &asked[9];
        assert!(
            queued.deadline_ms <= 1_000,
            "the queued preparation was given {} ms after waiting for a place, of a bound of \
             2500 ms that had 1500 ms of waiting spent",
            queued.deadline_ms
        );
        assert!(
            queued.expires_at_ms <= queued_at + 2_500 + 100,
            "its token expires at {} and its bound ends at {}",
            queued.expires_at_ms,
            queued_at + 2_500
        );
    }

    // Eight preparations hold the places for as long as their bound lets them. A ninth with a
    // shorter bound waits for a place within that bound, does not reach one and asks nothing, and
    // it is given up on while the others are still going.
    let holders: Vec<_> = (0..8)
        .map(|_| {
            let broker = Arc::clone(&broker);
            let request = Arc::clone(&request);
            tokio::spawn(async move {
                broker
                    .prepare(&request, Duration::from_secs(5), &|| true)
                    .await
            })
        })
        .collect();
    host.until_asked(18).await;
    unavailable(
        broker
            .prepare(&request, Duration::from_millis(1_000), &|| true)
            .await,
    );
    assert!(
        holders.iter().all(|holder| !holder.is_finished()),
        "the preparation that waited for a place outlasted the bound of its own wait"
    );
    assert_eq!(
        host.count(),
        18,
        "a ninth preparation was asked with no place to spend"
    );

    // And the places come back when their preparations end, so the next one is asked.
    for holder in holders {
        unavailable(holder.await.expect("the preparation ends"));
    }
    unavailable(
        broker
            .prepare(&request, Duration::from_millis(2_000), &|| true)
            .await,
    );
    assert_eq!(host.count(), 19, "the places were not given back");
}

/// A call names a pending request only for an action that answers one: the rule the worker's route
/// applies once, before it chooses a route. A prompt, and a presentation action, that name a
/// resource are refused with `INVALID_ARGUMENT`; an answer that names one passes this rule (the
/// resource's own checks are the answer route's), and a call that names none passes it too.
#[test]
fn a_resource_is_named_only_by_an_action_that_answers_a_request() {
    let broker = agent_broker_with(std::sync::Arc::new(RecordingUpstream::default()));
    let answer: ActionDeclaration = serde_json::from_value(serde_json::json!({
        "id": "request.answer",
        "label": "Answer",
        "effect": "approval.respond",
        "implementation": { "type": "decision_destination", "decision": "decision" },
        "parameters": { "parameters": [{
            "name": "decision",
            "kind": { "type": "choice", "choices": [
                { "id": "allow", "label": "Allow" },
                { "id": "deny", "label": "Deny" },
            ] },
            "label": "Decision",
            "required": true,
        }] },
        "description": "an answer, as the package declares it",
        "confirmation_required": false,
    }))
    .expect("a declaration the manifest format reads");
    let refused = broker
        .register_actions(
            binding(),
            &[
                declared("prompt.submit", "upstream.prompt"),
                declared("view.refresh", "observe"),
                answer,
            ],
        )
        .expect("the actions are registered");
    assert!(refused.is_empty(), "{refused:?}");
    let resource =
        kr_protocol::ids::PendingResourceId::new(kr_protocol::scalars::Uuid::from_bytes([7; 16]));
    let call = |action: &str, resource_id: Nullable<kr_protocol::ids::PendingResourceId>| {
        let name = ActionName::new(action).expect("valid");
        let registered = broker
            .registered_action(binding(), &name)
            .expect("the binding is known")
            .expect("the action is registered");
        let params = PluginActionInvokeParams {
            target: target(1),
            plugin_id: PluginId::new("kalareach.codex").expect("valid"),
            action: name,
            draft_id: Nullable::null(),
            resource_id,
            parameters: Bytes::from(b"{}".to_vec()),
        };
        Broker::check_resource_named(&registered, &params)
    };
    for action in ["prompt.submit", "view.refresh"] {
        let refusal = call(action, Nullable::some(resource))
            .expect_err("an action that answers nothing names no resource");
        assert!(
            matches!(refusal, BrokerError::InvalidArgument(_)),
            "{action}: {refusal}"
        );
        assert!(
            refusal.to_string().contains(&format!(
                "{action} answers no pending request, and this call names one"
            )),
            "{refusal}"
        );
        call(action, Nullable::null()).expect("and naming none passes");
    }
    call("request.answer", Nullable::some(resource)).expect("an answer names its resource");
}
