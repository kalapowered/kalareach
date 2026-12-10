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

use std::sync::{Arc, Mutex};
use std::time::Duration;

use kr_protocol::identity::{ProcessStartIdentity, ProcessStartSource};
use kr_protocol::ids::{
    ApplicationInstanceId, ConnectionId, QuestionId, QuestionRevision, SessionEpoch,
};
use kr_protocol::method::Method;
use kr_protocol::question::{
    Question, QuestionKind, QuestionReadParams, QuestionReadResult, QuestionSource, QuestionState,
    QuietItem,
};
use kr_protocol::scalars::{Nullable, TimestampMs, Uuid};
use scripted_worker::{Challenge, Link, ScriptedWorker};
use serde_json::{Value, json};
use tauri::Manager as _;

/// The address the items carry unless a case says otherwise.
const ADDRESS: &str = "https://example.com/reports/latest";

/// The line the page draws for [`ADDRESS`].
const DRAWN: &str = "example.com/reports/latest";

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
        expires_at_ms: TimestampMs::new(1_000 + 86_400_000),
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

/// Replaces the platform's opener with one that records each address it is given, and says whether
/// the platform took it.
fn opener(page: &Page, takes: bool) -> Arc<Mutex<Vec<String>>> {
    let opened = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&opened);
    page.app
        .state::<companion_tauri::AppState>()
        .link_items()
        .use_opener(move |href| {
            seen.lock()
                .expect("the record of opened addresses")
                .push(href.to_owned());
            takes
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

/// Presses Open on the item, with the worker listing `listed` at the fresh read. What the page was
/// told.
async fn pressed(
    page: &Page,
    worker: &ScriptedWorker,
    link: &mut Link,
    revision: u64,
    drawn: &str,
    listed: Question,
) -> Value {
    let asked = page.call("link_item_open", open_params(worker, revision, drawn));
    let call = link.expect(Method::QuestionRead).await;
    link.answer(&call, &read_of(listed)).await;
    answered(asked).await.expect("the open's answer")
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
    let opened = opener(&page, true);
    let listed = item(&worker, 2, QuestionState::Pending, ADDRESS);
    let (mut link, _told) = first_view(&mut worker, &page, 2, listed.clone()).await;
    let told = pressed(&page, &worker, &mut link, 2, DRAWN, listed).await;
    assert_eq!(told["outcome"], "opened", "{told}");
    assert_eq!(opened_so_far(&opened), vec![ADDRESS.to_owned()]);
}

/// The kept copy says pending, the read says expired: nothing opens and the opener gets no call.
#[tokio::test(flavor = "multi_thread")]
async fn a_kept_copy_that_says_pending_opens_nothing_where_the_read_says_expired() {
    let mut worker = ScriptedWorker::start(Challenge::Answered);
    let page = Page::new(worker.paths());
    let opened = opener(&page, true);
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
    let opened = opener(&page, true);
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

/// An item whose revision moved since the person was shown it opens nothing, though its address is
/// the same.
#[tokio::test(flavor = "multi_thread")]
async fn an_item_whose_revision_moved_opens_nothing() {
    let mut worker = ScriptedWorker::start(Challenge::Answered);
    let page = Page::new(worker.paths());
    let opened = opener(&page, true);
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
    let opened = opener(&page, true);
    let listed = item(&worker, 2, QuestionState::Pending, ADDRESS);
    let (mut link, _told) = first_view(&mut worker, &page, 2, listed).await;
    page.app
        .state::<companion_tauri::AppState>()
        .questions()
        .exchange_within(Duration::from_millis(300));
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
    let opened = opener(&page, true);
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
    let opened = opener(&page, true);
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

/// The platform's one open is consumed: a second press after a good hand-off is refused as taken, and
/// the opener has one call.
#[tokio::test(flavor = "multi_thread")]
async fn a_second_open_after_a_good_hand_off_is_refused_as_taken() {
    let mut worker = ScriptedWorker::start(Challenge::Answered);
    let page = Page::new(worker.paths());
    let opened = opener(&page, true);
    let listed = item(&worker, 2, QuestionState::Pending, ADDRESS);
    let (mut link, _told) = first_view(&mut worker, &page, 2, listed.clone()).await;
    let first = pressed(&page, &worker, &mut link, 2, DRAWN, listed).await;
    assert_eq!(first["outcome"], "opened", "{first}");
    let second = answered(page.call("link_item_open", open_params(&worker, 2, DRAWN)))
        .await
        .expect("the open's answer");
    assert_eq!(second["refusal"]["kind"], "busy", "{second}");
    assert_eq!(opened_so_far(&opened).len(), 1);
}

/// A platform that does not take the address leaves the item for another press.
#[tokio::test(flavor = "multi_thread")]
async fn a_platform_that_does_not_take_the_address_leaves_the_item_for_another_press() {
    let mut worker = ScriptedWorker::start(Challenge::Answered);
    let page = Page::new(worker.paths());
    let opened = opener(&page, false);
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
