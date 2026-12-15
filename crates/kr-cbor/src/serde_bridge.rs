//! serde integration through the maintained `ciborium` implementation.
//!
//! Outbound: serde serialises into a `ciborium` value, this module validates that value against
//! the profile and the canonical encoder produces the bytes.
//!
//! Inbound: the strict decoder validates the bytes and produces a [`CanonicalValue`], which this
//! module converts into a `ciborium` value for serde deserialisation. Nothing reaches serde before
//! wire order, duplicate keys and every byte rule have been checked.

use ciborium::value::Value;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::decode::decode;
use crate::encode::{encode, encode_within};
use crate::error::{CborError, Result};
use crate::limits::Limits;
use crate::shape::Checked;
use crate::value::{CanonicalMap, CanonicalValue, Integer};

/// Converts a `ciborium` value into a validated canonical value.
///
/// # Errors
///
/// Returns [`CborError::Unrepresentable`] for floats, tags and non-text map keys,
/// [`CborError::IntegerOutOfRange`] for integers outside the 64-bit argument range and
/// [`CborError::DuplicateKey`] when a map repeats a key.
pub fn from_ciborium(value: &Value) -> Result<CanonicalValue> {
    match value {
        Value::Null => Ok(CanonicalValue::Null),
        Value::Bool(value) => Ok(CanonicalValue::Bool(*value)),
        Value::Integer(value) => Ok(CanonicalValue::Integer(Integer::new(i128::from(*value))?)),
        Value::Bytes(bytes) => Ok(CanonicalValue::Bytes(bytes.clone())),
        Value::Text(text) => Ok(CanonicalValue::Text(text.clone())),
        Value::Array(items) => items
            .iter()
            .map(from_ciborium)
            .collect::<Result<Vec<_>>>()
            .map(CanonicalValue::Array),
        Value::Map(entries) => {
            let mut converted = Vec::with_capacity(entries.len());
            for (key, value) in entries {
                let Value::Text(key) = key else {
                    return Err(CborError::Unrepresentable {
                        reason: "map keys must be text strings",
                    });
                };
                converted.push((key.clone(), from_ciborium(value)?));
            }
            CanonicalMap::from_entries(converted).map(CanonicalValue::Map)
        }
        Value::Float(_) => Err(CborError::Unrepresentable {
            reason: "floats are forbidden; use a schema-defined integer or text representation",
        }),
        Value::Tag(..) => Err(CborError::Unrepresentable {
            reason: "tags are forbidden; timestamps are integer UTC milliseconds",
        }),
        _ => Err(CborError::Unrepresentable {
            reason: "value is outside the KR-CBOR-1 profile",
        }),
    }
}

/// Converts a canonical value into a `ciborium` value for serde deserialisation.
#[must_use]
pub fn to_ciborium(value: &CanonicalValue) -> Value {
    match value {
        CanonicalValue::Null => Value::Null,
        CanonicalValue::Bool(value) => Value::Bool(*value),
        CanonicalValue::Integer(value) => Value::Integer(
            ciborium::value::Integer::try_from(value.get()).expect("checked 64-bit argument range"),
        ),
        CanonicalValue::Bytes(bytes) => Value::Bytes(bytes.clone()),
        CanonicalValue::Text(text) => Value::Text(text.clone()),
        CanonicalValue::Array(items) => Value::Array(items.iter().map(to_ciborium).collect()),
        CanonicalValue::Map(map) => Value::Map(
            map.entries()
                .iter()
                .map(|(key, value)| (Value::Text(key.clone()), to_ciborium(value)))
                .collect(),
        ),
    }
}

/// Serialises a value and validates it against the profile.
///
/// # Errors
///
/// Returns [`CborError::Serialize`] when serde fails and a profile error when the resulting value
/// is outside KR-CBOR-1.
pub fn to_canonical_value<T>(value: &T) -> Result<CanonicalValue>
where
    T: Serialize + ?Sized,
{
    canonical_serialization(Value::serialized(value))
}

fn canonical_serialization(
    serialized: std::result::Result<Value, ciborium::value::Error>,
) -> Result<CanonicalValue> {
    let intermediate = serialized.map_err(|error| CborError::Serialize {
        message: error.to_string(),
    })?;
    from_ciborium(&intermediate)
}

/// Serialises a value to canonical KR-CBOR-1 bytes.
///
/// # Errors
///
/// Returns a profile error when the value cannot be represented.
pub fn to_canonical_vec<T>(value: &T) -> Result<Vec<u8>>
where
    T: Serialize + ?Sized,
{
    Ok(encode(&to_canonical_value(value)?))
}

/// Serialises a value to canonical bytes and checks it against `limits` first.
///
/// The buffer the encoding would fill is not allocated for a message that will be refused: the
/// length is counted through a counting writer, and only a message inside the bound is written
/// into a buffer of exactly that length. What an oversized message still costs is the validated
/// value tree and the encoder's own conversion of it, which are the same allocations writing the
/// bytes would have made.
///
/// # Errors
///
/// Returns a profile error, a limit error, or [`CborError::InputTooLarge`] when the encoding is
/// longer than `limits.max_message_len`.
pub fn to_canonical_vec_within<T>(value: &T, limits: &Limits) -> Result<Vec<u8>>
where
    T: Serialize + ?Sized,
{
    let value = to_canonical_value(value)?;
    value.check_limits(limits)?;
    encode_within(&value, limits.max_message_len)
}

/// How serde's own refusal of a text that a closed enumeration does not have begins, as
/// `serde::de::Error::unknown_variant` words it (serde 1.0.229: "unknown variant `{value}`,
/// expected {names}", or "..., there are no variants").
const UNKNOWN_VARIANT: &str = "unknown variant `";

/// The failure of a typed read that the CBOR library reported, as the bridge's error.
///
/// The library reads a value through its own deserializer, whose error is a custom text, so the
/// bridge's own `unknown_variant` constructor is never called, and a refusal of an unknown text
/// value of a closed enumeration reaches this function as serde's words. That one refusal is
/// [`CborError::UnknownValue`]: its message stands at the START of the text serde composes, so a
/// text that a message holds inside another refusal (`invalid type: string "unknown variant ..."`)
/// is not taken for it. The class keeps nothing of the message. Every other refusal is
/// [`CborError::Deserialize`] with its message, as before.
///
/// The words alone do not prove that a text was the cause: serde words a one-entry map, a byte
/// string and an array of a union's content the same way. So the class is given only to a read that
/// follows the schema check and whose check found every place of the value to have the kind that
/// its shape gives (`every_place_fits`). It is the classifier's law that nothing else of the value
/// can be what serde refused. Where no check stands behind the read, the class is never given.
///
/// Two named limits: a union that compiles to another shape than the tagged one (a union of one
/// variant, whose tag is a scalar's place, where a byte string fits), and a place that compiles to
/// `any`, which the walk does not look inside. For either the check cannot tell that a place does
/// not fit, so the class can be given for a value that holds no unknown text.
fn typed_failure(error: &ciborium::value::Error, every_place_fits: bool) -> CborError {
    let ciborium::value::Error::Custom(message) = error;
    if every_place_fits && message.starts_with(UNKNOWN_VARIANT) {
        CborError::UnknownValue
    } else {
        CborError::Deserialize {
            message: error.to_string(),
        }
    }
}

/// Reads a canonical value as a `T`, and tells `typed_failure` whether the class may be given.
fn read_typed<T>(value: &CanonicalValue, every_place_fits: bool) -> Result<T>
where
    T: DeserializeOwned + Serialize,
{
    let typed: T = to_ciborium(value)
        .deserialized()
        .map_err(|error| typed_failure(&error, every_place_fits))?;
    check_representation(value, to_canonical_value(&typed))?;
    Ok(typed)
}

/// Deserialises a validated canonical value.
///
/// The value is canonical, but that is not enough on its own: serde accepts more than one
/// representation of the same typed value. A unit enum variant, for example, arrives either as its
/// name or as a single-entry map holding null, and both produce the same Rust value while only one
/// of them is what the type serialises back to. A signed object that arrived in the other form
/// would re-serialise to different bytes than the ones its signature covers.
///
/// So the typed value is serialised again here and has to equal the value it came from. That makes
/// one representation of each type reachable, which is what lets a later stage re-encode a decoded
/// object and still get the bytes the signature was taken over.
///
/// There is no schema check behind this read, so it never gives [`CborError::UnknownValue`]: with
/// no shape it cannot prove that a text was what the target refused. [`from_checked`] reads a value
/// that passed the check.
///
/// # Errors
///
/// Returns [`CborError::Deserialize`] when the value does not match the target schema, or
/// [`CborError::NonCanonical`] when the typed value does not serialise back to the same value.
pub fn from_canonical_value<T>(value: &CanonicalValue) -> Result<T>
where
    T: DeserializeOwned + Serialize,
{
    read_typed(value, false)
}

/// Deserialises the value that the schema check passed, as [`from_canonical_value`] does, and
/// gives the failure its class where the check can vouch for it.
///
/// # Errors
///
/// Returns [`CborError::Deserialize`] when the value does not match the target schema,
/// [`CborError::UnknownValue`] when a text is no member of a closed enumeration that the target
/// holds and the check found every place of the value to have the kind that its shape gives
/// ([`Checked::every_place_fits()`]), or [`CborError::NonCanonical`] when the typed value does not
/// serialise back to the value it came from.
pub fn from_checked<T>(checked: &Checked<'_>) -> Result<T>
where
    T: DeserializeOwned + Serialize,
{
    read_typed(&checked.value, checked.every_place_fits())
}

fn check_representation(original: &CanonicalValue, encoded: Result<CanonicalValue>) -> Result<()> {
    if &encoded? != original {
        return Err(CborError::NonCanonical);
    }
    Ok(())
}

/// Strictly decodes canonical bytes and deserialises them. As [`from_canonical_value`] does, it
/// never gives [`CborError::UnknownValue`].
///
/// # Errors
///
/// Returns the first broken byte rule, [`CborError::Deserialize`] when the validated value does
/// not match the target schema, or [`CborError::NonCanonical`] when the typed value does not
/// serialise back to the bytes it came from.
pub fn from_canonical_slice<T>(bytes: &[u8], limits: &Limits) -> Result<T>
where
    T: DeserializeOwned + Serialize,
{
    from_canonical_value(&decode(bytes, limits)?)
}
