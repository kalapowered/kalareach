//! A text that a closed enumeration of a message does not have, read through the wire's typed read.
//!
//! The wire reads a message through the schema check and then through `kr_cbor::from_checked`, which
//! gives the class `UnknownValue` only where serde refused a text and every place of the value has the
//! kind that its shape gives. The words of serde alone do not prove that: an answer sent as an array
//! of one text is worded the same way, and is the ordinary refusal.

use std::collections::BTreeMap;
use std::sync::Arc;

use kr_cbor::{CanonicalMap, CanonicalValue, CborError, Shape};
use kr_protocol::ids::{EnvironmentId, GrantId};
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::{Nullable, Uuid};
use kr_protocol::session::{OpenedVia, SessionOpenResult};
use kr_protocol::wire::{from_value, shape_of};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The answer of `session.open` that a host gives for a connection that acts under the pairing.
fn the_open_answer() -> SessionOpenResult {
    SessionOpenResult::InForce {
        session: Box::new(Nullable::null()),
        environment_id: EnvironmentId::new(Uuid::from_bytes([1; 16])),
        grant_id: GrantId::new(Uuid::from_bytes([2; 16])),
        via: OpenedVia::Pairing,
        actions: std::iter::once(ActionRight::SessionView).collect(),
        includes_live_screen: false,
        history_from_ms: Nullable::null(),
        ends_at_ms: Nullable::null(),
    }
}

/// `answer` as the type writes it.
fn written(answer: &SessionOpenResult) -> CanonicalValue {
    kr_cbor::to_canonical_value(answer).expect("an answer that encodes")
}

/// `value` with the text of every member named `via` replaced by `word`.
fn with_via(value: &CanonicalValue, word: &str) -> CanonicalValue {
    match value {
        CanonicalValue::Map(map) => {
            let entries = map
                .entries()
                .iter()
                .map(|(key, member)| match member {
                    CanonicalValue::Text(_) if key == "via" => {
                        (key.clone(), CanonicalValue::text(word))
                    }
                    other => (key.clone(), with_via(other, word)),
                })
                .collect();
            CanonicalValue::Map(
                CanonicalMap::from_sorted_entries(entries).expect("entries in their own order"),
            )
        }
        CanonicalValue::Array(items) => {
            CanonicalValue::Array(items.iter().map(|item| with_via(item, word)).collect())
        }
        other => other.clone(),
    }
}

#[test]
fn the_open_answer_of_a_host_that_this_build_reads_is_read() {
    let answer = the_open_answer();
    let read = from_value::<SessionOpenResult>(&written(&answer)).expect("a valid answer");
    assert_eq!(read, answer);
}

#[test]
fn the_open_answer_sent_as_an_array_with_one_text_is_the_ordinary_refusal() {
    let sent = kr_cbor::to_canonical_value(&serde_json::json!(["paused"]))
        .expect("an answer that encodes");
    let refused =
        from_value::<SessionOpenResult>(&sent).expect_err("an array is no answer to the open");
    assert!(
        matches!(refused, CborError::Deserialize { .. }),
        "{refused:?}"
    );
}

#[test]
fn a_later_word_in_the_open_answer_is_the_class() {
    let before = written(&the_open_answer());
    let later = with_via(&before, "a_later_word");
    let (before_map, later_map) = (
        before.as_map().expect("an answer is a map"),
        later.as_map().expect("an answer is a map"),
    );
    assert_eq!(
        later_map.get("via"),
        Some(&CanonicalValue::text("a_later_word"))
    );
    for (key, member) in before_map.entries() {
        if key != "via" {
            assert_eq!(later_map.get(key), Some(member), "{key}");
        }
    }
    let refused =
        from_value::<SessionOpenResult>(&later).expect_err("a word that this build does not have");
    assert_eq!(refused, CborError::UnknownValue, "{refused:?}");
}

/// An enumeration of the case's own, with documented words.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Word {
    /// The work is going on.
    Running,
    /// The work is over.
    Done,
}

#[test]
fn a_map_keyed_by_a_documented_enumeration_has_scalar_values_and_an_unknown_key_is_the_class() {
    let shape = shape_of::<BTreeMap<Word, u8>>();
    assert_eq!(*shape, Shape::Map(Arc::new(Shape::Scalar)), "{shape:?}");

    let sent = CanonicalValue::Map(
        CanonicalMap::from_entries([(
            "paused".to_owned(),
            CanonicalValue::integer(1).expect("in range"),
        )])
        .expect("distinct keys"),
    );
    let refused = from_value::<BTreeMap<Word, u8>>(&sent)
        .expect_err("a key that this build's enumeration does not have");
    assert_eq!(refused, CborError::UnknownValue, "{refused:?}");
}
