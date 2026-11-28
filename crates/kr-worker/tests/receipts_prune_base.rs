//! KR-REQ-24.20: what the prune keeps for a registered consumer, written to compile and pass in
//! the tree of the release before the one that holds a receipt for the rows that need it, and in
//! this one.
//!
//! The case uses only what both trees have: the journal file, `rusqlite` on it, and
//! `Journal::prune`. What holds in both: every outbox row above the consumer's cursor is kept
//! when the prune runs. What differs is the receipt that an `unknown` row of the outbox names,
//! and one constant selects the tree's expectation. A tree that has the hold keeps that receipt
//! while the row stands; a tree without it removes the receipt at its own age although the row is
//! still owed, which is the loss the hold exists to end.

use kr_protocol::method::{Method, MethodVersion};
use kr_protocol::scalars::{Digest256, TimestampMs};
use kr_worker::journal::{Journal, Submission};

/// Whether this tree keeps the receipt that an `unknown` outbox row names while the row stands.
///
/// True in the tree that holds the receipt (level 0.80). The cut of the release before it sets
/// this to false, and the case then asserts that the old receipt is removed.
const THE_RECEIPT_OF_AN_UNKNOWN_ROW_IS_HELD: bool = true;

const DAY_MS: u64 = 24 * 60 * 60 * 1000;
const START_MS: u64 = 1_000_000_000_000;

fn day(count: u64) -> TimestampMs {
    TimestampMs::new(START_MS + count * DAY_MS)
}

fn actor() -> kr_protocol::ids::ActorId {
    kr_protocol::ids::ActorId::new("test:receipts-prune").expect("an actor identifier")
}

fn action() -> kr_protocol::ids::ActionId {
    kr_worker::journal::action_id_from([7; 16])
}

fn count(store: &rusqlite::Connection, sql: &str) -> i64 {
    store.query_row(sql, [], |row| row.get(0)).expect("counts")
}

#[test]
fn a_receipt_that_an_unknown_row_names_is_held_only_where_the_tree_holds_it() {
    let directory =
        std::env::temp_dir().join(format!("kr-receipts-prune-base-{}", kr_ipc::new_uuid()));
    std::fs::create_dir_all(&directory).expect("the journal directory");
    let path = directory.join("journal.sqlite3");
    let mut journal = Journal::open(&path).expect("opens");
    journal
        .accept(&Submission {
            actor_id: actor(),
            action_id: action(),
            method: Method::AgentApprovalRespond.into(),
            method_version: MethodVersion::V1,
            payload_digest: Digest256::from_bytes([1; 32]),
            subject_digest: Digest256::from_bytes([1; 32]),
            intent: vec![0xa0],
            accepted_deadline_ms: Some(day(0)),
            now_ms: day(0),
        })
        .expect("accepts");
    journal
        .mark_dispatching(actor(), action(), day(0))
        .expect("marks");
    // A restart that finds the marker without an outcome: the action is `unknown`, on day 5.
    journal
        .resolve_unfinished_dispatches(day(5))
        .expect("resolves");

    let store = rusqlite::Connection::open(&path).expect("the same database");
    // The consumer has read the first two rows (accepted, dispatching) and not the third.
    store
        .execute(
            "INSERT OR REPLACE INTO outbox_cursors (consumer, cursor, delivered)
             VALUES ('attention', 2, 0)",
            [],
        )
        .expect("a consumer is registered");
    // The receipt is old enough to be collected whatever boot it was made in.
    store
        .execute(
            "UPDATE receipts SET created_boot = NULL, created_continuous_ms = NULL",
            [],
        )
        .expect("the receipt is collectable");
    assert_eq!(count(&store, "SELECT COUNT(*) FROM outbox"), 3);

    // Day 40: the receipt is ten days past its thirty, and the row of day 5 is past its own.
    journal.prune(day(40)).expect("prunes");

    assert_eq!(
        count(&store, "SELECT COUNT(*) FROM outbox WHERE cursor > 2"),
        1,
        "the row above the consumer's cursor is kept in every tree"
    );
    let receipt = count(&store, "SELECT COUNT(*) FROM receipts");
    if THE_RECEIPT_OF_AN_UNKNOWN_ROW_IS_HELD {
        assert_eq!(
            receipt, 1,
            "the receipt stays while its `unknown` row stands"
        );
        assert_eq!(count(&store, "SELECT COUNT(*) FROM receipt_events"), 3);
    } else {
        assert_eq!(receipt, 0, "this tree removes the receipt at its own age");
    }
    drop(store);
    drop(journal);
    std::fs::remove_dir_all(&directory).ok();
}
