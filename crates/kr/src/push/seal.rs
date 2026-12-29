// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Closes a note for one phone, as `kr_wire::push` describes it.

use data_encoding::BASE64;
use kr_wire::push::{SEAL_AAD, SEAL_VERSION};
use ring::aead::{Aad, CHACHA20_POLY1305, LessSafeKey, Nonce, UnboundKey};
use ring::rand::{SecureRandom, SystemRandom};

/// The note in base64, readable only with the key that the phone gave. Nothing if the key is no key.
pub fn seal(key: &str, note: &[u8]) -> Option<String> {
    let key = BASE64.decode(key.as_bytes()).ok()?;
    let key = LessSafeKey::new(UnboundKey::new(&CHACHA20_POLY1305, &key).ok()?);
    // Fresh and random for every push, never a counter: a restart can't bring an old one back.
    let mut nonce = [0; 12];
    SystemRandom::new().fill(&mut nonce).ok()?;
    let mut boxed = note.to_vec();
    let aad = Aad::from(SEAL_AAD);
    key.seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), aad, &mut boxed).ok()?;
    let mut sealed = vec![SEAL_VERSION];
    sealed.extend_from_slice(&nonce);
    sealed.append(&mut boxed);
    Some(BASE64.encode(&sealed))
}

/// What a phone does with it.
#[cfg(test)]
pub fn open(key: &str, sealed: &str) -> Option<Vec<u8>> {
    let sealed = BASE64.decode(sealed.as_bytes()).ok()?;
    let (&version, rest) = sealed.split_first()?;
    let (nonce, boxed) = rest.split_at_checked(12)?;
    let key = BASE64.decode(key.as_bytes()).ok()?;
    let key = LessSafeKey::new(UnboundKey::new(&CHACHA20_POLY1305, &key).ok()?);
    let nonce = Nonce::try_assume_unique_for_key(nonce).ok()?;
    let mut boxed = boxed.to_vec();
    let plain = key.open_in_place(nonce, Aad::from(SEAL_AAD), &mut boxed).ok()?;
    (version == SEAL_VERSION).then(|| plain.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_seal_is_new_and_opens_only_with_its_key() {
        let key = BASE64.encode(&[7; 32]);
        let one = seal(&key, b"run npm install").unwrap();
        let two = seal(&key, b"run npm install").unwrap();
        assert_ne!(one, two);
        assert_eq!(open(&key, &one).unwrap(), b"run npm install");
        assert_eq!(open(&BASE64.encode(&[8; 32]), &one), None);
        assert_eq!(seal("short", b"x"), None);
    }
}
