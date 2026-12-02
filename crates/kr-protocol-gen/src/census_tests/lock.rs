//! The lock input of the census, its reach over the releases of a level and `--lock-range`, against
//! golden locks: the lock as it is committed, and locks that differ in one member.

use std::collections::BTreeSet;
use std::path::Path;

use super::*;
use crate::census::lock_range;

/// The members of a store that print, with a version that is read through.
const STORE_MEMBERS: [&str; 8] = [
    "scope",
    "path",
    "recording",
    "version",
    "migrates_from",
    "reads_through",
    "digest",
    "kept",
];

/// The members of a named entry.
const NAMED_MEMBERS: [&str; 6] = ["scope", "path", "reason", "children", "opaque", "databases"];

const OTHER_DIGEST: &str = "f010f0b1d243259cf1d6deebe6085573ecabebd4528424729b76028035cf4911";

/// A pair of commits whose trees differ in their locks alone.
fn lock_pair(name: &str, base: Value, head: Value) -> Pair {
    pair(
        &format!("lock-{name}"),
        &Tree {
            lock: Some(base),
            ..Tree::at("0.78.0")
        },
        &Tree {
            lock: Some(head),
            ..Tree::at("0.79.0")
        },
    )
}

/// The census of two locks, which has to end well.
fn census_of(name: &str, base: Value, head: Value) -> CensusReport {
    let fixture = lock_pair(name, base, head);
    let report = run_pair(&fixture);
    assert_eq!(report.exit, 0, "{name}: {:?}", report.errors);
    report
}

/// The key and the kind of each line of the input `lock`.
fn keyed(report: &CensusReport) -> Vec<(&str, &str)> {
    lines_of(report, "lock")
        .into_iter()
        .map(|line| (line.0, line.1))
        .collect()
}

#[test]
fn census_prints_each_member_of_a_store_on_its_own_line() {
    let key = "environment/agent-tools";
    let plain = store("environment", "agent-tools", 5, 1, Some(6));
    let changes: [(&str, Value); 7] = [
        ("path", json!("agent-tools/other/*.json")),
        (
            "recording",
            json!({ "kind": "cbor_member", "member": "version", "absent": 0 }),
        ),
        ("version", json!(6)),
        ("migrates_from", json!(2)),
        ("reads_through", json!(7)),
        ("digest", json!(OTHER_DIGEST)),
        ("kept", json!(["Record"])),
    ];
    for (member, value) in changes {
        let mut head = plain.clone();
        if member == "digest" || member == "kept" {
            head[member] = value;
        } else {
            head["entry"][member] = value;
        }
        let report = census_of(
            &format!("member-{member}"),
            lock(vec![plain.clone()], vec![]),
            lock(vec![head], vec![]),
        );
        // `stores` is a container: no line of its own, and no other member moves.
        assert_eq!(
            keyed(&report),
            vec![(format!("store:{key}#{member}").as_str(), "changed")],
            "{member}: {}",
            report.text
        );
    }
    let mut head = plain.clone();
    head["entry"]["version"] = json!(6);
    let report = census_of(
        "member-digest",
        lock(vec![plain], vec![]),
        lock(vec![head], vec![]),
    );
    assert_eq!(
        digest_of(&report, "lock", &format!("store:{key}#version"), "changed"),
        Some(digest12(r#"{"after":6,"before":5,"kind":"changed"}"#)),
        "{}",
        report.text
    );
}

#[test]
fn census_prints_the_format_of_the_lock() {
    let mut head = lock(vec![], vec![]);
    head["format"] = json!(2);
    let report = census_of("format", lock(vec![], vec![]), head);
    assert_eq!(
        keyed(&report),
        vec![("format", "changed")],
        "{}",
        report.text
    );
    assert_eq!(
        digest_of(&report, "lock", "format", "changed"),
        Some(digest12(r#"{"after":2,"before":1,"kind":"changed"}"#))
    );
}

#[test]
fn census_prints_each_field_of_a_named_entry_on_its_own_line() {
    let key = "environment/*.partial";
    let base = named("environment", "*.partial", "a");
    let changes: [(&str, Value, &str, &str); 4] = [
        (
            "reason",
            json!("b"),
            "text",
            r#"{"after":"b","before":"a","kind":"text"}"#,
        ),
        (
            "children",
            json!(["x"]),
            "changed",
            r#"{"after":["x"],"before":[],"kind":"changed"}"#,
        ),
        (
            "opaque",
            json!(true),
            "changed",
            r#"{"after":true,"before":false,"kind":"changed"}"#,
        ),
        (
            "databases",
            json!(true),
            "changed",
            r#"{"after":true,"before":false,"kind":"changed"}"#,
        ),
    ];
    for (field, value, kind, canonical) in changes {
        let mut head = base.clone();
        head[field] = value;
        let report = census_of(
            &format!("named-{field}"),
            lock(vec![], vec![base.clone()]),
            lock(vec![], vec![head]),
        );
        assert_eq!(
            keyed(&report),
            vec![(format!("named:{key}#{field}").as_str(), kind)],
            "{field}: {}",
            report.text
        );
        assert_eq!(
            digest_of(&report, "lock", &format!("named:{key}#{field}"), kind),
            Some(digest12(canonical)),
            "{field}: {}",
            report.text
        );
    }
}

#[test]
fn census_prints_a_changed_key_field_as_the_removal_and_the_addition_of_the_record() {
    let other_store = store("environment", "other", 1, 0, None);
    let other_named = named("environment", "other", "kept");
    let plain = store("environment", "agent-tools", 5, 1, Some(6));
    let plain_named = named("environment", "*.partial", "a");
    // The record that moves, its old and new key, and the members that print for it.
    let mut scoped = plain.clone();
    scoped["entry"]["scope"] = json!("state_root");
    let mut renamed = plain.clone();
    renamed["entry"]["store"] = json!("agent-tool");
    let mut named_scoped = plain_named.clone();
    named_scoped["scope"] = json!("state_root");
    let mut named_pathed = plain_named.clone();
    named_pathed["path"] = json!("*.part");
    let moves: [(&str, Value, bool, &str, &str); 4] = [
        (
            "store-scope",
            scoped,
            true,
            "environment/agent-tools",
            "state_root/agent-tools",
        ),
        (
            "store-name",
            renamed,
            true,
            "environment/agent-tools",
            "environment/agent-tool",
        ),
        (
            "named-scope",
            named_scoped,
            false,
            "environment/*.partial",
            "state_root/*.partial",
        ),
        (
            "named-path",
            named_pathed,
            false,
            "environment/*.partial",
            "environment/*.part",
        ),
    ];
    for (label, moved, is_store, old, new) in moves {
        let (base, head) = if is_store {
            (
                lock(
                    vec![plain.clone(), other_store.clone()],
                    vec![other_named.clone()],
                ),
                lock(vec![moved, other_store.clone()], vec![other_named.clone()]),
            )
        } else {
            (
                lock(
                    vec![other_store.clone()],
                    vec![plain_named.clone(), other_named.clone()],
                ),
                lock(vec![other_store.clone()], vec![moved, other_named.clone()]),
            )
        };
        let report = census_of(label, base, head);
        let members: &[&str] = if is_store {
            &STORE_MEMBERS
        } else {
            &NAMED_MEMBERS
        };
        let prefix = if is_store { "store" } else { "named" };
        let mut expected: Vec<(String, &str)> = Vec::new();
        for member in members {
            let kind = |plain: &'static str| if *member == "reason" { "text" } else { plain };
            expected.push((format!("{prefix}:{old}#{member}"), kind("removed")));
            expected.push((format!("{prefix}:{new}#{member}"), kind("added")));
        }
        expected.sort();
        let mut found: Vec<(String, &str)> = keyed(&report)
            .into_iter()
            .map(|(key, kind)| (key.to_owned(), kind))
            .collect();
        found.sort();
        assert_eq!(found, expected, "{label}: {}", report.text);
        // A removed line reads the old value against nothing.
        let scope_key = format!("{prefix}:{old}#scope");
        assert_eq!(
            digest_of(&report, "lock", &scope_key, "removed"),
            Some(digest12(
                r#"{"after":null,"before":"environment","kind":"removed"}"#
            )),
            "{label}: {}",
            report.text
        );
    }
}

#[test]
fn census_prints_the_level_and_the_members_of_a_stores_document() {
    let mut document = store("configuration", "configuration", 5, 1, Some(6));
    document["level"] = json!(10);
    document["near_miss"] = json!(2);
    document["members"] = json!([
        { "member": "authority", "level": 2, "digest": "aa" },
        { "member": "mailbox", "level": 3, "digest": "bb" },
    ]);
    let key = "configuration/configuration";
    let changed = |change: &dyn Fn(&mut Value)| {
        let mut head = document.clone();
        change(&mut head);
        census_of(
            "document",
            lock(vec![document.clone()], vec![]),
            lock(vec![head], vec![]),
        )
    };
    let report = changed(&|head: &mut Value| head["level"] = json!(11));
    assert_eq!(
        keyed(&report),
        vec![("store:configuration/configuration#level", "changed")]
    );
    let report = changed(&|head: &mut Value| head["near_miss"] = json!(3));
    assert_eq!(
        keyed(&report),
        vec![("store:configuration/configuration#near_miss", "changed")]
    );
    // A row is printed whole, keyed by its member.
    let report = changed(&|head: &mut Value| head["members"][1]["level"] = json!(4));
    assert_eq!(
        keyed(&report),
        vec![(
            "store:configuration/configuration#members:mailbox",
            "changed"
        )]
    );
    assert_eq!(
        digest_of(
            &report,
            "lock",
            &format!("store:{key}#members:mailbox"),
            "changed"
        ),
        Some(digest12(
            r#"{"after":{"digest":"bb","level":4,"member":"mailbox"},"before":{"digest":"bb","level":3,"member":"mailbox"},"kind":"changed"}"#
        ))
    );
    let report = changed(&|head: &mut Value| {
        head["members"]
            .as_array_mut()
            .expect("rows")
            .push(json!({ "member": "relay", "level": 4, "digest": "cc" }));
    });
    assert_eq!(
        keyed(&report),
        vec![("store:configuration/configuration#members:relay", "added")]
    );
    let report = changed(&|head: &mut Value| {
        head["members"].as_array_mut().expect("rows").remove(0);
    });
    assert_eq!(
        keyed(&report),
        vec![(
            "store:configuration/configuration#members:authority",
            "removed"
        )]
    );
}

#[test]
fn census_prints_a_member_it_does_not_know_at_each_level() {
    let store_key = "environment/agent-tools";
    let sites: [(&str, &str); 4] = [
        ("top", "/flavour"),
        ("record", "/stores[environment/agent-tools]/flavour"),
        ("entry", "/stores[environment/agent-tools]/entry/flavour"),
        ("named", "/named[environment/*.partial]/flavour"),
    ];
    let with = |site: &str, value: Option<Value>| {
        let mut lock = lock(
            vec![store("environment", "agent-tools", 1, 0, None)],
            vec![named("environment", "*.partial", "a")],
        );
        if let Some(value) = value {
            match site {
                "top" => lock["flavour"] = value,
                "record" => lock["stores"][0]["flavour"] = value,
                "entry" => lock["stores"][0]["entry"]["flavour"] = value,
                _ => lock["named"][0]["flavour"] = value,
            }
        }
        lock
    };
    for (site, location) in sites {
        let absent = with(site, None);
        let seven = with(site, Some(json!(7)));
        let eight = with(site, Some(json!(8)));
        let added = census_of(
            &format!("unknown-{site}-added"),
            absent.clone(),
            seven.clone(),
        );
        assert_eq!(
            keyed(&added),
            vec![(location, "member")],
            "{site}: {}",
            added.text
        );
        assert_eq!(
            digest_of(&added, "lock", location, "member"),
            Some(digest12(
                r#"{"after":{"present":true,"value":7},"before":{"present":false},"kind":"member"}"#
            )),
            "{site}"
        );
        let changed = census_of(&format!("unknown-{site}-changed"), seven.clone(), eight);
        assert_eq!(
            keyed(&changed),
            vec![(location, "member")],
            "{site}: {}",
            changed.text
        );
        let removed = census_of(&format!("unknown-{site}-removed"), seven, absent);
        assert_eq!(
            keyed(&removed),
            vec![(location, "member")],
            "{site}: {}",
            removed.text
        );
    }
    // A member that is new with its record is a line of that record and of the member.
    let key_is_not_the_record = format!("store:{store_key}#digest");
    let grown = census_of(
        "unknown-new-store",
        lock(vec![], vec![]),
        lock(
            vec![{
                let mut record = store("environment", "agent-tools", 1, 0, None);
                record["flavour"] = json!(1);
                record
            }],
            vec![],
        ),
    );
    assert!(
        has(&grown, "lock", &key_is_not_the_record, "added"),
        "{}",
        grown.text
    );
    assert!(
        has(
            &grown,
            "lock",
            "/stores[environment/agent-tools]/flavour",
            "member"
        ),
        "{}",
        grown.text
    );
}

#[test]
fn census_keeps_an_absent_member_apart_from_a_null_one() {
    // A member the census does not know.
    let location = "/stores[environment/agent-tools]/entry/flavour";
    let with = |value: Option<Value>| {
        let mut lock = lock(
            vec![store("environment", "agent-tools", 1, 0, None)],
            vec![],
        );
        if let Some(value) = value {
            lock["stores"][0]["entry"]["flavour"] = value;
        }
        lock
    };
    let digest = |label: &str, base: Option<Value>, head: Option<Value>| {
        let report = census_of(label, with(base), with(head));
        assert_eq!(
            keyed(&report),
            vec![(location, "member")],
            "{label}: {}",
            report.text
        );
        digest_of(&report, "lock", location, "member").expect("a digest")
    };
    let to_null = digest("absent-to-null", None, Some(Value::Null));
    let from_null = digest("null-to-absent", Some(Value::Null), None);
    assert_ne!(to_null, from_null);
    assert_eq!(
        to_null,
        digest12(
            r#"{"after":{"present":true,"value":null},"before":{"present":false},"kind":"member"}"#
        )
    );
    assert_eq!(
        from_null,
        digest12(
            r#"{"after":{"present":false},"before":{"present":true,"value":null},"kind":"member"}"#
        )
    );
    // Absent against an existing null, each before the same later value.
    let from_absent = digest("absent-to-three", None, Some(json!(3)));
    let from_existing_null = digest("null-to-three", Some(Value::Null), Some(json!(3)));
    assert_ne!(from_absent, from_existing_null);
    // A member the census knows: its kind says which side lacks it.
    let near_miss = |value: Option<Value>| {
        let mut lock = lock(
            vec![store("environment", "agent-tools", 1, 0, None)],
            vec![],
        );
        if let Some(value) = value {
            lock["stores"][0]["near_miss"] = value;
        }
        lock
    };
    let known = |label: &str, base: Option<Value>, head: Option<Value>| {
        let report = census_of(label, near_miss(base), near_miss(head));
        let lines = lines_of(&report, "lock");
        assert_eq!(lines.len(), 1, "{label}: {}", report.text);
        (lines[0].1.to_owned(), lines[0].2.to_owned())
    };
    let added = known("near-miss-null-added", None, Some(Value::Null));
    let removed = known("near-miss-null-removed", Some(Value::Null), None);
    assert_eq!(added.0, "added");
    assert_eq!(removed.0, "removed");
    assert_ne!(added, removed);
}

/// The committed lock, as the repository holds it.
fn committed() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../stored-formats.lock");
    serde_json::from_str(&std::fs::read_to_string(path).expect("the committed lock")).expect("JSON")
}

#[test]
fn census_prints_every_store_and_every_named_path_of_the_committed_lock() {
    let committed = committed();
    let stores = committed["stores"].as_array().expect("stores").clone();
    let names = committed["named"].as_array().expect("named").clone();
    // The whole lock is new: every named path with its six fields and every member of every store,
    // and none that the census does not know. The three paths that are both a store and a named
    // path print their lines apart.
    let report = census_of("committed-new", lock(vec![], vec![]), committed.clone());
    let mut expected = BTreeSet::new();
    for entry in &names {
        let key = format!(
            "{}/{}",
            entry["scope"].as_str().expect("scope"),
            entry["path"].as_str().expect("path")
        );
        for field in NAMED_MEMBERS {
            expected.insert(format!("named:{key}#{field}"));
        }
    }
    for record in &stores {
        let entry = &record["entry"];
        let key = format!(
            "{}/{}",
            entry["scope"].as_str().expect("scope"),
            entry["store"].as_str().expect("store")
        );
        for member in STORE_MEMBERS {
            let there = if member == "digest" || member == "kept" {
                record.get(member).is_some()
            } else {
                entry.get(member).is_some()
            };
            if there {
                expected.insert(format!("store:{key}#{member}"));
            }
        }
        for member in ["level", "near_miss", "permitted"] {
            if record.get(member).is_some() {
                expected.insert(format!("store:{key}#{member}"));
            }
        }
        for item in record["promise"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(item, _)| item)
        {
            expected.insert(format!("store:{key}#promise/{item}"));
        }
        for row in record["members"].as_array().into_iter().flatten() {
            expected.insert(format!(
                "store:{key}#members:{}",
                row["member"].as_str().expect("member")
            ));
        }
    }
    let lines = lines_of(&report, "lock");
    let found: BTreeSet<String> = lines
        .iter()
        .inspect(|line| {
            let kind = if line.0.ends_with("#reason") {
                "text"
            } else {
                "added"
            };
            assert_eq!(line.1, kind, "{}", line.0);
        })
        .map(|line| line.0.to_owned())
        .collect();
    assert_eq!(found, expected);
    assert_eq!(lines.len(), expected.len(), "{}", report.text);
    // The lock against itself prints nothing.
    let same = census_of("committed-same", committed.clone(), committed);
    assert!(lines_of(&same, "lock").is_empty(), "{}", same.text);
}

#[test]
fn census_prints_a_store_and_a_named_path_of_one_key_apart() {
    // `environment/backup` is a store and a named path at once, as three keys of the committed lock
    // are. A change that moves both prints the same value on each, and each line stays its own.
    let base = lock(
        vec![store("environment", "backup", 8, 6, Some(9))],
        vec![named("environment", "backup", "kept")],
    );
    let mut stores = store("environment", "backup", 8, 6, Some(9));
    stores["entry"]["scope"] = json!("state_root");
    let mut names = named("environment", "backup", "kept");
    names["scope"] = json!("state_root");
    let report = census_of("one-key-apart", base, lock(vec![stores], vec![names]));
    let mut expected: Vec<(String, &str)> = Vec::new();
    for (prefix, members) in [("store", &STORE_MEMBERS[..]), ("named", &NAMED_MEMBERS[..])] {
        for member in members {
            let kind = |plain: &'static str| if *member == "reason" { "text" } else { plain };
            expected.push((
                format!("{prefix}:environment/backup#{member}"),
                kind("removed"),
            ));
            expected.push((
                format!("{prefix}:state_root/backup#{member}"),
                kind("added"),
            ));
        }
    }
    expected.sort();
    let mut found: Vec<(String, &str)> = keyed(&report)
        .into_iter()
        .map(|(key, kind)| (key.to_owned(), kind))
        .collect();
    found.sort();
    assert_eq!(found, expected, "{}", report.text);
    // Each side carries the old scope against nothing, and the two lines differ in their keys alone.
    for prefix in ["store", "named"] {
        assert_eq!(
            digest_of(
                &report,
                "lock",
                &format!("{prefix}:environment/backup#scope"),
                "removed"
            ),
            Some(digest12(
                r#"{"after":null,"before":"environment","kind":"removed"}"#
            )),
            "{prefix}: {}",
            report.text
        );
    }
    // A change of one side alone prints that side alone.
    let mut stores_alone = store("environment", "backup", 8, 6, Some(9));
    stores_alone["entry"]["version"] = json!(9);
    let report = census_of(
        "one-key-store-alone",
        lock(
            vec![store("environment", "backup", 8, 6, Some(9))],
            vec![named("environment", "backup", "kept")],
        ),
        lock(
            vec![stores_alone],
            vec![named("environment", "backup", "kept")],
        ),
    );
    assert_eq!(
        keyed(&report),
        vec![("store:environment/backup#version", "changed")],
        "{}",
        report.text
    );
}

#[test]
fn census_exits_2_for_a_lock_that_is_not_a_lock() {
    let valid = lock(
        vec![store("environment", "agent-tools", 1, 0, None)],
        vec![],
    );
    let mut twice = valid.clone();
    let record = twice["stores"][0].clone();
    twice["stores"].as_array_mut().expect("stores").push(record);
    let mut named_twice = lock(
        vec![],
        vec![
            named("environment", "a", "r"),
            named("environment", "a", "r"),
        ],
    );
    named_twice["format"] = json!(1);
    let mut members_not_a_list = valid.clone();
    members_not_a_list["stores"][0]["members"] = json!({});
    let mut row_without_member = valid.clone();
    row_without_member["stores"][0]["members"] = json!([{ "level": 1 }]);
    let mut row_twice = valid.clone();
    row_twice["stores"][0]["members"] = json!([
        { "member": "a", "level": 1 },
        { "member": "a", "level": 2 },
    ]);
    let broken: Vec<(&str, Value)> = vec![
        ("not-an-object", json!([])),
        ("stores-not-a-list", json!({ "stores": {} })),
        ("record-not-an-object", json!({ "stores": [1] })),
        ("no-entry", json!({ "stores": [{}] })),
        ("entry-not-an-object", json!({ "stores": [{ "entry": 1 }] })),
        (
            "no-scope",
            json!({ "stores": [{ "entry": { "store": "a" } }] }),
        ),
        ("no-path", json!({ "named": [{ "scope": "environment" }] })),
        ("store-twice", twice),
        ("named-twice", named_twice),
        ("members-not-a-list", members_not_a_list),
        ("row-without-member", row_without_member),
        ("row-twice", row_twice),
    ];
    for (label, head) in broken {
        let fixture = lock_pair(&format!("broken-{label}"), valid.clone(), head);
        let report = run_pair(&fixture);
        assert_eq!(report.exit, 2, "{label}: {}", report.text);
        assert!(
            names_an_input(&report, "lock"),
            "{label}: {:?}",
            report.errors
        );
        assert!(records(&report).is_empty(), "{label}: {}", report.text);
    }
    // The same at the base, which the release's own lock is.
    let fixture = lock_pair("broken-base", json!({ "stores": [{}] }), valid.clone());
    let report = run_pair(&fixture);
    assert_eq!(report.exit, 2, "{}", report.text);
    assert!(names_an_input(&report, "lock"), "{:?}", report.errors);
    // A key that holds a tab cannot be printed as four columns.
    let tabbed = lock_pair(
        "tab",
        lock(vec![], vec![]),
        lock(vec![store("environment", "a\tb", 1, 0, None)], vec![]),
    );
    let report = run_pair(&tabbed);
    assert_eq!(report.exit, 2, "{}", report.text);
    assert!(records(&report).is_empty(), "{}", report.text);
}

#[test]
fn census_exits_2_for_a_store_whose_version_is_no_number() {
    // The lock input prints the raw member; the reach needs numbers.
    for member in ["version", "migrates_from", "reads_through"] {
        let mut head = store("environment", "agent-tools", 5, 1, Some(6));
        head["entry"][member] = json!("five");
        let fixture = lock_pair(
            &format!("no-number-{member}"),
            lock(
                vec![store("environment", "agent-tools", 5, 1, Some(6))],
                vec![],
            ),
            lock(vec![head], vec![]),
        );
        let report = run_pair(&fixture);
        assert_eq!(report.exit, 2, "{member}: {}", report.text);
        assert!(
            names_an_input(&report, "reach"),
            "{member}: {:?}",
            report.errors
        );
        assert!(
            !names_an_input(&report, "lock"),
            "{member}: {:?}",
            report.errors
        );
    }
}

/// The commit of a release of level 0.78 whose lock lists `stores`; its tag.
fn release_with(repo: &Repo, version: &'static str, stores: Vec<Value>) -> String {
    let commit = repo.commit(
        &Tree {
            lock: Some(lock(stores, vec![])),
            ..Tree::at(version)
        },
        version,
    );
    repo.release(version, &commit)
}

fn head_with(repo: &Repo, stores: Vec<Value>) -> String {
    repo.commit(
        &Tree {
            lock: Some(lock(stores, vec![])),
            ..Tree::at("0.79.0")
        },
        "the head",
    )
}

/// The key, the kind and the digest of each line of the input `reach`.
fn reach_of(report: &CensusReport) -> Vec<(&str, &str)> {
    lines_of(report, "reach")
        .into_iter()
        .map(|line| (line.0, line.1))
        .collect()
}

#[test]
fn census_prints_the_reach_of_three_groups_of_releases() {
    let repo = Repo::new("reach-three-groups");
    let alpha = |version, from| store("environment", "alpha", version, from, None);
    let gamma = |version, from| store("environment", "gamma", version, from, None);
    let beta = |version, through| store("state_root", "beta", version, 2, through);
    let first = release_with(&repo, "0.78.0", vec![alpha(2, 0), beta(5, Some(6))]);
    let second = release_with(
        &repo,
        "0.78.1",
        vec![alpha(3, 1), beta(7, None), gamma(1, 0)],
    );
    let third = release_with(
        &repo,
        "0.78.2",
        vec![alpha(4, 1), beta(4, None), gamma(0, 0)],
    );
    let head = head_with(&repo, vec![alpha(3, 1), beta(5, Some(6)), gamma(1, 0)]);
    let report = run(&repo, &first, &head);
    assert_eq!(report.exit, 0, "{:?}", report.errors);
    for (id, tag) in [(1, &first), (2, &second), (3, &third)] {
        let header = format!("== group {id} tags 1 first {tag}");
        assert!(
            report.text.lines().any(|line| line == header),
            "{header}\n{}",
            report.text
        );
    }
    assert_eq!(
        reach_of(&report),
        vec![
            // Group 1 wrote alpha at 2 and does not list gamma.
            ("environment/alpha group 1", "reach"),
            ("environment/gamma group 1", "not listed"),
            // Group 2 wrote beta at 7, which the head reads only up to 6.
            ("state_root/beta group 2", "update"),
            // Group 3 wrote alpha at 4, above what the head reads, and beta and gamma below the head.
            ("environment/alpha group 3", "update"),
            ("environment/gamma group 3", "reach"),
            ("state_root/beta group 3", "reach"),
        ],
        "{}",
        report.text
    );
    assert_eq!(
        digest_of(&report, "reach", "environment/alpha group 1", "reach"),
        Some(digest12(
            r#"{"after":{"migrates_from":1,"version":3},"before":{"migrates_from":0,"version":2},"kind":"reach"}"#
        ))
    );
    assert_eq!(
        digest_of(&report, "reach", "environment/gamma group 1", "not listed"),
        Some(digest12(
            r#"{"after":{"migrates_from":0,"version":1},"before":null,"kind":"not listed"}"#
        ))
    );
    for count in [
        "== count reach reach 3",
        "== count reach update 2",
        "== count reach not listed 1",
        "== count reach total 6",
    ] {
        assert!(
            report.text.lines().any(|line| line == count),
            "{count}\n{}",
            report.text
        );
    }
}

#[test]
fn census_prints_a_planted_raise_of_a_store_as_a_reach_line() {
    let reach = |label: &str, then: Option<u64>, now: u64, from: u64| {
        let repo = Repo::new(&format!("reach-raise-{label}"));
        let first = release_with(
            &repo,
            "0.78.0",
            vec![store("state_root", "beta", 5, 2, then)],
        );
        let head = head_with(&repo, vec![store("state_root", "beta", now, from, then)]);
        let report = run(&repo, &first, &head);
        assert_eq!(report.exit, 0, "{label}: {:?}", report.errors);
        report
            .text
            .lines()
            .filter(|line| line.starts_with("reach\t"))
            .map(|line| line.split('\t').nth(2).expect("a kind").to_owned())
            .collect::<Vec<String>>()
    };
    // The group reads through 6: the head at 6 is within what it reads, and at 7 is above it.
    assert!(reach("through-same", Some(6), 6, 2).is_empty());
    assert_eq!(reach("through-raised", Some(6), 7, 2), ["reach"]);
    // The group reads only what it writes, 5.
    assert_eq!(reach("plain-raised", None, 6, 2), ["reach"]);
    assert!(reach("plain-same", None, 5, 2).is_empty());
    // The head no longer reads what the group writes: it starts at 6.
    assert_eq!(reach("moved-up", Some(6), 7, 6), ["reach", "update"]);
}

#[test]
fn census_puts_releases_with_the_same_stores_in_one_group() {
    let repo = Repo::new("reach-one-group");
    let stores = || vec![store("state_root", "beta", 5, 2, None)];
    let first = release_with(&repo, "0.78.0", stores());
    release_with(&repo, "0.78.1", stores());
    let head = head_with(&repo, stores());
    let report = run(&repo, &first, &head);
    assert_eq!(report.exit, 0, "{:?}", report.errors);
    let header = format!("== group 1 tags 2 first {first}");
    assert!(
        report.text.lines().any(|line| line == header),
        "{}",
        report.text
    );
    assert!(
        !report
            .text
            .lines()
            .any(|line| line.starts_with("== group 2 ")),
        "{}",
        report.text
    );
    assert!(reach_of(&report).is_empty(), "{}", report.text);
}

#[test]
fn census_exits_2_when_a_release_of_the_level_has_no_lock() {
    let repo = Repo::new("reach-no-lock");
    let first = release_with(
        &repo,
        "0.78.0",
        vec![store("state_root", "beta", 5, 2, None)],
    );
    let without = repo.commit(
        &Tree {
            lock: None,
            ..Tree::at("0.78.1")
        },
        "a release without a lock",
    );
    repo.release("0.78.1", &without);
    let head = head_with(&repo, vec![store("state_root", "beta", 5, 2, None)]);
    let report = run(&repo, &first, &head);
    assert_eq!(report.exit, 2, "{}", report.text);
    assert!(names_an_input(&report, "reach"), "{:?}", report.errors);
    assert!(!names_an_input(&report, "lock"), "{:?}", report.errors);
    assert!(records(&report).is_empty(), "{}", report.text);
}

#[test]
fn census_exits_2_for_a_base_without_a_lock() {
    // The release's own commit has no lock: the lock input fails, and so does the reach, which
    // reads that release among the releases of its level.
    let repo = Repo::new("base-no-lock");
    let base = repo.commit(
        &Tree {
            lock: None,
            ..Tree::at("0.78.0")
        },
        "a release without a lock",
    );
    let tag = repo.release("0.78.0", &base);
    let head = repo.commit(&Tree::at("0.79.0"), "the head");
    let report = run(&repo, &tag, &head);
    assert_eq!(report.exit, 2, "{}", report.text);
    assert!(names_an_input(&report, "lock"), "{:?}", report.errors);
    assert!(records(&report).is_empty(), "{}", report.text);
}

#[test]
fn lock_range_prints_exactly_the_stores_that_differ_between_two_commits() {
    let repo = Repo::new("lock-range");
    let kept = store("environment", "kept", 3, 1, None);
    let first = repo.commit(
        &Tree {
            lock: Some(lock(
                vec![
                    store("environment", "raised", 1, 0, None),
                    kept.clone(),
                    store("environment", "gone", 2, 0, None),
                ],
                vec![named("environment", "*.partial", "a")],
            )),
            ..Tree::at("0.78.0")
        },
        "the first",
    );
    let second = repo.commit(
        &Tree {
            lock: Some(lock(
                vec![
                    store("environment", "raised", 1, 0, Some(2)),
                    kept,
                    store("state_root", "new", 1, 0, None),
                ],
                vec![
                    named("environment", "*.partial", "b"),
                    named("state_root", "kept-answers", "c"),
                ],
            )),
            ..Tree::at("0.78.0")
        },
        "the second",
    );
    let report = lock_range(&repo.directory, &first, &second);
    assert_eq!(report.exit, 0, "{:?}", report.errors);
    let digest = "229a74397c636e7453e591bc3c9bd0df702823e8e6d8b67f7e8b27363cbfe672";
    let stores: Vec<&str> = report
        .text
        .lines()
        .filter(|line| line.starts_with("# store "))
        .collect();
    assert_eq!(
        stores,
        vec![
            format!(
                "# store environment/gone removed version 2 migrates_from 0 reads_through none digest {digest}"
            ),
            format!(
                "# store environment/raised changed version 1 migrates_from 0 reads_through 2 digest {digest}"
            ),
            format!(
                "# store state_root/new added version 1 migrates_from 0 reads_through none digest {digest}"
            ),
        ]
    );
    assert!(!report.text.contains("environment/kept"), "{}", report.text);
    let mut expected: Vec<(String, &str)> =
        vec![("store:environment/raised#reads_through".to_owned(), "added")];
    for member in [
        "scope",
        "path",
        "recording",
        "version",
        "migrates_from",
        "digest",
        "kept",
    ] {
        expected.push((format!("store:environment/gone#{member}"), "removed"));
        expected.push((format!("store:state_root/new#{member}"), "added"));
    }
    expected.push(("named:environment/*.partial#reason".to_owned(), "text"));
    for member in NAMED_MEMBERS {
        expected.push((
            format!("named:state_root/kept-answers#{member}"),
            if member == "reason" { "text" } else { "added" },
        ));
    }
    expected.sort();
    let mut found: Vec<(String, &str)> = keyed(&report)
        .into_iter()
        .map(|(key, kind)| (key.to_owned(), kind))
        .collect();
    found.sort();
    assert_eq!(found, expected, "{}", report.text);
    let lines: Vec<&str> = report.text.lines().collect();
    assert_eq!(
        lines[0],
        format!("== lock-range base {first} head {second}")
    );
    assert_eq!(lines.last().copied(), Some("== lock-range end exit 0"));
    assert!(
        lines.contains(&format!("== count lock total {}", expected.len()).as_str()),
        "{}",
        report.text
    );
    // No release stands between the two commits, and a range of one commit with itself is empty.
    let same = lock_range(&repo.directory, &second, &second);
    assert_eq!(same.exit, 0, "{:?}", same.errors);
    assert!(
        keyed(&same).is_empty() && !same.text.contains("# store"),
        "{}",
        same.text
    );
}

#[test]
fn lock_range_exits_2_for_a_commit_that_is_none_and_a_lock_that_is_absent() {
    let repo = Repo::new("lock-range-refused");
    let first = repo.commit(&Tree::at("0.78.0"), "the first");
    let without = repo.commit(
        &Tree {
            lock: None,
            ..Tree::at("0.78.0")
        },
        "no lock",
    );
    for (label, base, head) in [
        ("no commit", "no-such-commit", first.as_str()),
        ("no head", first.as_str(), "--upload-pack"),
        ("lock absent at the head", first.as_str(), without.as_str()),
        ("lock absent at the base", without.as_str(), first.as_str()),
    ] {
        let report = lock_range(&repo.directory, base, head);
        assert_eq!(report.exit, 2, "{label}: {}", report.text);
        assert!(records(&report).is_empty(), "{label}: {}", report.text);
        assert!(!report.text.contains("# store"), "{label}: {}", report.text);
        assert_eq!(
            report.text.lines().last(),
            Some("== lock-range end exit 2"),
            "{label}"
        );
    }
}

#[test]
fn lock_range_is_a_mode_of_its_own() {
    let range = invocation(&words(&["--lock-range", "main~1", "HEAD"]));
    assert!(
        matches!(&range, Invocation::LockRange { base, head } if base == "main~1" && head == "HEAD"),
        "a range of two commits"
    );
    for arguments in [
        &["--lock-range"][..],
        &["--lock-range", "main"],
        &["--lock-range", "main", "HEAD", "extra"],
        &["--lock-range", "main", "--head"],
        &["--lock-range", "--base", "HEAD"],
        &[
            "--lock-range",
            "main",
            "HEAD",
            "--lock-range",
            "main",
            "HEAD",
        ],
        &["--check", "--lock-range", "main", "HEAD"],
        &["--lock-range", "main", "HEAD", "--census"],
        &[
            "--census",
            "--base",
            "tag",
            "--head",
            "HEAD",
            "--lock-range",
            "main",
            "HEAD",
        ],
    ] {
        assert!(is_refused(arguments), "{arguments:?}");
    }
}

#[test]
fn census_keeps_unknown_members_of_different_places_apart() {
    let key = "environment/agent-tools";
    // A name that holds the separators of a location is not a place of its own: a member of the
    // record named `entry/flavour` is not the member `flavour` of its entry, and a member of the
    // lock named like the location of a record's member is not that member.
    let with = |values: [i64; 4]| {
        let mut lock = lock(
            vec![store("environment", "agent-tools", 1, 0, None)],
            vec![],
        );
        lock["stores"][0]["entry/flavour"] = json!(values[0]);
        lock["stores"][0]["entry"]["flavour"] = json!(values[1]);
        lock["stores"][0]["flavour"] = json!(values[2]);
        lock[format!("stores[{key}]/flavour")] = json!(values[3]);
        lock
    };
    let base = with([1, 2, 3, 4]);
    // Each place changes alone, and prints its own line.
    let places: [(&str, [i64; 4], &str); 4] = [
        (
            "record-slash",
            [5, 2, 3, 4],
            "/stores[environment/agent-tools]/entry%2Fflavour",
        ),
        (
            "entry",
            [1, 5, 3, 4],
            "/stores[environment/agent-tools]/entry/flavour",
        ),
        (
            "record",
            [1, 2, 5, 4],
            "/stores[environment/agent-tools]/flavour",
        ),
        (
            "top",
            [1, 2, 3, 5],
            "/stores%5Benvironment%2Fagent-tools%5D%2Fflavour",
        ),
    ];
    for (label, head, location) in places {
        let report = census_of(&format!("places-{label}"), base.clone(), with(head));
        assert_eq!(
            keyed(&report),
            vec![(location, "member")],
            "{label}: {}",
            report.text
        );
    }
    // The key of a named path holds a separator of its own, and is written the same way.
    let named_with = |value: i64| {
        let mut lock = lock(
            vec![],
            vec![named("environment", "agent-tools/*.json", "r")],
        );
        lock["named"][0]["flavour"] = json!(value);
        lock
    };
    let report = census_of("places-named", named_with(1), named_with(2));
    assert_eq!(
        keyed(&report),
        vec![("/named[environment/agent-tools%2F*.json]/flavour", "member")],
        "{}",
        report.text
    );
}

#[test]
fn census_exits_2_for_a_reason_that_is_no_text() {
    let absent = {
        let mut entry = named("environment", "a", "r");
        entry.as_object_mut().expect("entry").remove("reason");
        lock(vec![], vec![entry])
    };
    let with = |reason: Value| {
        let mut entry = named("environment", "a", "r");
        entry["reason"] = reason;
        lock(vec![], vec![entry])
    };
    // An absent reason and a null one never share an identity: the second is no lock.
    let refused: [(&str, Value, Value); 5] = [
        ("absent-to-null", absent.clone(), with(Value::Null)),
        ("null-to-absent", with(Value::Null), absent.clone()),
        ("null-to-text", with(Value::Null), with(json!("a"))),
        ("absent-to-number", absent.clone(), with(json!(7))),
        ("text-to-list", with(json!("a")), with(json!(["a"]))),
    ];
    for (label, base, head) in refused {
        let fixture = lock_pair(&format!("reason-{label}"), base, head);
        let report = run_pair(&fixture);
        assert_eq!(report.exit, 2, "{label}: {}", report.text);
        assert!(
            names_an_input(&report, "lock"),
            "{label}: {:?}",
            report.errors
        );
        assert!(records(&report).is_empty(), "{label}: {}", report.text);
    }
    // The control: a reason that is there or absent, as text, prints its one line.
    let report = census_of("reason-absent-to-text", absent, with(json!("a")));
    assert_eq!(
        keyed(&report),
        vec![("named:environment/a#reason", "text")],
        "{}",
        report.text
    );
}

#[test]
fn lock_range_refuses_a_value_that_cannot_fit_its_line() {
    let repo = Repo::new("lock-range-values");
    let first = repo.commit(
        &Tree {
            lock: Some(lock(vec![store("environment", "kept", 1, 0, None)], vec![])),
            ..Tree::at("0.78.0")
        },
        "the first",
    );
    let ghost = "aa\n# store environment/ghost added version 1 migrates_from 0 reads_through none digest bb";
    let places: [(&str, &str, &str); 6] = [
        ("digest-newline", "digest", ghost),
        ("digest-space", "digest", "aa bb"),
        ("digest-empty", "digest", ""),
        ("version-newline", "version", ghost),
        ("migrates-from-space", "migrates_from", "1 2"),
        ("reads-through-tab", "reads_through", "1\t2"),
    ];
    for (label, member, value) in places {
        let mut head = store("environment", "kept", 1, 0, None);
        if member == "digest" {
            head["digest"] = json!(value);
        } else {
            head["entry"][member] = json!(value);
        }
        let second = repo.commit(
            &Tree {
                lock: Some(lock(vec![head], vec![])),
                ..Tree::at("0.78.0")
            },
            label,
        );
        let report = lock_range(&repo.directory, &first, &second);
        assert_eq!(report.exit, 2, "{label}: {}", report.text);
        assert!(
            report.errors.iter().any(|error| error.contains(member)),
            "{label}: {:?}",
            report.errors
        );
        // No line of the lock and no line of a store: the value stands in the error as text, and
        // no line of the output begins with what it holds.
        assert!(records(&report).is_empty(), "{label}: {}", report.text);
        assert!(
            report.text.lines().all(|line| !line.starts_with("# store")),
            "{label}: {}",
            report.text
        );
        assert_eq!(
            report.text.lines().last(),
            Some("== lock-range end exit 2"),
            "{label}"
        );
    }
}

#[test]
fn lock_range_exits_2_for_a_key_that_cannot_be_printed() {
    let repo = Repo::new("lock-range-tab");
    let first = repo.commit(
        &Tree {
            lock: Some(lock(vec![], vec![])),
            ..Tree::at("0.78.0")
        },
        "the first",
    );
    let second = repo.commit(
        &Tree {
            lock: Some(lock(vec![], vec![named("environment", "a\tb", "r")])),
            ..Tree::at("0.78.0")
        },
        "a named path with a tab in it",
    );
    let report = lock_range(&repo.directory, &first, &second);
    assert_eq!(report.exit, 2, "{}", report.text);
    assert!(records(&report).is_empty(), "{}", report.text);
    assert!(!report.text.contains("# store"), "{}", report.text);
    assert_eq!(report.text.lines().last(), Some("== lock-range end exit 2"));
}

#[test]
fn lock_range_names_a_store_only_where_a_line_of_its_own_differs() {
    let mut document = store("configuration", "configuration", 5, 1, Some(6));
    document["members"] = json!([
        { "member": "authority", "level": 2, "digest": "aa" },
        { "member": "mailbox", "level": 3, "digest": "bb" },
    ]);
    let range = |name: &str, head: Value| {
        let repo = Repo::new(&format!("lock-range-{name}"));
        let first = repo.commit(
            &Tree {
                lock: Some(lock(vec![document.clone()], vec![])),
                ..Tree::at("0.78.0")
            },
            "the first",
        );
        let second = repo.commit(
            &Tree {
                lock: Some(lock(vec![head], vec![])),
                ..Tree::at("0.78.0")
            },
            name,
        );
        let report = lock_range(&repo.directory, &first, &second);
        assert_eq!(report.exit, 0, "{name}: {:?}", report.errors);
        report
    };
    // The rows in another order are no difference of any line, and so of no store.
    let mut reversed = document.clone();
    reversed["members"] = json!([
        { "member": "mailbox", "level": 3, "digest": "bb" },
        { "member": "authority", "level": 2, "digest": "aa" },
    ]);
    let report = range("reversed", reversed);
    assert!(keyed(&report).is_empty(), "{}", report.text);
    assert!(!report.text.contains("# store"), "{}", report.text);
    // The control: a row that changes prints its line and the store.
    let mut changed = document.clone();
    changed["members"][1]["level"] = json!(4);
    let report = range("changed", changed);
    assert_eq!(
        keyed(&report),
        vec![(
            "store:configuration/configuration#members:mailbox",
            "changed"
        )],
        "{}",
        report.text
    );
    assert!(
        report
            .text
            .lines()
            .any(|line| line.starts_with("# store configuration/configuration changed ")),
        "{}",
        report.text
    );
}

/// A store's `promise` prints a line for each item of it, keyed by the item's name, and its
/// `permitted` prints one line, both keyed after the store's own key as a known member and never as
/// a member the census does not know.
#[test]
fn census_prints_the_pin_of_a_store_on_its_own_lines() {
    let key = "store:environment/registry";
    let mut pinned = store("environment", "registry", 27, 1, Some(28));
    pinned["promise"] = json!({ "ddl": "d1", "kept:Record": "k1", "owned": "o1" });
    pinned["permitted"] = json!({ "item": "kept:Record", "digest": "k2" });
    let changed = |change: &dyn Fn(&mut Value)| {
        let mut head = pinned.clone();
        change(&mut head);
        census_of(
            "pin",
            lock(vec![pinned.clone()], vec![]),
            lock(vec![head], vec![]),
        )
    };
    let promise = |item: &str| format!("{key}#promise/{item}");
    let permitted = format!("{key}#permitted");

    let report = changed(&|head: &mut Value| head["promise"]["kept:Record"] = json!("k3"));
    assert_eq!(
        keyed(&report),
        vec![(promise("kept:Record").as_str(), "changed")]
    );
    let report = changed(&|head: &mut Value| head["permitted"]["digest"] = json!("k4"));
    assert_eq!(keyed(&report), vec![(permitted.as_str(), "changed")]);
    let report = changed(&|head: &mut Value| head["promise"]["kept:Other"] = json!("k5"));
    assert_eq!(
        keyed(&report),
        vec![(promise("kept:Other").as_str(), "added")]
    );
    let report = changed(&|head: &mut Value| {
        head["promise"]
            .as_object_mut()
            .expect("promise")
            .remove("owned");
    });
    assert_eq!(keyed(&report), vec![(promise("owned").as_str(), "removed")]);
    let report = changed(&|head: &mut Value| {
        head.as_object_mut().expect("record").remove("permitted");
    });
    assert_eq!(keyed(&report), vec![(permitted.as_str(), "removed")]);

    // A store that gains its pin prints one line for each item and one for `permitted`.
    let plain = store("environment", "registry", 27, 1, Some(28));
    let report = census_of(
        "pin-new",
        lock(vec![plain], vec![]),
        lock(vec![pinned.clone()], vec![]),
    );
    let mut lines = keyed(&report);
    lines.sort_unstable();
    assert_eq!(
        lines,
        vec![
            (permitted.as_str(), "added"),
            (promise("ddl").as_str(), "added"),
            (promise("kept:Record").as_str(), "added"),
            (promise("owned").as_str(), "added"),
        ]
    );

    // A promise that is no object is no lock.
    let mut broken = pinned.clone();
    broken["promise"] = json!(["d1"]);
    let fixture = lock_pair(
        "pin-no-object",
        lock(vec![pinned], vec![]),
        lock(vec![broken], vec![]),
    );
    let report = run_pair(&fixture);
    assert_eq!(report.exit, 2, "{}", report.text);
    assert!(names_an_input(&report, "lock"), "{:?}", report.errors);
}

#[test]
fn lock_range_refuses_a_store_name_that_cannot_stand_in_a_line() {
    let repo = Repo::new("lock-range-store-name");
    let first = repo.commit(
        &Tree {
            lock: Some(lock(vec![], vec![])),
            ..Tree::at("0.78.0")
        },
        "the first",
    );
    // The name is refused before any value of the store: a space would split the line's words,
    // and a tab or a newline would end them.
    for (label, name) in [("space", "a b"), ("tab", "a\tb"), ("newline", "a\nb")] {
        let second = repo.commit(
            &Tree {
                lock: Some(lock(vec![store("environment", name, 1, 0, None)], vec![])),
                ..Tree::at("0.78.0")
            },
            label,
        );
        let report = lock_range(&repo.directory, &first, &second);
        assert_eq!(report.exit, 2, "{label}: {}", report.text);
        assert!(
            report
                .errors
                .iter()
                .any(|error| error.contains("cannot stand in a line of the range")),
            "{label}: {:?}",
            report.errors
        );
        assert!(records(&report).is_empty(), "{label}: {}", report.text);
        assert!(
            report.text.lines().all(|line| !line.starts_with("# store")),
            "{label}: {}",
            report.text
        );
        assert_eq!(
            report.text.lines().last(),
            Some("== lock-range end exit 2"),
            "{label}"
        );
    }
}

#[test]
fn census_keeps_a_literal_percent_apart_from_an_escaped_separator() {
    // A member named `a/b` is written `a%2Fb`; a member named `a%2Fb` holds a percent sign of its own,
    // which is written `%25`, so the two are two places.
    let with = |slash: i64, escape: i64| {
        let mut lock = lock(vec![], vec![]);
        lock["a/b"] = json!(slash);
        lock["a%2Fb"] = json!(escape);
        lock
    };
    let base = with(1, 2);
    for (label, head, location) in [
        ("slash", with(3, 2), "/a%2Fb"),
        ("escape", with(1, 3), "/a%252Fb"),
    ] {
        let report = census_of(&format!("percent-{label}"), base.clone(), head);
        assert_eq!(
            keyed(&report),
            vec![(location, "member")],
            "{label}: {}",
            report.text
        );
    }
    let report = census_of("percent-both", base, with(3, 3));
    let mut found = keyed(&report);
    found.sort();
    assert_eq!(
        found,
        vec![("/a%252Fb", "member"), ("/a%2Fb", "member")],
        "{}",
        report.text
    );
}
