//! Ed25519 authorisation signatures.
//!
//! Section 23 requires every signature to cover the exact validated encoding under a stated domain
//! and purpose, and forbids signing only parameters or a diagnostic JSON rendering. The functions
//! below take a domain and the elements it separates, build
//! `CBOR([domain, element, ...])` through `kr-cbor`, and sign those bytes. The one other shape is
//! `CBOR({domain: value})`, which the managed service signs for its service description and its
//! release matrix, a service that a person runs can sign for its own description, and
//! [`SigningTranscript::keyed`] builds. There is no way to sign a bare message with this module,
//! because there is no correct use for one.

use kr_cbor::{CanonicalMap, CanonicalValue, signing_value};
use kr_protocol::scalars::{AuthorisationKey, Digest256, Signature64};
use serde::Serialize;

use crate::error::{CryptoError, Result};
use crate::keys::AuthorisationKeyPair;
use crate::sodium;

/// Bytes that are known to be a domain-separated canonical transcript.
///
/// There is no way to sign anything else with this module. A `&[u8]` would let a caller sign a
/// fragment of a message or a diagnostic rendering, which section 23 forbids; a value of this type
/// is either built from a domain and its elements or checked against the domain it claims.
#[derive(Clone, PartialEq, Eq)]
pub struct SigningTranscript {
    /// The domain the array starts with, or the one key of the map, which every constructor is given.
    domain: String,
    /// `CBOR([domain, element, ...])`, or `CBOR({domain: value})` for a keyed transcript, exactly as
    /// it is signed.
    bytes: Vec<u8>,
}

/// A transcript is shown as its domain and how many bytes it holds.
///
/// What is signed is not secret, but it is whatever the elements carry, and a rendering is not
/// the place to decide what that may be. The domain says which kind of transcript it is, and the
/// length is enough to tell two of a kind apart in a diagnostic.
impl std::fmt::Debug for SigningTranscript {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SigningTranscript")
            .field("domain", &self.domain)
            .field("bytes", &self.bytes.len())
            .finish()
    }
}

impl SigningTranscript {
    /// Builds `CBOR([domain, element, ...])`.
    #[must_use]
    pub fn from_elements(domain: &str, elements: Vec<CanonicalValue>) -> Self {
        Self {
            domain: domain.to_owned(),
            bytes: kr_cbor::encode(&signing_value(domain, elements)),
        }
    }

    /// Builds `CBOR([domain, value])` from one serialisable wire object.
    ///
    /// # Errors
    ///
    /// Returns a CBOR error when the value is outside KR-CBOR-1.
    pub fn from_object<T: Serialize>(domain: &str, value: &T) -> Result<Self> {
        Ok(Self::from_elements(
            domain,
            vec![kr_cbor::to_canonical_value(value)?],
        ))
    }

    /// Builds `CBOR({domain: value})` from one serialisable object: the domain is the map's one
    /// key, not the first element of an array.
    ///
    /// The managed service names its domain this way when it signs its service description and its
    /// release matrix, and a service that a person runs does the same for its own description. A
    /// client checks those signatures here, in the one module that signs and verifies, so no caller
    /// builds those bytes by hand. It is still a transcript of a stated domain over an exact
    /// canonical encoding: there is no way to reach a signature over a bare message through it.
    ///
    /// # Errors
    ///
    /// Returns a CBOR error when the value is outside KR-CBOR-1.
    pub fn keyed<T: Serialize>(domain: &str, value: &T) -> Result<Self> {
        let mut map = CanonicalMap::new();
        map.insert(domain.to_owned(), kr_cbor::to_canonical_value(value)?)?;
        Ok(Self {
            domain: domain.to_owned(),
            bytes: kr_cbor::encode(&CanonicalValue::Map(map)),
        })
    }

    /// Accepts bytes another module has already built, after checking that they are a canonical
    /// array whose first element is `domain`.
    ///
    /// The three transcripts the specification writes as arrays, rather than as objects, are built
    /// elsewhere: the pairing context, the direct transcript and the connection transcript. This is
    /// how they reach a signature without a bare-bytes entry point existing.
    ///
    /// # Errors
    ///
    /// Returns [`CryptoError::BindingMismatch`] when the bytes are not a domain-separated array,
    /// or when its domain is not `domain`.
    pub fn from_canonical_bytes(domain: &str, bytes: Vec<u8>) -> Result<Self> {
        let value = kr_cbor::decode(&bytes, &kr_cbor::Limits::DEFAULT)?;
        let CanonicalValue::Array(items) = &value else {
            return Err(CryptoError::BindingMismatch {
                what: "a signing transcript, which is a domain-separated array",
            });
        };
        if items.first().and_then(CanonicalValue::as_text) != Some(domain) {
            return Err(CryptoError::BindingMismatch {
                what: "the domain of a signing transcript",
            });
        }
        Ok(Self {
            domain: domain.to_owned(),
            bytes,
        })
    }

    /// Returns the exact bytes that are signed.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Returns the SHA-256 of those bytes.
    #[must_use]
    pub fn digest(&self) -> Digest256 {
        Digest256::from_bytes(kr_cbor::sha256(&self.bytes))
    }
}

/// Signs a transcript with a device's authorisation key.
///
/// # Errors
///
/// Returns an error when libsodium is unavailable or reports a failure.
pub fn sign(key: &AuthorisationKeyPair, transcript: &SigningTranscript) -> Result<Signature64> {
    let signature = sodium::sign_detached(transcript.as_bytes(), key.expanded().expose())?;
    Ok(Signature64::from_bytes(signature))
}

/// Verifies a signature over a transcript.
///
/// # Errors
///
/// Returns [`CryptoError::Authentication`] when the signature does not verify.
pub fn verify(
    public: &AuthorisationKey,
    transcript: &SigningTranscript,
    signature: &Signature64,
) -> Result<()> {
    sodium::sign_verify_detached(
        signature.as_bytes(),
        transcript.as_bytes(),
        public.as_bytes(),
    )
}

/// Signs `CBOR([domain, element, ...])` with a device's authorisation key.
///
/// # Errors
///
/// Returns an error when libsodium is unavailable or reports a failure.
pub fn sign_elements(
    key: &AuthorisationKeyPair,
    domain: &str,
    elements: Vec<CanonicalValue>,
) -> Result<Signature64> {
    sign(key, &SigningTranscript::from_elements(domain, elements))
}

/// Verifies a signature over `CBOR([domain, element, ...])`.
///
/// # Errors
///
/// Returns [`CryptoError::Authentication`] when the signature does not verify.
pub fn verify_elements(
    public: &AuthorisationKey,
    domain: &str,
    elements: Vec<CanonicalValue>,
    signature: &Signature64,
) -> Result<()> {
    verify(
        public,
        &SigningTranscript::from_elements(domain, elements),
        signature,
    )
}

/// Signs `CBOR([domain, value])` where `value` is one serialisable wire object.
///
/// # Errors
///
/// Returns an encoding error when the value is outside KR-CBOR-1, and a library error when
/// libsodium fails.
pub fn sign_object<T: Serialize>(
    key: &AuthorisationKeyPair,
    domain: &str,
    value: &T,
) -> Result<Signature64> {
    sign(key, &SigningTranscript::from_object(domain, value)?)
}

/// Verifies a signature over `CBOR([domain, value])`.
///
/// # Errors
///
/// Returns an encoding error when the value is outside KR-CBOR-1, and
/// [`CryptoError::Authentication`] when the signature does not verify.
pub fn verify_object<T: Serialize>(
    public: &AuthorisationKey,
    domain: &str,
    value: &T,
    signature: &Signature64,
) -> Result<()> {
    verify(
        public,
        &SigningTranscript::from_object(domain, value)?,
        signature,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::CryptoError;

    /// KR-REQ-23.06: a signature verifies only under the domain it was made in.
    #[test]
    fn a_signature_verifies_under_its_own_domain_only() {
        let key = AuthorisationKeyPair::generate().expect("a keypair");
        let elements = || vec![CanonicalValue::text("payload")];
        let signature = sign_elements(&key, "kr-test/1", elements()).expect("a signature");
        assert!(verify_elements(key.public(), "kr-test/1", elements(), &signature).is_ok());
        assert!(matches!(
            verify_elements(key.public(), "kr-test/2", elements(), &signature),
            Err(CryptoError::Authentication { .. })
        ));
    }

    #[test]
    fn another_key_does_not_verify() {
        let key = AuthorisationKeyPair::generate().expect("a keypair");
        let other = AuthorisationKeyPair::generate().expect("a keypair");
        let signature =
            sign_elements(&key, "kr-test/1", vec![CanonicalValue::text("x")]).expect("a signature");
        assert!(
            verify_elements(
                other.public(),
                "kr-test/1",
                vec![CanonicalValue::text("x")],
                &signature
            )
            .is_err()
        );
    }

    /// KR-REQ-23.06: only the exact canonical encoding of a domain-separated array can be signed.
    #[test]
    fn a_transcript_is_checked_against_the_domain_it_claims() {
        let bytes = SigningTranscript::from_elements("kr-test/1", vec![CanonicalValue::text("x")])
            .as_bytes()
            .to_vec();
        assert!(SigningTranscript::from_canonical_bytes("kr-test/1", bytes.clone()).is_ok());
        assert!(matches!(
            SigningTranscript::from_canonical_bytes("kr-test/2", bytes.clone()),
            Err(CryptoError::BindingMismatch {
                what: "the domain of a signing transcript"
            })
        ));

        // The bytes have to be the canonical encoding itself: the same array written with a longer
        // head than necessary is refused, so nothing normalised or re-encoded is ever signed.
        let mut longer = vec![0x98, 0x02];
        longer.extend_from_slice(&bytes[1..]);
        assert!(SigningTranscript::from_canonical_bytes("kr-test/1", longer).is_err());

        // A map is not a domain-separated transcript, so it cannot be signed at all.
        let mut map = kr_cbor::CanonicalMap::new();
        map.insert("a".to_owned(), CanonicalValue::text("b"))
            .expect("a fresh key");
        assert!(matches!(
            SigningTranscript::from_canonical_bytes(
                "kr-test/1",
                kr_cbor::encode(&CanonicalValue::Map(map))
            ),
            Err(CryptoError::BindingMismatch {
                what: "a signing transcript, which is a domain-separated array"
            })
        ));
    }

    /// A transcript renders its domain and how many bytes it holds, and nothing else of them, in
    /// both forms and whichever constructor made it. What it holds is unchanged by that.
    #[test]
    fn a_transcript_renders_its_domain_and_its_length_only() {
        const MARKER: &str = "an element no rendering shows";
        let elements = || vec![CanonicalValue::text(MARKER)];
        let built = SigningTranscript::from_elements("kr-test/1", elements());
        let encoded = kr_cbor::encode(&signing_value("kr-test/1", elements()));
        assert_eq!(built.as_bytes(), encoded.as_slice());
        assert_eq!(
            built.digest(),
            Digest256::from_bytes(kr_cbor::sha256(&encoded))
        );

        let checked = SigningTranscript::from_canonical_bytes("kr-test/1", encoded.clone())
            .expect("a domain-separated array");
        let object = SigningTranscript::from_object("kr-test/1", &MARKER).expect("a transcript");
        let marker_as_numbers = MARKER
            .bytes()
            .map(|byte| byte.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        for transcript in [&built, &checked, &object] {
            let length = transcript.as_bytes().len();
            let plain = format!("{transcript:?}");
            let pretty = format!("{transcript:#?}");
            assert!(!plain.contains(&marker_as_numbers), "{plain}");
            assert_eq!(
                plain,
                format!("SigningTranscript {{ domain: \"kr-test/1\", bytes: {length} }}")
            );
            assert_eq!(
                pretty,
                format!(
                    "SigningTranscript {{\n    domain: \"kr-test/1\",\n    bytes: {length},\n}}"
                )
            );
        }
    }

    /// KR-REQ-23.06: a signature covers every element of what it signs.
    #[test]
    fn a_changed_element_does_not_verify() {
        let key = AuthorisationKeyPair::generate().expect("a keypair");
        let signature =
            sign_elements(&key, "kr-test/1", vec![CanonicalValue::text("x")]).expect("a signature");
        assert!(
            verify_elements(
                key.public(),
                "kr-test/1",
                vec![CanonicalValue::text("y")],
                &signature
            )
            .is_err()
        );
    }
}
