//! The input `host-record` of the census: the recorded frames of the fourth plugin host protocol,
//! read as raw JSON at both commits, against records that differ in one place.

use super::*;

/// A pair of commits whose trees differ in the recorded frames alone, at a base that is a release
/// of the level below the first one that has them.
fn frames_pair(name: &str, base: Option<String>, head: Option<String>) -> Pair {
    pair(
        &format!("host-record-{name}"),
        &Tree {
            frames: base,
            ..Tree::at("0.78.0")
        },
        &Tree {
            frames: head,
            ..Tree::at("0.79.0")
        },
    )
}

/// The text of a record.
fn text(record: &Value) -> Option<String> {
    Some(record.to_string())
}

/// A change to a record.
type Edit = fn(&mut Value);

/// The three places a broken record can stand, each with the commit that holds it: the base, the
/// head, and the head over a base that lacks the file. `kind` is the start of the name of each
/// repository.
fn broken_places(
    kind: &str,
    name: &str,
    whole: Option<String>,
    broken: Option<String>,
) -> [(String, &'static str, Pair); 3] {
    [
        (
            format!("{name} at the base"),
            "base",
            frames_pair(&format!("{kind}-base"), broken.clone(), whole.clone()),
        ),
        (
            format!("{name} at the head"),
            "head",
            frames_pair(&format!("{kind}-head"), whole, broken.clone()),
        ),
        (
            format!("{name} at the head, the base without the record"),
            "head",
            frames_pair(&format!("{kind}-head-only"), None, broken),
        ),
    ]
}

/// Whether an error of the census names this input and the commit that holds the broken record.
fn refuses_at(report: &CensusReport, side: &str) -> bool {
    report
        .errors
        .iter()
        .any(|error| error.starts_with("host-record") && error.contains(&format!("at the {side}")))
}

#[test]
fn census_exits_2_for_a_record_at_the_head_that_is_no_json_when_the_base_lacks_it() {
    let unfinished = Some("{ \"open\": ".to_owned());
    let report = run_pair(&frames_pair("unfinished", None, unfinished));
    assert_eq!(report.exit, 2, "{}", report.text);
    assert!(refuses_at(&report, "head"), "{:?}", report.errors);
    assert!(records(&report).is_empty(), "{}", report.text);
}

#[test]
fn census_exits_2_for_a_record_whose_top_level_is_no_object() {
    for (name, top) in [
        ("a list", json!([])),
        ("a text", json!("the frames")),
        ("a number", json!(4)),
        ("null", Value::Null),
    ] {
        for (label, side, fixture) in broken_places("top", name, text(&frames_record()), text(&top))
        {
            let report = run_pair(&fixture);
            assert_eq!(report.exit, 2, "{label}: {}", report.text);
            assert!(refuses_at(&report, side), "{label}: {:?}", report.errors);
            assert!(records(&report).is_empty(), "{label}: {}", report.text);
        }
    }
}

#[test]
fn census_exits_2_for_a_record_whose_containers_are_not_the_ones_the_lines_need() {
    let edits: [(&str, Edit); 6] = [
        ("open a list", |record| record["open"] = json!([])),
        ("closed a text", |record| record["closed"] = json!("frames")),
        ("descriptors a list", |record| {
            record["descriptors"] = json!([]);
        }),
        ("frames an object", |record| {
            record["open"]["frames"] = json!({});
        }),
        ("frames null", |record| {
            record["closed"]["frames"] = Value::Null;
        }),
        ("notices a text", |record| {
            record["closed"]["notices"] = json!("notice:gap");
        }),
    ];
    for (name, edit) in edits {
        let mut broken = frames_record();
        edit(&mut broken);
        for (label, side, fixture) in
            broken_places("container", name, text(&frames_record()), text(&broken))
        {
            let report = run_pair(&fixture);
            assert_eq!(report.exit, 2, "{label}: {}", report.text);
            assert!(refuses_at(&report, side), "{label}: {:?}", report.errors);
            assert!(records(&report).is_empty(), "{label}: {}", report.text);
        }
    }
}

/// The key and the kind of each line of the input `host-record`.
fn keyed(report: &CensusReport) -> Vec<(&str, &str)> {
    lines_of(report, "host-record")
        .into_iter()
        .map(|line| (line.0, line.1))
        .collect()
}

/// The census of two records, which has to end well.
fn census_of(name: &str, base: &Value, head: &Value) -> CensusReport {
    let report = run_pair(&frames_pair(name, text(base), text(head)));
    assert_eq!(report.exit, 0, "{name}: {:?}", report.errors);
    report
}

/// The census of the record as it stands and the record after `edit`.
fn census_after(name: &str, edit: Edit) -> CensusReport {
    let mut head = frames_record();
    edit(&mut head);
    census_of(name, &frames_record(), &head)
}

#[test]
fn census_prints_a_removed_frame_with_the_digest_of_the_whole_entry() {
    let report = census_after("removed-frame", |record| {
        record["open"]["frames"]
            .as_array_mut()
            .expect("frames")
            .pop();
    });
    assert_eq!(
        keyed(&report),
        vec![("open#2", "removed")],
        "{}",
        report.text
    );
    let entry = r#"{"connection":1,"digest":"0f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f0","kind":"response:document","length":9000}"#;
    assert_eq!(
        digest_of(&report, "host-record", "open#2", "removed"),
        Some(digest12(&format!(
            r#"{{"after":null,"before":{entry},"kind":"removed"}}"#
        )))
    );
}

#[test]
fn census_prints_a_changed_frame() {
    // The bytes of a frame, and the digest of a frame that is held as its length and digest.
    let edits: [(&str, &str, Edit); 2] = [
        ("open#0", "hex", |record| {
            record["open"]["frames"][0]["hex"] = json!("a164626f6479a2");
        }),
        ("open#2", "digest", |record| {
            record["open"]["frames"][2]["digest"] = json!("ffffffff");
        }),
    ];
    for (key, member, edit) in edits {
        let report = census_after(&format!("changed-{member}"), edit);
        assert_eq!(
            keyed(&report),
            vec![(key, "changed")],
            "{member}: {}",
            report.text
        );
    }
}

#[test]
fn census_prints_a_changed_connection() {
    let report = census_after("changed-connection", |record| {
        record["closed"]["frames"][1]["connection"] = json!(1);
    });
    assert_eq!(
        keyed(&report),
        vec![("closed#1", "changed")],
        "{}",
        report.text
    );
}

#[test]
fn census_prints_an_added_frame_and_moves_the_frames_after_one_inserted() {
    let report = census_after("added-frame", |record| {
        let frames = record["closed"]["frames"].as_array_mut().expect("frames");
        frames.push(json!({ "connection": 0, "kind": "notice:gap", "hex": "a0" }));
    });
    assert_eq!(
        keyed(&report),
        vec![("closed#3", "added")],
        "{}",
        report.text
    );
    // A frame inserted in the middle moves every later frame to the next index.
    let report = census_after("inserted-frame", |record| {
        let frames = record["open"]["frames"].as_array_mut().expect("frames");
        frames.insert(
            1,
            json!({ "connection": 0, "kind": "notice:gap", "hex": "a0" }),
        );
    });
    assert_eq!(
        keyed(&report),
        vec![
            ("open#1", "changed"),
            ("open#2", "changed"),
            ("open#3", "added")
        ],
        "{}",
        report.text
    );
}

#[test]
fn census_prints_a_changed_notice_set_for_each_session() {
    let report = census_after("changed-notices", |record| {
        record["closed"]["notices"] = json!(["notice:document"]);
    });
    assert_eq!(
        keyed(&report),
        vec![("closed#notices", "changed")],
        "{}",
        report.text
    );
    let report = census_after("changed-open-notices", |record| {
        record["open"]["notices"] = json!(["notice:document", "notice:fault", "notice:gap"]);
    });
    assert_eq!(
        keyed(&report),
        vec![("open#notices", "changed")],
        "{}",
        report.text
    );
}

#[test]
fn census_prints_a_changed_shape() {
    let report = census_after("changed-shape", |record| {
        record["open"]["shape"] = json!([["request:hello", "response:refused"]]);
    });
    assert_eq!(
        keyed(&report),
        vec![("open#shape", "changed")],
        "{}",
        report.text
    );
}

#[test]
fn census_prints_a_changed_added_and_removed_descriptor_by_name() {
    let report = census_after("changed-descriptor", |record| {
        record["descriptors"]["descriptor-4-stated-by-the-hello"]["protocol"] =
            json!("fixture-host/5");
    });
    assert_eq!(
        keyed(&report),
        vec![("descriptors#descriptor-4-stated-by-the-hello", "changed")],
        "{}",
        report.text
    );
    let report = census_after("added-descriptor", |record| {
        record["descriptors"]["descriptor-5"] = json!({ "protocol": "fixture-host/5" });
    });
    assert_eq!(
        keyed(&report),
        vec![("descriptors#descriptor-5", "added")],
        "{}",
        report.text
    );
    let report = census_after("removed-descriptor", |record| {
        record["descriptors"]
            .as_object_mut()
            .expect("descriptors")
            .remove("descriptor-3-served-by-the-test");
    });
    assert_eq!(
        keyed(&report),
        vec![("descriptors#descriptor-3-served-by-the-test", "removed")],
        "{}",
        report.text
    );
}

#[test]
fn census_prints_a_session_that_one_side_lacks_as_its_own_lines() {
    let mut head = frames_record();
    head.as_object_mut().expect("a record").remove("open");
    let report = census_of("session-gone", &frames_record(), &head);
    assert_eq!(
        keyed(&report),
        vec![
            ("/open", "member"),
            ("/open/frames", "member"),
            ("open#0", "removed"),
            ("open#1", "removed"),
            ("open#2", "removed"),
            ("open#shape", "removed"),
            ("open#notices", "removed"),
        ],
        "{}",
        report.text
    );
}

/// The identity of a line that says whether a container is there, whatever it holds.
fn held(before: bool, after: bool) -> String {
    digest12(&format!(
        r#"{{"after":{{"present":{after}}},"before":{{"present":{before}}},"kind":"member"}}"#
    ))
}

#[test]
fn census_prints_a_session_that_holds_nothing_apart_from_one_that_is_absent() {
    for name in ["open", "closed"] {
        let (mut absent, mut empty) = (frames_record(), frames_record());
        absent.as_object_mut().expect("a record").remove(name);
        empty[name] = json!({});
        let key = format!("/{name}");
        let added = census_of("session-empty-added", &absent, &empty);
        assert_eq!(
            keyed(&added),
            vec![(key.as_str(), "member")],
            "{name}: {}",
            added.text
        );
        assert_eq!(
            digest_of(&added, "host-record", &key, "member"),
            Some(held(false, true))
        );
        let removed = census_of("session-empty-removed", &empty, &absent);
        assert_eq!(
            keyed(&removed),
            vec![(key.as_str(), "member")],
            "{name}: {}",
            removed.text
        );
        assert_eq!(
            digest_of(&removed, "host-record", &key, "member"),
            Some(held(true, false))
        );
    }
}

#[test]
fn census_prints_frames_that_hold_nothing_apart_from_frames_that_are_absent() {
    for name in ["open", "closed"] {
        let (mut absent, mut empty) = (frames_record(), frames_record());
        (absent[name], empty[name]) = (json!({}), json!({ "frames": [] }));
        let key = format!("/{name}/frames");
        let added = census_of("frames-empty-added", &absent, &empty);
        assert_eq!(
            keyed(&added),
            vec![(key.as_str(), "member")],
            "{name}: {}",
            added.text
        );
        assert_eq!(
            digest_of(&added, "host-record", &key, "member"),
            Some(held(false, true))
        );
        let removed = census_of("frames-empty-removed", &empty, &absent);
        assert_eq!(
            keyed(&removed),
            vec![(key.as_str(), "member")],
            "{name}: {}",
            removed.text
        );
        assert_eq!(
            digest_of(&removed, "host-record", &key, "member"),
            Some(held(true, false))
        );
    }
}

#[test]
fn census_prints_descriptors_that_hold_nothing_apart_from_descriptors_that_are_absent() {
    let (mut absent, mut empty) = (frames_record(), frames_record());
    absent
        .as_object_mut()
        .expect("a record")
        .remove("descriptors");
    empty["descriptors"] = json!({});
    let added = census_of("descriptors-empty-added", &absent, &empty);
    assert_eq!(
        keyed(&added),
        vec![("/descriptors", "member")],
        "{}",
        added.text
    );
    assert_eq!(
        digest_of(&added, "host-record", "/descriptors", "member"),
        Some(held(false, true))
    );
    let removed = census_of("descriptors-empty-removed", &empty, &absent);
    assert_eq!(
        keyed(&removed),
        vec![("/descriptors", "member")],
        "{}",
        removed.text
    );
    assert_eq!(
        digest_of(&removed, "host-record", "/descriptors", "member"),
        Some(held(true, false))
    );
}

#[test]
fn census_prints_a_member_the_record_does_not_name_with_its_presence() {
    let added = census_after("member-top", |record| record["extra"] = json!(1));
    assert_eq!(keyed(&added), vec![("/extra", "member")], "{}", added.text);
    assert_eq!(
        digest_of(&added, "host-record", "/extra", "member"),
        Some(digest12(
            r#"{"after":{"present":true,"value":1},"before":{"present":false},"kind":"member"}"#
        ))
    );
    let in_session = census_after("member-session", |record| {
        record["closed"]["extra"] = json!(true);
    });
    assert_eq!(
        keyed(&in_session),
        vec![("/closed/extra", "member")],
        "{}",
        in_session.text
    );
    // A member that is absent and one that is `null` are two identities.
    let mut base = frames_record();
    base["extra"] = Value::Null;
    let gone = census_of("member-null-gone", &base, &frames_record());
    let null_added = census_after("member-null-added", |record| record["extra"] = Value::Null);
    let (gone, null_added) = (
        digest_of(&gone, "host-record", "/extra", "member"),
        digest_of(&null_added, "host-record", "/extra", "member"),
    );
    assert!(gone.is_some() && null_added.is_some());
    assert_ne!(gone, null_added);
    // A member whose name only looks like a session is a member.
    let looks = census_after("member-looks-like-a-session", |record| {
        record["opened"] = json!({ "frames": [] });
    });
    assert_eq!(keyed(&looks), vec![("/opened", "member")], "{}", looks.text);
}

#[test]
fn census_writes_the_name_of_a_member_the_way_a_location_does() {
    let report = census_after("member-names", |record| {
        record["a%b/c[d]"] = json!(1);
        record["closed"]["x%y/z"] = json!(2);
    });
    assert_eq!(
        keyed(&report),
        vec![
            ("/closed/x%25y%2Fz", "member"),
            ("/a%25b%2Fc%5Bd%5D", "member")
        ],
        "{}",
        report.text
    );
}
