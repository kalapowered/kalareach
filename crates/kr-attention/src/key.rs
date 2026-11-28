//! Deriving an item's key from the subject the condition is about.
//!
//! A key has to be five things at once: derived, so rebuilding the inbox from the retained events
//! produces the keys it had before; bounded, because it travels on the wire and a client
//! acknowledges and continues a page by it; total, because a subject is sometimes a command line
//! or the body of a notification an application wrote, and neither is bounded or well behaved;
//! free of the session's own text, because a key reaches every caller that may read the inbox and
//! a caller the host cannot narrow retained content to is served the record without that text; and
//! **not answerable**, because a digest anybody can compute is one a reader can try candidate
//! texts against until one of them matches.
//!
//! An identifier minted when an item is raised would satisfy the last four and fail the first: a
//! replay would give the same condition a new key, and section 24's idempotent reconstruction
//! would produce a second inbox. A plain digest satisfies the first four and fails the last: there
//! are not many things a notification says, and trying them is cheap.
//!
//! So a key carries a digest of the subject under a secret of the store's own. It is deterministic
//! inside that store, so a replay lands on the same item; it is the same length whatever it
//! covers, so the key is bounded; it is over the whole subject, so two subjects never share one;
//! it carries none of what it was taken over; and without the secret it cannot be checked against
//! a guess.

use core::fmt::Write;

use kr_crypto::kdf::{hmac_sha256, hmac_sha256_secret};
use kr_crypto::numbering::{self, NumberingKey, Subject};
use kr_crypto::secret::Secret;
use kr_protocol::attention::{AttentionKey, AttentionRule};
use kr_protocol::numbering::Domain;

use crate::error::Result;

/// The character every derived subject starts with.
///
/// It is what makes a key legible as a derivation rather than as something a session wrote.
pub const DERIVED_MARKER: char = '~';

/// How many hexadecimal characters of the digest a derived subject carries.
///
/// Thirty-two is 128 bits. Two subjects of one rule would have to collide in all of them to be
/// confused for each other, which is not a thing a session produces by accident or an application
/// produces on purpose.
pub const DIGEST_CHARS: usize = 32;

/// How many bytes the secret a store derives its keys under is.
pub const SECRET_BYTES: usize = 32;

/// The secret one store derives its keys under.
///
/// It is random, it is written down with the rest of the state, and it never leaves the host: a
/// key is only useful for naming an item, and a reader who cannot compute one cannot ask whether a
/// guess produced it. Two stores therefore give the same subject different keys, which is exactly
/// what stops a key being a name anybody can work out.
///
/// It cannot be copied, is wiped when it is dropped and prints nothing, and what draws a number
/// from it ([`KeySecret::offset`], [`KeySecret::token`]) borrows it. It can be cloned, and a clone
/// is wiped when it is dropped like the original: the host clones it where it clones the engine to
/// try a change on, where it snapshots the engine into the state it writes down, and where it
/// clones that written state. The numbering path clones nothing.
///
/// What outlives it: the row the store wrote, the buffer the database driver read that row
/// through, and the array [`KeySecret::from_bytes`] was given are outside this type and are not
/// wiped by it.
#[derive(Clone)]
pub struct KeySecret(Secret<SECRET_BYTES>);

impl PartialEq for KeySecret {
    fn eq(&self, other: &Self) -> bool {
        self.0.constant_time_eq(&other.0)
    }
}

impl Eq for KeySecret {}

impl core::fmt::Debug for KeySecret {
    /// Prints that there is one, and never what it is.
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str("KeySecret(..)")
    }
}

impl KeySecret {
    /// Returns a new secret, all 256 bits of it drawn from the cryptography crate's random source.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::KeySecretUnavailable`] when the random source is unavailable.
    pub fn fresh() -> Result<Self> {
        Ok(Self(Secret::random()?))
    }

    /// Returns the secret a store read back.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; SECRET_BYTES]) -> Self {
        Self(Secret::from_bytes(bytes))
    }

    /// Returns the bytes a store writes down.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; SECRET_BYTES] {
        self.0.expose()
    }

    /// Returns the key for one rule and one subject.
    ///
    /// # Panics
    ///
    /// Never. Every subject this produces is inside the key's own bound and free of control
    /// characters, which is the whole of what [`AttentionKey::of`] refuses.
    #[must_use]
    pub fn attention_key(&self, rule: AttentionRule, subject: &str) -> AttentionKey {
        AttentionKey::of(rule, &self.keyable(subject))
            .expect("a derived subject is always well formed")
    }

    /// Returns a record owner's fingerprint of one subject under this secret.
    ///
    /// A session digests what a notice says under a secret of its own and hands the store the
    /// digest whether or not the text travels with it, so the item's identity does not change
    /// with whether its text was served. The whole keyed digest is the fingerprint.
    ///
    /// The digest is also used as a key: the controller hands it to a worker, which keys its own
    /// hash with it. It is computed in the wiped form, so its allocation is wiped where it stands;
    /// the copies made after it are not: `Fingerprint::from_bytes` and the controller's by-value
    /// hand-over to the worker, the array that the controller's link task keeps for as long as the
    /// link lasts, and the buffers that hold the encoded request frame on the controller's side
    /// and on the worker's.
    #[must_use]
    pub fn fingerprint(&self, subject: &str) -> crate::event::Fingerprint {
        let digest = hmac_sha256_secret(self.0.expose(), subject.as_bytes());
        crate::event::Fingerprint::from_bytes(*digest.expose())
    }

    /// Returns the key the numbers of `subject` are drawn under for readers whose history reaches
    /// back to `moment` (milliseconds), the form a worker is handed.
    #[must_use]
    pub fn numbering_key(&self, subject: &Subject, moment: u64) -> NumberingKey {
        NumberingKey::derive(self.0.expose(), subject, moment)
    }

    /// Returns the offset a sequence of `domain` that belongs to `subject` is numbered by for
    /// readers whose history reaches back to `bound`: the key's form, drawn from the key of
    /// `subject` and `bound`.
    #[must_use]
    pub fn offset(&self, domain: Domain, subject: &Subject, bound: u64) -> u64 {
        numbering::offset(&self.numbering_key(subject, bound), domain)
    }

    /// Returns the token that stands for `value` of `subject` in `domain` for readers whose
    /// history reaches back to `bound`: the key's form, drawn from the key of `subject` and
    /// `bound`.
    #[must_use]
    pub fn token(&self, domain: Domain, subject: &Subject, value: u64, bound: u64) -> u64 {
        numbering::token(&self.numbering_key(subject, bound), domain, subject, value)
    }

    /// Returns the token a reader whose history reaches back to `bound` (milliseconds) is shown for
    /// `revision` of the item `key` names: the key's form of [`Domain::Revision`], drawn from the
    /// item's key and the bound, so it is the same on every read and changes with the revision. It
    /// depends on those three and on nothing of the device that holds it. Its 60 variable bits make
    /// two tokens of different items, revisions or bounds equal with a chance of about 2 to the
    /// power of minus 60 for a pair, and a bound that returns to an earlier value shows the earlier
    /// tokens again.
    #[must_use]
    pub fn item_token(&self, key: &AttentionKey, revision: u64, bound: u64) -> u64 {
        self.token(
            Domain::Revision,
            &Subject::new("item", key.as_str().as_bytes()),
            revision,
            bound,
        )
    }

    /// Returns the offset the versions of one change set are shown by to a reader whose history
    /// reaches back to `bound` (milliseconds): the key's form of [`Domain::ChangeSetVersion`],
    /// drawn from the change set and the bound, so every session's subject of the change set and
    /// every method that names one of its versions shows the same number for a version.
    #[must_use]
    pub fn change_set_offset(
        &self,
        change_set_id: kr_protocol::ids::ChangeSetId,
        bound: u64,
    ) -> u64 {
        self.offset(
            Domain::ChangeSetVersion,
            &Subject::new("change-set", change_set_id.to_string().into_bytes()),
            bound,
        )
    }

    /// Returns the token a reader whose history reaches back to `bound` is shown for `version` of
    /// the completed turn that `subject_key` names: the key's form of [`Domain::TurnVersion`], the
    /// same on every read, changing with the version, and saying nothing of the turn's other
    /// versions or of any other turn.
    #[must_use]
    pub fn turn_token(&self, subject_key: &str, version: u64, bound: u64) -> u64 {
        self.token(
            Domain::TurnVersion,
            &Subject::new("turn", subject_key.as_bytes()),
            version,
            bound,
        )
    }

    /// Returns the form of `subject` a key carries: a digest under this secret, and nothing else.
    #[must_use]
    pub fn keyable(&self, subject: &str) -> String {
        let digest = hmac_sha256(&self.0, subject.as_bytes());
        let mut derived = String::with_capacity(DIGEST_CHARS + 1);
        derived.push(DERIVED_MARKER);
        for byte in digest.as_bytes().iter().take(DIGEST_CHARS / 2) {
            write!(derived, "{byte:02x}").expect("writing to a string cannot fail");
        }
        derived
    }
}

#[cfg(test)]
mod tests {
    use kr_protocol::numbering::OFFSET_FLOOR;

    use super::*;

    /// What one fixed secret gives for one subject is these, in every release: the key a store
    /// names an item by and the fingerprint it records are both kept with the state, so a change of
    /// either is a change of what every stored item is called. The literals are the HMAC-SHA256 of
    /// the subject under the secret, computed apart from this crate.
    #[test]
    fn the_keyed_forms_of_one_fixed_secret_and_subject_never_change() {
        let bytes: [u8; SECRET_BYTES] = core::array::from_fn(|index| index as u8);
        let secret = KeySecret::from_bytes(bytes);
        assert_eq!(
            secret.keyable("the build finished"),
            "~4eface945ba2885b379176a66c71e830"
        );
        let fingerprint: String = secret
            .fingerprint("the build finished")
            .as_bytes()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        assert_eq!(
            fingerprint,
            "4eface945ba2885b379176a66c71e830c73a59bc750bb4f38f29465282daad59"
        );
        let empty: String = secret
            .fingerprint("")
            .as_bytes()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        assert_eq!(
            empty,
            "d38b42096d80f45f826b44a9d5607de72496a415d3f4a1a8c88e3bb9da8dc1cb"
        );
    }

    /// KR-REQ-10.49: the store's secret cannot be copied and is wiped when it is dropped. A `Copy`
    /// secret leaves a duplicate behind on every move and a duplicate cannot be wiped, so the type
    /// that holds it has to have a destructor, and a type with a destructor cannot be `Copy`.
    #[test]
    fn the_store_secret_cannot_be_copied() {
        assert!(
            core::mem::needs_drop::<KeySecret>(),
            "a secret that is wiped when it is dropped has a destructor"
        );
        let secret = KeySecret::from_bytes([7; SECRET_BYTES]);
        let clone = secret.clone();
        assert_eq!(clone, secret, "a clone holds the same secret");
        assert_ne!(
            clone,
            KeySecret::from_bytes([0xff; SECRET_BYTES]),
            "another secret is another secret"
        );
    }

    /// A new secret is 256 bits from the random source: over 64 draws every bit of it is set in
    /// some and clear in others. A secret built from two version-four identifiers fixes twelve of
    /// its bits, the identifiers' version and variant, and fails here; a fair source leaves a bit
    /// fixed in 64 draws with a chance of 2^-63.
    #[test]
    fn a_new_secret_takes_all_256_bits_from_the_random_source() {
        let mut ever_set = [0u8; SECRET_BYTES];
        let mut ever_clear = [0xffu8; SECRET_BYTES];
        for _ in 0..64 {
            let secret = KeySecret::fresh().expect("a secret");
            for (index, byte) in secret.as_bytes().iter().enumerate() {
                ever_set[index] |= byte;
                ever_clear[index] &= byte;
            }
        }
        assert_eq!(ever_set, [0xff; SECRET_BYTES], "a bit that was never set");
        assert_eq!(ever_clear, [0; SECRET_BYTES], "a bit that was never clear");
    }

    #[test]
    fn a_key_carries_a_digest_rather_than_the_subject() {
        let secret = KeySecret::fresh().expect("a secret");
        for subject in [
            "req-1",
            "git push --force origin main",
            "the build finished",
            "",
            "one\nline",
            "a\u{0}b",
            &"s".repeat(400),
        ] {
            let derived = secret.keyable(subject);
            assert!(
                derived.starts_with(DERIVED_MARKER),
                "{subject:?} is derived"
            );
            assert_eq!(derived.len(), DIGEST_CHARS + 1);
            assert_eq!(
                derived,
                secret.keyable(subject),
                "the derivation is deterministic inside one store"
            );
            let key = secret.attention_key(AttentionRule::CommandFailed, subject);
            assert!(key.as_str().len() <= kr_protocol::attention::MAX_ATTENTION_KEY_LEN);
            if !subject.is_empty() {
                assert!(
                    !key.as_str().contains(subject),
                    "{subject:?} does not travel inside its own key"
                );
            }
        }
    }

    #[test]
    fn a_reader_without_the_secret_cannot_answer_the_key_from_a_guess() {
        // The whole of the attack this closes: there are not many things a notification says, so a
        // reader served the record without its text tries the candidates. Under a secret it does
        // not hold, none of them produces the key it was given.
        let host = KeySecret::fresh().expect("a secret");
        let guesser = KeySecret::fresh().expect("a secret");
        let subject = "s-1|deployment succeeded";
        let served = host.attention_key(AttentionRule::ApplicationNotice, subject);
        for guess in ["s-1|deployment succeeded", "s-1|deployment failed"] {
            assert_ne!(
                guesser.attention_key(AttentionRule::ApplicationNotice, guess),
                served,
                "a guess checked without the store's own secret answers nothing"
            );
        }
        assert_eq!(
            host.attention_key(AttentionRule::ApplicationNotice, subject),
            served,
            "and the host itself still lands on the same item"
        );
    }

    #[test]
    fn two_subjects_that_differ_get_two_keys() {
        let secret = KeySecret::fresh().expect("a secret");
        let left = secret.attention_key(
            AttentionRule::CommandFailed,
            &format!("a{}", "x".repeat(400)),
        );
        let right = secret.attention_key(
            AttentionRule::CommandFailed,
            &format!("b{}", "x".repeat(400)),
        );
        assert_ne!(left, right);
    }

    #[test]
    fn one_subject_under_two_rules_gets_two_keys() {
        let secret = KeySecret::fresh().expect("a secret");
        let approval = secret.attention_key(AttentionRule::PendingApproval, "req-1");
        let input = secret.attention_key(AttentionRule::PendingInput, "req-1");
        assert_ne!(approval, input);
        assert!(
            approval
                .as_str()
                .starts_with("attention.pending_approval|~")
        );
    }

    /// KR-REQ-10.49: the offset a reader's cursors are numbered by is the same whenever it is asked
    /// for under one secret, one session and one moment, another for any other, and always in the
    /// range no log's cursor reaches.
    #[test]
    fn a_cursor_offset_is_fixed_by_the_secret_the_session_and_the_moment() {
        let secret = KeySecret::from_bytes([7; SECRET_BYTES]);
        let offset = secret.offset(Domain::VisitCursor, &session(1), 5_000);
        assert_eq!(
            offset,
            secret.offset(Domain::VisitCursor, &session(1), 5_000)
        );
        assert!((OFFSET_FLOOR..2 * OFFSET_FLOOR).contains(&offset));
        assert_ne!(
            offset,
            secret.offset(Domain::VisitCursor, &session(1), 5_001),
            "another moment"
        );
        assert_ne!(
            offset,
            secret.offset(Domain::VisitCursor, &session(2), 5_000),
            "another session"
        );
        assert_ne!(
            offset,
            KeySecret::from_bytes([8; SECRET_BYTES]).offset(
                Domain::VisitCursor,
                &session(1),
                5_000
            ),
            "another store"
        );
    }

    fn session_id(byte: u8) -> kr_protocol::ids::SessionId {
        kr_protocol::ids::SessionId::new(kr_protocol::scalars::Uuid::from_bytes([byte; 16]))
    }

    fn session(byte: u8) -> Subject {
        Subject::session(session_id(byte))
    }

    /// KR-REQ-10.49: the offset a change set's versions are shown by is the same whenever it is asked
    /// for under one secret, in the range no version number reaches, and differs with the change
    /// set, the bound and the secret, so a number from one is no number of another.
    #[test]
    fn the_offset_of_a_change_sets_versions_is_fixed_by_the_change_set_the_bound_and_the_secret() {
        let secret = KeySecret::from_bytes([7; SECRET_BYTES]);
        let change_set = |byte: u8| {
            kr_protocol::ids::ChangeSetId::new(kr_protocol::scalars::Uuid::from_bytes([byte; 16]))
        };
        let offset = secret.change_set_offset(change_set(1), 5_000);
        assert_eq!(offset, secret.change_set_offset(change_set(1), 5_000));
        assert!((1 << 60..1 << 61).contains(&offset), "{offset}");
        assert_ne!(offset, secret.change_set_offset(change_set(2), 5_000));
        assert_ne!(offset, secret.change_set_offset(change_set(1), 5_001));
        assert_ne!(
            offset,
            KeySecret::from_bytes([8; SECRET_BYTES]).change_set_offset(change_set(1), 5_000)
        );
    }

    /// KR-REQ-10.49: the token a completed turn's version is shown as is the same whenever it is
    /// asked for, and differs with the version, the turn and the bound.
    #[test]
    fn the_token_of_a_turns_version_is_fixed_by_the_turn_the_version_and_the_bound() {
        let secret = KeySecret::from_bytes([7; SECRET_BYTES]);
        let token = secret.turn_token("turn|a|b", 41, 5_000);
        assert_eq!(token, secret.turn_token("turn|a|b", 41, 5_000));
        assert_ne!(token, secret.turn_token("turn|a|b", 42, 5_000));
        assert_ne!(token, secret.turn_token("turn|a|c", 41, 5_000));
        assert_ne!(token, secret.turn_token("turn|a|b", 41, 5_001));
    }

    /// KR-REQ-10.49: the offset of a change set and the token of a turn's version have fixed values
    /// under a known secret. The form of the subject each is drawn from moves every number a device
    /// is shown, and a number a device holds would then name nothing.
    #[test]
    fn the_offset_of_a_change_set_and_the_token_of_a_turn_are_pinned_under_a_known_secret() {
        let secret = KeySecret::from_bytes([7; SECRET_BYTES]);
        let change_set =
            kr_protocol::ids::ChangeSetId::new(kr_protocol::scalars::Uuid::from_bytes([1; 16]));
        assert_eq!(
            secret.change_set_offset(change_set, 5_000),
            1_346_602_187_949_280_368
        );
        assert_eq!(
            secret.turn_token("turn|a|b", 41, 5_000),
            1_189_409_670_267_365_497
        );
    }

    /// KR-REQ-10.49: the offset of a domain is the same whenever it is asked for under one secret,
    /// one subject and one bound, another for any other, and always in the range no sequence's
    /// position reaches.
    #[test]
    fn an_offset_is_fixed_by_the_secret_the_domain_the_subject_and_the_bound() {
        let secret = KeySecret::from_bytes([7; SECRET_BYTES]);
        let offset = secret.offset(Domain::Output, &session(1), 5_000);
        assert_eq!(offset, secret.offset(Domain::Output, &session(1), 5_000));
        assert!((OFFSET_FLOOR..2 * OFFSET_FLOOR).contains(&offset));
        for (what, other) in [
            (
                "another bound",
                secret.offset(Domain::Output, &session(1), 5_001),
            ),
            (
                "another subject",
                secret.offset(Domain::Output, &session(2), 5_000),
            ),
            (
                "another domain",
                secret.offset(Domain::Node, &session(1), 5_000),
            ),
            (
                "another store",
                KeySecret::from_bytes([8; SECRET_BYTES]).offset(Domain::Output, &session(1), 5_000),
            ),
        ] {
            assert_ne!(offset, other, "{what}");
        }
    }

    /// A session and another kind of subject with the same bytes never give one offset or one
    /// token, so a domain whose subject is not a session cannot borrow a session's numbers.
    #[test]
    fn a_session_and_another_kind_of_subject_never_give_one_number() {
        let secret = KeySecret::from_bytes([7; SECRET_BYTES]);
        let session = session(1);
        let item = Subject::new("item", session_id(1).to_string().into_bytes());
        assert_ne!(
            secret.offset(Domain::Revision, &session, 5_000),
            secret.offset(Domain::Revision, &item, 5_000)
        );
        assert_ne!(
            secret.token(Domain::Revision, &session, 3, 5_000),
            secret.token(Domain::Revision, &item, 3, 5_000)
        );
    }

    /// KR-REQ-10.49: a token is the same whenever it is asked for under one secret, one domain, one
    /// subject, one value and one bound, another for any other, and always in the range no
    /// sequence's position reaches.
    #[test]
    fn a_token_is_fixed_by_the_secret_the_domain_the_subject_the_value_and_the_bound() {
        let secret = KeySecret::from_bytes([7; SECRET_BYTES]);
        let token = secret.token(Domain::Revision, &session(1), 41, 5_000);
        assert_eq!(
            token,
            secret.token(Domain::Revision, &session(1), 41, 5_000)
        );
        assert!((OFFSET_FLOOR..2 * OFFSET_FLOOR).contains(&token));
        for (what, other) in [
            (
                "another bound",
                secret.token(Domain::Revision, &session(1), 41, 5_001),
            ),
            (
                "another value",
                secret.token(Domain::Revision, &session(1), 42, 5_000),
            ),
            (
                "another subject",
                secret.token(Domain::Revision, &session(2), 41, 5_000),
            ),
            (
                "another domain",
                secret.token(Domain::TurnVersion, &session(1), 41, 5_000),
            ),
            (
                "another store",
                KeySecret::from_bytes([8; SECRET_BYTES]).token(
                    Domain::Revision,
                    &session(1),
                    41,
                    5_000,
                ),
            ),
        ] {
            assert_ne!(token, other, "{what}");
        }
    }

    /// The secret's forms are the key's forms taken on the key of the subject and the bound, so a
    /// worker handed that key numbers as the host does.
    #[test]
    fn the_secret_forms_are_the_key_forms_on_the_key_of_the_subject_and_the_bound() {
        let secret = KeySecret::from_bytes([7; SECRET_BYTES]);
        let key = secret.numbering_key(&session(1), 5_000);
        assert_eq!(
            secret.offset(Domain::Output, &session(1), 5_000),
            numbering::offset(&key, Domain::Output)
        );
        assert_eq!(
            secret.token(Domain::Revision, &session(1), 41, 5_000),
            numbering::token(&key, Domain::Revision, &session(1), 41)
        );
    }

    /// KR-REQ-10.49: the store's secret prints nothing, alone or inside a value that holds it.
    #[test]
    fn a_secret_never_prints_itself() {
        let bytes: [u8; SECRET_BYTES] = core::array::from_fn(|index| index as u8);
        let secret = KeySecret::from_bytes(bytes);
        assert_eq!(format!("{secret:?}"), "KeySecret(..)");
        assert_eq!(format!("{secret:#?}"), "KeySecret(..)");
        assert_eq!(format!("{:?}", Some(secret.clone())), "Some(KeySecret(..))");
        assert_eq!(format!("{:?}", vec![secret]), "[KeySecret(..)]");
    }
}
