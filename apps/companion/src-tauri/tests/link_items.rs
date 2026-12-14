//! The quiet items that ask this phone to open a web address, viewed and opened the way the page
//! does, on the session's own worker.
//!
//! Each test calls a command through the invoke path, and the session's worker is one this test
//! scripts over a real local endpoint, so the worker sees exactly the reads the application makes.
//! The platform's opener is a stand-in that records what it is given: no case opens an address or
//! starts a browser.

#![cfg(unix)]

mod question_page;
mod scripted_worker;

use question_page::{Page, answered};

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use companion_platform::link::HandOff;
use kr_crypto::keys::DeviceKeys;
use kr_protocol::identity::{ProcessStartIdentity, ProcessStartSource};
use kr_protocol::ids::{
    ApplicationInstanceId, BuildId, CapabilityId, ConnectionId, QuestionId, QuestionRevision,
    SessionEpoch,
};
use kr_protocol::method::Method;
use kr_protocol::pairing::{DeviceName, DevicePlatform};
use kr_protocol::question::{
    QUESTION_ITEMS_CAPABILITY, Question, QuestionCancelParams, QuestionKind, QuestionReadParams,
    QuestionReadResult, QuestionResolveResult, QuestionSource, QuestionState, QuietItem,
};
use kr_protocol::scalars::{CanonicalSet, Nullable, TimestampMs, Uuid};
use scripted_worker::{CallKind, Challenge, Link, ScriptedWorker};
use serde_json::{Value, json};
use tauri::Manager as _;

/// The address the items carry unless a case says otherwise.
const ADDRESS: &str = "https://example.com/reports/latest";

/// The line the page draws for [`ADDRESS`].
const DRAWN: &str = "example.com/reports/latest";

/// When the items in these cases end: far ahead of the clock, as a pending item's end is. The desk
/// lets go of an idle entry once the clock is a day past the end of its item, so an end in the past
/// would drop an item that was never opened at the next view; the case of an open that was taken
/// gives the item such an end on purpose.
const ENDS_AT_MS: u64 = 4_000_000_000_000;

/// An end that lies long in the past: a day and a second after the epoch.
const LONG_PAST_MS: u64 = 1_000 + 86_400_000;

fn item_id() -> QuestionId {
    QuestionId::new(Uuid::from_bytes([7; 16]))
}

/// A quiet item that carries `address`, as the worker lists it.
fn item(worker: &ScriptedWorker, revision: u64, state: QuestionState, address: &str) -> Question {
    Question {
        question_id: item_id(),
        revision: QuestionRevision::new(revision),
        state,
        session_id: worker.session_id,
        session_epoch: SessionEpoch::V1,
        kind: QuestionKind::Item,
        context: String::new(),
        question: String::new(),
        choices: Vec::new(),
        source: QuestionSource {
            application_instance_id: ApplicationInstanceId::new(Uuid::from_bytes([2; 16])),
            process: ProcessStartIdentity::new(4242, ProcessStartSource::MacosProcBsdInfo, 77),
            executable: Nullable::null(),
            agent_label: Nullable::null(),
            connection_id: ConnectionId::new(Uuid::from_bytes([1; 16])),
            launch_channel: true,
            session_member: true,
            ancestry: true,
            agent_binding_revision: Nullable::null(),
        },
        created_at_ms: TimestampMs::new(1_000),
        expires_at_ms: TimestampMs::new(ENDS_AT_MS),
        answer: Nullable::null(),
        resolved_at_ms: Nullable::null(),
        item: Nullable::some(QuietItem::Link {
            address: Nullable::some(address.to_owned()),
        }),
    }
}

fn read_of(question: Question) -> QuestionReadResult {
    QuestionReadResult {
        questions: vec![question],
    }
}

fn params(worker: &ScriptedWorker, revision: u64) -> Value {
    json!({ "params": {
        "session_id": worker.session_id.to_string(),
        "question_id": item_id().to_string(),
        "expected_revision": revision.to_string()
    } })
}

fn open_params(worker: &ScriptedWorker, revision: u64, drawn: &str) -> Value {
    json!({ "params": {
        "session_id": worker.session_id.to_string(),
        "question_id": item_id().to_string(),
        "expected_revision": revision.to_string(),
        "drawn": drawn
    } })
}

/// Replaces the platform's opener with one that records each address it is given, and answers
/// `answer` for each: what handing the address over came to. It starts no browser.
fn opener(page: &Page, answer: HandOff) -> Arc<Mutex<Vec<String>>> {
    let opened = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&opened);
    page.app
        .state::<companion_tauri::AppState>()
        .link_items()
        .use_opener(move |href| {
            seen.lock()
                .expect("the record of opened addresses")
                .push(href.to_owned());
            answer
        });
    opened
}

fn opened_so_far(opened: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
    opened
        .lock()
        .expect("the record of opened addresses")
        .clone()
}

/// Views the item for the first time: the page calls, the worker's link arrives, and the worker
/// lists `listed`. The link, and what the page was told.
async fn first_view(
    worker: &mut ScriptedWorker,
    page: &Page,
    revision: u64,
    listed: Question,
) -> (Link, Value) {
    let asked = page.call("link_item_view", params(worker, revision));
    let mut link = worker.link().await;
    let call = link.expect(Method::QuestionRead).await;
    let read: QuestionReadParams = call.params();
    assert_eq!(read.session_id, worker.session_id);
    assert_eq!(
        read.question_id,
        Nullable::some(item_id()),
        "one item is read"
    );
    assert!(
        read.include_resolved,
        "an item that ended is told apart from one that is missing"
    );
    link.answer(&call, &read_of(listed)).await;
    let told = answered(asked).await.expect("the facts or a refusal");
    (link, told)
}

/// Presses Open on the item, with the worker listing `listed` at the fresh read. The page's call,
/// still waiting for what comes after the read.
async fn press(
    page: &Page,
    worker: &ScriptedWorker,
    link: &mut Link,
    revision: u64,
    drawn: &str,
    listed: Question,
) -> tokio::task::JoinHandle<Result<Value, Value>> {
    let asked = page.call("link_item_open", open_params(worker, revision, drawn));
    let call = link.expect(Method::QuestionRead).await;
    link.answer(&call, &read_of(listed)).await;
    asked
}

/// Presses Open on an item that is not handed over, so that nothing follows the read. What the page
/// was told.
async fn pressed(
    page: &Page,
    worker: &ScriptedWorker,
    link: &mut Link,
    revision: u64,
    drawn: &str,
    listed: Question,
) -> Value {
    let asked = press(page, worker, link, revision, drawn, listed).await;
    answered(asked).await.expect("the open's answer")
}

/// The call that ends the item on the computer, as the worker takes it: the narrow command, on the
/// session, at `revision`. The call, for a case that does not answer it.
async fn the_end_arrives(
    worker: &ScriptedWorker,
    link: &mut Link,
    revision: u64,
) -> scripted_worker::Call {
    let call = link.expect(Method::QuestionCancel).await;
    assert_eq!(call.kind, CallKind::Mutation, "an end is a mutation");
    let ended: QuestionCancelParams = call.params();
    assert_eq!(ended.session_id, worker.session_id);
    assert_eq!(ended.question_id, item_id());
    assert_eq!(
        ended.expected_revision,
        QuestionRevision::new(revision),
        "the end names the revision that was read last"
    );
    call
}

/// The worker takes the end of the item at `revision`.
async fn takes_the_end(worker: &ScriptedWorker, link: &mut Link, revision: u64) {
    let call = the_end_arrives(worker, link, revision).await;
    let ended = item(worker, revision + 1, QuestionState::Cancelled, ADDRESS);
    link.answer(&call, &QuestionResolveResult::whole(ended))
        .await;
}

/// An item that is pending and carries an address that this phone offers is told to the page as the
/// facts it draws, and nothing else: the address is in none of them.
#[tokio::test(flavor = "multi_thread")]
async fn a_pending_item_with_an_offered_address_is_told_to_the_page_as_facts() {
    let mut worker = ScriptedWorker::start(Challenge::Answered);
    let page = Page::new(worker.paths());
    let listed = item(&worker, 2, QuestionState::Pending, ADDRESS);
    let (_link, told) = first_view(&mut worker, &page, 2, listed).await;
    assert_eq!(told["outcome"], "facts", "{told}");
    let facts = &told["facts"];
    assert_eq!(facts["host"], "example.com");
    assert_eq!(facts["domain_start"], 0);
    assert_eq!(facts["domain_end"], 11);
    assert_eq!(facts["drawn"], DRAWN);
    assert!(
        facts.get("consumed").is_none(),
        "the facts say nothing of an open that was taken: {told}"
    );
    assert!(
        !told.to_string().contains("https://"),
        "the facts hold no address: {told}"
    );
}

/// What opens is the address that was kept at the view, once the computer says the item is still
/// pending and gives the same address.
#[tokio::test(flavor = "multi_thread")]
async fn an_open_of_a_pending_item_hands_over_the_kept_address() {
    let mut worker = ScriptedWorker::start(Challenge::Answered);
    let page = Page::new(worker.paths());
    let opened = opener(&page, HandOff::Taken);
    let listed = item(&worker, 2, QuestionState::Pending, ADDRESS);
    let (mut link, _told) = first_view(&mut worker, &page, 2, listed.clone()).await;
    let asked = press(&page, &worker, &mut link, 2, DRAWN, listed).await;
    takes_the_end(&worker, &mut link, 2).await;
    let told = answered(asked).await.expect("the open's answer");
    assert_eq!(told["outcome"], "opened", "{told}");
    assert_eq!(told["ended"], true, "{told}");
    assert_eq!(opened_so_far(&opened), vec![ADDRESS.to_owned()]);
}

/// The kept copy says pending, the read says expired: nothing opens and the opener gets no call.
#[tokio::test(flavor = "multi_thread")]
async fn a_kept_copy_that_says_pending_opens_nothing_where_the_read_says_expired() {
    let mut worker = ScriptedWorker::start(Challenge::Answered);
    let page = Page::new(worker.paths());
    let opened = opener(&page, HandOff::Taken);
    let listed = item(&worker, 2, QuestionState::Pending, ADDRESS);
    let (mut link, _told) = first_view(&mut worker, &page, 2, listed).await;
    let expired = item(&worker, 3, QuestionState::Expired, ADDRESS);
    let told = pressed(&page, &worker, &mut link, 2, DRAWN, expired).await;
    assert_eq!(told["outcome"], "refused", "{told}");
    assert_eq!(told["refusal"]["kind"], "ended", "{told}");
    assert!(
        opened_so_far(&opened).is_empty(),
        "the opener gets no call for an item the computer says has ended"
    );
}

/// An item whose address changed since the person was shown it opens nothing.
#[tokio::test(flavor = "multi_thread")]
async fn an_item_whose_address_changed_opens_nothing() {
    let mut worker = ScriptedWorker::start(Challenge::Answered);
    let page = Page::new(worker.paths());
    let opened = opener(&page, HandOff::Taken);
    let listed = item(&worker, 2, QuestionState::Pending, ADDRESS);
    let (mut link, _told) = first_view(&mut worker, &page, 2, listed).await;
    let other = item(
        &worker,
        2,
        QuestionState::Pending,
        "https://example.org/reports/latest",
    );
    let told = pressed(&page, &worker, &mut link, 2, DRAWN, other).await;
    assert_eq!(told["refusal"]["kind"], "changed", "{told}");
    assert!(opened_so_far(&opened).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_that_becomes_a_file_at_the_same_revision_never_reaches_the_opener() {
    use kr_protocol::ids::OfferId;
    use kr_protocol::scalars::U64;

    let mut worker = ScriptedWorker::start(Challenge::Answered);
    let page = Page::new(worker.paths());
    let opened = opener(&page, HandOff::Refused);
    let mut listed = item(&worker, 2, QuestionState::Pending, ADDRESS);
    let (mut link, view) = first_view(&mut worker, &page, 2, listed.clone()).await;
    assert_eq!(view["outcome"], "facts", "{view}");
    assert_eq!(view["facts"]["drawn"], DRAWN);

    listed.item = Nullable::some(QuietItem::File {
        offer_id: OfferId::new(Uuid::from_bytes([5; 16])),
        name: Nullable::some("report.pdf".to_owned()),
        byte_len: U64::new(10),
    });
    let told = pressed(&page, &worker, &mut link, 2, DRAWN, listed).await;
    assert_eq!(told["outcome"], "refused", "{told}");
    assert_eq!(told["refusal"]["kind"], "changed", "{told}");
    assert!(opened_so_far(&opened).is_empty(), "the opener was called");
    assert!(link.quiet_for(Duration::from_millis(300)).await);
}

/// An item whose revision moved since the person was shown it opens nothing, though its address is
/// the same.
#[tokio::test(flavor = "multi_thread")]
async fn an_item_whose_revision_moved_opens_nothing() {
    let mut worker = ScriptedWorker::start(Challenge::Answered);
    let page = Page::new(worker.paths());
    let opened = opener(&page, HandOff::Taken);
    let listed = item(&worker, 2, QuestionState::Pending, ADDRESS);
    let (mut link, _told) = first_view(&mut worker, &page, 2, listed).await;
    let moved = item(&worker, 3, QuestionState::Pending, ADDRESS);
    let told = pressed(&page, &worker, &mut link, 2, DRAWN, moved).await;
    assert_eq!(told["refusal"]["kind"], "changed", "{told}");
    assert!(opened_so_far(&opened).is_empty());
}

/// A read that fails opens nothing, and the person may press again.
#[tokio::test(flavor = "multi_thread")]
async fn an_item_that_cannot_be_read_again_opens_nothing() {
    let mut worker = ScriptedWorker::start(Challenge::Answered);
    let page = Page::new(worker.paths());
    let opened = opener(&page, HandOff::Taken);
    let listed = item(&worker, 2, QuestionState::Pending, ADDRESS);
    let (mut link, _told) = first_view(&mut worker, &page, 2, listed).await;
    page.app
        .state::<companion_tauri::AppState>()
        .questions()
        .exchange_within(Duration::from_secs(1));
    let asked = page.call("link_item_open", open_params(&worker, 2, DRAWN));
    let _unanswered = link.expect(Method::QuestionRead).await;
    let told = answered(asked).await.expect("the open's answer");
    assert_eq!(told["refusal"]["kind"], "unreachable", "{told}");
    assert!(opened_so_far(&opened).is_empty());
}

/// An open for a line that is not the one native code draws for the item opens nothing, and the
/// worker is not asked.
#[tokio::test(flavor = "multi_thread")]
async fn an_open_for_a_line_the_page_did_not_draw_opens_nothing() {
    let mut worker = ScriptedWorker::start(Challenge::Answered);
    let page = Page::new(worker.paths());
    let opened = opener(&page, HandOff::Taken);
    let listed = item(&worker, 2, QuestionState::Pending, ADDRESS);
    let (mut link, _told) = first_view(&mut worker, &page, 2, listed).await;
    let told = answered(page.call(
        "link_item_open",
        open_params(&worker, 2, "example.org/reports/latest"),
    ))
    .await
    .expect("the open's answer");
    assert_eq!(told["refusal"]["kind"], "mismatch", "{told}");
    assert!(opened_so_far(&opened).is_empty());
    assert!(
        link.quiet_for(Duration::from_millis(300)).await,
        "a line that was not drawn is refused before the worker is asked"
    );
}

/// An item that was never viewed has no kept value: nothing opens, and the worker is not asked.
#[tokio::test(flavor = "multi_thread")]
async fn an_item_that_was_never_viewed_opens_nothing() {
    let mut worker = ScriptedWorker::start(Challenge::Answered);
    let page = Page::new(worker.paths());
    let opened = opener(&page, HandOff::Taken);
    let listed = item(&worker, 2, QuestionState::Pending, ADDRESS);
    let (mut link, _told) = first_view(&mut worker, &page, 2, listed).await;
    let asked = page.call(
        "link_item_open",
        json!({ "params": {
            "session_id": worker.session_id.to_string(),
            "question_id": QuestionId::new(Uuid::from_bytes([9; 16])).to_string(),
            "expected_revision": "2",
            "drawn": DRAWN
        } }),
    );
    let told = answered(asked).await.expect("the open's answer");
    assert_eq!(told["refusal"]["kind"], "changed", "{told}");
    assert!(opened_so_far(&opened).is_empty());
    assert!(link.quiet_for(Duration::from_millis(300)).await);
}

/// The open is consumed: after a good hand-off and a confirmed end, a second press opens nothing,
/// the worker is not asked, and the opener has one call.
#[tokio::test(flavor = "multi_thread")]
async fn a_second_open_after_a_good_hand_off_and_end_opens_nothing() {
    let mut worker = ScriptedWorker::start(Challenge::Answered);
    let page = Page::new(worker.paths());
    let opened = opener(&page, HandOff::Taken);
    let listed = item(&worker, 2, QuestionState::Pending, ADDRESS);
    let (mut link, _told) = first_view(&mut worker, &page, 2, listed.clone()).await;
    let asked = press(&page, &worker, &mut link, 2, DRAWN, listed).await;
    takes_the_end(&worker, &mut link, 2).await;
    let first = answered(asked).await.expect("the open's answer");
    assert_eq!(first["outcome"], "opened", "{first}");
    let second = answered(page.call("link_item_open", open_params(&worker, 2, DRAWN)))
        .await
        .expect("the open's answer");
    assert_eq!(second["refusal"]["kind"], "changed", "{second}");
    assert_eq!(opened_so_far(&opened).len(), 1);
    assert!(link.quiet_for(Duration::from_millis(300)).await);
}

/// The end's answer is lost: the item says the end was not confirmed, a second press is refused as
/// taken, the opener keeps its one call, and nothing sends the end as another open.
#[tokio::test(flavor = "multi_thread")]
async fn a_lost_answer_to_the_end_never_opens_again() {
    let mut worker = ScriptedWorker::start(Challenge::Answered);
    let page = Page::new(worker.paths());
    let opened = opener(&page, HandOff::Taken);
    let listed = item(&worker, 2, QuestionState::Pending, ADDRESS);
    let (mut link, _told) = first_view(&mut worker, &page, 2, listed.clone()).await;
    page.app
        .state::<companion_tauri::AppState>()
        .questions()
        .exchange_within(Duration::from_secs(1));
    let asked = press(&page, &worker, &mut link, 2, DRAWN, listed).await;
    let _lost = the_end_arrives(&worker, &mut link, 2).await;
    let first = answered(asked).await.expect("the open's answer");
    assert_eq!(first["outcome"], "opened", "{first}");
    assert_eq!(first["ended"], false, "{first}");
    let second = answered(page.call("link_item_open", open_params(&worker, 2, DRAWN)))
        .await
        .expect("the open's answer");
    assert_eq!(second["refusal"]["kind"], "busy", "{second}");
    assert_eq!(
        opened_so_far(&opened).len(),
        1,
        "the opener has one call, whatever became of the end"
    );
}

/// A view that comes after an open the platform took, whose end was not confirmed, is the outcome
/// `consumed` and nothing else: no facts and no address, so the page draws such an item with Dismiss
/// alone, also in a sheet that is mounted anew. The view keeps what the desk holds, so it never makes
/// the item idle again.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_view_of_an_item_whose_open_was_taken_says_so() {
    let mut worker = ScriptedWorker::start(Challenge::Answered);
    let page = Page::new(worker.paths());
    let opened = opener(&page, HandOff::Taken);
    let listed = item(&worker, 2, QuestionState::Pending, ADDRESS);
    let (mut link, first_told) = first_view(&mut worker, &page, 2, listed.clone()).await;
    assert_eq!(first_told["outcome"], "facts", "{first_told}");
    let asked = press(&page, &worker, &mut link, 2, DRAWN, listed.clone()).await;
    let end = the_end_arrives(&worker, &mut link, 2).await;
    link.refuse(&end, "the item cannot be ended").await;
    let first = answered(asked).await.expect("the open's answer");
    assert_eq!(first["outcome"], "opened", "{first}");
    assert_eq!(first["ended"], false, "{first}");
    let again = page.call("link_item_view", params(&worker, 2));
    let call = link.expect(Method::QuestionRead).await;
    link.answer(&call, &read_of(listed)).await;
    let told = answered(again).await.expect("the facts or a refusal");
    assert_eq!(
        told,
        json!({ "outcome": "consumed" }),
        "an item whose open was taken is told as that outcome alone"
    );
    let second = answered(page.call("link_item_open", open_params(&worker, 2, DRAWN)))
        .await
        .expect("the open's answer");
    assert_eq!(second["refusal"]["kind"], "busy", "{second}");
    assert_eq!(
        opened_so_far(&opened).len(),
        1,
        "a new view never makes an open that was taken idle again"
    );
}

/// The computer gives the item an end that lies long in the past (a wrong clock, or a computer that
/// means harm): after an open the platform took and an end the worker refused, a new view is still the
/// outcome `consumed`, and a second press opens nothing. The phone ages a taken open by its own clock.
#[tokio::test(flavor = "multi_thread")]
async fn an_open_that_was_taken_is_not_forgotten_where_the_computer_gives_an_end_long_past() {
    let mut worker = ScriptedWorker::start(Challenge::Answered);
    let page = Page::new(worker.paths());
    let opened = opener(&page, HandOff::Taken);
    let mut listed = item(&worker, 2, QuestionState::Pending, ADDRESS);
    listed.expires_at_ms = TimestampMs::new(LONG_PAST_MS);
    let (mut link, first_told) = first_view(&mut worker, &page, 2, listed.clone()).await;
    assert_eq!(first_told["outcome"], "facts", "{first_told}");
    let asked = press(&page, &worker, &mut link, 2, DRAWN, listed.clone()).await;
    let end = the_end_arrives(&worker, &mut link, 2).await;
    link.refuse(&end, "the item cannot be ended").await;
    let first = answered(asked).await.expect("the open's answer");
    assert_eq!(first["outcome"], "opened", "{first}");
    assert_eq!(first["ended"], false, "{first}");
    let again = page.call("link_item_view", params(&worker, 2));
    let call = link.expect(Method::QuestionRead).await;
    link.answer(&call, &read_of(listed)).await;
    let told = answered(again).await.expect("the facts or a refusal");
    assert_eq!(
        told,
        json!({ "outcome": "consumed" }),
        "an end in the past makes the phone forget a taken open no more"
    );
    let second = answered(page.call("link_item_open", open_params(&worker, 2, DRAWN)))
        .await
        .expect("the open's answer");
    assert_eq!(second["refusal"]["kind"], "busy", "{second}");
    assert_eq!(
        opened_so_far(&opened).len(),
        1,
        "the opener has one call, whatever end the computer gave"
    );
}

/// The computer lists the item again at a new revision with another address: a view of it after an
/// open the platform took is still the outcome `consumed`, and no press opens the new address.
#[tokio::test(flavor = "multi_thread")]
async fn a_view_of_an_item_whose_open_was_taken_says_so_at_a_new_revision_and_address() {
    let mut worker = ScriptedWorker::start(Challenge::Answered);
    let page = Page::new(worker.paths());
    let opened = opener(&page, HandOff::Taken);
    let listed = item(&worker, 2, QuestionState::Pending, ADDRESS);
    let (mut link, _told) = first_view(&mut worker, &page, 2, listed.clone()).await;
    let asked = press(&page, &worker, &mut link, 2, DRAWN, listed).await;
    let end = the_end_arrives(&worker, &mut link, 2).await;
    link.refuse(&end, "the item cannot be ended").await;
    let first = answered(asked).await.expect("the open's answer");
    assert_eq!(first["outcome"], "opened", "{first}");
    assert_eq!(first["ended"], false, "{first}");
    let moved = item(
        &worker,
        3,
        QuestionState::Pending,
        "https://example.com/reports/other",
    );
    let again = page.call("link_item_view", params(&worker, 3));
    let call = link.expect(Method::QuestionRead).await;
    link.answer(&call, &read_of(moved)).await;
    let told = answered(again).await.expect("the facts or a refusal");
    assert_eq!(
        told,
        json!({ "outcome": "consumed" }),
        "an item whose open was taken is told as that outcome alone at a new revision"
    );
    let second = answered(page.call(
        "link_item_open",
        open_params(&worker, 3, "example.com/reports/other"),
    ))
    .await
    .expect("the open's answer");
    assert_eq!(second["refusal"]["kind"], "busy", "{second}");
    assert_eq!(
        opened_so_far(&opened).len(),
        1,
        "no view of an item whose open was taken makes it idle again"
    );
}

/// A platform that does not take the address leaves the item for another press.
#[tokio::test(flavor = "multi_thread")]
async fn a_platform_that_does_not_take_the_address_leaves_the_item_for_another_press() {
    let mut worker = ScriptedWorker::start(Challenge::Answered);
    let page = Page::new(worker.paths());
    let opened = opener(&page, HandOff::Refused);
    let listed = item(&worker, 2, QuestionState::Pending, ADDRESS);
    let (mut link, _told) = first_view(&mut worker, &page, 2, listed.clone()).await;
    let first = pressed(&page, &worker, &mut link, 2, DRAWN, listed.clone()).await;
    assert_eq!(first["refusal"]["kind"], "hand_off_failed", "{first}");
    let second = pressed(&page, &worker, &mut link, 2, DRAWN, listed).await;
    assert_eq!(second["refusal"]["kind"], "hand_off_failed", "{second}");
    assert_eq!(
        opened_so_far(&opened).len(),
        2,
        "a failed hand-off frees the item for the next press"
    );
}

/// A phone with no default browser says so by its own kind, apart from a hand-off that failed. The
/// item is not ended on the computer, and it stays for another press.
#[tokio::test(flavor = "multi_thread")]
async fn a_phone_with_no_default_browser_says_so_and_ends_nothing() {
    let mut worker = ScriptedWorker::start(Challenge::Answered);
    let page = Page::new(worker.paths());
    let opened = opener(&page, HandOff::NoBrowser);
    let listed = item(&worker, 2, QuestionState::Pending, ADDRESS);
    let (mut link, _told) = first_view(&mut worker, &page, 2, listed.clone()).await;
    let first = pressed(&page, &worker, &mut link, 2, DRAWN, listed.clone()).await;
    assert_eq!(first["outcome"], "refused", "{first}");
    assert_eq!(first["refusal"]["kind"], "no_browser", "{first}");
    let second = pressed(&page, &worker, &mut link, 2, DRAWN, listed).await;
    assert_eq!(second["refusal"]["kind"], "no_browser", "{second}");
    assert_eq!(
        opened_so_far(&opened).len(),
        2,
        "a refusal for want of a browser frees the item for the next press"
    );
    assert!(
        link.quiet_for(Duration::from_millis(300)).await,
        "an item that was not handed over is not ended"
    );
}

/// A device that has no phone platform to hand an address to opens nothing, ends nothing and says
/// so by a fixed kind: no stand-in is set here, so the application's own opener is the one asked.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_with_no_phone_platform_hands_nothing_over_and_ends_nothing() {
    let mut worker = ScriptedWorker::start(Challenge::Answered);
    let page = Page::new(worker.paths());
    let listed = item(&worker, 2, QuestionState::Pending, ADDRESS);
    let (mut link, _told) = first_view(&mut worker, &page, 2, listed.clone()).await;
    let told = pressed(&page, &worker, &mut link, 2, DRAWN, listed).await;
    assert_eq!(told["refusal"]["kind"], "hand_off_failed", "{told}");
    assert!(
        link.quiet_for(Duration::from_millis(300)).await,
        "an item that was not handed over is not ended"
    );
}

/// A refused address is told to the page by its kind alone.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_address_is_told_to_the_page_by_its_kind_alone() {
    let mut worker = ScriptedWorker::start(Challenge::Answered);
    let page = Page::new(worker.paths());
    let listed = item(
        &worker,
        2,
        QuestionState::Pending,
        "http://example.com/reports/latest",
    );
    let (_link, told) = first_view(&mut worker, &page, 2, listed).await;
    assert_eq!(told["outcome"], "refused", "{told}");
    assert_eq!(told["refusal"]["kind"], "not_https", "{told}");
    assert!(
        !told.to_string().contains("example.com"),
        "the refusal holds no part of the address: {told}"
    );
}

/// A question that is not an item is refused, and a question the computer no longer holds pending
/// is told as ended.
#[tokio::test(flavor = "multi_thread")]
async fn a_question_that_is_not_an_item_or_has_ended_is_refused_by_its_kind() {
    let mut worker = ScriptedWorker::start(Challenge::Answered);
    let page = Page::new(worker.paths());
    let mut plain = item(&worker, 2, QuestionState::Pending, ADDRESS);
    plain.kind = QuestionKind::Select;
    plain.item = Nullable::null();
    let (mut link, told) = first_view(&mut worker, &page, 2, plain).await;
    assert_eq!(told["refusal"]["kind"], "not_an_item", "{told}");

    let asked = page.call("link_item_view", params(&worker, 2));
    let call = link.expect(Method::QuestionRead).await;
    link.answer(
        &call,
        &read_of(item(&worker, 3, QuestionState::Cancelled, ADDRESS)),
    )
    .await;
    let told = answered(asked).await.expect("a refusal");
    assert_eq!(told["refusal"]["kind"], "ended", "{told}");
}

/// Dismisses the item for the first time: the page calls, the worker's link arrives, and the worker
/// lists `listed`. The link, and the page's call, still waiting for what comes after the read.
async fn first_dismissal(
    worker: &mut ScriptedWorker,
    page: &Page,
    listed: Question,
) -> (Link, tokio::task::JoinHandle<Result<Value, Value>>) {
    let asked = page.call("link_item_dismiss", params(worker, 2));
    let mut link = worker.link().await;
    let call = link.expect(Method::QuestionRead).await;
    link.answer(&call, &read_of(listed)).await;
    (link, asked)
}

/// A dismissal reads the item and ends it on the computer at the revision that was read.
#[tokio::test(flavor = "multi_thread")]
async fn a_dismissal_ends_the_item_at_the_revision_that_was_read() {
    let mut worker = ScriptedWorker::start(Challenge::Answered);
    let page = Page::new(worker.paths());
    let listed = item(&worker, 5, QuestionState::Pending, ADDRESS);
    let (mut link, asked) = first_dismissal(&mut worker, &page, listed).await;
    takes_the_end(&worker, &mut link, 5).await;
    let told = answered(asked).await.expect("the dismissal's answer");
    assert_eq!(told["outcome"], "ended", "{told}");
}

/// A dismissal of a question that is not an item sends no end.
#[tokio::test(flavor = "multi_thread")]
async fn a_dismissal_of_a_question_that_is_not_an_item_sends_no_end() {
    let mut worker = ScriptedWorker::start(Challenge::Answered);
    let page = Page::new(worker.paths());
    let mut plain = item(&worker, 2, QuestionState::Pending, ADDRESS);
    plain.kind = QuestionKind::Select;
    plain.item = Nullable::null();
    let (mut link, asked) = first_dismissal(&mut worker, &page, plain).await;
    let told = answered(asked).await.expect("the dismissal's answer");
    assert_eq!(told["outcome"], "refused", "{told}");
    assert_eq!(told["refusal"]["kind"], "not_an_item", "{told}");
    assert!(
        link.quiet_for(Duration::from_millis(300)).await,
        "nothing is sent for a question that is not an item"
    );
}

/// A dismissal of an item the computer no longer holds pending says it has ended, and sends no end.
#[tokio::test(flavor = "multi_thread")]
async fn a_dismissal_of_an_item_that_is_not_pending_says_it_ended_and_sends_no_end() {
    let mut worker = ScriptedWorker::start(Challenge::Answered);
    let page = Page::new(worker.paths());
    let listed = item(&worker, 3, QuestionState::Expired, ADDRESS);
    let (mut link, asked) = first_dismissal(&mut worker, &page, listed).await;
    let told = answered(asked).await.expect("the dismissal's answer");
    assert_eq!(told["outcome"], "ended", "{told}");
    assert!(link.quiet_for(Duration::from_millis(300)).await);
}

/// An end the worker refuses is not told as ended.
#[tokio::test(flavor = "multi_thread")]
async fn a_dismissal_that_the_worker_refuses_is_not_told_as_ended() {
    let mut worker = ScriptedWorker::start(Challenge::Answered);
    let page = Page::new(worker.paths());
    let listed = item(&worker, 2, QuestionState::Pending, ADDRESS);
    let (mut link, asked) = first_dismissal(&mut worker, &page, listed).await;
    let call = the_end_arrives(&worker, &mut link, 2).await;
    link.refuse(&call, "the item cannot be ended").await;
    let told = answered(asked).await.expect("the dismissal's answer");
    assert_eq!(told["outcome"], "refused", "{told}");
}

/// A read of the session's questions gives the page no address for an item, though a view of the item
/// still gives its facts: the address stays with this application.
#[tokio::test(flavor = "multi_thread")]
async fn a_read_of_the_sessions_questions_gives_the_page_no_address() {
    let mut worker = ScriptedWorker::start(Challenge::Answered);
    let page = Page::new(worker.paths());
    let listed = item(&worker, 2, QuestionState::Pending, ADDRESS);
    let (mut link, told) = first_view(&mut worker, &page, 2, listed.clone()).await;
    assert_eq!(told["outcome"], "facts", "{told}");
    let asked = page.call(
        "question_read",
        json!({ "params": {
            "session_id": worker.session_id.to_string(),
            "question_id": null,
            "include_resolved": false
        } }),
    );
    let call = link.expect(Method::QuestionRead).await;
    link.answer(&call, &read_of(listed)).await;
    let read = answered(asked).await.expect("the questions");
    assert_eq!(read["questions"][0]["item"]["form"], "link", "{read}");
    assert!(
        read["questions"][0]["item"]["address"].is_null(),
        "the page is given no address: {read}"
    );
    assert!(
        !read.to_string().contains("example.com"),
        "no part of the address reaches the page: {read}"
    );
}

/// Every byte stored under `folder`, the files of every depth joined.
fn stored_under(folder: &Path) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut folders = vec![folder.to_path_buf()];
    while let Some(next) = folders.pop() {
        for entry in std::fs::read_dir(&next).expect("a folder of the kept answers") {
            let path = entry.expect("an entry of the folder").path();
            if path.is_dir() {
                folders.push(path);
            } else {
                bytes.extend(std::fs::read(&path).unwrap_or_default());
            }
        }
    }
    bytes
}

/// After a view, an open and a dismissal, nothing this application stores holds a word of the
/// address, and what the desk prints holds none either. The case looks at the content of what is
/// stored, not at whether files exist.
#[tokio::test(flavor = "multi_thread")]
async fn a_view_an_open_and_a_dismissal_leave_no_word_of_the_address_in_what_is_stored() {
    const SECRET: &str = "https://sentinelhost.example.com/sentinelpath?token=sentinelquery";
    let mut worker = ScriptedWorker::start(Challenge::Answered);
    let page = Page::new(worker.paths());
    let _opened = opener(&page, HandOff::Taken);
    let listed = item(&worker, 2, QuestionState::Pending, SECRET);
    let (mut link, told) = first_view(&mut worker, &page, 2, listed.clone()).await;
    assert_eq!(told["outcome"], "facts", "{told}");
    let drawn = told["facts"]["drawn"]
        .as_str()
        .expect("the line the page draws")
        .to_owned();
    let asked = press(&page, &worker, &mut link, 2, &drawn, listed.clone()).await;
    takes_the_end(&worker, &mut link, 2).await;
    let opened = answered(asked).await.expect("the open's answer");
    assert_eq!(opened["outcome"], "opened", "{opened}");

    // The same item is shown again and dismissed.
    let asked = page.call("link_item_view", params(&worker, 2));
    let call = link.expect(Method::QuestionRead).await;
    link.answer(&call, &read_of(listed.clone())).await;
    answered(asked).await.expect("the facts");
    let asked = page.call("link_item_dismiss", params(&worker, 2));
    let call = link.expect(Method::QuestionRead).await;
    link.answer(&call, &read_of(listed)).await;
    takes_the_end(&worker, &mut link, 2).await;
    let dismissed = answered(asked).await.expect("the dismissal's answer");
    assert_eq!(dismissed["outcome"], "ended", "{dismissed}");

    let stored = String::from_utf8_lossy(&stored_under(page.kept.path())).into_owned();
    assert!(
        !stored.contains("sentinel"),
        "a word of the address is stored on this device"
    );
    let desk = format!(
        "{:?}",
        page.app.state::<companion_tauri::AppState>().link_items()
    );
    assert!(
        !desk.contains("sentinel"),
        "the desk prints a word of the address: {desk}"
    );
}

/// The identity a device connects with declares that it shows quiet items on the phone platforms
/// only. The case builds the application's own constructor for each platform and reads what the
/// identity it gives offers.
#[test]
fn only_the_phone_platforms_declare_that_they_show_quiet_items() {
    let items: CanonicalSet<CapabilityId> = CapabilityId::new(QUESTION_ITEMS_CAPABILITY)
        .into_iter()
        .collect();
    assert_eq!(items.len(), 1, "the capability is one the protocol accepts");
    let offers = |platform: DevicePlatform| {
        companion_tauri::device::candidate_for(
            DeviceKeys::generate().expect("keys"),
            DeviceName::new("A test device").expect("a name"),
            platform,
            BuildId::new("kr-test/0").expect("a build"),
        )
        .unpaired()
        .capabilities
    };
    for phone in [DevicePlatform::Ios, DevicePlatform::Android] {
        assert!(
            items.is_subset(&offers(phone)),
            "{phone:?} offers to show quiet items"
        );
    }
    for desktop in [
        DevicePlatform::Macos,
        DevicePlatform::Windows,
        DevicePlatform::Linux,
    ] {
        assert!(
            !items.is_subset(&offers(desktop)),
            "{desktop:?} declares nothing of the kind"
        );
    }
}
