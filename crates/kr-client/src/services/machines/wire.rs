//! The forms the machines routes use on the wire, and the readers of what they answer.
//!
//! Every path, name, bound and shape of a request or an answer is in this file, so that a change of
//! the service's contract is a change here and nowhere else. The service is not trusted: an answer
//! is read whole or refused whole, and a refusal says which rule it broke, never what the answer
//! held.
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
use crate::services::relay::unreadable;

/// Where the list is read, and where an entry is removed.
pub(super) const LIST_PATH: &str = "/api/machines";
pub(super) const REMOVE_PATH: &str = "/api/machines/remove";

/// Where a host publishes its own entry.
pub(super) const PUBLISH_PATH: &str = "/api/machines/publish";

/// The method a publish's credential names. The list and the remove carry a bearer token and no
/// credential: their names only say which request an envelope answers.
pub const PUBLISH_METHOD: &str = "machine.publish";
pub const LIST_METHOD: &str = "machine.list";
pub const REMOVE_METHOD: &str = "machine.remove";

/// The domain a publish's body is signed under: the text the service checks a publish against.
pub const PUBLISH_DOMAIN: &str = "kr-relay-machine-publish/1";

/// The most entries an account lists.
pub const MAX_MACHINES: usize = 32;

/// The largest time an answer carries, in milliseconds: the largest integer a number of the
/// service's own language holds exactly.
const MAX_TIME_MS: u64 = 1 << 53;

/// The most characters an `os` has.
const MAX_OS: usize = 16;

/// The characters of a canonical base64url text of 32 bytes.
const KEY_TEXT: usize = 43;

/// The characters of a listing's identifier.
const LISTING_TEXT: usize = 36;

/// The most scopes a service offers that this reader takes, and the longest one.
const MAX_OFFERED: usize = 64;
const MAX_OFFERED_SCOPE: usize = 64;

/// What a refused answer says: the rule it broke, from this file's own words.
fn refused(rule: &'static str) -> ClientError {
    unreadable(200, rule)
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

/// The members of `value`, which has to be an object of exactly `members`.
fn object_of<'a>(
    value: &'a Value,
    members: &[&str],
    rule: &'static str,
) -> Result<&'a Map<String, Value>> {
    let object = value.as_object().ok_or_else(|| refused(rule))?;
    if object.len() != members.len() || members.iter().any(|name| !object.contains_key(*name)) {
        return Err(refused(rule));
    }
    Ok(object)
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

/// A time in milliseconds: a whole number of at most 2^53.
fn time_of(value: &Value, rule: &'static str) -> Result<u64> {
    value
        .as_u64()
        .filter(|time| *time <= MAX_TIME_MS)
        .ok_or_else(|| refused(rule))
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
    let object = object_of(data, &["state"], rule)?;
    match object["state"].as_str() {
        Some("listed") => Ok(PublishState::Listed),
        Some("full") => Ok(PublishState::Full),
        Some("removed") => Ok(PublishState::Removed),
        _ => Err(refused(rule)),
    }
}

/// The answer to a remove: an empty object. The route's success carries nothing to read, and an
/// answer that carries something is not the route's.
pub(super) fn read_remove(data: &Value) -> Result<()> {
    if data.as_object().is_some_and(Map::is_empty) {
        Ok(())
    } else {
        Err(refused("the answer to a remove is not an empty object"))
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
