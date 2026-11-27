//! OpenSSH security-key signatures over a signing transcript.
//!
//! A person who holds an OpenSSH security key (`sk-ssh-ed25519@openssh.com`) signs a transcript
//! with the key's own tool, `ssh-keygen -Y sign -n <namespace>`. This module reads what that tool
//! writes and verifies it. It signs nothing except in a test build: the one signing contract is the
//! tool's, over the bytes of a [`SigningTranscript`], in the one [`NAMESPACE`] below and with the
//! tool's default hash, and there is no second form.
//!
//! What the tool signs is not the transcript. It hashes the transcript with SHA-512 into the
//! `SSHSIG` signed data, and the key signs a blob that binds that data to the application, the
//! authenticator's flags and its counter:
//!
//! ```text
//! H = SHA-512(transcript)
//! D = "SSHSIG" || string(NAMESPACE) || string("") || string("sha512") || string(H)
//! B = SHA-256(application) || flags (1 byte) || counter (u32, big endian) || SHA-256(D)
//! signature = Ed25519(B)
//! ```
//!
//! `string` is a big-endian `u32` length and then the bytes. The flags are inside `B`, so a signature
//! proves the presence the flags report: a changed flag makes the signature fail. The magic starts
//! `D` so that no signature made for an SSH login, whose signed data starts with the length of a
//! session identifier, can be this one.
//!
//! The readers are strict. They check the armour's framing and canonical base64, the magic, the
//! version, the exact key and signature type (a certificate or another algorithm is refused), every
//! length before a slice is cut or anything is allocated, the namespace, the empty reserved field,
//! the hash name and the signature's size, and they refuse trailing bytes. Each refusal is one
//! [`FormFault`].

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use kr_protocol::scalars::{AuthorisationKey, Signature64};
use sha2::{Digest, Sha512};

use crate::error::{CryptoError, Result};
use crate::sign::SigningTranscript;
use crate::sodium;

/// The one namespace of the product's presence confirmations, the argument of `ssh-keygen -n`.
///
/// It is part of the signed data, so a signature made for another namespace (a Git commit, a file)
/// never verifies here, and this one never verifies there. The verifier takes no namespace
/// argument, so no caller chooses one.
pub const NAMESPACE: &str = "kalareach-owner-confirm@kala.to";

/// The key type this module reads, and the type of the signature it makes.
pub const KEY_TYPE: &str = "sk-ssh-ed25519@openssh.com";

/// The hash the tool applies to the message by default, written into the signed data by name.
const HASH_NAME: &str = "sha512";

/// The authenticator flag for user presence (`SSH_SK_USER_PRESENCE_REQD`).
pub const FLAG_USER_PRESENCE: u8 = 0x01;

/// The authenticator flag for user verification (`SSH_SK_USER_VERIFICATION_REQD`).
pub const FLAG_USER_VERIFICATION: u8 = 0x04;

/// The start of the signed data and of the signature blob.
const MAGIC: &[u8; 6] = b"SSHSIG";
/// The only version of the signature blob.
const VERSION: u32 = 1;
const ARMOUR_BEGIN: &str = "-----BEGIN SSH SIGNATURE-----";
const ARMOUR_END: &str = "-----END SSH SIGNATURE-----";
/// The width the tool breaks the armour's base64 at, which the stand-in writes.
#[cfg(feature = "testing")]
const ARMOUR_LINE: usize = 70;
/// The longest armour text this module reads: far above any signature, far below an allocation
/// that matters.
const MAX_ARMOUR: usize = 2048;
/// The longest key or signature blob this module reads.
const MAX_BLOB: usize = 1024;
/// The longest single string field (a type, a namespace, an application, a hash name).
const MAX_FIELD: usize = 128;
/// The prefix an OpenSSH security-key application must begin with.
const APPLICATION_PREFIX: &str = "ssh:";

/// Why a key or a signature is not in the form this module reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum FormFault {
    /// The armour is not the exact begin line, base64 and the exact end line.
    #[error("the armour is not framed as an SSH signature")]
    Armour,
    /// The base64 text is not canonical standard base64.
    #[error("the base64 text is not canonical")]
    Base64,
    /// A length field runs past the end of the data.
    #[error("a length runs past the end of the data")]
    Truncated,
    /// A text, a field or the whole is longer than this module reads.
    #[error("a field is longer than this build reads")]
    TooLong,
    /// Bytes follow the last field.
    #[error("bytes follow the last field")]
    Trailing,
    /// The line is not one `sk-ssh-ed25519@openssh.com` public key line.
    #[error("the line is not a security-key public key line")]
    KeyLine,
    /// The signature does not start with the `SSHSIG` magic.
    #[error("the signature magic is not SSHSIG")]
    Magic,
    /// The signature blob is not version 1.
    #[error("the signature version is not 1")]
    Version,
    /// The key type is not exactly `sk-ssh-ed25519@openssh.com`: another algorithm and a
    /// certificate are both refused here.
    #[error("the key type is not sk-ssh-ed25519@openssh.com")]
    KeyType,
    /// The public key is not 32 bytes.
    #[error("the public key is not 32 bytes")]
    KeyLength,
    /// The application is not text that begins `ssh:`.
    #[error("the application is not text that begins ssh:")]
    Application,
    /// The signature is by a key other than the enrolled one.
    #[error("the signature was made by another key")]
    OtherKey,
    /// The namespace is not the one this product signs under.
    #[error("the namespace is not the product's")]
    Namespace,
    /// The reserved field is not empty.
    #[error("the reserved field is not empty")]
    Reserved,
    /// The hash name is not `sha512`.
    #[error("the hash algorithm is not sha512")]
    Hash,
    /// The signature's own type is not exactly the key's.
    #[error("the signature type is not sk-ssh-ed25519@openssh.com")]
    SignatureType,
    /// The Ed25519 signature is not 64 bytes.
    #[error("the signature is not 64 bytes")]
    SignatureLength,
}

const fn fault<T>(fault: FormFault) -> Result<T> {
    Err(CryptoError::SecurityKeyForm { fault })
}

/// A cursor over a blob that checks every length before it cuts a slice.
struct Reader<'a> {
    rest: &'a [u8],
}

impl<'a> Reader<'a> {
    const fn new(bytes: &'a [u8]) -> Self {
        Self { rest: bytes }
    }

    fn take(&mut self, length: usize) -> Result<&'a [u8]> {
        if length > self.rest.len() {
            return fault(FormFault::Truncated);
        }
        let (head, rest) = self.rest.split_at(length);
        self.rest = rest;
        Ok(head)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        match self.take(N)?.try_into() {
            Ok(bytes) => Ok(bytes),
            Err(_) => fault(FormFault::Truncated),
        }
    }

    fn u8(&mut self) -> Result<u8> {
        Ok(self.array::<1>()?[0])
    }

    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_be_bytes(self.array::<4>()?))
    }

    /// Reads a length and then that many bytes, refusing a length over `limit` before it checks
    /// the data and a length past the end before it cuts anything.
    fn string(&mut self, limit: usize) -> Result<&'a [u8]> {
        let length = self.u32()?;
        let Ok(length) = usize::try_from(length) else {
            return fault(FormFault::TooLong);
        };
        if length > limit {
            return fault(FormFault::TooLong);
        }
        self.take(length)
    }

    fn finish(self) -> Result<()> {
        if self.rest.is_empty() {
            Ok(())
        } else {
            fault(FormFault::Trailing)
        }
    }
}

/// Appends `string(bytes)`.
fn push_string(out: &mut Vec<u8>, bytes: &[u8]) -> Result<()> {
    let Ok(length) = u32::try_from(bytes.len()) else {
        return fault(FormFault::TooLong);
    };
    out.extend_from_slice(&length.to_be_bytes());
    out.extend_from_slice(bytes);
    Ok(())
}

/// An enrolled security key: its Ed25519 public key and the application it was made for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecurityKey {
    public: AuthorisationKey,
    application: String,
}

impl SecurityKey {
    /// Names a key by its public key and application.
    ///
    /// # Errors
    ///
    /// Returns [`FormFault::Application`] when the application is longer than a field is read or
    /// does not begin `ssh:`, the prefix the key tool requires.
    pub fn new(public: AuthorisationKey, application: &str) -> Result<Self> {
        if application.len() > MAX_FIELD || !application.starts_with(APPLICATION_PREFIX) {
            return fault(FormFault::Application);
        }
        Ok(Self {
            public,
            application: application.to_owned(),
        })
    }

    /// Reads one `.pub` line: `sk-ssh-ed25519@openssh.com <base64 blob>` and an optional comment.
    ///
    /// # Errors
    ///
    /// Returns [`CryptoError::SecurityKeyForm`] when the text is not exactly that.
    pub fn from_public_key_line(line: &str) -> Result<Self> {
        if line.len() > MAX_ARMOUR {
            return fault(FormFault::TooLong);
        }
        let line = line.strip_suffix('\n').unwrap_or(line);
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.contains(['\n', '\r']) {
            return fault(FormFault::KeyLine);
        }
        let mut parts = line.splitn(3, ' ');
        let (Some(kind), Some(encoded)) = (parts.next(), parts.next()) else {
            return fault(FormFault::KeyLine);
        };
        if kind != KEY_TYPE {
            return fault(FormFault::KeyType);
        }
        let blob = decode_base64(encoded.as_bytes(), MAX_BLOB)?;
        Self::from_blob(&blob)
    }

    /// Reads the public key blob: `string(type) || string(key) || string(application)`.
    ///
    /// # Errors
    ///
    /// Returns [`CryptoError::SecurityKeyForm`] when the blob is another key type, a certificate,
    /// has a key that is not 32 bytes, an application that is not `ssh:` text, or trailing bytes.
    pub fn from_blob(blob: &[u8]) -> Result<Self> {
        let mut reader = Reader::new(blob);
        if reader.string(MAX_FIELD)? != KEY_TYPE.as_bytes() {
            return fault(FormFault::KeyType);
        }
        let Ok(public) = <[u8; 32]>::try_from(reader.string(MAX_FIELD)?) else {
            return fault(FormFault::KeyLength);
        };
        let Ok(application) = std::str::from_utf8(reader.string(MAX_FIELD)?) else {
            return fault(FormFault::Application);
        };
        reader.finish()?;
        Self::new(AuthorisationKey::from_bytes(public), application)
    }

    /// Returns the Ed25519 public key.
    #[must_use]
    pub const fn public(&self) -> &AuthorisationKey {
        &self.public
    }

    /// Returns the application.
    #[must_use]
    pub fn application(&self) -> &str {
        &self.application
    }

    /// Returns the OpenSSH fingerprint, `SHA256:` and the unpadded base64 of the SHA-256 of the
    /// key blob, as `ssh-keygen -l` prints it.
    #[must_use]
    pub fn fingerprint(&self) -> String {
        format!(
            "SHA256:{}",
            STANDARD_NO_PAD.encode(kr_cbor::sha256(&self.blob()))
        )
    }

    /// Returns the public key blob.
    fn blob(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for field in [
            KEY_TYPE.as_bytes(),
            self.public.as_bytes(),
            self.application.as_bytes(),
        ] {
            // A constant, 32 bytes, or an application that `new` held to `MAX_FIELD`: it fits.
            out.extend_from_slice(&(field.len() as u32).to_be_bytes());
            out.extend_from_slice(field);
        }
        out
    }
}

/// What a security-key signature carries, as typed members.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecurityKeySignature {
    /// The key that signed, which the reader has already checked against the enrolled key.
    pub key: SecurityKey,
    /// The authenticator's flags, exactly as the key wrote them.
    pub flags: u8,
    /// The authenticator's counter. It is carried and never ordered.
    pub counter: u32,
    /// The 64-byte Ed25519 signature over the blob `B`.
    pub signature: Signature64,
}

impl SecurityKeySignature {
    /// Reads the armour `ssh-keygen -Y sign` writes: the exact begin line, base64, and the exact end
    /// line.
    ///
    /// The armour reaches a person's terminal and is pasted, so it is read as a terminal hands it
    /// over: between the two lines any ASCII white space is allowed between the base64 characters
    /// (line ends, carriage returns, spaces, tabs, a re-wrapped width) and no other character, and
    /// after the end line only white space may follow. The base64 must be canonical, with its
    /// padding, and what it decodes to is read strictly: see [`Self::from_blob`].
    ///
    /// # Errors
    ///
    /// Returns [`CryptoError::SecurityKeyForm`]: [`FormFault::Armour`] when the begin or end line is
    /// missing or is not exact, the begin line is not followed by white space, text follows the end
    /// line, or nothing lies between the two lines; [`FormFault::Base64`] for a character that is
    /// not base64 or white space or for padding that is not canonical; then the faults of
    /// [`Self::from_blob`].
    pub fn from_armour(armour: &str, enrolled: &SecurityKey) -> Result<Self> {
        if armour.len() > MAX_ARMOUR {
            return fault(FormFault::TooLong);
        }
        let Some(after_begin) = armour.strip_prefix(ARMOUR_BEGIN) else {
            return fault(FormFault::Armour);
        };
        if !after_begin.starts_with(|c: char| c.is_ascii_whitespace()) {
            return fault(FormFault::Armour);
        }
        let Some((body, after_end)) = after_begin.split_once(ARMOUR_END) else {
            return fault(FormFault::Armour);
        };
        if !after_end.bytes().all(|byte| byte.is_ascii_whitespace()) {
            return fault(FormFault::Armour);
        }
        let encoded: Vec<u8> = body
            .bytes()
            .filter(|byte| !byte.is_ascii_whitespace())
            .collect();
        if encoded.is_empty() {
            return fault(FormFault::Armour);
        }
        Self::from_blob(&decode_base64(&encoded, MAX_BLOB)?, enrolled)
    }

    /// Reads the signature blob: `"SSHSIG" || u32(1) || string(key) || string(namespace) ||
    /// string("") || string("sha512") || string(signature)`, where the signature is
    /// `string(type) || string(ed25519, 64) || u8 flags || u32 counter`.
    ///
    /// # Errors
    ///
    /// Returns [`CryptoError::SecurityKeyForm`] when a length runs past the data or over its limit;
    /// the magic, the version, the key, the namespace, the reserved field, the hash name or the
    /// signature's type or size is not the one this module reads; the key is not `enrolled`; or
    /// bytes trail.
    pub fn from_blob(blob: &[u8], enrolled: &SecurityKey) -> Result<Self> {
        let mut reader = Reader::new(blob);
        if reader.take(MAGIC.len())? != MAGIC {
            return fault(FormFault::Magic);
        }
        if reader.u32()? != VERSION {
            return fault(FormFault::Version);
        }
        let key = SecurityKey::from_blob(reader.string(MAX_BLOB)?)?;
        if reader.string(MAX_FIELD)? != NAMESPACE.as_bytes() {
            return fault(FormFault::Namespace);
        }
        if !reader.string(MAX_FIELD)?.is_empty() {
            return fault(FormFault::Reserved);
        }
        if reader.string(MAX_FIELD)? != HASH_NAME.as_bytes() {
            return fault(FormFault::Hash);
        }
        let mut inner = Reader::new(reader.string(MAX_BLOB)?);
        reader.finish()?;
        if inner.string(MAX_FIELD)? != KEY_TYPE.as_bytes() {
            return fault(FormFault::SignatureType);
        }
        let Ok(signature) = <[u8; 64]>::try_from(inner.string(MAX_FIELD)?) else {
            return fault(FormFault::SignatureLength);
        };
        let flags = inner.u8()?;
        let counter = inner.u32()?;
        inner.finish()?;
        if key != *enrolled {
            return fault(FormFault::OtherKey);
        }
        Ok(Self {
            key,
            flags,
            counter,
            signature: Signature64::from_bytes(signature),
        })
    }
}

/// Decodes canonical standard base64 after checking that the text cannot decode to more than
/// `limit` bytes, so that no allocation follows an unchecked length.
fn decode_base64(encoded: &[u8], limit: usize) -> Result<Vec<u8>> {
    if encoded.len() > limit.div_ceil(3) * 4 {
        return fault(FormFault::TooLong);
    }
    match STANDARD.decode(encoded) {
        Ok(decoded) => Ok(decoded),
        Err(_) => fault(FormFault::Base64),
    }
}

/// Reports whether the authenticator's flags are presence alone or presence with verification.
///
/// Every other bit is refused, the backup-eligibility bits and the extension bit among them.
#[must_use]
pub const fn presence_flags_accepted(flags: u8) -> bool {
    flags & !FLAG_USER_VERIFICATION == FLAG_USER_PRESENCE
}

/// Verifies a security-key signature over a signing transcript.
///
/// `public` and `application` are the enrolled key's. `flags` and `counter` are the authenticator's,
/// as the signature carried them. The flags must be presence alone or presence with verification
/// ([`presence_flags_accepted`]); the counter is bound into the signature and never ordered.
///
/// # Errors
///
/// Returns [`CryptoError::SecurityKeyFlags`] when the flags are not accepted, and
/// [`CryptoError::Authentication`] when the signature does not verify over the transcript, the
/// application, the flags and the counter.
pub fn verify(
    public: &AuthorisationKey,
    application: &str,
    transcript: &SigningTranscript,
    flags: u8,
    counter: u32,
    signature: &Signature64,
) -> Result<()> {
    verify_in(
        NAMESPACE,
        HASH_NAME,
        public,
        application,
        transcript,
        flags,
        counter,
        signature,
    )
}

/// [`verify`] with a namespace and a hash name of the caller's choosing, for the cases that show a
/// real tool's signature fails under a changed one. It exists only in a test build.
///
/// # Errors
///
/// As [`verify`].
#[cfg(feature = "testing")]
#[allow(clippy::too_many_arguments)]
pub fn verify_under(
    namespace: &str,
    hash_name: &str,
    public: &AuthorisationKey,
    application: &str,
    transcript: &SigningTranscript,
    flags: u8,
    counter: u32,
    signature: &Signature64,
) -> Result<()> {
    verify_in(
        namespace,
        hash_name,
        public,
        application,
        transcript,
        flags,
        counter,
        signature,
    )
}

#[allow(clippy::too_many_arguments)]
fn verify_in(
    namespace: &str,
    hash_name: &str,
    public: &AuthorisationKey,
    application: &str,
    transcript: &SigningTranscript,
    flags: u8,
    counter: u32,
    signature: &Signature64,
) -> Result<()> {
    if !presence_flags_accepted(flags) {
        return Err(CryptoError::SecurityKeyFlags { flags });
    }
    let signed = signed_blob(
        namespace,
        hash_name,
        application,
        transcript,
        flags,
        counter,
    )?;
    sodium::sign_verify_detached(signature.as_bytes(), &signed, public.as_bytes())
}

/// Builds `D`, the `SSHSIG` signed data for a transcript.
fn signed_data(
    namespace: &str,
    hash_name: &str,
    transcript: &SigningTranscript,
) -> Result<Vec<u8>> {
    let mut data = MAGIC.to_vec();
    push_string(&mut data, namespace.as_bytes())?;
    push_string(&mut data, b"")?;
    push_string(&mut data, hash_name.as_bytes())?;
    let hash: [u8; 64] = Sha512::digest(transcript.as_bytes()).into();
    push_string(&mut data, &hash)?;
    Ok(data)
}

/// Builds `B`, the blob the key signs: `SHA-256(application) || flags || counter || SHA-256(D)`.
fn signed_blob(
    namespace: &str,
    hash_name: &str,
    application: &str,
    transcript: &SigningTranscript,
    flags: u8,
    counter: u32,
) -> Result<Vec<u8>> {
    let data = signed_data(namespace, hash_name, transcript)?;
    let mut blob = Vec::with_capacity(32 + 1 + 4 + 32);
    blob.extend_from_slice(&kr_cbor::sha256(application.as_bytes()));
    blob.push(flags);
    blob.extend_from_slice(&counter.to_be_bytes());
    blob.extend_from_slice(&kr_cbor::sha256(&data));
    Ok(blob)
}

/// A software stand-in for a security key, for cases that need a signer.
///
/// It exists only in a build with the `testing` feature, which no shipped program enables, and it
/// signs only a [`SigningTranscript`] in the product's [`NAMESPACE`], as the key tool would. Its
/// flags and counter are the ones a case chooses, which no hardware key lets a case do.
#[cfg(feature = "testing")]
#[derive(Debug)]
pub struct SoftwareSecurityKey {
    pair: crate::keys::AuthorisationKeyPair,
    key: SecurityKey,
    flags: u8,
    counter: u32,
}

#[cfg(feature = "testing")]
impl SoftwareSecurityKey {
    /// Makes a fresh key that reports `flags` and `counter` in every signature.
    ///
    /// # Errors
    ///
    /// Returns an error when the application is not `ssh:` text or libsodium reports a failure.
    pub fn generate(application: &str, flags: u8, counter: u32) -> Result<Self> {
        let pair = crate::keys::AuthorisationKeyPair::generate()?;
        let key = SecurityKey::new(*pair.public(), application)?;
        Ok(Self {
            pair,
            key,
            flags,
            counter,
        })
    }

    /// Returns the key as the host would enrol it.
    #[must_use]
    pub fn key(&self) -> SecurityKey {
        self.key.clone()
    }

    /// Returns the line a `.pub` file holds.
    #[must_use]
    pub fn public_key_line(&self) -> String {
        format!("{KEY_TYPE} {} stand-in\n", STANDARD.encode(self.key.blob()))
    }

    /// Signs a transcript the way the key tool does, reporting this key's flags and counter.
    ///
    /// # Errors
    ///
    /// Returns an error when libsodium reports a failure.
    pub fn sign(&self, transcript: &SigningTranscript) -> Result<SecurityKeySignature> {
        let signed = signed_blob(
            NAMESPACE,
            HASH_NAME,
            self.key.application(),
            transcript,
            self.flags,
            self.counter,
        )?;
        let signature = sodium::sign_detached(&signed, self.pair.expanded().expose())?;
        Ok(SecurityKeySignature {
            key: self.key.clone(),
            flags: self.flags,
            counter: self.counter,
            signature: Signature64::from_bytes(signature),
        })
    }

    /// Signs a transcript and writes the armour the key tool would.
    ///
    /// # Errors
    ///
    /// Returns an error when libsodium reports a failure.
    pub fn armour(&self, transcript: &SigningTranscript) -> Result<String> {
        let signature = self.sign(transcript)?;
        let mut inner = Vec::new();
        push_string(&mut inner, KEY_TYPE.as_bytes())?;
        push_string(&mut inner, signature.signature.as_bytes())?;
        inner.push(signature.flags);
        inner.extend_from_slice(&signature.counter.to_be_bytes());
        let mut blob = MAGIC.to_vec();
        blob.extend_from_slice(&VERSION.to_be_bytes());
        push_string(&mut blob, &signature.key.blob())?;
        push_string(&mut blob, NAMESPACE.as_bytes())?;
        push_string(&mut blob, b"")?;
        push_string(&mut blob, HASH_NAME.as_bytes())?;
        push_string(&mut blob, &inner)?;
        let encoded = STANDARD.encode(blob);
        let mut armour = format!("{ARMOUR_BEGIN}\n");
        // Base64 is ASCII, so every chunk of bytes is a chunk of characters.
        for chunk in encoded.chars().collect::<Vec<_>>().chunks(ARMOUR_LINE) {
            armour.extend(chunk);
            armour.push('\n');
        }
        armour.push_str(ARMOUR_END);
        armour.push('\n');
        Ok(armour)
    }
}
