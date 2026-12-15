//! A text value that a closed enumeration does not have is a failure of a class of its own.
//!
//! The schema check lets a text enumeration through as a scalar and does not look at its value, so
//! serde refuses a value that a later release added, and the bridge tells that refusal from the
//! other typed failures: a value of the wrong kind, a number out of range, a missing member. The
//! class keeps nothing of the value, and everywhere a failure is turned into a refusal or a shown
//! line it is the general typed failure again: the same rule and the same words.
//!
//! The words of serde alone do not prove that a text was the cause: serde words a one-entry map, a
//! byte string and an array of a union's content the same way. So the class is given only by a read
//! that follows the schema check, and only where the check found every place of the value to have
//! the kind that its shape gives. A read with no check never gives it.
//!
//! These cases hold the one function that tells them apart to serde's own words: each reads a value
//! that serde itself refuses through the bridge's checked read, so a change of those words turns the
//! first case red.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::Arc;

use kr_cbor::{
    CanonicalMap, CanonicalValue, CborError, Extensions, Limits, Member, ObjectShape, Shape,
    TaggedShape, Undeclared, check, decode, encode, from_canonical_slice, from_canonical_value,
    from_checked,
};
use serde::{Deserialize, Serialize};

/// Stands for everything a failure must not show.
const MARKER: &str = "kr-marker-4d2a";

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum State {
    /// The work is going on.
    Running,
    /// The work is over.
    Done,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Report {
    state: State,
    count: u8,
    note: String,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Reports {
    states: Vec<State>,
    last: Option<State>,
}

/// A union of two unit variants, told apart by the text of `kind`.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Inner {
    X,
    Y,
}

/// A union whose content serde buffers before it reads it: its variant `a` holds another union and
/// a report, so a text that the report holds is read from buffered content.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Outer {
    A { inner: Inner, report: Report },
    B { note: String },
}

/// Every undeclared key is an ordinary field.
struct NoMembers;

impl Extensions for NoMembers {
    fn classify(&self, _object: &ObjectShape, _key: &str) -> Member {
        Member::Field
    }
}

/// The key `ext.scalar` is a member of an extension admitted in every object, as a scalar.
struct Admits;

impl Extensions for Admits {
    fn classify(&self, _object: &ObjectShape, key: &str) -> Member {
        if key == "ext.scalar" {
            Member::Admitted(Arc::new(Shape::Scalar))
        } else {
            Member::Field
        }
    }
}

fn int(value: i128) -> CanonicalValue {
    CanonicalValue::integer(value).expect("in range")
}

fn text(value: &str) -> CanonicalValue {
    CanonicalValue::text(value)
}

fn map(entries: &[(&str, CanonicalValue)]) -> CanonicalValue {
    CanonicalValue::Map(
        CanonicalMap::from_entries(
            entries
                .iter()
                .map(|(key, value)| ((*key).to_owned(), value.clone())),
        )
        .expect("distinct keys"),
    )
}

fn array(items: Vec<CanonicalValue>) -> CanonicalValue {
    CanonicalValue::Array(items)
}

fn report(state: CanonicalValue, count: CanonicalValue, note: &str) -> CanonicalValue {
    map(&[("state", state), ("count", count), ("note", text(note))])
}

/// `R`: a report that every type reads.
fn valid_report() -> CanonicalValue {
    report(text("done"), int(1), "kept")
}

fn object(name: &str, fields: &[(&str, Shape)]) -> ObjectShape {
    ObjectShape {
        name: Some(name.to_owned()),
        fields: fields
            .iter()
            .map(|(field, shape)| ((*field).to_owned(), shape.clone()))
            .collect::<BTreeMap<_, _>>(),
        undeclared: Undeclared::Refuse,
    }
}

/// A closed enumeration of words is a scalar to the check.
fn state_shape() -> Shape {
    Shape::Scalar
}

fn report_shape() -> Shape {
    Shape::Object(Arc::new(object(
        "Report",
        &[
            ("state", state_shape()),
            ("count", Shape::Scalar),
            ("note", Shape::Scalar),
        ],
    )))
}

fn reports_shape() -> Shape {
    Shape::Object(Arc::new(object(
        "Reports",
        &[
            ("states", Shape::Array(Arc::new(state_shape()))),
            ("last", state_shape()),
        ],
    )))
}

fn inner_shape() -> Shape {
    let variants = ["x", "y"]
        .into_iter()
        .map(|variant| {
            (
                variant.to_owned(),
                Arc::new(object("Inner", &[("kind", Shape::Scalar)])),
            )
        })
        .collect();
    Shape::Tagged(Arc::new(TaggedShape::new(
        Some("Inner".to_owned()),
        "kind".to_owned(),
        variants,
    )))
}

fn outer_shape() -> Shape {
    let variants = BTreeMap::from([
        (
            "a".to_owned(),
            Arc::new(object(
                "Outer",
                &[
                    ("kind", Shape::Scalar),
                    ("inner", inner_shape()),
                    ("report", report_shape()),
                ],
            )),
        ),
        (
            "b".to_owned(),
            Arc::new(object(
                "Outer",
                &[("kind", Shape::Scalar), ("note", Shape::Scalar)],
            )),
        ),
    ]);
    Shape::Tagged(Arc::new(TaggedShape::new(
        Some("Outer".to_owned()),
        "kind".to_owned(),
        variants,
    )))
}

fn outer(inner_kind: CanonicalValue, report: CanonicalValue) -> CanonicalValue {
    map(&[
        ("inner", map(&[("kind", inner_kind)])),
        ("kind", text("a")),
        ("report", report),
    ])
}

/// What the checked read of `value` as a `T` gives: the walk first, and then the read that takes its
/// result.
fn checked_read<T: serde::de::DeserializeOwned + Serialize + std::fmt::Debug>(
    value: &CanonicalValue,
    shape: &Shape,
) -> Result<T, CborError> {
    let checked = check(value, shape, &NoMembers).expect("the walk refuses nothing here");
    from_checked::<T>(&checked)
}

/// What the checked read of `value` as a `T` refuses with.
fn refused<T: serde::de::DeserializeOwned + Serialize + std::fmt::Debug>(
    value: &CanonicalValue,
    shape: &Shape,
) -> CborError {
    checked_read::<T>(value, shape).expect_err("a value that the type does not read")
}

#[test]
fn a_value_that_serde_refuses_for_a_closed_enumeration_is_the_class() {
    // The members that the type has are read.
    assert_eq!(
        checked_read::<Report>(&valid_report(), &report_shape())
            .expect("a member of the enumeration"),
        Report {
            state: State::Done,
            count: 1,
            note: "kept".to_owned(),
        }
    );

    // A text that is none of them, as a member of an object, at the top, in an array and in an
    // option.
    let as_a_member = refused::<Report>(&report(text("paused"), int(1), "kept"), &report_shape());
    assert_eq!(as_a_member, CborError::UnknownValue, "{as_a_member:?}");
    let at_the_top = refused::<State>(&text("paused"), &state_shape());
    assert_eq!(at_the_top, CborError::UnknownValue, "{at_the_top:?}");
    let states = map(&[
        ("states", array(vec![text("running"), text("paused")])),
        ("last", CanonicalValue::Null),
    ]);
    let in_an_array = refused::<Reports>(&states, &reports_shape());
    assert_eq!(in_an_array, CborError::UnknownValue, "{in_an_array:?}");
    let last = map(&[("states", array(Vec::new())), ("last", text("paused"))]);
    let in_an_option = refused::<Reports>(&last, &reports_shape());
    assert_eq!(in_an_option, CborError::UnknownValue, "{in_an_option:?}");

    // The same value, read from bytes.
    let bytes = encode(&report(text("paused"), int(1), "kept"));
    let decoded = decode(&bytes, &Limits::DEFAULT).expect("canonical bytes");
    let from_bytes = refused::<Report>(&decoded, &report_shape());
    assert_eq!(from_bytes, CborError::UnknownValue, "{from_bytes:?}");
}

#[test]
fn a_value_of_the_wrong_kind_a_number_out_of_range_and_a_missing_member_are_not_the_class() {
    let of_the_wrong_kind = refused::<Report>(&report(int(3), int(1), "kept"), &report_shape());
    let out_of_range = refused::<Report>(&report(text("done"), int(300), "kept"), &report_shape());
    let missing = refused::<Report>(
        &map(&[("count", int(1)), ("note", text("kept"))]),
        &report_shape(),
    );
    for (what, error) in [
        (
            "an integer where the enumeration's text belongs",
            of_the_wrong_kind,
        ),
        ("a number that does not fit its type", out_of_range),
        ("a member that is not there", missing),
    ] {
        assert!(
            matches!(error, CborError::Deserialize { .. }),
            "{what}: {error:?}"
        );
    }
}

#[test]
fn a_text_that_holds_the_words_of_serde_is_not_the_class() {
    // The words of serde's refusal stand inside the message of another refusal, and as a value
    // that is read without a failure.
    let words = "unknown variant `paused`, expected `running` or `done`";
    let inside_another_refusal =
        refused::<Report>(&report(text("done"), text(words), "kept"), &report_shape());
    assert!(
        matches!(inside_another_refusal, CborError::Deserialize { .. }),
        "{inside_another_refusal:?}"
    );
    checked_read::<Report>(&report(text("done"), int(1), words), &report_shape())
        .expect("a note that holds the words is only a note");
}

#[test]
fn the_class_says_what_the_general_typed_failure_says_and_nothing_of_the_value() {
    let unknown = refused::<Report>(&report(text(MARKER), int(1), "kept"), &report_shape());
    assert_eq!(unknown, CborError::UnknownValue, "{unknown:?}");
    let general = CborError::Deserialize {
        message: String::new(),
    };
    assert_eq!(unknown.rule(), general.rule());
    assert_eq!(unknown.to_string(), general.to_string());
    for rendering in [
        unknown.to_string(),
        format!("{unknown:?}"),
        format!("{unknown:#?}"),
    ] {
        assert!(!rendering.contains(MARKER), "{rendering}");
    }
    assert!(
        format!("{unknown:?}").starts_with(unknown.rule()),
        "the debug form names the rule first: {unknown:?}"
    );
}

/// The table of what the checked read gives for a value that serde refuses with the words of an
/// unknown variant, and for the values whose refusal only reads like it: the class is given for a
/// text that no member of a closed enumeration is, and for nothing else.
#[test]
fn only_an_unknown_text_at_a_place_that_fits_is_the_class() {
    let paused = report(text("paused"), int(1), "kept");
    let one_entry_map = report(map(&[("paused", CanonicalValue::Null)]), int(1), "kept");
    let done_in_a_map = report(map(&[("done", CanonicalValue::Null)]), int(1), "kept");
    let bytes_of = |word: &str| CanonicalValue::Bytes(word.as_bytes().to_vec());

    // 1 to 6: a text that no member is, at every kind of place that fits.
    let mut table: Vec<(&str, CborError, CborError)> = vec![(
        "1: a report with a state that is no member",
        refused::<Report>(&paused, &report_shape()),
        CborError::UnknownValue,
    )];
    table.push((
        "2: the enumeration at the top",
        refused::<State>(&text("paused"), &state_shape()),
        CborError::UnknownValue,
    ));
    table.push((
        "3: in an array",
        refused::<Reports>(
            &map(&[
                ("last", CanonicalValue::Null),
                ("states", array(vec![text("running"), text("paused")])),
            ]),
            &reports_shape(),
        ),
        CborError::UnknownValue,
    ));
    table.push((
        "4: in an option",
        refused::<Reports>(
            &map(&[("last", text("paused")), ("states", array(Vec::new()))]),
            &reports_shape(),
        ),
        CborError::UnknownValue,
    ));
    table.push((
        "5: as the key of a map",
        refused::<BTreeMap<State, u8>>(
            &map(&[("paused", int(1))]),
            &Shape::Map(Arc::new(Shape::Scalar)),
        ),
        CborError::UnknownValue,
    ));
    table.push((
        "6: a text under buffered content",
        refused::<Outer>(&outer(text("x"), paused.clone()), &outer_shape()),
        CborError::UnknownValue,
    ));

    // 7 to 11: serde words these as an unknown variant too, and a place of the value does not have
    // the kind that its shape gives, so they are the ordinary refusal.
    table.push((
        "7: a one-entry map where the enumeration's text belongs",
        refused::<Report>(&one_entry_map, &report_shape()),
        CborError::Deserialize {
            message: String::new(),
        },
    ));
    table.push((
        "8: a byte string as the tag of a union under buffered content",
        refused::<Outer>(&outer(bytes_of("paused"), valid_report()), &outer_shape()),
        CborError::Deserialize {
            message: String::new(),
        },
    ));
    table.push((
        "9: an array where a tagged union belongs",
        refused::<Inner>(&array(vec![text("paused")]), &inner_shape()),
        CborError::Deserialize {
            message: String::new(),
        },
    ));
    table.push((
        "10: an array where an object belongs, under buffered content",
        refused::<Outer>(
            &outer(text("x"), array(vec![text("paused"), int(1), text("kept")])),
            &outer_shape(),
        ),
        CborError::Deserialize {
            message: String::new(),
        },
    ));
    table.push((
        "11: a one-entry map in an option",
        refused::<Reports>(
            &map(&[
                ("last", map(&[("done", CanonicalValue::Null)])),
                ("states", array(vec![text("paused")])),
            ]),
            &reports_shape(),
        ),
        CborError::Deserialize {
            message: String::new(),
        },
    ));

    // 12 and 13: the typed read succeeds and the round trip refuses, as it did.
    table.push((
        "12: a one-entry map for a word that is a member",
        refused::<Report>(&done_in_a_map, &report_shape()),
        CborError::NonCanonical,
    ));
    table.push((
        "13: a byte string for a tag that is a member",
        refused::<Outer>(&outer(bytes_of("x"), valid_report()), &outer_shape()),
        CborError::NonCanonical,
    ));

    // 14: no check stands behind the read, so no shape proves the text.
    table.push((
        "14: the value of row 1, read with no check",
        from_canonical_value::<Report>(&paused).expect_err("a value that the type does not read"),
        CborError::Deserialize {
            message: String::new(),
        },
    ));

    assert_eq!(table.len(), 14, "the table is of fourteen");
    for (what, got, expected) in table {
        match expected {
            CborError::Deserialize { .. } => assert!(
                matches!(got, CborError::Deserialize { .. }),
                "{what}: {got:?}"
            ),
            expected => assert_eq!(got, expected, "{what}"),
        }
    }
}

/// An entry with no check never gives the class: no shape stands behind it to prove that a text was
/// what the type refused, whether the value is read or the bytes are.
#[test]
fn an_entry_with_no_check_never_gives_the_class() {
    let paused = report(text("paused"), int(1), "kept");
    let from_a_value =
        from_canonical_value::<Report>(&paused).expect_err("a value that the type does not read");
    assert!(
        matches!(from_a_value, CborError::Deserialize { .. }),
        "{from_a_value:?}"
    );
    let from_bytes = from_canonical_slice::<Report>(&encode(&paused), &Limits::DEFAULT)
        .expect_err("a value that the type does not read");
    assert!(
        matches!(from_bytes, CborError::Deserialize { .. }),
        "{from_bytes:?}"
    );
    let at_the_top = from_canonical_value::<State>(&text("paused"))
        .expect_err("a value that the type does not read");
    assert!(
        matches!(at_the_top, CborError::Deserialize { .. }),
        "{at_the_top:?}"
    );
}

/// The walk refuses nothing new: each value that does not fit a place gives the same `Ok` as it did
/// before, with the value kept as it is, and says that some place did not fit.
#[test]
fn the_walk_answers_the_same_for_a_value_that_does_not_fit_and_says_so() {
    let cases = [
        (
            "7: a one-entry map where a scalar belongs",
            report(map(&[("paused", CanonicalValue::Null)]), int(1), "kept"),
            report_shape(),
        ),
        (
            "8: a byte string as a union's tag",
            outer(CanonicalValue::Bytes(b"paused".to_vec()), valid_report()),
            outer_shape(),
        ),
        (
            "9: an array where a tagged union belongs",
            array(vec![text("paused")]),
            inner_shape(),
        ),
        (
            "10: an array where an object belongs",
            outer(text("x"), array(vec![text("paused"), int(1), text("kept")])),
            outer_shape(),
        ),
        (
            "a scalar where an array belongs",
            map(&[("last", CanonicalValue::Null), ("states", text("paused"))]),
            reports_shape(),
        ),
    ];
    for (what, value, shape) in cases {
        let checked = check(&value, &shape, &NoMembers).expect(what);
        assert!(matches!(checked.value, Cow::Borrowed(_)), "{what}");
        assert!(checked.members.is_empty(), "{what}");
        assert!(!checked.every_place_fits(), "{what}");
    }

    // The values that fit, and a tag that is not there (the typed layer refuses a missing tag, and
    // it is no place of the wrong kind), say that every place fits.
    for (what, value, shape) in [
        ("a report", valid_report(), report_shape()),
        ("a union", outer(text("x"), valid_report()), outer_shape()),
        (
            "a union with no tag",
            map(&[("note", text("kept"))]),
            outer_shape(),
        ),
    ] {
        let checked = check(&value, &shape, &NoMembers).expect(what);
        assert!(checked.every_place_fits(), "{what}");
    }
}

/// A one-of whose first alternative refused the value leaves what that alternative met to the one
/// that took it: the value fits where the second alternative says, and the first one's
/// array-for-a-scalar is no fact of it. A value that no alternative takes does not fit.
#[test]
fn a_one_of_puts_the_flag_back_after_an_alternative_that_refused() {
    let first = object("First", &[("a", Shape::Scalar), ("z", Shape::Scalar)]);
    let second = object(
        "Second",
        &[
            ("a", Shape::Array(Arc::new(Shape::Scalar))),
            ("b", Shape::Scalar),
        ],
    );
    let shape = Shape::OneOf(Arc::from([
        Shape::Object(Arc::new(first)),
        Shape::Object(Arc::new(second)),
    ]));
    let value = map(&[("a", array(vec![int(1)])), ("b", int(2))]);
    let checked = check(&value, &shape, &NoMembers).expect("the second alternative takes it");
    assert!(
        checked.every_place_fits(),
        "the first alternative refused the value, and what it met is put back"
    );

    // No alternative takes a map where each is a scalar or an array.
    let by_kind = Shape::OneOf(Arc::from([
        Shape::Scalar,
        Shape::Array(Arc::new(Shape::Scalar)),
    ]));
    let a_map = map(&[("a", int(1))]);
    let checked = check(&a_map, &by_kind, &NoMembers).expect("nothing is refused");
    assert!(
        !checked.every_place_fits(),
        "no alternative takes the value"
    );
    let a_scalar = int(1);
    let checked = check(&a_scalar, &by_kind, &NoMembers).expect("a scalar fits");
    assert!(checked.every_place_fits());
}

/// A member of an admitted extension is not read by the typed layer of the message, so a place of
/// it that does not fit is no fact of the message.
#[test]
fn the_walk_inside_an_admitted_extension_member_does_not_say_a_place_does_not_fit() {
    let shape = Shape::Object(Arc::new(object("Carries", &[("a", Shape::Scalar)])));
    let value = map(&[("a", int(1)), ("ext.scalar", array(vec![int(2)]))]);
    let checked = check(&value, &shape, &Admits).expect("the member is admitted");
    assert_eq!(checked.members.len(), 1);
    assert!(
        checked.every_place_fits(),
        "the member's array at its scalar place is not counted"
    );

    // The same array at a place of the message itself does not fit.
    let value = map(&[("a", array(vec![int(2)]))]);
    let checked = check(&value, &shape, &Admits).expect("nothing is refused");
    assert!(!checked.every_place_fits());
}

/// The values the table is made of are what its types write: a value that fits reads, and writes
/// back as it was read, so a refusal in the table is the value's and not the fixture's.
#[test]
fn the_types_of_the_table_are_read_from_their_own_writes() {
    let report = checked_read::<Report>(&valid_report(), &report_shape()).expect("a report");
    assert_eq!(
        to_value(&report),
        valid_report(),
        "a report is written as it is read"
    );
    let outer_value = outer(text("y"), valid_report());
    let read = checked_read::<Outer>(&outer_value, &outer_shape()).expect("a union");
    assert_eq!(
        read,
        Outer::A {
            inner: Inner::Y,
            report
        }
    );
    assert_eq!(to_value(&read), outer_value);
}

fn to_value<T: Serialize>(value: &T) -> CanonicalValue {
    kr_cbor::to_canonical_value(value).expect("a value that encodes")
}
