//! KalaReach cryptography.
//!
//! Nothing here implements a cipher, a hash, a signature scheme or a PAKE. Section 20 forbids it,
//! and this crate exists to make the maintained implementations safe and hard to misuse rather
//! than to replace them:
//!
//! | What | Where it comes from |
//! | --- | --- |
//! | `crypto_box_easy`, Ed25519, `secretstream`, the pairing AEAD, `crypto_kdf`, the HMAC-SHA256 tags that [`kdf`] computes, the CSPRNG | libsodium, through the pinned `libsodium-sys-stable` binding |
//! | HKDF-SHA256, the verification of an HMAC-SHA256 tag in [`kdf`], SHA-256, SHA-512 | the maintained RustCrypto crates |
//! | Canonical encoding and digests | `kr-cbor` |
//! | Wire shapes | `kr-protocol` |
//!
//! # What the wrapper adds
//!
//! * **One unsafe boundary.** The `sodium` module is the only one that calls the C library and the
//!   only one allowed to use `unsafe`. It is private, so the raw primitives are not part of this
//!   crate's interface: a caller cannot reach a nonce-accepting encryption function or a
//!   `secretstream` without the final-record rule. At initialisation it compares the lengths of the
//!   keys, seeds, nonces, MACs, signatures, `secretstream` headers and record overhead, the X25519
//!   shared secret and scalar and the `crypto_kdf` context with the linked library's own, and
//!   compares the two `secretstream` tag values, so a build whose libsodium reports a different
//!   value for any of them fails at the first call that needs the library.
//! * **Purpose separation.** [`keys`] gives the four device key purposes four types that cannot be
//!   converted into each other, and keeps their private material out of reach of code outside this
//!   crate. [`relay`] does the same for the relay tier's two keys, which belong to a host and to
//!   the service rather than to a device.
//! * **Zeroising secrets.** [`secret::Secret`] and [`secret::SecretVec`] zeroise on drop and
//!   redact themselves in debug output.
//! * **Nonces the caller cannot repeat.** Every sealing function generates its own nonce from
//!   libsodium's random generator and returns it. There is no function that accepts one.
//! * **Domain separation by construction.** [`sign`] has no way to sign a bare message. Signing
//!   takes a [`sign::SigningTranscript`], which is either built from a domain and its elements or
//!   checked against the domain it claims.
//!
//! # Modules
//!
//! | Module | What it does |
//! | --- | --- |
//! | [`secret`] | Zeroising secret buffers |
//! | [`keys`] | The four purpose-separated device keys and key identifiers |
//! | [`sign`] | Ed25519 authorisation signatures over domain-separated transcripts |
//! | [`security_key`] | OpenSSH security-key signatures over a transcript: the readers and the verifier |
//! | [`sealed`] | `crypto_box_easy` between two paired devices |
//! | [`aead`] | The XChaCha20-Poly1305 AEAD the pairing bundle exchange uses |
//! | [`stream`] | `secretstream` in 1 MiB records, with the final record required |
//! | [`kdf`] | HKDF-SHA256, HMAC-SHA256 and the `KRRECOV1` recovery derivations |
//! | [`relay`] | The relay instance key, and the service admission key a relay pins |
//! | [`store`] | Platform secret storage and the documented Unix fallback |
//! | [`connect`] | The `kr-connect/1` mutual proof |
//! | [`envelope`] | Mailbox envelopes |
//! | [`archive`] | Backup objects, key wraps, signed manifests and recovery bundles |
//! | [`backup`] | The backup producer: staging, sealing one generation and opening it |
//! | [`start`] | The library's start check, made by `kr`, the session worker, the plugin host and the description process |
//!
//! # Example
//!
//! ```
//! use kr_crypto::keys::DeviceKeys;
//! use kr_crypto::{sealed, sign};
//! use kr_cbor::CanonicalValue;
//!
//! let host = DeviceKeys::generate()?;
//! let client = DeviceKeys::generate()?;
//!
//! // The four purposes are four independent keys.
//! assert!(host.public_keys().purposes_are_distinct());
//!
//! // A signature covers a domain-separated transcript, never a bare message.
//! let signature = sign::sign_elements(
//!     &host.authorisation,
//!     "kr-pair/host-bundle/1",
//!     vec![CanonicalValue::text("the bundle")],
//! )?;
//! assert!(
//!     sign::verify_elements(
//!         host.authorisation.public(),
//!         "kr-pair/host-bundle/1",
//!         vec![CanonicalValue::text("the bundle")],
//!         &signature,
//!     )
//!     .is_ok()
//! );
//!
//! // Sealing generates its own nonce; the caller cannot repeat one.
//! let (nonce, ciphertext) = sealed::seal_stored_envelope(
//!     &host.stored_envelope,
//!     client.stored_envelope.public(),
//!     b"an envelope",
//! )?;
//! let opened = sealed::open_stored_envelope(
//!     &client.stored_envelope,
//!     host.stored_envelope.public(),
//!     &nonce,
//!     &ciphertext,
//! )?;
//! assert_eq!(opened.expose(), b"an envelope");
//! # Ok::<(), kr_crypto::CryptoError>(())
//! ```

pub mod aead;
pub mod archive;
pub mod backup;
pub mod connect;
pub mod envelope;
mod error;
pub mod kdf;
pub mod keys;
pub mod numbering;
pub mod relay;
pub mod sealed;
pub mod secret;
pub mod security_key;
pub mod sign;
mod sodium;
pub mod start;
pub mod store;
pub mod stream;
pub mod vectors;

pub use crate::error::{CryptoError, Result};

/// Fills `buffer` from libsodium's random generator.
///
/// Every key, seed, nonce, code and other secret that the workspace's Rust code makes for a host or
/// a client comes from here, so those have one generator to qualify. It is not the only randomness
/// in the tree, and the rest is named so that it is not taken for this:
///
/// * The revision of a host's saved launch commands is eight bytes from here: it is not secret, but
///   it must differ from every revision the list has had, which a clock or a counter cannot promise
///   across a file a person moves away.
/// * Identifiers and file names that must be unique and that nothing treats as secret are
///   version-four UUIDs, which the `uuid` crate fills from the operating system.
/// * The worker's detach token, which one accepted line presents (as `KR_DETACH_TOKEN`) to detach
///   the attachment it came from, is a version-four UUID from `kr_ipc::new_uuid`: 122 random bits
///   from the operating system, compared in constant time, and alive only while that line runs.
/// * The release tool's development keys and its signatures use the `SystemRandom` of `aws-lc-rs`,
///   on a build machine.
/// * The libraries the cryptography guide lists draw their own: the pairing exchange, TLS and the
///   transport between devices.
/// * The companion's phone code uses the platform's own: the Android Keystore and `SecureRandom`
///   for the keys and random files it holds, and Foundation's `UUID` for identifiers on iOS.
/// * The companion's page, on the desktop and on the phone, makes its opening tokens with
///   `crypto.randomUUID` (or `Math.random` where that is missing) and its local identifiers with
///   `Math.random`.
///
/// # Errors
///
/// Returns an error when libsodium is unavailable.
pub fn random_bytes(buffer: &mut [u8]) -> Result<()> {
    sodium::random_bytes(buffer)
}

/// Returns one uniform random byte.
///
/// Rejection sampling needs single bytes; drawing them one at a time keeps the caller's loop
/// obvious rather than hiding it behind a buffer and an index.
///
/// # Errors
///
/// Returns an error when libsodium is unavailable.
pub fn random_byte() -> Result<u8> {
    let mut byte = [0u8; 1];
    sodium::random_bytes(&mut byte)?;
    Ok(byte[0])
}

/// Overwrites `buffer` with zeroes through libsodium, which the compiler may not elide.
///
/// [`secret::Secret`] and [`secret::SecretVec`] do this when they are dropped. This is for the
/// buffers a caller assembles itself, which the type system cannot see into.
pub fn zeroise(buffer: &mut [u8]) {
    sodium::memzero(buffer);
}

/// Compares two byte strings in constant time.
///
/// Different lengths return false without reading either buffer.
#[must_use]
pub fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    sodium::constant_time_eq(left, right)
}
