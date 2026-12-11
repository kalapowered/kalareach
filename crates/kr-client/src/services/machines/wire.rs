//! The forms the machines routes use on the wire, and the readers of what they answer.
//!
//! Every path, name, bound and shape of a request or an answer of these routes is in this file, so
//! that a change of the service's contract is a change here and nowhere else. (The one address that
//! is not here is the service's metadata document, which the account module reads: only what
//! [`read_offered`] takes from it is here.) The service is not trusted: an answer is read whole or
//! refused whole, and a refusal says which rule it broke, never what the answer held.
//!
//! The envelope is read here too, and strictly, not by the reader the other routes share: a success
//! has exactly the members `ok` and `data` under the status 200, a refusal exactly `ok` and
//! `error`, and an `error` holds a `code`, a `message` and at most a `retryAfterSeconds`. Anything
//! else, an unknown member, both outcomes, neither, a repeated member, a success under another
//! status, is this reader's own refusal of the whole answer. A refusal the service makes is shown by
//! this library's own words and the class of its code: the service's message is never read into
//! an error, and nothing of it reaches a person.
//!
//! Where the contract leaves a form open, this file takes the narrowest one and says so beside it:
//!
//! - A publish is signed as a relay request whose method is `machine.publish`, over the canonical
//!   form of its body under the domain [`PUBLISH_DOMAIN`], as the payer sign-in is.
//! - A remove answers an empty object: a member in it is a refusal.
//! - A listing's identifier is the 36 characters of a lower-case UUID: groups of 8, 4, 4, 4 and 12
//!   hexadecimal digits joined by hyphens, and nothing else.
//! - A computer's `os` is 1 to 16 characters of `a-z`, `0-9`, `_` and `-`.

use std::collections::HashSet;

use kr_cbor::{CborError, signing_value};
use kr_protocol::scalars::{AuthorisationKey, EndpointKey, from_base64url, to_base64url};
use serde::Serialize;
use serde_json::{Map, Value};

use super::{ListingId, Machine, MachineList, PublishRequest, PublishState};
use crate::error::{ClientError, Result};
use crate::retry::UserAction;
use crate::services::alternatives::Alternatives;
use crate::services::relay::{ServiceHttpAnswer, classify};
use crate::services::signed::named_code;
use crate::shown::Shown;
use kr_protocol::error::ErrorCode;

/// Where the list is read, and where an entry is removed.
pub(super) const LIST_PATH: &str = "/api/machines";
pub(super) const REMOVE_PATH: &str = "/api/machines/remove";

/// Where a host publishes its own entry.
pub(super) const PUBLISH_PATH: &str = "/api/machines/publish";

/// The method a publish's credential names. The list and the remove carry a bearer token and no
/// credential.
pub const PUBLISH_METHOD: &str = "machine.publish";

/// The domain a publish's body is signed under: the text the service checks a publish against.
pub const PUBLISH_DOMAIN: &str = "kr-relay-machine-publish/1";

/// The most entries an account lists.
pub const MAX_MACHINES: usize = 32;

/// The one status of a success: the service sends 200 and no other, so no other is read as one.
const SUCCESS_STATUS: u16 = 200;

/// The largest whole number an answer carries (a time in milliseconds, a delay in seconds): 2^53 - 1,
/// the largest integer a number of the service's own language holds exactly. 2^53 is not safe: it
/// and 2^53 + 1 read back there as the same number.
const MAX_WHOLE: u64 = (1 << 53) - 1;

/// The most characters an `os` has.
const MAX_OS: usize = 16;

/// The characters of a canonical base64url text of 32 bytes.
const KEY_TEXT: usize = 43;

/// The characters of a listing's identifier.
const LISTING_TEXT: usize = 36;

/// The most scopes a service offers that this reader takes, and the longest one.
const MAX_OFFERED: usize = 64;
const MAX_OFFERED_SCOPE: usize = 64;

/// What a request does, which decides what an answer this reader refuses can say about it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    /// A read: the list. It changes nothing, so an answer that cannot be read leaves nothing
    /// undone, and the service is, for now, not available.
    Read,
    /// A publish or a remove. The service may have done what was asked before it answered, so an
    /// answer that cannot be read is an unknown outcome, whatever status carried it.
    Change,
}

/// An answer to a request of `kind`, refused: the rule it broke, from this file's own words.
///
/// The class turns on the kind of the request alone. A read leaves nothing undone, so the service
/// is not available now. A change may have been carried out before the service answered, and a
/// status the service chose does not say that it was not, so its outcome is unknown.
pub(super) fn unread(kind: Kind, status: u16, rule: impl Into<Shown>) -> ClientError {
    let code = match kind {
        Kind::Change => ErrorCode::OutcomeUnknown,
        Kind::Read => ErrorCode::UpstreamUnavailable,
    };
    ClientError::refusal(
        code,
        crate::shown!("the service answered {} and {}", status, rule.into()),
    )
}

/// What a refused list or metadata document says: the rule it broke, in the class of a service
/// that is not available now.
fn refused(rule: &'static str) -> ClientError {
    unread(Kind::Read, 200, rule)
}

/// What a refused answer to a publish or a remove says: the rule it broke, in the class of an
/// unknown outcome.
fn unconfirmed(rule: &'static str) -> ClientError {
    unread(Kind::Change, 200, rule)
}

/// The body of a publish: the members the service reads, and no others.
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PublishBody {
    account_id: String,
    endpoint_id: EndpointKey,
    os: String,
}

impl PublishBody {
    pub(super) fn of(request: &PublishRequest) -> Self {
        Self {
            account_id: request.account_id().to_owned(),
            endpoint_id: request.endpoint_id(),
            os: request.os().to_owned(),
        }
    }

    /// The bytes this body's digest is taken over.
    ///
    /// # Errors
    ///
    /// Returns a CBOR error when the body cannot be represented in KR-CBOR-1.
    pub(super) fn signing_input(&self) -> std::result::Result<Vec<u8>, CborError> {
        Ok(kr_cbor::encode(&signing_value(
            PUBLISH_DOMAIN,
            vec![kr_cbor::to_canonical_value(self)?],
        )))
    }
}

/// The body of a remove.
#[derive(Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RemoveBody<'a> {
    listing_id: &'a str,
}

impl<'a> RemoveBody<'a> {
    pub(super) const fn of(listing: &'a ListingId) -> Self {
        Self {
            listing_id: listing.as_str(),
        }
    }
}

/// Whether `text` is an `os` of the form a listing carries.
pub(super) fn is_os(text: &str) -> bool {
    (1..=MAX_OS).contains(&text.len())
        && text
            .bytes()
            .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
}

/// Whether `object` has exactly the members `members`: each of them, and no other.
fn has_exactly(object: &Map<String, Value>, members: &[&str]) -> bool {
    object.len() == members.len() && members.iter().all(|name| object.contains_key(*name))
}

/// The members of `value`, which has to be an object of exactly `members`.
fn object_of<'a>(
    value: &'a Value,
    members: &[&str],
    rule: &'static str,
) -> Result<&'a Map<String, Value>> {
    value
        .as_object()
        .filter(|object| has_exactly(object, members))
        .ok_or_else(|| refused(rule))
}

/// The `data` of the envelope of an answer, read whole.
///
/// A success is exactly `{"ok": true, "data": ..}` under the status 200 and no other. A refusal is
/// exactly `{"ok": false, "error": {"code": .., "message": ..}}`, with a `retryAfterSeconds` in the
/// error when the service names a delay: it comes back as an error of the class its code names and
/// with this library's own words, and the service's message is never read into it. Every other
/// answer, whatever its status, is refused as one that is not this reader's: for a request of
/// [`Kind::Read`] the service is not available now, and for a [`Kind::Change`] the outcome is
/// unknown.
pub(super) fn read_envelope(answer: &ServiceHttpAnswer, kind: Kind) -> Result<Value> {
    let not_read = |what: &'static str| unread(kind, answer.status, what);
    let value: Value = crate::services::json::read(&answer.body).map_err(|fault| {
        unread(
            kind,
            answer.status,
            crate::shown!("its answer is not one this client reads: {}", fault),
        )
    })?;
    let envelope = value
        .as_object()
        .ok_or_else(|| not_read("its answer is not an envelope"))?;
    let shape = "its answer is not an envelope of this service's two forms";
    match envelope.get("ok").and_then(Value::as_bool) {
        Some(true) if answer.status == SUCCESS_STATUS && has_exactly(envelope, &["ok", "data"]) => {
            Ok(envelope["data"].clone())
        }
        Some(false) if has_exactly(envelope, &["ok", "error"]) => {
            Err(refusal_of(&envelope["error"], answer.status, kind)
                .unwrap_or_else(|| not_read(shape)))
        }
        _ => Err(not_read(shape)),
    }
}

/// The error a refusal envelope's `error` stands for, or nothing when it is not one: an object of
/// a text `code`, a text `message` and at most a whole-number `retryAfterSeconds`.
///
/// The error says the library's own words. The class and the action come from the code, as the
/// other routes of the service have them, and the code is kept only when this client's contract
/// names it: its message, and a code it does not name, go no further than this function.
///
/// One code is read by the kind of the request, under every status. The service's own
/// `OUTCOME_UNKNOWN` says that it cannot tell whether it did what was asked: on a change that is an
/// unknown outcome, and on a read nothing was done, so the service is not available now like any
/// other failure of the service, and a person waits. The status that carried it does not change
/// either class.
fn refusal_of(error: &Value, status: u16, kind: Kind) -> Option<ClientError> {
    let object = error.as_object()?;
    if object
        .keys()
        .any(|name| !matches!(name.as_str(), "code" | "message" | "retryAfterSeconds"))
    {
        return None;
    }
    let code = object.get("code")?.as_str()?;
    object.get("message")?.as_str()?;
    let retry_after_seconds = match object.get("retryAfterSeconds") {
        None => None,
        Some(seconds) => Some(whole_of(seconds)?),
    };
    let (class, action) = match (kind, code) {
        (Kind::Change, "OUTCOME_UNKNOWN") => {
            (ErrorCode::OutcomeUnknown, UserAction::CheckTheOutcome)
        }
        (Kind::Read, "OUTCOME_UNKNOWN") => (ErrorCode::UpstreamUnavailable, UserAction::Wait),
        _ => classify(code, status),
    };
    Some(ClientError::Refused {
        error: crate::error::refusal(class, Shown::said("the service refused the request")),
        retry_after_seconds,
        action,
        service_code: named_code(code),
        alternatives: Alternatives::none(),
    })
}

/// A text of the form a key travels in: 43 characters of the unpadded URL-safe alphabet that
/// decode to 32 bytes and encode back to the same text, so one key has one text.
fn key_of(value: &Value, rule: &'static str) -> Result<[u8; 32]> {
    let text = value.as_str().ok_or_else(|| refused(rule))?;
    if text.len() != KEY_TEXT {
        return Err(refused(rule));
    }
    let bytes: [u8; 32] = from_base64url(text)
        .ok()
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or_else(|| refused(rule))?;
    if to_base64url(&bytes) != text {
        return Err(refused(rule));
    }
    Ok(bytes)
}

/// A whole number in integer form of at most [`MAX_WHOLE`]: digits only. A number written with a
/// fraction or an exponent is refused though its value is whole (`1.0`, `1e0`), because the service
/// writes none, and so is a negative one.
fn whole_of(value: &Value) -> Option<u64> {
    value.as_u64().filter(|number| *number <= MAX_WHOLE)
}

/// A time in milliseconds.
fn time_of(value: &Value, rule: &'static str) -> Result<u64> {
    whole_of(value).ok_or_else(|| refused(rule))
}

/// A listing's identifier: the 36 characters of a lower-case UUID.
fn listing_of(value: &Value) -> Result<ListingId> {
    let rule = "a listing's identifier is not a lower-case UUID";
    let text = value.as_str().ok_or_else(|| refused(rule))?;
    let bytes = text.as_bytes();
    let shaped = bytes.len() == LISTING_TEXT
        && bytes.iter().enumerate().all(|(place, byte)| {
            if matches!(place, 8 | 13 | 18 | 23) {
                *byte == b'-'
            } else {
                matches!(byte, b'0'..=b'9' | b'a'..=b'f')
            }
        });
    if shaped {
        Ok(ListingId::from_text(text))
    } else {
        Err(refused(rule))
    }
}

/// One entry of the list.
fn machine_of(value: &Value) -> Result<Machine> {
    let rule = "an entry of the list is not one this client reads";
    let object = object_of(
        value,
        &[
            "listing_id",
            "host_key",
            "endpoint_id",
            "os",
            "listed_at_ms",
        ],
        rule,
    )?;
    let os = object["os"]
        .as_str()
        .filter(|os| is_os(os))
        .ok_or_else(|| {
            refused("an entry's os is not 1 to 16 characters of a-z, 0-9, underscore and hyphen")
        })?;
    Ok(Machine {
        listing_id: listing_of(&object["listing_id"])?,
        host_key: AuthorisationKey::from_bytes(key_of(
            &object["host_key"],
            "an entry's host key is not a canonical key",
        )?),
        endpoint_id: EndpointKey::from_bytes(key_of(
            &object["endpoint_id"],
            "an entry's endpoint is not a canonical key",
        )?),
        os: os.to_owned(),
        listed_at_ms: time_of(&object["listed_at_ms"], "an entry's time is out of bounds")?,
    })
}

/// The list the service answers: at most [`MAX_MACHINES`] entries, each whole, none repeating a
/// host key or an identifier, and the time it was read. A fault anywhere refuses the whole answer;
/// no entry is read from an answer that has a bad one.
pub(super) fn read_list(data: &Value) -> Result<MachineList> {
    let object = object_of(
        data,
        &["machines", "read_at_ms"],
        "the list is not one this client reads",
    )?;
    let entries = object["machines"]
        .as_array()
        .ok_or_else(|| refused("the list's entries are not a list"))?;
    if entries.len() > MAX_MACHINES {
        return Err(refused("the list has more entries than an account keeps"));
    }
    let read_at_ms = time_of(&object["read_at_ms"], "the list's time is out of bounds")?;
    let mut machines = Vec::with_capacity(entries.len());
    let mut keys = HashSet::new();
    let mut listings = HashSet::new();
    for entry in entries {
        let machine = machine_of(entry)?;
        if !keys.insert(*machine.host_key.as_bytes()) {
            return Err(refused("the list names one host key twice"));
        }
        if !listings.insert(machine.listing_id.clone()) {
            return Err(refused("the list names one listing twice"));
        }
        machines.push(machine);
    }
    Ok(MachineList {
        machines,
        read_at_ms,
    })
}

/// The answer to a publish: one of the three states the service names, and nothing else.
pub(super) fn read_publish(data: &Value) -> Result<PublishState> {
    let rule = "the answer to a publish is not one this client reads";
    let object = data
        .as_object()
        .filter(|object| has_exactly(object, &["state"]))
        .ok_or_else(|| unconfirmed(rule))?;
    match object["state"].as_str() {
        Some("listed") => Ok(PublishState::Listed),
        Some("full") => Ok(PublishState::Full),
        Some("removed") => Ok(PublishState::Removed),
        _ => Err(unconfirmed(rule)),
    }
}

/// The answer to a remove: an empty object. The route's success carries nothing to read, and an
/// answer that carries something is not the route's.
pub(super) fn read_remove(data: &Value) -> Result<()> {
    if data.as_object().is_some_and(Map::is_empty) {
        Ok(())
    } else {
        Err(unconfirmed("the answer to a remove is not an empty object"))
    }
}

/// The scopes the service's metadata document offers: its `scopes_supported`, as at most 64 texts
/// of 1 to 64 printable ASCII characters without a space, none repeated. The rest of the document
/// is the service's and is not read. A fault anywhere refuses the whole document.
pub(super) fn read_offered(document: &Value) -> Result<Vec<String>> {
    let object = document
        .as_object()
        .ok_or_else(|| refused("the service's metadata is not an object"))?;
    let listed = object
        .get("scopes_supported")
        .and_then(Value::as_array)
        .ok_or_else(|| refused("the service's metadata names no list of scopes"))?;
    if listed.len() > MAX_OFFERED {
        return Err(refused(
            "the service offers more scopes than this client reads",
        ));
    }
    let mut scopes: Vec<String> = Vec::with_capacity(listed.len());
    for scope in listed {
        let text = scope
            .as_str()
            .filter(|text| {
                (1..=MAX_OFFERED_SCOPE).contains(&text.len())
                    && text.bytes().all(|byte| (0x21..=0x7e).contains(&byte))
            })
            .ok_or_else(|| refused("a scope the service offers is not one this client reads"))?;
        if scopes.iter().any(|held| held == text) {
            return Err(refused("the service offers one scope twice"));
        }
        scopes.push(text.to_owned());
    }
    Ok(scopes)
}

#[cfg(test)]
mod tests {
    use kr_cbor::sha256;

    use super::*;

    /// The vector file the integration cases read, with the service's two vectors of a publish.
    const VECTORS: &str = include_str!("../../../tests/vectors/machines.json");

    /// The text of a vector member.
    fn text(value: &Value, member: &str) -> String {
        value[member]
            .as_str()
            .unwrap_or_else(|| panic!("the vector names {member}"))
            .to_owned()
    }

    fn unhex(digits: &str) -> Vec<u8> {
        (0..digits.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&digits[at..at + 2], 16).expect("hexadecimal"))
            .collect()
    }

    /// For each of the service's two vectors, the bytes this client signs a publish's body as, and
    /// the SHA-256 of them, are the vector's bytes and digest, byte for byte.
    #[test]
    fn the_signing_input_and_digest_of_each_publish_vector_are_the_services() {
        let vectors: Value = serde_json::from_str(VECTORS).expect("the vector file");
        let cases = vectors["publish_request"]["cases"]
            .as_array()
            .expect("the publish vectors");
        assert_eq!(cases.len(), 2, "the service's two vectors");
        for case in cases {
            let id = text(case, "id");
            assert_eq!(
                text(case, "domain"),
                PUBLISH_DOMAIN,
                "{id}: the domain text"
            );
            let body = &case["json"];
            let endpoint: [u8; 32] = from_base64url(&text(body, "endpoint_id"))
                .expect("a key text")
                .try_into()
                .expect("32 bytes");
            let request = PublishRequest::new(
                &text(body, "account_id"),
                EndpointKey::from_bytes(endpoint),
                &text(body, "os"),
            )
            .expect("a request");
            let input = PublishBody::of(&request)
                .signing_input()
                .expect("a signing input");
            assert_eq!(
                input,
                unhex(&text(case, "signing_input_hex")),
                "{id}: the signing input"
            );
            assert_eq!(
                sha256(&input).to_vec(),
                unhex(&text(case, "sha256")),
                "{id}: the digest"
            );
        }
    }
}
