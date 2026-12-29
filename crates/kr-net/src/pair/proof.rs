// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The key exchange and the proofs, and nothing else, because `spake2` 0.4 binds only two names
//! and doesn't confirm that both sides got the same key.
//!
//! Both names and the proofs cover the protocol, the code's label, both public keys and which side
//! is which, so nothing from one exchange means anything in another.

use iroh::EndpointId;
use ring::hmac;
use spake2::{Ed25519Group, Identity, Password, Spake2};

/// Who takes part. The keys are the ones that the connection itself has proven.
pub(super) struct Exchange<'a> {
    pub label: &'a str,
    pub phone: EndpointId,
    pub machine: EndpointId,
}

#[derive(Clone, Copy)]
enum Side {
    Phone,
    Machine,
}

/// One side's half, before it has the other's message.
pub(super) struct Half<'a> {
    exchange: &'a Exchange<'a>,
    side: Side,
    state: Spake2<Ed25519Group>,
    /// To send to the other side.
    pub message: Vec<u8>,
}

/// What both sides can show, and check, once they have the same key.
pub(super) struct Proofs {
    key: hmac::Key,
    transcript: Vec<u8>,
}

/// Each part with its length, so that no two lists of parts give the same bytes.
fn joined(parts: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::new();
    for part in parts {
        out.extend((part.len() as u32).to_be_bytes());
        out.extend_from_slice(part);
    }
    out
}

impl<'a> Exchange<'a> {
    pub fn phone_half(&'a self, secret: &[u8]) -> Half<'a> {
        let (phone, machine) = self.names();
        let (state, message) = Spake2::start_a(&Password::new(secret), &phone, &machine);
        Half { exchange: self, side: Side::Phone, state, message }
    }

    pub fn machine_half(&'a self, secret: &[u8]) -> Half<'a> {
        let (phone, machine) = self.names();
        let (state, message) = Spake2::start_b(&Password::new(secret), &phone, &machine);
        Half { exchange: self, side: Side::Machine, state, message }
    }

    fn names(&self) -> (Identity, Identity) {
        let protocol = kr_wire::PAIR_ALPN;
        let label = self.label.as_bytes();
        let phone = joined(&[protocol, label, b"phone", self.phone.as_bytes()]);
        let machine = joined(&[protocol, label, b"machine", self.machine.as_bytes()]);
        (Identity::new(&phone), Identity::new(&machine))
    }
}

impl Half<'_> {
    /// Nothing if the other side's message is no message of the other side. A wrong code is not
    /// noticed here but by the proofs.
    pub fn finish(self, theirs: &[u8]) -> Option<Proofs> {
        let key = self.state.finish(theirs).ok()?;
        let (from_phone, from_machine) = match self.side {
            Side::Phone => (self.message.as_slice(), theirs),
            Side::Machine => (theirs, self.message.as_slice()),
        };
        let transcript = joined(&[
            kr_wire::PAIR_ALPN,
            self.exchange.label.as_bytes(),
            b"phone",
            self.exchange.phone.as_bytes(),
            b"machine",
            self.exchange.machine.as_bytes(),
            from_phone,
            from_machine,
        ]);
        Some(Proofs { key: hmac::Key::new(hmac::HMAC_SHA256, &key), transcript })
    }
}

impl Proofs {
    pub fn of_phone(&self) -> Vec<u8> {
        hmac::sign(&self.key, &self.said_by(b"phone")).as_ref().to_vec()
    }

    pub fn of_machine(&self) -> Vec<u8> {
        hmac::sign(&self.key, &self.said_by(b"machine")).as_ref().to_vec()
    }

    /// Compares in constant time.
    pub fn phone_is_right(&self, proof: &[u8]) -> bool {
        hmac::verify(&self.key, &self.said_by(b"phone"), proof).is_ok()
    }

    pub fn machine_is_right(&self, proof: &[u8]) -> bool {
        hmac::verify(&self.key, &self.said_by(b"machine"), proof).is_ok()
    }

    fn said_by(&self, side: &[u8]) -> Vec<u8> {
        joined(&[side, &self.transcript])
    }
}

#[cfg(test)]
mod tests {
    use super::Exchange;
    use iroh::SecretKey;

    fn id() -> iroh::EndpointId {
        SecretKey::generate().public()
    }

    /// Whether a phone and a machine that see these exchanges accept each other.
    fn agree(phone: &Exchange<'_>, code: &[u8], machine: &Exchange<'_>, other: &[u8]) -> bool {
        let (p, m) = (phone.phone_half(code), machine.machine_half(other));
        let (from_phone, from_machine) = (p.message.clone(), m.message.clone());
        let (p, m) = (p.finish(&from_machine).unwrap(), m.finish(&from_phone).unwrap());
        let phone_ok = m.phone_is_right(&p.of_phone());
        let machine_ok = p.machine_is_right(&m.of_machine());
        assert_eq!(phone_ok, machine_ok);
        // Neither proof works in the other direction.
        assert!(!m.phone_is_right(&m.of_machine()));
        assert!(!p.machine_is_right(&p.of_phone()));
        phone_ok
    }

    #[test]
    fn only_the_same_code_keys_and_label_agree() {
        let (phone, machine, other) = (id(), id(), id());
        let real = Exchange { label: "abc", phone, machine };
        assert!(agree(&real, b"abcdefgh", &real, b"abcdefgh"));
        assert!(!agree(&real, b"abcdefgh", &real, b"abcdefgj"));
        for seen in [
            Exchange { label: "abd", phone, machine },
            Exchange { label: "abc", phone: other, machine },
            Exchange { label: "abc", phone, machine: other },
            Exchange { label: "abc", phone: machine, machine: phone },
        ] {
            assert!(!agree(&real, b"abcdefgh", &seen, b"abcdefgh"));
        }
    }

    #[test]
    fn a_message_that_comes_back_is_refused() {
        let exchange = Exchange { label: "abc", phone: id(), machine: id() };
        let phone = exchange.phone_half(b"abcdefgh");
        let mirrored = phone.message.clone();
        assert!(phone.finish(&mirrored).is_none());
        assert!(exchange.machine_half(b"abcdefgh").finish(&[]).is_none());
    }
}
