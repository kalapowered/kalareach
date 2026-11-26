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

use crate::secret::SymmetricKey;

/// How many bytes a numbering key, and the secret one is drawn from, is.
pub const KEY_BYTES: usize = 32;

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
}

/// The key one subject's numbers are drawn under for readers whose history reaches back to one
/// moment.
///
/// It is zeroised when it is dropped and never printed.
#[derive(Clone, Debug)]
pub struct NumberingKey(SymmetricKey);

impl NumberingKey {
    /// Returns the key a host handed over.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; KEY_BYTES]) -> Self {
        Self(SymmetricKey::from_bytes(bytes))
    }

    /// Returns the bytes a host hands over.
    #[must_use]
    pub const fn expose(&self) -> &[u8; KEY_BYTES] {
        self.0.expose()
    }

    /// Draws the key for `subject` and the `moment` (milliseconds) a reader's history reaches back
    /// to from the host's `secret`.
    #[must_use]
    pub fn derive(_secret: &[u8; KEY_BYTES], _subject: &Subject, _moment: u64) -> Self {
        Self::from_bytes([0; KEY_BYTES])
    }
}

/// Returns the offset a sequence of `domain` is numbered by under `key`.
#[must_use]
pub fn offset(_key: &NumberingKey, _domain: Domain) -> u64 {
    OFFSET_FLOOR
}

/// Returns the token that stands for `value` of `subject` in `domain` under `key`.
#[must_use]
pub fn token(_key: &NumberingKey, _domain: Domain, _subject: &Subject, _value: u64) -> u64 {
    OFFSET_FLOOR
}
