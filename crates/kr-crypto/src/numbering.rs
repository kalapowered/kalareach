//! The key, the offsets and the tokens that number what a reader whose history has a bound is shown.
//!
//! A host draws one [`NumberingKey`] for each subject and each moment a reader's history reaches
//! back to, from a secret only it holds. A program that numbers for the host (a worker numbering
//! output) is handed the key and nothing of the secret. An [`offset`] is what a sequence's own
//! positions are shifted by for that reader ([`kr_protocol::numbering::Offset`]), and a [`token`]
//! stands for a value the reader can only compare with another for equality. Both are drawn into
//! `[OFFSET_FLOOR, 2 * OFFSET_FLOOR)`, so no number a reader is shown can be mistaken for a position
//! of a sequence, and neither depends on anything but the key, the domain, the subject and the
//! value: not on a connection, so a device sees the same number on every one it makes.

use kr_protocol::ids::SessionId;
use kr_protocol::numbering::{Domain, OFFSET_FLOOR};

use crate::kdf::{hmac_sha256_secret, hmac_sha256_with};
use crate::secret::SymmetricKey;

/// How many bytes a numbering key, and the secret one is drawn from, is.
pub const KEY_BYTES: usize = 32;

/// What a key is drawn under, ahead of the subject and the moment.
const KEY_LABEL: &[u8] = b"kr-attention/numbering-key/1";

/// What a number belongs to: the session whose output it counts, an attention item, a change set, a
/// capability record.
///
/// A subject is its kind and its bytes, each length-prefixed wherever it is hashed, so a session and
/// another kind of subject never give one key, and no two ways of splitting the same bytes do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Subject {
    kind: &'static str,
    bytes: Vec<u8>,
}

impl Subject {
    /// The kind of a session.
    pub const SESSION: &'static str = "session";

    /// Returns the subject of `bytes` of one kind.
    #[must_use]
    pub fn new(kind: &'static str, bytes: impl Into<Vec<u8>>) -> Self {
        Self {
            kind,
            bytes: bytes.into(),
        }
    }

    /// Returns a session as a subject.
    #[must_use]
    pub fn session(session_id: SessionId) -> Self {
        Self::new(Self::SESSION, session_id.to_string().into_bytes())
    }

    /// Appends the subject's kind and then its bytes, each behind its length.
    fn write_to(&self, message: &mut Vec<u8>) {
        write_with_length(message, self.kind.as_bytes());
        write_with_length(message, &self.bytes);
    }
}

fn write_with_length(message: &mut Vec<u8>, bytes: &[u8]) {
    message.extend_from_slice(&(bytes.len() as u64).to_be_bytes());
    message.extend_from_slice(bytes);
}

/// Draws a number into `[OFFSET_FLOOR, 2 * OFFSET_FLOOR)` from a digest. The range is a power of
/// two, so every number in it is as likely as every other.
fn draw(digest: &[u8; KEY_BYTES]) -> u64 {
    let mut head = [0u8; 8];
    head.copy_from_slice(&digest[..8]);
    OFFSET_FLOOR + u64::from_be_bytes(head) % OFFSET_FLOOR
}

/// The key one subject's numbers are drawn under for readers whose history reaches back to one
/// moment.
///
/// It lives in one heap allocation for its whole life, written there by the derivation and never
/// moved out of it, and the allocation is wiped where it stands when the key is dropped. It cannot
/// be cloned and is never printed.
#[derive(Debug)]
pub struct NumberingKey(Box<SymmetricKey>);

impl NumberingKey {
    /// Returns the bytes a host hands over.
    #[must_use]
    pub const fn expose(&self) -> &[u8; KEY_BYTES] {
        self.0.expose()
    }

    /// Draws the key for `subject` and the `moment` (milliseconds) a reader's history reaches back
    /// to from the host's `secret`.
    #[must_use]
    pub fn derive(secret: &[u8; KEY_BYTES], subject: &Subject, moment: u64) -> Self {
        let mut message = KEY_LABEL.to_vec();
        subject.write_to(&mut message);
        message.extend_from_slice(&moment.to_be_bytes());
        Self(hmac_sha256_secret(secret, &message))
    }
}

/// Returns the offset a sequence of `domain` is numbered by under `key`.
///
/// It is an HMAC of the key and the domain's label, so it is the same whenever it is asked for, and
/// it is unrelated to the offset of any other domain under the same key.
#[must_use]
pub fn offset(key: &NumberingKey, domain: Domain) -> u64 {
    let mut message = b"kr-attention/offset/".to_vec();
    message.extend_from_slice(domain.label().as_bytes());
    message.extend_from_slice(b"/1");
    hmac_sha256_with(key.0.expose(), &message, draw)
}

/// Returns the token that stands for `value` of `subject` in `domain` under `key`.
///
/// It is an HMAC of the key, the domain's label, the subject and the value. A reader that holds two
/// tokens can tell whether they are equal and nothing else about them.
#[must_use]
pub fn token(key: &NumberingKey, domain: Domain, subject: &Subject, value: u64) -> u64 {
    let mut message = b"kr-attention/token/".to_vec();
    message.extend_from_slice(domain.label().as_bytes());
    message.extend_from_slice(b"/1");
    subject.write_to(&mut message);
    message.extend_from_slice(&value.to_be_bytes());
    hmac_sha256_with(key.0.expose(), &message, draw)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use kr_protocol::scalars::{Mac256, Uuid};

    use super::*;

    const RANGE: core::ops::Range<u64> = OFFSET_FLOOR..2 * OFFSET_FLOOR;

    fn session(byte: u8) -> Subject {
        Subject::session(SessionId::new(Uuid::from_bytes([byte; 16])))
    }

    fn key_of(seed: u8) -> NumberingKey {
        NumberingKey::derive(&[seed; KEY_BYTES], &session(1), 5_000)
    }

    /// KR-REQ-10.49: a key is the same whenever it is asked for under one secret, one subject and
    /// one moment, and another for any other.
    #[test]
    fn a_key_is_fixed_by_the_secret_the_subject_and_the_moment() {
        let secret = [7; KEY_BYTES];
        let key = NumberingKey::derive(&secret, &session(1), 5_000);
        assert_eq!(
            key.expose(),
            NumberingKey::derive(&secret, &session(1), 5_000).expose()
        );
        assert_ne!(key.expose(), &secret, "the key is not the secret");
        for (what, other) in [
            (
                "another moment",
                NumberingKey::derive(&secret, &session(1), 5_001),
            ),
            (
                "another subject",
                NumberingKey::derive(&secret, &session(2), 5_000),
            ),
            (
                "another store's secret",
                NumberingKey::derive(&[8; KEY_BYTES], &session(1), 5_000),
            ),
        ] {
            assert_ne!(key.expose(), other.expose(), "{what}");
        }
    }

    /// A subject is its kind and its bytes, each with its length: the same bytes of another kind,
    /// or the same text split another way between the two, are another subject.
    #[test]
    fn a_subject_of_another_kind_gives_another_key() {
        let secret = [7; KEY_BYTES];
        let derive = |subject: &Subject| *NumberingKey::derive(&secret, subject, 5_000).expose();
        assert_ne!(
            derive(&Subject::new("session", b"bc".to_vec())),
            derive(&Subject::new("item", b"bc".to_vec())),
            "the same bytes under another kind"
        );
        assert_ne!(
            derive(&Subject::new("ab", b"c".to_vec())),
            derive(&Subject::new("a", b"bc".to_vec())),
            "the same text split another way"
        );
    }

    /// KR-REQ-10.49: the numbers one fixed secret gives for one subject and one moment are these, in
    /// every release. A device that keeps a number it was shown and a later daemon must agree on
    /// what that number was, so a change of the label a key is drawn under, of how a subject is
    /// written into the message or of the draw moves every number shown. These literals are a
    /// promise from the first release that ships them: a change of any of them is a change of what
    /// every device is shown, and is made on purpose or not at all.
    #[test]
    fn the_numbers_of_one_fixed_secret_subject_and_moment_never_change() {
        let secret: [u8; KEY_BYTES] = (0..32)
            .collect::<Vec<u8>>()
            .try_into()
            .expect("thirty-two bytes");
        let session_id = SessionId::new(Uuid::from_bytes([
            0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd,
            0xee, 0xff,
        ]));
        let subject = Subject::session(session_id);
        assert_eq!(
            subject,
            Subject::new("session", b"00112233-4455-6677-8899-aabbccddeeff".to_vec()),
            "a session is written as its hyphenated text"
        );
        let key = NumberingKey::derive(&secret, &subject, 1_700_000_000_000);
        assert_eq!(
            hex::encode(key.expose()),
            "f8bb0b9e26505908a289491cc5ce7ddfb84933c3a7c9bef57317147371fb7415"
        );
        let offsets = [
            (Domain::Output, 1_225_248_918_091_831_871),
            (Domain::Node, 1_647_719_037_390_055_587),
            (Domain::ResourceSequence, 1_805_323_038_277_448_299),
            (Domain::Attachment, 1_535_730_042_013_527_237),
            (Domain::Generation, 1_921_871_832_211_242_148),
            (Domain::Snapshot, 1_461_880_284_863_741_837),
            (Domain::ProjectionGeneration, 1_392_124_132_412_527_009),
            (Domain::Capability, 2_015_486_269_977_079_979),
            (Domain::Binding, 1_181_076_164_114_362_671),
            (Domain::Revision, 2_055_556_607_570_229_908),
            (Domain::TurnVersion, 1_299_212_178_950_415_162),
            (Domain::Geometry, 1_349_748_341_919_740_951),
            (Domain::InputLease, 2_272_924_190_239_872_255),
            (Domain::VisitCursor, 1_582_033_944_860_824_186),
            (Domain::ChangeSetVersion, 1_652_460_943_515_447_413),
        ];
        assert_eq!(
            offsets
                .iter()
                .map(|(domain, _)| *domain)
                .collect::<Vec<_>>(),
            Domain::ALL,
            "every domain has its offset here, in order"
        );
        for (domain, expected) in offsets {
            assert_eq!(offset(&key, domain), expected, "{domain:?}");
        }
        let item = Subject::new("item", b"item-7".to_vec());
        assert_eq!(
            token(&key, Domain::Revision, &item, 41),
            1_925_312_827_629_607_433
        );
    }

    /// KR-REQ-10.49: every offset is in the range no sequence's position reaches, for every domain.
    #[test]
    fn every_offset_is_in_the_range_no_position_reaches() {
        for seed in 0..64 {
            let key = key_of(seed);
            for domain in Domain::ALL {
                let drawn = offset(&key, domain);
                assert!(RANGE.contains(&drawn), "{domain:?}: {drawn}");
            }
        }
    }

    /// KR-REQ-10.49: an offset is the same whenever it is asked for under one key, another under
    /// another key, and unrelated between two domains of one key.
    #[test]
    fn an_offset_is_fixed_by_the_key_and_the_domain() {
        let key = key_of(1);
        for domain in Domain::ALL {
            assert_eq!(offset(&key, domain), offset(&key, domain), "{domain:?}");
            assert_ne!(
                offset(&key, domain),
                offset(&key_of(2), domain),
                "{domain:?} under another key"
            );
        }
        let drawn: BTreeSet<u64> = Domain::ALL
            .iter()
            .map(|domain| offset(&key, *domain))
            .collect();
        assert_eq!(
            drawn.len(),
            Domain::ALL.len(),
            "two domains share an offset"
        );
    }

    /// KR-REQ-10.49: subtracting two shown numbers of two domains gives nothing. A constant
    /// added to one domain's offset would leave the difference the same under every key; here it
    /// changes with each.
    #[test]
    fn the_difference_of_two_domains_offsets_changes_with_the_key() {
        let mut differences = BTreeSet::new();
        for seed in 0..64 {
            let key = key_of(seed);
            differences
                .insert(offset(&key, Domain::Output).wrapping_sub(offset(&key, Domain::Node)));
        }
        assert!(
            differences.len() > 60,
            "{} distinct differences over 64 keys",
            differences.len()
        );
    }

    /// KR-REQ-10.49: a token is always in the range no sequence's position reaches.
    #[test]
    fn every_token_is_in_the_range_no_position_reaches() {
        let subject = session(3);
        for seed in 0..32 {
            let key = key_of(seed);
            for domain in Domain::ALL {
                for value in [0, 1, 7, u64::MAX] {
                    let drawn = token(&key, domain, &subject, value);
                    assert!(RANGE.contains(&drawn), "{domain:?} {value}: {drawn}");
                }
            }
        }
    }

    /// KR-REQ-10.49: a token is the same for equal inputs and another for a changed key, value,
    /// domain or subject, and nothing a device can read of two tokens but whether they are equal
    /// tells it which value is the larger.
    #[test]
    fn a_token_is_fixed_by_the_key_the_domain_the_subject_and_the_value() {
        let key = key_of(1);
        let subject = session(3);
        let token_of = token(&key, Domain::Revision, &subject, 41);
        assert_eq!(token_of, token(&key, Domain::Revision, &subject, 41));
        for (what, other) in [
            (
                "another key",
                token(&key_of(2), Domain::Revision, &subject, 41),
            ),
            ("another value", token(&key, Domain::Revision, &subject, 42)),
            (
                "another domain",
                token(&key, Domain::TurnVersion, &subject, 41),
            ),
            (
                "another subject",
                token(&key, Domain::Revision, &session(4), 41),
            ),
            (
                "another kind of subject with the same bytes",
                token(
                    &key,
                    Domain::Revision,
                    &Subject::new("item", session(3).bytes),
                    41,
                ),
            ),
        ] {
            assert_ne!(token_of, other, "{what}");
        }
        let values: BTreeSet<u64> = (0..1_000)
            .map(|value| token(&key, Domain::Revision, &subject, value))
            .collect();
        assert_eq!(values.len(), 1_000, "two values share a token");
        let in_order = (0..1_000)
            .map(|value| token(&key, Domain::Revision, &subject, value))
            .collect::<Vec<_>>();
        assert!(
            in_order.windows(2).any(|pair| pair[0] > pair[1]),
            "the tokens of 1,000 consecutive values only rise"
        );
    }

    /// The ways a byte string is printed, and the start of it that a short print gives.
    fn printed_forms(bytes: &[u8; KEY_BYTES]) -> Vec<(&'static str, String)> {
        let url_safe = format!("{:?}", Mac256::from_bytes(*bytes))
            .trim_start_matches("Mac256(")
            .trim_end_matches(')')
            .to_owned();
        let standard = format!("{}=", url_safe.replace('-', "+").replace('_', "/"));
        assert_ne!(
            url_safe, standard,
            "these bytes print the same in both alphabets, so the second form would test nothing"
        );
        vec![
            ("hexadecimal", hex::encode(bytes)),
            ("upper-case hexadecimal", hex::encode_upper(bytes)),
            ("base64url", url_safe),
            ("standard base64", standard),
            ("a list", format!("{bytes:?}").replace(['[', ']'], "")),
            (
                "a hexadecimal list",
                format!("{bytes:x?}").replace(['[', ']'], ""),
            ),
            ("a four-byte hexadecimal prefix", hex::encode(&bytes[..4])),
        ]
    }

    /// KR-REQ-10.49: no debug form along the key's path prints the key's bytes, in any of the ways a
    /// byte string is printed: the key, a value that holds it, and the secret the derivation draws.
    #[test]
    fn no_debug_form_along_the_key_path_prints_key_bytes() {
        let key = key_of(3);
        let derived = hmac_sha256_secret(&[3; KEY_BYTES], b"message");
        let mut needles = printed_forms(key.expose());
        needles.extend(printed_forms(derived.expose()));
        for (what, shown) in [
            ("the key", format!("{key:?}")),
            ("the key, pretty", format!("{key:#?}")),
            ("an optional key", format!("{:?}", Some(key_of(3)))),
            ("a key in a list", format!("{:#?}", vec![key_of(3)])),
            ("the derived secret", format!("{derived:?}")),
        ] {
            for (form, needle) in &needles {
                assert!(
                    !shown.contains(needle.as_str()),
                    "{what} prints its bytes as {form}: {shown}"
                );
            }
        }
    }

    /// A token for one device is the same on every connection it makes: it is drawn from the key
    /// and the value alone, and nothing of a connection is an input. Two derivations that share
    /// nothing but the secret, the subject, the moment, the domain and the value give one token.
    #[test]
    fn a_token_is_the_same_whatever_connection_asks_for_it() {
        let secret = [9; KEY_BYTES];
        let first = token(
            &NumberingKey::derive(&secret, &session(1), 5_000),
            Domain::Revision,
            &session(3),
            41,
        );
        let second = std::thread::spawn(move || {
            let key = NumberingKey::derive(&secret, &session(1), 5_000);
            token(&key, Domain::Revision, &session(3), 41)
        })
        .join()
        .expect("the derivation");
        assert_eq!(first, second);
    }
}
