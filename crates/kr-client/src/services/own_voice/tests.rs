//! Cases of the own-key provider, against a stand-in for OpenAI and a record in memory. Time is
//! paused, so a bound passes by the clock and never by waiting.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use kr_protocol::ids::{ActionId, DeviceId};
use kr_protocol::scalars::Uuid;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::stand_in::{
    CreateScript, HangupScript, MemoryLedger, StandIn, StaticKey, closed_event, created_body,
    not_found_body,
};
use super::*;
use crate::services::own_registry::RegistryState;

mod sideband;

const KEY: &str = "sk-test-sentinel-key-0001";

struct World {
    provider: OwnVoiceProvider,
    stand_in: StandIn,
    ledger: Arc<MemoryLedger>,
    keys: Arc<StaticKey>,
    /// The continuous clock a request's send limit is read on.
    continuous: kr_transport::clock::ManualClock,
}

fn fresh() -> World {
    world_with(|keys, _| keys)
}

/// A key source whose read takes `takes` on the continuous clock while it is armed, as a secret
/// store that is slow to answer does.
#[derive(Debug)]
struct SlowKey {
    keys: Arc<StaticKey>,
    clock: kr_transport::clock::ManualClock,
    takes: Duration,
    armed: Arc<std::sync::atomic::AtomicBool>,
}

impl OwnKeySource for SlowKey {
    fn key(&self) -> std::result::Result<Option<SecretText>, KeyUnreadable> {
        if self.armed.load(Ordering::SeqCst) {
            self.clock.advance(self.takes);
        }
        self.keys.key()
    }
}

/// A world whose provider reads its key from the source that `source` makes of the key store and
/// the continuous clock.
fn world_with(
    source: impl FnOnce(Arc<StaticKey>, kr_transport::clock::ManualClock) -> Arc<dyn OwnKeySource>,
) -> World {
    let stand_in = StandIn::new();
    let ledger = MemoryLedger::new();
    let keys = StaticKey::holding(Some(KEY));
    let registry = CallRegistry::new(ledger.clone());
    let continuous = kr_transport::clock::ManualClock::new();
    let provider = OwnVoiceProvider::new(
        ledger.clone(),
        registry,
        source(keys.clone(), continuous.clone()),
        Arc::new(stand_in.clone()),
        Arc::new(|| 1_700_000_000_000),
        Arc::new(continuous.clone()),
    );
    World {
        provider,
        stand_in,
        ledger,
        keys,
        continuous,
    }
}

fn fixture() -> Value {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/voice/gpt-live-1-session-create.json"
    );
    serde_json::from_slice(&std::fs::read(path).expect("the vendored request")).expect("json")
}

/// The device every call of these cases is made by.
fn device() -> String {
    DeviceId::new(Uuid::from_bytes([0xd1; 16])).to_string()
}

fn request(action: u8) -> VoiceSessionRequest {
    VoiceSessionRequest {
        offer_sdp: fixture()["offer"].as_str().expect("the offer").to_owned(),
        host_id: "host".to_owned(),
        duration_seconds: 300,
        reasoning_budget_minor: None,
        device_id: Some(device()),
        action_id: ActionId::new(Uuid::from_bytes([action; 16])),
        expected_rate_version: None,
        accepted_rate: None,
        send_by: None,
    }
}

async fn start(world: &World, action: u8) -> Result<VoiceStart> {
    let request = request(action);
    let attempt = world.provider.begin(&request).await?;
    world.provider.dispatch(attempt, &request).await
}

async fn started(world: &World) -> OwnSession {
    match start(world, 1).await.expect("a start") {
        VoiceStart::StartedOwn(own) => *own,
        other => panic!("a working start gave {other:?}"),
    }
}

fn states(world: &World) -> Vec<CallState> {
    world
        .ledger
        .rows()
        .expect("rows")
        .iter()
        .map(|row| row.state)
        .collect()
}

#[test]
fn a_call_is_created_with_the_pinned_request_and_the_offer_unchanged() {
    let fixture = fixture();
    let offer = fixture["offer"].as_str().expect("offer");
    assert_eq!(creation_body(offer), fixture["request"]);
    let hash: String = Sha256::digest(CONVERSATION_INSTRUCTIONS.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert_eq!(fixture["instructions_sha256"], json!(hash));
    assert_eq!(fixture["instructions"], json!(CONVERSATION_INSTRUCTIONS));
    assert_eq!(creation_body(offer)["transport"]["sdp"], json!(offer));
}

#[test]
fn the_production_transport_names_the_pinned_origin_and_a_testing_build_refuses_it() {
    assert_eq!(OPENAI_ORIGIN, "https://api.openai.com");
    let before = stand_in::TESTING_REFUSALS.load(Ordering::Relaxed);
    let refusal = connect_production(None).expect_err("a testing build refuses");
    assert!(refusal.to_string().contains("does not reach OpenAI"));
    assert_eq!(
        stand_in::TESTING_REFUSALS.load(Ordering::Relaxed),
        before + 1
    );
}

#[test]
fn the_six_commands_are_the_provider_schemas_commands_and_nothing_else() {
    let dir = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/voice/gpt-live-1/schemas/client/"
    );
    for command in VoiceCommand::ALL {
        let text = command.carries_text().then(|| "words".to_owned());
        let delegation = command.carries_text().then(|| "del_1".to_owned());
        let frame = VoiceContextFrame::new("id-1", *command, delegation, text).expect("frame");
        let written = command_json(&frame);
        let kind = written["type"].as_str().expect("type").to_owned();
        let schema: Value =
            serde_json::from_slice(&std::fs::read(format!("{dir}{kind}.json")).expect("schema"))
                .expect("json");
        assert_eq!(schema["properties"]["type"]["const"], json!(kind));
        let keys: Vec<&String> = written.as_object().expect("object").keys().collect();
        for required in schema["required"].as_array().expect("required") {
            assert!(
                keys.iter()
                    .any(|key| *key == required.as_str().expect("name"))
            );
        }
        for key in keys {
            assert!(
                schema["properties"].get(key).is_some(),
                "{kind} writes {key}"
            );
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_creation_that_is_unknown_keeps_its_row_with_no_id_and_a_refused_one_deletes_it() {
    let unknowns = [
        CreateScript::Lost,
        CreateScript::Answer(429, None),
        CreateScript::Answer(500, Some(b"x".to_vec())),
        CreateScript::Answer(503, None),
        CreateScript::Answer(201, Some(b"not json".to_vec())),
        CreateScript::Answer(201, Some(br#"{"session":{"id":"live_1"}}"#.to_vec())),
        CreateScript::Answer(201, None),
    ];
    for script in unknowns {
        let world = fresh();
        world.stand_in.script_create(script.clone());
        let outcome = start(&world, 1).await.expect("an answer");
        assert!(
            matches!(outcome, VoiceStart::CreationUnknown { .. }),
            "{script:?}"
        );
        let rows = world.ledger.rows().expect("rows");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].state, CallState::Creating);
        assert!(rows[0].provider_session_id.is_none());
        assert_eq!(world.stand_in.recorded().creates.len(), 1, "no retry");
        assert!(world.stand_in.recorded().hangups.is_empty());
    }
    for status in [400_u16, 401, 403, 404, 302] {
        for body in [Some(b"{}".to_vec()), None] {
            let world = fresh();
            world
                .stand_in
                .script_create(CreateScript::Answer(status, body));
            let VoiceStart::Refused(refusal) = start(&world, 1).await.expect("an answer") else {
                panic!("{status} is a refusal");
            };
            assert!(world.ledger.rows().expect("rows").is_empty(), "{status}");
            if status == 401 || status == 403 {
                assert_eq!(refusal.message, words::refused_with_this_key(status));
            } else {
                assert_eq!(refusal.message, words::not_accepted(status));
            }
            assert!(!refusal.message.contains(KEY));
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_working_start_records_the_id_proves_the_channel_and_a_second_start_is_a_conflict() {
    let world = fresh();
    let own = started(&world).await;
    assert_eq!(own.model, OPENAI_MODEL);
    assert_eq!(states(&world), [CallState::Open]);
    assert_eq!(
        world.ledger.rows().expect("rows")[0]
            .provider_session_id
            .as_deref(),
        Some("live_u1_stand_in")
    );
    let recorded = world.stand_in.recorded();
    assert_eq!(recorded.creates[0].0, KEY);
    assert_eq!(
        recorded.creates[0].1["transport"]["sdp"],
        fixture()["offer"]
    );
    let probe = &recorded.commands[0];
    assert_eq!(probe["type"], "session.input_audio.unmute");
    let control = world
        .provider
        .host_control(&own.call_id)
        .expect("a side channel");
    assert_eq!(control.state(), SidebandState::Ready);
    assert!(
        world
            .provider
            .call_is_open(&own.call_id)
            .await
            .expect("open")
    );
    // A second start from any device is refused and closes nothing.
    let refusal = start(&world, 2).await.expect_err("a conflict");
    assert_eq!(refusal.code(), ErrorCode::DraftConflict);
    let said = refusal.to_string();
    assert!(said.contains(&device()) && said.contains("not confirmed closed"));
    assert!(world.stand_in.recorded().hangups.is_empty());
    assert_eq!(states(&world), [CallState::Open]);
}

#[tokio::test(start_paused = true)]
async fn a_stop_marks_the_row_closed_before_it_is_deleted_and_hangs_up_only_when_closed_never_came()
{
    let world = fresh();
    let own = started(&world).await;
    world.provider.close(&own.call_id).await.expect("closed");
    assert!(world.ledger.rows().expect("rows").is_empty());
    assert!(
        world.stand_in.recorded().hangups.is_empty(),
        "closed was heard, so no hangup"
    );
    assert_eq!(world.provider.registry().state(), RegistryState::Idle);
    // The same with no closing event: the drain passes and the host hangs up.
    let world = fresh();
    world.stand_in.answer_close(false);
    let own = started(&world).await;
    world
        .provider
        .close(&own.call_id)
        .await
        .expect("closed by hangup");
    assert_eq!(world.stand_in.recorded().hangups.len(), 1);
    assert!(world.ledger.rows().expect("rows").is_empty());
    // And a hangup that is not a recognised closure leaves the row unresolved and says so.
    let world = fresh();
    world.stand_in.answer_close(false);
    world
        .stand_in
        .script_hangup(HangupScript::Answer(404, Some(Vec::new())));
    let own = started(&world).await;
    assert!(world.provider.close(&own.call_id).await.is_err());
    assert_eq!(states(&world), [CallState::Unresolved]);
    // A 404 whose body names another code is no closure either.
    let world = fresh();
    world.stand_in.answer_close(false);
    world
        .stand_in
        .script_hangup(HangupScript::Answer(404, Some(other_code_body())));
    let own = started(&world).await;
    assert!(world.provider.close(&own.call_id).await.is_err());
    assert_eq!(states(&world), [CallState::Unresolved]);
    // An empty 404 is not a closure; a 404 with the recorded code is.
    let world = fresh();
    world.stand_in.answer_close(false);
    world
        .stand_in
        .script_hangup(HangupScript::Answer(404, Some(not_found_body())));
    let own = started(&world).await;
    world
        .provider
        .close(&own.call_id)
        .await
        .expect("a recorded 404 is a closure");
}

/// A close of a call whose task has ended is answered by its row. A record that cannot be read is
/// not an empty record: the close is not confirmed, and nothing is hung up on a guess.
#[tokio::test(start_paused = true)]
async fn a_close_of_a_call_whose_task_ended_is_not_confirmed_by_a_record_that_cannot_be_read() {
    let world = fresh();
    world.stand_in.answer_close(false);
    world
        .stand_in
        .script_hangup(HangupScript::Answer(404, Some(Vec::new())));
    let own = started(&world).await;
    assert!(world.provider.close(&own.call_id).await.is_err());
    assert_eq!(states(&world), [CallState::Unresolved]);
    assert!(
        world.provider.host_control(&own.call_id).is_none(),
        "the call's task has ended"
    );
    let hangups = world.stand_in.recorded().hangups.len();
    world.ledger.failing("rows", true);
    let closed = world.provider.close(&own.call_id).await;
    world.ledger.failing("rows", false);
    assert!(
        closed.is_err(),
        "a record that cannot be read does not confirm a close"
    );
    assert_eq!(
        world.stand_in.recorded().hangups.len(),
        hangups,
        "no row was read, so none was tried again"
    );
    assert_eq!(states(&world), [CallState::Unresolved]);
}

#[tokio::test(start_paused = true)]
async fn readiness_needs_the_configuration_back_as_asked_and_the_probe_under_its_own_id() {
    // A configuration that came back different.
    let world = fresh();
    world.stand_in.send_started(false);
    let stand_in = world.stand_in.clone();
    let task = async { start(&world, 1).await.expect("an answer") };
    let sender = async {
        tokio::task::yield_now().await;
        stand_in.event(&json!({"type":"session.started","event_id":"e","session":{
            "id":"live_u1_stand_in","model":"gpt-live-1","status":"active","expires_at":1,
            "delegation":{"type":"client"},"store":true,
            "client":{"data_channel":{"allowed_client_events":[],"allowed_server_events":[]}}}}));
    };
    let (outcome, ()) = tokio::join!(task, sender);
    let VoiceStart::Refused(refusal) = outcome else {
        panic!("different configuration")
    };
    assert_eq!(refusal.reason, VoiceRefusalReason::ReadinessUnavailable);
    assert_eq!(
        world.stand_in.recorded().hangups.len(),
        1,
        "the session is hung up"
    );
    assert!(
        world.ledger.rows().expect("rows").is_empty(),
        "closed, then deleted"
    );
    // An acknowledgement under another id is not readiness.
    let world = fresh();
    world.stand_in.acknowledge(false);
    let stand_in = world.stand_in.clone();
    let task = async { start(&world, 1).await.expect("an answer") };
    let sender = async {
        tokio::task::yield_now().await;
        tokio::task::yield_now().await;
        stand_in.event(&json!({"type":"session.input_audio.unmuted","event_id":"e","client_event_id":"another"}));
    };
    let (outcome, ()) = tokio::join!(task, sender);
    assert!(matches!(outcome, VoiceStart::Refused(_)));
    // The failed hangup leaves the row unresolved.
    let world = fresh();
    world.stand_in.acknowledge(false);
    world.stand_in.script_hangup(HangupScript::Lost);
    let outcome = start(&world, 1).await.expect("an answer");
    assert!(matches!(outcome, VoiceStart::Refused(_)));
    assert_eq!(states(&world), [CallState::Unresolved]);
}

#[tokio::test(start_paused = true)]
async fn an_id_that_cannot_be_written_hangs_the_session_up_and_stays_unmarked_until_closed() {
    let world = fresh();
    world.ledger.failing("record_id", true);
    let outcome = start(&world, 1).await.expect("an answer");
    assert!(matches!(outcome, VoiceStart::Refused(_)));
    assert_eq!(world.stand_in.recorded().hangups.len(), 1);
    assert!(
        world.ledger.rows().expect("rows").is_empty(),
        "closed, then deleted"
    );
    let world = fresh();
    world.ledger.failing("record_id", true);
    world.stand_in.script_hangup(HangupScript::Lost);
    let _ = start(&world, 1).await.expect("an answer");
    assert_eq!(
        states(&world),
        [CallState::Creating],
        "it blocks until the owner forgets it"
    );
}

#[tokio::test(start_paused = true)]
async fn an_attempt_given_up_before_anything_was_sent_deletes_its_row_and_asks_nothing() {
    let world = fresh();
    let request = request(1);
    let attempt = world.provider.begin(&request).await.expect("begin");
    assert_eq!(states(&world), [CallState::Creating]);
    world.provider.abandon(attempt).await.expect("abandon");
    assert!(world.ledger.rows().expect("rows").is_empty());
    assert!(world.stand_in.recorded().creates.is_empty());
    assert_eq!(world.provider.registry().state(), RegistryState::Idle);
    // A dropped attempt does the same.
    let attempt = world.provider.begin(&request).await.expect("begin");
    drop(attempt);
    assert!(world.ledger.rows().expect("rows").is_empty());
    assert_eq!(world.provider.registry().state(), RegistryState::Idle);
}

/// A start whose limit is `seconds` after the continuous clock's present reading.
fn limited(world: &World, seconds: u64) -> VoiceSessionRequest {
    let mut limited = request(1);
    limited.send_by = world
        .continuous
        .now()
        .checked_add(Duration::from_secs(seconds));
    limited
}

/// The limit is read on the continuous clock, where tokio's own time stands still: a start whose
/// limit passed between the record and the request asks OpenAI for nothing, leaves no row and
/// frees the registry for the next start.
#[tokio::test(start_paused = true)]
async fn a_start_past_its_send_limit_asks_nothing_and_leaves_no_row() {
    let world = fresh();
    let request = limited(&world, 30);
    let attempt = world.provider.begin(&request).await.expect("begin");
    assert_eq!(states(&world), [CallState::Creating]);
    world.continuous.advance(Duration::from_secs(31));
    let refusal = world
        .provider
        .dispatch(attempt, &request)
        .await
        .expect_err("the limit passed before the request was written");
    assert_eq!(refusal.code(), ErrorCode::UpstreamUnavailable);
    assert!(
        world.stand_in.recorded().creates.is_empty(),
        "nothing was sent past the limit"
    );
    assert!(world.ledger.rows().expect("rows").is_empty());
    assert_eq!(world.provider.registry().state(), RegistryState::Idle);
    // The next start has all its time and is asked for once.
    let next = limited(&world, 30);
    let attempt = world.provider.begin(&next).await.expect("begin");
    let started = world
        .provider
        .dispatch(attempt, &next)
        .await
        .expect("a start inside its limit is sent");
    assert!(matches!(started, VoiceStart::StartedOwn(_)), "{started:?}");
    assert_eq!(world.stand_in.recorded().creates.len(), 1);
}

/// The limit is read after the key is, immediately before the request is written: a key store that
/// answers slowly can carry a start past its limit, and then nothing is sent. A check made only
/// before the key is read would let this start through.
#[tokio::test(start_paused = true)]
async fn a_start_whose_key_read_carries_it_past_its_send_limit_asks_nothing_and_leaves_no_row() {
    let armed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let world = world_with({
        let armed = Arc::clone(&armed);
        move |keys, clock| {
            Arc::new(SlowKey {
                keys,
                clock,
                takes: Duration::from_secs(31),
                armed,
            })
        }
    });
    let request = limited(&world, 30);
    let attempt = world.provider.begin(&request).await.expect("begin");
    let reads_at_begin = world.keys.reads();
    // The key store is slow only to the read that the request's creation makes.
    armed.store(true, Ordering::SeqCst);
    let refusal = world
        .provider
        .dispatch(attempt, &request)
        .await
        .expect_err("the key read took the start past its limit");
    assert_eq!(refusal.code(), ErrorCode::UpstreamUnavailable);
    assert_eq!(
        world.keys.reads(),
        reads_at_begin + 1,
        "the key was read before the limit was checked"
    );
    assert!(
        world.stand_in.recorded().creates.is_empty(),
        "nothing was sent past the limit"
    );
    assert!(world.ledger.rows().expect("rows").is_empty());
    assert_eq!(world.provider.registry().state(), RegistryState::Idle);
    // The same slow read inside a longer limit is sent.
    armed.store(false, Ordering::SeqCst);
    let next = limited(&world, 60);
    let attempt = world.provider.begin(&next).await.expect("begin");
    armed.store(true, Ordering::SeqCst);
    let started = world
        .provider
        .dispatch(attempt, &next)
        .await
        .expect("a start whose limit outlasts the key read is sent");
    assert!(matches!(started, VoiceStart::StartedOwn(_)), "{started:?}");
    assert_eq!(world.stand_in.recorded().creates.len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_start_that_a_removal_fenced_hangs_a_late_creation_up_with_the_original_key() {
    let world = fresh();
    world.stand_in.script_create(CreateScript::After(
        Duration::from_secs(10),
        Box::new(CreateScript::Answer(201, Some(created_body("live_late")))),
    ));
    let request = request(1);
    let attempt = world.provider.begin(&request).await.expect("begin");
    let provider = &world.provider;
    let dispatch = provider.dispatch(attempt, &request);
    let removal = async {
        tokio::time::sleep(Duration::from_secs(5)).await;
        let fence = provider.registry().fence().expect("a fence");
        assert_eq!(fence.before, RegistryState::Starting);
        let settled = provider.settle().await;
        provider.registry().unfence();
        settled
    };
    let (outcome, settled) = tokio::join!(dispatch, removal);
    let VoiceStart::Refused(refusal) = outcome.expect("an answer") else {
        panic!("a creation after the fence is refused");
    };
    assert_eq!(
        refusal.reason,
        VoiceRefusalReason::ProviderRefused,
        "the creation is refused where the fence is found, not let into readiness"
    );
    assert_eq!(refusal.message, words::SETTLING);
    assert_eq!(settled, Settled::LateSessionClosed);
    let hangups = world.stand_in.recorded().hangups;
    assert_eq!(hangups.len(), 1);
    assert_eq!(hangups[0].1, "live_late");
    assert_eq!(hangups[0].0, KEY, "the original key");
    assert!(
        world.ledger.rows().expect("rows").is_empty(),
        "no row for the late session"
    );
}

#[tokio::test(start_paused = true)]
async fn a_start_that_is_never_answered_settles_as_may_still_run() {
    let world = fresh();
    world.stand_in.script_create(CreateScript::After(
        Duration::from_secs(60),
        Box::new(CreateScript::Lost),
    ));
    let request = request(1);
    let attempt = world.provider.begin(&request).await.expect("begin");
    let provider = &world.provider;
    let dispatch = provider.dispatch(attempt, &request);
    let removal = async {
        tokio::time::sleep(Duration::from_secs(5)).await;
        let _fence = provider.registry().fence().expect("a fence");
        provider.settle().await
    };
    let (outcome, settled) = tokio::join!(dispatch, removal);
    assert!(matches!(
        outcome.expect("answer"),
        VoiceStart::CreationUnknown { .. }
    ));
    assert_eq!(settled, Settled::MayStillRun);
    assert_eq!(states(&world), [CallState::Creating]);
}

#[tokio::test(start_paused = true)]
async fn a_lost_side_channel_is_attached_again_under_a_higher_revision_and_a_close_after_closed_is_no_loss()
 {
    let world = fresh();
    let own = started(&world).await;
    let control = world.provider.host_control(&own.call_id).expect("control");
    assert_eq!(control.revision(), 1);
    world.stand_in.drop_socket();
    tokio::time::sleep(Duration::from_millis(1)).await;
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    assert_eq!(control.state(), SidebandState::Ready);
    assert_eq!(control.revision(), 2);
    assert_eq!(world.stand_in.recorded().attaches, 2);
    // A write under the old revision is stale.
    let frame = VoiceContextFrame::new(
        "w-1",
        VoiceCommand::Thinking,
        None,
        Some("hello".to_owned()),
    )
    .expect("frame");
    assert_eq!(
        control.write(1, frame.clone()).await,
        Err(WriteRefusal::Stale)
    );
    let acks = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&acks);
    control.listen(Arc::new(move |event| {
        seen.lock().expect("acks").push(event)
    }));
    assert_eq!(control.write(2, frame).await, Ok(()));
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    assert!(acks.lock().expect("acks").iter().any(|event| matches!(
        event, HostCallEvent::WriteAcknowledged { write_id } if write_id == "w-1")));
    // The provider says it closed; the socket closing after it is not a loss.
    world.stand_in.event(&closed_event("expired", None));
    world.stand_in.drop_socket();
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    assert_eq!(
        control.state(),
        SidebandState::Closed(SidebandEnd::ProviderClosed)
    );
    assert_eq!(
        world.stand_in.recorded().attaches,
        2,
        "no reattach after closed"
    );
    assert!(world.ledger.rows().expect("rows").is_empty());
    assert_eq!(world.provider.registry().state(), RegistryState::Idle);
}

#[tokio::test(start_paused = true)]
async fn a_channel_that_is_not_back_in_ten_seconds_has_its_call_hung_up() {
    let world = fresh();
    let own = started(&world).await;
    let control = world.provider.host_control(&own.call_id).expect("control");
    for _ in 0..80 {
        world.stand_in.fail_attach(AttachFault::Unavailable);
    }
    world.stand_in.drop_socket();
    tokio::time::sleep(Duration::from_secs(12)).await;
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    assert_eq!(
        control.state(),
        SidebandState::Closed(SidebandEnd::HostClosed)
    );
    assert_eq!(world.stand_in.recorded().hangups.len(), 1);
    assert!(world.ledger.rows().expect("rows").is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_delegation_is_heard_by_what_the_provider_announced_and_not_by_a_guess() {
    let world = fresh();
    let own = started(&world).await;
    let control = world.provider.host_control(&own.call_id).expect("control");
    assert_eq!(control.heard("del_1"), None);
    assert_eq!(
        control.heard_within("del_1", Duration::from_secs(5)).await,
        None
    );
    let announce = json!({"type":"session.delegation.created","event_id":"e","offset_ms":1234,
        "delegation":{"id":"del_1","type":"delegation","target":"client"}});
    let waiting = control.heard_within("del_1", Duration::from_secs(5));
    let sending = async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        world.stand_in.event(&announce);
    };
    let (heard, ()) = tokio::join!(waiting, sending);
    assert_eq!(heard, Some(1234));
}

#[tokio::test(start_paused = true)]
async fn no_transcript_audio_or_error_message_reaches_an_event_a_count_or_a_rendering() {
    let world = fresh();
    let own = started(&world).await;
    let control = world.provider.host_control(&own.call_id).expect("control");
    let events = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&events);
    control.listen(Arc::new(move |event| {
        seen.lock().expect("events").push(format!("{event:?}"))
    }));
    let secret = "SENTINEL-WORDS-SPOKEN";
    for event in [
        json!({"type":"session.input_transcript.delta","event_id":"e","delta":secret}),
        json!({"type":"session.output_transcript.delta","event_id":"e","delta":secret}),
        json!({"type":"session.usage.updated","event_id":"e","usage":{"seconds":1}}),
        json!({"type":"error","event_id":"e","error":{"type":"x","message":format!("{KEY} {secret}")}}),
        json!({"type":format!("unknown.{secret}"),"event_id":"e"}),
    ] {
        world.stand_in.event(&event);
    }
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    assert_eq!(world.provider.unknown_events(&own.call_id), Some(1));
    let shown = format!(
        "{:?} {:?} {:?} {:?}",
        events.lock().expect("events"),
        control,
        world.provider,
        own
    );
    assert!(!shown.contains(secret) && !shown.contains(KEY));
}

#[tokio::test(start_paused = true)]
async fn a_start_checks_what_it_can_before_it_writes_anything_and_a_standing_row_blocks() {
    let world = fresh();
    let mut long = request(1);
    long.duration_seconds = 1_801;
    assert!(world.provider.begin(&long).await.is_err());
    let mut rated = request(1);
    rated.expected_rate_version = Some("v1".to_owned());
    assert!(world.provider.begin(&rated).await.is_err());
    let mut bad = request(1);
    bad.offer_sdp = "o=nothing".to_owned();
    assert!(world.provider.begin(&bad).await.is_err());
    assert!(world.ledger.rows().expect("rows").is_empty());
    assert_eq!(world.provider.registry().state(), RegistryState::Idle);
    // No key: nothing is written.
    world.keys.set(None);
    let refusal = world.provider.begin(&request(1)).await.expect_err("no key");
    assert_eq!(refusal.code(), ErrorCode::HostNotConfigured);
    assert!(world.ledger.rows().expect("rows").is_empty());
    // A row from an earlier start blocks, and a closed one does not.
    world.keys.set(Some(KEY));
    let counter = AtomicU64::new(0);
    let _ = counter.fetch_add(1, Ordering::Relaxed);
    let _ = start(&world, 3).await.expect("an answer");
    world.provider.close("any").await.ok();
    let own = world.provider.begin(&request(4)).await;
    assert_eq!(own.expect_err("blocked").code(), ErrorCode::DraftConflict);
}

/// The lines of `source` that use the stand-in and sit in an item that does not carry exactly
/// `#[cfg(feature = "testing")]`. The item is the nearest enclosing one, found by indentation, and
/// its attributes are the ones directly above it: a `cfg(any(..))`, a `cfg_attr` and a `cfg(test)`
/// are not the gate.
fn ungated_stand_in_uses(source: &str) -> Vec<usize> {
    let lines: Vec<&str> = source.lines().collect();
    let indent = |line: &str| line.len() - line.trim_start().len();
    let starts_an_item = |line: &str| {
        let line = line.trim_start();
        let line = line.strip_prefix("pub(crate) ").unwrap_or(line);
        let line = line.strip_prefix("pub ").unwrap_or(line);
        let line = line.strip_prefix("async ").unwrap_or(line);
        [
            "fn ", "mod ", "impl", "static ", "const ", "use ", "struct ", "enum ",
        ]
        .iter()
        .any(|keyword| line.starts_with(keyword))
    };
    let mut found = Vec::new();
    for (at, line) in lines.iter().enumerate() {
        let code = line.split("//").next().unwrap_or_default();
        if !(code.contains("stand_in::") || code.contains("mod stand_in")) {
            continue;
        }
        let item = (0..=at)
            .rev()
            .find(|&before| {
                starts_an_item(lines[before])
                    && (before == at || indent(lines[before]) < indent(lines[at]))
            })
            .unwrap_or(at);
        let mut gated = false;
        let mut above = item;
        while above > 0 {
            above -= 1;
            let attribute = lines[above].trim();
            if attribute.starts_with("///") {
                continue;
            }
            if !attribute.starts_with("#[") {
                break;
            }
            if attribute == "#[cfg(feature = \"testing\")]" {
                gated = true;
            }
        }
        if !gated {
            found.push(at + 1);
        }
    }
    found
}

#[test]
fn the_working_path_is_compiled_only_under_the_testing_gate() {
    let base = concat!(env!("CARGO_MANIFEST_DIR"), "/src/services/");
    let product = std::fs::read_to_string(format!("{base}own_voice.rs")).expect("source");
    assert!(
        !product.contains("STAND_IN_MARKER"),
        "the marker is used by the stand-in alone"
    );
    assert_eq!(
        ungated_stand_in_uses(&product),
        Vec::<usize>::new(),
        "a use of the stand-in sits outside the testing gate"
    );
    let stand_in = std::fs::read_to_string(format!("{base}own_voice/stand_in.rs")).expect("source");
    assert!(stand_in.contains("black_box(STAND_IN_MARKER)"));
}

#[test]
fn the_gate_check_finds_a_use_whatever_cfg_surrounds_it() {
    let gated = "#[cfg(feature = \"testing\")]\nfn f() {\n    stand_in::X;\n}\n";
    assert!(ungated_stand_in_uses(gated).is_empty());
    for plant in [
        "fn f() {\n    stand_in::X;\n}\n",
        "#[cfg(any(feature = \"testing\", test))]\nfn f() {\n    stand_in::X;\n}\n",
        "#[cfg_attr(feature = \"testing\", allow(dead_code))]\nfn f() {\n    stand_in::X;\n}\n",
        "#[cfg(test)]\nfn f() {\n    stand_in::X;\n}\n",
        "#[cfg(not(feature = \"testing\"))]\npub mod stand_in;\n",
    ] {
        assert_eq!(ungated_stand_in_uses(plant).len(), 1, "{plant}");
    }
}

fn stored(world: &World, byte: u8, state: CallState, session: Option<&str>) {
    world.ledger.put(super::super::own_call::CallRow {
        call: NewCall {
            call_id: format!("call-{byte}"),
            attempt_id: format!("attempt-{byte}"),
            action_id: ActionId::new(Uuid::from_bytes([byte; 16])),
            device_id: device(),
            asked_ms: 1_000,
            closes_at_ms: 2_000,
        },
        state,
        provider_session_id: session.map(str::to_owned),
        provider_expires_ms: None,
        closed_ms: (state == CallState::Closed).then_some(1),
    });
}

#[tokio::test(start_paused = true)]
async fn a_removal_closes_each_stored_call_with_the_key_and_says_what_stands_afterwards() {
    // A call that OpenAI confirms closed is marked and deleted, and nothing stands.
    let world = fresh();
    stored(&world, 1, CallState::Open, Some("live_a"));
    stored(&world, 2, CallState::Closed, Some("live_b"));
    assert_eq!(
        world.provider.close_stored_calls().await,
        StoredCalls::NoneLeft
    );
    assert!(world.ledger.rows().expect("rows").is_empty());
    let hangups = world.stand_in.recorded().hangups;
    assert_eq!(hangups.len(), 1, "a closed row needs no request");
    assert_eq!(hangups[0], (KEY.to_owned(), "live_a".to_owned()));
    // A creation never learned has nothing to hang up, and the key stays.
    let world = fresh();
    stored(&world, 3, CallState::Creating, None);
    assert_eq!(
        world.provider.close_stored_calls().await,
        StoredCalls::OnlyCreating
    );
    assert!(world.stand_in.recorded().hangups.is_empty());
    // A hangup that is not confirmed leaves the call unresolved and the key kept.
    let world = fresh();
    stored(&world, 4, CallState::Open, Some("live_c"));
    world.stand_in.script_hangup(HangupScript::Lost);
    assert_eq!(
        world.provider.close_stored_calls().await,
        StoredCalls::NotConfirmed
    );
    assert_eq!(states(&world), [CallState::Unresolved]);
    // With no key held nothing is confirmed.
    let world = fresh();
    stored(&world, 5, CallState::Open, Some("live_d"));
    world.keys.set(None);
    assert_eq!(
        world.provider.close_stored_calls().await,
        StoredCalls::NotConfirmed
    );
    assert!(world.stand_in.recorded().hangups.is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_reconcile_closes_stored_calls_that_no_live_call_owns_and_deletes_closed_rows_without_a_request()
 {
    let world = fresh();
    stored(&world, 1, CallState::Closed, Some("live_a"));
    stored(&world, 2, CallState::Open, Some("live_b"));
    stored(&world, 3, CallState::Creating, None);
    world.provider.reconcile().await;
    assert_eq!(states(&world), [CallState::Creating]);
    assert_eq!(world.stand_in.recorded().hangups.len(), 1);
    // An empty 404 is no closure: the call is unresolved, and the doctor names the command.
    let world = fresh();
    stored(&world, 4, CallState::Open, Some("live_c"));
    world
        .stand_in
        .script_hangup(HangupScript::Answer(404, Some(Vec::new())));
    world.provider.reconcile().await;
    assert_eq!(states(&world), [CallState::Unresolved]);
    // A 404 whose body names another code is no closure either.
    let world = fresh();
    stored(&world, 4, CallState::Open, Some("live_c"));
    world
        .stand_in
        .script_hangup(HangupScript::Answer(404, Some(other_code_body())));
    world.provider.reconcile().await;
    assert_eq!(states(&world), [CallState::Unresolved]);
    // A mark that cannot be written keeps the row's earlier state.
    let world = fresh();
    stored(&world, 5, CallState::Open, Some("live_d"));
    world.ledger.failing("record_closed", true);
    world.provider.reconcile().await;
    assert_eq!(states(&world), [CallState::Open]);
}

#[tokio::test(start_paused = true)]
async fn a_reconcile_at_start_refuses_starts_while_it_runs_and_leaves_the_registry_idle_after() {
    let world = fresh();
    stored(&world, 1, CallState::Open, Some("live_a"));
    world.provider.reconcile_at_start().await;
    assert!(world.ledger.rows().expect("rows").is_empty());
    assert_eq!(world.provider.registry().state(), RegistryState::Idle);
    assert_eq!(world.stand_in.recorded().hangups.len(), 1);
    // A removal that holds the fence closes its own calls: the start pass does nothing then.
    let world = fresh();
    stored(&world, 2, CallState::Open, Some("live_b"));
    let fence = world.provider.registry().fence().expect("a fence");
    assert_eq!(fence.before, RegistryState::Idle);
    world.provider.reconcile_at_start().await;
    assert!(world.stand_in.recorded().hangups.is_empty());
    assert_eq!(world.provider.registry().state(), RegistryState::Settling);
    // While the fence stands, a start is told the approved sentence.
    let refusal = world
        .provider
        .begin(&request(3))
        .await
        .expect_err("a start during a settle");
    assert!(refusal.to_string().contains(words::SETTLING));
}

#[tokio::test(start_paused = true)]
async fn a_start_stays_open_until_its_caller_has_published_the_call() {
    let world = fresh();
    let own = started(&world).await;
    let provider = &world.provider;
    let begun = Instant::now();
    let publishing = async {
        tokio::time::sleep(Duration::from_secs(5)).await;
        provider.start_published(&own.call_id);
    };
    let settling = async {
        let _fence = provider.registry().fence().expect("a fence");
        provider.settle().await
    };
    let (settled, ()) = tokio::join!(settling, publishing);
    assert_eq!(settled, Settled::NothingStarting);
    assert!(
        Instant::now() - begun >= Duration::from_secs(5),
        "the settle waited for the publication"
    );
}

#[tokio::test(start_paused = true)]
async fn a_late_session_a_fence_finds_keeps_its_id_and_its_row_when_the_hangup_is_not_confirmed() {
    let world = fresh();
    world.stand_in.script_create(CreateScript::After(
        Duration::from_secs(10),
        Box::new(CreateScript::Answer(201, Some(created_body("live_late")))),
    ));
    world.stand_in.script_hangup(HangupScript::Lost);
    let request = request(1);
    let attempt = world.provider.begin(&request).await.expect("begin");
    let provider = &world.provider;
    let dispatch = provider.dispatch(attempt, &request);
    let removal = async {
        tokio::time::sleep(Duration::from_secs(5)).await;
        let _fence = provider.registry().fence().expect("a fence");
        provider.settle().await
    };
    let (_, settled) = tokio::join!(dispatch, removal);
    assert_eq!(settled, Settled::MayStillRun);
    let rows = world.ledger.rows().expect("rows");
    assert_eq!(rows.len(), 1, "the late session keeps its row");
    assert_eq!(rows[0].state, CallState::Unresolved);
    assert_eq!(rows[0].provider_session_id.as_deref(), Some("live_late"));
    assert_eq!(
        provider.close_stored_calls().await,
        StoredCalls::NoneLeft,
        "a later removal closes it with the same key"
    );
}

#[tokio::test(start_paused = true)]
async fn a_fence_during_readiness_reports_what_the_hangup_came_to() {
    for (script, expected) in [
        (HangupScript::Lost, Settled::MayStillRun),
        (HangupScript::Answer(200, None), Settled::LateSessionClosed),
    ] {
        let world = fresh();
        world.stand_in.acknowledge(false);
        world.stand_in.script_hangup(script);
        let request = request(1);
        let attempt = world.provider.begin(&request).await.expect("begin");
        let provider = &world.provider;
        let dispatch = provider.dispatch(attempt, &request);
        let removal = async {
            tokio::time::sleep(Duration::from_secs(3)).await;
            let _fence = provider.registry().fence().expect("a fence");
            provider.settle().await
        };
        let (outcome, settled) = tokio::join!(dispatch, removal);
        assert!(matches!(
            outcome.expect("an answer"),
            VoiceStart::Refused(_)
        ));
        assert_eq!(settled, expected);
    }
}

#[tokio::test(start_paused = true)]
async fn only_a_session_closed_the_profile_defines_closes_the_call() {
    let world = fresh();
    let own = started(&world).await;
    let control = world.provider.host_control(&own.call_id).expect("control");
    world.stand_in.event(&json!({ "type": "session.closed" }));
    turns().await;
    assert_eq!(
        control.state(),
        SidebandState::Ready,
        "a bare type is not a closure"
    );
    assert_eq!(world.provider.unknown_events(&own.call_id), Some(1));
    world.stand_in.event(&json!({
        "type": "session.closed", "event_id": "e1", "reason": "expired",
        "session": { "id": "live_1", "model": "gpt-live-1", "status": "active", "expires_at": 1 },
        "usage": { "seconds": 3 },
    }));
    turns().await;
    assert_eq!(
        control.state(),
        SidebandState::Closed(SidebandEnd::ProviderClosed)
    );
    assert!(world.stand_in.recorded().hangups.is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_start_that_sent_nothing_or_was_refused_marks_its_row_closed_before_deleting_it() {
    let world = fresh();
    world.ledger.failing("delete", true);
    world
        .stand_in
        .script_create(CreateScript::Answer(401, None));
    let _ = start(&world, 1).await.expect("an answer");
    assert_eq!(
        states(&world),
        [CallState::Closed],
        "a closed row blocks nothing"
    );
    let request = request(2);
    let attempt = world
        .provider
        .begin(&request)
        .await
        .expect("a closed row blocks nothing");
    drop(attempt);
    assert_eq!(
        world.provider.registry().state(),
        RegistryState::Idle,
        "the abandoned attempt released the registry"
    );
}

#[tokio::test(start_paused = true)]
async fn a_slot_a_normal_end_leaves_is_not_told_by_a_later_settle() {
    let world = fresh();
    world.stand_in.script_create(CreateScript::Lost);
    let outcome = start(&world, 1).await.expect("an answer");
    assert!(matches!(outcome, VoiceStart::CreationUnknown { .. }));
    assert_eq!(
        world.provider.settle().await,
        Settled::NothingStarting,
        "the unanswered start left a row, and no slot for a removal to tell again"
    );
    assert_eq!(states(&world), [CallState::Creating]);
}

/// Every command the provider counts goes through the call's one pace, the readiness probe
/// among them, and a refused write names the moment the next may go; a frame whose JSON is over
/// the most one message takes is refused at the writer.
#[tokio::test(start_paused = true)]
async fn every_counted_command_meets_one_pace_and_a_frame_over_the_limit_is_refused_at_the_writer()
{
    let world = fresh();
    let own = started(&world).await;
    let control = world
        .provider
        .host_control(&own.call_id)
        .expect("a side channel");
    let thinking = |id: &str| {
        VoiceContextFrame::new(id, VoiceCommand::Thinking, None, Some("x".to_owned()))
            .expect("a frame")
    };
    let burst = usize::try_from(crate::services::voice::VOICE_CONTEXT_BURST).expect("a count");
    let mut admitted = 0;
    loop {
        match control.write(1, thinking(&format!("w-{admitted}"))).await {
            Ok(()) => admitted += 1,
            Err(WriteRefusal::Rate) => break,
            other => panic!("a write is admitted or meets the pace: {other:?}"),
        }
        assert!(admitted <= burst, "the pace stops the writes");
    }
    assert_eq!(
        admitted,
        burst - 1,
        "the readiness probe was counted against the burst"
    );
    assert!(control.next_write_at().is_some());
    let mute = VoiceContextFrame::new("m-1", VoiceCommand::Mute, None, None).expect("a frame");
    assert_eq!(
        control.write(1, mute.clone()).await,
        Err(WriteRefusal::Rate),
        "a mute meets the pace the appends hold the call to"
    );

    let timings = crate::services::voice_control::ControlTimings::default();
    tokio::time::advance(timings.burst_window + Duration::from_secs(1)).await;
    assert_eq!(control.next_write_at(), None);
    assert_eq!(control.write(1, mute).await, Ok(()));

    let long = VoiceContextFrame::new(
        "long-1",
        VoiceCommand::Thinking,
        Some("d".repeat(5_000)),
        Some("x".to_owned()),
    )
    .expect("a frame");
    assert_eq!(
        control.write(1, long).await,
        Err(WriteRefusal::TooLarge),
        "the writer refuses a message over the limit"
    );
}

/// K6 and K15 at the mapping the transport makes: a status the exchange kept decides the class of
/// the creation and of the hangup, whatever became of the answer's body.
#[test]
fn a_status_kept_across_a_failed_body_decides_the_class_of_the_creation_and_of_the_hangup() {
    let kept = |status: u16| {
        reply_of(Ok(crate::services::http::StatusAnswer {
            status,
            body: Err(ClientError::refusal(
                ErrorCode::OutcomeUnknown,
                Shown::said("the answer's body did not arrive"),
            )),
        }))
    };
    for status in [400_u16, 401, 403, 404, 302] {
        assert_eq!(
            classify_creation(&kept(status)),
            Creation::Refused { status },
            "a refusing status is a refusal whatever the body did"
        );
    }
    for status in [201_u16, 429, 500, 503] {
        assert_eq!(
            classify_creation(&kept(status)),
            Creation::Unknown,
            "an unreadable success and a status that asks to wait keep the row"
        );
    }
    assert!(
        closure_recognised(&kept(200)),
        "a hangup that answered 200 is confirmed whatever the body did"
    );
    assert!(
        !closure_recognised(&kept(404)),
        "a 404 with no body is not a recognised closure"
    );
}

/// The elapsed time of a bound read off the paused clock. Every bound a case reads is written
/// out in seconds beside it, as the requirement states it, and is not read from the constant that
/// implements it.
fn within(took: Duration, bound: Duration, margin: Duration) -> bool {
    took >= bound && took <= bound + margin
}

#[tokio::test(start_paused = true)]
async fn a_creation_that_is_never_answered_is_given_up_when_the_dispatch_bound_and_its_margin_have_passed()
 {
    let world = fresh();
    world.stand_in.script_create(CreateScript::Held(
        Arc::new(tokio::sync::Notify::new()),
        Box::new(CreateScript::Lost),
    ));
    let begun = Instant::now();
    let outcome = start(&world, 1).await.expect("an answer");
    assert!(matches!(outcome, VoiceStart::CreationUnknown { .. }));
    let took = begun.elapsed();
    assert!(
        within(took, Duration::from_secs(15), Duration::from_millis(500)),
        "the dispatch bound decides: {took:?}"
    );
    assert_eq!(states(&world), [CallState::Creating]);
}

#[tokio::test(start_paused = true)]
async fn a_readiness_that_gets_no_acknowledgement_gives_up_at_its_own_bound_and_hangs_the_call_up()
{
    let world = fresh();
    world.stand_in.acknowledge(false);
    let begun = Instant::now();
    let outcome = start(&world, 1).await.expect("an answer");
    assert!(matches!(outcome, VoiceStart::Refused(_)));
    let took = begun.elapsed();
    assert!(
        within(took, Duration::from_secs(10), Duration::from_millis(100)),
        "readiness has its own ten seconds: {took:?}"
    );
    assert_eq!(world.stand_in.recorded().hangups.len(), 1);
    assert!(world.ledger.rows().expect("rows").is_empty());
}

#[tokio::test(start_paused = true)]
async fn readiness_has_only_what_is_left_of_the_creation_window_when_the_creation_took_long() {
    let world = fresh();
    world.stand_in.acknowledge(false);
    let request = request(1);
    let begun = Instant::now();
    let attempt = world.provider.begin(&request).await.expect("begin");
    tokio::time::sleep(Duration::from_secs(25)).await;
    let outcome = world
        .provider
        .dispatch(attempt, &request)
        .await
        .expect("an answer");
    assert!(matches!(outcome, VoiceStart::Refused(_)));
    let took = begun.elapsed();
    assert!(
        within(took, Duration::from_secs(30), Duration::from_millis(100)),
        "the whole start ends with the window, not ten seconds after the answer: {took:?}"
    );
    assert_eq!(world.stand_in.recorded().hangups.len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_hangup_that_is_never_answered_is_given_up_after_the_hangup_bound() {
    let world = fresh();
    world.stand_in.script_hangup(HangupScript::Held(
        Arc::new(tokio::sync::Notify::new()),
        Box::new(HangupScript::Lost),
    ));
    let begun = Instant::now();
    assert!(!world.provider.cleanup_hangup("live_never").await);
    let took = begun.elapsed();
    assert!(
        within(took, Duration::from_secs(15), Duration::from_millis(500)),
        "the hangup bound decides: {took:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_session_closed_while_the_call_awaits_readiness_ends_the_creation_at_once_with_nothing_hung_up()
 {
    let world = fresh();
    world.stand_in.close_at_attach(true);
    let begun = Instant::now();
    let outcome = start(&world, 1).await.expect("an answer");
    assert!(matches!(outcome, VoiceStart::Refused(_)));
    assert!(begun.elapsed() < Duration::from_secs(1), "no wait");
    assert!(world.stand_in.recorded().hangups.is_empty());
    assert!(world.ledger.rows().expect("rows").is_empty());
    assert_eq!(world.provider.registry().state(), RegistryState::Idle);
}

#[tokio::test(start_paused = true)]
async fn an_offer_not_starting_v0_or_over_the_size_limit_is_refused_before_anything_is_written_or_sent()
 {
    let world = fresh();
    for offer in [
        "o=nothing".to_owned(),
        format!("v=0{}", "a".repeat(VOICE_OFFER_BYTES - 2)),
    ] {
        let mut bad = request(1);
        bad.offer_sdp = offer;
        assert!(world.provider.begin(&bad).await.is_err());
        assert!(world.ledger.rows().expect("rows").is_empty());
        assert_eq!(world.provider.registry().state(), RegistryState::Idle);
    }
    let mut edge = request(1);
    edge.offer_sdp = format!("v=0{}", "a".repeat(VOICE_OFFER_BYTES - 3));
    assert_eq!(edge.offer_sdp.len(), VOICE_OFFER_BYTES);
    let attempt = world
        .provider
        .begin(&edge)
        .await
        .expect("an offer of exactly the limit is taken");
    world.provider.abandon(attempt).await.ok();
    assert!(world.stand_in.recorded().creates.is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_probe_write_that_never_completes_is_given_up_with_the_readiness_bound_and_the_call_hung_up()
 {
    let world = fresh();
    world
        .stand_in
        .hold_send(Arc::new(tokio::sync::Notify::new()));
    let begun = Instant::now();
    let outcome = start(&world, 1).await.expect("an answer");
    assert!(matches!(outcome, VoiceStart::Refused(_)));
    let took = begun.elapsed();
    assert!(
        within(took, Duration::from_secs(10), Duration::from_millis(100)),
        "a held write is bounded by readiness: {took:?}"
    );
    assert_eq!(world.stand_in.recorded().hangups.len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_write_that_never_completes_is_given_up_after_the_drain_bound_and_the_channel_is_attached_again()
 {
    let world = fresh();
    let own = started(&world).await;
    let control = world.provider.host_control(&own.call_id).expect("control");
    world
        .stand_in
        .hold_send(Arc::new(tokio::sync::Notify::new()));
    let frame = VoiceContextFrame::new(
        "w-1",
        VoiceCommand::Thinking,
        None,
        Some("hello".to_owned()),
    )
    .expect("frame");
    let begun = Instant::now();
    assert_eq!(
        control.write(control.revision(), frame).await,
        Err(WriteRefusal::Lost)
    );
    let took = begun.elapsed();
    assert!(
        within(took, Duration::from_secs(5), Duration::from_millis(100)),
        "a held write is bounded by the drain bound: {took:?}"
    );
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    assert_eq!(control.state(), SidebandState::Ready);
    assert_eq!(control.revision(), 2);
    assert_eq!(world.stand_in.recorded().attaches, 2);
}

#[tokio::test(start_paused = true)]
async fn a_close_whose_write_never_completes_is_given_up_after_the_drain_bound_and_the_call_is_hung_up()
 {
    let world = fresh();
    let own = started(&world).await;
    world
        .stand_in
        .hold_send(Arc::new(tokio::sync::Notify::new()));
    let begun = Instant::now();
    assert!(world.provider.close(&own.call_id).await.is_ok());
    let took = begun.elapsed();
    assert!(
        within(took, Duration::from_secs(5), Duration::from_millis(100)),
        "a held close is bounded by the drain bound: {took:?}"
    );
    assert_eq!(world.stand_in.recorded().hangups.len(), 1);
    assert!(world.ledger.rows().expect("rows").is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_mark_that_cannot_be_written_keeps_the_open_row_and_an_empty_404_on_reconcile_makes_it_unresolved()
 {
    let world = fresh();
    let own = started(&world).await;
    world.ledger.failing("record_closed", true);
    world.stand_in.answer_close(false);
    assert!(world.provider.close(&own.call_id).await.is_ok());
    assert_eq!(
        states(&world),
        [CallState::Open],
        "a closure whose mark cannot be written leaves the row as it was"
    );
    assert_eq!(world.stand_in.recorded().hangups.len(), 1);

    world.ledger.failing("record_closed", false);
    world
        .stand_in
        .script_hangup(HangupScript::Answer(404, None));
    world.provider.reconcile().await;
    assert_eq!(
        states(&world),
        [CallState::Unresolved],
        "an empty 404 is not a recognised closure"
    );
}

/// A mute the provider took is not undone by a recovery: the acknowledgement may never be read,
/// and the channel is attached again and probed with the state the owner asked for.
#[tokio::test(start_paused = true)]
async fn a_mute_the_provider_took_is_restated_by_the_recovery_though_its_acknowledgement_was_never_read()
 {
    let world = fresh();
    let own = started(&world).await;
    let control = world.provider.host_control(&own.call_id).expect("control");
    world.stand_in.acknowledge(false);
    let mute = VoiceContextFrame::new("m-1", VoiceCommand::Mute, None, None).expect("a frame");
    assert_eq!(control.write(control.revision(), mute).await, Ok(()));
    world.stand_in.acknowledge(true);
    world.stand_in.drop_socket();
    tokio::time::sleep(Duration::from_millis(1)).await;
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    assert_eq!(control.state(), SidebandState::Ready);
    assert_eq!(control.revision(), 2);
    let commands = world.stand_in.recorded().commands;
    let probe = commands.last().expect("the probe of the reattachment");
    assert_eq!(
        probe["type"],
        json!("session.input_audio.mute"),
        "the recovery keeps the mute the provider took"
    );
}

/// An unmute whose write did not complete is not asked for by the recovery: a lost channel never
/// turns a microphone on.
#[tokio::test(start_paused = true)]
async fn a_recovery_never_restates_an_unmute_whose_write_did_not_complete() {
    let world = fresh();
    let own = started(&world).await;
    let control = world.provider.host_control(&own.call_id).expect("control");
    let frame = |id: &str, command| VoiceContextFrame::new(id, command, None, None).expect("frame");
    assert_eq!(
        control
            .write(control.revision(), frame("m-1", VoiceCommand::Mute))
            .await,
        Ok(())
    );
    // The unmute never completes: the call is muted as far as the host can tell.
    world
        .stand_in
        .hold_send(Arc::new(tokio::sync::Notify::new()));
    assert_eq!(
        control
            .write(control.revision(), frame("u-1", VoiceCommand::Unmute))
            .await,
        Err(WriteRefusal::Lost)
    );
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    assert_eq!(control.state(), SidebandState::Ready);
    let commands = world.stand_in.recorded().commands;
    let probe = commands.last().expect("the probe of the reattachment");
    assert_eq!(
        probe["type"],
        json!("session.input_audio.mute"),
        "a write that did not complete never turns a microphone on"
    );
}

/// A closure that came while a write waited is read before the channel is let go, so the call is
/// closed by the provider's word, no hangup is sent and the row is deleted, though the hangup
/// would have been answered by an empty 404.
#[tokio::test(start_paused = true)]
async fn a_closure_that_came_while_a_write_waited_is_read_before_the_channel_is_let_go() {
    let world = fresh();
    let own = started(&world).await;
    let control = world.provider.host_control(&own.call_id).expect("control");
    world
        .stand_in
        .script_hangup(HangupScript::Answer(404, None));
    for _ in 0..80 {
        world.stand_in.fail_attach(AttachFault::Unavailable);
    }
    world
        .stand_in
        .hold_send(Arc::new(tokio::sync::Notify::new()));
    world.stand_in.event(&closed_event("expired", None));
    let frame = VoiceContextFrame::new("w-1", VoiceCommand::Thinking, None, Some("x".to_owned()))
        .expect("frame");
    assert_eq!(
        control.write(control.revision(), frame).await,
        Err(WriteRefusal::Lost)
    );
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    assert_eq!(
        control.state(),
        SidebandState::Closed(SidebandEnd::ProviderClosed)
    );
    assert_eq!(
        world.stand_in.recorded().attaches_asked,
        1,
        "a closure read where the channel was lost asks for no new channel"
    );
    assert!(
        world.stand_in.recorded().hangups.is_empty(),
        "a closure the provider told is not hung up"
    );
    assert!(world.ledger.rows().expect("rows").is_empty());
    assert_eq!(world.provider.registry().state(), RegistryState::Idle);
}

/// A close whose write waits out its bound still reads what the channel holds: a closure that
/// came meanwhile ends the call with no hangup.
#[tokio::test(start_paused = true)]
async fn a_close_whose_write_waits_out_its_bound_still_reads_a_closure_the_channel_holds() {
    let world = fresh();
    let own = started(&world).await;
    world
        .stand_in
        .script_hangup(HangupScript::Answer(404, None));
    world
        .stand_in
        .hold_send(Arc::new(tokio::sync::Notify::new()));
    world.stand_in.event(&closed_event("expired", None));
    let begun = Instant::now();
    assert!(world.provider.close(&own.call_id).await.is_ok());
    let took = begun.elapsed();
    assert!(
        within(took, Duration::from_secs(5), Duration::from_millis(100)),
        "the close write was given up at five seconds: {took:?}"
    );
    assert!(
        world.stand_in.recorded().hangups.is_empty(),
        "a closure the provider told is not hung up"
    );
    assert!(world.ledger.rows().expect("rows").is_empty());
}

/// A closure that stands behind a long queue is read all the same: the channel is read until it
/// holds nothing more, so the call is closed by the provider's word and no hangup is sent, though
/// a hangup would have been answered by an empty 404.
#[tokio::test(start_paused = true)]
async fn a_closure_behind_more_than_256_messages_is_read_before_the_channel_is_let_go() {
    let world = fresh();
    let own = started(&world).await;
    let control = world.provider.host_control(&own.call_id).expect("control");
    world
        .stand_in
        .script_hangup(HangupScript::Answer(404, None));
    for _ in 0..80 {
        world.stand_in.fail_attach(AttachFault::Unavailable);
    }
    world
        .stand_in
        .hold_send(Arc::new(tokio::sync::Notify::new()));
    for _ in 0..300 {
        world
            .stand_in
            .event(&json!({ "type": "session.usage.updated" }));
    }
    world.stand_in.event(&closed_event("expired", None));
    let frame = VoiceContextFrame::new("w-1", VoiceCommand::Thinking, None, Some("x".to_owned()))
        .expect("frame");
    assert_eq!(
        control.write(control.revision(), frame).await,
        Err(WriteRefusal::Lost)
    );
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    assert_eq!(
        control.state(),
        SidebandState::Closed(SidebandEnd::ProviderClosed),
        "the closure behind 300 messages was read"
    );
    assert_eq!(
        world.stand_in.recorded().attaches_asked,
        1,
        "the closure behind 300 messages is read where the channel was lost, before a new channel is asked for"
    );
    assert!(
        world.stand_in.recorded().hangups.is_empty(),
        "a closure the provider told is not hung up"
    );
    assert!(world.ledger.rows().expect("rows").is_empty());
}

/// A readiness probe whose write is held gives up at the readiness bound, and a closure that came
/// while it was held ends the creation: nothing is hung up, though a hangup would have been
/// answered by an empty 404 and left the row unresolved.
#[tokio::test(start_paused = true)]
async fn a_closure_that_came_while_the_first_probe_was_held_ends_the_creation_with_nothing_hung_up()
{
    let world = fresh();
    world
        .stand_in
        .hold_send(Arc::new(tokio::sync::Notify::new()));
    world
        .stand_in
        .script_hangup(HangupScript::Answer(404, None));
    let request = request(1);
    let attempt = world.provider.begin(&request).await.expect("begin");
    let dispatch = world.provider.dispatch(attempt, &request);
    let closing = async {
        // The channel is attached, and the probe's write is held: the provider closes the call.
        for _ in 0..1_000 {
            if world.stand_in.recorded().attaches == 1 {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert_eq!(
            world.stand_in.recorded().attaches,
            1,
            "the channel attached"
        );
        world.stand_in.event(&closed_event("expired", None));
    };
    let (outcome, ()) = tokio::join!(dispatch, closing);
    assert!(matches!(
        outcome.expect("an answer"),
        VoiceStart::Refused(_)
    ));
    assert!(
        world.stand_in.recorded().hangups.is_empty(),
        "a closure the provider told is not hung up"
    );
    assert!(world.ledger.rows().expect("rows").is_empty());
    assert_eq!(world.provider.registry().state(), RegistryState::Idle);
}

/// A fence that comes while a reattachment is awaited lets go of the channel only after it was
/// read: the closure it held ends the call by the provider's word, and nothing is hung up.
#[tokio::test(start_paused = true)]
async fn a_closure_on_a_channel_a_fence_overtook_is_read_before_the_channel_is_let_go() {
    let world = fresh();
    let own = started(&world).await;
    let control = world.provider.host_control(&own.call_id).expect("control");
    world
        .stand_in
        .script_hangup(HangupScript::Answer(404, None));
    let release = Arc::new(tokio::sync::Notify::new());
    world.stand_in.hold_attach(Arc::clone(&release));
    world.stand_in.drop_socket();
    turns().await;
    assert_eq!(control.state(), SidebandState::Recovering);
    assert_eq!(
        world.stand_in.recorded().attaches_asked,
        2,
        "the attach is held"
    );
    // The fence comes while the attach is awaited, and the channel it gives holds the closure.
    let fenced = world.provider.registry().fence().expect("a fence");
    world.stand_in.close_at_attach(true);
    release.notify_one();
    turns().await;
    assert_eq!(
        control.state(),
        SidebandState::Closed(SidebandEnd::ProviderClosed),
        "the closure on the channel the fence overtook was read"
    );
    assert!(
        world.stand_in.recorded().hangups.is_empty(),
        "a closure the provider told is not hung up"
    );
    assert!(world.ledger.rows().expect("rows").is_empty());
    let _ = fenced;
    world.provider.registry().unfence();
}

/// A fence that comes while the probe waits for its answer is met after the answer, and the
/// closure the provider sent behind the answer is read before the call is hung up: the creation
/// ends by the provider's word and nothing is hung up, though a hangup would have been answered by
/// an empty 404 and left the row unresolved.
#[tokio::test(start_paused = true)]
async fn a_closure_queued_behind_the_probes_answer_after_a_fence_is_read_before_the_call_is_hung_up()
 {
    let world = fresh();
    world.stand_in.acknowledge(false);
    world
        .stand_in
        .script_hangup(HangupScript::Answer(404, None));
    let request = request(1);
    let attempt = world.provider.begin(&request).await.expect("begin");
    let provider = &world.provider;
    let dispatch = provider.dispatch(attempt, &request);
    let removal = async {
        // The probe is written and waits for its answer.
        for _ in 0..1_000 {
            if !world.stand_in.recorded().commands.is_empty() {
                break;
            }
            tokio::task::yield_now().await;
        }
        let probe = world
            .stand_in
            .recorded()
            .commands
            .last()
            .cloned()
            .expect("the probe was written");
        let _fence = provider.registry().fence().expect("a fence");
        // The answer comes with the closure behind it.
        world.stand_in.event(&json!({
            "type": "session.input_audio.unmuted",
            "event_id": "e",
            "client_event_id": probe["event_id"],
        }));
        world.stand_in.event(&closed_event("expired", None));
        provider.settle().await
    };
    let (outcome, settled) = tokio::join!(dispatch, removal);
    assert!(matches!(
        outcome.expect("an answer"),
        VoiceStart::Refused(_)
    ));
    assert_eq!(
        settled,
        Settled::LateSessionClosed,
        "the closure the provider told is the confirmed end"
    );
    assert!(
        world.stand_in.recorded().hangups.is_empty(),
        "a closure the provider told is not hung up"
    );
    assert!(world.ledger.rows().expect("rows").is_empty());
}

/// A close that was written and whose drain ran out reads what the channel still holds: a closure
/// that stands behind a long queue ends the call by the provider's word, and nothing is hung up.
///
/// The case depends on tokio 1.53.3's cooperative task budget (`Budget(Some(128))`): the 601
/// messages are about 4.7 times the budget, and the drain's `timeout` polls its timer outside the
/// budget once the inner future has used it up. A tokio upgrade checks this case again.
#[tokio::test(start_paused = true)]
async fn a_close_whose_drain_runs_out_with_a_closure_still_queued_reads_it_and_hangs_nothing_up() {
    let world = fresh();
    let own = started(&world).await;
    world.stand_in.answer_close(false);
    world
        .stand_in
        .script_hangup(HangupScript::Answer(404, None));
    let closing = world.provider.close(&own.call_id);
    let steering = async {
        // The close is written, and nothing answers it.
        for _ in 0..1_000 {
            let written = world
                .stand_in
                .recorded()
                .commands
                .iter()
                .any(|command| command["type"] == json!("session.close"));
            if written {
                break;
            }
            tokio::task::yield_now().await;
        }
        // A long queue and the closure arrive as the drain bound passes.
        for _ in 0..600 {
            world
                .stand_in
                .event(&json!({ "type": "session.usage.updated" }));
        }
        world.stand_in.event(&closed_event("expired", None));
        tokio::time::advance(Duration::from_secs(5)).await;
    };
    let (closed, ()) = tokio::join!(closing, steering);
    assert!(closed.is_ok());
    assert!(
        world.stand_in.recorded().hangups.is_empty(),
        "a closure the provider told is not hung up"
    );
    assert!(world.ledger.rows().expect("rows").is_empty());
}

/// A closure that comes on the channel a failed attempt kept, while the next attachment is awaited,
/// is read before the new channel replaces it: the call ends by the provider's word, the new
/// channel is dropped unprobed, and nothing is hung up.
#[tokio::test(start_paused = true)]
async fn a_closure_on_the_retained_channel_is_read_before_the_next_attachment_replaces_it() {
    let world = fresh();
    let own = started(&world).await;
    let control = world.provider.host_control(&own.call_id).expect("control");
    world
        .stand_in
        .script_hangup(HangupScript::Answer(404, None));
    // The first reattachment attaches, and its probe is never answered.
    world.stand_in.acknowledge(false);
    world.stand_in.drop_socket();
    turns().await;
    assert_eq!(control.state(), SidebandState::Recovering);
    assert_eq!(
        world.stand_in.recorded().attaches,
        2,
        "the first reattachment holds a channel"
    );
    // That channel is lost, and the retry's attachment is held.
    let release = Arc::new(tokio::sync::Notify::new());
    world.stand_in.hold_attach(Arc::clone(&release));
    world.stand_in.drop_socket();
    turns().await;
    tokio::time::advance(Duration::from_millis(250)).await;
    turns().await;
    assert_eq!(
        world.stand_in.recorded().attaches_asked,
        3,
        "the retry's attachment is held"
    );
    // The closure comes on the retained channel while the retry waits.
    world.stand_in.event(&closed_event("expired", None));
    world.stand_in.acknowledge(true);
    let written = world.stand_in.recorded().commands.len();
    release.notify_one();
    turns().await;
    assert_eq!(
        control.state(),
        SidebandState::Closed(SidebandEnd::ProviderClosed),
        "the closure on the retained channel was read"
    );
    assert_eq!(
        world.stand_in.recorded().commands.len(),
        written,
        "the new channel was dropped unprobed"
    );
    assert!(
        world.stand_in.recorded().hangups.is_empty(),
        "a closure the provider told is not hung up"
    );
    assert!(world.ledger.rows().expect("rows").is_empty());
}

/// A 404 body that is JSON and names a code other than the recorded one.
fn other_code_body() -> Vec<u8> {
    json!({ "error": { "type": "invalid_request_error", "code": "invalid_request",
        "message": "The request could not be completed" } })
    .to_string()
    .into_bytes()
}

/// Lets the other tasks run for a fixed number of turns, without moving the clock. The case
/// asserts what it saw.
async fn turns() {
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
}

/// Lets the other tasks run, without moving the clock, until the stand-in has seen `count`
/// hangups. The case asserts what it saw.
async fn until_hung_up(world: &World, count: usize) {
    for _ in 0..1_000 {
        if world.stand_in.recorded().hangups.len() >= count {
            return;
        }
        tokio::task::yield_now().await;
    }
}

/// Lets the other tasks run, without moving the clock, until the stand-in has seen a command of
/// this type. The case asserts what it saw.
async fn until_written(world: &World, kind: &str) {
    for _ in 0..1_000 {
        let written = world
            .stand_in
            .recorded()
            .commands
            .iter()
            .any(|command| command["type"] == json!(kind));
        if written {
            return;
        }
        tokio::task::yield_now().await;
    }
}

/// A hangup that waits for the test to let it go and then answers with an empty 404.
fn held_hangup(world: &World) -> Arc<tokio::sync::Notify> {
    let release = Arc::new(tokio::sync::Notify::new());
    world.stand_in.script_hangup(HangupScript::Held(
        Arc::clone(&release),
        Box::new(HangupScript::Answer(404, None)),
    ));
    release
}

/// A close whose drain ran out hangs the call up, and a closure that comes while the hangup waits
/// is read after its answer: the empty 404 does not leave the call unresolved, the provider's word
/// is the confirmed end, and the call is hung up once.
#[tokio::test(start_paused = true)]
async fn a_closure_that_comes_while_the_hangup_of_a_close_waits_is_read_after_its_answer() {
    let world = fresh();
    let own = started(&world).await;
    let control = world.provider.host_control(&own.call_id).expect("control");
    world.stand_in.answer_close(false);
    let release = held_hangup(&world);
    let closing = world.provider.close(&own.call_id);
    let steering = async {
        // The close is written and nothing answers it: the drain runs out, and the hangup starts
        // and is held.
        until_written(&world, "session.close").await;
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        tokio::time::advance(DRAIN_BOUND).await;
        until_hung_up(&world, 1).await;
        assert_eq!(
            world.stand_in.recorded().hangups.len(),
            1,
            "the hangup is held"
        );
        // The provider's closure comes while the hangup waits, and then the hangup is answered.
        world.stand_in.event(&closed_event("close_requested", None));
        release.notify_one();
    };
    let (closed, ()) = tokio::join!(closing, steering);
    assert!(
        closed.is_ok(),
        "the closure behind an unconfirmed hangup is the confirmed end"
    );
    assert_eq!(
        control.state(),
        SidebandState::Closed(SidebandEnd::ProviderClosed)
    );
    assert_eq!(
        world.stand_in.recorded().hangups.len(),
        1,
        "the call is hung up once"
    );
    assert!(
        world.ledger.rows().expect("rows").is_empty(),
        "no row stands for a call the provider closed"
    );
}

/// A start whose readiness failed hangs the call up, and a closure that comes while the hangup
/// waits is read after its answer: the empty 404 does not leave the row unresolved, the late
/// session counts as closed, and the call is hung up once.
#[tokio::test(start_paused = true)]
async fn a_closure_that_comes_while_the_hangup_of_a_failed_readiness_waits_is_read_after_its_answer()
 {
    let world = fresh();
    world.stand_in.acknowledge(false);
    let release = held_hangup(&world);
    let request = request(1);
    let attempt = world.provider.begin(&request).await.expect("begin");
    let provider = &world.provider;
    let dispatch = provider.dispatch(attempt, &request);
    let steering = async {
        // The probe is written and never answered: the readiness bound passes, and the hangup
        // starts and is held.
        until_written(&world, "session.input_audio.unmute").await;
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        tokio::time::advance(READINESS_BOUND).await;
        until_hung_up(&world, 1).await;
        assert_eq!(
            world.stand_in.recorded().hangups.len(),
            1,
            "the hangup is held"
        );
        // A removal fences the start while the hangup waits, and the provider's closure comes.
        let _fence = provider.registry().fence().expect("a fence");
        world.stand_in.event(&closed_event("close_requested", None));
        release.notify_one();
        provider.settle().await
    };
    let (outcome, settled) = tokio::join!(dispatch, steering);
    assert!(matches!(
        outcome.expect("an answer"),
        VoiceStart::Refused(_)
    ));
    assert_eq!(
        settled,
        Settled::LateSessionClosed,
        "the closure behind an unconfirmed hangup is the confirmed end"
    );
    assert_eq!(
        world.stand_in.recorded().hangups.len(),
        1,
        "the call is hung up once"
    );
    assert!(
        world.ledger.rows().expect("rows").is_empty(),
        "no row stands for a call the provider closed"
    );
}

/// A start whose registry slot a fence took after a passed readiness hangs the call up, and a
/// closure that comes while the hangup waits is read after its answer: the empty 404 does not
/// leave the row unresolved, the late session counts as closed, and the call is hung up once.
#[tokio::test(start_paused = true)]
async fn a_closure_that_comes_while_the_hangup_of_a_fenced_start_waits_is_read_after_its_answer() {
    let world = fresh();
    world.stand_in.acknowledge(false);
    let release = held_hangup(&world);
    let request = request(1);
    let attempt = world.provider.begin(&request).await.expect("begin");
    let provider = &world.provider;
    let dispatch = provider.dispatch(attempt, &request);
    let steering = async {
        // The probe is written and waits for its answer.
        until_written(&world, "session.input_audio.unmute").await;
        let probe = world
            .stand_in
            .recorded()
            .commands
            .last()
            .cloned()
            .expect("the probe was written");
        // A fence comes, and then the answer: the readiness passes and the slot is not the
        // registry's, so the call is hung up, and the hangup is held.
        let _fence = provider.registry().fence().expect("a fence");
        world.stand_in.event(&json!({
            "type": "session.input_audio.unmuted",
            "event_id": "e",
            "client_event_id": probe["event_id"],
        }));
        until_hung_up(&world, 1).await;
        assert_eq!(
            world.stand_in.recorded().hangups.len(),
            1,
            "the hangup is held"
        );
        // The provider's closure comes while the hangup waits, and then the hangup is answered.
        world.stand_in.event(&closed_event("close_requested", None));
        release.notify_one();
        provider.settle().await
    };
    let (outcome, settled) = tokio::join!(dispatch, steering);
    assert!(matches!(
        outcome.expect("an answer"),
        VoiceStart::Refused(_)
    ));
    assert_eq!(
        settled,
        Settled::LateSessionClosed,
        "the closure behind an unconfirmed hangup is the confirmed end"
    );
    assert_eq!(
        world.stand_in.recorded().hangups.len(),
        1,
        "the call is hung up once"
    );
    assert!(
        world.ledger.rows().expect("rows").is_empty(),
        "no row stands for a call the provider closed"
    );
}

/// A recovery that gives up hangs the call up on the channel it still holds, and a closure that
/// comes while the hangup waits is read after its answer: the empty 404 does not leave the call
/// unresolved, and the call is hung up once.
#[tokio::test(start_paused = true)]
async fn a_closure_that_comes_while_the_hangup_of_a_failed_recovery_waits_is_read_after_its_answer()
{
    let world = fresh();
    let own = started(&world).await;
    let control = world.provider.host_control(&own.call_id).expect("control");
    // The channel is lost, and the reattachment's probe is never answered.
    world.stand_in.acknowledge(false);
    let release = held_hangup(&world);
    world.stand_in.drop_socket();
    turns().await;
    assert_eq!(control.state(), SidebandState::Recovering);
    // The recovery bound passes, and the hangup starts and is held.
    tokio::time::advance(RECOVERY_BOUND).await;
    until_hung_up(&world, 1).await;
    assert_eq!(
        world.stand_in.recorded().hangups.len(),
        1,
        "the hangup is held"
    );
    // The provider's closure comes on the channel the recovery holds, and then the hangup is
    // answered.
    world.stand_in.event(&closed_event("close_requested", None));
    release.notify_one();
    turns().await;
    assert_eq!(
        control.state(),
        SidebandState::Closed(SidebandEnd::ProviderClosed),
        "the closure behind an unconfirmed hangup is the confirmed end"
    );
    assert_eq!(
        world.stand_in.recorded().hangups.len(),
        1,
        "the call is hung up once"
    );
    assert!(
        world.ledger.rows().expect("rows").is_empty(),
        "no row stands for a call the provider closed"
    );
}

/// A write that times out while a fence stands gives a recovery that attaches nothing, so the
/// channel the write was held on is the only one the call has. It is kept through the hangup, and
/// a closure that comes on it while the hangup waits is read after its answer: the empty 404 does
/// not leave the call unresolved, no replacement channel is attached, and the call is hung up
/// once.
#[tokio::test(start_paused = true)]
async fn a_closure_that_comes_while_the_hangup_of_a_fenced_recovery_waits_is_read_on_the_original_channel()
 {
    let world = fresh();
    let own = started(&world).await;
    let control = world.provider.host_control(&own.call_id).expect("control");
    // A write is held on the channel, and the hangup that follows it is held too.
    world
        .stand_in
        .hold_send(Arc::new(tokio::sync::Notify::new()));
    let release = held_hangup(&world);
    let frame = VoiceContextFrame::new("w-1", VoiceCommand::Thinking, None, Some("x".to_owned()))
        .expect("frame");
    let writing = control.write(control.revision(), frame);
    let events = async {
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        // The fence comes while the write is held, and then the write passes its bound.
        let fenced = world.provider.registry().fence().expect("a fence");
        tokio::time::advance(DRAIN_BOUND).await;
        until_hung_up(&world, 1).await;
        assert_eq!(
            world.stand_in.recorded().hangups.len(),
            1,
            "the hangup is held"
        );
        // The provider's closure comes on the channel the write was held on, and then the hangup
        // is answered.
        world.stand_in.event(&closed_event("close_requested", None));
        release.notify_one();
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        fenced
    };
    let (written, fenced) = tokio::join!(writing, events);
    assert_eq!(
        written,
        Err(WriteRefusal::Lost),
        "the write was held when the fence came"
    );
    assert_eq!(
        control.state(),
        SidebandState::Closed(SidebandEnd::ProviderClosed),
        "the closure behind an unconfirmed hangup is the confirmed end"
    );
    let seen = world.stand_in.recorded();
    assert_eq!(seen.hangups.len(), 1, "the call is hung up once");
    assert_eq!(
        seen.attaches_asked, 1,
        "no replacement channel is attached or asked for"
    );
    assert!(
        world.ledger.rows().expect("rows").is_empty(),
        "no row stands for a call the provider closed"
    );
    let _ = fenced;
    world.provider.registry().unfence();
}

/// A close that reaches a call while its recovery runs stays unread when the recovery ends the
/// call, and its reply sender goes with the task: the close is answered by what the record says,
/// and a call that ended cleanly is closed.
#[tokio::test(start_paused = true)]
async fn a_close_that_meets_the_end_of_a_recovery_is_answered_by_the_records_state() {
    let world = fresh();
    let own = started(&world).await;
    let control = world.provider.host_control(&own.call_id).expect("control");
    // The channel is lost, and the reattachment's probe is never answered.
    world.stand_in.acknowledge(false);
    world.stand_in.drop_socket();
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    assert_eq!(control.state(), SidebandState::Recovering);
    // The close is sent while the recovery runs; the recovery gives up and hangs the call up.
    let closed = world.provider.close(&own.call_id).await;
    assert!(
        closed.is_ok(),
        "a close met by the end of the call is answered by the record's state"
    );
    assert_eq!(
        control.state(),
        SidebandState::Closed(SidebandEnd::HostClosed)
    );
    assert_eq!(
        world.stand_in.recorded().hangups.len(),
        1,
        "the call is hung up once"
    );
    assert!(world.ledger.rows().expect("rows").is_empty());
}

/// A mute the provider refused took no effect: the recovery's probe does not restate it.
#[tokio::test(start_paused = true)]
async fn a_mute_the_provider_refused_is_not_restated_by_the_recovery() {
    let world = fresh();
    let own = started(&world).await;
    let control = world.provider.host_control(&own.call_id).expect("control");
    world.stand_in.acknowledge(false);
    let mute = VoiceContextFrame::new("m-1", VoiceCommand::Mute, None, None).expect("a frame");
    assert_eq!(control.write(control.revision(), mute).await, Ok(()));
    world.stand_in.event(&json!({
        "type": "error",
        "event_id": "e",
        "error": { "client_event_id": "m-1", "type": "invalid_request_error", "message": "refused" },
    }));
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    world.stand_in.acknowledge(true);
    world.stand_in.drop_socket();
    tokio::time::sleep(Duration::from_millis(1)).await;
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    assert_eq!(control.state(), SidebandState::Ready);
    assert_eq!(control.revision(), 2);
    let commands = world.stand_in.recorded().commands;
    let probe = commands.last().expect("the probe of the reattachment");
    assert_eq!(
        probe["type"],
        json!("session.input_audio.unmute"),
        "the refused mute is not restated"
    );
}

/// A fence that comes while a reattachment waits for its turn stops it before it attaches: a task
/// of an older epoch attaches nothing, and the call is hung up.
#[tokio::test(start_paused = true)]
async fn a_fence_that_comes_while_a_reattachment_waits_for_its_pace_stops_it_before_it_attaches() {
    let world = fresh();
    let own = started(&world).await;
    let control = world.provider.host_control(&own.call_id).expect("control");
    tokio::time::advance(Duration::from_secs(6)).await;
    let thinking = |id: &str| {
        VoiceContextFrame::new(id, VoiceCommand::Thinking, None, Some("x".to_owned()))
            .expect("a frame")
    };
    let mut written = 0;
    while control
        .write(1, thinking(&format!("w-{written}")))
        .await
        .is_ok()
    {
        written += 1;
    }
    world.stand_in.drop_socket();
    turns().await;
    assert_eq!(control.state(), SidebandState::Recovering);
    let asked = world.stand_in.recorded().attaches_asked;
    let fenced = world.provider.registry().fence().expect("a fence");
    tokio::time::advance(Duration::from_secs(5)).await;
    turns().await;
    assert_eq!(
        world.stand_in.recorded().attaches_asked,
        asked,
        "a task of an older epoch attaches nothing"
    );
    assert_eq!(
        world.stand_in.recorded().hangups.len(),
        1,
        "the call is hung up instead"
    );
    let _ = fenced;
    world.provider.registry().unfence();
}

/// A reattachment writes its probe under the call's one pace: after a burst it waits for its
/// turn, and writes nothing until then.
#[tokio::test(start_paused = true)]
async fn a_reattachment_after_a_burst_waits_for_the_pace_before_it_attaches_and_probes() {
    let world = fresh();
    let own = started(&world).await;
    let control = world.provider.host_control(&own.call_id).expect("control");
    // The readiness probe is the first entry of the burst window; the burst is filled later.
    tokio::time::advance(Duration::from_secs(6)).await;
    let thinking = |id: &str| {
        VoiceContextFrame::new(id, VoiceCommand::Thinking, None, Some("x".to_owned()))
            .expect("a frame")
    };
    let mut written = 0;
    while control
        .write(1, thinking(&format!("w-{written}")))
        .await
        .is_ok()
    {
        written += 1;
    }
    assert!(control.next_write_at().is_some(), "the burst is full");
    let commands_before = world.stand_in.recorded().commands.len();
    world.stand_in.drop_socket();
    turns().await;
    assert_eq!(control.state(), SidebandState::Recovering);
    assert_eq!(
        world.stand_in.recorded().commands.len(),
        commands_before,
        "no probe is written while the burst window is full"
    );
    tokio::time::advance(Duration::from_secs(5)).await;
    turns().await;
    assert_eq!(control.state(), SidebandState::Ready);
    assert_eq!(control.revision(), 2);
    assert_eq!(
        world.stand_in.recorded().commands.len(),
        commands_before + 1
    );
}
