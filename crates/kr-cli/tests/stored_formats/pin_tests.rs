//! The pin of a store that a release reads through: what the lock promises of the next version,
//! and the writer's refusal of anything else.
//!
//! The cases drive the writer over stores of their own, as the cases of the levels do, with the
//! digest of each item given; one case builds a store from the table's own types and reads its
//! items through `observe`.

use kr_protocol::update::{Recording, ReleaseStore, StoreScope};
use serde_json::json;

use super::{
    Claim, Kept, Observed, Permitted, Store, Writers, findings, hex_of, lock_is_current, observe,
    write,
};

const ITEMS: [(&str, &str); 4] = [
    ("ddl", "d1"),
    ("kept:Document", "k1"),
    ("kept:words of rules", "w1"),
    ("owned", "o1"),
];

fn entry(version: u32, reads_through: Option<u32>) -> ReleaseStore {
    ReleaseStore {
        store: "registry".to_owned(),
        scope: StoreScope::Environment,
        path: "registry.sqlite".to_owned(),
        recording: Recording::SqliteTable {
            table: "schema_version".to_owned(),
        },
        version,
        migrates_from: 1,
        reads_through,
    }
}

/// What the code says of a store of its own, with the digest of each item given.
fn store(
    version: u32,
    reads_through: Option<u32>,
    items: &[(&str, &str)],
    permitted: Option<(&str, &str)>,
) -> Observed {
    Observed {
        entry: entry(version, reads_through),
        digest: format!("digest at {version}"),
        kept: vec!["Document".to_owned()],
        levels: None,
        items: items
            .iter()
            .map(|(name, digest)| ((*name).to_owned(), json!(digest)))
            .collect(),
        permitted: permitted.map(|(item, digest)| Permitted {
            item: item.to_owned(),
            digest: digest.to_owned(),
        }),
    }
}

/// `ITEMS` with the digest of one item replaced.
fn with(item: &str, digest: &str) -> Vec<(String, String)> {
    ITEMS
        .iter()
        .map(|(name, was)| {
            (
                (*name).to_owned(),
                if *name == item { digest } else { was }.to_owned(),
            )
        })
        .collect()
}

fn borrowed(items: &[(String, String)]) -> Vec<(&str, &str)> {
    items
        .iter()
        .map(|(name, digest)| (name.as_str(), digest.as_str()))
        .collect()
}

/// What the code says at `version` of the store of `ITEMS`, with the items and the permitted
/// change given.
fn at(version: u32, items: &[(String, String)], permitted: Option<(&str, &str)>) -> Observed {
    store(version, None, &borrowed(items), permitted)
}

fn said(refused: &[String]) -> String {
    refused.join(" | ")
}

/// A store a release reads through promises the digest of each item its own digest covers, written
/// with the first lock and carried unchanged after it; a digest that moved at the next version is
/// refused and the refusal names the item.
#[test]
fn a_moved_item_digest_fails_the_writer() {
    let first =
        write(None, &[store(7, Some(8), &ITEMS, None)], &[]).expect("a first lock is written");
    let promise = &first.stores[0].promise;
    assert_eq!(promise.len(), ITEMS.len(), "{promise:?}");
    assert_eq!(promise.get("kept:Document"), Some(&json!("k1")));
    assert!(first.text().contains("\"promise\""), "the lock holds it");

    let unmoved = at(8, &with("ddl", "d1"), None);
    let written =
        write(Some(&first), &[unmoved], &[]).expect("a next version that moved no item is written");
    assert_eq!(written.stores[0].promise, first.stores[0].promise);

    let refused = write(
        Some(&first),
        &[at(8, &with("kept:Document", "k2"), None)],
        &[],
    )
    .expect_err("an item that moved is not written");
    assert!(said(&refused).contains("kept:Document"), "{refused:?}");

    let plain = write(None, &[store(7, None, &ITEMS, None)], &[]).expect("a lock");
    assert!(
        plain.stores[0].promise.is_empty(),
        "a store that is not read through promises nothing"
    );
}

/// The one item that `permitted` names may take the digest it names, and no other item may differ.
#[test]
fn an_item_that_permitted_does_not_name_fails_when_it_differs() {
    let named = Some(("kept:words of rules", "w2"));
    let first = write(None, &[store(7, Some(8), &ITEMS, named)], &[]).expect("a first lock");
    assert_eq!(
        first.stores[0].permitted,
        Some(Permitted {
            item: "kept:words of rules".to_owned(),
            digest: "w2".to_owned()
        })
    );

    let written = write(
        Some(&first),
        &[at(8, &with("kept:words of rules", "w2"), named)],
        &[],
    )
    .expect("the named item at the named digest is written");
    assert_eq!(written.stores[0].promise, first.stores[0].promise);
    assert_eq!(written.stores[0].permitted, first.stores[0].permitted);

    let refused = write(
        Some(&first),
        &[at(8, &with("kept:words of rules", "w3"), named)],
        &[],
    )
    .expect_err("the named item at another digest is not written");
    assert!(
        said(&refused).contains("kept:words of rules"),
        "{refused:?}"
    );

    // The digest that `permitted` names does not excuse another item.
    let mut other = with("kept:words of rules", "w2");
    other[0].1 = "w2".to_owned();
    let refused = write(Some(&first), &[at(8, &other, named)], &[])
        .expect_err("an item that permitted does not name differs");
    assert!(said(&refused).contains("ddl"), "{refused:?}");
}

/// Only an owned path or child changes: the digest's `owned` item moves alone, and the pin names it.
#[test]
fn only_an_owned_path_or_child_changes_and_the_pin_names_the_item() {
    let make = |children: &'static [&'static str]| Store {
        writers: Writers::Daemon,
        entry: entry(7, Some(8)),
        owned: vec![Claim {
            name: "registry.sqlite-wal",
            children,
        }],
        kept: vec![Kept::Words("words", vec!["a".to_owned()])],
        levels: None,
    };
    let ddl = ["create table schema_version".to_owned()];
    let before = observe(&make(&[]), &ddl).expect("the store is read");
    let after = observe(&make(&["*.tmp"]), &ddl).expect("the store is read");
    let moved: Vec<&str> = before
        .items
        .iter()
        .filter(|(name, digest)| after.items[*name] != **digest)
        .map(|(name, _)| name.as_str())
        .collect();
    assert_eq!(
        moved,
        ["owned"],
        "a changed child moves the owned item alone"
    );

    let first =
        write(None, &[store(7, Some(8), &ITEMS, None)], &[]).expect("a first lock is written");
    let refused = write(Some(&first), &[at(8, &with("owned", "o2"), None)], &[])
        .expect_err("a changed owned item is not written");
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert!(said(&refused).contains("the item owned"), "{refused:?}");
}

/// `ITEMS` and one item more.
fn with_item(item: &str, digest: &str) -> Vec<(String, String)> {
    let mut items = with("ddl", "d1");
    items.push((item.to_owned(), digest.to_owned()));
    items
}

/// An item the promise does not hold is refused, whatever its digest, unless `permitted` names it
/// with the digest it has.
#[test]
fn an_item_the_promise_lacks_fails_unless_permitted_names_it() {
    let first =
        write(None, &[store(7, Some(8), &ITEMS, None)], &[]).expect("a first lock is written");
    let refused = write(
        Some(&first),
        &[at(8, &with_item("kept:Added", "a1"), None)],
        &[],
    )
    .expect_err("an item the promise lacks is not written");
    assert!(said(&refused).contains("kept:Added"), "{refused:?}");

    let named = Some(("kept:Added", "a1"));
    let first = write(None, &[store(7, Some(8), &ITEMS, named)], &[]).expect("a first lock");
    let written = write(
        Some(&first),
        &[at(8, &with_item("kept:Added", "a1"), named)],
        &[],
    )
    .expect("the named item at the named digest is written");
    assert_eq!(written.stores[0].promise, first.stores[0].promise);
    assert!(!written.stores[0].promise.contains_key("kept:Added"));

    let refused = write(
        Some(&first),
        &[at(8, &with_item("kept:Added", "a2"), named)],
        &[],
    )
    .expect_err("the named item at another digest is not written");
    assert!(said(&refused).contains("kept:Added"), "{refused:?}");
    let refused = write(
        Some(&first),
        &[at(8, &with_item("kept:Other", "a1"), named)],
        &[],
    )
    .expect_err("another item at the named digest is not written");
    assert!(said(&refused).contains("kept:Other"), "{refused:?}");
}

/// The findings of the check hold the code to the promise, as the writer does, and say so where a
/// store a release reads through promises nothing.
#[test]
fn the_findings_name_an_item_the_promise_does_not_hold() {
    let first =
        write(None, &[store(7, Some(8), &ITEMS, None)], &[]).expect("a first lock is written");
    let same = store(7, Some(8), &ITEMS, None);
    assert!(findings(&first, &[same], &[]).is_empty());

    let moved = store(7, Some(8), &borrowed(&with("kept:Document", "k2")), None);
    let found = findings(&first, &[moved], &[]);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(
        found[0].contains("kept:Document") && found[0].contains("promises"),
        "{found:?}"
    );

    let mut bare = first.clone();
    bare.stores[0].promise.clear();
    let found = findings(&bare, &[store(7, Some(8), &ITEMS, None)], &[]);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains("promises nothing"), "{found:?}");
}

/// The pin holds while the store's version is at most the version the promise is about, the one
/// the entry's `reads_through` names, and stops above it: a raise past that version may add an
/// item, and the lock then promises what the code has at that raise.
#[test]
fn a_raise_above_the_version_the_promise_reads_through_is_not_held() {
    let first =
        write(None, &[store(7, Some(8), &ITEMS, None)], &[]).expect("a first lock is written");
    let added = with_item("kept:Added", "a1");

    let refused = write(Some(&first), &[at(8, &added, None)], &[])
        .expect_err("the item is refused at the version the promise is about");
    assert!(said(&refused).contains("kept:Added"), "{refused:?}");

    let raised = store(9, Some(10), &borrowed(&added), None);
    let written = write(Some(&first), &[raised], &[]);
    assert!(
        written.is_ok(),
        "the same item is written at a raise above that version: {written:?}"
    );
    let written = written.expect("checked above");
    let promise = &written.stores[0].promise;
    assert_eq!(promise.get("kept:Added"), Some(&json!("a1")), "{promise:?}");
    assert_eq!(promise.len(), ITEMS.len() + 1, "{promise:?}");
    let held = findings(
        &written,
        &[store(9, Some(10), &borrowed(&added), None)],
        &[],
    );
    assert!(held.is_empty(), "{held:?}");

    let unwritten = findings(&first, &[store(9, Some(10), &borrowed(&added), None)], &[]);
    assert_eq!(unwritten.len(), 1, "{unwritten:?}");
    assert!(unwritten[0].contains("write the lock"), "{unwritten:?}");

    let changed = write(Some(&first), &[at(9, &with("ddl", "d2"), None)], &[]);
    assert!(
        changed.is_ok(),
        "a changed item is written at a raise above that version: {changed:?}"
    );
    assert!(
        changed.expect("checked above").stores[0].promise.is_empty(),
        "a store that is no longer read through promises nothing"
    );
}

/// The lock that a raise to the promised version writes has an entry that no longer reads through
/// and still holds the promise. The version the promise is about is then the entry's own: the pin
/// holds the code at it, an unchanged store is written as it is, and a raise above it ends the pin.
#[test]
fn a_promise_whose_entry_no_longer_reads_through_holds_at_the_entrys_version() {
    let first =
        write(None, &[store(7, Some(8), &ITEMS, None)], &[]).expect("a first lock is written");
    let written = write(Some(&first), &[at(8, &with("ddl", "d1"), None)], &[])
        .expect("the raise to the promised version is written");
    assert_eq!(written.stores[0].entry.reads_through, None);
    assert_eq!(
        written.stores[0].promise, first.stores[0].promise,
        "the promise is carried"
    );

    let moved = with("kept:Document", "k2");
    let refused = write(Some(&written), &[at(8, &moved, None)], &[])
        .expect_err("an item that moved is not written at the version the promise is about");
    assert!(said(&refused).contains("kept:Document"), "{refused:?}");
    let found = findings(&written, &[at(8, &moved, None)], &[]);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains("kept:Document"), "{found:?}");

    let same = write(Some(&written), &[at(8, &with("ddl", "d1"), None)], &[])
        .expect("a store that changed nothing is written");
    assert_eq!(same, written);
    assert!(findings(&written, &[at(8, &with("ddl", "d1"), None)], &[]).is_empty());

    let raised = write(Some(&written), &[at(9, &moved, None)], &[]);
    assert!(
        raised.is_ok(),
        "a changed item is written at a raise above that version: {raised:?}"
    );
    assert!(
        raised.expect("checked above").stores[0].promise.is_empty(),
        "a store that is no longer read through promises nothing"
    );
}

/// The version the promise is about is the entry's `reads_through`, so while the pin holds a write
/// may not read through less than the lock does: an entry that dropped or lowered it would end the
/// pin early and let the next change pass. At the promised version the entry may stop reading
/// through, and an entry that reads through further keeps the promise the lock has.
#[test]
fn a_read_through_that_would_end_the_pin_early_is_refused() {
    let first =
        write(None, &[store(7, Some(8), &ITEMS, None)], &[]).expect("a first lock is written");
    let dropped = || store(7, None, &ITEMS, None);

    let refused = write(Some(&first), &[dropped()], &[])
        .expect_err("an entry that stops reading through before the promised version is refused");
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert!(said(&refused).contains("`reads_through`"), "{refused:?}");
    let found = findings(&first, &[dropped()], &[]);
    assert!(
        found.iter().any(|line| line.contains("`reads_through`")),
        "{found:?}"
    );

    let wide =
        write(None, &[store(7, Some(9), &ITEMS, None)], &[]).expect("a first lock is written");
    let refused = write(Some(&wide), &[store(7, Some(8), &ITEMS, None)], &[])
        .expect_err("an entry that reads through less than the lock does is refused");
    assert!(said(&refused).contains("`reads_through`"), "{refused:?}");

    let stopped = write(Some(&first), &[at(8, &with("ddl", "d1"), None)], &[])
        .expect("the entry stops reading through at the promised version");
    assert_eq!(stopped.stores[0].promise, first.stores[0].promise);
    let further = write(Some(&first), &[store(8, Some(9), &ITEMS, None)], &[])
        .expect("an entry that reads through further is written");
    assert_eq!(further.stores[0].entry.reads_through, Some(9));
    assert_eq!(
        further.stores[0].promise, first.stores[0].promise,
        "the promise the lock has is carried"
    );
}

/// The change the table declares as `permitted` is the one the lock holds while the pin holds: a
/// table that declares one the lock lacks, lacks one the lock holds, or declares another, is
/// refused by the writer and named by the findings. A raise above the version the promise is
/// about writes the one the table declares.
#[test]
fn a_permitted_change_that_the_table_and_the_lock_do_not_share_fails() {
    let declared = Some(("kept:Added", "a1"));
    let other = Some(("kept:Added", "a2"));
    let held = write(None, &[store(7, Some(8), &ITEMS, declared)], &[]).expect("a first lock");
    let bare = write(None, &[store(7, Some(8), &ITEMS, None)], &[]).expect("a first lock");

    for (lock, table) in [(&bare, declared), (&held, None), (&held, other)] {
        let refused = write(Some(lock), &[at(8, &with("ddl", "d1"), table)], &[])
            .expect_err("a permitted change that the lock does not hold is not written");
        assert_eq!(refused.len(), 1, "{refused:?}");
        assert!(said(&refused).contains("permitted"), "{refused:?}");
        let found = findings(lock, &[store(7, Some(8), &ITEMS, table)], &[]);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains("permitted"), "{found:?}");
    }

    write(Some(&held), &[at(8, &with("ddl", "d1"), declared)], &[])
        .expect("the permitted change the lock holds is written");
    assert!(findings(&held, &[store(7, Some(8), &ITEMS, declared)], &[]).is_empty());

    let raised = write(Some(&bare), &[store(9, Some(10), &ITEMS, declared)], &[])
        .expect("a raise above the version the promise is about writes the declared change");
    assert_eq!(
        raised.stores[0].permitted,
        Some(Permitted {
            item: "kept:Added".to_owned(),
            digest: "a1".to_owned()
        })
    );
}

/// The final job writes the lock again and compares it with the committed file; a committed file
/// the code no longer makes fails, and the failure names both digests.
#[test]
fn the_final_job_fails_when_the_lock_it_writes_differs_from_the_committed_file() {
    let lock = write(None, &[store(7, Some(8), &ITEMS, None)], &[]).expect("a lock");
    let text = lock.text();
    lock_is_current(text.as_bytes(), &lock).expect("the file is what the code makes");

    let moved = text.replacen("d1", "d2", 1);
    let error = lock_is_current(moved.as_bytes(), &lock)
        .expect_err("a file the code no longer makes fails the job");
    assert!(
        error.contains(&hex_of(&text)) && error.contains(&hex_of(&moved)),
        "{error}"
    );
}
