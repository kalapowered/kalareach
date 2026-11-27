//! Secret buffers that are zeroised when they are dropped.
//!
//! Section 20 requires temporary secret buffers to be zeroised. A key that lives in a plain array
//! is copied by every move and left in memory by every drop, so every secret in this crate lives
//! in one of the two types below, which zeroise on drop and refuse to print their contents.

use core::fmt;

use zeroize::Zeroize;

use crate::error::{CryptoError, Result};
use crate::sodium;

/// A fixed-width secret.
///
/// It does not implement `Copy`: a `Copy` secret would leave a duplicate behind on every move,
/// and a duplicate cannot be zeroised. `Clone` is implemented and explicit, so a second copy is
/// always something the caller asked for.
pub struct Secret<const N: usize>([u8; N]);

impl<const N: usize> Secret<N> {
    /// Length in bytes.
    pub const LEN: usize = N;

    /// Wraps raw bytes. The caller's own copy is untouched; zeroise it if it was a secret.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; N]) -> Self {
        Self(bytes)
    }

    /// Generates a secret from libsodium's random generator.
    ///
    /// # Errors
    ///
    /// Returns an error when libsodium is unavailable.
    pub fn random() -> Result<Self> {
        let mut bytes = [0u8; N];
        sodium::random_bytes(&mut bytes)?;
        // An array is `Copy`, so wrapping it leaves the local behind. Wipe it.
        let secret = Self(bytes);
        sodium::memzero(&mut bytes);
        Ok(secret)
    }

    /// Allocates a secret on the heap and lets `fill` write its bytes where they will stay.
    ///
    /// Only zeros move into the allocation. `fill` is handed the allocation's own array, so a key
    /// that a library computes is written once, at an address that does not change until the
    /// secret is dropped and wiped: no array of the key is passed or returned by value. When `fill`
    /// fails, the allocation is dropped, and so wiped, before the error is returned.
    ///
    /// # Errors
    ///
    /// Returns what `fill` returns.
    pub fn boxed_with<E>(
        fill: impl FnOnce(&mut [u8; N]) -> core::result::Result<(), E>,
    ) -> core::result::Result<Box<Self>, E> {
        let mut secret = Box::new(Self([0u8; N]));
        fill(&mut secret.0)?;
        Ok(secret)
    }

    /// Wraps a slice of exactly `N` bytes.
    ///
    /// # Errors
    ///
    /// Returns [`CryptoError::Truncated`] or [`CryptoError::TooLarge`] when the slice is a
    /// different length.
    pub fn from_slice(what: &'static str, slice: &[u8]) -> Result<Self> {
        match <[u8; N]>::try_from(slice) {
            Ok(mut bytes) => {
                let secret = Self(bytes);
                sodium::memzero(&mut bytes);
                Ok(secret)
            }
            Err(_) if slice.len() < N => Err(CryptoError::Truncated {
                what,
                minimum: N,
                actual: slice.len(),
            }),
            Err(_) => Err(CryptoError::TooLarge {
                what,
                limit: N,
                actual: slice.len(),
            }),
        }
    }

    /// Returns the bytes.
    ///
    /// The name is deliberate: every call site that reads a secret is one a reviewer can find.
    #[must_use]
    pub const fn expose(&self) -> &[u8; N] {
        &self.0
    }

    /// Returns true when the two secrets are equal, comparing in constant time.
    #[must_use]
    pub fn constant_time_eq(&self, other: &Self) -> bool {
        sodium::constant_time_eq(&self.0, &other.0)
    }
}

impl<const N: usize> Clone for Secret<N> {
    fn clone(&self) -> Self {
        Self(self.0)
    }
}

impl<const N: usize> Drop for Secret<N> {
    fn drop(&mut self) {
        sodium::memzero(&mut self.0);
    }
}

impl<const N: usize> fmt::Debug for Secret<N> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "Secret<{N}>(redacted)")
    }
}

/// A variable-width secret.
///
/// It is used for plaintext that is secret but not a key: a decrypted envelope body, a secret read
/// back from the platform store, a buffer being assembled before encryption.
pub struct SecretVec(Vec<u8>);

impl SecretVec {
    /// Wraps raw bytes.
    #[must_use]
    pub const fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    /// Returns the bytes.
    #[must_use]
    pub fn expose(&self) -> &[u8] {
        &self.0
    }

    /// Returns the length in bytes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Returns true when there are no bytes.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl From<Vec<u8>> for SecretVec {
    fn from(value: Vec<u8>) -> Self {
        Self(value)
    }
}

impl Drop for SecretVec {
    fn drop(&mut self) {
        // `Vec::zeroize` clears the whole allocation, including the part past the length, and then
        // truncates. A reallocation earlier in the value's life can still have left a copy behind,
        // which is why a secret that is built up incrementally is allocated at its final size.
        self.0.zeroize();
    }
}

impl fmt::Debug for SecretVec {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "SecretVec({} bytes, redacted)", self.0.len())
    }
}

/// A 256-bit symmetric key.
pub type SymmetricKey = Secret<32>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secret_hides_its_contents_from_debug_output() {
        let secret = Secret::<32>::from_bytes([7; 32]);
        let rendered = format!("{secret:?}");
        assert_eq!(rendered, "Secret<32>(redacted)");
        assert!(!rendered.contains('7'));
        let variable = SecretVec::new(vec![7; 8]);
        assert_eq!(format!("{variable:?}"), "SecretVec(8 bytes, redacted)");
    }

    #[test]
    fn a_secret_built_from_a_slice_keeps_the_bytes() {
        let secret = Secret::<4>::from_slice("a test key", &[1, 2, 3, 4]).expect("four bytes");
        assert_eq!(secret.expose(), &[1, 2, 3, 4]);
    }

    #[test]
    fn a_random_secret_is_not_all_zeroes() {
        let secret = Secret::<32>::random().expect("libsodium is available");
        assert_ne!(secret.expose(), &[0u8; 32]);
    }

    #[test]
    fn equality_is_constant_time_and_correct() {
        let left = Secret::<32>::from_bytes([1; 32]);
        let right = Secret::<32>::from_bytes([1; 32]);
        let other = Secret::<32>::from_bytes([2; 32]);
        assert!(left.constant_time_eq(&right));
        assert!(!left.constant_time_eq(&other));
    }

    /// The text of the body of the function that starts at `signature`, up to `close`, without any
    /// white space, so that a change of formatting does not move it and a change of anything else
    /// does.
    fn body_text(source: &str, signature: &str, close: &str) -> String {
        let start = source
            .find(signature)
            .unwrap_or_else(|| panic!("`{signature}` is not in the source"));
        let rest = &source[start..];
        let open = rest.find('{').expect("a function has a body");
        let end = rest
            .find(close)
            .unwrap_or_else(|| panic!("`{signature}` has no end at {close:?}"));
        rest[open..end + close.len()]
            .chars()
            .filter(|character| !character.is_whitespace())
            .collect()
    }

    /// The text of the declaration that starts at `signature`, from the attributes above it to its
    /// closing semicolon, without any white space, so that a change of a derive is held as a change
    /// of text.
    fn declaration_text(source: &str, signature: &str) -> String {
        let start = source
            .find(signature)
            .unwrap_or_else(|| panic!("`{signature}` is not in the source"));
        let attributes: Vec<&str> = source[..start]
            .lines()
            .rev()
            .take_while(|line| line.trim_start().starts_with("#["))
            .collect();
        let end = source[start..]
            .find(';')
            .unwrap_or_else(|| panic!("`{signature}` has no end at a semicolon"));
        attributes
            .into_iter()
            .rev()
            .chain(std::iter::once(&source[start..=start + end]))
            .flat_map(str::chars)
            .filter(|character| !character.is_whitespace())
            .collect()
    }

    fn without_white_space(text: &str) -> String {
        text.chars()
            .filter(|character| !character.is_whitespace())
            .collect()
    }

    /// A key is written once, in the storage it stays in. A case cannot see a copy that the
    /// compiler may leave in a stack slot, so the text of the functions that carry a derived key from
    /// libsodium to the value that owns it, and of the declaration of that value, is held instead:
    /// the allocation holds only zeros when it is made, libsodium writes the tag into the
    /// allocation's own array, the only thing that moves afterwards is the pointer, and the value
    /// that owns the key is declared with `#[derive(Debug)]` and no other attribute on the lines
    /// directly above it. A change of any of them, to a local array that is filled and then copied,
    /// to a move of the key out of its allocation, or to a derive of `Clone` on those lines, fails
    /// here and stays failed until a reader has seen it. It does not see a hand-written
    /// implementation of `Clone`, a derive above the declaration's doc comment, what is below a
    /// call, in libsodium or in the compiler, or the write of the tag in `sodium::hmac_sha256`.
    #[test]
    fn a_derived_key_is_written_into_its_allocation_and_never_passed_by_value() {
        let secret = include_str!("secret.rs");
        let kdf = include_str!("kdf.rs");
        let numbering = include_str!("numbering.rs");
        for (what, found, pinned) in [
            (
                "the allocation of a secret",
                body_text(secret, "pub fn boxed_with<E>(", "\n    }\n"),
                "{ let mut secret = Box::new(Self([0u8; N])); fill(&mut secret.0)?; Ok(secret) }",
            ),
            (
                "the HMAC as a secret",
                body_text(kdf, "pub fn hmac_sha256_secret(", "\n}\n"),
                "{ Secret::boxed_with(|tag| sodium::hmac_sha256(key, message, tag)) \
                 .expect(\"libsodium computes an HMAC once it is initialised\") }",
            ),
            (
                "the derivation of a numbering key",
                body_text(numbering, "pub fn derive(", "\n    }\n"),
                "{ let mut message = KEY_LABEL.to_vec(); subject.write_to(&mut message); \
                 message.extend_from_slice(&moment.to_be_bytes()); \
                 Self(hmac_sha256_secret(secret, &message)) }",
            ),
            (
                "the declaration of a numbering key",
                declaration_text(numbering, "pub struct NumberingKey("),
                "#[derive(Debug)] pub struct NumberingKey(Box<SymmetricKey>);",
            ),
        ] {
            assert_eq!(
                found,
                without_white_space(pinned),
                "the text of {what} changed. This case holds that no byte of a derived key is \
                 ever in a local array, a by-value argument or a by-value return: the key is \
                 written once into its own allocation and only a pointer moves, and the value that \
                 owns it derives no trait that copies it, such as `Clone`. A copy of the key that \
                 such a change adds is not wiped by anything, and no behaviour case can see it. A \
                 change of these texts needs a read of the key's whole path by a second person \
                 before the pinned text here is changed with it"
            );
        }
    }

    #[test]
    fn a_slice_of_the_wrong_length_is_rejected() {
        assert!(matches!(
            Secret::<32>::from_slice("a test key", &[0; 31]),
            Err(CryptoError::Truncated { actual: 31, .. })
        ));
        assert!(matches!(
            Secret::<32>::from_slice("a test key", &[0; 33]),
            Err(CryptoError::TooLarge { actual: 33, .. })
        ));
    }
}
