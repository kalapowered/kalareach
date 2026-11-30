//! A request the connector's table does not read alone is read by the component of the binding that
//! is trusted to decode it, and nothing the component says is believed.
//!
//! The same world as the observation suite: a real daemon, this test process as the worker it
//! started, a real plugin host started by the daemon, and real components. What the world replaces
//! is what the top of the observation suite names: the worker's program, the binding, the
//! connection and the upstream. The upstream is played behind the production gateway transport; the
//! native terminal on the other end reads everything the worker forwards to it and answers the
//! requests it is asked. Between them stand the product's broker, the decode queue and the task
//! that asks components, the link, the plugin service protocol, and the engine that runs the
//! component.

mod plugin_world;

use kr_protocol::broker::BrokerGrant;
use kr_protocol::envelope::Outcome;
use kr_protocol::error::ErrorCode;
use kr_protocol::gateway::{PendingResource, PendingState};
use kr_protocol::local::ControllerConnectionRole;
use kr_protocol::session::Durability;
use kr_worker::broker::decoding::{NotDecoded, Verdict};
use kr_worker::plugin_observation::CALL_WAIT;
use plugin_world::observing::{
    HeldDecode, Observing, Options, Spec, binding, digest, instance, kill_the_runtime, package,
    request, request_noting, service_id, until_the_replacement_waits,
};
use plugin_world::{PATIENCE, until};
use std::time::{Duration, Instant};

/// How long a native answer may take to reach the upstream while the plugin runtime is away. The
/// answer does not wait for the runtime, so this only has to outlast a loaded machine.
const ANSWER_WITHIN: Duration = Duration::from_secs(20);

/// The latest a case may end the plugin host after it handed the worker the request, for the
/// worker to be inside its call to the component when the host ends. The worker waits
/// [`CALL_WAIT`] for the answer and its client allows the round trip on top of that, counted from
/// the moment the worker begins the call; the case counts from the moment it handed over the frame,
/// which is never later, and keeps a second back.
const KILL_WITHIN: Duration = CALL_WAIT.saturating_sub(Duration::from_secs(1));

/// The recorded request the upstream gave `id`, whatever has become of it.
fn resource_for(world: &Observing, id: &str) -> Option<PendingResource> {
    world
        .broker()
        .pending_resources()
        .into_iter()
        .find(|resource| resource.request.upstream.as_str() == id)
}

/// The approval the request the upstream gave `id` has become, once it is one.
fn approval_for(world: &Observing, id: &str) -> Option<PendingResource> {
    resource_for(world, id).filter(|resource| resource.interpretation_verified)
}

/// Waits until the request the upstream gave `id` has become an approval, and says where the
/// request, the component and the binding's report stand when it never does.
async fn approved(world: &Observing, id: &str) -> PendingResource {
    let found = tokio::time::timeout(PATIENCE, async {
        loop {
            if let Some(approval) = approval_for(world, id) {
                return approval;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    })
    .await;
    match found {
        Ok(approval) => approval,
        Err(_) => panic!(
            "waited {PATIENCE:?} for request {id} to become an approval; the record has it as \
             {:?}; the component's account is {:?}; {}",
            resource_for(world, id)
                .map(|resource| (resource.state, resource.interpretation_verified)),
            world.raw_account(1).await,
            world.diagnostics(1)
        ),
    }
}

/// What the native terminal answers a request with.
fn answer(id: u64) -> serde_json::Value {
    serde_json::json!({ "id": id, "result": { "outcome": "allow" } })
}

/// Whether the upstream is written an answer to request `id` within `within`.
async fn answered_within(world: &Observing, id: u64, within: Duration) -> bool {
    let wanted = format!("\"id\":{id},\"result\"");
    tokio::time::timeout(within, async {
        loop {
            if world
                .written
                .lock()
                .expect("not poisoned")
                .iter()
                .any(|line| line.contains(&wanted))
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .is_ok()
}

/// Waits until the upstream has been written an answer to request `id`.
async fn until_answered(world: &Observing, id: u64) {
    let wanted = format!("\"id\":{id},\"result\"");
    until("the upstream to be written the answer", || async {
        world
            .written
            .lock()
            .expect("not poisoned")
            .iter()
            .any(|line| line.contains(&wanted))
            .then_some(())
    })
    .await;
}

/// KR-REQ-11.21 and KR-REQ-06.07: the component of the binding that is trusted to decode the
/// connector's approval request reads it, and the request becomes an approval a person can answer.
///
/// The binding's package ships the component and holds the decoding trust; the upstream sends a
/// request it waits on once the component is registered and ready: a request that finds its
/// component unavailable stays opaque, and the world's link is unavailable for the first moments
/// of the session, while the daemon learns of the worker.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_11_21_a_request_the_connector_leaves_to_its_component_becomes_the_approval_the_component_read()
 {
    let Some(world) =
        Observing::start(Options::with(vec![Spec::decoder(1, "hostile-decoder")])).await
    else {
        return;
    };
    world.until_ready(1).await;
    let frame = request(7);
    world.send(&frame);
    let approval = approved(&world, "7").await;
    assert_eq!(approval.state, PendingState::Pending);

    // The decoder is named, the request's bytes are kept whole, and the projection is the
    // component's summary over the table's decisions in the table's words.
    let entry = world
        .broker()
        .decoding(approval.resource_id)
        .expect("the ledger reads")
        .expect("the interpretation is recorded with its decoder");
    assert_eq!(entry.plugin_id, package());
    assert_eq!(entry.binding_id, binding(1));
    assert_eq!(
        entry.package_digest,
        kr_protocol::scalars::Digest256::from_bytes([5; 32]),
        "the hash the decoding package was installed under"
    );
    assert_eq!(
        entry.projection.schema_version,
        kr_worker::broker::connectors::component_schema()
    );
    assert!(
        entry.projection.summary.contains("a request of"),
        "{}",
        entry.projection.summary
    );
    let offered: Vec<(&str, &str)> = entry
        .projection
        .decisions
        .iter()
        .map(|decision| (decision.option_id.as_str(), decision.label.as_str()))
        .collect();
    assert_eq!(offered, [("allow", "Allow"), ("deny", "Deny")]);
    let sent = frame.to_string();
    assert_eq!(entry.source_bytes.as_slice(), sent.as_bytes());
    assert_eq!(
        entry.source_digest,
        kr_protocol::scalars::Digest256::from_bytes(kr_cbor::sha256(sent.as_bytes())),
        "the digest names the bytes the decoder read"
    );

    // The component was given the request as the broker recorded it, and decoded it once.
    let account = world.raw_account(1).await.expect("the component answers");
    let given = format!(
        "decode=1;encode=0;last=native_protocol/7/{}/{:016x}",
        sent.len(),
        digest(sent.as_bytes())
    );
    assert!(account.contains(&given), "{account} does not say {given}");
    // And sent nothing: nothing was written to the upstream, whose answer is the terminal's or
    // a person's to give.
    assert!(
        world.written.lock().expect("not poisoned").is_empty(),
        "the upstream was written {:?}",
        world.written.lock().expect("not poisoned")
    );
}

/// KR-ACC-016: a decoder that answers what it was not asked makes no approval, and the terminal
/// answers the request as it would have without it.
///
/// An honest request goes first, so that nothing being made below is the decoder's doing. Each of
/// the others sets the component to answer one wrong way. For each the record keeps the request as
/// the opaque request it was, the ledger holds no interpretation, the native terminal's answer
/// reaches the upstream, and the binding's report names the kind of the refusal and carries none of
/// the words the component chose.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_acc_016_a_decoder_that_answers_what_it_was_not_asked_makes_no_approval_and_the_terminal_answers_the_request()
 {
    let Some(world) =
        Observing::start(Options::with(vec![Spec::decoder(1, "hostile-decoder")])).await
    else {
        return;
    };
    world.until_ready(1).await;
    world.send(&request(100));
    approved(&world, "100").await;

    let wrong = [
        ("!other-request", NotDecoded::OtherRequest),
        ("!unmapped", NotDecoded::UnmappedDecision),
        ("!duplicate", NotDecoded::DuplicateDecision),
        ("!no-decisions", NotDecoded::NoDecisions),
        ("!long-summary", NotDecoded::SummaryTooLong),
        ("!decline", NotDecoded::Declined),
        ("!trap", NotDecoded::Failed),
    ];
    for (number, (marker, kind)) in (101_u64..).zip(wrong) {
        world.send(&request_noting(number, marker));
        world.until_reason(1, kind.words()).await;
        let resource = until("the request to be recorded", || async {
            resource_for(&world, &number.to_string())
        })
        .await;
        assert!(
            !resource.interpretation_verified,
            "{marker} became an approval"
        );
        assert!(
            world
                .broker()
                .decoding(resource.resource_id)
                .expect("the ledger reads")
                .is_none(),
            "{marker} left a ledger entry"
        );
        world.terminal.write(&answer(number)).await;
        until_answered(&world, number).await;
    }

    // What the report carries of the component is counts and kinds. The identifiers and decisions
    // the component chose are not in it.
    let reason = world.reason(1);
    for chosen in ["another-request", "root-access"] {
        assert!(!reason.contains(chosen), "{reason}");
    }
    assert!(reason.contains("7 requests were not decoded"), "{reason}");
}

/// KR-ACC-016: a request that waits for its decode is not given to a component whose binding loses
/// the grant and the trust to decode it meanwhile, and the terminal's answer reaches the upstream
/// as it would have.
///
/// The task that asks components is held, the request is queued, the interpreter grant is
/// withdrawn, and the hold is released. The binding's report says why the request was refused, and
/// the component's account shows that it was never asked.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_acc_016_a_request_waiting_for_its_decode_is_not_given_to_a_component_whose_trust_was_withdrawn()
 {
    let Some(world) =
        Observing::start(Options::with(vec![Spec::decoder(1, "hostile-decoder")])).await
    else {
        return;
    };
    world.until_ready(1).await;
    let queue = world.broker().decode_queue();
    let hold = queue.hold();
    world.send(&request(61));
    until("the request to be queued for its decode", || async {
        (queue.len() == 1).then_some(())
    })
    .await;
    world
        .broker()
        .withdraw_grant(binding(1), BrokerGrant::ApprovalInterpreter)
        .expect("the grant is withdrawn");
    hold.release();

    world.until_reason(1, NotDecoded::Refused.words()).await;
    let account = world.raw_account(1).await.expect("the component answers");
    assert!(
        account.starts_with("decode=0;"),
        "the component was given a request after its trust was withdrawn: {account}"
    );
    let resource = resource_for(&world, "61").expect("the request is recorded");
    assert!(!resource.interpretation_verified);
    world.terminal.write(&answer(61)).await;
    until_answered(&world, 61).await;
}

/// KR-REQ-11.26: a request that the terminal answered while its decode was held is not interpreted
/// afterwards, and the native path went on.
///
/// The task that asks components is held, the upstream's request is recorded and queued, and the
/// native terminal answers it. When the hold is released the decode finds a request that is no
/// longer pending and asks nobody; the next request is decoded after it, so that the first has been
/// dealt with by then.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_11_26_a_request_answered_natively_while_its_decode_is_held_is_not_interpreted_afterwards()
 {
    let Some(world) =
        Observing::start(Options::with(vec![Spec::decoder(1, "hostile-decoder")])).await
    else {
        return;
    };
    world.until_ready(1).await;
    let queue = world.broker().decode_queue();
    let hold = queue.hold();
    world.send(&request(21));
    until("the request to be queued for its decode", || async {
        (queue.len() == 1).then_some(())
    })
    .await;

    world.terminal.write(&answer(21)).await;
    until_answered(&world, 21).await;
    hold.release();

    world.send(&request(22));
    approved(&world, "22").await;
    let first = resource_for(&world, "21").expect("the first request is recorded");
    assert!(!first.interpretation_verified);
    assert_ne!(first.state, PendingState::Pending, "{first:?}");
    assert!(
        world
            .broker()
            .decoding(first.resource_id)
            .expect("the ledger reads")
            .is_none()
    );
    let account = world.raw_account(1).await.expect("the component answers");
    assert!(
        account.contains("decode=1;"),
        "the component was asked about the answered request: {account}"
    );
}

/// KR-REQ-24.27 and KR-REQ-11.26: what a component is handed of a request made in privacy mode is
/// made in it, however long the request waited and whatever privacy mode is when it is decoded.
///
/// A request made outside privacy mode withholds nothing. A request recorded in it, whose decode is
/// held until privacy mode has ended, leaves the runtime's words withheld whenever it is decoded.
/// Privacy mode has stood on the connection by then, and that withholds them by itself, so this
/// case does not tell the hand-over's own withholding from it. Other cases of this file and of
/// `plugin_observation.rs`, and the lane case, hand the request over where privacy mode has not
/// stood on the connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_24_27_a_request_made_in_privacy_mode_withholds_the_runtimes_words_whenever_it_is_decoded()
 {
    let Some(world) =
        Observing::start(Options::with(vec![Spec::decoder(1, "hostile-decoder")])).await
    else {
        return;
    };
    world.until_ready(1).await;
    let lane = world.broker().observation();
    world.send(&request(31));
    approved(&world, "31").await;
    assert!(!lane.words_withheld());

    let queue = world.broker().decode_queue();
    let hold = queue.hold();
    let mut authority = world
        .hosted
        .daemon_connection(ControllerConnectionRole::Authority)
        .await;
    world.tell_privacy(&mut authority, 1, true).await;
    world.send(&request(32));
    until("the request to be queued for its decode", || async {
        (queue.len() == 1).then_some(())
    })
    .await;
    world.tell_privacy(&mut authority, 2, false).await;
    assert!(!lane.is_private());
    hold.release();

    approved(&world, "32").await;
    assert!(
        lane.words_withheld(),
        "the component was handed a request made in privacy mode and the runtime's words are not withheld"
    );
}

/// KR-REQ-24.27: a request keeps the privacy state it was recorded under through every decode,
/// including one made again after privacy mode has ended.
///
/// The request is recorded in privacy mode and its first decode is passed over, as a decode is when
/// the plugin runtime is away. Privacy mode ends and the request is decoded again. The component
/// that decodes it is handed a request made in privacy mode and the runtime's words are withheld;
/// after the runtime is replaced they are withheld again when the component that writes its answer
/// is handed it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_24_27_a_request_made_in_privacy_mode_is_still_one_when_it_is_decoded_again_after_it()
 {
    let Some(world) =
        Observing::start(Options::with(vec![Spec::decoder(1, "hostile-decoder")])).await
    else {
        return;
    };
    world.until_ready(1).await;
    let lane = world.broker().observation();
    let queue = world.broker().decode_queue();
    let hold = queue.hold();
    let mut authority = world
        .hosted
        .daemon_connection(ControllerConnectionRole::Authority)
        .await;
    world.tell_privacy(&mut authority, 1, true).await;
    world.send(&request_noting(61, "!answer"));
    until("the request to be queued for its decode", || async {
        (queue.len() == 1).then_some(())
    })
    .await;
    let (taken, dropped) = queue.take(|_| Verdict::Drop(NotDecoded::NotRegistered));
    assert!(taken.is_none() && dropped.len() == 1, "{dropped:?}");
    let recorded = resource_for(&world, "61").expect("the request is recorded");
    assert!(!recorded.interpretation_verified, "{recorded:?}");

    // Privacy mode ends, and the request is decoded again.
    world.tell_privacy(&mut authority, 2, false).await;
    assert!(!lane.is_private());
    let again = world
        .broker()
        .interpret_request(recorded.resource_id, kr_ipc::now_ms())
        .expect("the request is decoded again");
    assert!(again.is_none(), "{again:?}");
    until("the request to be queued again", || async {
        (queue.len() == 1).then_some(())
    })
    .await;
    hold.release();
    let approval = approved(&world, "61").await;
    assert!(
        lane.words_withheld(),
        "the component decoded again a request made in privacy mode and the runtime's words are not withheld"
    );

    // The runtime is replaced, and the new connection withholds nothing; the component that writes
    // the answer is handed the request's bytes once more, and the words are withheld again.
    let before = lane.connection();
    let host = world.hosted.published().expect("the runtime is published");
    plugin_world::kill(&host);
    until("the link to connect to a replacement runtime", || async {
        (lane.connection() > before).then_some(())
    })
    .await;
    world.until_ready(1).await;
    assert!(!lane.words_withheld());
    let mut owner = world.owner().await;
    let outcome = world
        .respond(&mut owner, approval.resource_id, "allow")
        .await;
    assert!(matches!(outcome, Outcome::Ok(_)), "{outcome:?}");
    until_answered(&world, 61).await;
    assert!(
        lane.words_withheld(),
        "the component wrote the answer to a request made in privacy mode and the runtime's words are not withheld"
    );
}

/// KR-REQ-24.27 and KR-REQ-11.33: the component that writes the answer to an approval made in
/// privacy mode is handed something made in it, and the runtime's words are withheld on the
/// connection that writes the answer.
///
/// The request is made and decoded in privacy mode. Privacy mode ends and the plugin runtime is
/// replaced, and the replacement's connection withholds nothing. The answer is written by the
/// component on the replacement, which is handed the request's bytes again, and the request is
/// still one made in privacy mode: the connection withholds the runtime's words.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_24_27_an_answer_written_for_a_request_made_in_privacy_mode_withholds_the_runtimes_words_on_its_connection()
 {
    let Some(world) =
        Observing::start(Options::with(vec![Spec::decoder(1, "hostile-decoder")])).await
    else {
        return;
    };
    world.until_ready(1).await;
    let lane = world.broker().observation();
    let mut authority = world
        .hosted
        .daemon_connection(ControllerConnectionRole::Authority)
        .await;
    world.tell_privacy(&mut authority, 1, true).await;
    world.send(&request_noting(51, "!answer"));
    let approval = approved(&world, "51").await;
    assert!(
        lane.words_withheld(),
        "the component decoded a request made in privacy mode and the runtime's words are not withheld"
    );

    // Privacy mode ends, the runtime that decoded it is killed, and the link connects to another.
    // A connection made with privacy mode off carries nothing the earlier one was handed.
    world.tell_privacy(&mut authority, 2, false).await;
    assert!(!lane.is_private());
    let before = lane.connection();
    let host = world.hosted.published().expect("the runtime is published");
    plugin_world::kill(&host);
    until("the link to connect to a replacement runtime", || async {
        (lane.connection() > before).then_some(())
    })
    .await;
    world.until_ready(1).await;
    assert!(
        !lane.words_withheld(),
        "the replacement's connection kept the words of the one that ended withheld"
    );

    let mut owner = world.owner().await;
    let outcome = world
        .respond(&mut owner, approval.resource_id, "allow")
        .await;
    assert!(matches!(outcome, Outcome::Ok(_)), "{outcome:?}");
    until_answered(&world, 51).await;
    let answers = answers_to(&world, 51);
    assert!(
        answers.len() == 1 && answers[0].contains(r#""via":"component""#),
        "the replacement component wrote the answer: {answers:?}"
    );
    assert!(
        lane.words_withheld(),
        "the component wrote the answer to a request made in privacy mode and the runtime's words are not withheld"
    );
}

/// KR-REQ-11.26: one binding's flood costs the others no more than its share of the queue, and
/// what is refused is counted where a person reads it.
///
/// The task that asks components is held and nine requests arrive for one binding. Eight are
/// queued and the ninth is refused and counted; when the hold is released the eight are decoded and
/// the ninth stays the opaque request it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_11_26_a_binding_has_a_share_of_the_decode_queue_and_a_request_past_it_is_counted() {
    let Some(world) =
        Observing::start(Options::with(vec![Spec::decoder(1, "hostile-decoder")])).await
    else {
        return;
    };
    world.until_ready(1).await;
    let queue = world.broker().decode_queue();
    let hold = queue.hold();
    for number in 41..=49 {
        world.send(&request(number));
    }
    world.until_reason(1, NotDecoded::QueueFull.words()).await;
    assert_eq!(queue.len(), 8);
    hold.release();

    for number in 41..=48 {
        approved(&world, &number.to_string()).await;
    }
    let refused = resource_for(&world, "49").expect("the refused request is recorded");
    assert!(!refused.interpretation_verified);
    assert!(
        world.reason(1).contains("1 request was not decoded"),
        "{}",
        world.reason(1)
    );
}

/// What a decode that waits at the plugin host's gate meets first: the gate, or the request read
/// and made an approval, which is what a host without the gate does with it.
async fn the_gate_or_the_approval(world: &Observing, id: &str) -> Option<HeldDecode> {
    until(
        "the decode to reach the gate or the request to be read",
        || async {
            if let Some(held) = world.a_decode_is_held() {
                return Some(Some(held));
            }
            approval_for(world, id).map(|_| None)
        },
    )
    .await
}

/// KR-REQ-05.07: the native terminal's answer reaches the upstream while the plugin runtime is
/// unavailable, for a request whose decode the runtime was holding when it ended.
///
/// The plugin host holds the component inside its decode of the request. The host is ended inside
/// the worker's wait for the answer, and the replacement's registration waits at the compile gate,
/// so the runtime stays away. The worker records no failure before the host ends. The terminal
/// answers that request, and the upstream is written the answer once, within a short bound and with
/// the runtime still away, so before the replacement is registered; the request settles and
/// nothing reads it afterwards.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_05_07_a_native_answer_reaches_the_server_while_the_plugin_runtime_is_unavailable() {
    let Some(world) =
        Observing::start(Options::with(vec![Spec::decoder(1, "hostile-decoder")])).await
    else {
        return;
    };
    world.until_ready(1).await;
    world.hold_the_decodes();
    let sent_at = Instant::now();
    world.send(&request(31));
    let held = the_gate_or_the_approval(&world, "31").await;
    assert!(
        held.is_some(),
        "the component read the request without its decode reaching the gate"
    );
    let held = held.expect("a held decode");
    let host = world.hosted.published().expect("the runtime is published");
    assert_eq!(held.host, host.pid.get(), "the host that holds the decode");
    assert_eq!(held.binding, service_id(1).to_string());
    assert_eq!(held.request, "31");
    assert!(
        !world.reason(1).contains("not decoded"),
        "{}",
        world.reason(1)
    );
    let waiting = resource_for(&world, "31").expect("the request is recorded");
    assert_eq!(waiting.state, PendingState::Pending);
    assert!(!waiting.interpretation_verified);

    kill_the_runtime(&world).await;
    assert!(
        sent_at.elapsed() <= KILL_WITHIN,
        "the host ended {:?} after the request was handed over; the worker waits {CALL_WAIT:?}",
        sent_at.elapsed()
    );
    until_the_replacement_waits(&world).await;

    world.terminal.write(&answer(31)).await;
    let answered_away = answered_within(&world, 31, ANSWER_WITHIN).await;
    if !answered_away {
        // The runtime is let back so that the answer can go and the case can end; the case fails
        // on the order below.
        world.let_the_decodes_go();
        world.let_the_compiles_go();
        until_answered(&world, 31).await;
    }
    assert!(
        answered_away,
        "the upstream was written the answer only after the runtime was let back"
    );
    assert!(
        world.a_compile_is_held() && !world.broker().observation().is_ready(binding(1)),
        "the runtime was back before the upstream was written the answer"
    );
    let answers = answers_to(&world, 31);
    assert_eq!(answers.len(), 1, "{answers:?}");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&answers[0]).expect("the answer is JSON"),
        answer(31)
    );
    let settled = until("the request to be settled", || async {
        resource_for(&world, "31").filter(|resource| resource.state != PendingState::Pending)
    })
    .await;
    assert!(!settled.interpretation_verified, "{settled:?}");

    // The runtime comes back, and nothing asks it about the request that was answered.
    world.let_the_decodes_go();
    world.let_the_compiles_go();
    world.until_ready(1).await;
    let account = world.raw_account(1).await.expect("the component answers");
    assert!(account.starts_with("decode=0;"), "{account}");
    assert_eq!(answers_to(&world, 31).len(), 1);
}

/// KR-REQ-05.07: a request whose plugin host ended during its decode is decoded after the
/// replacement, as the same request, from the bytes the broker kept, for the same binding, worker
/// and gateway, and the terminal answered nothing first.
///
/// The decode is held at the plugin host's gate and the host is ended inside the worker's wait. The
/// request stays pending and uninterpreted, and the upstream is written nothing. The replacement
/// registers the component, the gate is open for it, the worker queues the request to be decoded
/// again as the component is made ready, and the component decodes it once.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_05_07_a_request_whose_host_is_killed_during_its_held_decode_is_decoded_after_the_replacement()
 {
    let Some(world) =
        Observing::start(Options::with(vec![Spec::decoder(1, "hostile-decoder")])).await
    else {
        return;
    };
    world.until_ready(1).await;
    let worker = std::sync::Arc::clone(world.broker());
    let lane = world.broker().observation();
    let connection = lane.connection();
    world.hold_the_decodes();
    let frame = request(41);
    let sent = frame.to_string();
    let sent_at = Instant::now();
    world.send(&frame);
    let held = the_gate_or_the_approval(&world, "41").await;
    assert!(
        held.is_some(),
        "the component read the request without its decode reaching the gate"
    );
    let held = held.expect("a held decode");
    assert_eq!(held.binding, service_id(1).to_string());
    assert_eq!(held.request, "41");
    let stranded = resource_for(&world, "41").expect("the request is recorded");
    assert_eq!(stranded.state, PendingState::Pending);
    assert!(!stranded.interpretation_verified);

    kill_the_runtime(&world).await;
    assert!(
        sent_at.elapsed() <= KILL_WITHIN,
        "the host ended {:?} after the request was handed over; the worker waits {CALL_WAIT:?}",
        sent_at.elapsed()
    );
    // The runtime being lost clears what the binding's report says of its component, so what the
    // worker made of the failed decode is read from the request: it is as it was.
    until_the_replacement_waits(&world).await;
    assert_eq!(resource_for(&world, "41"), Some(stranded.clone()));
    assert!(
        world.written.lock().expect("not poisoned").is_empty(),
        "the upstream was written {:?}",
        world.written.lock().expect("not poisoned")
    );

    // The replacement registers the component with the gate open, and decodes the request.
    // The task that asks components stops before it takes a job, so that what the worker queues
    // for the replacement is counted before anything asks it.
    let queue = world.broker().decode_queue();
    let hold = queue.hold();
    // The task is woken and waited for at the hold, or it could take the job before the count.
    queue.wake();
    until(
        "the task that asks components to stop at the hold",
        || async { hold.parked().then_some(()) },
    )
    .await;
    world.let_the_decodes_go();
    world.let_the_compiles_go();
    world.until_ready(1).await;
    assert_eq!(
        queue.len(),
        1,
        "the request whose host ended was not queued to be decoded again"
    );
    hold.release();
    let approval = approved(&world, "41").await;
    assert_eq!(approval.resource_id, stranded.resource_id);
    assert_eq!(approval.request, stranded.request);
    assert_eq!(approval.source_generation, stranded.source_generation);
    assert_eq!(approval.recorded_at, stranded.recorded_at);
    assert_eq!(approval.application_instance_id, instance());
    assert_eq!(approval.state, PendingState::Pending);
    let entry = world
        .broker()
        .decoding(approval.resource_id)
        .expect("the ledger reads")
        .expect("the interpretation is recorded with its decoder");
    assert_eq!(entry.binding_id, binding(1));
    assert_eq!(entry.plugin_id, package());
    assert_eq!(entry.source_bytes.as_slice(), sent.as_bytes());
    assert_eq!(
        entry.source_digest,
        kr_protocol::scalars::Digest256::from_bytes(kr_cbor::sha256(sent.as_bytes()))
    );
    assert!(std::sync::Arc::ptr_eq(&worker, world.broker()));
    assert!(
        lane.connection() > connection,
        "the link is on a later connection"
    );
    let replacement = world.hosted.published().expect("the runtime is published");
    assert_ne!(replacement.pid.get(), held.host, "another host decoded it");
    let account = world.raw_account(1).await.expect("the component answers");
    let given = format!(
        "decode=1;encode=0;last=native_protocol/41/{}/{:016x}",
        sent.len(),
        digest(sent.as_bytes())
    );
    assert!(account.contains(&given), "{account} does not say {given}");
    assert!(
        world.written.lock().expect("not poisoned").is_empty(),
        "the terminal answered first"
    );
}

/// The lines the upstream was written that answer request `id`.
fn answers_to(world: &Observing, id: u64) -> Vec<String> {
    let wanted = format!("\"id\":{id},\"result\"");
    world
        .written
        .lock()
        .expect("not poisoned")
        .iter()
        .filter(|line| line.contains(&wanted))
        .cloned()
        .collect()
}

/// KR-REQ-11.21 and KR-REQ-11.33: the answer to an approval a component read is the bytes that
/// component encoded, and the upstream is written them once.
///
/// The component marks what it writes, so the case tells its bytes from the connector table's. It is
/// asked once to decode and once to encode.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_11_33_an_approval_a_component_read_is_answered_with_the_bytes_that_component_encoded()
 {
    let Some(world) =
        Observing::start(Options::with(vec![Spec::decoder(1, "hostile-decoder")])).await
    else {
        return;
    };
    world.until_ready(1).await;
    world.send(&request_noting(7, "!answer"));
    let approval = approved(&world, "7").await;
    let mut owner = world.owner().await;
    let outcome = world
        .respond(&mut owner, approval.resource_id, "allow")
        .await;
    assert!(matches!(outcome, Outcome::Ok(_)), "{outcome:?}");

    until_answered(&world, 7).await;
    let answers = answers_to(&world, 7);
    assert_eq!(answers.len(), 1, "{answers:?}");
    assert!(
        answers[0].contains(r#""via":"component""#),
        "the upstream was written the table's answer and not the component's: {}",
        answers[0]
    );
    let account = world.raw_account(1).await.expect("the component answers");
    assert!(
        account.starts_with("decode=1;encode=1;"),
        "the component was asked once to decode and once to encode: {account}"
    );
}

/// KR-REQ-11.21: an approval the connector's table read is answered with the table's bytes, and the
/// plugin host is not asked to encode it, though another package's binding on the instance ships a
/// component that could.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_11_21_an_approval_the_table_read_is_answered_with_the_tables_bytes_and_no_encode_is_made()
 {
    let Some(world) = Observing::start(Options::with(vec![
        Spec::interpreter(1),
        Spec::decoder(2, "hostile-decoder").of_another_package(),
    ]))
    .await
    else {
        return;
    };
    world.until_ready(2).await;
    world.send(&request_noting(8, "!answer"));
    let approval = approved(&world, "8").await;
    let mut owner = world.owner().await;
    let outcome = world
        .respond(&mut owner, approval.resource_id, "allow")
        .await;
    assert!(matches!(outcome, Outcome::Ok(_)), "{outcome:?}");

    until_answered(&world, 8).await;
    assert_eq!(
        answers_to(&world, 8),
        [r#"{"id":8,"result":{"outcome":"allow"}}"#]
    );
    let account = world.raw_account(2).await.expect("the component answers");
    assert!(
        account.starts_with("decode=0;encode=0;"),
        "no component was asked about a request the table read: {account}"
    );
}

/// KR-REQ-11.38: a long wait for a person is a durable resource in the worker's ledger and not a
/// component's call that stays open.
///
/// Three requests the upstream waits on are each read into an approval by the component, and the
/// person answers none of them. Each approval is a pending resource that the broker records as
/// durable, and a second connection to the session's journal file, which shares nothing with the
/// broker's own, finds the three records there, pending and durable, under the resource
/// identifiers the broker gave. While the three wait, the component takes another call and has
/// decoded each of them once and encoded none: a decode that stayed open for the person would hold
/// the binding's thread, and neither the later requests nor that call would be served. The person
/// then answers the middle one, the first and the last, in that order, and the component, which is
/// asked to encode each answer when it is given, has its answer written to the upstream once and
/// for its own request.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_11_38_an_approval_waiting_for_a_person_holds_no_call_of_the_component() {
    let Some(world) =
        Observing::start(Options::with(vec![Spec::decoder(1, "hostile-decoder")])).await
    else {
        return;
    };
    world.until_ready(1).await;
    for number in [21, 22, 23] {
        world.send(&request_noting(number, "!answer"));
    }
    let mut approvals = Vec::new();
    for number in [21, 22, 23] {
        let approval = approved(&world, &number.to_string()).await;
        assert_eq!(approval.state, PendingState::Pending);
        assert_eq!(
            approval.durability,
            Durability::Durable,
            "the wait for request {number} is recorded in memory only"
        );
        approvals.push(approval);
    }

    // The records are in the journal file, read by a connection of the case's own.
    let journal = rusqlite::Connection::open(
        world
            .hosted
            .environment()
            .journal_database(world.hosted.session_id),
    )
    .expect("the session's journal opens");
    for (number, approval) in [21, 22, 23].into_iter().zip(&approvals) {
        let (resource, state, durability): (Vec<u8>, String, String) = journal
            .query_row(
                "SELECT resource_id, state, durability FROM broker_pending \
                 WHERE upstream_request_id = ?1",
                [number.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap_or_else(|error| {
                panic!("request {number} has no record in the journal: {error}")
            });
        assert_eq!(resource, approval.resource_id.get().as_bytes().as_slice());
        assert_eq!(state, PendingState::Pending.as_str());
        assert_eq!(durability, Durability::Durable.as_str());
    }

    // All three wait, and the component, which has decoded each once, answers a call of its own.
    let account = world.raw_account(1).await.expect("the component answers");
    assert!(
        account.starts_with("decode=3;encode=0;"),
        "the component was asked about the three waiting requests: {account}"
    );
    for number in [21, 22, 23] {
        assert!(
            answers_to(&world, number).is_empty(),
            "request {number} was answered with nobody having answered it"
        );
    }

    let mut owner = world.owner().await;
    for index in [1, 0, 2] {
        let outcome = world
            .respond(&mut owner, approvals[index].resource_id, "allow")
            .await;
        assert!(matches!(outcome, Outcome::Ok(_)), "{outcome:?}");
        let number = 21 + u64::try_from(index).expect("a small index");
        until_answered(&world, number).await;
    }
    for number in [21, 22, 23] {
        let answers = answers_to(&world, number);
        assert_eq!(
            answers.len(),
            1,
            "request {number} was not answered exactly once"
        );
        assert!(
            answers[0].contains(r#""via":"component""#),
            "request {number} was answered with the table's bytes and not the component's: {}",
            answers[0]
        );
    }
    let account = world.raw_account(1).await.expect("the component answers");
    assert!(
        account.starts_with("decode=3;encode=3;"),
        "the component decoded and encoded each request once: {account}"
    );
}

/// Asks `world` to answer request `id` with its component's bytes, runs `disturb` while the
/// encoding is held after the component has replied, and returns what the answer came to.
async fn answered_while(
    world: &Observing,
    id: u64,
    disturb: impl AsyncFnOnce(&Observing, &PendingResource),
) -> Outcome {
    world.send(&request_noting(id, "!answer"));
    let approval = approved(world, &id.to_string()).await;
    let hold = world.broker().component_calls().hold_encodings();
    let mut owner = world.owner().await;
    let responding = world.respond(&mut owner, approval.resource_id, "allow");
    let disturbing = async {
        until("the encoding to be held", || async {
            hold.parked().then_some(())
        })
        .await;
        disturb(world, &approval).await;
        hold.release();
    };
    let (outcome, ()) = tokio::join!(responding, disturbing);
    outcome
}

/// What a failed call says it failed with.
fn failed_with(outcome: &Outcome) -> ErrorCode {
    match outcome {
        Outcome::Error(error) => error.code,
        Outcome::Ok(_) => panic!("the answer was accepted"),
    }
}

/// KR-REQ-11.33: a native answer that arrives while the component encodes wins. The request is
/// resolved by it, the component's answer is refused as the answer to a resolved request, and the
/// upstream is written one answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_11_33_a_native_answer_that_comes_while_the_component_encodes_wins() {
    let Some(world) =
        Observing::start(Options::with(vec![Spec::decoder(1, "hostile-decoder")])).await
    else {
        return;
    };
    world.until_ready(1).await;
    let outcome = answered_while(&world, 30, async |world, _| {
        world.terminal.write(&answer(30)).await;
        until_answered(world, 30).await;
        until("the request to be resolved", || async {
            resource_for(world, "30").filter(|resource| resource.state == PendingState::Resolved)
        })
        .await;
    })
    .await;
    assert_eq!(failed_with(&outcome), ErrorCode::QuestionResolved);
    let answers = answers_to(&world, 30);
    assert_eq!(answers.len(), 1, "{answers:?}");
    assert!(
        !answers[0].contains("via"),
        "the one answer upstream is the terminal's: {}",
        answers[0]
    );
}

/// KR-REQ-11.33: the conversation the terminal is in changing while the component encodes leaves the
/// answer unsent. The answer was written for a request of the conversation that has been left.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_11_33_a_thread_that_changes_while_the_component_encodes_leaves_the_answer_unsent() {
    let Some(world) =
        Observing::start(Options::with(vec![Spec::decoder(1, "hostile-decoder")])).await
    else {
        return;
    };
    world.until_ready(1).await;
    let outcome = answered_while(&world, 31, async |world, _| {
        world
            .broker()
            .advance_binding(
                instance(),
                Some(kr_protocol::ids::AgentThreadId::new("thread-2").expect("a thread")),
                kr_protocol::scalars::TimestampMs::new(9),
            )
            .expect("the terminal selects another conversation");
    })
    .await;
    failed_with(&outcome);
    assert!(answers_to(&world, 31).is_empty());
}

/// KR-REQ-11.33: the grant to interpret approvals being withdrawn while the component encodes
/// leaves the answer unsent, and the terminal answers the request.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_11_33_a_grant_withdrawn_while_the_component_encodes_leaves_the_answer_unsent() {
    let Some(world) =
        Observing::start(Options::with(vec![Spec::decoder(1, "hostile-decoder")])).await
    else {
        return;
    };
    world.until_ready(1).await;
    let outcome = answered_while(&world, 32, async |world, _| {
        world
            .broker()
            .withdraw_grant(binding(1), BrokerGrant::ApprovalInterpreter)
            .expect("the grant is withdrawn");
    })
    .await;
    failed_with(&outcome);
    assert!(answers_to(&world, 32).is_empty());
    world.terminal.write(&answer(32)).await;
    until_answered(&world, 32).await;
}

/// KR-REQ-11.33: the decoder's trust to answer being withdrawn while the component encodes leaves
/// the answer unsent, and the terminal answers the request.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_11_33_a_trust_withdrawn_while_the_component_encodes_leaves_the_answer_unsent() {
    let Some(world) =
        Observing::start(Options::with(vec![Spec::decoder(1, "hostile-decoder")])).await
    else {
        return;
    };
    world.until_ready(1).await;
    let outcome = answered_while(&world, 33, async |world, _| {
        world
            .broker()
            .withdraw_answering(binding(1))
            .expect("the trust to answer is withdrawn");
    })
    .await;
    failed_with(&outcome);
    assert!(answers_to(&world, 33).is_empty());
    world.terminal.write(&answer(33)).await;
    until_answered(&world, 33).await;
}

/// KR-REQ-11.21: bytes a component returns are data, and become an answer only if they are one. Each
/// of these is refused by the core with nothing sent: an answer to another request, to the right
/// one with its identifier as another JSON type, one that is a request, one that is an error, one
/// that is both a result and an error, one that names a member twice, at the top or inside the
/// result, and one that holds a line break. The request stays the opaque one it was, the terminal
/// answers it, and the binding's report says only that the bytes were not an answer.
///
/// KR-ACC-016, the part about a malicious decoder's bytes: each of the spoiled answers a hostile
/// component returns is refused by the core with nothing written to the upstream, the terminal
/// answers the request, and the binding's report records that the bytes were not an answer. Not
/// shown here: a component that traps, declines or never returns, or the third fault disabling the
/// binding.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_11_21_bytes_that_are_not_an_answer_to_the_request_are_refused_and_nothing_is_sent()
{
    let Some(world) =
        Observing::start(Options::with(vec![Spec::decoder(1, "hostile-decoder")])).await
    else {
        return;
    };
    world.until_ready(1).await;
    let mut owner = world.owner().await;
    let spoilt = [
        "!answer-other-id",
        "!answer-retyped-id",
        "!answer-method",
        "!answer-error",
        "!answer-both",
        "!answer-nested",
        "!answer-twice",
        "!answer-newline",
    ];
    for (number, marker) in (50_u64..).zip(spoilt) {
        world.send(&request_noting(number, marker));
        let approval = approved(&world, &number.to_string()).await;
        // Whatever the bytes spoil, nothing at all is written to the upstream: a line that names
        // another request, or none, is not found by the request's own identifier. The upstream's
        // lines are recorded in the order they were written, so once the terminal's own answer is
        // recorded, anything the refused answer wrote would be recorded before it.
        let written = world.written.lock().expect("not poisoned").len();
        let outcome = world
            .respond(&mut owner, approval.resource_id, "allow")
            .await;
        failed_with(&outcome);
        world.terminal.write(&answer(number)).await;
        let expected = answer(number);
        let lines = until(
            "the terminal's answer to be written to the upstream",
            || async {
                let lines = world.written.lock().expect("not poisoned").clone();
                lines
                    .iter()
                    .skip(written)
                    .any(|line| {
                        serde_json::from_str::<serde_json::Value>(line)
                            .is_ok_and(|seen| seen == expected)
                    })
                    .then_some(lines)
            },
        )
        .await;
        assert_eq!(
            lines.len(),
            written + 1,
            "{marker} was sent before the terminal's answer: {:?}",
            &lines[written..]
        );
    }
    let reason = world.reason(1);
    assert!(
        reason.contains(kr_worker::broker::encode::NotEncoded::NotAnAnswer.words()),
        "{reason}"
    );
    assert!(reason.contains("8 answers were not written"), "{reason}");

    // The same request, answered by a component that returns a true answer, is sent.
    world.send(&request_noting(60, "!answer"));
    let approval = approved(&world, "60").await;
    let outcome = world
        .respond(&mut owner, approval.resource_id, "allow")
        .await;
    assert!(matches!(outcome, Outcome::Ok(_)), "{outcome:?}");
}

/// KR-REQ-11.21 and KR-ACC-016: a component that traps, declines or never returns writes no
/// answer. Nothing is sent, the terminal answers the request, and the third fault within a minute
/// disables the binding. A fault the component declares itself is not one of the three.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_acc_016_a_component_that_faults_while_it_encodes_writes_no_answer_and_is_disabled_at_the_third()
 {
    let Some(world) =
        Observing::start(Options::with(vec![Spec::decoder(1, "hostile-decoder")])).await
    else {
        return;
    };
    world.until_ready(1).await;
    let mut owner = world.owner().await;
    for (number, marker) in (70_u64..).zip([
        "!encode-decline",
        "!encode-trap",
        "!encode-spin",
        "!encode-trap",
    ]) {
        world.send(&request_noting(number, marker));
        let approval = approved(&world, &number.to_string()).await;
        let outcome = world
            .respond(&mut owner, approval.resource_id, "allow")
            .await;
        failed_with(&outcome);
        assert!(
            answers_to(&world, number).is_empty(),
            "{marker} sent an answer"
        );
        world.terminal.write(&answer(number)).await;
        until_answered(&world, number).await;
    }
    until("the third fault to disable the binding", || async {
        (world.report(1)?.state == kr_protocol::admission::ComponentState::Disabled).then_some(())
    })
    .await;
}

/// KR-REQ-11.21 and KR-REQ-11.33: the action a package declares to answer an approval is answered
/// by the component that read the request, as the approval method is. The upstream is written the
/// component's bytes once, and a native answer that comes while the component encodes wins here
/// too.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_11_33_the_action_that_answers_an_approval_is_answered_by_the_component_that_read_it()
 {
    let Some(world) = Observing::start(Options::with(vec![
        Spec::decoder(1, "hostile-decoder").answering(),
    ]))
    .await
    else {
        return;
    };
    world.until_ready(1).await;
    let mut owner = world.owner().await;

    world.send(&request_noting(80, "!answer"));
    let approval = approved(&world, "80").await;
    let outcome = world
        .invoke_answer(&mut owner, approval.resource_id, "allow")
        .await;
    assert!(matches!(outcome, Outcome::Ok(_)), "{outcome:?}");
    until_answered(&world, 80).await;
    let answers = answers_to(&world, 80);
    assert_eq!(answers.len(), 1, "{answers:?}");
    assert!(
        answers[0].contains(r#""via":"component""#),
        "{}",
        answers[0]
    );

    world.send(&request_noting(81, "!answer"));
    let approval = approved(&world, "81").await;
    let hold = world.broker().component_calls().hold_encodings();
    let responding = world.invoke_answer(&mut owner, approval.resource_id, "allow");
    let natively = async {
        until("the encoding to be held", || async {
            hold.parked().then_some(())
        })
        .await;
        world.terminal.write(&answer(81)).await;
        until_answered(&world, 81).await;
        until("the request to be resolved", || async {
            resource_for(&world, "81").filter(|resource| resource.state == PendingState::Resolved)
        })
        .await;
        hold.release();
    };
    let (outcome, ()) = tokio::join!(responding, natively);
    assert_eq!(failed_with(&outcome), ErrorCode::QuestionResolved);
    let answers = answers_to(&world, 81);
    assert_eq!(answers.len(), 1, "{answers:?}");
    assert!(!answers[0].contains("via"), "{}", answers[0]);
}

/// KR-REQ-11.25: a binding that holds no trust to decode reads no request into an approval,
/// whatever component it ships. The request stays the opaque one it was, the rich answer to it is
/// refused, the component is not asked and the binding's report counts nothing as not decoded, and
/// the terminal answers the request.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_11_25_a_binding_without_decoding_trust_reads_no_request_and_the_rich_answer_is_refused()
 {
    let Some(world) = Observing::start(Options::with(vec![Spec::observer(1)])).await else {
        return;
    };
    world.until_ready(1).await;
    world.send(&request(95));
    let recorded = until("the request to be recorded", || async {
        resource_for(&world, "95")
    })
    .await;
    // The upstream's frames are read in order, so the terminal's round trip is answered after the
    // request has been recorded and given to whoever decodes it.
    world.terminal.round_trip(96).await;
    assert!(
        !resource_for(&world, "95")
            .expect("the request is recorded")
            .interpretation_verified
    );
    let mut owner = world.owner().await;
    let outcome = world
        .respond(&mut owner, recorded.resource_id, "allow")
        .await;
    failed_with(&outcome);
    assert!(answers_to(&world, 95).is_empty());
    assert!(
        !world.reason(1).contains("not decoded"),
        "no request was given to the component: {}",
        world.reason(1)
    );
    world.terminal.write(&answer(95)).await;
    until_answered(&world, 95).await;
}

/// KR-REQ-11.26: a request whose conversation changed while it waited for its decode is not given
/// to the component: it was made in a generation the instance has left. The request made after the
/// change is decoded.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_11_26_a_request_of_a_generation_the_instance_has_left_is_not_given_to_the_component()
 {
    let Some(world) =
        Observing::start(Options::with(vec![Spec::decoder(1, "hostile-decoder")])).await
    else {
        return;
    };
    world.until_ready(1).await;
    let queue = world.broker().decode_queue();
    let hold = queue.hold();
    world.send(&request(97));
    until("the request to be queued for its decode", || async {
        (queue.len() == 1).then_some(())
    })
    .await;
    world
        .broker()
        .advance_binding(
            instance(),
            Some(kr_protocol::ids::AgentThreadId::new("thread-3").expect("a thread")),
            kr_protocol::scalars::TimestampMs::new(9),
        )
        .expect("the terminal selects another conversation");
    hold.release();

    world.send(&request(98));
    approved(&world, "98").await;
    assert!(
        resource_for(&world, "97").is_none_or(|resource| !resource.interpretation_verified),
        "a request of the conversation that was left became an approval"
    );
    let account = world.raw_account(1).await.expect("the component answers");
    assert!(
        account.starts_with("decode=1;"),
        "the component was given the request of the conversation that was left: {account}"
    );
}

/// A start of a plugin host still under way when a world ends is one the record does not hold yet,
/// and the host it makes goes on running after the test: the world's teardown says so and does not
/// pass for a world with nothing left, and says nothing once the start has been recorded.
#[test]
fn a_start_of_a_host_still_under_way_when_the_world_ends_is_reported() {
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::Duration;

    use kr_controller::supervision::{
        LaunchOutcome, ServiceLaunch, WorkerLaunch, WorkerSupervisor,
    };

    /// A service manager whose start does not return until it is told to.
    #[derive(Debug)]
    struct Slow {
        entered: Mutex<mpsc::Sender<()>>,
        released: Mutex<mpsc::Receiver<()>>,
    }
    impl WorkerSupervisor for Slow {
        fn start(&self, _launch: &WorkerLaunch) -> LaunchOutcome {
            LaunchOutcome::NotStarted {
                detail: "this stand-in starts no worker".to_owned(),
            }
        }

        fn start_service(&self, _launch: &ServiceLaunch) -> LaunchOutcome {
            self.entered
                .lock()
                .expect("not poisoned")
                .send(())
                .expect("the case is listening");
            let _ = self.released.lock().expect("not poisoned").recv();
            LaunchOutcome::NotStarted {
                detail: "this stand-in starts nothing".to_owned(),
            }
        }

        fn describe(&self) -> &'static str {
            "a service manager that is slow to answer"
        }
    }

    let (entered, has_entered) = mpsc::channel();
    let (release, released) = mpsc::channel();
    let tree = kr_ipc::testing::TempHost::create();
    let supervisor = Arc::new(plugin_world::Supervisor {
        launched: Mutex::new(None),
        services: Arc::default(),
        service: Box::new(Slow {
            entered: Mutex::new(entered),
            released: Mutex::new(released),
        }),
        host_arguments: Vec::new(),
        gate: plugin_world::StartGate::default(),
    });
    let launch = ServiceLaunch {
        label: "kr-plugin-host-6f0c2b1e-3a4d-4c5b-8e7f-0a1b2c3d4e5f".to_owned(),
        program: "/bin/true".into(),
        arguments: Vec::new(),
        jobs_directory: tree.environment().jobs_dir(),
        working_directory: tree.root().to_path_buf(),
    };
    let starting = {
        let supervisor = Arc::clone(&supervisor);
        std::thread::spawn(move || supervisor.start_service(&launch))
    };
    has_entered.recv().expect("the start is under way");
    let ending = plugin_world::HostEnding {
        services: Arc::clone(&supervisor.services),
        environment: tree.environment(),
        root: tree.root().to_path_buf(),
        supervisor: Some(Arc::clone(&supervisor)),
    };

    let first = ending.end(Duration::from_millis(300));
    // Let the start go before anything is asserted, so that a case that fails here does not wait
    // for the world's teardown to give up on it.
    release.send(()).expect("the start is waiting");
    starting.join().expect("the start ended");
    let why = first.expect_err("a start still under way is reported");
    assert!(why.contains("1 starts of a host"), "{why}");
    ending
        .end(Duration::from_secs(5))
        .expect("a start that has been recorded is no reason to fail the world");
}

/// A plugin host the world's record does not hold is a unit of the user's service manager that
/// runs on after the test, and the world's teardown stops it by its name when the case ends badly:
/// the unit is gone once the case has panicked, and it was running before.
///
/// The unit runs in the tree, as a host's does, and the record is empty, which is what a start
/// that was recorded too late or not at all leaves.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "starts transient units in this account's own service manager (`systemctl --user`), so \
            an ordinary run on a person's machine does not run it; \
            `scripts/service-manager-cases.sh` runs it"]
fn a_unit_the_record_does_not_hold_is_gone_when_the_world_ends_badly() {
    use kr_controller::supervision::{
        LaunchOutcome, ServiceLaunch, SystemdSupervisor, WorkerSupervisor as _,
    };

    /// Whether the user's service manager still has the unit `label`.
    fn loaded(label: &str) -> bool {
        let shown = std::process::Command::new("systemctl")
            .args([
                "--user",
                "show",
                "--property=LoadState",
                "--value",
                &format!("{label}.service"),
            ])
            .output()
            .expect("systemctl runs");
        assert!(
            shown.status.success(),
            "the user manager could not say whether it has {label}: {}",
            String::from_utf8_lossy(&shown.stderr)
        );
        String::from_utf8_lossy(&shown.stdout).trim() != "not-found"
    }

    /// The unit this case made, stopped by its exact name when the case ends however it ends, so
    /// that a failing assertion below leaves nothing of this case on the machine.
    struct OwnUnit(String);
    impl Drop for OwnUnit {
        fn drop(&mut self) {
            let unit = format!("{}.service", self.0);
            for verb in ["stop", "reset-failed"] {
                let _ = std::process::Command::new("systemctl")
                    .args(["--user", verb, &unit])
                    .output();
            }
        }
    }

    assert!(
        SystemdSupervisor::available(),
        "this account has no user service manager to ask, so this check cannot run here"
    );
    let tree = kr_ipc::testing::TempHost::create();
    let label = format!("kr-plugin-host-{}", kr_ipc::new_uuid());
    let _own = OwnUnit(label.clone());

    let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ending = plugin_world::HostEnding {
            services: plugin_world::Services::default(),
            environment: tree.environment(),
            root: tree.root().to_path_buf(),
            supervisor: None,
        };
        // The program is the system's own and runs for five minutes, which keeps its unit.
        let outcome = SystemdSupervisor::new().start_service(&ServiceLaunch {
            label: label.clone(),
            program: "/bin/sleep".into(),
            arguments: vec!["300".to_owned()],
            jobs_directory: tree.environment().jobs_dir(),
            working_directory: tree.root().to_path_buf(),
        });
        assert!(
            !matches!(outcome, LaunchOutcome::NotStarted { .. }),
            "the unit was started: {outcome:?}"
        );
        assert!(loaded(&label), "{label} runs before the world ends");
        panic!("the case ends badly, with a unit running that the record does not hold");
    }));
    assert!(ended.is_err(), "the case ended badly");
    assert!(
        !loaded(&label),
        "{label} is still loaded after the world it ran in ended"
    );
}
