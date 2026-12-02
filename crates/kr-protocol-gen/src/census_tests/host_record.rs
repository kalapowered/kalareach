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

/// The census, which must end in 2 and name this input, without a line of any input.
fn assert_refused(name: &str, fixture: &Pair) {
    let report = run_pair(fixture);
    assert_eq!(report.exit, 2, "{name}: {}", report.text);
    assert!(
        names_an_input(&report, "host-record"),
        "{name}: {:?}",
        report.errors
    );
    assert!(records(&report).is_empty(), "{name}: {}", report.text);
}

#[test]
fn census_exits_2_for_a_record_at_the_head_that_is_no_json_when_the_base_lacks_it() {
    let unfinished = Some("{ \"open\": ".to_owned());
    assert_refused("head", &frames_pair("unfinished", None, unfinished));
}

#[test]
fn census_exits_2_for_a_record_whose_top_level_is_no_object() {
    for (name, top) in [
        ("a list", json!([])),
        ("a text", json!("the frames")),
        ("a number", json!(4)),
        ("null", Value::Null),
    ] {
        let (whole, broken) = (text(&frames_record()), text(&top));
        assert_refused(
            &format!("{name} at the base"),
            &frames_pair("top-base", broken.clone(), whole.clone()),
        );
        assert_refused(
            &format!("{name} at the head"),
            &frames_pair("top-head", whole, broken.clone()),
        );
        assert_refused(
            &format!("{name} at the head, the base without the record"),
            &frames_pair("top-head-only", None, broken),
        );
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
        let (whole, broken) = (text(&frames_record()), text(&broken));
        assert_refused(
            &format!("{name} at the base"),
            &frames_pair("container-base", broken.clone(), whole.clone()),
        );
        assert_refused(
            &format!("{name} at the head"),
            &frames_pair("container-head", whole, broken.clone()),
        );
        assert_refused(
            &format!("{name} at the head, the base without the record"),
            &frames_pair("container-head-only", None, broken),
        );
    }
}
