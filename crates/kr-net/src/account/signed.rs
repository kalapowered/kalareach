// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a phone signs, and checking it.

use data_encoding::BASE64URL_NOPAD;
use iroh::{PublicKey, SecretKey, Signature};
use kr_wire::{Grant, Millis, Removal};

const DAY: Millis = 24 * 60 * 60_000;
/// A grant dies this long after it was made.
pub const GRANT_LIFE: Millis = 30 * DAY;
/// How far two clocks may differ.
pub const CLOCKS: Millis = 10 * 60_000;
/// The most that one removal may be. One names a pairing or two on each computer of its account,
/// which is far less.
const LARGEST_REMOVAL: usize = 16 * 1024;

/// Signs a grant with `key`. Nothing if a field can't be signed.
pub fn sign_grant(key: &SecretKey, mut grant: Grant) -> Option<Grant> {
    grant.signer = key.public().to_string();
    grant.sig = sign(key, &grant.text()?);
    Some(grant)
}

/// Whether `signer` really signed this grant.
pub fn grant_is_signed(grant: &Grant) -> bool {
    grant.text().is_some_and(|text| verify(&grant.signer, &text, &grant.sig))
}

/// Signed by `signer`, and neither too old nor from the future.
pub fn grant_is_sound(grant: &Grant, now: Millis) -> bool {
    grant_is_signed(grant)
        && now.saturating_sub(grant.made) < GRANT_LIFE
        && grant.made.saturating_sub(now) <= CLOCKS
}

pub fn sign_removal(key: &SecretKey, mut removal: Removal) -> Option<Removal> {
    removal.signer = key.public().to_string();
    removal.sig = sign(key, &removal.text()?);
    Some(removal)
}

/// Signed by `signer`, naming a key, and of the size that a removal has. A computer keeps those
/// that it takes and sends them to every phone that connects, and the pairings in one aren't
/// signed: one of any size would shut every phone out.
pub fn removal_is_sound(removal: &Removal) -> bool {
    removal.removed.parse::<PublicKey>().is_ok()
        && serde_json::to_vec(removal).is_ok_and(|bytes| bytes.len() <= LARGEST_REMOVAL)
        && removal.text().is_some_and(|text| verify(&removal.signer, &text, &removal.sig))
}

fn sign(key: &SecretKey, text: &str) -> String {
    BASE64URL_NOPAD.encode(&key.sign(text.as_bytes()).to_bytes())
}

fn verify(signer: &str, text: &str, signature: &str) -> bool {
    let Ok(signer) = signer.parse::<PublicKey>() else { return false };
    let Ok(bytes) = BASE64URL_NOPAD.decode(signature.as_bytes()) else { return false };
    let Ok(bytes) = <[u8; 64]>::try_from(bytes) else { return false };
    // Strict: no other signature passes for the same key and text.
    signer.verify(text.as_bytes(), &Signature::from_bytes(&bytes)).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_changed_or_old_grant_is_not_sound() {
        let key = SecretKey::from_bytes(&[7; 32]);
        let grant = Grant {
            account: "a".repeat(32),
            phone: "p".into(),
            computer: "c".into(),
            pairing: "1".into(),
            made: 100 * DAY,
            phone_name: "Riley's iPhone".into(),
            computer_name: "Desk".into(),
            signer: String::new(),
            sig: String::new(),
        };
        let signed = sign_grant(&key, grant.clone()).expect("plain fields");
        assert!(grant_is_sound(&signed, 100 * DAY));
        assert!(!grant_is_sound(&signed, 130 * DAY));
        assert!(!grant_is_sound(&signed, 100 * DAY - CLOCKS - 1));
        for changed in [
            Grant { phone: "q".into(), ..signed.clone() },
            Grant { account: "b".repeat(32), ..signed.clone() },
            Grant { signer: SecretKey::from_bytes(&[8; 32]).public().to_string(), ..signed },
        ] {
            assert!(!grant_is_signed(&changed));
        }
        // A line break would let a name stand in for the next field.
        let two = Grant { phone_name: "a\nb".into(), ..grant };
        assert_eq!(sign_grant(&key, two), None);
    }
}
