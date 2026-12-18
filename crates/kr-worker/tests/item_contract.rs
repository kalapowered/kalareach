//! The quiet link item's contract, against the worker's ledger on a real journal.
//!
//! An item's address stands in the worker's memory alone: these cases open the ledger on a journal
//! in a temporary directory, raise items as the verified program, and read the journal's bytes back,
//! which is what a backup of the session or a restarted worker would see. Every loop here has a
//! bound, and no case waits on a clock: each one names the time it acts at.

use std::path::Path;

use kr_protocol::error::ErrorCode;
use kr_protocol::ids::{ConnectionId, QuestionId, SessionEpoch, SessionId};
use kr_protocol::question::{
    ITEM_LIFETIME, ItemCreateParams, ItemInput, ItemReach, Question, QuestionCancelParams,
    QuestionEventKind, QuestionKind, QuestionReadParams, QuestionState, QuietItem,
};
use kr_protocol::scalars::{Nullable, TimestampMs, Uuid};
use kr_worker::privacy::subsystems::ItemAddresses;
use kr_worker::privacy::{PrivacyGeneration, PrivacySubsystem};
use kr_worker::questions::error::QuestionError;
use kr_worker::questions::{Now, Questions, VerifiedSource};

/// A piece of the address that no other text of these cases holds.
const MARK: &str = "quiet-item-0b7d41";

const ADDRESS: &str = "https://example.com/quiet-item-0b7d41";

fn now(utc_ms: u64) -> Now {
    Now {
        utc_ms: TimestampMs::new(utc_ms),
        boot_ms: utc_ms,
    }
}

fn session() -> SessionId {
    SessionId::new(Uuid::from_bytes([5; 16]))
}

/// This test process, calling on connection `connection`.
fn source(connection: u8) -> VerifiedSource {
    VerifiedSource {
        process: kr_ipc::identity::current_process_start_identity().expect("a process identity"),
        executable: Some("kr-test-link-program".to_owned()),
        session_member: true,
        ancestry: true,
        launch_channel: false,
        connection_id: ConnectionId::new(Uuid::from_bytes([connection; 16])),
    }
}

fn link(request_id: &str, address: &str) -> ItemCreateParams {
    ItemCreateParams {
        session_id: session(),
        request_id: request_id.to_owned(),
        agent_name: Nullable::null(),
        item: ItemInput::Link {
            address: address.to_owned(),
        },
    }
}

fn open(journal: &Path) -> Questions {
    Questions::open(Some(journal), session(), SessionEpoch::V1).expect("the ledger opens")
}

fn raise(
    questions: &Questions,
    params: &ItemCreateParams,
    at: u64,
) -> kr_protocol::question::ItemCreateResult {
    questions
        .create_item(
            &source(1),
            params,
            now(at),
            kr_worker::testing::order_stamp(0),
        )
        .expect("the item is raised")
        .0
}

fn dismiss(questions: &Questions, item: &Question, at: u64) {
    questions
        .cancel(
            &QuestionCancelParams {
                session_id: session(),
                question_id: item.question_id,
                expected_revision: item.revision,
            },
            now(at),
        )
        .expect("the item is dismissed");
}

fn everything() -> QuestionReadParams {
    QuestionReadParams {
        session_id: session(),
        question_id: Nullable::null(),
        include_resolved: true,
    }
}

fn naming(question_id: QuestionId) -> QuestionReadParams {
    QuestionReadParams {
        question_id: Nullable::some(question_id),
        ..everything()
    }
}

/// The reach of a reader that may be shown link items and nothing else.
const LINKS: ItemReach = ItemReach {
    link: true,
    file: false,
};

/// The reach of a reader that may be shown file items and nothing else.
const FILES: ItemReach = ItemReach {
    link: false,
    file: true,
};

/// Every question the ledger lists to a reader with `reach`.
fn listed_to(questions: &Questions, at: u64, reach: ItemReach) -> Vec<Question> {
    questions
        .read(&everything(), now(at), reach)
        .expect("the ledger reads")
        .0
        .questions
}

/// Every question the ledger lists to a reader that may be shown link items.
fn listed(questions: &Questions, at: u64) -> Vec<Question> {
    listed_to(questions, at, LINKS)
}

fn address_of(question: &Question) -> Option<String> {
    match question.item.0.as_ref() {
        Some(QuietItem::Link { address }) => address.0.clone(),
        Some(QuietItem::File { .. }) | None => None,
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

/// The journal and its write-ahead companions, as bytes.
fn journal_bytes(journal: &Path) -> Vec<Vec<u8>> {
    ["", "-wal", "-shm"]
        .iter()
        .filter_map(|suffix| std::fs::read(format!("{}{suffix}", journal.display())).ok())
        .collect()
}

fn held(questions: &Questions) -> usize {
    questions.item_addresses_held().expect("reads")
}

#[test]
fn an_older_link_item_keeps_its_original_text_after_a_restart() {
    let directory = tempfile::tempdir().expect("a directory on the internal disk");
    let journal = directory.path().join("journal.sqlite");
    let questions = open(&journal);
    let created = raise(&questions, &link("older", ADDRESS), 1_000);
    drop(questions);

    // Give the stored row the wording that earlier workers wrote.
    let previous = "A program opened a link.";
    let database = rusqlite::Connection::open(&journal).expect("the journal opens");
    let rows = database
        .execute(
            "UPDATE questions SET question = ?1 WHERE kind = 'item'",
            [previous],
        )
        .expect("the fixture holds the earlier text");
    assert_eq!(rows, 1);
    drop(database);

    let restarted = open(&journal);
    let items = listed(&restarted, 2_000);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].question_id, created.item.question_id);
    assert_eq!(items[0].question, previous);
    assert_eq!(items[0].state, QuestionState::Expired);
    assert_eq!(address_of(&items[0]), None);
}

/// The address of a link item is in no event, no attention record, no debug text and no byte of
/// the journal or its write-ahead log; the worker's memory holds it, a reader that may see items
/// is shown it, and a worker that starts again on the same journal holds nothing and ends the item.
#[test]
fn a_link_items_address_is_in_memory_alone() {
    let directory = tempfile::tempdir().expect("a directory on the internal disk");
    let journal = directory.path().join("journal.sqlite");
    let questions = open(&journal);
    let params = link("open-it", ADDRESS);
    let (created, events) = questions
        .create_item(
            &source(1),
            &params,
            now(1_000),
            kr_worker::testing::order_stamp(0),
        )
        .expect("the item is raised");

    assert!(!created.deduplicated);
    assert_eq!(created.item.kind, QuestionKind::Item);
    assert_eq!(created.item.question, "A program asked to open a link.");
    assert_eq!(created.item.state, QuestionState::Pending);
    assert_eq!(
        address_of(&created.item),
        None,
        "the reply holds no address"
    );
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind, QuestionEventKind::Created);
    let item_id = created.item.question_id;

    // Every event the ledger fed onward, in both of its encodings, and the attention record that
    // the controller's notices are made from.
    let feed = questions.events_since(0, 64).expect("the feed reads");
    assert_eq!(feed.len(), 1);
    for (sequence, event) in &feed {
        assert_eq!(event.question.question, created.item.question);
        let json = serde_json::to_string(event).expect("an event serialises");
        assert!(!json.contains(MARK), "{json}");
        let cbor = kr_cbor::to_canonical_vec(event).expect("an event encodes");
        assert!(!contains(&cbor, MARK.as_bytes()));
        let record = kr_worker::attention_source::question_record(*sequence, event, true);
        assert!(record.quiet_item, "the record marks the item");
        assert!(record.text.0.is_none(), "the record holds no words of it");
        let json = serde_json::to_string(&record).expect("a record serialises");
        assert!(!json.contains(MARK), "{json}");
        let cbor = kr_cbor::to_canonical_vec(&record).expect("a record encodes");
        assert!(!contains(&cbor, MARK.as_bytes()));
    }

    // What a log line would print.
    for printed in [
        format!("{params:?}"),
        format!("{created:?}"),
        format!("{questions:?}"),
    ] {
        assert!(!printed.contains(MARK), "{printed}");
    }

    // The journal, which is everything a backup of this session could be made from.
    for bytes in journal_bytes(&journal) {
        assert!(
            !contains(&bytes, ADDRESS.as_bytes()),
            "the address is on disk"
        );
        assert!(
            !contains(&bytes, MARK.as_bytes()),
            "a piece of it is on disk"
        );
    }

    // The worker's memory holds it: a reader that may see items is shown it, and a reader that
    // may not is told of no item and answers to a named read as for an identifier it does not hold.
    assert_eq!(held(&questions), 1);
    let shown = listed(&questions, 1_100);
    assert_eq!(shown.len(), 1);
    assert_eq!(address_of(&shown[0]).as_deref(), Some(ADDRESS));
    let hidden = questions
        .read(&everything(), now(1_100), ItemReach::NONE)
        .expect("the ledger reads")
        .0;
    assert!(hidden.questions.is_empty());
    let unnamed = QuestionId::new(Uuid::from_bytes([77; 16]));
    let refused = questions
        .read(&naming(item_id), now(1_100), ItemReach::NONE)
        .expect_err("a named item is not read");
    let nothing = questions
        .read(&naming(unnamed), now(1_100), ItemReach::NONE)
        .expect_err("no such question");
    assert_eq!(refused.code(), nothing.code());
    assert_eq!(
        refused.to_string().replace(&item_id.to_string(), "<id>"),
        nothing.to_string().replace(&unnamed.to_string(), "<id>"),
    );
    // A reader that may be shown files and no link is told no more than one that may be shown
    // nothing: the form of the item decides, not whether the reader may see an item at all.
    assert!(listed_to(&questions, 1_100, FILES).is_empty());
    let refused_to_files = questions
        .read(&naming(item_id), now(1_100), FILES)
        .expect_err("a named link is not read by a reader of files");
    assert_eq!(refused_to_files.code(), nothing.code());
    assert_eq!(
        refused_to_files
            .to_string()
            .replace(&item_id.to_string(), "<id>"),
        refused.to_string().replace(&item_id.to_string(), "<id>"),
    );

    // A worker that starts again on the same journal holds no address, and its first read ends the
    // item that has none.
    drop(questions);
    let restarted = open(&journal);
    assert_eq!(held(&restarted), 0);
    let after = listed(&restarted, 2_000);
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].question, created.item.question);
    assert_eq!(after[0].state, QuestionState::Expired);
    assert_eq!(address_of(&after[0]), None);
    for bytes in journal_bytes(&journal) {
        assert!(
            !contains(&bytes, MARK.as_bytes()),
            "a piece of it is on disk"
        );
    }
}

/// One request is one item. An exact retry returns the first item and charges nothing, a changed
/// address under one identifier is a conflict that says nothing of either address, a retry after a
/// lost reply is the same retry, and an address raised in the last ten minutes is not raised again,
/// also after its item was dismissed, until the ten minutes are over.
#[test]
fn one_request_is_one_item() {
    let directory = tempfile::tempdir().expect("a directory on the internal disk");
    let journal = directory.path().join("journal.sqlite");
    let questions = open(&journal);
    let raised = raise(&questions, &link("one", ADDRESS), 1_000);
    let first_id = raised.item.question_id;

    // The exact retry, and a retry after a lost reply, which is the same: the first item, no new
    // event, no new row.
    for at in [1_500, 1_600, 1_700] {
        let (retried, events) = questions
            .create_item(
                &source(1),
                &link("one", ADDRESS),
                now(at),
                kr_worker::testing::order_stamp(0),
            )
            .expect("the retry is answered");
        assert!(retried.deduplicated);
        assert_eq!(retried.item.question_id, first_id);
        assert!(events.is_empty());
    }
    assert_eq!(listed(&questions, 1_800).len(), 1);
    let created = questions
        .events_since(0, 64)
        .expect("the feed reads")
        .into_iter()
        .filter(|(_, event)| event.kind == QuestionEventKind::Created)
        .count();
    assert_eq!(created, 1, "the retries were charged to nothing");

    // A changed address under the identifier is a conflict, before and after the dispatch marker,
    // and it makes nothing.
    let changed = link("one", "https://example.com/another-0b7d42");
    for refused in [
        questions
            .check_item_create(&source(1), &changed, now(1_900))
            .expect_err("the check refuses"),
        questions
            .create_item(
                &source(1),
                &changed,
                now(1_900),
                kr_worker::testing::order_stamp(0),
            )
            .expect_err("the request refuses"),
    ] {
        assert!(
            matches!(refused, QuestionError::IdConflict { .. }),
            "{refused}"
        );
        assert!(!refused.to_string().contains("another"), "{refused}");
        assert!(!refused.to_string().contains(MARK), "{refused}");
    }
    assert_eq!(listed(&questions, 2_000).len(), 1);

    // The same address under another identifier while the item is open: the item.
    let (same, events) = questions
        .create_item(
            &source(1),
            &link("two", ADDRESS),
            now(2_100),
            kr_worker::testing::order_stamp(0),
        )
        .expect("the address is answered");
    assert!(same.deduplicated);
    assert_eq!(same.item.question_id, first_id);
    assert!(events.is_empty());

    // Dismissed inside the ten minutes: no new item, a fixed refusal, no address held.
    dismiss(&questions, &raised.item, 3_000);
    assert_eq!(held(&questions), 0);
    let refused = questions
        .create_item(
            &source(1),
            &link("three", ADDRESS),
            now(4_000),
            kr_worker::testing::order_stamp(0),
        )
        .expect_err("the address is not offered again yet");
    assert!(matches!(refused, QuestionError::ItemLimit(_)), "{refused}");
    assert!(!refused.to_string().contains(MARK), "{refused}");
    assert_eq!(held(&questions), 0);

    // The ten minutes after the first raising are over: a new item.
    let later = raise(&questions, &link("four", ADDRESS), 1_000 + 600_001);
    assert!(!later.deduplicated);
    assert_ne!(later.item.question_id, first_id);
    assert_eq!(held(&questions), 1);
}

/// A session has at most three open items, and raises at most five in an hour; both limits refuse
/// with a sentence that is fixed, before the dispatch marker as at the dispatch.
#[test]
fn a_session_raises_a_few_items_at_once_and_in_an_hour() {
    let directory = tempfile::tempdir().expect("a directory on the internal disk");
    let journal = directory.path().join("journal.sqlite");
    let questions = open(&journal);

    // Three open at once.
    let mut open_items = Vec::new();
    for index in 0..3_u64 {
        let params = link(
            &format!("open-{index}"),
            &format!("https://example.com/open-{index}"),
        );
        open_items.push(raise(&questions, &params, 1_000 + index).item);
    }
    let fourth = link("open-3", "https://example.com/open-3");
    for refused in [
        questions
            .check_item_create(&source(1), &fourth, now(1_010))
            .expect_err("the check refuses"),
        questions
            .create_item(
                &source(1),
                &fourth,
                now(1_010),
                kr_worker::testing::order_stamp(0),
            )
            .expect_err("the request refuses"),
    ] {
        assert!(matches!(refused, QuestionError::ItemLimit(_)), "{refused}");
        assert_eq!(refused.code(), ErrorCode::RateLimited);
        assert!(!refused.to_string().contains("open-3"), "{refused}");
    }
    dismiss(&questions, &open_items[0], 1_020);
    let _ = raise(&questions, &fourth, 1_030);

    // Five in an hour, however briefly each stays open.
    let hourly = tempfile::tempdir().expect("a directory on the internal disk");
    let questions = open(&hourly.path().join("journal.sqlite"));
    for index in 0..5_u64 {
        let params = link(
            &format!("hour-{index}"),
            &format!("https://example.com/hour-{index}"),
        );
        let raised = raise(&questions, &params, 1_000 + index * 1_000);
        dismiss(&questions, &raised.item, 1_500 + index * 1_000);
    }
    let sixth = link("hour-5", "https://example.com/hour-5");
    let refused = questions
        .create_item(
            &source(1),
            &sixth,
            now(6_000),
            kr_worker::testing::order_stamp(0),
        )
        .expect_err("a sixth item in the hour");
    assert!(matches!(refused, QuestionError::ItemLimit(_)), "{refused}");
    assert!(!refused.to_string().contains("hour-5"), "{refused}");
    let later = raise(&questions, &sixth, 3_700_000);
    assert_eq!(later.item.state, QuestionState::Pending);
}

/// An item ends at its own deadline on the wall clock and on the boot clock, whichever comes
/// first, and not before; at the close of its session; and when its address is gone. It ends once:
/// of two readers that dismiss it, the first wins.
#[test]
fn an_item_ends_at_its_deadline_on_either_clock_and_at_the_close_of_its_session() {
    let life = ITEM_LIFETIME.get();
    let directory = tempfile::tempdir().expect("a directory on the internal disk");
    let questions = open(&directory.path().join("journal.sqlite"));
    let raised = raise(
        &questions,
        &link("clock", "https://example.com/clock"),
        1_000,
    );
    let item_id = raised.item.question_id;

    // Not before its deadline, on either clock.
    let early = Now {
        utc_ms: TimestampMs::new(1_000 + life - 1),
        boot_ms: 1_000 + life - 1,
    };
    assert!(questions.sweep(early).expect("sweeps").is_empty());
    assert_eq!(held(&questions), 1);

    // The wall clock reaches it first.
    let by_the_wall_clock = Now {
        utc_ms: TimestampMs::new(1_000 + life),
        boot_ms: 1_000,
    };
    let ended = questions.sweep(by_the_wall_clock).expect("sweeps");
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0].kind, QuestionEventKind::Expired);
    assert_eq!(ended[0].question.question_id, item_id);
    assert_eq!(held(&questions), 0, "the address went with the item");

    // The boot clock reaches it first.
    let raised = raise(&questions, &link("boot", "https://example.com/boot"), 2_000);
    let by_the_boot_clock = Now {
        utc_ms: TimestampMs::new(2_000),
        boot_ms: 2_000 + life,
    };
    let ended = questions.sweep(by_the_boot_clock).expect("sweeps");
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0].question.question_id, raised.item.question_id);

    // Of two readers that dismiss it, the first wins.
    let raised = raise(&questions, &link("two", "https://example.com/two"), 3_000);
    dismiss(&questions, &raised.item, 3_100);
    let second = questions.cancel(
        &QuestionCancelParams {
            session_id: session(),
            question_id: raised.item.question_id,
            expected_revision: raised.item.revision,
        },
        now(3_200),
    );
    assert!(second.is_err(), "the second dismissal finds it ended");
    assert_eq!(
        questions
            .question(raised.item.question_id)
            .expect("the item is in the ledger")
            .state,
        QuestionState::Cancelled
    );

    // The session closes: every open item ends, and the ledger holds no address.
    let one = raise(
        &questions,
        &link("one", "https://example.com/close-1"),
        4_000,
    );
    let two = raise(
        &questions,
        &link("two-b", "https://example.com/close-2"),
        4_001,
    );
    assert_eq!(held(&questions), 2);
    let ended = questions.end_items(now(5_000)).expect("the items end");
    assert_eq!(ended.len(), 2);
    for event in &ended {
        assert_eq!(event.kind, QuestionEventKind::Expired);
    }
    assert_eq!(held(&questions), 0);
    for item in [&one.item, &two.item] {
        let read = questions.question(item.question_id).expect("in the ledger");
        assert_eq!(read.state, QuestionState::Expired);
    }
    assert!(
        questions
            .end_items(now(5_100))
            .expect("nothing is left")
            .is_empty()
    );

    // An item that lost its address, as privacy mode leaves it, is ended by the next sweep. This
    // is a ledger of its own: the one above has raised as many items as an hour allows.
    let purging = tempfile::tempdir().expect("a directory on the internal disk");
    let questions = open(&purging.path().join("journal.sqlite"));
    let kept = raise(
        &questions,
        &link("purged", "https://example.com/purged"),
        6_000,
    );
    questions.purge_item_addresses().expect("the addresses go");
    assert_eq!(held(&questions), 0);
    assert_eq!(
        questions
            .question(kept.item.question_id)
            .expect("in the ledger")
            .state,
        QuestionState::Pending
    );
    let ended = questions.sweep(now(6_100)).expect("sweeps");
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0].question.question_id, kept.item.question_id);
}

/// A form that breaks the contract is refused with a sentence that does not repeat the address,
/// and raises nothing.
#[test]
fn an_address_that_breaks_the_form_is_refused_without_being_repeated() {
    let directory = tempfile::tempdir().expect("a directory on the internal disk");
    let questions = open(&directory.path().join("journal.sqlite"));
    let long = format!("https://example.com/{}", "a".repeat(4_096));
    for address in [
        "http://example.com/refused-5e2a",
        "https://user:secret@example.com/refused-5e2a",
        "https://example.com/refused-5e2a\u{202e}",
        long.as_str(),
    ] {
        let refused = questions
            .create_item(
                &source(1),
                &link("bad", address),
                now(1_000),
                kr_worker::testing::order_stamp(0),
            )
            .expect_err("the form is refused");
        assert!(!refused.to_string().contains("refused-5e2a"), "{refused}");
        assert!(!refused.to_string().contains("secret"), "{refused}");
    }
    assert!(listed(&questions, 1_100).is_empty());
    assert_eq!(held(&questions), 0);
}

/// An item made with a file is refused in the words of a host that cannot offer files, repeats no
/// part of the path, and raises nothing.
#[test]
fn an_item_made_with_a_file_is_refused_in_the_words_of_a_host_that_cannot_offer_files() {
    let directory = tempfile::tempdir().expect("a directory on the internal disk");
    let questions = open(&directory.path().join("journal.sqlite"));
    let refused = questions
        .create_item(
            &source(1),
            &ItemCreateParams {
                session_id: session(),
                request_id: "file-1".to_owned(),
                agent_name: Nullable::null(),
                item: ItemInput::File {
                    path: "/home/private-dir-3c9e/hush-3c9e.txt".to_owned(),
                },
            },
            now(1_000),
            kr_worker::testing::order_stamp(0),
        )
        .expect_err("a file is refused");
    assert_eq!(refused.code(), ErrorCode::InvalidArgument);
    assert!(
        refused
            .to_string()
            .contains(kr_protocol::offer::HOST_CANNOT_OFFER_FILES),
        "{refused}"
    );
    assert!(!refused.to_string().contains("3c9e"), "{refused}");
    // Nothing is kept in either form, so no reader is shown an item, whichever form it may see.
    for reach in [
        LINKS,
        FILES,
        ItemReach {
            link: true,
            file: true,
        },
    ] {
        assert!(listed_to(&questions, 1_100, reach).is_empty(), "{reach:?}");
    }
    assert_eq!(held(&questions), 0);
}

/// Privacy mode lets go of every address when it fences, before anything else is done, and ends
/// every open item when it removes what is retained; a step that is taken again ends nothing more.
#[test]
fn privacy_mode_lets_go_of_every_address_and_ends_every_open_item() {
    let directory = tempfile::tempdir().expect("a directory on the internal disk");
    let questions = std::sync::Arc::new(open(&directory.path().join("journal.sqlite")));
    let first = raise(&questions, &link("p-1", "https://example.com/p-1"), 1_000);
    let second = raise(&questions, &link("p-2", "https://example.com/p-2"), 1_001);
    let generation = PrivacyGeneration::new(1);
    let mut subsystem = ItemAddresses::over(std::sync::Arc::clone(&questions), now(5_000));

    let fenced = subsystem.fence(generation).expect("the fence is raised");
    assert_eq!(fenced.items, 2);
    assert_eq!(
        held(&questions),
        0,
        "no address is held once the fence stands"
    );
    for item in [&first.item, &second.item] {
        let read = questions.question(item.question_id).expect("in the ledger");
        assert_eq!(read.state, QuestionState::Pending, "the fence ends nothing");
    }

    let removed = subsystem
        .remove_retained(generation)
        .expect("the items end");
    assert_eq!(removed.records, 2);
    for item in [&first.item, &second.item] {
        let read = questions.question(item.question_id).expect("in the ledger");
        assert_eq!(read.state, QuestionState::Expired);
    }
    let again = subsystem
        .remove_retained(generation)
        .expect("a second time");
    assert_eq!(again.records, 0);
    assert_eq!(subsystem.outstanding().expect("it says"), 0);
}
