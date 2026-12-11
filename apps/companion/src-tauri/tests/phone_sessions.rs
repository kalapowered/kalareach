//! A phone opens a paired host's sessions.
//!
//! The host is kr-controller's in-process daemon with a real session worker behind it: the
//! worker's own service, its question ledger and its broker, which a test gives one agent whose
//! upstream it records. The phone is this crate's backend on the mock runtime, paired with the
//! host, and every call below is made the way the page makes it, through the invoke path. A second
//! paired device holds a share of the same session where a test needs one.

#![cfg(unix)]

#[path = "../../../../crates/kr-controller/tests/net_support/mod.rs"]
mod net_support;
mod support;

use std::sync::Arc;
use std::time::{Duration, Instant};

use companion_tauri::connection::{Connection, Unopened};
use kr_protocol::agent::{AgentMutationTarget, AgentPromptParams, PromptText};
use kr_protocol::broker::{
    ActionProvenance, InstanceCapabilityIdentity, InstanceCapabilityRecord,
    InstanceCapabilityState, InstanceEvidenceSource, InstanceInvalidation,
};
use kr_protocol::gateway::RichOperation;
use kr_protocol::ids::{
    ActionId, AgentBindingRevision, AgentTurnId, ApplicationInstanceId, CapabilityId,
    CapabilityRevision, GrantId, InvitationId, SessionId, UpstreamRequestId,
};
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::{Nullable, TimestampMs};
use kr_protocol::sharing::{GrantRedeemParams, RoleSelection, SessionRole};
use kr_worker::broker::{
    BrokerError, PendingTransmission, UpstreamBody, UpstreamDispatch, UpstreamOutcome,
    UpstreamRequest,
};
use net_support::worker::{Adopted, Upstream, offer, revoke};
use net_support::{Host, proposal};
use serde_json::{Value, json};
use support::{
    Companion, ConnectionRead, LinkControl, Phone, RECONNECT_ROUND, WATCHDOG, connected,
    connection_reason, hostless_phone, member, pair_under, reconnected, release_of_another_level,
    through_rounds, unpaired_phone, unpaired_phone_controlled, wait_ended, with_member,
    without_member,
};

/// A pairing grant over every session whose history reaches back to the start, holding `rights`.
fn pairing(rights: &[ActionRight]) -> kr_protocol::pairing::ProposedGrant {
    let mut grant = proposal(rights);
    grant.history.lower_bound_ms = Nullable::some(TimestampMs::new(0));
    grant
}

/// A phone paired with the host under `grant`, and in contact with it.
async fn phone_under(adopted: &Adopted, grant: kr_protocol::pairing::ProposedGrant) -> Phone {
    let phone = unpaired_phone(&adopted.host);
    pair_under(&phone, &adopted.host, &adopted.owner, grant).await;
    connected(&phone.companion).await;
    phone
}

/// Calls a command that opens, leaves or reads about a session, as the page does.
fn open(
    companion: &Companion,
    session: SessionId,
    grant: Option<GrantId>,
    opening: &str,
) -> Result<Value, Value> {
    companion.call(
        "session_open",
        json!({
            "sessionId": session.to_string(),
            "grantId": grant.map(|grant| grant.to_string()),
            "opening": opening,
        }),
    )
}

fn leave(companion: &Companion, session: SessionId, opening: &str) {
    companion
        .call(
            "session_leave",
            json!({ "sessionId": session.to_string(), "opening": opening }),
        )
        .expect("a leave is accepted");
}

/// The session's subject, as the page names it in an agent call.
fn subject(session: SessionId, instance: ApplicationInstanceId) -> Value {
    json!({
        "session_id": session.to_string(),
        "application_instance_id": instance.to_string(),
    })
}

/// A prompt carrying its own text, for the agent `instance` of `session`.
fn prompt(session: SessionId, instance: ApplicationInstanceId, text: &str) -> Value {
    serde_json::to_value(AgentPromptParams {
        target: AgentMutationTarget {
            subject: kr_worker::broker::subject(session, instance),
            binding_revision: AgentBindingRevision::new(1),
        },
        draft_id: Nullable::null(),
        text: Nullable::some(PromptText::new(text).expect("a prompt")),
    })
    .expect("encodes")
}

/// The code a refusal carries.
fn code(refusal: &Value) -> &str {
    refusal["code"].as_str().expect("a refusal carries a code")
}

/// Redeems `invitation` as the phone, over a connection of the phone's own, as its Accept flow does.
async fn redeem(phone: &Phone, host: &Host, invitation_id: InvitationId) {
    let device = phone.companion.device();
    let paired = device
        .host_in_use()
        .expect("the records read")
        .expect("a host in use");
    let identity = device.pairing().paired_identity_for(&paired);
    let session = device
        .pairing()
        .link
        .connect_paired(&paired.credentials(), &identity)
        .await
        .expect("the phone connects");
    session
        .mutate(
            kr_protocol::method::Method::GrantRedeem,
            kr_protocol::envelope::ActionTarget::environment(host.environment_id),
            None,
            &json!({}),
            &GrantRedeemParams { invitation_id },
            kr_protocol::scalars::DurationMs::new(60_000),
        )
        .await
        .expect("the share is redeemed");
    session.close();
}

/// A share of `session` the host issues to the phone and the phone redeems.
async fn shared_with(
    adopted: &Adopted,
    phone: &Phone,
    session: SessionId,
    selection: RoleSelection,
) -> kr_protocol::grant::Grant {
    let paired = phone
        .companion
        .device()
        .host_in_use()
        .expect("the records read")
        .expect("a host");
    let record = adopted
        .host
        .network()
        .devices()
        .record_for_device(paired.device_id)
        .expect("readable")
        .expect("the phone's record");
    let offered = offer(&adopted.host, session, &record, selection).await;
    redeem(phone, &adopted.host, offered.preview.invitation_id).await;
    offered.grant
}

/// Waits until `until` accepts a standing event for the opening, and returns it.
async fn heard(companion: &Companion, opening: &str, until: impl Fn(&Value) -> bool) -> Value {
    tokio::time::timeout(WATCHDOG, async {
        loop {
            for text in companion.standing.texts() {
                let event: Value = serde_json::from_str(&text).expect("an event");
                if event["opening"] == opening && until(&event["standing"]) {
                    return event;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the page is told")
}

/// KR-REQ-19.08: a phone paired with a host reads a session's conversation, prompts its agent and
/// answers its question over the paired connection, as the page does, with a real worker behind the
/// daemon. The screen's open says what the host decided and not what the pairing proposed.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_a_phone_reads_prompts_and_answers_a_paired_hosts_session() {
    let adopted = Adopted::start(1).await;
    let worker = &adopted.workers[0];
    let upstream = Arc::new(Upstream::default());
    let instance = worker.register_agent(Arc::clone(&upstream));
    worker
        .service
        .broker()
        .observe(
            instance,
            kr_worker::broker::HistoryKind::Notification,
            "ready when you are",
            TimestampMs::new(2),
        )
        .expect("the agent has said something");
    let question = worker.ask("push-after-failures");
    let session = worker.session_id;
    let phone = phone_under(
        &adopted,
        pairing(&[
            ActionRight::SessionView,
            ActionRight::AgentPrompt,
            ActionRight::QuestionRespond,
        ]),
    )
    .await;
    let companion = &phone.companion;

    // Opened, the screen is told what the host decided.
    let standing = open(companion, session, None, "first-opening").expect("the session opens");
    assert_eq!(standing["state"], "open", "{standing}");
    assert_eq!(standing["via"], "pairing");
    let mut actions: Vec<String> =
        serde_json::from_value(standing["actions"].clone()).expect("rights");
    actions.sort();
    assert_eq!(
        actions,
        ["agent.prompt", "question.respond", "session.view"]
    );

    // The conversation: the instance, its capabilities, what it said.
    let agents = companion
        .call(
            "session_agents",
            json!({ "sessionId": session.to_string(), "opening": "first-opening" }),
        )
        .expect("the agents are read");
    assert_eq!(
        agents["instances"]["instances"][0]["application_instance_id"],
        instance.to_string()
    );
    let capabilities = companion
        .call(
            "agent_capabilities",
            json!({ "params": { "subject": subject(session, instance) }, "opening": "first-opening" }),
        )
        .expect("the capabilities are read");
    assert_eq!(capabilities["binding"]["binding_revision"], "1");
    let snapshot = companion
        .call(
            "agent_snapshot",
            json!({
                "params": { "subject": subject(session, instance), "from_node": null },
                "opening": "first-opening",
            }),
        )
        .expect("the conversation is read");
    assert_eq!(snapshot["entries"].as_array().map(Vec::len), Some(1));

    // The composer: a prompt reaches the agent's upstream once, and its receipt settles.
    let settled = companion
        .call(
            "agent_prompt_submit",
            json!({ "params": prompt(session, instance, "run the tests"), "opening": "first-opening" }),
        )
        .expect("the prompt is submitted");
    assert!(
        settled["value"].is_object() || settled["receipt"].is_object(),
        "{settled}"
    );
    assert_eq!(upstream.prompts(), ["run the tests"]);

    // The agent's question, read on the screen's link and answered.
    let read = companion
        .call(
            "question_read",
            json!({
                "params": { "session_id": session.to_string(), "question_id": null, "include_resolved": false },
                "opening": "first-opening",
            }),
        )
        .expect("the questions are read");
    let listed = &read["questions"][0];
    assert_eq!(listed["question_id"], question.question_id.to_string());
    let answered = companion
        .call(
            "question_answer",
            json!({
                "params": {
                    "session_id": session.to_string(),
                    "question_id": question.question_id.to_string(),
                    "expected_revision": listed["revision"],
                    "answer": { "kind": "decision", "decided": true },
                },
                "opening": "first-opening",
            }),
        )
        .expect("the question is answered");
    assert_eq!(answered["outcome"], "taken", "{answered}");

    leave(companion, session, "first-opening");
    adopted.stop().await;
}

/// One operation a running agent's upstream was handed: what it is, the turn it names and its text.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Handed {
    operation: RichOperation,
    turn: Option<String>,
    text: Option<String>,
}

/// An agent's upstream that settles every operation it is handed and records it.
#[derive(Debug, Default)]
struct Handing {
    handed: std::sync::Mutex<Vec<Handed>>,
}

impl Handing {
    /// Every operation the host handed over, in order.
    fn handed(&self) -> Vec<Handed> {
        self.handed
            .lock()
            .expect("the record is not poisoned")
            .clone()
    }
}

impl UpstreamDispatch for Handing {
    fn admit(&self, _request: &UpstreamRequest) -> Result<(), BrokerError> {
        Ok(())
    }

    fn submit(&self, request: &UpstreamRequest) -> Result<PendingTransmission, BrokerError> {
        let text = match &request.body {
            UpstreamBody::Prompt { text, .. } => text.clone(),
            UpstreamBody::Steer { text } => Some(text.clone()),
            _ => None,
        };
        self.handed
            .lock()
            .expect("the record is not poisoned")
            .push(Handed {
                operation: request.operation,
                turn: request
                    .turn_id
                    .as_ref()
                    .map(|turn| turn.as_str().to_owned()),
                text,
            });
        Ok(PendingTransmission::settled(Ok(UpstreamOutcome {
            upstream_request_id: Some(UpstreamRequestId::new("upstream-1").expect("valid")),
            turn_id: request.turn_id.clone(),
            provenance: ActionProvenance::UpstreamTypedRpc,
        })))
    }
}

/// The turn the agent below is running.
const RUNNING: &str = "turn-1";

/// A paired host with one agent that is running a turn and takes a queued prompt, a steer and a
/// cancel, and a phone that holds the rights to send each, with the session open on it.
struct Running {
    adopted: Adopted,
    phone: Phone,
    session: SessionId,
    instance: ApplicationInstanceId,
    upstream: Arc<Handing>,
}

impl Running {
    async fn start() -> Self {
        let adopted = Adopted::start(1).await;
        let worker = &adopted.workers[0];
        let upstream = Arc::new(Handing::default());
        let instance = worker.register_agent_on(Arc::clone(&upstream) as Arc<dyn UpstreamDispatch>);
        let broker = worker.service.broker();
        for name in ["agent.prompt.queue", "agent.steer", "agent.cancel"] {
            broker
                .record_capability(InstanceCapabilityRecord {
                    capability_id: CapabilityId::new(name).expect("valid"),
                    capability_version: "1".to_owned(),
                    application_instance_id: instance,
                    identity: InstanceCapabilityIdentity::default(),
                    revision: CapabilityRevision::new(1),
                    state: InstanceCapabilityState::QualifiedAvailable,
                    source: InstanceEvidenceSource::HostProbe,
                    invalidated_by: [InstanceInvalidation::BindingChanged].into_iter().collect(),
                    disabled_reason: Nullable::null(),
                    observed_at: TimestampMs::new(1),
                })
                .expect("the capability is recorded");
        }
        broker
            .set_turn(instance, Some(AgentTurnId::new(RUNNING).expect("valid")))
            .expect("a turn is running");
        let session = worker.session_id;
        let phone = phone_under(
            &adopted,
            pairing(&[
                ActionRight::SessionView,
                ActionRight::AgentPrompt,
                ActionRight::AgentCancel,
            ]),
        )
        .await;
        let standing =
            open(&phone.companion, session, None, "running-opening").expect("the session opens");
        assert_eq!(standing["state"], "open", "{standing}");
        let running = Self {
            adopted,
            phone,
            session,
            instance,
            upstream,
        };
        // What the composer offers its controls from: the turn that runs and a capability each.
        assert_eq!(running.turn(), RUNNING);
        running
    }

    /// The turn the phone reads the agent to be running, `null` where it runs none.
    fn turn(&self) -> Value {
        let capabilities = self
            .phone
            .companion
            .call(
                "agent_capabilities",
                json!({
                    "params": { "subject": subject(self.session, self.instance) },
                    "opening": "running-opening",
                }),
            )
            .expect("the capabilities are read");
        capabilities["binding"]["turn_id"].clone()
    }

    /// The target of a steer or a cancel, at the binding revision the phone read.
    fn target(&self) -> Value {
        json!({ "subject": subject(self.session, self.instance), "binding_revision": "1" })
    }

    /// Calls `command` as the page does, with the one opening of the session.
    fn call(&self, command: &str, params: Value) -> Result<Value, Value> {
        self.phone.companion.call(
            command,
            json!({ "params": params, "opening": "running-opening" }),
        )
    }

    async fn stop(self) {
        leave(&self.phone.companion, self.session, "running-opening");
        self.adopted.stop().await;
    }
}

/// What the page reads as "Applied": the host answered with the method's own result, which it does
/// only for an action it performed, and the answer was not lost. The result names the turn the
/// action acted on, and what the upstream called it.
fn applied(settled: &Value, turn: Value) {
    assert_eq!(settled["answer_lost"], false, "{settled}");
    assert_eq!(settled["receipt"], Value::Null, "{settled}");
    assert_eq!(
        settled["value"],
        json!({
            "binding_revision": "1",
            "provenance": "upstream_typed_rpc",
            "turn_id": turn,
            "upstream_request_id": "upstream-1",
        }),
        "{settled}"
    );
}

/// KR-REQ-13.12: a phone paired with a host queues a prompt behind its agent's running turn. The
/// agent's upstream is handed the prompt as a queued one, with its text, and the turn that runs is
/// not touched; the phone's own read of the agent still shows that turn running.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_phone_queues_a_prompt_behind_the_running_turn_of_a_paired_host() {
    let running = Running::start().await;

    let settled = running
        .call(
            "agent_prompt_queue",
            prompt(running.session, running.instance, "then run the tests"),
        )
        .expect("the prompt is queued");

    applied(&settled, Value::Null);
    assert_eq!(
        running.upstream.handed(),
        [Handed {
            operation: RichOperation::PromptQueue,
            turn: None,
            text: Some("then run the tests".to_owned()),
        }]
    );
    assert_eq!(running.turn(), RUNNING);
    running.stop().await;
}

/// KR-REQ-13.12: a phone paired with a host steers its agent's running turn. The agent's upstream
/// is handed the steer, naming that turn, with its text; the turn goes on, and the phone's own read
/// still shows it running.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_phone_steers_the_running_turn_of_a_paired_host() {
    let running = Running::start().await;

    let settled = running
        .call(
            "agent_turn_steer",
            json!({ "target": running.target(), "turn_id": RUNNING, "text": "use the other file" }),
        )
        .expect("the turn is steered");

    applied(&settled, json!(RUNNING));
    assert_eq!(
        running.upstream.handed(),
        [Handed {
            operation: RichOperation::TurnSteer,
            turn: Some(RUNNING.to_owned()),
            text: Some("use the other file".to_owned()),
        }]
    );
    assert_eq!(running.turn(), RUNNING);
    running.stop().await;
}

/// KR-REQ-13.12: a phone paired with a host cancels its agent's running turn. The agent's upstream
/// is handed the cancel of that turn and nothing else; the turn stays on the host's record until
/// the upstream reports its end, and then the phone's own read shows no turn, so that its composer
/// offers neither Steer nor Interrupt.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_phone_cancels_the_running_turn_of_a_paired_host() {
    let running = Running::start().await;

    let settled = running
        .call(
            "agent_turn_cancel",
            json!({ "target": running.target(), "turn_id": RUNNING }),
        )
        .expect("the turn is cancelled");

    applied(&settled, json!(RUNNING));
    assert_eq!(
        running.upstream.handed(),
        [Handed {
            operation: RichOperation::TurnCancel,
            turn: Some(RUNNING.to_owned()),
            text: None,
        }]
    );
    assert_eq!(
        running.turn(),
        RUNNING,
        "the upstream has not said it ended"
    );
    running.adopted.workers[0]
        .service
        .broker()
        .set_turn(running.instance, None)
        .expect("the turn ends");
    assert_eq!(running.turn(), Value::Null);
    running.stop().await;
}

/// KR-REQ-19.08: commands from outside a session screen reach the sessions of a paired host over
/// links of their own. Two sessions answer `question.read` on one phone, which one connection
/// could not do, and a share-only session is not reachable from there.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_a_phone_reads_the_questions_of_two_sessions_without_opening_either() {
    let adopted = Adopted::start(2).await;
    let (first, second) = (&adopted.workers[0], &adopted.workers[1]);
    first.ask("one");
    second.ask("two");
    let phone = phone_under(
        &adopted,
        pairing(&[ActionRight::SessionView, ActionRight::QuestionRespond]),
    )
    .await;
    for worker in [first, second] {
        let read = phone
            .companion
            .call(
                "question_read",
                json!({
                    "params": {
                        "session_id": worker.session_id.to_string(),
                        "question_id": null,
                        "include_resolved": false,
                    },
                }),
            )
            .expect("each session's questions are read");
        assert_eq!(
            read["questions"].as_array().map(Vec::len),
            Some(1),
            "{read}"
        );
    }
    adopted.stop().await;
}

/// KR-REQ-19.08: a share ends the screen that runs under it and nothing else. The page is told
/// with the host's reason; the main connection still lists the sessions, and the phone's other
/// session, opened under the pairing, is still served.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_a_shares_end_is_told_to_its_screen_and_ends_nothing_else() {
    let adopted = Adopted::start(2).await;
    let (shared, own) = (&adopted.workers[0], &adopted.workers[1]);
    shared.ask("shared");
    own.ask("own");
    let mut grant = pairing(&[ActionRight::SessionView, ActionRight::QuestionRespond]);
    grant.session_selector = kr_protocol::grant::SessionSelector::These {
        session_ids: [own.session_id].into_iter().collect(),
    };
    let phone = phone_under(&adopted, grant).await;
    let companion = &phone.companion;
    let share = shared_with(
        &adopted,
        &phone,
        shared.session_id,
        RoleSelection::plain(SessionRole::Controller),
    )
    .await;

    let under_share = open(
        companion,
        shared.session_id,
        Some(share.grant_id),
        "share-1",
    )
    .expect("the share opens");
    assert_eq!(under_share["via"], "share", "{under_share}");
    open(companion, own.session_id, None, "own-1").expect("the pairing opens its own session");
    let questions = |session: SessionId, opening: &str| {
        companion.call(
            "question_read",
            json!({
                "params": { "session_id": session.to_string(), "question_id": null, "include_resolved": false },
                "opening": opening,
            }),
        )
    };
    questions(shared.session_id, "share-1").expect("served under the share");
    questions(own.session_id, "own-1").expect("served under the pairing");

    revoke(&adopted.host, share.grant_id).await;

    let told = heard(companion, "share-1", |standing| {
        standing["state"] == "ended"
    })
    .await;
    assert_eq!(told["standing"]["reason"], "revoked");
    let refused = questions(shared.session_id, "share-1").expect_err("the screen's commands stop");
    assert_eq!(code(&refused), "PERMISSION_DENIED", "{refused}");
    questions(own.session_id, "own-1").expect("the other session's link stands");
    let listed = companion
        .call(
            "session_list",
            json!({ "params": { "environment_id": null, "include_closed": false } }),
        )
        .expect("the main connection stands");
    assert_eq!(listed["sessions"].as_array().map(Vec::len), Some(1));
    adopted.stop().await;
}

/// KR-REQ-19.08: a link lost without the grant ending is reached again as the same opening, and the
/// page is told both. The screen's commands work again on the new link.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_a_lost_link_is_reached_again_as_the_same_opening() {
    use tauri::Manager as _;

    let adopted = Adopted::start(1).await;
    let worker = &adopted.workers[0];
    worker.ask("one");
    let session = worker.session_id;
    let phone = phone_under(
        &adopted,
        pairing(&[ActionRight::SessionView, ActionRight::QuestionRespond]),
    )
    .await;
    let companion = &phone.companion;
    open(companion, session, None, "kept-opening").expect("the session opens");
    let read = || {
        companion.call(
            "question_read",
            json!({
                "params": { "session_id": session.to_string(), "question_id": null, "include_resolved": false },
                "opening": "kept-opening",
            }),
        )
    };
    read().expect("served");

    companion
        .app
        .state::<companion_tauri::AppState>()
        .paired_links()
        .lose_connection(session);

    heard(companion, "kept-opening", |standing| {
        standing["state"] == "reconnecting"
    })
    .await;
    let again = tokio::time::timeout(WATCHDOG, async {
        loop {
            let texts = companion.standing.texts();
            let last: Value =
                serde_json::from_str(texts.last().expect("an event")).expect("an event");
            if last["standing"]["state"] == "open" {
                return last;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the session is reached again");
    assert_eq!(again["opening"], "kept-opening");
    read().expect("served on the new link");
    adopted.stop().await;
}

/// KR-REQ-19.08: a command belongs to the opening it names. After another opening of the session
/// replaces it, a command prepared under the first executes nowhere: the agent is prompted by the
/// second and not by the first. A token is used once, one that is not well formed is refused, and
/// a leave that arrives before its open leaves no link.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_a_command_prepared_under_a_replaced_opening_executes_nowhere() {
    let adopted = Adopted::start(1).await;
    let worker = &adopted.workers[0];
    let upstream = Arc::new(Upstream::default());
    let instance = worker.register_agent(Arc::clone(&upstream));
    let session = worker.session_id;
    let phone = phone_under(
        &adopted,
        pairing(&[ActionRight::SessionView, ActionRight::AgentPrompt]),
    )
    .await;
    let companion = &phone.companion;
    let submit = |text: &str, opening: &str| {
        companion.call(
            "agent_prompt_submit",
            json!({ "params": prompt(session, instance, text), "opening": opening }),
        )
    };

    open(companion, session, None, "opening-a").expect("the first opening");
    submit("from a", "opening-a").expect("served under the first opening");
    open(companion, session, None, "opening-b").expect("the second opening replaces it");
    let stale = submit("from a, late", "opening-a").expect_err("the first opening is replaced");
    assert_eq!(code(&stale), "STALE_SESSION", "{stale}");
    submit("from b", "opening-b").expect("served under the second opening");
    assert_eq!(upstream.prompts(), ["from a", "from b"]);

    // A token is used once, and is chosen from letters, digits and dashes.
    let reused = open(companion, session, None, "opening-a").expect_err("a used token");
    assert_eq!(code(&reused), "INVALID_ARGUMENT", "{reused}");
    let badly_formed = open(companion, session, None, "not a token!").expect_err("a bad token");
    assert_eq!(code(&badly_formed), "INVALID_ARGUMENT", "{badly_formed}");

    // A leave that arrives before its open marks the token, so the open that follows installs
    // nothing and a command under it executes nowhere.
    leave(companion, session, "opening-c");
    let late = open(companion, session, None, "opening-c").expect_err("a token already left");
    assert_eq!(code(&late), "INVALID_ARGUMENT", "{late}");
    let after_leave = submit("from c", "opening-c").expect_err("no such opening");
    assert_eq!(code(&after_leave), "STALE_SESSION", "{after_leave}");
    assert_eq!(upstream.prompts(), ["from a", "from b"]);
    adopted.stop().await;
}

/// KR-REQ-19.08: an approval the agent asks for is found among the session's requests, inspected
/// and decided by the phone, over the paired connection, and the worker's broker takes the decision.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_a_phone_decides_an_approval_the_agent_asked_for() {
    let adopted = Adopted::start(1).await;
    let worker = &adopted.workers[0];
    let upstream = Arc::new(Upstream::default());
    let instance = worker.register_agent(Arc::clone(&upstream));
    let resource = worker.offer_approval(instance, Arc::clone(&upstream) as _, None);
    let session = worker.session_id;
    let phone = phone_under(
        &adopted,
        pairing(&[ActionRight::SessionView, ActionRight::AgentApprovalRespond]),
    )
    .await;
    let companion = &phone.companion;
    open(companion, session, None, "approval-screen").expect("the session opens");

    let agents = companion
        .call(
            "session_agents",
            json!({ "sessionId": session.to_string(), "opening": "approval-screen" }),
        )
        .expect("the agents are read");
    let pending: Vec<&str> = agents["resources"]
        .as_array()
        .expect("resources")
        .iter()
        .filter_map(|resource| resource["resource_id"].as_str())
        .collect();
    assert_eq!(pending, [resource.to_string()]);
    let inspected = companion
        .call(
            "agent_approval_inspect",
            json!({
                "params": { "subject": subject(session, instance), "resource_id": resource.to_string() },
                "opening": "approval-screen",
            }),
        )
        .expect("the approval is inspected");
    assert!(inspected.is_object(), "{inspected}");

    let decided = companion
        .call(
            "agent_approval_respond",
            json!({
                "params": {
                    "target": { "subject": subject(session, instance), "binding_revision": "1" },
                    "resource_id": resource.to_string(),
                    "option_id": "allow",
                },
                "opening": "approval-screen",
            }),
        )
        .expect("the decision is taken");
    assert!(
        decided["value"].is_object() || decided["receipt"].is_object(),
        "{decided}"
    );
    assert_ne!(
        worker
            .service
            .broker()
            .pending(resource)
            .expect("held")
            .state,
        kr_protocol::gateway::PendingState::Pending,
        "the broker took the decision"
    );
    adopted.stop().await;
}

/// KR-REQ-19.08: a phone that holds a share and nothing else prompts the share's session, and the
/// host decides the prompt under the share: a pairing that admits no session could not.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_a_phone_acts_under_the_share_it_opened_the_session_with() {
    let adopted = Adopted::start(1).await;
    let worker = &adopted.workers[0];
    let upstream = Arc::new(Upstream::default());
    let instance = worker.register_agent(Arc::clone(&upstream));
    let session = worker.session_id;
    let mut grant = pairing(&[ActionRight::SessionView]);
    grant.session_selector = kr_protocol::grant::SessionSelector::None;
    let phone = phone_under(&adopted, grant).await;
    let companion = &phone.companion;
    let asked = worker.ask("under-the-share");
    let share = shared_with(
        &adopted,
        &phone,
        session,
        RoleSelection {
            include_question_respond: true,
            named_questions: [asked.question_id].into_iter().collect(),
            ..RoleSelection::plain(SessionRole::Controller)
        },
    )
    .await;

    // The pairing admits no session, so the screen is opened under the share it names.
    let refused = open(companion, session, None, "no-share").expect_err("the pairing admits none");
    assert_eq!(code(&refused), "PERMISSION_DENIED", "{refused}");
    let standing = open(companion, session, Some(share.grant_id), "under-share").expect("opens");
    assert_eq!(standing["via"], "share", "{standing}");
    assert_eq!(standing["grant_id"], share.grant_id.to_string());
    companion
        .call(
            "agent_prompt_submit",
            json!({ "params": prompt(session, instance, "under the share"), "opening": "under-share" }),
        )
        .expect("the prompt is decided under the share");
    assert_eq!(upstream.prompts(), ["under the share"]);

    // A question is answered under the share too: the pairing holds no right to answer.
    let read = companion
        .call(
            "question_read",
            json!({
                "params": { "session_id": session.to_string(), "question_id": null, "include_resolved": false },
                "opening": "under-share",
            }),
        )
        .expect("the question is read under the share");
    let listed = &read["questions"][0];
    assert_eq!(listed["question_id"], asked.question_id.to_string());
    let answered = companion
        .call(
            "question_answer",
            json!({
                "params": {
                    "session_id": session.to_string(),
                    "question_id": asked.question_id.to_string(),
                    "expected_revision": listed["revision"],
                    "answer": { "kind": "decision", "decided": true },
                },
                "opening": "under-share",
            }),
        )
        .expect("the answer is decided under the share");
    assert_eq!(answered["outcome"], "taken", "{answered}");

    // A command from outside a screen is decided under the pairing, which admits no session.
    let ambient = companion
        .call(
            "question_read",
            json!({
                "params": { "session_id": session.to_string(), "question_id": null, "include_resolved": false },
            }),
        )
        .expect_err("a share-only session is not reachable from outside its screen");
    assert_eq!(code(&ambient), "PERMISSION_DENIED", "{ambient}");
    adopted.stop().await;
}

/// KR-REQ-19.08: leaving a screen with a prompt in flight does not turn the prompt into an unknown
/// outcome: the link closes after the worker has answered, and the screen's commands stop at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_a_leave_waits_for_the_prompt_in_flight() {
    let adopted = Adopted::start(1).await;
    let worker = &adopted.workers[0];
    let upstream = Arc::new(net_support::worker::HeldUpstream::default());
    let instance = worker.register_agent_on(Arc::clone(&upstream) as _);
    let session = worker.session_id;
    let phone = phone_under(
        &adopted,
        pairing(&[ActionRight::SessionView, ActionRight::AgentPrompt]),
    )
    .await;
    let companion = &phone.companion;
    open(companion, session, None, "leaving-screen").expect("the session opens");

    let sending = companion.start_call(
        "agent_prompt_submit",
        json!({ "params": prompt(session, instance, "in flight"), "opening": "leaving-screen" }),
    );
    tokio::time::timeout(WATCHDOG, async {
        while upstream.prompts().is_empty() {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the prompt reaches the agent's upstream");

    leave(companion, session, "leaving-screen");
    let stopped = companion
        .call(
            "session_agents",
            json!({ "sessionId": session.to_string(), "opening": "leaving-screen" }),
        )
        .expect_err("the screen's commands stop at once");
    assert_eq!(code(&stopped), "STALE_SESSION", "{stopped}");
    assert!(!sending.is_finished(), "the prompt is still in flight");

    upstream.release();
    let settled = tokio::time::timeout(WATCHDOG, sending)
        .await
        .expect("the prompt is answered")
        .expect("the call ran")
        .expect("the prompt is not turned into a refusal by the leave");
    assert!(
        settled["value"].is_object() || settled["receipt"].is_object(),
        "{settled}"
    );
    adopted.stop().await;
}

/// KR-REQ-19.08 and section 9: a prompt the host cannot establish reaches the page as an action it
/// has an identifier for, not as a refusal, and the screen's link goes on standing. The page can ask
/// what became of it under the same opening, and is told what the host's record says.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_a_prompt_the_host_cannot_establish_reaches_the_page_with_its_action() {
    let adopted = Adopted::start(1).await;
    let worker = &adopted.workers[0];
    let upstream = Arc::new(net_support::worker::HeldUpstream::default());
    let instance = worker.register_agent_on(Arc::clone(&upstream) as _);
    let session = worker.session_id;
    let phone = phone_under(
        &adopted,
        pairing(&[ActionRight::SessionView, ActionRight::AgentPrompt]),
    )
    .await;
    let companion = &phone.companion;
    open(companion, session, None, "unknown-screen").expect("the session opens");

    // The agent's upstream takes the frame and never answers, so the worker, at its own deadline,
    // answers that the outcome cannot be established.
    let settled = companion
        .call(
            "agent_prompt_submit",
            json!({ "params": prompt(session, instance, "never answered"), "opening": "unknown-screen" }),
        )
        .expect("an outcome nobody can establish is an answer with its action, not a refusal");
    assert_eq!(
        upstream.prompts().len(),
        1,
        "the frame reached the upstream once"
    );
    assert!(settled["receipt"].is_null(), "{settled}");
    assert!(settled["value"].is_null(), "{settled}");
    let action_id = settled["action_id"]
        .as_str()
        .unwrap_or_else(|| panic!("the answer names the action: {settled}"))
        .to_owned();

    // The link the answer came on is still the screen's: the answer said nothing against it.
    companion
        .call(
            "session_agents",
            json!({ "sessionId": session.to_string(), "opening": "unknown-screen" }),
        )
        .expect("the screen's link stands");
    // And the host's record of the action is read on it, under the opening.
    let read = companion
        .call(
            "action_read",
            json!({"pairedDraft":false,
                "params": { "action_id": action_id, "session_id": session.to_string() },
                "opening": "unknown-screen",
            }),
        )
        .expect("the receipt is read under the opening");
    assert_eq!(read["receipt"]["state"], "unknown", "{read}");
    // A record that still says unknown does not settle it: the link goes on counting the action.
    {
        use tauri::Manager as _;
        let state = companion.app.state::<companion_tauri::AppState>();
        assert_eq!(
            state
                .paired_links()
                .unresolved(session, "unknown-screen")
                .await,
            Some(1),
            "the action nobody knows the end of stays in the link's book"
        );
    }

    upstream.release();
    adopted.stop().await;
}

/// KR-REQ-12.18 and section 9: over a paired host an action is read and released on the link it was
/// sent on. A prompt the host cannot establish is sent with no opening, so on the session's ambient
/// link; its receipt is read there with the session named and no opening, and the release of the
/// action goes to the same link's book. A receipt the worker does not hold is the worker's own
/// refusal, which releases nothing, and a read that names no session is the application's.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_12_18_a_paired_host_reads_and_releases_an_action_on_the_ambient_link_it_was_sent_on()
 {
    let adopted = Adopted::start(1).await;
    let worker = &adopted.workers[0];
    let upstream = Arc::new(net_support::worker::HeldUpstream::default());
    let instance = worker.register_agent_on(Arc::clone(&upstream) as _);
    let session = worker.session_id;
    let phone = phone_under(
        &adopted,
        pairing(&[ActionRight::SessionView, ActionRight::AgentPrompt]),
    )
    .await;
    let companion = &phone.companion;
    // The pairing's own opening of the session is the session's ambient link.
    open(companion, session, None, "screen").expect("the session opens");

    let sent = companion
        .call(
            "agent_prompt_submit",
            json!({ "params": prompt(session, instance, "never answered") }),
        )
        .expect("an outcome nobody can establish is an answer with its action");
    let action_id = sent["action_id"]
        .as_str()
        .unwrap_or_else(|| panic!("the answer names the action: {sent}"))
        .to_owned();
    use tauri::Manager as _;
    let state = companion.app.state::<companion_tauri::AppState>();
    assert_eq!(
        state.paired_links().unresolved(session, "screen").await,
        Some(1),
        "the prompt is in the ambient link's book"
    );

    // The receipt is read with the session named and no opening: on the link the prompt used.
    let read = companion.call(
        "action_read",
        json!({"pairedDraft":false, "params": { "action_id": action_id, "session_id": session.to_string() } }),
    );
    assert!(
        read.is_ok(),
        "a paired host's receipt is read on the session's ambient link: {read:?}"
    );
    let read = read.expect("checked above");
    assert_eq!(read["receipt"]["state"], "unknown", "{read}");

    // The release goes to the same link, and lets go of that action alone.
    companion
        .call(
            "agent_action_settle",
            json!({ "params": { "session_id": session.to_string(), "action_id": action_id } }),
        )
        .expect("the ambient link lets the action go");
    assert_eq!(
        state.paired_links().unresolved(session, "screen").await,
        Some(0),
        "the release emptied the link's book"
    );

    // A receipt the worker holds none of is the worker's own refusal, on the same link.
    let missing = companion
        .call(
            "action_read",
            json!({"pairedDraft":false, "params": {
                "action_id": ActionId::new(kr_ipc::new_uuid()).to_string(),
                "session_id": session.to_string(),
            } }),
        )
        .expect_err("the worker holds no such receipt");
    assert_eq!(code(&missing), "INVALID_ARGUMENT", "{missing}");
    assert!(
        missing["message"]
            .as_str()
            .is_some_and(|words| words.contains("no receipt")),
        "the worker says it holds no receipt: {missing}"
    );

    // A read that names no session is refused before any link: nothing resolves the session.
    let unnamed = companion
        .call(
            "action_read",
            json!({"pairedDraft":false, "params": { "action_id": action_id, "session_id": null } }),
        )
        .expect_err("a paired host's receipt is read for a session");
    assert_eq!(code(&unnamed), "INVALID_ARGUMENT", "{unnamed}");
    assert!(
        !unnamed["message"]
            .as_str()
            .is_some_and(|words| words.contains("no receipt")),
        "the application refused it, not the worker: {unnamed}"
    );

    upstream.release();
    adopted.stop().await;
}

/// KR-REQ-12.18 and section 9: over a paired host a receipt is read and an action released on the
/// link the action was answered on, for as long as that link lives, and a screen that opens after
/// the answer does not take them. The prompt goes with no screen open, so on the session's ambient
/// link. The session's screen opens afterwards and has a link of its own with an empty book. The
/// receipt is read and the action released with no opening, and the ambient link's book is the one
/// that empties, while the screen link's book stays as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_12_18_a_paired_host_reads_and_releases_an_action_on_the_link_that_answered_it_when_a_screen_opens_later()
 {
    let adopted = Adopted::start(1).await;
    let worker = &adopted.workers[0];
    let upstream = Arc::new(net_support::worker::HeldUpstream::default());
    let instance = worker.register_agent_on(Arc::clone(&upstream) as _);
    let session = worker.session_id;
    let phone = phone_under(
        &adopted,
        pairing(&[ActionRight::SessionView, ActionRight::AgentPrompt]),
    )
    .await;
    let companion = &phone.companion;
    use tauri::Manager as _;
    let state = companion.app.state::<companion_tauri::AppState>();

    let sent = companion
        .call(
            "agent_prompt_submit",
            json!({ "params": prompt(session, instance, "never answered") }),
        )
        .expect("an outcome nobody can establish is an answer with its action");
    let action_id = sent["action_id"]
        .as_str()
        .unwrap_or_else(|| panic!("the answer names the action: {sent}"))
        .to_owned();
    assert_eq!(
        state
            .paired_links()
            .ambient_book(session)
            .await
            .map(|book| book.len()),
        Some(1),
        "the prompt is in the ambient link's book"
    );

    // The screen opens after the answer: its link is another, and its book is empty.
    open(companion, session, None, "screen").expect("the session opens");
    assert_eq!(
        state.paired_links().unresolved(session, "screen").await,
        Some(0),
        "the screen's link holds nothing"
    );

    // The receipt is read with the session named and no opening, on the link the prompt went on.
    let read = companion.call(
        "action_read",
        json!({"pairedDraft":false, "params": { "action_id": action_id, "session_id": session.to_string() } }),
    );
    assert!(
        read.is_ok(),
        "the receipt is read on the link the prompt went on: {read:?}"
    );
    let read = read.expect("checked above");
    assert_eq!(read["receipt"]["state"], "unknown", "{read}");

    // The release goes to the same link.
    companion
        .call(
            "agent_action_settle",
            json!({ "params": { "session_id": session.to_string(), "action_id": action_id } }),
        )
        .expect("the link the prompt went on lets the action go");
    assert_eq!(
        state
            .paired_links()
            .ambient_book(session)
            .await
            .map(|book| book.len()),
        Some(0),
        "the release emptied the book of the link the prompt went on"
    );
    assert_eq!(
        state.paired_links().unresolved(session, "screen").await,
        Some(0),
        "and the screen's link's book is as it was"
    );

    upstream.release();
    adopted.stop().await;
}

/// KR-REQ-23.24: a prompt whose outcome the host cannot establish is an uncertain outcome, and a
/// later prompt for the same conversation is admitted only as an explicit later request that names
/// that action and the revision of its record the phone read. The command sends the quote it is
/// given and none of its own: the host refuses a later prompt that names nothing, and one that names
/// a revision the phone was not shown.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_23_24_a_later_prompt_after_an_unknown_one_is_admitted_only_with_the_quote_of_what_was_read()
 {
    let adopted = Adopted::start(1).await;
    let worker = &adopted.workers[0];
    let upstream = Arc::new(net_support::worker::HeldUpstream::default());
    let instance = worker.register_agent_on(Arc::clone(&upstream) as _);
    let session = worker.session_id;
    let phone = phone_under(
        &adopted,
        pairing(&[ActionRight::SessionView, ActionRight::AgentPrompt]),
    )
    .await;
    let companion = &phone.companion;
    open(companion, session, None, "screen").expect("the session opens");

    // The first prompt's outcome nobody can establish: the answer names the action.
    let first = companion
        .call(
            "agent_prompt_submit",
            json!({ "params": prompt(session, instance, "first"), "opening": "screen" }),
        )
        .expect("an outcome nobody can establish is an answer with its action");
    let action_id = first["action_id"]
        .as_str()
        .unwrap_or_else(|| panic!("the answer names the action: {first}"))
        .to_owned();
    // The phone reads the host's record of it: this is what the person is shown.
    let read = companion
        .call(
            "action_read",
            json!({"pairedDraft":false,
                "params": { "action_id": action_id, "session_id": session.to_string() },
                "opening": "screen",
            }),
        )
        .expect("the record is read under the opening");
    assert_eq!(read["receipt"]["state"], "unknown", "{read}");
    let shown: u64 = read["receipt"]["revision"]
        .as_str()
        .expect("a revision")
        .parse()
        .expect("a number");

    let later = |text: &str, quote: Option<Value>| {
        let mut call = json!({ "params": prompt(session, instance, text), "opening": "screen" });
        if let Some(quote) = quote {
            call["supersedes"] = quote;
        }
        companion.call("agent_prompt_submit", call)
    };

    // A later prompt that names nothing is the host's refusal, and nothing reached the agent.
    let bare = later("second", None).expect_err("the earlier outcome has not been shown");
    assert_eq!(code(&bare), "DRAFT_CONFLICT", "{bare}");
    // So is one that names a revision the phone was never shown: the command sends what it is
    // given, and does not mend it.
    let unseen = later(
        "second",
        Some(json!({ "action_id": action_id, "revision": (shown + 7).to_string() })),
    )
    .expect_err("a revision nobody read shows nothing");
    assert_eq!(code(&unseen), "DRAFT_CONFLICT", "{unseen}");
    assert_eq!(
        upstream.prompts(),
        vec!["first".to_owned()],
        "neither refused prompt reached the agent"
    );

    // The explicit later request, naming what the person was shown, is admitted: the host hands
    // it to the agent. (This agent answers nothing, so the new action is itself unknown.)
    let admitted = later(
        "second",
        Some(json!({ "action_id": action_id, "revision": shown.to_string() })),
    )
    .expect("a request that shows the earlier result is admitted");
    assert_ne!(
        admitted["action_id"].as_str(),
        Some(action_id.as_str()),
        "a new action: the earlier one is not replaced"
    );
    assert_eq!(
        upstream.prompts(),
        vec!["first".to_owned(), "second".to_owned()],
        "the quoted prompt reached the agent"
    );

    upstream.release();
    adopted.stop().await;
}

/// The conversation the host reports for `session`, read as the page reads it to bind a draft: the
/// live instance and its binding revision.
fn conversation(companion: &Companion, session: SessionId, opening: &str) -> (String, String) {
    let agents = companion
        .call(
            "session_agents",
            json!({ "sessionId": session.to_string(), "opening": opening }),
        )
        .expect("the session's agents are read");
    let instance = agents["instances"]["instances"][0]["application_instance_id"]
        .as_str()
        .unwrap_or_else(|| panic!("a live instance: {agents}"))
        .to_owned();
    let facts = companion
        .call(
            "agent_capabilities",
            json!({
                "params": { "subject": { "session_id": session.to_string(), "application_instance_id": instance } },
                "opening": opening,
            }),
        )
        .expect("the agent's capabilities are read");
    let binding = facts["binding"]["binding_revision"]
        .as_str()
        .unwrap_or_else(|| panic!("a binding revision: {facts}"))
        .to_owned();
    (instance, binding)
}

/// KR-REQ-13.13: a draft kept on the phone is the device's own: it is written and read back whole
/// while the host is out of contact, the host's facts the page rebinds it from are read again once
/// it returns, and when the agent has moved to another conversation the draft follows it only by
/// the person's explicit retarget. A prompt at the conversation the draft was written for is the
/// host's to refuse, and nothing is sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_13_a_draft_outlives_the_host_being_out_of_contact_and_follows_its_conversation_only_when_retargeted()
 {
    use tauri::Manager as _;

    let adopted = Adopted::start(1).await;
    let worker = &adopted.workers[0];
    let upstream = Arc::new(Upstream::default());
    let instance = worker.register_agent(Arc::clone(&upstream));
    let session = worker.session_id;
    let (phone, control) = phone_governed(
        &adopted,
        pairing(&[ActionRight::SessionView, ActionRight::AgentPrompt]),
    )
    .await;
    let companion = &phone.companion;
    open(companion, session, None, "screen").expect("the session opens");

    // The page writes the draft for the conversation the host reports.
    let (first_instance, first_binding) = conversation(companion, session, "screen");
    assert_eq!(first_instance, instance.to_string());
    let save =
        |id: Option<&str>, revision: Option<&str>, binding: &str, state: &str, text: &str| {
            companion.call(
                "device_draft_save",
                json!({ "params": {
                "id": id,
                "expectedRevision": revision,
                "sessionId": session.to_string(),
                "applicationInstanceId": instance.to_string(),
                "agentBindingRevision": binding,
                "state": state,
                "text": text,
                "attachments": []
            } }),
            )
        };
    let saved =
        save(None, None, &first_binding, "open", "half a thought").expect("the draft is kept");
    let id = saved["draft"]["id"].as_str().expect("an id").to_owned();

    // The host stops answering and the connection for the host alone ends.
    control.unreachable(true);
    let (_, _, main, _) = companion
        .app
        .state::<companion_tauri::AppState>()
        .paired_snapshot()
        .expect("a connection");
    main.close();
    tokio::time::timeout(WATCHDOG, async {
        loop {
            let state = companion
                .call("connection_state", json!({}))
                .expect("the connection's state");
            if state["connected"] == false {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the connection ends");

    // The draft is the device's: it is written to and read back whole with no host.
    save(
        Some(&id),
        Some("1"),
        &first_binding,
        "open",
        "half a thought, and more",
    )
    .expect("the draft is kept while the host is out of contact");
    let kept = companion
        .call("device_drafts", json!(null))
        .expect("the drafts are read");
    let drafts = kept["drafts"].as_array().expect("a list of drafts");
    assert_eq!(drafts.len(), 1, "{kept}");
    assert_eq!(drafts[0]["text"], "half a thought, and more");
    assert_eq!(drafts[0]["state"], "open");

    // The host returns, and what the page rebinds the draft from is the same conversation.
    control.unreachable(false);
    reconnected(companion).await;
    open(companion, session, None, "screen-again").expect("the session opens again");
    assert_eq!(
        conversation(companion, session, "screen-again"),
        (first_instance.clone(), first_binding.clone())
    );

    // The agent moves to another conversation. The host reports it, a prompt at the old one is the
    // host's to refuse, and the store will not move the draft to the new one on a save.
    worker
        .service
        .broker()
        .advance_binding(
            instance,
            Some(kr_protocol::ids::AgentThreadId::new("thread-2").expect("a thread")),
            kr_ipc::now_ms(),
        )
        .expect("the binding advances");
    let (_, moved_binding) = conversation(companion, session, "screen-again");
    assert_ne!(
        moved_binding, first_binding,
        "the host reports the new conversation"
    );
    let refused = companion
        .call(
            "agent_prompt_submit",
            json!({ "params": prompt(session, instance, "half a thought, and more"), "opening": "screen-again" }),
        )
        .expect_err("the host refuses a prompt for a conversation that has moved on");
    assert!(
        matches!(code(&refused), "DRAFT_CONFLICT" | "STALE_SESSION"),
        "{refused}"
    );
    assert!(upstream.prompts().is_empty(), "nothing reached the agent");
    let followed = save(
        Some(&id),
        Some("2"),
        &moved_binding,
        "open",
        "half a thought, and more",
    )
    .expect_err("a draft with text does not follow the agent on a save");
    assert_eq!(code(&followed), "DRAFT_CONFLICT", "{followed}");

    // The person's retarget names the version they were shown, and is the one way across.
    save(
        Some(&id),
        Some("2"),
        &first_binding,
        "conflicted",
        "half a thought, and more",
    )
    .expect("the page marks the draft conflicted");
    let moved = companion
        .call(
            "device_draft_retarget",
            json!({ "params": {
                "id": id,
                "expectedRevision": "3",
                "sessionId": session.to_string(),
                "applicationInstanceId": instance.to_string(),
                "agentBindingRevision": moved_binding
            } }),
        )
        .expect("the draft is retargeted by the person");
    assert_eq!(moved["state"], "open");
    assert_eq!(moved["agentBindingRevision"], moved_binding.as_str());
    assert_eq!(moved["text"], "half a thought, and more");
    assert!(
        upstream.prompts().is_empty(),
        "nothing was sent by the move"
    );
    adopted.stop().await;
}

/// KR-REQ-13.03: a draft written in a paired host's conversation is the same draft, with the same
/// revision, while the person is in the terminal and after they are back. The terminal is a view on
/// a connection of its own, which takes the input lease and ends with the view: opening it, typing
/// into it and closing it leave the draft, the conversation the draft is bound to and the host's
/// agent as they were, and send the agent nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_03_a_draft_is_the_same_after_a_visit_to_the_terminal() {
    let adopted = Adopted::start(1).await;
    let worker = &adopted.workers[0];
    let upstream = Arc::new(Upstream::default());
    let instance = worker.register_agent(Arc::clone(&upstream));
    let session = worker.session_id;
    let phone = phone_under(
        &adopted,
        pairing(&[
            ActionRight::SessionView,
            ActionRight::TerminalInput,
            ActionRight::AgentPrompt,
        ]),
    )
    .await;
    let companion = &phone.companion;
    open(companion, session, None, "screen").expect("the session opens");

    // The page writes the draft for the conversation the host reports.
    let (conversation_instance, binding) = conversation(companion, session, "screen");
    assert_eq!(conversation_instance, instance.to_string());
    companion
        .call(
            "device_draft_save",
            json!({ "params": {
                "id": null,
                "expectedRevision": null,
                "sessionId": session.to_string(),
                "applicationInstanceId": instance.to_string(),
                "agentBindingRevision": binding,
                "state": "open",
                "text": "a thought for the agent",
                "attachments": []
            } }),
        )
        .expect("the draft is kept");
    let the_draft = || {
        let kept = companion
            .call("device_drafts", json!(null))
            .expect("the drafts are read");
        let drafts = kept["drafts"].as_array().expect("a list of drafts").clone();
        assert_eq!(drafts.len(), 1, "{kept}");
        drafts[0].clone()
    };
    let before = the_draft();
    assert_eq!(before["text"], "a thought for the agent");
    assert_eq!(before["state"], "open");

    // The person switches to the terminal, takes control and types into the program.
    let view = open_view(companion, session, "screen", 13).expect("the view opens");
    companion
        .state_where(13, |state| state["state"] == "showing")
        .await;
    companion
        .call(
            "terminal_view_input",
            json!({ "view": view, "input": { "kind": "take", "number": 1 } }),
        )
        .expect("the take is taken");
    companion
        .state_where(13, |state| state["control"]["state"] == "controlling")
        .await;
    companion
        .call(
            "terminal_view_input",
            json!({ "view": view, "input": { "kind": "text", "take": 1, "text": "typed in the terminal" } }),
        )
        .expect("the text is taken");
    companion
        .call(
            "terminal_view_input",
            json!({ "view": view, "input": {
                "kind": "key", "take": 1, "key": "Enter", "base": null, "keypad": null,
                "shift": false, "alt": false, "control": false, "caps_lock": false,
                "num_lock": false, "event": "press",
            } }),
        )
        .expect("the key is taken");
    // `cat` is the session's shell: what it writes back is what reached the program.
    companion
        .state_where(13, |state| {
            text_of(state)
                .iter()
                .any(|line| line.contains("typed in the terminal"))
        })
        .await;
    assert_eq!(
        the_draft(),
        before,
        "the terminal's input is the program's and is not the draft"
    );

    // The person switches back: the view ends with its attachment, and the draft is as they left it.
    companion
        .call("terminal_view_close", json!({ "view": view }))
        .expect("the view closes");
    tokio::time::timeout(WATCHDOG, async {
        while worker.attachments() != 0 {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the daemon shows no attachment once the view is closed");
    assert_eq!(the_draft(), before, "the draft after the terminal");
    assert_eq!(
        conversation(companion, session, "screen"),
        (conversation_instance, binding.clone()),
        "the draft is still bound to the host's conversation"
    );

    assert!(upstream.prompts().is_empty(), "the visit sent nothing");
    adopted.stop().await;
}

/// KR-REQ-19.08: the companion, paired with a host, opens that host's session over its paired
/// connection and holds at most `HOST_CONNECTIONS` connections to it at once, every dial counted: a
/// pending open, a superseded one and a link left while its requests finish included, one place of
/// them the main link's alone. The host lets a device use that many and holds at least twice as
/// many live ones, so that every connection in use may linger once beside its replacement, and it
/// ends none that it heard from lately for a new one.
#[test]
fn kr_req_19_08_the_hosts_bound_on_a_devices_connections_covers_the_phones_links() {
    let in_use = kr_controller::service::net::DEVICE_CONNECTIONS_IN_USE;
    let held = kr_controller::service::net::DEVICE_LIVE_CONNECTIONS;
    let total = companion_tauri::places::HOST_CONNECTIONS;
    assert!(
        total <= in_use,
        "the phone holds {total} connections to a host and the host lets a device use {in_use}"
    );
    assert!(
        held >= 2 * total,
        "the host's bound of {held} live connections is less than twice the {total} the phone \
         holds, so a connection in use cannot linger once beside its replacement"
    );
}

/// KR-REQ-19.08: the phone holds at most four ambient links and eight opened ones. Five sessions
/// asked about at once from outside any screen are all answered, with no more than four links held;
/// a ninth session opened is refused until one is left.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_the_phone_holds_no_more_links_than_its_limits() {
    use tauri::Manager as _;

    let adopted = Adopted::start(9).await;
    for worker in &adopted.workers {
        worker.ask("one");
    }
    let phone = phone_under(
        &adopted,
        pairing(&[ActionRight::SessionView, ActionRight::QuestionRespond]),
    )
    .await;
    let companion = &phone.companion;
    let reads: Vec<_> = adopted
        .workers
        .iter()
        .take(5)
        .map(|worker| {
            companion.start_call(
                "question_read",
                json!({
                    "params": {
                        "session_id": worker.session_id.to_string(),
                        "question_id": null,
                        "include_resolved": false,
                    },
                }),
            )
        })
        .collect();
    for read in reads {
        let read = answered_within(read).await.expect("each is answered");
        assert_eq!(
            read["questions"].as_array().map(Vec::len),
            Some(1),
            "{read}"
        );
    }
    let state = companion.app.state::<companion_tauri::AppState>();
    assert!(
        state.paired_links().ambient() <= 4,
        "at most four ambient links are held"
    );

    for (index, worker) in adopted.workers.iter().take(8).enumerate() {
        open(
            companion,
            worker.session_id,
            None,
            &format!("screen-{index}"),
        )
        .expect("opens");
    }
    let ninth = adopted.workers[8].session_id;
    let refused = open(companion, ninth, None, "screen-eight").expect_err("a ninth is refused");
    assert_eq!(code(&refused), "RESOURCE_UNAVAILABLE", "{refused}");
    leave(companion, adopted.workers[0].session_id, "screen-0");
    open(companion, ninth, None, "screen-nine").expect("room is made by a leave");
    adopted.stop().await;
}

/// KR-REQ-11.63: on a paired host the links held for a session are the ones the host's connections
/// gave it, the link its screen opened and its ambient link, and not this application's own slot
/// for the session, which a phone has none of. A session the phone holds nothing for has none.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_11_63_the_links_held_for_a_session_on_a_paired_host_are_its_openings_and_ambient_link()
 {
    use tauri::Manager as _;

    let adopted = Adopted::start(2).await;
    let session = adopted.workers[0].session_id;
    let other = adopted.workers[1].session_id;
    adopted.workers[0].ask("held");
    let phone = phone_under(
        &adopted,
        pairing(&[ActionRight::SessionView, ActionRight::QuestionRespond]),
    )
    .await;
    let companion = &phone.companion;
    let state = companion.app.state::<companion_tauri::AppState>();
    let links = companion.app.state::<companion_tauri::agent::WorkerLinks>();
    assert_eq!(
        links.held_for_count(&state, session),
        0,
        "nothing is held yet"
    );

    // A read that names no opening goes over the session's ambient link.
    companion
        .call(
            "question_read",
            json!({
                "params": {
                    "session_id": session.to_string(),
                    "question_id": null,
                    "include_resolved": false,
                },
            }),
        )
        .expect("the question is read");
    assert_eq!(links.held_for_count(&state, session), 1, "the ambient link");

    open(companion, session, None, "screen").expect("opens");
    assert_eq!(
        links.held_for_count(&state, session),
        2,
        "the screen's link and the ambient link"
    );
    assert_eq!(links.held_for_count(&state, other), 0, "another session's");
    assert_eq!(links.held(), 0, "none through this application's own slots");
    adopted.stop().await;
}

/// KR-REQ-19.08: the rights the phone is told are the ones the host decided, on the main connection
/// and on a screen's link alike, and not the ones its pairing proposed: a host whose configuration
/// takes a right away shows the phone one less.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_the_rights_a_phone_is_told_are_the_hosts_decision() {
    let mut document = kr_protocol::hostinfo::configuration::ConfigurationDocument::empty();
    document.revision = 1;
    document.ceilings.grant_rights = Nullable::some(
        [ActionRight::SessionView, ActionRight::AgentPrompt]
            .iter()
            .map(|right| right.as_str().to_owned())
            .collect(),
    );
    let adopted = Adopted::start_with_document(1, &document).await;
    let session = adopted.workers[0].session_id;
    let phone = phone_under(
        &adopted,
        pairing(&[
            ActionRight::SessionView,
            ActionRight::AgentPrompt,
            ActionRight::TerminalInput,
        ]),
    )
    .await;
    let main = phone
        .companion
        .call("connection_state", json!({}))
        .expect("the connection's state");
    let mut told: Vec<String> = serde_json::from_value(main["rights"].clone()).expect("rights");
    told.sort();
    assert_eq!(told, ["agent.prompt", "session.view"], "{main}");

    let standing = open(&phone.companion, session, None, "ceiling-screen").expect("opens");
    let mut told: Vec<String> =
        serde_json::from_value(standing["actions"].clone()).expect("rights");
    told.sort();
    assert_eq!(told, ["agent.prompt", "session.view"], "{standing}");
    adopted.stop().await;
}

/// The text of the lines a view state shows.
fn text_of(state: &Value) -> Vec<String> {
    state["screen"]["lines"]
        .as_array()
        .map(|lines| {
            lines
                .iter()
                .map(|line| {
                    line["pieces"]
                        .as_array()
                        .expect("pieces")
                        .iter()
                        .map(|piece| piece["text"].as_str().expect("text").to_owned())
                        .collect::<String>()
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Opens a raw terminal view of `session` from the screen holding `opening`, publishing on
/// `channel`, and returns its handle.
fn open_view(
    companion: &Companion,
    session: SessionId,
    opening: &str,
    channel: u32,
) -> Result<String, Value> {
    companion
        .call(
            "terminal_view_open",
            json!({
                "sessionId": session.to_string(),
                "columns": 40,
                "rows": 8,
                "opening": opening,
                "onState": format!("__CHANNEL__:{channel}"),
            }),
        )
        .map(|handle| handle.as_str().expect("the view's handle").to_owned())
}

/// KR-REQ-19.08: a phone draws the terminal of a paired host's session, takes the input lease,
/// types a line that reaches the shell, and detaches, on a connection of the view's own: the
/// session's link and the view's are two, and the host shows no attachment once the view is closed.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_a_phone_draws_a_paired_hosts_terminal_and_types_into_it() {
    let adopted = Adopted::start(1).await;
    let worker = &adopted.workers[0];
    let session = worker.session_id;
    let phone = phone_under(
        &adopted,
        pairing(&[
            ActionRight::SessionView,
            ActionRight::TerminalInput,
            ActionRight::AgentPrompt,
        ]),
    )
    .await;
    let companion = &phone.companion;
    open(companion, session, None, "terminal-screen").expect("the session opens");

    let view = open_view(companion, session, "terminal-screen", 11).expect("the view opens");
    companion
        .state_where(11, |state| state["state"] == "showing")
        .await;
    companion
        .call(
            "terminal_view_input",
            json!({ "view": view, "input": { "kind": "take", "number": 1 } }),
        )
        .expect("the take is taken");
    companion
        .state_where(11, |state| state["control"]["state"] == "controlling")
        .await;
    companion
        .call(
            "terminal_view_input",
            json!({ "view": view, "input": { "kind": "text", "take": 1, "text": "kalareach-typed" } }),
        )
        .expect("the text is taken");
    companion
        .call(
            "terminal_view_input",
            json!({ "view": view, "input": {
                "kind": "key", "take": 1, "key": "Enter", "base": null, "keypad": null,
                "shift": false, "alt": false, "control": false, "caps_lock": false,
                "num_lock": false, "event": "press",
            } }),
        )
        .expect("the key is taken");
    // `cat` is the session's shell: it writes back what reached it.
    let echoed = companion
        .state_where(11, |state| {
            text_of(state)
                .iter()
                .any(|line| line.contains("kalareach-typed"))
        })
        .await;
    assert_eq!(echoed["state"], "showing");

    // One attachment, the view's, and it goes with the view.
    let attachments = || worker.attachments();
    assert_eq!(attachments(), 1, "the view's attachment");
    companion
        .call("terminal_view_close", json!({ "view": view }))
        .expect("the view closes");
    let gone = tokio::time::timeout(WATCHDOG, async {
        while attachments() != 0 {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await;
    assert!(
        gone.is_ok(),
        "the daemon shows no attachment once the view is closed"
    );
    adopted.stop().await;
}

/// KR-REQ-01.01: a session outlives the client that attached to it, and the companion's own screens
/// attach again. A phone types a line into a paired host's session and exits: its view, its screen
/// and its connection end, and the host's worker keeps the session and shows no attachment. The
/// application then starts again over the same records and secrets, reaches the host it chose
/// before, finds the session live, and its terminal view draws the line it left.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_01_01_a_phone_that_exited_finds_the_session_it_left_and_attaches_again() {
    use tauri::Manager as _;

    let adopted = Adopted::start(1).await;
    let worker = &adopted.workers[0];
    let session = worker.session_id;
    let (phone, control) = phone_governed(
        &adopted,
        pairing(&[
            ActionRight::SessionView,
            ActionRight::TerminalInput,
            ActionRight::AgentPrompt,
        ]),
    )
    .await;
    let first = &phone.companion;
    open(first, session, None, "first-run").expect("the session opens");
    let view = open_view(first, session, "first-run", 11).expect("the view opens");
    first
        .state_where(11, |state| state["state"] == "showing")
        .await;
    first
        .call(
            "terminal_view_input",
            json!({ "view": view, "input": { "kind": "take", "number": 1 } }),
        )
        .expect("the take is taken");
    first
        .state_where(11, |state| state["control"]["state"] == "controlling")
        .await;
    first
        .call(
            "terminal_view_input",
            json!({ "view": view, "input": { "kind": "text", "take": 1, "text": "left-before-the-exit" } }),
        )
        .expect("the text is taken");
    first
        .state_where(11, |state| {
            text_of(state)
                .iter()
                .any(|line| line.contains("left-before-the-exit"))
        })
        .await;

    // The client exits: its view, its screen's link and its connection to the host all end, and it
    // reaches the host no more.
    control.unreachable(true);
    first
        .call("terminal_view_close", json!({ "view": view }))
        .expect("the view closes");
    leave(first, session, "first-run");
    let (_, _, main, _) = first
        .app
        .state::<companion_tauri::AppState>()
        .paired_snapshot()
        .expect("a connection");
    main.close();
    tokio::time::timeout(WATCHDOG, async {
        while worker.attachments() != 0 {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the host shows no attachment once the client has gone");

    // The application starts again over the same records and secrets, and takes the host up.
    let again = Companion::start(
        phone.data.path(),
        support::parts(Arc::clone(&phone.secrets), Arc::clone(&phone.room)),
        Arc::new(support::NoOwner),
        support::StubIntake::holding("", false),
    );
    support::took_up(again.app.handle()).await;
    connected(&again).await;

    // The session is still the host's, live, and the screen attaches to it again.
    let listed = again
        .call(
            "session_list",
            json!({ "params": { "environment_id": null, "include_closed": false } }),
        )
        .expect("the host lists its sessions");
    let sessions = listed["sessions"].as_array().expect("sessions");
    assert!(
        sessions
            .iter()
            .any(|each| each["session_id"] == session.to_string() && each["state"] == "live"),
        "{listed}"
    );
    open(&again, session, None, "second-run").expect("the session opens again");
    open_view(&again, session, "second-run", 11).expect("the view opens again");
    again
        .state_where(11, |state| {
            text_of(state)
                .iter()
                .any(|line| line.contains("left-before-the-exit"))
        })
        .await;
    assert_eq!(worker.attachments(), 1, "the new view's attachment alone");
    adopted.stop().await;
}

/// KR-REQ-19.08: under a share that includes the live screen and carries no terminal input, a
/// phone draws the session's terminal and is refused the input lease: the host holds the view to
/// the grant it was opened under, whatever the page asks.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_a_viewer_share_draws_the_terminal_and_is_refused_the_lease() {
    let adopted = Adopted::start(1).await;
    let session = adopted.workers[0].session_id;
    let mut grant = pairing(&[ActionRight::SessionView]);
    grant.session_selector = kr_protocol::grant::SessionSelector::None;
    let phone = phone_under(&adopted, grant).await;
    let companion = &phone.companion;
    let share = shared_with(
        &adopted,
        &phone,
        session,
        RoleSelection {
            include_live_screen: true,
            ..RoleSelection::plain(SessionRole::Viewer)
        },
    )
    .await;
    open(companion, session, Some(share.grant_id), "viewer-screen").expect("the share opens");

    let view = open_view(companion, session, "viewer-screen", 21).expect("the view opens");
    companion
        .state_where(21, |state| state["state"] == "showing")
        .await;
    companion
        .call(
            "terminal_view_input",
            json!({ "view": view, "input": { "kind": "take", "number": 1 } }),
        )
        .expect("the take is taken by the view");
    let refused = companion
        .state_where(21, |state| {
            state["control"]["number"] == 1 && state["control"]["state"] == "watching"
        })
        .await;
    assert!(
        refused["control"]["ended"]
            .as_str()
            .is_some_and(|words| !words.is_empty()),
        "the host's refusal is told: {refused}"
    );
    companion
        .call("terminal_view_close", json!({ "view": view }))
        .expect("the view closes");
    adopted.stop().await;
}

/// KR-REQ-19.08: a share that does not include the live screen has no terminal to draw: the view
/// ends with the host's words and nothing was attached.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_a_share_without_the_live_screen_opens_no_view() {
    let adopted = Adopted::start(1).await;
    let worker = &adopted.workers[0];
    let session = worker.session_id;
    let mut grant = pairing(&[ActionRight::SessionView]);
    grant.session_selector = kr_protocol::grant::SessionSelector::None;
    let phone = phone_under(&adopted, grant).await;
    let companion = &phone.companion;
    let share = shared_with(
        &adopted,
        &phone,
        session,
        RoleSelection::plain(SessionRole::Viewer),
    )
    .await;
    open(companion, session, Some(share.grant_id), "dark-screen").expect("the share opens");

    open_view(companion, session, "dark-screen", 31).expect("a handle comes back at once");
    let ended = companion
        .state_where(31, |state| state["state"] == "ended")
        .await;
    assert!(
        ended["reason"]
            .as_str()
            .is_some_and(|words| words.contains("live screen")),
        "the host's words reach the page: {ended}"
    );
    assert_eq!(worker.attachments(), 0, "nothing was attached");
    adopted.stop().await;
}

/// KR-REQ-19.08: a share's end ends the view it carried and no other. The phone's view of its own
/// pairing's session, and that session's link, stand.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_a_shares_end_ends_its_view_and_not_another() {
    let adopted = Adopted::start(2).await;
    let (shared, own) = (&adopted.workers[0], &adopted.workers[1]);
    let mut grant = pairing(&[ActionRight::SessionView, ActionRight::TerminalInput]);
    grant.session_selector = kr_protocol::grant::SessionSelector::These {
        session_ids: [own.session_id].into_iter().collect(),
    };
    let phone = phone_under(&adopted, grant).await;
    let companion = &phone.companion;
    let share = shared_with(
        &adopted,
        &phone,
        shared.session_id,
        RoleSelection {
            include_live_screen: true,
            ..RoleSelection::plain(SessionRole::Viewer)
        },
    )
    .await;
    open(
        companion,
        shared.session_id,
        Some(share.grant_id),
        "share-screen",
    )
    .expect("opens");
    open(companion, own.session_id, None, "own-screen").expect("opens");
    let under_share = open_view(companion, shared.session_id, "share-screen", 41).expect("opens");
    let under_pairing = open_view(companion, own.session_id, "own-screen", 42).expect("opens");
    for channel in [41, 42] {
        companion
            .state_where(channel, |state| state["state"] == "showing")
            .await;
    }
    assert_eq!(shared.attachments(), 1);

    revoke(&adopted.host, share.grant_id).await;

    companion
        .state_where(41, |state| state["state"] == "ended")
        .await;
    heard(companion, "share-screen", |standing| {
        standing["state"] == "ended"
    })
    .await;
    assert_eq!(
        companion
            .states(42)
            .iter()
            .filter(|state| state["state"] == "ended")
            .count(),
        0,
        "the other view stands"
    );
    // The surviving view still takes the lease and types.
    companion
        .call(
            "terminal_view_input",
            json!({ "view": under_pairing, "input": { "kind": "take", "number": 1 } }),
        )
        .expect("taken");
    companion
        .state_where(42, |state| state["control"]["state"] == "controlling")
        .await;
    let _ = under_share;
    adopted.stop().await;
}

/// KR-REQ-19.08: a view whose own connection ends while its session's link and a prompt in flight
/// on it stand is recovered by the host being asked again on the link: the page is told the screen
/// is open and opens a new view, with a new attachment, and the prompt is not turned into anything.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_a_views_lost_connection_leaves_the_link_and_its_prompt_standing() {
    use tauri::Manager as _;

    let adopted = Adopted::start(1).await;
    let worker = &adopted.workers[0];
    let upstream = Arc::new(net_support::worker::HeldUpstream::default());
    let instance = worker.register_agent_on(Arc::clone(&upstream) as _);
    let session = worker.session_id;
    let phone = phone_under(
        &adopted,
        pairing(&[
            ActionRight::SessionView,
            ActionRight::AgentPrompt,
            ActionRight::TerminalInput,
        ]),
    )
    .await;
    let companion = &phone.companion;
    open(companion, session, None, "recovering-screen").expect("opens");
    let first = open_view(companion, session, "recovering-screen", 51).expect("opens");
    companion
        .state_where(51, |state| state["state"] == "showing")
        .await;

    let sending = companion.start_call(
        "agent_prompt_submit",
        json!({ "params": prompt(session, instance, "survives"), "opening": "recovering-screen" }),
    );
    tokio::time::timeout(WATCHDOG, async {
        while upstream.prompts().is_empty() {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the prompt reaches the agent's upstream");

    let told = |state: &str| {
        companion
            .standing
            .texts()
            .iter()
            .filter(|text| {
                let event: Value = serde_json::from_str(text).expect("an event");
                event["opening"] == "recovering-screen" && event["standing"]["state"] == state
            })
            .count()
    };
    assert_eq!(
        told("open"),
        0,
        "an open that is not told again is not a recovery"
    );

    companion
        .app
        .state::<companion_tauri::terminal::TerminalViews>()
        .lose_connection(&first);
    companion
        .state_where(51, |state| state["state"] == "ended")
        .await;
    assert!(
        !sending.is_finished(),
        "the view's loss does not end the prompt on the link"
    );

    // The host answers one request at a time on a connection, so the question the phone asks again
    // on the live link is answered once the prompt is.
    upstream.release();
    let settled = tokio::time::timeout(WATCHDOG, sending)
        .await
        .expect("answered")
        .expect("ran")
        .expect("the prompt was not turned into a refusal by the view's loss");
    assert!(
        settled["value"].is_object() || settled["receipt"].is_object(),
        "{settled}"
    );
    // The host is asked again on the live link and says the screen is open: the page opens a view
    // again.
    heard(companion, "recovering-screen", |standing| {
        standing["state"] == "open"
    })
    .await;
    let second = open_view(companion, session, "recovering-screen", 52).expect("opens again");
    companion
        .state_where(52, |state| state["state"] == "showing")
        .await;
    assert_ne!(first, second);
    assert_eq!(told("open"), 1);
    adopted.stop().await;
}

/// KR-REQ-19.08: a phone whose host holds a share for it sends each command that reaches a session
/// by the route the host accepts. The host-wide reads are answered on the main connection; each
/// command about a session goes on the link of the opening that session runs under, and the
/// worker answers it, or refuses it in its own words; what a paired host does not serve a device is
/// refused in words before anything is sent. A command that went over the main connection would be
/// refused by the host for serving no session. The share then ends, and the main connection still
/// answers the host-wide reads and the other session's link stands.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_every_command_that_reaches_a_session_goes_by_the_route_the_host_accepts() {
    use std::collections::BTreeSet;

    let adopted = Adopted::start(3).await;
    let (shared, own, spare) = (
        &adopted.workers[0],
        &adopted.workers[1],
        &adopted.workers[2],
    );
    let upstream = Arc::new(Upstream::default());
    let instance = shared.register_agent(Arc::clone(&upstream));
    shared.ask("shared");
    own.ask("own");
    let mut grant = pairing(&[
        ActionRight::SessionView,
        ActionRight::AgentPrompt,
        ActionRight::QuestionRespond,
        ActionRight::SessionClose,
    ]);
    grant.session_selector = kr_protocol::grant::SessionSelector::These {
        session_ids: [own.session_id, spare.session_id].into_iter().collect(),
    };
    let phone = phone_under(&adopted, grant).await;
    let companion = &phone.companion;
    let share = shared_with(
        &adopted,
        &phone,
        shared.session_id,
        RoleSelection::plain(SessionRole::Controller),
    )
    .await;
    open(
        companion,
        shared.session_id,
        Some(share.grant_id),
        "tour-share",
    )
    .expect("opens");
    open(companion, own.session_id, None, "tour-own").expect("opens");
    open(companion, spare.session_id, None, "tour-spare").expect("opens");
    let session = shared.session_id.to_string();
    // A question asked after the share was issued, so that the share's grant reaches it when it is
    // named. It is no item.
    let asked_after_the_share = shared.ask("after-the-share");

    // The commands the tour has called, to be held against the list of those that reach a session.
    let toured = std::cell::RefCell::new(BTreeSet::<&str>::new());
    let call = |command: &'static str, body: Value| {
        toured.borrow_mut().insert(command);
        companion.call(command, body)
    };
    let about = |command: &'static str, params: Value| {
        call(
            command,
            json!({ "params": params, "opening": "tour-share" }),
        )
    };
    // The worker's own refusal of what a bare call asks of it: the call reached the session's
    // worker on its opening's link, and was refused there in the worker's words.
    let refused_by_the_worker =
        |command: &str, answer: Result<Value, Value>, refusal_code: &str, words: &str| {
            let refusal = answer.expect_err("the worker refuses what the tour asks of it");
            assert_eq!(code(&refusal), refusal_code, "{command}: {refusal}");
            assert!(
                refusal["message"]
                    .as_str()
                    .is_some_and(|said| said.contains(words)),
                "{command} was refused in the worker's words, {words}: {refusal}"
            );
        };

    // The host-wide reads, on the main connection, whatever session they name.
    companion
        .call("host_info", json!({}))
        .expect("the host describes itself");
    companion
        .call("grant_held", json!({}))
        .expect("what the device holds is read on the host's connection");
    companion
        .call(
            "session_list",
            json!({ "params": { "environment_id": null, "include_closed": false } }),
        )
        .expect("the sessions are listed");
    companion
        .call(
            "session_read",
            json!({ "params": { "session_id": own.session_id.to_string() } }),
        )
        .expect("the pairing's session is read");
    companion
        .call(
            "session_describe",
            json!({ "params": { "session_id": own.session_id.to_string() } }),
        )
        .expect("the pairing's session is described");
    let unreachable = companion
        .call(
            "session_describe",
            json!({ "params": { "session_id": session } }),
        )
        .expect_err("a session only a share admits is not described on the host's connection");
    assert_eq!(code(&unreachable), "INVALID_ARGUMENT", "{unreachable}");
    companion
        .call(
            "attention_read",
            json!({ "params": {
                "session_id": null, "include_acknowledged": false, "max_items": 10, "after": null,
            } }),
        )
        .expect("the inbox is read");
    companion
        .call(
            "review_read",
            json!({ "params": {
                "session_id": null, "subject": null, "max_reviews": 10, "after": null,
            } }),
        )
        .expect("the reviews are read");

    // The commands about the shared session, on the link of its opening.
    call(
        "session_agents",
        json!({ "sessionId": session, "opening": "tour-share" }),
    )
    .expect("the agents are read");
    call(
        "session_conversation",
        json!({ "sessionId": session, "opening": "tour-share" }),
    )
    .expect("whether a conversation is served is read");
    about(
        "agent_capabilities",
        json!({ "subject": subject(shared.session_id, instance) }),
    )
    .expect("the capabilities are read");
    about(
        "agent_commands",
        json!({ "subject": subject(shared.session_id, instance) }),
    )
    .expect("the commands are read");
    about(
        "agent_terminal_commands",
        json!({ "subject": subject(shared.session_id, instance) }),
    )
    .expect("the terminal commands are read");
    about(
        "agent_snapshot",
        json!({ "subject": subject(shared.session_id, instance), "from_node": null }),
    )
    .expect("the conversation is read");
    about(
        "question_read",
        json!({ "session_id": session, "question_id": null, "include_resolved": false }),
    )
    .expect("the questions are read");
    about(
        "agent_prompt_submit",
        prompt(shared.session_id, instance, "tour"),
    )
    .expect("the prompt is submitted");
    refused_by_the_worker(
        "agent_prompt_queue",
        about(
            "agent_prompt_queue",
            prompt(shared.session_id, instance, "queued"),
        ),
        "UNSUPPORTED_CAPABILITY",
        "agent.prompt.queue",
    );
    let target =
        json!({ "subject": subject(shared.session_id, instance), "binding_revision": "1" });
    refused_by_the_worker(
        "agent_turn_steer",
        about(
            "agent_turn_steer",
            json!({ "target": target, "turn_id": "turn-1", "text": "stop" }),
        ),
        "DRAFT_CONFLICT",
        "is not the turn this instance is running",
    );
    refused_by_the_worker(
        "agent_turn_cancel",
        about(
            "agent_turn_cancel",
            json!({ "target": target, "turn_id": "turn-1" }),
        ),
        "DRAFT_CONFLICT",
        "is not the turn this instance is running",
    );
    let none = ActionId::new(kr_ipc::new_uuid()).to_string();
    refused_by_the_worker(
        "agent_approval_inspect",
        about(
            "agent_approval_inspect",
            json!({ "subject": subject(shared.session_id, instance), "resource_id": none }),
        ),
        "STALE_SESSION",
        "no interpreted approval",
    );
    refused_by_the_worker(
        "agent_approval_respond",
        about(
            "agent_approval_respond",
            json!({ "target": target, "resource_id": none, "option_id": "approve" }),
        ),
        "STALE_SESSION",
        "no pending resource",
    );
    refused_by_the_worker(
        "plugin_action_invoke",
        about(
            "plugin_action_invoke",
            json!({
                "target": target,
                "plugin_id": "kalareach.codex",
                "action": "turn.cancel",
                "draft_id": null,
                "resource_id": null,
                "parameters": "e30",
            }),
        ),
        "STALE_SESSION",
        "is not an action",
    );
    // The release of an action is made on the session's own link, which holds none by this
    // identifier, so it changes nothing and is not refused.
    about(
        "agent_action_settle",
        json!({ "session_id": session, "action_id": none }),
    )
    .expect("the release reached the link of the share's opening");
    // A receipt the worker does not hold is the worker's own answer: the read reached it on the
    // session's link and was not refused on the way.
    let unheld = ActionId::new(kr_ipc::new_uuid()).to_string();
    let unknown = call(
        "action_read",
        json!({"pairedDraft":false, "params": { "action_id": unheld, "session_id": session },
                "opening": "tour-share" }),
    )
    .expect_err("the worker holds no such receipt");
    assert!(
        unknown["message"]
            .as_str()
            .is_some_and(|words| words.contains("no receipt")),
        "the worker says it holds no receipt: {unknown}"
    );
    // A read that names no session is the application's refusal: the host would otherwise resolve
    // the session itself, under whichever grant the main connection holds.
    let unnamed = call(
        "action_read",
        json!({"pairedDraft":false, "params": { "action_id": unheld, "session_id": null } }),
    )
    .expect_err("a receipt is read for the session it belongs to");
    assert_eq!(code(&unnamed), "INVALID_ARGUMENT", "{unnamed}");
    refused_by_the_worker(
        "action_cancel",
        call(
            "action_cancel",
            json!({
                "params": { "action_id": unheld },
                "subject": { "sessionId": session, "sessionEpoch": "1" },
                "opening": "tour-share",
            }),
        ),
        "INVALID_ARGUMENT",
        "no receipt for action",
    );
    call(
        "question_settle",
        json!({ "params": { "sessionId": session }, "opening": "tour-share" }),
    )
    .expect("the kept answers are settled");
    // Nothing is kept here, so this is refused by the application with words; a kept answer is
    // settled and sent on the screen's link by its own test.
    let none_kept = call(
        "question_send_kept",
        json!({
            "params": { "questionId": ActionId::new(kr_ipc::new_uuid()).to_string(), "draftedAtMs": 1 },
            "opening": "tour-share",
        }),
    )
    .expect_err("no answer is kept");
    assert_eq!(code(&none_kept), "INVALID_ARGUMENT", "{none_kept}");
    // The three commands of a quiet item are reached on the share's link. A view and a dismissal
    // name a real question of the shared session that is no item: only a read that reached the
    // session's worker on the share's own link finds it, and says it is not an item. A read on any
    // other route is refused before it finds the question and says `unreachable`, as a read of a
    // question that is not there does, so that kind would show a wrong route. An open answers
    // `changed` from the desk before it reads anything, so its row names no item that the tour
    // kept and shows the command's classification only, not the route.
    let item = ActionId::new(kr_ipc::new_uuid()).to_string();
    let plain = asked_after_the_share.question_id.to_string();
    for (command, body, kind) in [
        (
            "link_item_view",
            json!({ "session_id": session, "question_id": plain, "expected_revision": "1" }),
            "not_an_item",
        ),
        (
            "link_item_open",
            json!({
                "session_id": session,
                "question_id": item,
                "expected_revision": "1",
                "drawn": "example.com/",
            }),
            "changed",
        ),
        (
            "link_item_dismiss",
            json!({ "session_id": session, "question_id": plain, "expected_revision": "1" }),
            "not_an_item",
        ),
    ] {
        let answer = about(command, body).expect("the command answers");
        assert_eq!(answer["outcome"], "refused", "{command}: {answer}");
        assert_eq!(answer["refusal"]["kind"], kind, "{command}: {answer}");
    }
    // A question of the pairing's own session is read and answered on that session's link.
    let read = call(
        "question_read",
        json!({
            "params": { "session_id": own.session_id.to_string(), "question_id": null, "include_resolved": false },
            "opening": "tour-own",
        }),
    )
    .expect("the questions are read");
    let listed = &read["questions"][0];
    let answered = call(
        "question_answer",
        json!({
            "params": {
                "session_id": own.session_id.to_string(),
                "question_id": listed["question_id"],
                "expected_revision": listed["revision"],
                "answer": { "kind": "decision", "decided": true },
            },
            "opening": "tour-own",
        }),
    )
    .expect("the question is answered on its session's link");
    assert_eq!(answered["outcome"], "taken", "{answered}");
    // A session is closed on the link of the opening it runs under.
    call(
        "session_close",
        json!({
            "params": { "session_id": spare.session_id.to_string() },
            "subject": { "sessionId": spare.session_id.to_string(), "sessionEpoch": "1" },
            "opening": "tour-spare",
        }),
    )
    .expect("the session is closed on the link of its opening");

    // A page of retained output is read on the link of the opening, and the host narrows it to the
    // share's history, which begins when the share was issued: the session has written nothing
    // since, so the page is whole and holds none of it.
    let page = about(
        "history_page",
        json!({ "session_id": session, "from_cursor": "0", "max_bytes": "4096" }),
    )
    .expect("the page is read on the link of the share's opening");
    assert_eq!(page["bytes"], "", "{page}");

    // The launch surface is read on the share's own link, and the host forwards the read to the
    // session's worker.
    let surface = about("launch_surface", json!({ "session_id": session }))
        .expect("the launch surface is read on the link of the share's opening");
    assert_eq!(surface["state"], "served", "{surface}");

    // The pictures the host lists for the session are read on the share's own link: the share holds
    // the files right, and the session has been sent none since the share was issued.
    let pictures = about(
        "session_images",
        json!({ "session_id": session, "after": null }),
    )
    .expect("the list of pictures is read on the link of the share's opening");
    assert_eq!(pictures["state"], "served", "{pictures}");
    assert_eq!(pictures["list"]["images"], json!([]), "{pictures}");

    // The draft and upload commands are served to a device over a paired host: each is reached
    // here with a body that is refused for its own reason, and none is refused as not offered.
    for (command, body) in [
        ("draft_create", json!({ "params": {}, "subject": {} })),
        (
            "draft_add_attachment",
            json!({ "params": {}, "subject": {} }),
        ),
        (
            "attachment_upload",
            json!({ "path": "/tmp/none", "subject": {}, "sessionId": session }),
        ),
        ("attachment_upload_bytes", json!({})),
    ] {
        let refused = call(command, body).expect_err("refused for its own reason");
        assert!(
            !refused["message"]
                .as_str()
                .unwrap_or_default()
                .contains("is not offered over a host this device is paired with"),
            "{command}: {refused}"
        );
    }

    // Every command that reaches a session was called, except the ones the terminal tests call
    // (a view is opened under an opening there) and the opening's own two.
    let elsewhere = ["terminal_view_open", "session_open", "session_leave"];
    let missed: Vec<_> = companion_tauri::commands::SESSION_BOUND_COMMANDS
        .iter()
        .filter(|command| !elsewhere.contains(command) && !toured.borrow().contains(**command))
        .collect();
    assert!(missed.is_empty(), "the tour did not call {missed:?}");

    // The share ends: the host-wide reads and the other session's link are untouched.
    revoke(&adopted.host, share.grant_id).await;
    heard(companion, "tour-share", |standing| {
        standing["state"] == "ended"
    })
    .await;
    companion
        .call(
            "session_list",
            json!({ "params": { "environment_id": null, "include_closed": false } }),
        )
        .expect("the main connection stands");
    companion
        .call(
            "session_describe",
            json!({ "params": { "session_id": own.session_id.to_string() } }),
        )
        .expect("the pairing's session is still described");
    companion
        .call(
            "question_read",
            json!({
                "params": { "session_id": own.session_id.to_string(), "question_id": null, "include_resolved": false },
                "opening": "tour-own",
            }),
        )
        .expect("the other session's link stands");
    adopted.stop().await;
}

/// KR-REQ-19.08: the sessions opened on a host are let go with it. Once the host in use is
/// forgotten, a screen's commands are refused and no link is kept for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_forgetting_the_host_lets_its_sessions_go() {
    use tauri::Manager as _;

    let adopted = Adopted::start(1).await;
    let session = adopted.workers[0].session_id;
    let phone = phone_under(&adopted, pairing(&[ActionRight::SessionView])).await;
    let companion = &phone.companion;
    open(companion, session, None, "forgotten-screen").expect("the session opens");
    let agents = |opening: &str| {
        companion.call(
            "session_agents",
            json!({ "sessionId": session.to_string(), "opening": opening }),
        )
    };
    agents("forgotten-screen").expect("the screen is served");
    let held = || {
        companion
            .app
            .state::<companion_tauri::AppState>()
            .paired_links()
            .opened()
    };
    assert_eq!(held(), 1);

    let view = companion
        .call("pairing_view", json!({}))
        .expect("the pairing screen");
    let reference = view["hosts"][0]["reference"].as_str().expect("a reference");
    companion
        .call("hosts_forget", json!({ "reference": reference }))
        .expect("the host in use is forgotten");

    assert_eq!(held(), 0, "no link is kept for a host that was forgotten");
    agents("forgotten-screen").expect_err("the screen is no longer served");
    adopted.stop().await;
}

/// A phone paired with the host under `grant`, in contact with it, whose connections to the host
/// the test governs once it says so.
async fn phone_governed(
    adopted: &Adopted,
    grant: kr_protocol::pairing::ProposedGrant,
) -> (Phone, Arc<LinkControl>) {
    let control = LinkControl::new();
    let phone = unpaired_phone_controlled(&adopted.host, &control);
    pair_under(&phone, &adopted.host, &adopted.owner, grant).await;
    connected(&phone.companion).await;
    (phone, control)
}

/// Waits until `held` connections are held.
async fn held(control: &LinkControl, count: usize) {
    tokio::time::timeout(WATCHDOG, async {
        while control.held() != count {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{count} connections are held, not {}", control.held()));
}

/// Waits until at least `count` connections are held: the control also counts the keeper's dials
/// and dials whose callers have stopped.
async fn held_at_least(control: &LinkControl, count: usize) {
    tokio::time::timeout(WATCHDOG, async {
        while control.held() < count {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "at least {count} connections are held, not {}",
            control.held()
        )
    });
}

/// The call that opens `session` for `opening`, made and left to answer.
fn opening_call(
    companion: &Companion,
    session: SessionId,
    grant: Option<GrantId>,
    opening: &str,
) -> tokio::task::JoinHandle<Result<Value, Value>> {
    companion.start_call(
        "session_open",
        json!({
            "sessionId": session.to_string(),
            "grantId": grant.map(|grant| grant.to_string()),
            "opening": opening,
        }),
    )
}

/// What a call that was started answers, waited for at most [`WATCHDOG`]: a call that does not
/// answer fails the case at its own bound.
async fn answered_within(
    call: tokio::task::JoinHandle<Result<Value, Value>>,
) -> Result<Value, Value> {
    tokio::time::timeout(WATCHDOG, call)
        .await
        .expect("the call answers within its bound")
        .expect("the call ran")
}

/// KR-REQ-19.08: a place among the eight is held from the call to open, not from the link made. Nine
/// sessions opened together are refused at the ninth whichever connection answers first, and the
/// host is asked for eight connections and no more.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_nine_opens_made_together_hold_eight() {
    use tauri::Manager as _;

    let adopted = Adopted::start(9).await;
    let (phone, control) = phone_governed(&adopted, pairing(&[ActionRight::SessionView])).await;
    let companion = &phone.companion;
    let asked = control.asked();
    control.hold();

    let calls: Vec<_> = adopted
        .workers
        .iter()
        .enumerate()
        .map(|(n, worker)| opening_call(companion, worker.session_id, None, &format!("many-{n}")))
        .collect();
    held(&control, 8).await;
    // The ninth was refused before any connection was asked for.
    let refused: Vec<_> = tokio::time::timeout(WATCHDOG, async {
        loop {
            let done: Vec<_> = calls.iter().filter(|call| call.is_finished()).collect();
            if !done.is_empty() {
                return done.len();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .map(|count| vec![count])
    .expect("the ninth is refused at once");
    assert_eq!(refused, [1]);
    assert_eq!(control.asked() - asked, 8, "the host is asked for eight");

    control.stop_holding();
    control.release_all();
    let mut opened = 0;
    let mut turned_away = Vec::new();
    for call in calls {
        match answered_within(call).await {
            Ok(standing) => {
                assert_eq!(standing["state"], "open", "{standing}");
                opened += 1;
            }
            Err(refusal) => turned_away.push(refusal),
        }
    }
    assert_eq!(opened, 8);
    assert_eq!(turned_away.len(), 1, "{turned_away:?}");
    assert_eq!(code(&turned_away[0]), "RESOURCE_UNAVAILABLE");
    assert_eq!(
        companion
            .app
            .state::<companion_tauri::AppState>()
            .paired_links()
            .opened(),
        8
    );
    adopted.stop().await;
}

/// KR-REQ-19.08: another opening of a session is the session's from the moment it is asked for. The
/// first opening is over then: its commands are refused while the second is still being made, and
/// when the second fails nothing is left of the first.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_an_opening_that_replaces_another_ends_it_at_once() {
    use tauri::Manager as _;

    let adopted = Adopted::start(1).await;
    let session = adopted.workers[0].session_id;
    let (phone, control) = phone_governed(
        &adopted,
        pairing(&[ActionRight::SessionView, ActionRight::QuestionRespond]),
    )
    .await;
    let companion = &phone.companion;
    open(companion, session, None, "first").expect("the first opens");
    let read = |opening: &str| {
        companion.call(
            "session_agents",
            json!({ "sessionId": session.to_string(), "opening": opening }),
        )
    };
    read("first").expect("the first is served");

    control.hold();
    let second = opening_call(companion, session, None, "second");
    held(&control, 1).await;
    let stale = read("first").expect_err("the first is over while the second is being made");
    assert_eq!(code(&stale), "STALE_SESSION", "{stale}");
    let links = || {
        companion
            .app
            .state::<companion_tauri::AppState>()
            .paired_links()
            .opened()
    };
    assert_eq!(links(), 0, "the first's link is let go at once");

    // The host refuses the second at the handshake, and nothing of the first comes back.
    control.refuse(Some(kr_protocol::error::ErrorCode::PermissionDenied));
    control.stop_holding();
    control.release_all();
    let refused = second
        .await
        .expect("the call ran")
        .expect_err("the second is refused");
    assert_eq!(code(&refused), "PERMISSION_DENIED", "{refused}");
    assert_eq!(links(), 0);
    let gone = read("first").expect_err("the first stays over");
    assert_eq!(code(&gone), "STALE_SESSION", "{gone}");
    adopted.stop().await;
}

/// KR-REQ-19.08: two openings of one session whose connections complete in the other order leave
/// the later one's link. The earlier one's open answers that it was superseded and installs nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_two_opens_that_complete_in_reverse_order_leave_the_later_one() {
    use tauri::Manager as _;

    let adopted = Adopted::start(1).await;
    let session = adopted.workers[0].session_id;
    let (phone, control) = phone_governed(&adopted, pairing(&[ActionRight::SessionView])).await;
    let companion = &phone.companion;

    control.hold();
    let first = opening_call(companion, session, None, "earlier");
    held(&control, 1).await;
    let second = opening_call(companion, session, None, "later");
    held(&control, 2).await;

    // The later one's connection completes first.
    control.release(1);
    let later = second
        .await
        .expect("the call ran")
        .expect("the later opens");
    assert_eq!(later["state"], "open", "{later}");
    control.release(0);
    let earlier = answered_within(first).await.expect("an answer");
    assert_eq!(earlier["state"], "superseded", "{earlier}");

    let agents = |opening: &str| {
        companion.call(
            "session_agents",
            json!({ "sessionId": session.to_string(), "opening": opening }),
        )
    };
    agents("later").expect("the later is served");
    let stale = agents("earlier").expect_err("the earlier is not");
    assert_eq!(code(&stale), "STALE_SESSION", "{stale}");
    assert_eq!(
        companion
            .app
            .state::<companion_tauri::AppState>()
            .paired_links()
            .opened(),
        1
    );
    adopted.stop().await;
}

/// KR-REQ-19.08: a screen left while its open is still being made leaves no link: the open answers
/// that it was superseded, and the connection it made is closed.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_a_leave_while_the_open_is_in_flight_leaves_no_link() {
    use tauri::Manager as _;

    let adopted = Adopted::start(1).await;
    let session = adopted.workers[0].session_id;
    let (phone, control) = phone_governed(&adopted, pairing(&[ActionRight::SessionView])).await;
    let companion = &phone.companion;

    control.hold();
    let opening = opening_call(companion, session, None, "left-early");
    held(&control, 1).await;
    leave(companion, session, "left-early");
    control.stop_holding();
    control.release_all();
    let answered = answered_within(opening).await.expect("an answer");
    assert_eq!(answered["state"], "superseded", "{answered}");
    assert_eq!(
        companion
            .app
            .state::<companion_tauri::AppState>()
            .paired_links()
            .opened(),
        0
    );
    adopted.stop().await;
}

/// KR-REQ-19.08: a host that cannot be reached when a session is opened does not fail the open: the
/// opening stands as `reconnecting`, its commands say it is being reached, and it is reached again
/// as the same opening when the host can be, with no second call from the page.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_an_open_made_while_the_host_is_down_reaches_it_when_it_can() {
    let adopted = Adopted::start(1).await;
    let worker = &adopted.workers[0];
    worker.ask("one");
    let session = worker.session_id;
    let (phone, control) = phone_governed(
        &adopted,
        pairing(&[ActionRight::SessionView, ActionRight::QuestionRespond]),
    )
    .await;
    let companion = &phone.companion;

    control.unreachable(true);
    let standing = open(companion, session, None, "waiting").expect("the open is not refused");
    assert_eq!(standing["state"], "reconnecting", "{standing}");
    let read = || {
        companion.call(
            "question_read",
            json!({
                "params": { "session_id": session.to_string(), "question_id": null, "include_resolved": false },
                "opening": "waiting",
            }),
        )
    };
    let waiting = read().expect_err("a screen with no link yet has nothing to ask");
    assert_eq!(code(&waiting), "RESOURCE_UNAVAILABLE", "{waiting}");

    control.unreachable(false);
    let reached = heard(companion, "waiting", |standing| standing["state"] == "open").await;
    assert_eq!(reached["standing"]["via"], "pairing", "{reached}");
    read().expect("the opening is served on the link it reached");
    adopted.stop().await;
}

/// KR-REQ-19.08: a host that refuses the device at admission is told as a refusal only once a
/// second probe agrees: one refusal can be a grant changing between the host's reads.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_a_refusal_is_told_after_two_probes_agree() {
    use tauri::Manager as _;

    let adopted = Adopted::start(1).await;
    let session = adopted.workers[0].session_id;
    let (phone, control) = phone_governed(&adopted, pairing(&[ActionRight::SessionView])).await;
    let companion = &phone.companion;
    open(companion, session, None, "probed").expect("the session opens");

    control.refuse(Some(kr_protocol::error::ErrorCode::PermissionDenied));
    let before = control.asked();
    companion
        .app
        .state::<companion_tauri::AppState>()
        .paired_links()
        .lose_connection(session);
    let told = heard(companion, "probed", |standing| {
        standing["state"] == "refused"
    })
    .await;
    assert_eq!(told["standing"]["code"], "PERMISSION_DENIED", "{told}");
    assert_eq!(control.asked() - before, 2, "two probes agreed");
    adopted.stop().await;
}

/// KR-REQ-19.08: a host's refusal of a connection that is not for now, which a session's first open
/// reads, does not end the opening. A revocation that lands between the device's handshake and its
/// admission, and a daemon that has stopped while its listener still accepts, each refuse once and
/// not again: the opening stands as reconnecting and reaches the host again.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_a_refusal_at_the_first_open_that_does_not_repeat_leaves_the_opening_standing()
{
    use kr_protocol::error::ErrorCode;

    for code in [ErrorCode::PermissionDenied, ErrorCode::HostNotConfigured] {
        let adopted = Adopted::start(1).await;
        let session = adopted.workers[0].session_id;
        let (phone, control) = phone_governed(&adopted, pairing(&[ActionRight::SessionView])).await;
        let companion = &phone.companion;

        control.refuse_the_connection(Some(code));
        let standing = open(companion, session, None, "first")
            .unwrap_or_else(|refused| panic!("{code:?} at the first open ended it: {refused}"));
        assert_eq!(standing["state"], "reconnecting", "{code:?}: {standing}");
        control.refuse_the_connection(None);
        let reached = heard(companion, "first", |standing| standing["state"] == "open").await;
        assert_eq!(reached["standing"]["via"], "pairing", "{code:?}: {reached}");
        adopted.stop().await;
    }
}

/// What the page was told of the opening `opening` so far, in the order it was told.
fn told_of(companion: &Companion, opening: &str) -> Vec<Value> {
    companion
        .standing
        .texts()
        .iter()
        .map(|text| serde_json::from_str::<Value>(text).expect("an event"))
        .filter(|event| event["opening"] == opening)
        .map(|event| event["standing"].clone())
        .collect()
}

/// Waits until the host has been asked for `count` connections since `before`, for at most `wait`.
/// The caller gives the wait: a case that waits for the keeper's tries after a try that did not make
/// the connection gives one that passes a reconnect round for each, and a case that waits for an
/// opening's watch gives the ordinary watchdog.
/// A wait that took longer than the ordinary watchdog, whether it came or ran out, writes one line
/// to the run's evidence folder, as the waits for the main connection do.
async fn asked_since(control: &LinkControl, before: usize, count: usize, wait: Duration) {
    let began = Instant::now();
    let outcome = tokio::time::timeout(wait, async {
        while control.asked() - before < count {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    let took = began.elapsed();
    let stood = |how: &str| {
        format!(
            "the host was asked {} times of {count}: {how} after {took:.1?} of {wait:?}; {}",
            control.asked() - before,
            control.tries_since(began)
        )
    };
    match outcome {
        Ok(()) => {
            if took > WATCHDOG {
                support::keep_wait(&stood("it came"));
            }
        }
        Err(_) => {
            let words = stood("it ran out");
            support::keep_wait(&words);
            panic!("{words}");
        }
    }
}

/// KR-REQ-19.08: a refusal of the connection at its admission that repeats does not end a session's
/// opening either: the host decided about the connection, not about the opening, so the opening
/// stands as reconnecting, as it did when the refusal was not read, and its watch asks on, with the
/// host's words as the reason it shows.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_a_refusal_at_admission_that_repeats_leaves_the_opening_standing() {
    use kr_protocol::error::ErrorCode;

    let adopted = Adopted::start(1).await;
    let session = adopted.workers[0].session_id;
    let (phone, control) = phone_governed(&adopted, pairing(&[ActionRight::SessionView])).await;
    let companion = &phone.companion;

    control.refuse_the_connection(Some(ErrorCode::PermissionDenied));
    let before = control.asked();
    let standing = open(companion, session, None, "repeated").expect("the first open stands");
    assert_eq!(standing["state"], "reconnecting", "{standing}");
    asked_since(&control, before, 4, WATCHDOG).await;
    for told in told_of(companion, "repeated") {
        assert_eq!(told["state"], "reconnecting", "never refused: {told}");
        assert!(
            told["reason"]
                .as_str()
                .is_some_and(|reason| reason.contains("the host refused the connection")),
            "the host's words stay the reason: {told}"
        );
    }
    control.refuse_the_connection(None);
    let reached = heard(companion, "repeated", |standing| {
        standing["state"] == "open"
    })
    .await;
    assert_eq!(reached["standing"]["via"], "pairing", "{reached}");
    adopted.stop().await;
}

/// KR-REQ-19.08: a refusal at the handshake (a version, a pairing) is the host's decision about this
/// device, and ends a session's first open at once with its words, as it did before the host's
/// refusal of a connection was read.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_a_refusal_at_the_handshake_ends_the_first_open_at_once() {
    use kr_protocol::error::ErrorCode;

    let adopted = Adopted::start(1).await;
    let session = adopted.workers[0].session_id;
    let (phone, control) = phone_governed(&adopted, pairing(&[ActionRight::SessionView])).await;
    let companion = &phone.companion;

    control.refuse(Some(ErrorCode::PermissionDenied));
    let before = control.asked();
    let refused =
        open(companion, session, None, "handshake").expect_err("the host's refusal ends the open");
    assert_eq!(code(&refused), "PERMISSION_DENIED", "{refused}");
    assert_eq!(control.asked() - before, 1, "the host was asked once");
    adopted.stop().await;
}

/// KR-REQ-19.08: a command that names no opening is served on the session's ambient link, and when
/// the host refuses the connection that link needs at its admission, for a reason that is not its
/// bound, the command is answered as it is when a connection is lost: with the code and the retry
/// category of a host that cannot be reached for now and with the host's words. The code that the
/// host refused the connection with is for the connection, not for the command, and the page ends
/// or refuses on a `PERMISSION_DENIED` that it never got from the command.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_an_ambient_command_whose_connection_the_host_refuses_at_admission_is_answered_as_a_lost_one()
 {
    use kr_protocol::error::ErrorCode;

    let adopted = Adopted::start(1).await;
    let session = adopted.workers[0].session_id;
    let (phone, control) = phone_governed(
        &adopted,
        pairing(&[ActionRight::SessionView, ActionRight::QuestionRespond]),
    )
    .await;
    let companion = &phone.companion;

    for code in [ErrorCode::PermissionDenied, ErrorCode::HostNotConfigured] {
        control.refuse_the_connection(Some(code));
        let refused = companion
            .call(
                "question_read",
                json!({
                    "params": { "session_id": session.to_string(), "question_id": null, "include_resolved": false },
                }),
            )
            .expect_err("the host refused the connection the command needed");
        assert_eq!(
            refused["code"], "RESOURCE_UNAVAILABLE",
            "{code:?}: {refused}"
        );
        assert_eq!(refused["retry"], "transient", "{code:?}: {refused}");
        assert!(
            refused["message"]
                .as_str()
                .is_some_and(|words| words.contains("the host refused the connection")),
            "{code:?}: the host's words: {refused}"
        );
    }
    control.refuse_the_connection(None);
    adopted.stop().await;
}

/// KR-REQ-19.08: a device that the host revokes between its handshake and its admission is refused
/// at admission once, and then answered as an unpaired peer, which ends each later connection as a
/// connection lost. The opening stands, as it does when the host's refusal is not read, and the
/// words the person reads are what the last try came to: the host's after the try that it refused,
/// and after each later try that did not reach it, that it was not reached. The revocation is the
/// host's own: the device's record is withdrawn at the host while it holds the connection before it
/// registers it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_a_device_revoked_before_its_admission_is_told_the_hosts_words_and_then_what_each_try_came_to()
 {
    let adopted = Adopted::start(1).await;
    let session = adopted.workers[0].session_id;
    let (phone, control) = phone_governed(&adopted, pairing(&[ActionRight::SessionView])).await;
    let companion = &phone.companion;
    let device_id = companion
        .device()
        .host_in_use()
        .expect("the records read")
        .expect("a host")
        .device_id;

    let (arrived, release) = adopted.host.controller().pause_connection_registration();
    let opening = opening_call(companion, session, None, "revoked");
    arrived
        .await
        .expect("the host holds the connection before it registers it");
    adopted
        .host
        .controller()
        .revoke_device_authority(device_id, None, None)
        .await
        .expect("the revocation is recorded");
    release.send(()).expect("the host is still holding it");
    let standing = opening
        .await
        .expect("the call ends")
        .expect("the first open stands");
    assert_eq!(standing["state"], "reconnecting", "{standing}");
    let first = standing["reason"]
        .as_str()
        .expect("the host's words")
        .to_owned();
    assert!(first.contains("withdrawn"), "the host's words: {first}");

    // Each ask that follows is answered as an unpaired peer's: it does not reach the host, and the
    // words say that and not what the host said to the try before.
    let before = control.asked();
    asked_since(&control, before, 3, WATCHDOG).await;
    // The watch tells a try after the host was asked, so the first of what it told is waited for.
    let told = tokio::time::timeout(WATCHDOG, async {
        loop {
            let told = told_of(companion, "revoked");
            if !told.is_empty() {
                return told;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the watch told what its tries came to");
    for told in told {
        assert_eq!(told["state"], "reconnecting", "{told}");
        assert_eq!(
            told["reason"], "the host could not be reached",
            "each later try says that the host was not reached: {told}"
        );
    }
    adopted.stop().await;
}

/// KR-REQ-19.08: an ambient call whose connection was being made when the host changed serves
/// nothing and leaves no link: the host it was made for is not the host in use.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_an_ambient_open_the_host_changed_under_serves_nothing() {
    use tauri::Manager as _;

    let adopted = Adopted::start(1).await;
    let worker = &adopted.workers[0];
    worker.ask("one");
    let session = worker.session_id;
    let (phone, control) = phone_governed(
        &adopted,
        pairing(&[ActionRight::SessionView, ActionRight::QuestionRespond]),
    )
    .await;
    let companion = &phone.companion;

    control.hold();
    let asking = companion.start_call(
        "question_read",
        json!({
            "params": { "session_id": session.to_string(), "question_id": null, "include_resolved": false },
        }),
    );
    held(&control, 1).await;
    let view = companion
        .call("pairing_view", json!({}))
        .expect("the pairing screen");
    let reference = view["hosts"][0]["reference"].as_str().expect("a reference");
    companion
        .call("hosts_forget", json!({ "reference": reference }))
        .expect("the host in use is forgotten");
    control.stop_holding();
    control.release_all();

    let refused = answered_within(asking)
        .await
        .expect_err("a connection made for the host that was forgotten serves nothing");
    assert_eq!(code(&refused), "RESOURCE_UNAVAILABLE", "{refused}");
    assert_eq!(
        companion
            .app
            .state::<companion_tauri::AppState>()
            .paired_links()
            .ambient(),
        0
    );
    adopted.stop().await;
}

/// KR-REQ-19.08: the main connection being down does not take a screen's own link with it: a
/// question is read and answered on the link of the opening, which is the paired route whether or
/// not the connection for the host alone is up.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_a_question_is_answered_on_the_screens_link_while_the_main_connection_is_down()
{
    use tauri::Manager as _;

    let adopted = Adopted::start(1).await;
    let worker = &adopted.workers[0];
    let asked = worker.ask("main-down");
    let session = worker.session_id;
    let (phone, control) = phone_governed(
        &adopted,
        pairing(&[ActionRight::SessionView, ActionRight::QuestionRespond]),
    )
    .await;
    let companion = &phone.companion;
    open(companion, session, None, "alone").expect("the session opens");

    // The host cannot be reached again, and the connection for the host alone ends.
    control.unreachable(true);
    let (_, _, main, _) = companion
        .app
        .state::<companion_tauri::AppState>()
        .paired_snapshot()
        .expect("a connection");
    main.close();
    tokio::time::timeout(WATCHDOG, async {
        loop {
            let state = companion
                .call("connection_state", json!({}))
                .expect("the connection's state");
            if state["connected"] == false {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the connection for the host alone ends");

    let read = companion
        .call(
            "question_read",
            json!({
                "params": { "session_id": session.to_string(), "question_id": null, "include_resolved": false },
                "opening": "alone",
            }),
        )
        .expect("read on the screen's link");
    let listed = &read["questions"][0];
    assert_eq!(listed["question_id"], asked.question_id.to_string());
    let answered = companion
        .call(
            "question_answer",
            json!({
                "params": {
                    "session_id": session.to_string(),
                    "question_id": asked.question_id.to_string(),
                    "expected_revision": listed["revision"],
                    "answer": { "kind": "decision", "decided": true },
                },
                "opening": "alone",
            }),
        )
        .expect("answered on the screen's link");
    assert_eq!(answered["outcome"], "taken", "{answered}");
    adopted.stop().await;
}

/// KR-REQ-19.08: calls made together from outside any screen for one session share one connection:
/// the host is asked for one, and every call is answered on it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_ambient_calls_for_one_session_share_one_open() {
    use tauri::Manager as _;

    let adopted = Adopted::start(1).await;
    let worker = &adopted.workers[0];
    worker.ask("one");
    let session = worker.session_id;
    let (phone, control) = phone_governed(
        &adopted,
        pairing(&[ActionRight::SessionView, ActionRight::QuestionRespond]),
    )
    .await;
    let companion = &phone.companion;
    let asked = control.asked();
    control.hold();

    let calls: Vec<_> = (0..3)
        .map(|_| {
            companion.start_call(
                "question_read",
                json!({
                    "params": { "session_id": session.to_string(), "question_id": null, "include_resolved": false },
                }),
            )
        })
        .collect();
    held(&control, 1).await;
    control.stop_holding();
    control.release_all();
    for call in calls {
        answered_within(call).await.expect("answered");
    }
    // The three calls were answered, and the host was asked for one connection among them.
    assert_eq!(control.asked() - asked, 1, "one connection is asked for");
    assert_eq!(
        companion
            .app
            .state::<companion_tauri::AppState>()
            .paired_links()
            .ambient(),
        1
    );
    adopted.stop().await;
}

/// KR-REQ-19.08: a place among the four ambient links is not made by letting go of a link a call is
/// using. With four calls using the four and a fifth wanting a place, the fifth waits, and every
/// call is answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_a_busy_ambient_link_is_not_let_go_for_a_fifth() {
    use tauri::Manager as _;

    let adopted = Adopted::start(5).await;
    for worker in &adopted.workers {
        worker.ask("one");
    }
    let (phone, control) = phone_governed(
        &adopted,
        pairing(&[ActionRight::SessionView, ActionRight::QuestionRespond]),
    )
    .await;
    let companion = &phone.companion;
    let asked = control.asked();
    control.hold();

    let calls: Vec<_> = adopted
        .workers
        .iter()
        .map(|worker| {
            companion.start_call(
                "question_read",
                json!({
                    "params": { "session_id": worker.session_id.to_string(), "question_id": null, "include_resolved": false },
                }),
            )
        })
        .collect();
    held(&control, 4).await;
    // One of the four is answered, which frees its place: only then is a connection asked for the
    // fifth, and none of the four was let go for it.
    control.release(0);
    tokio::time::timeout(WATCHDOG, async {
        while control.asked() - asked != 5 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the fifth is asked for once a place is free");
    control.stop_holding();
    control.release_all();
    for call in calls {
        answered_within(call)
            .await
            .expect("answered on a link nobody let go");
    }
    assert!(
        companion
            .app
            .state::<companion_tauri::AppState>()
            .paired_links()
            .ambient()
            <= 4
    );
    adopted.stop().await;
}

/// KR-REQ-19.08: another opening of a session ends the first under a prompt it has in flight. The
/// prompt is not answered as taken: it ends as a connection that ended does, and the second
/// opening is served.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_a_second_opening_ends_the_first_under_its_pending_prompt() {
    let adopted = Adopted::start(1).await;
    let worker = &adopted.workers[0];
    let upstream = Arc::new(net_support::worker::HeldUpstream::default());
    let instance = worker.register_agent_on(Arc::clone(&upstream) as _);
    let session = worker.session_id;
    let phone = phone_under(
        &adopted,
        pairing(&[ActionRight::SessionView, ActionRight::AgentPrompt]),
    )
    .await;
    let companion = &phone.companion;
    open(companion, session, None, "first-of-two").expect("opens");

    let sending = companion.start_call(
        "agent_prompt_submit",
        json!({ "params": prompt(session, instance, "pending"), "opening": "first-of-two" }),
    );
    tokio::time::timeout(WATCHDOG, async {
        while upstream.prompts().is_empty() {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the prompt reaches the agent's upstream");

    open(companion, session, None, "second-of-two").expect("the second opens");
    // The first's link was closed under its prompt: the answer names the action and carries no
    // receipt and no result, which the page reads as an outcome nobody knows. It is not a taken
    // prompt.
    let answer = tokio::time::timeout(WATCHDOG, sending)
        .await
        .expect("answered")
        .expect("ran")
        .expect("the prompt ends as a connection that ended does");
    assert!(answer["action_id"].is_string(), "{answer}");
    assert!(
        answer["receipt"].is_null() && answer["value"].is_null(),
        "{answer}"
    );
    let stale = companion
        .call(
            "session_agents",
            json!({ "sessionId": session.to_string(), "opening": "first-of-two" }),
        )
        .expect_err("the first is over");
    assert_eq!(code(&stale), "STALE_SESSION", "{stale}");
    companion
        .call(
            "session_agents",
            json!({ "sessionId": session.to_string(), "opening": "second-of-two" }),
        )
        .expect("the second is served");
    upstream.release();
    adopted.stop().await;
}

/// KR-REQ-19.08: a view that ends because the session detached it is not a lost connection: the
/// page is told why and the host is not asked again what the opening allows, so a view that
/// stopped for another reason is not opened again by the page.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_a_detached_view_is_not_taken_for_a_lost_connection() {
    use tauri::Manager as _;

    let adopted = Adopted::start(1).await;
    let worker = &adopted.workers[0];
    let session = worker.session_id;
    let phone = phone_under(
        &adopted,
        pairing(&[ActionRight::SessionView, ActionRight::TerminalInput]),
    )
    .await;
    let companion = &phone.companion;
    open(companion, session, None, "detached-screen").expect("opens");
    let view = open_view(companion, session, "detached-screen", 61).expect("opens");
    companion
        .state_where(61, |state| state["state"] == "showing")
        .await;

    worker.detach_attachments();
    let ended = companion
        .state_where(61, |state| state["state"] == "ended")
        .await;
    assert!(
        ended["reason"]
            .as_str()
            .is_some_and(|words| words.contains("detached")),
        "{ended}"
    );
    // Nothing asks the host again: the view is over, and no view that lost its connection has had
    // the host asked about it.
    companion
        .call("terminal_view_close", json!({ "view": view }))
        .expect("the view is closed");
    assert_eq!(
        companion
            .app
            .state::<companion_tauri::AppState>()
            .paired_links()
            .rechecks(),
        0
    );
    adopted.stop().await;
}

/// KR-REQ-19.08: a view whose own connection ends as it is made, before it has drawn a screen, is
/// a lost connection too: the host is asked again on the opening's live link, and the page opens a
/// view again once the connection holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_a_view_whose_connection_ends_as_it_is_made_is_recovered() {
    use tauri::Manager as _;

    let adopted = Adopted::start(1).await;
    let session = adopted.workers[0].session_id;
    let (phone, control) = phone_governed(
        &adopted,
        pairing(&[ActionRight::SessionView, ActionRight::TerminalInput]),
    )
    .await;
    let companion = &phone.companion;
    open(companion, session, None, "dropped-screen").expect("opens");

    control.end_connections(true);
    let view = open_view(companion, session, "dropped-screen", 62).expect("a handle comes back");
    companion
        .state_where(62, |state| state["state"] == "ended")
        .await;
    // The host is asked on the live link, and says the screen is open: the page opens a view again.
    heard(companion, "dropped-screen", |standing| {
        standing["state"] == "open"
    })
    .await;
    assert_eq!(
        companion
            .app
            .state::<companion_tauri::AppState>()
            .paired_links()
            .rechecks(),
        1
    );
    control.end_connections(false);
    let again = open_view(companion, session, "dropped-screen", 63).expect("opens again");
    assert_ne!(view, again);
    companion
        .state_where(63, |state| state["state"] == "showing")
        .await;
    adopted.stop().await;
}

/// KR-REQ-19.08: a view whose own connection cannot be made, because the host cannot be reached for
/// it while the screen's link stands, is recovered the same way.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_a_view_whose_connection_cannot_be_made_is_recovered() {
    let adopted = Adopted::start(1).await;
    let session = adopted.workers[0].session_id;
    let (phone, control) = phone_governed(
        &adopted,
        pairing(&[ActionRight::SessionView, ActionRight::TerminalInput]),
    )
    .await;
    let companion = &phone.companion;
    open(companion, session, None, "unreached-screen").expect("opens");

    control.unreachable(true);
    open_view(companion, session, "unreached-screen", 64).expect("a handle comes back");
    companion
        .state_where(64, |state| state["state"] == "ended")
        .await;
    heard(companion, "unreached-screen", |standing| {
        standing["state"] == "open"
    })
    .await;
    control.unreachable(false);
    open_view(companion, session, "unreached-screen", 65).expect("opens again");
    companion
        .state_where(65, |state| state["state"] == "showing")
        .await;
    adopted.stop().await;
}

/// KR-REQ-19.08: a host that refuses the connection a raw view opens, because it holds as many from
/// this computer as it allows, is told to the view as that: the refusal the host sent, from the view's
/// own wire, whether the request's write failed or not. The same code on a refusal of the connection
/// for another reason is not the host's bound, and the view says that refusal's words.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_a_view_whose_connection_the_host_refuses_says_why() {
    use kr_protocol::error::ErrorCode;

    let adopted = Adopted::start(1).await;
    let session = adopted.workers[0].session_id;
    let (phone, control) = phone_governed(
        &adopted,
        pairing(&[ActionRight::SessionView, ActionRight::TerminalInput]),
    )
    .await;
    let companion = &phone.companion;
    open(companion, session, None, "refused-screen").expect("opens");

    control.refuse_the_connection(Some(ErrorCode::ResourceUnavailable));
    open_view(companion, session, "refused-screen", 66).expect("a handle comes back");
    let ended = companion
        .state_where(66, |state| state["state"] == "ended")
        .await;
    let reason = ended["reason"]
        .as_str()
        .expect("the view says why")
        .to_owned();
    assert!(
        reason.contains("cannot take another connection"),
        "the host's bound, and not the connection having ended: {reason}"
    );

    control.refuse_the_connection(Some(ErrorCode::PermissionDenied));
    open_view(companion, session, "refused-screen", 67).expect("a handle comes back");
    let ended = companion
        .state_where(67, |state| state["state"] == "ended")
        .await;
    let reason = ended["reason"]
        .as_str()
        .expect("the view says why")
        .to_owned();
    assert!(
        !reason.contains("cannot take another connection") && !reason.contains("connection ended"),
        "a refusal of the connection for another reason says its own words: {reason}"
    );
    control.refuse_the_connection(None);
    adopted.stop().await;
}

/// KR-REQ-19.08: a raw view's own connection that the host refuses at its admission, for a reason
/// that is not its bound (an authority withdrawn since the handshake, a daemon that has stopped
/// while its listener accepts), is a lost connection, as it was before the host's refusal was read:
/// the view ends with the host's words, the host is asked again on the opening's live link, and the
/// page opens a view again. It holds whether the refusal reaches the view before its first request
/// is written or after the write has failed.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_a_view_whose_connection_the_host_refuses_at_admission_is_lost_and_opened_again()
 {
    use kr_protocol::error::ErrorCode;
    use tauri::Manager as _;

    for (n, (code, write_fails)) in [
        (ErrorCode::PermissionDenied, false),
        (ErrorCode::PermissionDenied, true),
        (ErrorCode::HostNotConfigured, false),
        (ErrorCode::HostNotConfigured, true),
    ]
    .into_iter()
    .enumerate()
    {
        let adopted = Adopted::start(1).await;
        let session = adopted.workers[0].session_id;
        let (phone, control) = phone_governed(
            &adopted,
            pairing(&[ActionRight::SessionView, ActionRight::TerminalInput]),
        )
        .await;
        let companion = &phone.companion;
        let opening = format!("admission-{n}");
        open(companion, session, None, &opening).expect("opens");

        control.refuse_the_connection(Some(code));
        control.end_connections(write_fails);
        let channel = 70 + u32::try_from(n).expect("a small number");
        open_view(companion, session, &opening, channel).expect("a handle comes back");
        let ended = companion
            .state_where(channel, |state| state["state"] == "ended")
            .await;
        let reason = ended["reason"].as_str().expect("the view says why");
        assert!(
            reason.contains("the host refused the connection"),
            "{code:?}, write fails {write_fails}: the host's words stay the reason: {reason}"
        );
        // The view is lost, so the host is asked on the opening's live link, and says the screen is
        // open: the page opens a view again.
        heard(companion, &opening, |standing| standing["state"] == "open").await;
        assert_eq!(
            companion
                .app
                .state::<companion_tauri::AppState>()
                .paired_links()
                .rechecks(),
            1,
            "{code:?}, write fails {write_fails}: the view was lost, not ended for good"
        );
        control.refuse_the_connection(None);
        control.end_connections(false);
        open_view(companion, session, &opening, channel + 10).expect("opens again");
        companion
            .state_where(channel + 10, |state| state["state"] == "showing")
            .await;
        adopted.stop().await;
    }
}

/// Waits until the main connection is down with a reason that `holds`. It waits through two
/// reconnect rounds: a try that stalls at its bounds, and the next one, which tells the reason.
async fn connection_down_where(
    companion: &impl ConnectionRead,
    holds: impl Fn(&str) -> bool,
) -> String {
    let wait = through_rounds(2);
    let began = Instant::now();
    let outcome = tokio::time::timeout(wait, async {
        loop {
            if let (false, Some(reason)) = connection_reason(companion)
                && holds(&reason)
            {
                return reason;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    wait_ended(
        "the connection's reason is told",
        companion,
        began,
        wait,
        outcome,
    )
}

/// Waits until the page is told a standing of `opening` that `holds`, among those it was told after
/// the first `from` of them.
async fn told_after(
    companion: &Companion,
    opening: &str,
    from: usize,
    holds: impl Fn(&Value) -> bool,
) -> Value {
    tokio::time::timeout(WATCHDOG, async {
        loop {
            if let Some(standing) = told_of(companion, opening)
                .into_iter()
                .skip(from)
                .find(|standing| holds(standing))
            {
                return standing;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the page is told")
}

/// The words the host's refusal of a connection at its admission gives in these cases.
fn is_the_hosts(reason: &str) -> bool {
    reason.contains("the host refused the connection")
}

/// KR-REQ-19.08: a wait that passes reconnect rounds is longer than those rounds. A round is the
/// longest delay the client library draws before a try and then the longest that try may run: it
/// dials, asks who the host is and opens the session, and each of the three steps has its own
/// `CONNECT_WITHIN`. The ordinary watchdog is shorter than one round, so one try that stalls at its
/// bounds can run a wait that has no round in it out.
#[test]
fn kr_req_19_08_a_wait_through_reconnect_rounds_outlasts_them() {
    // The library's own schedule, walked to its top: the longest delay is where the ceiling stops.
    // The walk is bounded by a count, so a ladder that never stops fails here and does not hang.
    const STEPS: usize = 32;
    let mut ladder = kr_transport::reconnect::Backoff::default();
    let mut longest = ladder.ceiling();
    let mut topped = false;
    for _ in 0..STEPS {
        let _ = ladder.next_delay();
        if ladder.ceiling() == longest {
            topped = true;
            break;
        }
        longest = ladder.ceiling();
    }
    assert!(
        topped,
        "the ceiling still rises after {STEPS} tries, at {longest:?}"
    );
    // A try dials, asks who the host is and opens the session, each within `CONNECT_WITHIN`.
    let round =
        longest.saturating_add(companion_tauri::connection::CONNECT_WITHIN.saturating_mul(3));
    assert_eq!(
        RECONNECT_ROUND, round,
        "a round is the longest delay and one try at its three bounds"
    );
    for rounds in 1..=3 {
        assert_eq!(
            through_rounds(rounds),
            round.saturating_mul(rounds).saturating_add(WATCHDOG),
            "{rounds} rounds of {round:?} and the watchdog {WATCHDOG:?}"
        );
    }
    assert!(
        WATCHDOG < round,
        "the watchdog alone is shorter than one round of {round:?}"
    );
}

/// A phone whose main connection a case scripts against the clock: it is up from `up_after` and
/// tells the reason it is down from `reason_after`, both counted from when the phone was made.
struct Scripted {
    made: tokio::time::Instant,
    up_after: Option<Duration>,
    reason_after: Option<Duration>,
}

impl Scripted {
    fn never() -> Self {
        Self {
            made: tokio::time::Instant::now(),
            up_after: None,
            reason_after: None,
        }
    }
}

impl ConnectionRead for Scripted {
    fn connection_state(&self) -> Value {
        let age = self.made.elapsed();
        let up = self.up_after.is_some_and(|after| age >= after);
        let reason = self
            .reason_after
            .filter(|after| age >= *after)
            .map(|_| "the host does not answer");
        json!({ "connected": up, "reason": reason })
    }

    fn takeup_since(&self, _began: Instant) -> String {
        "no ask of a link was recorded".to_owned()
    }

    fn keeps_slow_waits(&self) -> bool {
        false
    }
}

/// How long a wait ran, on the clock the case paused, and whether it came or ran out.
async fn timed<T>(
    wait: impl std::future::Future<Output = T>,
) -> (Duration, std::thread::Result<T>) {
    use futures_util::FutureExt as _;

    let began = tokio::time::Instant::now();
    let ended = std::panic::AssertUnwindSafe(wait).catch_unwind().await;
    (began.elapsed(), ended)
}

/// KR-REQ-19.08: the helpers that wait for the main connection give up at their own bound and not
/// before or after it. The plain case above holds the arithmetic of a round; this one holds the
/// bound each helper takes from it, by the helpers themselves, on a paused clock against a
/// scripted phone, so that no stall has to be waited for. A wait that ended early would fail a
/// reconnect that the product makes in time, and one that ended late would pass a reconnect that
/// the product makes too late.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn kr_req_19_08_the_connection_waits_give_up_at_their_own_bound() {
    const POLL: Duration = Duration::from_millis(100);
    let two_rounds = RECONNECT_ROUND * 2;

    // The first connection has no round before it: it gives up at the ordinary watchdog.
    let (took, ended) = timed(connected(&Scripted::never())).await;
    assert!(
        (WATCHDOG..=WATCHDOG + POLL).contains(&took),
        "the first connection is waited for {took:?}, not the watchdog of {WATCHDOG:?}"
    );
    assert!(ended.is_err(), "a connection that never comes is not made");

    // A connection that comes back after tries that did not make it has two rounds before it.
    let (took, ended) = timed(reconnected(&Scripted::never())).await;
    assert!(
        (through_rounds(2)..=through_rounds(2) + POLL).contains(&took),
        "a reconnect is waited for {took:?}, not the {:?} of two rounds",
        through_rounds(2)
    );
    assert!(ended.is_err(), "a connection that never comes is not made");
    let late = Scripted {
        up_after: Some(two_rounds),
        ..Scripted::never()
    };
    let (took, ended) = timed(reconnected(&late)).await;
    assert!(
        took >= two_rounds,
        "a connection that comes after two rounds ({two_rounds:?}) was given up on at {took:?}"
    );
    assert!(ended.is_ok(), "the connection that came was seen");

    // The reason a try came to is told after a delay and a try, as the connection's state says it.
    let (took, ended) = timed(connection_down_where(&Scripted::never(), |_| true)).await;
    assert!(
        (through_rounds(2)..=through_rounds(2) + POLL).contains(&took),
        "a reason is waited for {took:?}, not the {:?} of two rounds",
        through_rounds(2)
    );
    assert!(ended.is_err(), "a reason that is never told is not read");
    let told = Scripted {
        reason_after: Some(two_rounds),
        ..Scripted::never()
    };
    let (took, ended) = timed(connection_down_where(&told, |_| true)).await;
    assert!(
        took >= two_rounds,
        "a reason that is told after two rounds ({two_rounds:?}) was given up on at {took:?}"
    );
    assert!(ended.is_ok(), "the reason that was told was read");
}

/// A wait for the main connection that runs out tells the three ways a phone can stand without one
/// apart, in its own words. A phone whose link was asked for no connection to a host has no take-up:
/// the report says that no ask was made.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_wait_for_a_connection_that_was_never_asked_for_says_no_ask_was_made() {
    let phone = hostless_phone();
    let words = support::unconnected_within(&phone.companion, Duration::from_millis(500))
        .await
        .expect("a phone with no host has no connection");
    assert!(
        words.contains("NO ask: the take-up never started"),
        "{words}"
    );
    assert!(
        words.contains(r#""connected":false"#),
        "the whole state is told: {words}"
    );
}

/// A phone paired with the host whose first take-up is arranged before it dials. The pairing's own
/// connection to the host goes through the same controlled link as the take-up's, so what a case
/// does to the connections after the pairing cannot be set before it: the choice that the pairing
/// makes of its own accord waits inside the gate, where the pairing's connection is over and the
/// take-up has not dialled, while `arrange` sets what the control does to the connections that follow.
async fn phone_whose_take_up_is_arranged(
    adopted: &Adopted,
    arrange: impl FnOnce(&LinkControl),
) -> (Phone, Arc<LinkControl>) {
    use companion_tauri::state::testing::ChoicePoint;
    use tauri::Manager as _;

    let control = LinkControl::new();
    let phone = unpaired_phone_controlled(&adopted.host, &control);
    let mut inside = phone
        .companion
        .app
        .state::<companion_tauri::AppState>()
        .hold_the_choice_at(ChoicePoint::BeforeStart);
    pair_under(
        &phone,
        &adopted.host,
        &adopted.owner,
        pairing(&[ActionRight::SessionView]),
    )
    .await;
    tokio::time::timeout(WATCHDOG, inside.reached())
        .await
        .expect("the take-up reaches the choice");
    arrange(&control);
    inside.release();
    (phone, control)
}

/// As above, for a phone whose one ask for a connection is held: the report says that one ask has
/// not ended, which one it is, and how long it has run.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_wait_for_a_connection_that_is_held_says_one_ask_has_not_ended() {
    let adopted = Adopted::start(1).await;
    let (phone, control) =
        phone_whose_take_up_is_arranged(&adopted, |control| control.hold()).await;
    let words = support::unconnected_within(&phone.companion, Duration::from_secs(3))
        .await
        .expect("a phone whose ask is held has no connection");
    assert!(words.contains("ONE ask that has not ended"), "{words}");
    assert!(words.contains("connect_paired"), "{words}");
    assert!(words.contains("was still running"), "{words}");
    control.release_all();
    adopted.stop().await;
}

/// As above, for a phone whose asks for a connection each fail: the report lists each ask with how
/// it ended and the gap before the next.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_wait_for_a_connection_that_is_refused_says_each_ask_and_the_gap_before_the_next() {
    let adopted = Adopted::start(1).await;
    let (phone, _control) =
        phone_whose_take_up_is_arranged(&adopted, |control| control.unreachable(true)).await;
    let words = support::unconnected_within(&phone.companion, Duration::from_secs(5))
        .await
        .expect("a phone whose asks fail has no connection");
    assert!(
        words.contains("asks, each with its end and the gap before the next"),
        "{words}"
    );
    assert!(
        words.contains("failed: lost: the host could not be reached"),
        "{words}"
    );
    assert!(words.contains("ms before the next ask"), "{words}");
    adopted.stop().await;
}

/// KR-REQ-19.08: the keeper waits between two tries for no longer than the client library's
/// back-off says for that try and for no less than its floor, and its tries go on. The waits that
/// pass reconnect rounds hold only that a connection came back in time, so a keeper that slept
/// longer than its back-off says would pass them; this case reads the keeper's own sleeps. The
/// keeper runs on a paused clock against attempts that fail at once, so each gap between two tries
/// is the sleep the keeper chose, to the instant. What is held is the ceiling of each try and the
/// floor of every wait, a keeper that never sleeps being a retry loop that spins; nothing is held
/// about the draw between them. The keeper's loop spreads its first wait, so the ceiling of the
/// first try is the bound of that spread and every later try's is the ladder's own.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn kr_req_19_08_the_keeper_waits_between_tries_no_longer_than_the_back_off_says() {
    use companion_tauri::connection::{Attempt, keep};
    use companion_tauri::contact::Target;
    use companion_tauri::error::CommandError;
    use tauri::Manager as _;

    const FAILED_TRIES: usize = 10;
    // The longest the keeper's loop gives its first wait: it draws that wait from the floor to this
    // bound, and the ladder's ceilings stay where they were, so `ceiling()` does not say it.
    const FIRST_WAIT_BOUND: Duration = Duration::from_secs(1);
    // The library's own ladder, built as the keeper builds it and read ceiling by ceiling: the
    // longest the keeper may wait before each try that follows a failed one.
    let mut ladder = kr_client::reconnect::ReconnectLoop::spreading_first_wait();
    let ceilings: Vec<Duration> = (0..FAILED_TRIES)
        .map(|number| {
            let ceiling = ladder.ceiling();
            let _ = ladder.disconnected();
            if number == 0 {
                ceiling.max(FIRST_WAIT_BOUND)
            } else {
                ceiling
            }
        })
        .collect();
    let all_of_them: Duration = ceilings.iter().sum();

    let phone = hostless_phone();
    let app = phone.companion.app.handle().clone();
    let choice = app
        .state::<companion_tauri::AppState>()
        .contact_owner()
        .choose(&Target::Local, "a host that does not answer")
        .value;
    let times: Arc<std::sync::Mutex<Vec<tokio::time::Instant>>> = Arc::default();
    let attempt = {
        let times = Arc::clone(&times);
        move || {
            let times = Arc::clone(&times);
            async move {
                let mut times = times.lock().expect("the record");
                times.push(tokio::time::Instant::now());
                if times.len() > FAILED_TRIES {
                    Attempt::Nothing
                } else {
                    Attempt::Failed(Unopened::Unreached(CommandError::unavailable(
                        "a host that does not answer",
                    )))
                }
            }
        }
    };

    // Every try fails at once, so the keeper's tries cost no time of their own: all of the clock's
    // advance is the keeper's sleeps. A keeper that stops, or sleeps beyond the ladder's sum, ends
    // the wait here, on the same clock.
    let ended = tokio::time::timeout(
        all_of_them + Duration::from_secs(1),
        keep(app, choice, None, attempt),
    )
    .await;
    let times = times.lock().expect("the record").clone();
    let gaps: Vec<Duration> = times
        .windows(2)
        .map(|pair| pair[1].duration_since(pair[0]))
        .collect();
    // Each gap first: a keeper that sleeps too long is told by the gap that was too long, and not
    // by the count of tries that it had no time left to make. Every draw of the back-off is at
    // least its minimum, so a gap below it is a keeper that did not sleep as long as it was told.
    for (number, (gap, ceiling)) in gaps.iter().zip(&ceilings).enumerate() {
        assert!(
            gap <= ceiling,
            "the keeper waited {gap:?} before try {} and the back-off's ceiling for it is \
             {ceiling:?}; the gaps were {gaps:?}",
            number + 2
        );
        assert!(
            *gap >= kr_transport::reconnect::BACKOFF_MIN,
            "the keeper waited {gap:?} before try {} and the back-off's floor is {:?}; the gaps \
             were {gaps:?}",
            number + 2,
            kr_transport::reconnect::BACKOFF_MIN
        );
    }
    // Then the tries go on: one after each failed one, until the keeper is told that there is
    // nothing to keep, all inside the ceilings' sum.
    assert_eq!(
        times.len(),
        FAILED_TRIES + 1,
        "the keeper made a try after each failed one within {all_of_them:?} of the ladder's \
         ceilings; it ended: {}; the gaps were {gaps:?}",
        ended.is_ok()
    );
}

/// KR-REQ-19.08: the record of a slow wait is optional and its failure line is read in logs that
/// other people read, so it names the record's file and the kind of the failure, never the folder:
/// not where a write failed, not where the evidence variable points, not what the reader said of a
/// refused value.
#[test]
fn kr_req_19_08_a_record_that_cannot_be_kept_names_its_file_and_not_its_folder() {
    const MARKER: &str = "a-folder-a-person-named";
    let root = tempfile::tempdir().expect("a directory");

    // The record's place holds a folder, so the file cannot be opened.
    let blocked = root.path().join(MARKER);
    std::fs::create_dir_all(blocked.join(support::WAIT_RECORD)).expect("a folder in its place");
    let opening = support::write_wait(&blocked, "a wait").expect_err("the file is not opened");

    // The folder's own place holds a file, so the folder cannot be made.
    let file = root.path().join(format!("{MARKER}-file"));
    std::fs::write(&file, "a file").expect("a file");
    let making =
        support::write_wait(&file.join("evidence"), "a wait").expect_err("the folder is not made");

    // A value the reader refuses names itself in the reader's own words; the record's line does not.
    let refusal = kr_test_artifacts::confine(std::path::Path::new(MARKER))
        .expect_err("a relative value is refused");
    assert!(
        refusal.to_string().contains(MARKER),
        "the refusal names the value it was given, so this case can tell: {refusal}"
    );
    let refused = support::wait_folder(Some(Err(refusal))).expect_err("no folder");
    let unset = support::wait_folder(None).expect_err("no folder");

    for words in [&opening, &making, &refused, &unset] {
        assert!(
            words.contains(support::WAIT_RECORD),
            "the line names the record's file: {words}"
        );
        assert!(
            !words.contains(MARKER),
            "the line names no folder of the person's: {words}"
        );
    }
    assert!(
        opening.contains("IsADirectory") && making.contains("NotADirectory"),
        "the line names the kind of the failure: {opening} / {making}"
    );

    // A folder that can be written keeps the line.
    let kept = root.path().join("kept");
    support::write_wait(&kept, "one wait").expect("the line is kept");
    support::write_wait(&kept, "another wait").expect("the next line is kept");
    assert_eq!(
        std::fs::read_to_string(kept.join(support::WAIT_RECORD)).expect("the record"),
        "one wait\nanother wait\n"
    );
}

/// KR-REQ-19.08: what a person reads while the main connection is not made is what the last try
/// came to. After the host refused a connection at its admission they are the host's; after a try
/// that did not reach the host they say so, and a connection that opens clears them.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_the_main_connection_says_what_its_last_try_came_to() {
    use kr_protocol::error::ErrorCode;
    use tauri::Manager as _;

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_governed(&adopted, pairing(&[ActionRight::SessionView])).await;
    let companion = &phone.companion;
    let end_main_connection = || {
        companion
            .app
            .state::<companion_tauri::AppState>()
            .paired_snapshot()
            .expect("a connection")
            .2
            .close();
    };

    // The host refuses the connection it is asked for at its admission: the words are the host's.
    control.refuse_the_connection(Some(ErrorCode::PermissionDenied));
    end_main_connection();
    connection_down_where(companion, is_the_hosts).await;

    // The next try does not reach the host: the words say so, and the host's earlier words are gone.
    control.refuse_the_connection(None);
    control.unreachable(true);
    let silent = connection_down_where(companion, |reason| !is_the_hosts(reason)).await;
    assert!(silent.contains("could not be reached"), "{silent}");
    let before = control.asked();
    asked_since(&control, before, 3, through_rounds(3)).await;
    assert_eq!(
        connection_reason(companion),
        (false, Some(silent)),
        "the tries that do not reach the host say the same"
    );

    // A connection that opens clears them.
    control.unreachable(false);
    reconnected(companion).await;
    assert_eq!(connection_reason(companion), (true, None));

    // The host's bound is another cause, and the words are its own.
    control.refuse_the_connection(Some(ErrorCode::PermissionDenied));
    end_main_connection();
    connection_down_where(companion, is_the_hosts).await;
    control.refuse_the_connection(Some(ErrorCode::ResourceUnavailable));
    let bound = connection_down_where(companion, |reason| !is_the_hosts(reason)).await;
    assert!(!bound.contains("could not be reached"), "{bound}");
    control.refuse_the_connection(None);
    adopted.stop().await;
}

/// KR-REQ-19.08: a raw view that is opened again says what its last try came to. After a connection
/// that the host refused at its admission it says the host's words; after a try that did not reach
/// the host it says so, and after one whose connection was made and ended before the open was
/// answered it says the connection was lost; neither keeps the host's earlier words.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_a_view_opened_again_says_what_its_last_try_came_to() {
    use kr_protocol::error::ErrorCode;

    let adopted = Adopted::start(1).await;
    let session = adopted.workers[0].session_id;
    let (phone, control) = phone_governed(
        &adopted,
        pairing(&[ActionRight::SessionView, ActionRight::TerminalInput]),
    )
    .await;
    let companion = &phone.companion;
    open(companion, session, None, "last-try").expect("opens");
    let ended_with = |channel: u32| {
        let companion = &phone.companion;
        async move {
            companion
                .state_where(channel, |state| state["state"] == "ended")
                .await["reason"]
                .as_str()
                .expect("the view says why")
                .to_owned()
        }
    };

    control.refuse_the_connection(Some(ErrorCode::PermissionDenied));
    open_view(companion, session, "last-try", 90).expect("a handle comes back");
    let first = ended_with(90).await;
    assert!(is_the_hosts(&first), "the host's words: {first}");

    // The next try does not reach the host: the host's earlier words are not kept.
    control.refuse_the_connection(None);
    control.unreachable(true);
    open_view(companion, session, "last-try", 91).expect("a handle comes back");
    let silent = ended_with(91).await;
    assert!(
        silent.contains("could not be reached") && !is_the_hosts(&silent),
        "the host was not reached: {silent}"
    );

    // The host refuses a connection again, and then a connection is made and ends before the open
    // is answered: the connection was lost, and the host's words are not kept.
    control.unreachable(false);
    control.refuse_the_connection(Some(ErrorCode::PermissionDenied));
    open_view(companion, session, "last-try", 92).expect("a handle comes back");
    assert!(is_the_hosts(&ended_with(92).await));
    control.refuse_the_connection(None);
    control.end_connections(true);
    open_view(companion, session, "last-try", 95).expect("a handle comes back");
    let lost = ended_with(95).await;
    assert_eq!(
        lost, "The connection to this session ended: the connection ended",
        "the view says its connection was lost"
    );
    control.end_connections(false);

    // The host's bound is another cause.
    control.unreachable(false);
    control.refuse_the_connection(Some(ErrorCode::ResourceUnavailable));
    open_view(companion, session, "last-try", 93).expect("a handle comes back");
    let bound = ended_with(93).await;
    assert!(
        !is_the_hosts(&bound) && !bound.contains("could not be reached"),
        "the words are the bound's own: {bound}"
    );

    // A view that opens clears them.
    control.refuse_the_connection(None);
    open_view(companion, session, "last-try", 94).expect("a handle comes back");
    companion
        .state_where(94, |state| state["state"] == "showing")
        .await;
    adopted.stop().await;
}

/// KR-REQ-19.08: the words a phone's watch tells while it waits are what its last try came to. A
/// connection the host refused at its admission, then this computer's budget used, then a try that
/// does not reach the host: the words are the unreached ones, not the host's from before the wait.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_the_watch_after_a_full_budget_says_what_its_last_try_came_to() {
    use kr_protocol::error::ErrorCode;

    let adopted = Adopted::start(1).await;
    let session = adopted.workers[0].session_id;
    let (phone, control) = phone_governed(&adopted, pairing(&[ActionRight::SessionView])).await;
    let companion = &phone.companion;
    let host = companion
        .device()
        .host_in_use()
        .expect("the records read")
        .expect("a host in use")
        .host_device_id;

    control.refuse_the_connection(Some(ErrorCode::PermissionDenied));
    let standing = open(companion, session, None, "budget").expect("the first open stands");
    assert!(is_the_hosts(
        standing["reason"].as_str().unwrap_or_default()
    ));

    // The watch's own try is refused at admission too, and says the host's words.
    told_after(companion, "budget", 0, |standing| {
        standing["state"] == "reconnecting"
            && is_the_hosts(standing["reason"].as_str().unwrap_or_default())
    })
    .await;

    // Every place the other kinds may take is held: the watch waits for one, and says that.
    let places = companion_tauri::places::budget();
    let mut held = Vec::new();
    while let Some(place) = places.try_take(host, companion_tauri::places::Kind::Other) {
        held.push(place);
    }
    let told = told_of(companion, "budget").len();
    let waiting = told_after(companion, "budget", told, |standing| {
        standing["state"] == "reconnecting" && standing["capacity"] == true
    })
    .await;
    assert!(!is_the_hosts(
        waiting["reason"].as_str().unwrap_or_default()
    ));

    // A place is free, and the try that follows does not reach the host.
    control.refuse_the_connection(None);
    control.unreachable(true);
    let told = told_of(companion, "budget").len();
    drop(held);
    let silent = told_after(companion, "budget", told, |standing| {
        standing["state"] == "reconnecting" && standing["capacity"] == false
    })
    .await;
    let reason = silent["reason"].as_str().expect("the words");
    assert!(
        reason.contains("could not be reached") && !is_the_hosts(reason),
        "the words are the last try's: {silent}"
    );
    adopted.stop().await;
}

/// KR-REQ-19.08: an answer given while the screen's link is being reached again is kept on the
/// device, and once the link is back it is settled against the worker's question and sent, on the
/// link of the opening, by the person.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_a_kept_answer_is_settled_and_sent_on_the_screens_link() {
    use tauri::Manager as _;

    let adopted = Adopted::start(1).await;
    let worker = &adopted.workers[0];
    let asked = worker.ask("kept");
    let session = worker.session_id;
    let (phone, control) = phone_governed(
        &adopted,
        pairing(&[ActionRight::SessionView, ActionRight::QuestionRespond]),
    )
    .await;
    let companion = &phone.companion;
    open(companion, session, None, "keeping").expect("opens");
    let read = companion
        .call(
            "question_read",
            json!({
                "params": { "session_id": session.to_string(), "question_id": null, "include_resolved": false },
                "opening": "keeping",
            }),
        )
        .expect("the question is read");
    let revision = read["questions"][0]["revision"].clone();

    // The link is lost and cannot be made again, so the answer is not confirmed.
    control.unreachable(true);
    companion
        .app
        .state::<companion_tauri::AppState>()
        .paired_links()
        .lose_connection(session);
    heard(companion, "keeping", |standing| {
        standing["state"] == "reconnecting"
    })
    .await;
    let kept = companion
        .call(
            "question_answer",
            json!({
                "params": {
                    "session_id": session.to_string(),
                    "question_id": asked.question_id.to_string(),
                    "expected_revision": revision,
                    "answer": { "kind": "decision", "decided": true },
                },
                "opening": "keeping",
            }),
        )
        .expect("the answer is kept");
    assert_eq!(kept["outcome"], "kept", "{kept}");

    control.unreachable(false);
    heard(companion, "keeping", |standing| standing["state"] == "open").await;
    let settled = companion
        .call(
            "question_settle",
            json!({ "params": { "sessionId": session.to_string() }, "opening": "keeping" }),
        )
        .expect("the kept answer is settled against the worker's question");
    assert_eq!(settled.as_array().map(Vec::len), Some(1), "{settled}");
    let drafted = kept["draft"]["drafted_at_ms"].clone();
    let sent = companion
        .call(
            "question_send_kept",
            json!({
                "params": { "questionId": asked.question_id.to_string(), "draftedAtMs": drafted },
                "opening": "keeping",
            }),
        )
        .expect("the kept answer is sent on the screen's link");
    assert_eq!(sent["outcome"], "taken", "{sent}");
    adopted.stop().await;
}

/// KR-REQ-19.08: a page that loads again has lost the openings it made, and native code lets each
/// go, so its places among the eight and its watches are not kept for tokens nobody holds. The
/// screens of the new page open the sessions again with tokens of their own.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_a_page_that_loads_again_leaves_its_openings() {
    use tauri::Manager as _;

    let adopted = Adopted::start(2).await;
    let first = adopted.workers[0].session_id;
    let second = adopted.workers[1].session_id;
    let phone = phone_under(&adopted, pairing(&[ActionRight::SessionView])).await;
    let companion = &phone.companion;
    open(companion, first, None, "before-1").expect("opens");
    open(companion, second, None, "before-2").expect("opens");
    let state = companion.app.state::<companion_tauri::AppState>();
    let links = state.paired_links();
    assert_eq!(links.opened(), 2);

    links.leave_all();

    assert_eq!(links.opened(), 0);
    let stale = companion
        .call(
            "session_agents",
            json!({ "sessionId": first.to_string(), "opening": "before-1" }),
        )
        .expect_err("the page's earlier opening is over");
    assert_eq!(code(&stale), "STALE_SESSION", "{stale}");
    // The new page opens the session again with a token of its own, and is served.
    open(companion, first, None, "after-1").expect("opens again");
    companion
        .call(
            "session_agents",
            json!({ "sessionId": first.to_string(), "opening": "after-1" }),
        )
        .expect("served");
    adopted.stop().await;
}

/// The host the phone holds its main connection to.
fn host_of(companion: &Companion) -> kr_protocol::ids::DeviceId {
    companion
        .device()
        .host_in_use()
        .expect("the records read")
        .expect("a host in use")
        .host_device_id
}

/// Waits until `count` places are held on `host`.
async fn places_held(host: kr_protocol::ids::DeviceId, count: usize) {
    let places = companion_tauri::places::budget();
    tokio::time::timeout(WATCHDOG, async {
        while places.held_on(host) != count {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "{count} places are held, not {}",
            companion_tauri::places::budget().held_on(host)
        )
    });
}

/// Waits until at least `count` places are held on `host`: the connections the control counts
/// include the keeper's dials, so a wait on them can end before each opening holds its place.
async fn places_held_at_least(host: kr_protocol::ids::DeviceId, count: usize) {
    let places = companion_tauri::places::budget();
    tokio::time::timeout(WATCHDOG, async {
        while places.held_on(host) < count {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "at least {count} places are held, not {}",
            companion_tauri::places::budget().held_on(host)
        )
    });
}

/// KR-REQ-19.08: an opening whose link is lost, while every place of this computer's budget on the
/// host is held by others, tells the page the budget's own cause while its watch waits for a place,
/// and not that contact was lost for as long as the wait lasts; it reaches the host when a place is
/// free.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_a_watch_that_waits_on_the_budget_tells_the_budget_while_it_waits() {
    use companion_tauri::places::Kind;
    use tauri::Manager as _;

    let adopted = Adopted::start(1).await;
    let session = adopted.workers[0].session_id;
    let (phone, _control) = phone_governed(&adopted, pairing(&[ActionRight::SessionView])).await;
    let companion = &phone.companion;
    let host = host_of(companion);
    open(companion, session, None, "waiting-screen").expect("the session opens");
    let places = companion_tauri::places::budget();

    // Every place the other kinds may take is held but the opening's own, and the place that the
    // opening's link gives back when it is lost goes to a taker that is already waiting, so the
    // watch finds none free when it looks.
    let mut held: Vec<_> = std::iter::from_fn(|| places.try_take(host, Kind::Other)).collect();
    let mut taker = Box::pin(places.take(host, Kind::Other, WATCHDOG));
    tokio::select! {
        biased;
        _ = &mut taker => panic!("no place is free yet"),
        () = std::future::ready(()) => {}
    }
    companion
        .app
        .state::<companion_tauri::AppState>()
        .paired_links()
        .lose_connection(session);
    held.push(taker.await.expect("the link's place goes to the taker"));

    let told = heard(companion, "waiting-screen", |standing| {
        standing["state"] == "reconnecting" && standing["capacity"] == true
    })
    .await;
    assert!(
        told["standing"]["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("already holds as many connections")),
        "the budget's own cause while the watch waits: {told}"
    );

    // A place frees, and the watch reaches the host: the opening is served on a link again.
    drop(held);
    tokio::time::timeout(WATCHDOG, async {
        loop {
            let read = companion.call(
                "session_agents",
                json!({ "sessionId": session.to_string(), "opening": "waiting-screen" }),
            );
            if read.is_ok() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the opening is served again once a place is free");
    adopted.stop().await;
}

/// KR-REQ-19.08: a link the person left keeps its place on the host's bound while a mutation it
/// carries is in flight, and gives it back once the mutation is answered and the link closes.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_a_left_link_keeps_its_place_until_its_mutation_answers() {
    let adopted = Adopted::start(1).await;
    let worker = &adopted.workers[0];
    let upstream = Arc::new(net_support::worker::HeldUpstream::default());
    let instance = worker.register_agent_on(Arc::clone(&upstream) as _);
    let session = worker.session_id;
    let phone = phone_under(
        &adopted,
        pairing(&[ActionRight::SessionView, ActionRight::AgentPrompt]),
    )
    .await;
    let companion = &phone.companion;
    let host = host_of(companion);
    let places = companion_tauri::places::budget();
    let main_only = places.held_on(host);
    open(companion, session, None, "left-with-a-mutation").expect("the session opens");
    assert!(
        places.held_on(host) > main_only,
        "the opened link holds a place of its own"
    );

    let sending = companion.start_call(
        "agent_prompt_submit",
        json!({ "params": prompt(session, instance, "in flight"), "opening": "left-with-a-mutation" }),
    );
    tokio::time::timeout(WATCHDOG, async {
        while upstream.prompts().is_empty() {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the prompt reaches the agent's upstream");

    leave(companion, session, "left-with-a-mutation");
    assert!(!sending.is_finished(), "the prompt is still in flight");
    assert!(
        places.held_on(host) > main_only,
        "the link that was left keeps its place while its mutation is in flight"
    );

    upstream.release();
    tokio::time::timeout(WATCHDOG, sending)
        .await
        .expect("the prompt is answered")
        .expect("the call ran")
        .expect("the prompt is answered");
    places_held(host, main_only).await;
    adopted.stop().await;
}

/// How long a dial that is no longer wanted may take to stop: well inside the 20 seconds a dial is
/// otherwise given, which is what tells stopping at once from stopping at its own limit.
const STOPS_AT_ONCE: Duration = Duration::from_secs(10);

/// KR-REQ-19.08: a dial that another opening or a leave has made no longer wanted stops, though its
/// connection is still being made, and gives its place back at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_a_dial_that_is_superseded_or_left_stops_and_gives_its_place_back() {
    let adopted = Adopted::start(1).await;
    let session = adopted.workers[0].session_id;
    let (phone, control) = phone_governed(&adopted, pairing(&[ActionRight::SessionView])).await;
    let companion = &phone.companion;
    let host = host_of(companion);
    let places = companion_tauri::places::budget();
    let main_only = places.held_on(host);

    control.hold();
    let first = opening_call(companion, session, None, "first");
    held(&control, 1).await;
    assert_eq!(
        places.held_on(host),
        main_only + 1,
        "a dial holds a place while its connection is being made"
    );

    // A later opening replaces the first, which stops where it is: the connection it asked for is
    // still held, and its place is back.
    let second = opening_call(companion, session, None, "second");
    held(&control, 2).await;
    let superseded = tokio::time::timeout(STOPS_AT_ONCE, first)
        .await
        .expect("the superseded dial stops")
        .expect("the call ran")
        .expect("an answer");
    assert_eq!(superseded["state"], "superseded", "{superseded}");
    assert_eq!(
        places.held_on(host),
        main_only + 1,
        "only the second dial holds a place"
    );

    // A leave stops the second the same way.
    leave(companion, session, "second");
    let left = tokio::time::timeout(STOPS_AT_ONCE, second)
        .await
        .expect("the dial that was left stops")
        .expect("the call ran")
        .expect("an answer");
    assert_eq!(left["state"], "superseded", "{left}");
    assert_eq!(places.held_on(host), main_only, "every place went back");
    control.stop_holding();
    control.release_all();
    adopted.stop().await;
}

/// KR-REQ-19.08: a connection the host ends gives its place back. A share's end ends the link that
/// carried it, and the phone's main connection and its place stand.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_a_link_the_host_ends_gives_its_place_back() {
    let adopted = Adopted::start(2).await;
    let (shared, own) = (&adopted.workers[0], &adopted.workers[1]);
    let mut grant = pairing(&[ActionRight::SessionView]);
    grant.session_selector = kr_protocol::grant::SessionSelector::These {
        session_ids: [own.session_id].into_iter().collect(),
    };
    let phone = phone_under(&adopted, grant).await;
    let companion = &phone.companion;
    let host = host_of(companion);
    let places = companion_tauri::places::budget();
    let main_only = places.held_on(host);
    let share = shared_with(
        &adopted,
        &phone,
        shared.session_id,
        RoleSelection::plain(SessionRole::Controller),
    )
    .await;
    places_held(host, main_only).await;
    open(
        companion,
        shared.session_id,
        Some(share.grant_id),
        "share-1",
    )
    .expect("the share opens");
    assert!(
        places.held_on(host) > main_only,
        "the link the share carries holds a place"
    );

    revoke(&adopted.host, share.grant_id).await;
    heard(companion, "share-1", |standing| {
        standing["state"] == "ended"
    })
    .await;
    places_held(host, main_only).await;
    adopted.stop().await;
}

/// A refusal's code, as a call that failed returns it.
fn code_of(error: &companion_tauri::error::CommandError) -> kr_protocol::error::ErrorCode {
    error.code
}

/// KR-REQ-19.08: one place of the budget is the main link's alone. With every place the other kinds
/// may take held, and a further dial of another kind waiting, a dial of the main link does not wait
/// and is given its place, and the other kind is never given it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_the_main_links_dial_does_not_wait_behind_other_dials() {
    use kr_protocol::error::ErrorCode;

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_governed(&adopted, pairing(&[ActionRight::SessionView])).await;
    let device = phone.companion.device();
    // A host this phone holds no connection to, so that every place on it is free; the dials reach
    // the governed link and never the real host.
    let mut elsewhere = device
        .host_in_use()
        .expect("the records read")
        .expect("a host in use");
    elsewhere.host_device_id = kr_protocol::ids::DeviceId::new(kr_ipc::new_uuid());
    let places = companion_tauri::places::budget();
    let others = companion_tauri::places::HOST_CONNECTIONS - 1;

    control.hold();
    let asked = control.asked();
    let fillers: Vec<_> = (0..others)
        .map(|_| {
            let (device, elsewhere) = (Arc::clone(&device), elsewhere.clone());
            tokio::spawn(async move { Connection::paired(&device, &elsewhere).await })
        })
        .collect();
    held(&control, others).await;
    assert_eq!(places.held_on(elsewhere.host_device_id), others);

    let waiting = tokio::spawn({
        let (device, elsewhere) = (Arc::clone(&device), elsewhere.clone());
        async move { Connection::paired(&device, &elsewhere).await }
    });
    let main = tokio::spawn({
        let (device, elsewhere) = (Arc::clone(&device), elsewhere.clone());
        async move {
            companion_tauri::places::as_the_main_link(Connection::paired(&device, &elsewhere)).await
        }
    });
    // The main link's dial reaches the connection while the other kind's still waits for a place.
    held(&control, others + 1).await;
    assert!(!waiting.is_finished(), "the other dial is still waiting");

    // The other dial is turned away when its own time limit ends, with every place still held: it
    // was never given the main link's.
    let turned_away = waiting
        .await
        .expect("the dial ran")
        .expect_err("the other dial is refused");
    assert!(
        matches!(turned_away, Unopened::BudgetFull),
        "it was never given the main link's place, and says that the budget is used: {turned_away:?}"
    );
    assert_eq!(
        turned_away.into_error().retry,
        kr_protocol::error::RetryCategory::Transient
    );
    assert_eq!(
        control.asked() - asked,
        others + 1,
        "it never reached the connection"
    );

    control.refuse(Some(ErrorCode::PermissionDenied));
    control.stop_holding();
    control.release_all();
    let reached = main
        .await
        .expect("the dial ran")
        .expect_err("the governed link refuses");
    assert_eq!(
        code_of(&reached.into_error()),
        ErrorCode::PermissionDenied,
        "the main link's dial was given its place and reached the link"
    );
    for filler in fillers {
        filler.await.expect("the dial ran").expect_err("refused");
    }
    assert_eq!(
        places.held_on(elsewhere.host_device_id),
        0,
        "every place went back"
    );
    adopted.stop().await;
}

/// KR-REQ-19.08: callers that each hold a connection and ask for another, with every place the
/// other kinds may take held, are each refused for now inside their own time limit with the code
/// the host refuses with; every place goes back, and the next dial is made.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_holders_that_ask_for_another_connection_are_refused_and_every_place_returns()
{
    use kr_protocol::error::ErrorCode;

    const HOLDERS: usize = 3;
    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_governed(&adopted, pairing(&[ActionRight::SessionView])).await;
    let device = phone.companion.device();
    let paired = device
        .host_in_use()
        .expect("the records read")
        .expect("a host in use");
    let host = paired.host_device_id;
    let places = companion_tauri::places::budget();
    let main_only = places.held_on(host);

    let mut holders = Vec::new();
    for _ in 0..HOLDERS {
        holders.push(
            Connection::paired(&device, &paired)
                .await
                .expect("a connection within the budget"),
        );
    }
    // The main link holds its place, and the other kinds may hold all but one more of the budget.
    let fillers_needed = companion_tauri::places::HOST_CONNECTIONS - 1 - HOLDERS;
    control.hold();
    let fillers: Vec<_> = (0..fillers_needed)
        .map(|_| {
            let (device, paired) = (Arc::clone(&device), paired.clone());
            tokio::spawn(async move { Connection::paired(&device, &paired).await })
        })
        .collect();
    held(&control, fillers_needed).await;
    assert_eq!(
        places.held_on(host),
        companion_tauri::places::HOST_CONNECTIONS,
        "every place is held"
    );

    let asks: Vec<_> = holders
        .iter()
        .map(|holder| tokio::time::timeout(WATCHDOG, holder.another()))
        .collect();
    for ask in futures_util::future::join_all(asks).await {
        let error = ask
            .expect("each holder is answered inside its own time limit")
            .expect_err("and refused");
        assert!(
            matches!(error, Unopened::BudgetFull),
            "refused for this computer's own budget: {error:?}"
        );
        assert_eq!(
            error.into_error().retry,
            kr_protocol::error::RetryCategory::Transient
        );
    }

    control.refuse(Some(ErrorCode::PermissionDenied));
    control.stop_holding();
    control.release_all();
    for filler in fillers {
        filler.await.expect("the dial ran").expect_err("refused");
    }
    drop(holders);
    places_held(host, main_only).await;
    control.refuse(None);
    Connection::paired(&device, &paired)
        .await
        .expect("the next dial is made");
    adopted.stop().await;
}

/// KR-REQ-19.08: the phone's main connection is reached again while dials of other kinds hold every
/// place they may take. The main link is the one connection without which the phone cannot reach the
/// host, so its reconnection is never held back by the others.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_the_main_link_reconnects_while_other_dials_hold_every_other_place() {
    use kr_protocol::error::ErrorCode;
    use tauri::Manager as _;

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_governed(&adopted, pairing(&[ActionRight::SessionView])).await;
    let companion = &phone.companion;
    let device = companion.device();
    let paired = device
        .host_in_use()
        .expect("the records read")
        .expect("a host in use");
    let host = paired.host_device_id;
    let places = companion_tauri::places::budget();

    // Every place the other kinds may take is held by a dial that is still being made.
    control.hold();
    let mut fillers = Vec::new();
    for _ in 1..companion_tauri::places::HOST_CONNECTIONS {
        let (device, paired) = (Arc::clone(&device), paired.clone());
        fillers.push(tokio::spawn(async move {
            Connection::paired(&device, &paired).await
        }));
        held(&control, fillers.len()).await;
    }
    assert_eq!(
        places.held_on(host),
        companion_tauri::places::HOST_CONNECTIONS,
        "every place is held"
    );
    control.stop_holding();

    // The main connection is lost; its place goes back, and the phone reconnects on it.
    let asked = control.asked();
    companion
        .app
        .state::<companion_tauri::AppState>()
        .connection()
        .expect("connected")
        .session()
        .close();
    tokio::time::timeout(WATCHDOG, async {
        while control.asked() == asked {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the main link is dialled again though every other place is held");
    reconnected(companion).await;

    control.refuse(Some(ErrorCode::PermissionDenied));
    control.release_all();
    for filler in fillers {
        filler.await.expect("the dial ran").expect_err("refused");
    }
    adopted.stop().await;
}

/// KR-REQ-19.08: a connection that was not opened says why, from where the cause is known. The host
/// refuses a connection it cannot take with an error of request identifier zero, which the session
/// keeps: that refusal is the host's bound and no other error is. The same code answering a request,
/// a host that does not answer, a refusal of the connection for another reason and this computer's
/// own budget are each told apart, and none is told as another.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_a_connection_that_was_not_opened_says_why() {
    use companion_tauri::connection::Asked;
    use kr_protocol::error::{ErrorCode, ProtocolError};
    use kr_protocol::method::Method;

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_governed(&adopted, pairing(&[ActionRight::SessionView])).await;
    let device = phone.companion.device();
    let host = device
        .host_in_use()
        .expect("the records read")
        .expect("a host in use");
    let dial = || async { Connection::paired(&device, &host).await.map(|_| ()) };

    // The host refuses the connection for its bound.
    control.refuse_the_connection(Some(ErrorCode::ResourceUnavailable));
    let cause = dial().await.expect_err("the host refused the connection");
    assert!(
        matches!(cause, Unopened::HostFull),
        "the host's bound, and not a refusal of a request: {cause:?}"
    );

    // The host refuses the connection for another reason: not its bound, so the connection is as
    // good as lost, with the host's own words as the reason.
    control.refuse_the_connection(Some(ErrorCode::PermissionDenied));
    let cause = dial().await.expect_err("the host refused the connection");
    assert!(
        cause.for_now() && !matches!(cause, Unopened::HostFull),
        "a refusal of the connection at admission for another reason is a connection lost: {cause:?}"
    );
    let answer = cause.into_error();
    assert_eq!(
        answer.code,
        ErrorCode::ResourceUnavailable,
        "a command that needed it is answered as a lost connection is"
    );
    assert!(
        answer.message.contains("the host refused the connection"),
        "the host's words are kept: {answer:?}"
    );
    control.refuse_the_connection(None);

    // The same code that the host's bound has, answering one request: a refusal of that request.
    control.refuse_request(Some((
        Method::HostInfo,
        ProtocolError::new(
            ErrorCode::ResourceUnavailable,
            "another session holds the work",
        ),
    )));
    let cause = dial().await.expect_err("the host refused the request");
    assert!(
        matches!(&cause, Unopened::Refused(Asked::HostInfo, error)
            if error.code == ErrorCode::ResourceUnavailable),
        "a request's own refusal is not the host's bound: {cause:?}"
    );
    control.refuse_request(None);

    // A host that does not answer.
    control.unreachable(true);
    let cause = dial().await.expect_err("the host was not reached");
    assert!(
        matches!(cause, Unopened::Unreached(_)),
        "a host that did not answer is not full: {cause:?}"
    );
    control.unreachable(false);
    adopted.stop().await;
}

/// A host says which release it is in its answer to `host.info`, and a connection that opens knows
/// how that fits this application's. A refusal for the host's own reason carries no fit, whatever
/// the host said of its release before it: a refusal of the opening after the host's answer, a
/// refusal of the question who the host is, and a refusal of the connection itself. A difference of
/// releases explains none of them (and a host at this build's level differs in none), and the fit
/// of one attempt is not read into the failure of the next.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_refusal_for_the_hosts_own_reason_carries_no_fit_whatever_the_host_said_of_its_release() {
    use companion_tauri::connection::Asked;
    use companion_tauri::fit::Fit;
    use kr_protocol::error::{ErrorCode, ProtocolError};
    use kr_protocol::method::Method;

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_governed(&adopted, pairing(&[ActionRight::SessionView])).await;
    let device = phone.companion.device();
    let host = device
        .host_in_use()
        .expect("the records read")
        .expect("a host in use");

    let opened = Connection::paired(&device, &host)
        .await
        .expect("the host opens a connection");
    assert_eq!(
        opened.fit(),
        Fit::Same,
        "a host of this build says its release, and it is at this build's level"
    );

    // The host answers who it is and then refuses to open the connection.
    control.refuse_request(Some((
        Method::SessionOpen,
        ProtocolError::new(ErrorCode::PermissionDenied, "not for you"),
    )));
    let cause = Connection::paired(&device, &host)
        .await
        .expect_err("the host refused the opening");
    assert!(
        matches!(&cause, Unopened::Refused(Asked::SessionOpen, _)),
        "{cause:?}"
    );
    assert_eq!(
        cause.fit(),
        Fit::Unknown,
        "a refusal for the host's own reason carries no fit, though the host had said its release"
    );
    control.refuse_request(None);

    // The host refuses to say who it is: it said nothing of its release.
    control.refuse_request(Some((
        Method::HostInfo,
        ProtocolError::new(ErrorCode::PermissionDenied, "not for you"),
    )));
    let cause = Connection::paired(&device, &host)
        .await
        .expect_err("the host refused to say who it is");
    assert!(
        matches!(&cause, Unopened::Refused(Asked::HostInfo, _)),
        "{cause:?}"
    );
    assert_eq!(
        cause.fit(),
        Fit::Unknown,
        "a refusal before the host says its release carries none, whatever the attempt before"
    );
    control.refuse_request(None);

    // The host refuses the connection itself.
    control.refuse_the_connection(Some(ErrorCode::ResourceUnavailable));
    let cause = Connection::paired(&device, &host)
        .await
        .expect_err("the host refused the connection");
    assert_eq!(cause.fit(), Fit::Unknown, "{cause:?}");
    control.refuse_the_connection(None);
    adopted.stop().await;
}

/// The answer of a host that says it is of `version` and whose `boot_identity`, a closed object,
/// carries a member that this build does not know, so that the whole answer cannot be read for its
/// shape.
fn host_info_of_a_release_with_a_member_unknown(
    answer: &kr_cbor::CanonicalValue,
    version: kr_protocol::hello::PackageVersion,
) -> kr_cbor::CanonicalValue {
    let boot = with_member(
        member(answer, "boot_identity"),
        "a_member_of_a_later_release",
        kr_cbor::CanonicalValue::text("unknown"),
    );
    with_member(
        &with_member(answer, "boot_identity", boot),
        "package_version",
        kr_cbor::to_canonical_value(&version).expect("a version encodes"),
    )
}

/// A host of another release answers `host.info` with an answer that this application cannot read:
/// a closed object in it carries a member that this build does not know. The host answered and its
/// answer was not read, so the open fails as unread, and it says as data how the releases fit,
/// whichever is the later. A host of this build's own level, answering the same, says nothing of
/// the releases. No other host and no later attempt reads that fit.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_host_of_another_level_whose_answer_cannot_be_read_fails_the_open_as_unread_with_the_fit()
{
    use companion_tauri::contact::{Cause, Outcome};
    use companion_tauri::fit::Fit;
    use kr_protocol::hello::PACKAGE_VERSION;
    use kr_protocol::method::Method;

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_governed(&adopted, pairing(&[ActionRight::SessionView])).await;
    let device = phone.companion.device();
    let host = device
        .host_in_use()
        .expect("the records read")
        .expect("a host in use");

    for (version, fit) in [
        (release_of_another_level(true), Fit::Newer),
        (release_of_another_level(false), Fit::Older),
    ] {
        control.change_the_answer_to(Method::HostInfo, move |answer| {
            host_info_of_a_release_with_a_member_unknown(answer, version)
        });
        let cause = Connection::paired(&device, &host)
            .await
            .expect_err("the answer cannot be read");
        assert!(matches!(cause, Unopened::Unread(_)), "{fit:?}: {cause:?}");
        assert_eq!(cause.fit(), fit, "the failure says how the releases fit");
        assert!(!cause.for_now(), "no wait mends a difference of levels");
        assert_eq!(
            Outcome::of(&cause),
            Outcome::Unread { version_fit: fit },
            "the host answered and its answer was not read: contact is not lost"
        );
        assert_eq!(Cause::of(&cause), Cause::Answered);
        let failure = cause.into_error();
        assert_eq!(
            failure.version_fit, fit,
            "the failure a command is answered with carries the fit as data"
        );
        assert_eq!(
            failure.user_action, "update",
            "{fit:?}: the advice to update rides with the fit"
        );
    }

    // The same answer from a host that says it is at this build's level, and from one that says
    // nothing of its release: the host answered and its answer was not read, and nothing says that
    // the releases are why the answer cannot be read, so the failure gives no advice.
    for said in [Some(PACKAGE_VERSION), None] {
        control.change_the_answer_to(Method::HostInfo, move |answer| {
            let unreadable = host_info_of_a_release_with_a_member_unknown(
                answer,
                said.unwrap_or(PACKAGE_VERSION),
            );
            if said.is_some() {
                unreadable
            } else {
                without_member(&unreadable, "package_version")
            }
        });
        let same = Connection::paired(&device, &host)
            .await
            .expect_err("the answer cannot be read");
        assert!(matches!(same, Unopened::Unread(_)), "{said:?}: {same:?}");
        assert_eq!(same.fit(), Fit::Unknown, "{said:?}: {same:?}");
        assert_eq!(
            Outcome::of(&same),
            Outcome::Unread {
                version_fit: Fit::Unknown
            },
            "{said:?}: {same:?}"
        );
        assert_eq!(Cause::of(&same), Cause::Answered, "{said:?}");
        assert_eq!(
            same.into_error().user_action,
            "nothing",
            "{said:?}: no fit rides, so no advice to update does"
        );
    }

    // The next attempt at the same host reads what the host says then.
    control.stop_changing_the_answers();
    let opened = Connection::paired(&device, &host)
        .await
        .expect("the host opens a connection once it answers what this build reads");
    assert_eq!(
        opened.fit(),
        Fit::Same,
        "a later attempt starts from what it reads"
    );
    adopted.stop().await;
}

/// What a host's answer is changed to, as the rig takes it.
type ChangeOfAnAnswer =
    Box<dyn Fn(&kr_cbor::CanonicalValue) -> kr_cbor::CanonicalValue + Send + Sync>;

/// A host of a later release answers `host.info` with something that this build cannot read, in
/// each of three forms: a text that a closed enumeration of this build does not have, a member of an
/// extension that was not negotiated beside its version, and a version of a form that this build
/// does not know. The host answered, so every one is an unread computer and never a lost one. The
/// first two say that the host is of a later release, because the version is taken from the answer
/// by itself and the failure is of the shape's class; the third says nothing of the releases, for
/// the version cannot be read.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_answer_of_a_later_release_that_this_build_cannot_read_leaves_the_computer_unread() {
    use companion_tauri::contact::{Cause, Outcome};
    use companion_tauri::fit::Fit;
    use kr_protocol::method::Method;

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_governed(&adopted, pairing(&[ActionRight::SessionView])).await;
    let device = phone.companion.device();
    let host = device
        .host_in_use()
        .expect("the records read")
        .expect("a host in use");
    let later = kr_cbor::to_canonical_value(&release_of_another_level(true)).expect("a version");

    let forms: [(&str, Fit, ChangeOfAnAnswer); 3] = [
        (
            "a text that an enumeration does not have",
            Fit::Newer,
            Box::new({
                let later = later.clone();
                move |answer| {
                    let shell = kr_cbor::to_canonical_value(&json!({
                        "mode": "a_mode_of_a_later_release",
                        "source": "default",
                    }))
                    .expect("a mode");
                    with_member(
                        &with_member(answer, "package_version", later.clone()),
                        "default_shell_mode",
                        shell,
                    )
                }
            }),
        ),
        (
            "a member of an extension that was not negotiated",
            Fit::Newer,
            Box::new({
                let later = later.clone();
                move |answer| {
                    let extension =
                        kr_cbor::to_canonical_value(&json!({ "level": 1 })).expect("a member");
                    with_member(
                        &with_member(answer, "package_version", later.clone()),
                        "org.example.thermal",
                        extension,
                    )
                }
            }),
        ),
        (
            "a version of a form that this build does not know",
            Fit::Unknown,
            Box::new(|answer| {
                with_member(
                    answer,
                    "package_version",
                    kr_cbor::CanonicalValue::text("9.9.9"),
                )
            }),
        ),
    ];
    for (what, fit, change) in forms {
        control.change_the_answer_to(Method::HostInfo, change);
        let cause = Connection::paired(&device, &host)
            .await
            .expect_err("the answer cannot be read");
        assert!(matches!(cause, Unopened::Unread(_)), "{what}: {cause:?}");
        assert_eq!(cause.fit(), fit, "{what}");
        assert_eq!(
            Outcome::of(&cause),
            Outcome::Unread { version_fit: fit },
            "{what}"
        );
        assert_eq!(Cause::of(&cause), Cause::Answered, "{what}");
        let failure = cause.into_error();
        assert_eq!(failure.version_fit, fit, "{what}");
        assert_eq!(
            failure.user_action,
            if fit == Fit::Unknown {
                "nothing"
            } else {
                "update"
            },
            "{what}: the advice to update rides only with a fit"
        );
    }
    control.stop_changing_the_answers();
    adopted.stop().await;
}

/// The host in use is answered, not read, after an open whose answer arrived and could not be read:
/// its state says unread, neither in contact nor lost, with how the releases fit only where the
/// difference explains it (a host at this build's level carries none; a later and an earlier
/// release do). A later open that reads the answer puts in contact back.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_host_in_use_is_unread_after_an_open_whose_answer_cannot_be_read() {
    use kr_protocol::hello::PACKAGE_VERSION;
    use kr_protocol::method::Method;

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_governed(&adopted, pairing(&[ActionRight::SessionView])).await;
    let companion = &phone.companion;
    let state = companion
        .call("connection_state", json!({}))
        .expect("the connection's state");
    assert_eq!(state["contact"]["state"], "in_contact", "{state}");

    // The host answers who it is with a member that this build does not know: as a host at this
    // build's own level, as a later one and as an earlier one.
    for (other_level, fit) in [
        (None, None),
        (Some(true), Some("newer")),
        (Some(false), Some("older")),
    ] {
        control.change_the_answer_to(Method::HostInfo, move |answer| {
            let version = other_level.map_or(PACKAGE_VERSION, release_of_another_level);
            host_info_of_a_release_with_a_member_unknown(answer, version)
        });
        control.end_live_connections();
        let state = tokio::time::timeout(through_rounds(2), async {
            loop {
                let state = companion
                    .call("connection_state", json!({}))
                    .expect("the connection's state");
                if state["connected"] == false
                    && state["reason"]
                        .as_str()
                        .is_some_and(|words| words.contains("does not know"))
                    && state.get("version_fit").and_then(Value::as_str) == fit
                {
                    return state;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("the open fails with the words of an answer that was not read");
        assert_eq!(state["contact"]["state"], "unread", "{fit:?}: {state}");
        assert_eq!(
            state["contact"].get("version_fit").and_then(Value::as_str),
            fit,
            "{fit:?}: {state}"
        );
    }

    // The host answers in a form that is read: in contact again.
    control.stop_changing_the_answers();
    reconnected(companion).await;
    let state = companion
        .call("connection_state", json!({}))
        .expect("the connection's state");
    assert_eq!(
        state["contact"]["state"], "in_contact",
        "an answer that was read says in contact: {state}"
    );
    adopted.stop().await;
}

/// An open asks the host who it is once, whether or not it can read the answer: the host's release
/// and the rest of the answer are read from the one answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_open_asks_the_host_who_it_is_once() {
    use kr_protocol::method::Method;

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_governed(&adopted, pairing(&[ActionRight::SessionView])).await;
    let device = phone.companion.device();
    let host = device
        .host_in_use()
        .expect("the records read")
        .expect("a host in use");

    let before = control.sent(Method::HostInfo);
    let opened = Connection::paired(&device, &host)
        .await
        .expect("the host opens a connection");
    assert_eq!(
        control.sent(Method::HostInfo) - before,
        1,
        "an open that succeeds asks once"
    );
    drop(opened);

    control.change_the_answer_to(Method::HostInfo, |answer| {
        host_info_of_a_release_with_a_member_unknown(answer, release_of_another_level(true))
    });
    let before = control.sent(Method::HostInfo);
    Connection::paired(&device, &host)
        .await
        .expect_err("the answer cannot be read");
    assert_eq!(
        control.sent(Method::HostInfo) - before,
        1,
        "an open whose answer cannot be read asks once"
    );
    adopted.stop().await;
}

/// Where the host says it is of another level than this build's, the open's failure says how the
/// releases fit only where data proves that the difference explains it: an answer that this build
/// cannot read for its shape, and the refusal of the opening as a method that an earlier host does
/// not offer. Every other end of the open says nothing of the releases: a refusal of the host's
/// own reason, an end the host made of the grant, a host that refused the connection or its
/// information, a stop of the lease, an answer whose bytes break a rule of the encoding, a transport
/// lost after the release was read, a result of the wrong kind, a time-out, and a host that was not
/// reached.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn only_the_ends_of_an_open_that_a_difference_of_levels_explains_carry_the_fit() {
    use companion_tauri::fit::Fit;
    use kr_client::organisation::LeaseStop;
    use kr_protocol::error::{ErrorCode, ProtocolError};
    use kr_protocol::method::Method;
    use kr_protocol::session::{SessionOpenResult, ShareEnd};

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_governed(&adopted, pairing(&[ActionRight::SessionView])).await;
    let device = phone.companion.device();
    let host = device
        .host_in_use()
        .expect("the records read")
        .expect("a host in use");
    let ended = kr_cbor::to_canonical_value(&SessionOpenResult::Ended {
        reason: ShareEnd::Revoked,
    })
    .expect("an answer that encodes");

    for (version, level) in [
        (release_of_another_level(false), Fit::Older),
        (release_of_another_level(true), Fit::Newer),
    ] {
        // Each row starts from a host that says its release, answers in full, and is not refused.
        let reset = |control: &LinkControl| {
            control.stop_changing_the_answers();
            control.refuse_request(None);
            control.refuse_the_connection(None);
            control.unreachable(false);
            control.change_the_answer_to(Method::HostInfo, move |answer| {
                with_member(
                    answer,
                    "package_version",
                    kr_cbor::to_canonical_value(&version).expect("a version encodes"),
                )
            });
        };
        let mut rows: Vec<(&str, Fit)> = Vec::new();
        let open = |what: &'static str| {
            let (device, host) = (Arc::clone(&device), host.clone());
            async move {
                let cause = Connection::paired(&device, &host)
                    .await
                    .expect_err("the open fails");
                (what, cause.fit())
            }
        };

        // The host does not offer the opening as a method: the one refusal that an earlier host's
        // lack explains.
        reset(&control);
        control.refuse_request(Some((
            Method::SessionOpen,
            ProtocolError::new(
                ErrorCode::PermissionDenied,
                kr_transport::actor::METHOD_NOT_AVAILABLE,
            ),
        )));
        let (what, fit) = open("the opening refused as a missing method").await;
        assert_eq!(
            fit,
            if level == Fit::Older {
                Fit::Older
            } else {
                Fit::Unknown
            },
            "{level:?}: {what}"
        );

        // A refusal of the host's own reason: an update does not mend it.
        reset(&control);
        control.refuse_request(Some((
            Method::SessionOpen,
            ProtocolError::new(ErrorCode::PermissionDenied, "this grant has been withdrawn"),
        )));
        rows.push(open("the opening refused for the host's reason").await);

        // The host answers that the grant has ended.
        reset(&control);
        control.change_the_answer_to(Method::SessionOpen, {
            let ended = ended.clone();
            move |_| ended.clone()
        });
        rows.push(open("the opening answered as ended").await);

        // The host refuses to say who it is: no release was said.
        reset(&control);
        control.refuse_request(Some((
            Method::HostInfo,
            ProtocolError::new(ErrorCode::PermissionDenied, "not for you"),
        )));
        rows.push(open("the information refused").await);

        // The host refuses the connection at its admission, with its bound and with another code.
        for code in [ErrorCode::ResourceUnavailable, ErrorCode::PermissionDenied] {
            reset(&control);
            control.refuse_the_connection(Some(code));
            rows.push(open("the connection refused at its admission").await);
        }

        // The transport is lost after the host said its release: the answer to the opening never
        // arrives.
        reset(&control);
        control.lose_the_answer_to(Some(Method::SessionOpen));
        rows.push(open("the transport lost after the release was read").await);
        control.lose_the_answer_to(None);

        // The host answers the opening with a result of the wrong kind: this build reads it as
        // unread, which says nothing of the releases when its shape is no shape of a later release.
        reset(&control);
        control.garble_the_answer_to(Some(Method::SessionOpen));
        rows.push(open("the opening answered with a result of the wrong kind").await);
        control.garble_the_answer_to(None);

        // The connection stops at the lease that the host needs of this device: a stop of the lease
        // is the organisation's or this device's account's, and no difference of releases explains
        // it.
        reset(&control);
        control.fail_presentation(Some(LeaseStop::SignIn));
        rows.push(open("a stop of the lease").await);
        control.fail_presentation(None);

        // The answer to the opening is made to fail with a decoder's error after an answer was
        // decoded, by the support's hook for the bytes' own rules. The row shows how the
        // application handles that failure: it says nothing of the releases, as the failure of
        // an encoding is no shape of a later release. It does not show the decoding of bad bytes:
        // a frame that breaks a byte rule ends the transport, and the host then reads as lost.
        reset(&control);
        control.break_the_bytes_of_the_answer_to(Some(Method::SessionOpen));
        rows.push(open("the opening answered with bytes that break a rule").await);
        control.break_the_bytes_of_the_answer_to(None);

        // The host does not answer the opening within the bound.
        if level == Fit::Newer {
            reset(&control);
            control.hold_next_request(Method::SessionOpen);
            rows.push(open("the opening not answered in time").await);
            control.release_request();
        }

        // The host is not reached.
        reset(&control);
        control.unreachable(true);
        rows.push(open("the host not reached").await);

        for (what, fit) in rows {
            assert_eq!(fit, Fit::Unknown, "{level:?}: {what}");
        }

        // The host answers the opening with a state that this build does not know: the answer
        // cannot be read for its shape, and the releases are why.
        reset(&control);
        control.change_the_answer_to(Method::SessionOpen, |answer| {
            with_member(
                answer,
                "state",
                kr_cbor::CanonicalValue::text("a_state_of_a_later_release"),
            )
        });
        let cause = Connection::paired(&device, &host)
            .await
            .expect_err("the answer cannot be read");
        assert!(matches!(cause, Unopened::Unread(_)), "{level:?}: {cause:?}");
        assert_eq!(cause.fit(), level);
    }
    control.stop_changing_the_answers();
    control.refuse_request(None);
    control.refuse_the_connection(None);
    control.unreachable(false);
    adopted.stop().await;
}

/// The list of sessions is the first read that a person meets after the connection opened. An
/// answer that this build cannot read for its shape, from a host of another level, fails with how
/// the releases fit, and the host in use says unread until a list is read; a list that reads says
/// nothing of them, and neither does a refusal.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_list_that_cannot_be_read_for_its_shape_says_how_the_releases_fit() {
    use kr_protocol::error::{ErrorCode, ProtocolError};
    use kr_protocol::method::Method;

    let adopted = Adopted::start(1).await;
    let control = LinkControl::new();
    // The host says it is of a later release from its first answer on, so the connection that the
    // phone opens at its pairing holds the fit.
    let version = release_of_another_level(true);
    control.change_the_answer_to(Method::HostInfo, move |answer| {
        with_member(
            answer,
            "package_version",
            kr_cbor::to_canonical_value(&version).expect("a version encodes"),
        )
    });
    let phone = unpaired_phone_controlled(&adopted.host, &control);
    pair_under(
        &phone,
        &adopted.host,
        &adopted.owner,
        pairing(&[ActionRight::SessionView]),
    )
    .await;
    connected(&phone.companion).await;
    let list = || {
        phone.companion.call(
            "session_list",
            json!({ "params": { "environment_id": null, "include_closed": false } }),
        )
    };

    // A difference of releases alone says nothing: the list reads.
    list().expect("a list that this build reads");

    // The host answers with a list that carries a member that this build does not know.
    control.change_the_answer_to(Method::SessionList, |answer| {
        with_member(
            answer,
            "a_member_of_a_later_release",
            kr_cbor::CanonicalValue::text("unknown"),
        )
    });
    let refused = list().expect_err("the list cannot be read");
    assert_eq!(refused["version_fit"], json!("newer"), "{refused}");
    assert_eq!(
        refused["user_action"],
        json!("update"),
        "the advice to update rides with the fit: {refused}"
    );
    assert_eq!(
        refused["message"],
        json!("the host's answer holds something that this application does not know"),
        "the words say what is true of the answer: {refused}"
    );
    // The host answered, so it is neither lost nor in contact: it is unread, with the fit.
    let state = phone
        .companion
        .call("connection_state", json!({}))
        .expect("the connection's state");
    assert_eq!(state["contact"]["state"], "unread", "{state}");
    assert_eq!(state["contact"]["version_fit"], "newer", "{state}");

    // The host answers with a session in a state that this build does not have: a text of a closed
    // enumeration, which is a shape of a later release as much as a member is.
    control.change_the_answer_to(Method::SessionList, |answer| {
        let kr_cbor::CanonicalValue::Array(sessions) = member(answer, "sessions") else {
            panic!("a list of sessions");
        };
        assert!(!sessions.is_empty(), "the host runs the session it lists");
        let later = sessions
            .iter()
            .map(|session| {
                with_member(
                    session,
                    "state",
                    kr_cbor::CanonicalValue::text("a_state_of_a_later_release"),
                )
            })
            .collect();
        with_member(answer, "sessions", kr_cbor::CanonicalValue::Array(later))
    });
    let refused = list().expect_err("the list cannot be read");
    assert_eq!(refused["version_fit"], json!("newer"), "{refused}");
    let state = phone
        .companion
        .call("connection_state", json!({}))
        .expect("the connection's state");
    assert_eq!(state["contact"]["state"], "unread", "{state}");
    assert_eq!(state["contact"]["version_fit"], "newer", "{state}");

    // A list that is read puts in contact back.
    control.stop_changing_the_answers();
    list().expect("a list that this build reads");
    let state = phone
        .companion
        .call("connection_state", json!({}))
        .expect("the connection's state");
    assert_eq!(state["contact"]["state"], "in_contact", "{state}");

    // A refusal of the list says nothing of the releases, though they differ.
    control.stop_changing_the_answers();
    control.refuse_request(Some((
        Method::SessionList,
        ProtocolError::new(ErrorCode::PermissionDenied, "not for you"),
    )));
    let refused = list().expect_err("the list is refused");
    assert!(refused.get("version_fit").is_none(), "{refused}");
    control.refuse_request(None);
    adopted.stop().await;
}

/// KR-REQ-19.08: the reserved place belongs to the main link that is current. A former main link
/// that something still holds, as a pending share's acceptance holds its connection, gives the
/// reservation up when a newer one is dialled: after a change of host and back, the new main link
/// reaches its connection at once with every other place held, and is not made to wait and refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_the_current_main_link_is_given_its_place_while_a_former_one_is_held() {
    use kr_protocol::error::ErrorCode;

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_governed(&adopted, pairing(&[ActionRight::SessionView])).await;
    let device = phone.companion.device();
    // A host this phone holds no connection to, so that every place on it is free; the dials reach
    // the governed link and never the real host.
    let mut elsewhere = device
        .host_in_use()
        .expect("the records read")
        .expect("a host in use");
    elsewhere.host_device_id = kr_protocol::ids::DeviceId::new(kr_ipc::new_uuid());
    let places = companion_tauri::places::budget();
    let others = companion_tauri::places::HOST_CONNECTIONS - 1;
    let dial = |main: bool| {
        let (device, elsewhere) = (Arc::clone(&device), elsewhere.clone());
        tokio::spawn(async move {
            if main {
                companion_tauri::places::as_the_main_link(Connection::paired(&device, &elsewhere))
                    .await
            } else {
                Connection::paired(&device, &elsewhere).await
            }
        })
    };

    control.hold();
    let fillers: Vec<_> = (0..others).map(|_| dial(false)).collect();
    held(&control, others).await;
    let former = dial(true);
    held(&control, others + 1).await;
    assert_eq!(
        places.held_on(elsewhere.host_device_id),
        companion_tauri::places::HOST_CONNECTIONS,
        "every place is held, the former main link's among them"
    );

    // The main link that replaces it reaches its connection with no wait, though the former one is
    // still held and every other place is held.
    let current = dial(true);
    held(&control, others + 2).await;
    assert_eq!(
        places.held_on(elsewhere.host_device_id),
        companion_tauri::places::HOST_CONNECTIONS + 1,
        "the former link is counted with the others while it is held"
    );

    control.refuse(Some(ErrorCode::PermissionDenied));
    control.stop_holding();
    control.release_all();
    for held_dial in fillers.into_iter().chain([former, current]) {
        held_dial.await.expect("the dial ran").expect_err("refused");
    }
    adopted.stop().await;
}

/// KR-REQ-19.08: every path that ends an opening stops its dial under way, and the dial's places go
/// back at once: a page that loads again leaves its openings, and a change of host ends them.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_a_reload_or_a_change_of_host_stops_the_dials_under_way() {
    use tauri::Manager as _;

    let adopted = Adopted::start(2).await;
    let first = adopted.workers[0].session_id;
    let second = adopted.workers[1].session_id;
    let (phone, control) = phone_governed(&adopted, pairing(&[ActionRight::SessionView])).await;
    let companion = &phone.companion;
    let host = host_of(companion);
    let places = companion_tauri::places::budget();
    let main_only = places.held_on(host);
    let state = companion.app.state::<companion_tauri::AppState>();
    let links = state.paired_links();

    control.hold();
    let before = [
        opening_call(companion, first, None, "before-1"),
        opening_call(companion, second, None, "before-2"),
    ];
    held_at_least(&control, 2).await;
    places_held_at_least(host, main_only + 2).await;
    assert_eq!(places.held_on(host), main_only + 2);

    // The page loads again: its openings are left, and the dials they were making stop where they
    // are, with their places.
    links.leave_all();
    for call in before {
        let stopped = tokio::time::timeout(STOPS_AT_ONCE, call)
            .await
            .expect("the dial of a reloaded page stops")
            .expect("the call ran")
            .expect("an answer");
        assert_eq!(stopped["state"], "superseded", "{stopped}");
    }
    assert_eq!(places.held_on(host), main_only, "every place went back");

    // The host changes: the same.
    let after = [
        opening_call(companion, first, None, "after-1"),
        opening_call(companion, second, None, "after-2"),
    ];
    held_at_least(&control, 4).await;
    places_held_at_least(host, main_only + 2).await;
    assert_eq!(places.held_on(host), main_only + 2);
    links.close_all();
    for call in after {
        let stopped = tokio::time::timeout(STOPS_AT_ONCE, call)
            .await
            .expect("the dial of a host that changed stops")
            .expect("the call ran")
            .expect("an answer");
        assert_eq!(stopped["state"], "superseded", "{stopped}");
    }
    assert_eq!(places.held_on(host), main_only, "every place went back");
    control.stop_holding();
    control.release_all();
    adopted.stop().await;
}

/// KR-REQ-19.08, KR-REQ-23.21: an upload's chunks go out on a data stream of the connection that
/// holds a place of this computer's budget, and the stream takes no place of its own: the budget
/// holds as many places on the host after the upload as before it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_an_upload_goes_out_on_a_data_stream_of_the_connection_that_holds_the_place() {
    use kr_client::chunks::ChunkRoute;
    use kr_client::uploads::{self, Held, Progress, Stage, Subject, Upload};
    use kr_protocol::limits::UPLOAD_CHUNK_LEN;
    use kr_protocol::scalars::DurationMs;
    use tauri::Manager as _;

    let adopted = Adopted::start(1).await;
    let rights = [ActionRight::SessionView, ActionRight::FilesUpload];
    let (phone, _control) = phone_governed(&adopted, pairing(&rights)).await;
    let companion = &phone.companion;
    let host = host_of(companion);
    let places = companion_tauri::places::budget();
    let held_before = places.held_on(host);
    let session = companion
        .app
        .state::<companion_tauri::AppState>()
        .session()
        .expect("the main connection");

    let route = ChunkRoute::network(&session, adopted.host.environment_id)
        .await
        .expect("the host takes an attachment stream from a connection that holds a place");
    let bytes: Vec<u8> = (0..2 * UPLOAD_CHUNK_LEN + 1_000)
        .map(|index| u8::try_from(index % 251).unwrap_or(0))
        .collect();
    let mut upload = Upload::new(
        Subject {
            environment_id: adopted.host.environment_id,
            session_id: None,
            device_id: None,
            declared_media_type: "application/octet-stream".to_owned(),
            original_file_name: "three.bin".to_owned(),
        },
        Box::new(Held::new(bytes.clone())),
    );
    let (progress, watching) = tokio::sync::watch::channel(Progress::default());
    let handle = tokio::time::timeout(
        WATCHDOG,
        uploads::send(
            &session,
            &route,
            &net_support::on_the_host(&adopted.host),
            &mut upload,
            DurationMs::new(60_000),
            &progress,
            &kr_client::uploads::NoJournal,
        ),
    )
    .await
    .expect("the upload ends")
    .expect("the upload is published");

    assert_eq!(handle.byte_len.get(), bytes.len() as u64);
    assert_eq!(watching.borrow().stage, Stage::Published);
    assert_eq!(
        places.held_on(host),
        held_before,
        "the upload's streams took no place"
    );
    drop(route);
    adopted.stop().await;
}

/// KR-REQ-19.08, KR-REQ-23.21: a data stream that is open takes no place, and it ends with the
/// connection that holds the place: after the connection is closed the stream is revoked, and no
/// stream opens through an opener that was taken before.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_19_08_a_data_stream_ends_with_the_connection_that_holds_the_place() {
    use kr_protocol::frame::{StreamHeader, StreamKind, StreamResource};
    use kr_protocol::ids::TransferId;
    use tauri::Manager as _;

    let adopted = Adopted::start(1).await;
    let rights = [ActionRight::SessionView, ActionRight::FilesUpload];
    let (phone, _control) = phone_governed(&adopted, pairing(&rights)).await;
    let companion = &phone.companion;
    let host = host_of(companion);
    let places = companion_tauri::places::budget();
    let held_before = places.held_on(host);
    let session = companion
        .app
        .state::<companion_tauri::AppState>()
        .session()
        .expect("the main connection");
    let transport = Arc::clone(session.transport());
    let opener = transport
        .stream_opener()
        .expect("a connection to a paired host has data streams");
    let header = StreamHeader {
        kind: StreamKind::AttachmentChunks,
        connection_id: transport.connection_id(),
        stream_id: Nullable::null(),
        resource: StreamResource {
            environment_id: adopted.host.environment_id,
            session_id: Nullable::null(),
            attachment_id: Nullable::null(),
            transfer_id: Nullable::some(TransferId::new(kr_protocol::scalars::Uuid::from_bytes(
                [9; 16],
            ))),
        },
    };

    let stream = opener
        .open(header.clone())
        .await
        .expect("a data stream opens on the connection that holds the place");
    assert!(!stream.is_revoked());
    assert_eq!(
        places.held_on(host),
        held_before,
        "an open stream takes no place"
    );

    transport.close();

    assert!(stream.is_revoked(), "the stream ended with its connection");
    tokio::time::timeout(WATCHDOG, opener.revoked())
        .await
        .expect("the streams of a closed connection are revoked");
    assert!(
        opener.open(header).await.is_err(),
        "no stream opens through an opener taken before the close"
    );
    drop(stream);
    adopted.stop().await;
}

/// What an upload's content waits for before it gives any chunk after the first, so that the
/// close of the connection can reach it between two chunks. The wait is for the case's release,
/// and its bound only turns a case that never releases into a failure.
#[derive(Debug, Default)]
struct ChunkGate {
    reached: std::sync::atomic::AtomicBool,
    released: std::sync::Mutex<bool>,
    letting_go: std::sync::Condvar,
}

impl ChunkGate {
    fn release(&self) {
        *self
            .released
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
        self.letting_go.notify_all();
    }
}

/// Lets the content go when the case ends, so that a case that fails before its own release does
/// not leave a thread of the runtime waiting.
struct Releasing(Arc<ChunkGate>);

impl Drop for Releasing {
    fn drop(&mut self) {
        self.0.release();
    }
}

/// Content that reads like [`kr_client::uploads::Held`] and holds at the second chunk.
#[derive(Debug)]
struct HeldAtTheSecondChunk {
    held: kr_client::uploads::Held,
    gate: Arc<ChunkGate>,
}

impl kr_client::uploads::Content for HeldAtTheSecondChunk {
    fn byte_len(&self) -> u64 {
        self.held.byte_len()
    }

    fn digest(&self) -> kr_protocol::scalars::Digest256 {
        self.held.digest()
    }

    fn read_at(&self, offset: u64, len: u64) -> kr_client::Result<Vec<u8>> {
        if offset > 0 {
            self.gate
                .reached
                .store(true, std::sync::atomic::Ordering::Release);
            let released = self
                .gate
                .released
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let (_released, wait) = self
                .gate
                .letting_go
                .wait_timeout_while(released, WATCHDOG, |released| !*released)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            assert!(!wait.timed_out(), "the case never let the content go");
        }
        self.held.read_at(offset, len)
    }
}

/// An upload that the close of its connection interrupts between two chunks, with an opener still
/// held, ends in an error and publishes nothing, and the opener that was taken before the close
/// refuses every open after it. The place that the close gives back is not read here: the main
/// link is kept by a task that dials again, and the budget holds other connections, so a count
/// read after the close moves with them. The cases beside `Placed` read it, on a connection that
/// nothing else holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_upload_that_the_close_of_its_connection_interrupts_ends_and_leaves_no_stream_to_open() {
    use kr_client::chunks::ChunkRoute;
    use kr_client::uploads::{self, Held, Progress, Stage, Subject, Upload};
    use kr_protocol::frame::{StreamHeader, StreamKind, StreamResource};
    use kr_protocol::ids::TransferId;
    use kr_protocol::limits::UPLOAD_CHUNK_LEN;
    use kr_protocol::scalars::DurationMs;
    use tauri::Manager as _;

    let adopted = Adopted::start(1).await;
    let rights = [ActionRight::SessionView, ActionRight::FilesUpload];
    let (phone, _control) = phone_governed(&adopted, pairing(&rights)).await;
    let companion = &phone.companion;
    let session = companion
        .app
        .state::<companion_tauri::AppState>()
        .session()
        .expect("the main connection");
    let transport = Arc::clone(session.transport());
    let opener = transport
        .stream_opener()
        .expect("a connection to a paired host has data streams");
    let route = ChunkRoute::network(&session, adopted.host.environment_id)
        .await
        .expect("the host takes an attachment stream from a connection that holds a place");

    let gate = Arc::new(ChunkGate::default());
    let _releasing = Releasing(Arc::clone(&gate));
    let bytes: Vec<u8> = (0..2 * UPLOAD_CHUNK_LEN + 1_000)
        .map(|index| u8::try_from(index % 251).unwrap_or(0))
        .collect();
    let upload = Upload::new(
        Subject {
            environment_id: adopted.host.environment_id,
            session_id: None,
            device_id: None,
            declared_media_type: "application/octet-stream".to_owned(),
            original_file_name: "three.bin".to_owned(),
        },
        Box::new(HeldAtTheSecondChunk {
            held: Held::new(bytes),
            gate: Arc::clone(&gate),
        }),
    );
    let target = net_support::on_the_host(&adopted.host);
    let (progress, watching) = tokio::sync::watch::channel(Progress::default());
    // The content waits on a thread of the runtime, so the upload is a task of its own.
    let sending = tokio::spawn({
        let session = Arc::clone(&session);
        async move {
            let mut upload = upload;
            let sent = uploads::send(
                &session,
                &route,
                &target,
                &mut upload,
                DurationMs::new(60_000),
                &progress,
                &kr_client::uploads::NoJournal,
            )
            .await;
            (sent, route)
        }
    });

    // The first chunk is acknowledged and the second is being read, with the route's lane and the
    // opener above both held.
    tokio::time::timeout(WATCHDOG, async {
        while !gate.reached.load(std::sync::atomic::Ordering::Acquire) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the upload reaches its second chunk");
    assert_eq!(
        watching.borrow().acknowledged_chunks,
        1,
        "the first chunk is acknowledged before the connection is closed"
    );

    transport.close();
    gate.release();
    let (sent, route) = tokio::time::timeout(WATCHDOG, sending)
        .await
        .expect("an upload on a closed connection ends")
        .expect("the upload's task ends");
    assert!(
        sent.is_err(),
        "an upload on a closed connection was published: {sent:?}"
    );
    assert_ne!(watching.borrow().stage, Stage::Published);
    tokio::time::timeout(WATCHDOG, opener.revoked())
        .await
        .expect("the streams of a closed connection are revoked");
    let header = StreamHeader {
        kind: StreamKind::AttachmentChunks,
        connection_id: transport.connection_id(),
        stream_id: Nullable::null(),
        resource: StreamResource {
            environment_id: adopted.host.environment_id,
            session_id: Nullable::null(),
            attachment_id: Nullable::null(),
            transfer_id: Nullable::some(TransferId::new(kr_protocol::scalars::Uuid::from_bytes(
                [9; 16],
            ))),
        },
    };
    assert!(
        opener.open(header).await.is_err(),
        "no stream opens through an opener taken before the close"
    );
    drop(route);
    adopted.stop().await;
}

/// KR-REQ-19.08: a choice that is refused, because the pairing it names is not the one this computer
/// holds, leaves the sessions a person has open on the host in use as they are: the link of an open
/// session stays and serves a command of its opening, and the owner's revision does not move.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_refused_choice_leaves_the_sessions_open_on_the_host_in_use() {
    use tauri::Manager as _;

    let adopted = Adopted::start(1).await;
    let session = adopted.workers[0].session_id;
    let (phone, _control) = phone_governed(&adopted, pairing(&[ActionRight::SessionView])).await;
    let companion = &phone.companion;
    let state = companion.app.state::<companion_tauri::AppState>();
    let reference = companion
        .call("pairing_view", json!({}))
        .expect("the pairing screen")["hosts"][0]["reference"]
        .as_str()
        .expect("a host")
        .to_owned();

    let opened = answered_within(opening_call(
        companion,
        session,
        None,
        "before-the-stale-choice",
    ))
    .await
    .expect("the host opens the session");
    assert_eq!(opened["state"], "open", "{opened}");
    assert_eq!(state.paired_links().opened(), 1, "the session is open");
    let before = state.contact_owner().revision();

    // The listing the choice was made from names another pairing with the same host.
    let mut stale = companion
        .device()
        .host_by_reference(&reference)
        .expect("the list is read")
        .expect("the pairing is listed");
    stale.device_id =
        kr_protocol::ids::DeviceId::new(kr_protocol::scalars::Uuid::from_bytes([42; 16]));
    let refused = companion_tauri::hosts::use_host(companion.app.handle(), stale).await;
    assert!(refused.is_err(), "the stale choice is refused");
    assert_eq!(
        state.contact_owner().revision(),
        before,
        "the refused choice made no revision"
    );
    assert_eq!(
        state.paired_links().opened(),
        1,
        "the refused choice left the open session's link as it was"
    );
    // A command of the same opening goes over the link that stayed: a link that is counted and
    // serves nothing would pass the count alone.
    companion
        .call(
            "session_agents",
            json!({ "sessionId": session.to_string(), "opening": "before-the-stale-choice" }),
        )
        .expect("the link that the refused choice left serves a command of its opening");
    assert_eq!(
        state.paired_links().opened(),
        1,
        "the command went over the link that stayed and opened no other"
    );
    adopted.stop().await;
}

/// KR-REQ-19.08: a choice that is refused still ends the act in the settle step. Where the file that
/// keeps the choice names no host, as an earlier file that a power loss brought back does, the
/// sessions a person has open on the host in use are let go: the link of an open session ends with
/// the keeper, and a command that needs the host in use finds none.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_refused_choice_lets_go_of_the_open_sessions_of_a_host_that_the_file_does_not_name() {
    use companion_tauri::device::UseRead;
    use companion_tauri::device::usefile::UseState;
    use tauri::Manager as _;

    let adopted = Adopted::start(1).await;
    let session = adopted.workers[0].session_id;
    let (phone, _control) = phone_governed(&adopted, pairing(&[ActionRight::SessionView])).await;
    let companion = &phone.companion;
    let state = companion.app.state::<companion_tauri::AppState>();
    let reference = companion
        .call("pairing_view", json!({}))
        .expect("the pairing screen")["hosts"][0]["reference"]
        .as_str()
        .expect("a host")
        .to_owned();
    let opened = answered_within(opening_call(
        companion,
        session,
        None,
        "before-the-earlier-file",
    ))
    .await
    .expect("the host opens the session");
    assert_eq!(opened["state"], "open", "{opened}");
    assert_eq!(state.paired_links().opened(), 1, "the session is open");
    let links = state.paired_links().generation();

    let UseRead::State(held) = companion.device().use_read() else {
        panic!("the file reads");
    };
    let none = UseState {
        in_use: None,
        seen: held.seen,
    };
    std::fs::write(phone.data.path().join("command-host"), none.to_bytes())
        .expect("the earlier file is back");

    // The listing the choice was made from names another pairing with the same host.
    let mut stale = companion
        .device()
        .host_by_reference(&reference)
        .expect("the list is read")
        .expect("the pairing is listed");
    stale.device_id =
        kr_protocol::ids::DeviceId::new(kr_protocol::scalars::Uuid::from_bytes([43; 16]));
    let refused = companion_tauri::hosts::use_host(companion.app.handle(), stale).await;
    assert!(refused.is_err(), "the stale choice is refused");
    assert_eq!(
        state.paired_links().opened(),
        0,
        "the step let go of the link of the open session"
    );
    assert!(
        state.paired_links().generation() > links,
        "the links' generation moved with the end of the choice"
    );
    assert!(
        matches!(companion.device().host_in_use(), Ok(None)),
        "the file names none"
    );
    // The doc says that a command finds none: a command of the opening that was let go is refused,
    // as the one of a forgotten host's screen is.
    companion
        .call(
            "session_agents",
            json!({ "sessionId": session.to_string(), "opening": "before-the-earlier-file" }),
        )
        .expect_err("the opening that was let go is no longer served");
    adopted.stop().await;
}

/// KR-REQ-19.08: a refused choice still ends the act in the settle step, and the step lets go of the
/// ambient link of a call that was answered as it does of the link of an open session. Where the file
/// that keeps the choice names no host, the ambient link that an answered call left stands no longer.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_refused_choice_lets_go_of_the_ambient_link_of_a_host_that_the_file_does_not_name() {
    use companion_tauri::device::UseRead;
    use companion_tauri::device::usefile::UseState;
    use tauri::Manager as _;

    let adopted = Adopted::start(1).await;
    let worker = &adopted.workers[0];
    worker.ask("one");
    let session = worker.session_id;
    let (phone, _control) = phone_governed(
        &adopted,
        pairing(&[ActionRight::SessionView, ActionRight::QuestionRespond]),
    )
    .await;
    let companion = &phone.companion;
    let state = companion.app.state::<companion_tauri::AppState>();
    let reference = companion
        .call("pairing_view", json!({}))
        .expect("the pairing screen")["hosts"][0]["reference"]
        .as_str()
        .expect("a host")
        .to_owned();
    answered_within(companion.start_call(
            "question_read",
            json!({
                "params": { "session_id": session.to_string(), "question_id": null, "include_resolved": false },
            }),
        )).await
        .expect("the call is answered");
    assert_eq!(
        state.paired_links().ambient(),
        1,
        "the answered call left its link"
    );
    let links = state.paired_links().generation();

    let UseRead::State(held) = companion.device().use_read() else {
        panic!("the file reads");
    };
    let none = UseState {
        in_use: None,
        seen: held.seen,
    };
    std::fs::write(phone.data.path().join("command-host"), none.to_bytes())
        .expect("the earlier file is back");

    // The listing the choice was made from names another pairing with the same host.
    let mut stale = companion
        .device()
        .host_by_reference(&reference)
        .expect("the list is read")
        .expect("the pairing is listed");
    stale.device_id =
        kr_protocol::ids::DeviceId::new(kr_protocol::scalars::Uuid::from_bytes([44; 16]));
    let refused = companion_tauri::hosts::use_host(companion.app.handle(), stale).await;
    assert!(refused.is_err(), "the stale choice is refused");
    assert_eq!(
        state.paired_links().ambient(),
        0,
        "the step let go of the ambient link"
    );
    assert!(
        state.paired_links().generation() > links,
        "the links' generation moved with the end of the choice"
    );
    adopted.stop().await;
}

/// KR-REQ-19.08: where the settle step cannot read the list of paired hosts, nothing says which host
/// is in use, so the step lets go of every link of the host that was: the link of an open session and
/// the ambient link of an answered call stand no longer, and a command of the opening that was let go
/// is refused. Both links stand before the step, and the decision that the step's end wakes waits at
/// the gate, so nothing but the step changes a link.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_list_that_cannot_be_read_at_the_step_lets_go_of_the_opened_and_the_ambient_link() {
    use companion_tauri::state::testing::ChoicePoint;
    use tauri::Manager as _;

    let adopted = Adopted::start(1).await;
    let worker = &adopted.workers[0];
    worker.ask("one");
    let session = worker.session_id;
    let (phone, _control) = phone_governed(
        &adopted,
        pairing(&[ActionRight::SessionView, ActionRight::QuestionRespond]),
    )
    .await;
    let companion = &phone.companion;
    let state = companion.app.state::<companion_tauri::AppState>();
    // The call that names no opening is made before the open: once a session is open, such a call
    // goes to the open session's link and adds no ambient one.
    answered_within(companion.start_call(
        "question_read",
        json!({
            "params": { "session_id": session.to_string(), "question_id": null, "include_resolved": false },
        }),
    ))
    .await
    .expect("the call is answered");
    let opened = answered_within(opening_call(
        companion,
        session,
        None,
        "before-the-list-is-spoiled",
    ))
    .await
    .expect("the host opens the session");
    assert_eq!(opened["state"], "open", "{opened}");
    assert_eq!(
        (
            state.paired_links().opened(),
            state.paired_links().ambient()
        ),
        (1, 1),
        "an open session and an answered call each stand on a link of their own"
    );
    let links = state.paired_links().generation();

    let decision = state.hold_the_choice_at(ChoicePoint::BeforeGate);
    let list = phone
        .data
        .path()
        .join(companion_tauri::device::HOSTS_DIRECTORY)
        .join("hosts.json");
    let aside = list.with_file_name("hosts.aside");
    std::fs::copy(&list, &aside).expect("the list is kept aside");
    std::fs::write(&list, b"this is not a list").expect("the list is spoiled");
    state.settle();

    assert_eq!(
        (
            state.paired_links().opened(),
            state.paired_links().ambient()
        ),
        (0, 0),
        "no link of the host stands where the list cannot be read"
    );
    assert!(
        state.paired_links().generation() > links,
        "the links' generation moved with the step"
    );
    assert!(
        state.paired_context().is_err(),
        "no command is routed while the choice is not known"
    );
    companion
        .call(
            "session_agents",
            json!({ "sessionId": session.to_string(), "opening": "before-the-list-is-spoiled" }),
        )
        .expect_err("the opening that was let go is no longer served");

    std::fs::rename(&aside, &list).expect("the list is back");
    decision.release();
    adopted.stop().await;
}

/// KR-REQ-19.08: a choice that is refused, because the pairing it names is not the one this computer
/// holds, leaves the ambient link of the host in use as it was, and a later call for the same session
/// goes over that link: the host is asked for no other connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_refused_choice_leaves_the_ambient_link_of_the_host_in_use_and_it_serves_a_call() {
    use tauri::Manager as _;

    let adopted = Adopted::start(1).await;
    let worker = &adopted.workers[0];
    worker.ask("one");
    let session = worker.session_id;
    let (phone, control) = phone_governed(
        &adopted,
        pairing(&[ActionRight::SessionView, ActionRight::QuestionRespond]),
    )
    .await;
    let companion = &phone.companion;
    let state = companion.app.state::<companion_tauri::AppState>();
    let reference = companion
        .call("pairing_view", json!({}))
        .expect("the pairing screen")["hosts"][0]["reference"]
        .as_str()
        .expect("a host")
        .to_owned();
    let read_questions = || {
        companion.start_call(
            "question_read",
            json!({
                "params": { "session_id": session.to_string(), "question_id": null, "include_resolved": false },
            }),
        )
    };
    answered_within(read_questions())
        .await
        .expect("the call is answered");
    assert_eq!(
        state.paired_links().ambient(),
        1,
        "the answered call left its link"
    );

    // The listing the choice was made from names another pairing with the same host.
    let mut stale = companion
        .device()
        .host_by_reference(&reference)
        .expect("the list is read")
        .expect("the pairing is listed");
    stale.device_id =
        kr_protocol::ids::DeviceId::new(kr_protocol::scalars::Uuid::from_bytes([45; 16]));
    let refused = companion_tauri::hosts::use_host(companion.app.handle(), stale).await;
    assert!(refused.is_err(), "the stale choice is refused");
    assert_eq!(
        state.paired_links().ambient(),
        1,
        "the refused choice left the ambient link as it was"
    );

    let asked = control.asked();
    answered_within(read_questions())
        .await
        .expect("the link that stayed serves a call");
    assert_eq!(
        control.asked(),
        asked,
        "the call went over the link that stayed and asked the host for no other connection"
    );
    assert_eq!(
        state.paired_links().ambient(),
        1,
        "the call used the link that stayed and made no other"
    );
    adopted.stop().await;
}

/// KR-REQ-19.08: the session links follow the pairing that the memory names. Where the keeper's choice
/// has ended and the memory still names the pairing, no choice ends in the step that reads a file
/// that names none, and the links of the open sessions go with the pairing all the same.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_memory_that_leaves_a_pairing_lets_go_of_its_links_though_no_choice_ends_in_the_step() {
    use companion_tauri::device::UseRead;
    use companion_tauri::device::usefile::UseState;
    use companion_tauri::state::testing::ChoicePoint;
    use tauri::Manager as _;

    let adopted = Adopted::start(1).await;
    let session = adopted.workers[0].session_id;
    let (phone, _control) = phone_governed(&adopted, pairing(&[ActionRight::SessionView])).await;
    let companion = &phone.companion;
    let state = companion.app.state::<companion_tauri::AppState>();
    let opened = answered_within(opening_call(
        companion,
        session,
        None,
        "before-the-memory-moves",
    ))
    .await
    .expect("the host opens the session");
    assert_eq!(opened["state"], "open", "{opened}");
    assert_eq!(state.paired_links().opened(), 1, "the session is open");

    // The keeper's choice ends and the file still names the pairing. The decision that the end wakes
    // waits at the gate, so nothing but the step below changes a link.
    let decision = state.hold_the_choice_at(ChoicePoint::BeforeGate);
    drop(state.contact_owner().end_choice_unless(None));
    assert!(
        matches!(companion.device().host_in_use(), Ok(Some(_))),
        "the memory still names the pairing"
    );
    assert_eq!(
        state.paired_links().opened(),
        1,
        "ending the keeper alone lets no link go"
    );
    // A command of the same opening goes over the link that stayed: a link that is counted and
    // serves nothing would pass the count alone.
    companion
        .call(
            "session_agents",
            json!({ "sessionId": session.to_string(), "opening": "before-the-memory-moves" }),
        )
        .expect("the link that stayed serves a command of its opening");
    let links = state.paired_links().generation();

    let UseRead::State(held) = companion.device().use_read() else {
        panic!("the file reads");
    };
    let none = UseState {
        in_use: None,
        seen: held.seen,
    };
    std::fs::write(phone.data.path().join("command-host"), none.to_bytes())
        .expect("the earlier file is back");
    state.settle();

    assert!(
        matches!(companion.device().host_in_use(), Ok(None)),
        "the memory follows the file"
    );
    assert_eq!(
        state.paired_links().opened(),
        0,
        "the step let go of the link of the open session: the memory left its pairing"
    );
    assert!(
        state.paired_links().generation() > links,
        "the links' generation moved with the memory"
    );
    companion
        .call(
            "session_agents",
            json!({ "sessionId": session.to_string(), "opening": "before-the-memory-moves" }),
        )
        .expect_err("the opening that was let go is no longer served");
    decision.release();
    adopted.stop().await;
}

/// KR-REQ-19.08: a session opened while a choice of host is still letting go of the sessions of the
/// host before keeps its link. The owner has accepted the choice and told the page, and only then is
/// the choice's cleanup let through: the opening waits for the choice to finish, and is admitted for
/// the host chosen, after the cleanup.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_session_opened_while_a_choice_is_cleaning_up_survives_the_cleanup() {
    use companion_tauri::state::testing::ChoicePoint;
    use tauri::Manager as _;

    let adopted = Adopted::start(1).await;
    let session = adopted.workers[0].session_id;
    let (phone, _control) = phone_governed(&adopted, pairing(&[ActionRight::SessionView])).await;
    let companion = &phone.companion;
    let state = companion.app.state::<companion_tauri::AppState>();
    let reference = companion
        .call("pairing_view", json!({}))
        .expect("the pairing screen")["hosts"][0]["reference"]
        .as_str()
        .expect("a host")
        .to_owned();
    let before = state.contact_owner().revision();

    // The host is chosen again, and the choice is held after the owner accepted it and before it
    // lets go of the sessions of the host before.
    let mut hold = state.hold_the_choice_at(ChoicePoint::BeforeCleanup);
    let choosing = companion.start_call("hosts_use", json!({ "reference": reference }));
    tokio::time::timeout(WATCHDOG, hold.reached())
        .await
        .expect("the choice reaches its cleanup");
    assert!(
        state.contact_owner().revision() > before,
        "the owner has accepted the choice, and the page is told it"
    );

    let mut asking = opening_call(companion, session, None, "after-the-choice");
    assert!(
        tokio::time::timeout(Duration::from_millis(300), &mut asking)
            .await
            .is_err(),
        "the opening waits for the choice to finish"
    );
    hold.release();
    answered_within(choosing).await.expect("the choice is made");
    let opened = answered_within(asking)
        .await
        .expect("the host opens the session");
    assert_eq!(opened["state"], "open", "{opened}");
    assert_eq!(
        state.paired_links().opened(),
        1,
        "the choice's cleanup did not close the link the opening made"
    );
    adopted.stop().await;
}

/// KR-REQ-19.08: an opening that replaces the session's earlier opening ends it as it is admitted,
/// under the choice gate: while a choice waits before the gate, the admission has already closed
/// the link of the earlier opening.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_opening_that_replaces_another_closes_the_earlier_link_as_it_is_admitted() {
    use companion_tauri::state::testing::ChoicePoint;
    use tauri::Manager as _;

    let adopted = Adopted::start(1).await;
    let session = adopted.workers[0].session_id;
    let (phone, control) = phone_governed(&adopted, pairing(&[ActionRight::SessionView])).await;
    let companion = &phone.companion;
    let state = companion.app.state::<companion_tauri::AppState>();
    let reference = companion
        .call("pairing_view", json!({}))
        .expect("the pairing screen")["hosts"][0]["reference"]
        .as_str()
        .expect("a host")
        .to_owned();
    let opened = answered_within(opening_call(companion, session, None, "the-first-opening"))
        .await
        .expect("the host opens the session");
    assert_eq!(opened["state"], "open", "{opened}");
    let closed = control.closed();

    // The choice waits before the gate, so the admission comes before its cleanup.
    let mut at_the_gate = state.hold_the_choice_at(ChoicePoint::BeforeGate);
    let choosing = companion.start_call("hosts_use", json!({ "reference": reference }));
    tokio::time::timeout(WATCHDOG, at_the_gate.reached())
        .await
        .expect("the choice reaches the gate");
    let admitted = state
        .under_the_choice_gate(|| state.paired_links().admit(session, "the-second-opening"))
        .expect("the second opening is admitted");
    assert!(
        control.closed() > closed,
        "the link of the earlier opening stands after the admission that replaced it"
    );
    at_the_gate.release();
    answered_within(choosing).await.expect("the choice is made");
    drop(admitted);
    adopted.stop().await;
}

/// KR-REQ-19.08: an opening that is let go before its dial is first polled answers that it was
/// superseded and asks for no connection to the host. The case first shows that the count can move:
/// the dial of an opening that stands counts one connection at the link on its first poll, and the
/// link holds it there. Then each round counts what an opening that was let go asked for, and fails
/// at the round that counts one. The rounds are many, so that a choice of the branch to poll first
/// by chance would ask for a connection in at least one of them.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_opening_that_is_let_go_before_its_dial_asks_for_no_connection() {
    use companion_tauri::standing::{Dial, SessionStanding, StandingEvent};
    use tauri::Manager as _;

    /// How many openings are let go before their dial, one after the other.
    const ROUNDS: usize = 64;

    let adopted = Adopted::start(1).await;
    let session = adopted.workers[0].session_id;
    let (phone, control) = phone_governed(&adopted, pairing(&[ActionRight::SessionView])).await;
    let companion = &phone.companion;
    let state = companion.app.state::<companion_tauri::AppState>();
    let context = state
        .paired_context()
        .expect("the host in use is known")
        .expect("a host is in use");
    let dial = Dial::new(context.device, context.host);
    let links = Arc::clone(state.paired_links());
    let asked = control.asked();
    // Each connection asked for from here is held at the link, so no opening reaches the host.
    control.hold();

    // An opening that stands is dialled: its first poll of the dial counts one connection.
    let admitted = state
        .under_the_choice_gate(|| links.admit(session, "the-opening-that-stands"))
        .expect("the opening is admitted");
    let dialling = {
        let links = Arc::clone(&links);
        let dial = dial.clone();
        tokio::spawn(async move {
            links
                .open(
                    &dial,
                    Arc::new(|_event: StandingEvent| {}),
                    session,
                    None,
                    "the-opening-that-stands",
                    admitted,
                )
                .await
        })
    };
    tokio::time::timeout(WATCHDOG, async {
        while control.asked() == asked {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the dial of an opening that stands asks for a connection");
    assert_eq!(
        control.asked(),
        asked + 1,
        "the first poll of a dial counts one connection at the link"
    );
    links.close_all();
    let standing = tokio::time::timeout(WATCHDOG, dialling)
        .await
        .expect("the opening that was let go answers within its bound")
        .expect("the opening's task ran")
        .expect("the opening is answered");
    assert_eq!(
        standing,
        SessionStanding::Superseded,
        "the dial that was held is let go with the opening"
    );
    let counted = control.asked();

    for round in 0..ROUNDS {
        let opening = format!("let-go-before-the-dial-{round}");
        let admitted = state
            .under_the_choice_gate(|| links.admit(session, &opening))
            .expect("the opening is admitted");
        links.close_all();
        let standing = tokio::time::timeout(
            WATCHDOG,
            links.open(
                &dial,
                Arc::new(|_event: StandingEvent| {}),
                session,
                None,
                &opening,
                admitted,
            ),
        )
        .await
        .unwrap_or_else(|_| panic!("round {round}: the opening answers within its bound"))
        .expect("the opening is answered");
        assert_eq!(standing, SessionStanding::Superseded, "round {round}");
        assert_eq!(
            control.asked(),
            counted,
            "round {round}: a connection was asked for to the host that the close let go"
        );
    }
    control.stop_holding();
    control.release_all();
    adopted.stop().await;
}

/// The numbers the managed worker's reader reports, as the page quotes them.
const PROMPT: u64 = net_support::worker::MANAGED_NUMBERS.prompt_generation;
const BUFFER: u64 = net_support::worker::MANAGED_NUMBERS.buffer_revision;

/// The reader of the managed session enters its primary prompt with an empty buffer.
async fn reader_enters_the_prompt(worker: &net_support::worker::Worker) {
    tokio::time::timeout(WATCHDOG, async {
        worker
            .reader()
            .await
            .enters_the_prompt()
            .await
            .expect("the reader enters");
    })
    .await
    .expect("the worker handled the prompt");
}

/// The reader answers the worker's next request for a fence, and the worker publishes it.
async fn reader_proves_a_fence(worker: &net_support::worker::Worker) {
    let published = tokio::time::timeout(WATCHDOG, async {
        worker
            .reader()
            .await
            .proves_a_fence()
            .await
            .expect("the reader answers")
    })
    .await
    .expect("the worker asked for a fence");
    assert!(
        matches!(published, kr_protocol::root::FencePublication::Published(_)),
        "the fence was withheld: {published:?}"
    );
}

/// What the worker asked the reader for while it handled everything sent before now.
async fn reader_requests_since(
    worker: &net_support::worker::Worker,
) -> Vec<kr_shell_integration::host::scripted::ToBridge> {
    tokio::time::timeout(WATCHDOG, async {
        worker
            .reader()
            .await
            .settled_seeing()
            .await
            .expect("the worker handled the events")
    })
    .await
    .expect("the worker handled the events")
}

fn asked_to_install(frames: &[kr_shell_integration::host::scripted::ToBridge]) -> bool {
    frames.iter().any(|frame| {
        matches!(
            frame,
            kr_shell_integration::host::scripted::ToBridge::Request { request, .. }
                if matches!(**request, kr_shell_integration::contract::requests::WorkerRequest::Launch(_))
        )
    })
}

/// A phone paired under `rights` whose screen `opening` is open on `session` and whose view,
/// publishing on `channel`, is showing.
async fn phone_viewing(
    adopted: &Adopted,
    rights: &[ActionRight],
    opening: &str,
    channel: u32,
) -> (Phone, String) {
    let phone = phone_under(adopted, pairing(rights)).await;
    let session = adopted.workers[0].session_id;
    open(&phone.companion, session, None, opening).expect("the session opens");
    let view = open_view(&phone.companion, session, opening, channel).expect("the view opens");
    phone
        .companion
        .state_where(channel, |state| state["state"] == "showing")
        .await;
    (phone, view)
}

/// The view takes the input, and the reader proves the fence the take asks for.
async fn view_takes_control_and_the_reader_proves_the_fence(
    adopted: &Adopted,
    phone: &Phone,
    view: &str,
    channel: u32,
) {
    let taking = phone.companion.start_call(
        "terminal_view_input",
        json!({ "view": view, "input": { "kind": "take", "number": 1 } }),
    );
    reader_proves_a_fence(&adopted.workers[0]).await;
    answered_within(taking).await.expect("the take is taken");
    phone
        .companion
        .state_where(channel, |state| state["control"]["state"] == "controlling")
        .await;
}

fn launch_surface(phone: &Phone, view: &str) -> Value {
    phone
        .companion
        .call("terminal_view_launch_surface", json!({ "view": view }))
        .expect("the launch surface is read")
}

/// A press of `arguments` quoting the prompt and the buffer given, started as the page starts it.
fn start_press(
    phone: &Phone,
    view: &str,
    arguments: &[&str],
    prompt: u64,
    buffer: u64,
) -> tokio::task::JoinHandle<Result<Value, Value>> {
    phone.companion.start_call(
        "terminal_view_launch",
        json!({ "view": view, "press": {
            "command": { "arguments": arguments },
            "expected_prompt_generation": prompt.to_string(),
            "expected_buffer_revision": buffer.to_string(),
        }}),
    )
}

/// KR-REQ-13.11: a phone reads a paired host's launch surface through its view, on the view's own
/// link, and sees the same states the host's own screen does. At a prompt with no fence nobody holds
/// the input and the editor is unverified for want of a fence; once the phone's view takes control
/// and the reader proves the fence, the surface says the input is held here and the editor verified
/// at the numbers the reader reported. A second phone's view of a share with the live screen is told
/// the input is held elsewhere.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_11_a_phone_reads_a_paired_hosts_launch_surface_through_its_view() {
    let adopted = Adopted::start_managed().await;
    let worker = &adopted.workers[0];
    let session = worker.session_id;
    reader_enters_the_prompt(worker).await;
    let (phone, view) = phone_viewing(
        &adopted,
        &[ActionRight::SessionView, ActionRight::TerminalInput],
        "launch-screen",
        61,
    )
    .await;

    let before = launch_surface(&phone, &view);
    assert_eq!(before["state"], "served", "{before}");
    assert_eq!(before["surface"]["input"], "free", "{before}");
    assert_eq!(
        before["surface"]["editor"]["state"], "unverified",
        "{before}"
    );
    assert_eq!(
        before["surface"]["editor"]["reason"], "no_fence",
        "{before}"
    );

    view_takes_control_and_the_reader_proves_the_fence(&adopted, &phone, &view, 61).await;
    let held = launch_surface(&phone, &view);
    assert_eq!(held["state"], "served", "{held}");
    assert_eq!(held["surface"]["input"], "held_here", "{held}");
    let editor = &held["surface"]["editor"];
    assert_eq!(editor["state"], "verified", "{held}");
    assert_eq!(editor["prompt_generation"], PROMPT.to_string(), "{held}");
    assert_eq!(editor["buffer_revision"], BUFFER.to_string(), "{held}");

    // A viewer share with the live screen draws the terminal and is told who holds the input.
    let mut grant = pairing(&[ActionRight::SessionView]);
    grant.session_selector = kr_protocol::grant::SessionSelector::None;
    let viewer = phone_under(&adopted, grant).await;
    let share = shared_with(
        &adopted,
        &viewer,
        session,
        RoleSelection {
            include_live_screen: true,
            ..RoleSelection::plain(SessionRole::Viewer)
        },
    )
    .await;
    open(
        &viewer.companion,
        session,
        Some(share.grant_id),
        "viewer-screen",
    )
    .expect("the share opens");
    let watching = open_view(&viewer.companion, session, "viewer-screen", 62).expect("opens");
    viewer
        .companion
        .state_where(62, |state| state["state"] == "showing")
        .await;
    let elsewhere = launch_surface(&viewer, &watching);
    assert_eq!(elsewhere["state"], "served", "{elsewhere}");
    assert_eq!(
        elsewhere["surface"]["input"], "held_elsewhere",
        "{elsewhere}"
    );
    adopted.stop().await;
}

/// KR-REQ-13.11: a phone presses a launch through its view on a paired host and the reader is asked
/// for exactly the vector pressed, at the prompt and the buffer the view read. The press travels
/// the existing device route: the view's link, the daemon, the worker. A vector with an empty
/// argument, an argument with a space and a Windows path reaches the reader unchanged.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_11_a_phone_presses_a_launch_through_its_view_on_a_paired_host() {
    let adopted = Adopted::start_managed().await;
    let worker = &adopted.workers[0];
    reader_enters_the_prompt(worker).await;
    let (phone, view) = phone_viewing(
        &adopted,
        &[ActionRight::SessionView, ActionRight::TerminalInput],
        "launch-screen",
        63,
    )
    .await;
    view_takes_control_and_the_reader_proves_the_fence(&adopted, &phone, &view, 63).await;
    let surface = launch_surface(&phone, &view);
    assert_eq!(
        surface["surface"]["editor"]["state"], "verified",
        "{surface}"
    );

    let vector = ["C:\\tools\\agent.exe", "--resume", "two words", ""];
    let pressing = start_press(&phone, &view, &vector, PROMPT, BUFFER);
    let asked = tokio::time::timeout(WATCHDOG, async {
        worker.reader().await.install_asked().await
    })
    .await
    .expect("the reader is asked")
    .expect("a request");
    assert_eq!(
        asked.command,
        kr_protocol::root::LaunchCommand::Arguments(
            vector.iter().map(|word| (*word).to_owned()).collect()
        )
    );
    assert_eq!(
        asked.expected_prompt_generation,
        kr_protocol::root::PromptGeneration::new(PROMPT)
    );
    assert_eq!(
        asked.expected_buffer_revision,
        kr_protocol::root::EditorBufferRevision::new(BUFFER)
    );
    worker
        .reader()
        .await
        .installs(&asked)
        .await
        .expect("the reader installs");
    let installed = pressing
        .await
        .expect("ran")
        .expect("the launch is installed");
    assert_eq!(
        installed["prompt_generation"],
        PROMPT.to_string(),
        "{installed}"
    );
    assert_eq!(
        installed["buffer_revision"],
        (BUFFER + 1).to_string(),
        "{installed}"
    );
    assert_eq!(worker.launches_received(), 1);
    adopted.stop().await;
}

/// KR-REQ-13.11: a quote that was read before the reader's prompt generation advanced installs
/// nothing when it is pressed through a paired view, although the reader has proved a fence at the
/// new generation since: the worker refuses it as `DRAFT_CONFLICT` and the reader is never asked.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_11_a_stale_quote_pressed_through_a_paired_view_installs_nothing() {
    let adopted = Adopted::start_managed().await;
    let worker = &adopted.workers[0];
    reader_enters_the_prompt(worker).await;
    let (phone, view) = phone_viewing(
        &adopted,
        &[ActionRight::SessionView, ActionRight::TerminalInput],
        "launch-screen",
        64,
    )
    .await;
    view_takes_control_and_the_reader_proves_the_fence(&adopted, &phone, &view, 64).await;
    let read = launch_surface(&phone, &view);
    assert_eq!(read["surface"]["editor"]["state"], "verified", "{read}");

    // The reader enters the next prompt and proves a fence at it, so a refusal by the state of the
    // earlier fence does not stand in for the refusal by the generation.
    worker.reader().await.numbers.prompt_generation = PROMPT + 1;
    tokio::time::timeout(WATCHDOG, async { worker.reader().await.enters().await })
        .await
        .expect("the reader enters")
        .expect("sent");
    reader_proves_a_fence(worker).await;

    let refused = start_press(&phone, &view, &["claude"], PROMPT, BUFFER)
        .await
        .expect("ran")
        .expect_err("the quote is a generation old");
    assert_eq!(code(&refused), "DRAFT_CONFLICT", "{refused}");
    assert!(
        !asked_to_install(&reader_requests_since(worker).await),
        "the reader was not asked to install"
    );
    assert_eq!(
        worker.launches_received(),
        1,
        "the press reached the worker once"
    );
    adopted.stop().await;
}

/// KR-REQ-13.11: a viewer share that carries no terminal input is refused a press at the daemon and
/// nothing reaches the worker: no `shell.launch` frame is sent to it and the reader is not asked.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_11_a_viewer_share_is_refused_the_press_and_nothing_reaches_the_worker() {
    let adopted = Adopted::start_managed().await;
    let worker = &adopted.workers[0];
    let session = worker.session_id;
    reader_enters_the_prompt(worker).await;
    let mut grant = pairing(&[ActionRight::SessionView]);
    grant.session_selector = kr_protocol::grant::SessionSelector::None;
    let phone = phone_under(&adopted, grant).await;
    let share = shared_with(
        &adopted,
        &phone,
        session,
        RoleSelection {
            include_live_screen: true,
            ..RoleSelection::plain(SessionRole::Viewer)
        },
    )
    .await;
    open(
        &phone.companion,
        session,
        Some(share.grant_id),
        "viewer-screen",
    )
    .expect("the share opens");
    let view = open_view(&phone.companion, session, "viewer-screen", 65).expect("opens");
    phone
        .companion
        .state_where(65, |state| state["state"] == "showing")
        .await;

    let refused = start_press(&phone, &view, &["claude"], PROMPT, BUFFER)
        .await
        .expect("ran")
        .expect_err("a viewer holds no terminal input");
    assert_eq!(code(&refused), "PERMISSION_DENIED", "{refused}");
    assert_eq!(
        worker.launches_received(),
        0,
        "no shell.launch frame reached the worker"
    );
    assert!(
        !asked_to_install(&reader_requests_since(worker).await),
        "the reader was not asked to install"
    );
    adopted.stop().await;
}

/// KR-REQ-13.11: a phone whose view is lost after the reader was asked to install, and before the
/// reader answered, is told the outcome is unknown and never that nothing was typed; the press is
/// not sent again by anything: the worker was sent one `shell.launch` and the reader was asked once.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_11_a_phone_whose_link_is_lost_after_the_reader_has_the_request_is_told_the_outcome_is_unknown()
 {
    use tauri::Manager as _;

    let adopted = Adopted::start_managed().await;
    let worker = &adopted.workers[0];
    reader_enters_the_prompt(worker).await;
    let (phone, view) = phone_viewing(
        &adopted,
        &[ActionRight::SessionView, ActionRight::TerminalInput],
        "launch-screen",
        66,
    )
    .await;
    view_takes_control_and_the_reader_proves_the_fence(&adopted, &phone, &view, 66).await;
    let surface = launch_surface(&phone, &view);
    assert_eq!(
        surface["surface"]["editor"]["state"], "verified",
        "{surface}"
    );

    let pressing = start_press(&phone, &view, &["claude"], PROMPT, BUFFER);
    let asked = tokio::time::timeout(WATCHDOG, async {
        worker.reader().await.install_asked().await
    })
    .await
    .expect("the reader is asked")
    .expect("a request");
    phone
        .companion
        .app
        .state::<companion_tauri::terminal::TerminalViews>()
        .lose_connection(&view);
    let told = pressing
        .await
        .expect("ran")
        .expect_err("the view was lost before the reader answered");
    assert_eq!(code(&told), "OUTCOME_UNKNOWN", "{told}");

    // The reader answers late. Nothing sends the press again.
    worker
        .reader()
        .await
        .installs(&asked)
        .await
        .expect("the reader installs");
    assert!(
        !asked_to_install(&reader_requests_since(worker).await),
        "the reader is asked no second time"
    );
    assert_eq!(worker.launches_received(), 1, "the press is not replayed");
    adopted.stop().await;
}

/// KR-REQ-13.11: a phone paired with `host.manage` lists the host's launch commands, and the list
/// is the one the owner saved at the machine, in its order with every argument exact. The same
/// phone is refused a save and a remove by its own application before anything is sent, and the
/// host's list is the same after. A phone that holds `session.view` and not `host.manage`, and a
/// device that holds a share of a session only, are told they may not read the list.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_11_a_phone_lists_the_hosts_launch_commands_and_is_refused_a_save_and_a_remove() {
    use kr_protocol::launch_commands::{
        NamedLaunch, ShellLaunchCommandsSaveParams, ShellLaunchCommandsSaveResult,
    };
    use kr_protocol::method::Method;
    use kr_protocol::scalars::U64;

    let adopted = Adopted::start(1).await;
    let session = adopted.workers[0].session_id;
    let mut owner = adopted.host.client().await;
    let mut revision = U64::ZERO;
    let mut saved = Vec::new();
    for (label, arguments) in [
        (
            "Claude Code",
            vec!["--resume", "two words", "", "C:\\tools\\agent.exe"],
        ),
        ("Codex", Vec::new()),
    ] {
        let command = NamedLaunch {
            label: label.to_owned(),
            program: "claude".to_owned(),
            arguments: arguments.into_iter().map(str::to_owned).collect(),
        };
        let answer: ShellLaunchCommandsSaveResult = net_support::pairing::mutate(
            adopted.host.environment_id,
            &mut owner,
            Method::ShellLaunchCommandsSave,
            &ShellLaunchCommandsSaveParams {
                expected_revision: revision,
                command: command.clone(),
            },
        )
        .await
        .expect("the owner saves at the machine");
        assert!(answer.applied && answer.changed, "{answer:?}");
        revision = answer.revision;
        saved.push(command);
    }

    let manager = phone_under(
        &adopted,
        pairing(&[ActionRight::HostManage, ActionRight::SessionView]),
    )
    .await;
    let listed = manager
        .companion
        .call("launch_commands_list", json!({}))
        .expect("the list is read");
    assert_eq!(listed["state"], "served", "{listed}");
    assert_eq!(
        listed["list"]["commands"],
        serde_json::to_value(&saved).expect("commands"),
        "the phone's list is the owner's: {listed}"
    );
    assert_eq!(listed["list"]["revision"], revision.to_string(), "{listed}");

    // The phone's own application refuses a change before it sends one, even with the right to
    // read; the host's list is as it was.
    let refused_save = manager
        .companion
        .call(
            "launch_commands_save",
            json!({
                "params": {
                    "expected_revision": revision.to_string(),
                    "command": { "label": "Phone", "program": "claude", "arguments": [] },
                },
                "subject": {},
            }),
        )
        .expect_err("a save is refused on a paired host");
    assert_eq!(
        code(&refused_save),
        "RESOURCE_UNAVAILABLE",
        "{refused_save}"
    );
    let refused_remove = manager
        .companion
        .call(
            "launch_commands_remove",
            json!({
                "params": { "expected_revision": revision.to_string(), "label": "Codex" },
                "subject": {},
            }),
        )
        .expect_err("a remove is refused on a paired host");
    assert_eq!(
        code(&refused_remove),
        "RESOURCE_UNAVAILABLE",
        "{refused_remove}"
    );
    let again = manager
        .companion
        .call("launch_commands_list", json!({}))
        .expect("the list is read again");
    assert_eq!(again, listed, "a refused change altered the host's list");

    // `session.view` without `host.manage` is told it may not read the list, and a share of one
    // session gives no right to it either.
    let viewer = phone_under(&adopted, pairing(&[ActionRight::SessionView])).await;
    let none = viewer
        .companion
        .call("launch_commands_list", json!({}))
        .expect("the read is answered");
    assert_eq!(none["state"], "refused", "{none}");
    let mut grant = pairing(&[ActionRight::SessionView]);
    grant.session_selector = kr_protocol::grant::SessionSelector::None;
    let sharing = phone_under(&adopted, grant).await;
    shared_with(
        &adopted,
        &sharing,
        session,
        RoleSelection::plain(SessionRole::Viewer),
    )
    .await;
    let shared = sharing
        .companion
        .call("launch_commands_list", json!({}))
        .expect("the read is answered");
    assert_eq!(shared["state"], "refused", "{shared}");
    adopted.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_ambient_call_skips_an_opening_of_another_pairing() {
    use companion_tauri::standing::Dial;
    use tauri::Manager as _;
    let adopted = Adopted::start(1).await;
    let session = adopted.workers[0].session_id;
    let phone = phone_under(&adopted, pairing(&[ActionRight::SessionView])).await;
    let companion = &phone.companion;
    let state = companion.app.state::<companion_tauri::AppState>();
    let links = state.paired_links();
    let device = companion.device();
    let mut record = device.host_in_use().expect("choice").expect("host");
    let dial = Dial::new(device.clone(), record.clone());
    let ambient = tokio::time::timeout(WATCHDOG, links.observe_ambient(&dial, session))
        .await
        .expect("bounded")
        .expect("ambient");
    let opened = answered_within(opening_call(companion, session, None, "screen"))
        .await
        .expect("open");
    assert_eq!(opened["state"], "open");
    let same = tokio::time::timeout(WATCHDOG, links.observe_ambient(&dial, session))
        .await
        .expect("bounded")
        .expect("same pairing");
    assert!(!ambient.same_as(&same));
    record.device_id = kr_protocol::ids::DeviceId::new(kr_ipc::new_uuid());
    let other = Dial::new(device, record);
    let different = tokio::time::timeout(WATCHDOG, links.observe_ambient(&other, session))
        .await
        .expect("bounded")
        .expect("other pairing");
    assert!(ambient.same_as(&different));
    adopted.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_step_closes_a_live_link_when_the_choice_ends_without_a_previous_pairing() {
    use companion_tauri::device::UseRead;
    use companion_tauri::standing::Dial;
    use companion_tauri::state::testing::ChoicePoint;
    use tauri::Manager as _;
    let adopted = Adopted::start(1).await;
    let session = adopted.workers[0].session_id;
    let phone = phone_under(&adopted, pairing(&[ActionRight::SessionView])).await;
    let companion = &phone.companion;
    let state = companion.app.state::<companion_tauri::AppState>();
    let device = companion.device();
    let record = device.host_in_use().expect("choice").expect("host");
    let reference = device.view().hosts[0].reference.clone();
    let UseRead::State(mut file) = device.use_read() else {
        panic!("the choice stands")
    };
    file.in_use = None;
    let path = phone.data.path().join("command-host");
    std::fs::write(&path, file.to_bytes()).expect("clear the choice");
    let handle = companion.app.handle().clone();
    tokio::time::timeout(
        WATCHDOG,
        support::on_thread(move || handle.state::<companion_tauri::AppState>().settle()),
    )
    .await
    .expect("bounded")
    .expect("settled");
    assert!(matches!(device.host_in_use(), Ok(None)));
    let mut hold = state.hold_the_choice_at(ChoicePoint::AfterCleanup);
    let choosing = companion.start_call("hosts_use", json!({"reference":reference}));
    tokio::time::timeout(WATCHDOG, hold.reached())
        .await
        .expect("first cleanup");
    assert!(matches!(device.host_in_use(), Ok(None)));
    std::fs::write(&path, "damaged").expect("damage the choice");
    let links = state.paired_links();
    let dial = Dial::new(device, record);
    let link = tokio::time::timeout(WATCHDOG, links.observe_ambient(&dial, session))
        .await
        .expect("bounded")
        .expect("live connection");
    assert_eq!(links.ambient(), 1);
    assert!(
        tokio::time::timeout(Duration::ZERO, link.closed())
            .await
            .is_err()
    );
    hold.release();
    answered_within(choosing)
        .await
        .expect("the choice completed");
    assert_eq!(links.ambient(), 0);
    assert!(tokio::time::timeout(WATCHDOG, link.closed()).await.is_ok());
    adopted.stop().await;
}

/// Both phone rows must see the same contact on a real opening, even though the
/// terminal has a second connection. Replacing only the first invalidates both quotes.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn both_phone_shortcut_rows_quote_the_opening_that_supplied_the_take() {
    use tauri::Manager as _;

    let adopted = Adopted::start_managed().await;
    let worker = &adopted.workers[0];
    let session = worker.session_id;
    reader_enters_the_prompt(worker).await;
    let opening = "shortcut-contact";
    let channel = 68;
    let (phone, view) = phone_viewing(
        &adopted,
        &[ActionRight::SessionView, ActionRight::TerminalInput],
        opening,
        channel,
    )
    .await;
    let paired_read = || {
        let chat = phone
            .companion
            .call(
                "launch_surface",
                json!({
                    "params":{"session_id":session}, "opening":opening
                }),
            )
            .expect("the opening serves the Chat offer");
        let terminal = launch_surface(&phone, &view);
        for read in [&chat, &terminal] {
            assert_eq!(read["state"], "served");
            let contact = read["contact"]
                .as_str()
                .expect("a paired contact")
                .parse::<kr_protocol::scalars::Uuid>()
                .unwrap();
            assert_ne!(contact, kr_protocol::scalars::Uuid::NIL);
            assert!(read["host_revision"].as_u64().is_some_and(|n| n > 0));
            assert!(read["session_revision"].is_u64());
            assert!(read["foreground"].is_u64());
        }
        assert_eq!(chat["contact"], terminal["contact"]);
        assert_eq!(chat["foreground"], terminal["foreground"]);
        assert_eq!(chat["session_revision"], terminal["session_revision"]);
        terminal
    };
    let first = paired_read();
    assert_eq!(first["surface"]["input"], "free");
    let taking=phone.companion.start_call("terminal_view_input",json!({
        "view":view,"input":{"kind":"take","number":1,"only_if_free":true,
            "expected_foreground":first["foreground"],"shortcut":1,"expected_contact":first["contact"]}
    }));
    reader_proves_a_fence(worker).await;
    answered_within(taking)
        .await
        .expect("the conditional take is accepted");
    phone
        .companion
        .state_where(channel, |state| {
            state["control"]["state"] == "controlling" && state["control"]["number"] == 1
        })
        .await;
    let held = paired_read();
    assert_eq!(held["contact"], first["contact"]);
    assert_eq!(held["surface"]["input"], "held_here");
    let editor = &held["surface"]["editor"];
    assert_eq!(editor["state"], "verified");
    let press =
        |attempt: u64| {
            phone.companion.start_call("terminal_view_launch",json!({
        "view":view,"press":{"command":{"arguments":["example"]},
            "expected_prompt_generation":editor["prompt_generation"],
            "expected_buffer_revision":editor["buffer_revision"],
            "expected_foreground":first["foreground"],"expected_contact":first["contact"],
            "expected_take":1,"shortcut":attempt}
    }))
        };
    let sent = press(1);
    let asked = tokio::time::timeout(WATCHDOG, async {
        worker.reader().await.install_asked().await
    })
    .await
    .expect("the worker received the launch")
    .expect("a request");
    assert_eq!(
        asked.command,
        kr_protocol::root::LaunchCommand::Arguments(vec!["example".to_owned()])
    );
    worker
        .reader()
        .await
        .installs(&asked)
        .await
        .expect("the reader installs once");
    answered_within(sent)
        .await
        .expect("the worker acknowledged the launch");
    assert_eq!(worker.launches_received(), 1);

    phone
        .companion
        .app
        .state::<companion_tauri::AppState>()
        .paired_links()
        .lose_connection(session);
    let loss = heard(&phone.companion, opening, |s| s["state"] == "reconnecting").await;
    let lost_at = loss["session_revision"].as_u64().unwrap();
    assert!(lost_at > first["session_revision"].as_u64().unwrap());
    heard(&phone.companion, opening, |s| s["state"] == "open").await;
    let fresh = paired_read();
    assert!(fresh["session_revision"].as_u64().unwrap() > lost_at);
    assert_ne!(first["contact"], fresh["contact"]);
    assert_eq!(first["foreground"], fresh["foreground"]);
    assert_eq!(fresh["surface"]["input"], "held_here");
    let refused = answered_within(press(2))
        .await
        .expect_err("the old contact cannot launch again");
    assert_eq!(code(&refused), "TERMINAL_UNAVAILABLE");
    assert_eq!(worker.launches_received(), 1);
    adopted.stop().await;
}
