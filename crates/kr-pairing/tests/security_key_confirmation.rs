//! Owner confirmations carried by an enrolled security key.
//!
//! A confirmation on the signer channel is a security key's signature over the confirmation's
//! signing transcript, with the authenticator's flags and counter beside it. The suite shows that
//! the proof's authenticator member stands exactly on that channel, that the two kinds of verifier
//! never serve each other's channels, that only presence (alone or with verification) is accepted,
//! and that a proof answers one request, once, and before its expiry.

use std::collections::BTreeSet;

use kr_crypto::keys::AuthorisationKeyPair;
use kr_crypto::security_key::{self, SoftwareSecurityKey};
use kr_crypto::sign::SigningTranscript;
use kr_pairing::PairingError;
use kr_pairing::confirm::{
    CONFIRMATION_LIFETIME_MS, HostEnrolment, Verifier, request_confirmation, sign_confirmation,
    verify_confirmation,
};
use kr_pairing::platform::TestClock;
use kr_protocol::ids::DeviceId;
use kr_protocol::pairing::{
    ConfirmationChannel, KeyPurpose, OWNER_CONFIRM_DOMAIN, OwnerConfirmationProof,
    OwnerConfirmationRequest, PRESENCE_APPLICATION, PRESENCE_ENROL_DOMAIN, PresenceApplication,
    PresenceSignerDeclaration, PresenceSignerLabel, SecurityKeyAlgorithm, SecurityKeyAuthenticator,
    SensitiveAction, key_id,
};
use kr_protocol::scalars::{Digest256, EndpointKey, Nonce256, Uuid};

/// An enrolled security key: the key that signs and what the host holds of it.
struct Enrolled {
    key: SoftwareSecurityKey,
    declaration: PresenceSignerDeclaration,
}

impl Enrolled {
    fn new(flags: u8, counter: u32) -> Self {
        let key = SoftwareSecurityKey::generate(PRESENCE_APPLICATION, flags, counter)
            .expect("a security key");
        let declaration = PresenceSignerDeclaration {
            algorithm: SecurityKeyAlgorithm::SkSshEd25519,
            public_key: *key.key().public(),
            application: PresenceApplication::new(PRESENCE_APPLICATION).expect("the application"),
            label: PresenceSignerLabel::new("Desk key").expect("a label"),
        };
        Self { key, declaration }
    }

    /// What the host verifies this key's proofs with.
    fn verifier(&self) -> Verifier {
        Verifier::SecurityKey {
            algorithm: self.declaration.algorithm,
            key: self.declaration.public_key,
            application: self.declaration.application.clone(),
        }
    }

    /// The key's proof for `request`, signed for `channel`, with the member it reported.
    fn proof(
        &self,
        request: &OwnerConfirmationRequest,
        channel: ConfirmationChannel,
    ) -> OwnerConfirmationProof {
        let transcript = SigningTranscript::from_canonical_bytes(
            OWNER_CONFIRM_DOMAIN,
            request.signing_input(channel).expect("a message"),
        )
        .expect("a transcript");
        let signature = self.key.sign(&transcript).expect("a signature");
        OwnerConfirmationProof {
            request: request.clone(),
            channel,
            signer_key_id: self.declaration.key_id(),
            signature: signature.signature,
            authenticator: Some(SecurityKeyAuthenticator {
                flags: signature.flags,
                counter: signature.counter,
            }),
        }
    }
}

fn request(clock: &TestClock) -> OwnerConfirmationRequest {
    request_confirmation(
        clock,
        SensitiveAction::ChangeHostAuthority,
        Digest256::from_bytes([1; 32]),
        None,
        BTreeSet::new(),
        DeviceId::new(Uuid::from_bytes([2; 16])),
        EndpointKey::from_bytes([3; 32]),
    )
    .expect("a challenge")
}

fn verify(
    clock: &TestClock,
    request: &OwnerConfirmationRequest,
    proof: &OwnerConfirmationProof,
    verifier: &Verifier,
) -> Result<(), PairingError> {
    verify_confirmation(clock, request, proof, verifier, HostEnrolment::Enrolled)
}

/// The authenticator member stands on the signer channel and nowhere else, in both directions, and
/// a proof that breaks the rule is refused before any signature is read.
#[test]
fn the_member_is_required_exactly_on_the_signer_channel() {
    let clock = TestClock::new();
    let request = request(&clock);

    // On the signer channel the member is present, and the proof verifies.
    let key = Enrolled::new(0x01, 7);
    let proof = key.proof(&request, ConfirmationChannel::EnrolledPresenceSigner);
    assert!(proof.authenticator.is_some());
    assert_eq!(verify(&clock, &request, &proof, &key.verifier()), Ok(()));

    // Without it the proof is refused as a confirmation that is not owed, not as a bad signature:
    // the rule fires before the signature is read.
    let mut missing = proof.clone();
    missing.authenticator = None;
    assert_eq!(
        verify(&clock, &request, &missing, &key.verifier()),
        Err(PairingError::OwnerConfirmationRequired)
    );

    // On a device channel there is no member, and the proof verifies.
    let device = AuthorisationKeyPair::generate().expect("a device key");
    let signed = sign_confirmation(&device, &request, ConfirmationChannel::PairedOwnerDevice)
        .expect("a proof");
    assert!(signed.authenticator.is_none());
    let device_verifier = Verifier::Key(*device.public());
    assert_eq!(verify(&clock, &request, &signed, &device_verifier), Ok(()));

    // A member on a device channel is refused although its signature is good: the signature does
    // not cover the member, so only the rule keeps a device proof from carrying one.
    let mut carrying = signed;
    carrying.authenticator = Some(SecurityKeyAuthenticator {
        flags: 0x01,
        counter: 7,
    });
    assert_eq!(
        verify(&clock, &request, &carrying, &device_verifier),
        Err(PairingError::OwnerConfirmationRequired)
    );
}

/// A security-key verifier serves the signer channel and no other, a key verifier serves every
/// other acceptable channel and not the signer channel, and neither is tried a second time.
#[test]
fn a_security_key_verifier_never_serves_a_device_channel_and_the_reverse() {
    let clock = TestClock::new();
    let request = request(&clock);
    let key = Enrolled::new(0x01, 1);

    // The key signs for each device channel with a good signature and its own identifier.
    for channel in [
        ConfirmationChannel::OwnerDevicePresence,
        ConfirmationChannel::PairedOwnerDevice,
        ConfirmationChannel::LocalBootstrapTerminal,
    ] {
        let proof = key.proof(&request, channel);
        assert_eq!(
            kr_pairing::confirm::verify_confirmation(
                &clock,
                &request,
                &proof,
                &key.verifier(),
                HostEnrolment::InitialBootstrap,
            ),
            Err(PairingError::OwnerConfirmationRequired),
            "{channel:?}"
        );
    }
    // The control: the same key and verifier on the signer channel.
    let proof = key.proof(&request, ConfirmationChannel::EnrolledPresenceSigner);
    assert_eq!(verify(&clock, &request, &proof, &key.verifier()), Ok(()));

    // A device key signs for the signer channel, with and without a member, and its own verifier
    // refuses it: the signature is good, so only the kind of verifier decides.
    let device = AuthorisationKeyPair::generate().expect("a device key");
    let device_verifier = Verifier::Key(*device.public());
    let signed = sign_confirmation(
        &device,
        &request,
        ConfirmationChannel::EnrolledPresenceSigner,
    )
    .expect("a proof");
    assert_eq!(
        signed.signer_key_id,
        key_id(KeyPurpose::Authorisation, device.public().as_bytes())
    );
    assert_eq!(
        verify(&clock, &request, &signed, &device_verifier),
        Err(PairingError::OwnerConfirmationRequired)
    );
    let mut with_member = signed;
    with_member.authenticator = Some(SecurityKeyAuthenticator {
        flags: 0x01,
        counter: 1,
    });
    assert_eq!(
        verify(&clock, &request, &with_member, &device_verifier),
        Err(PairingError::OwnerConfirmationRequired)
    );

    // The same device key, on the channel a device proof belongs to, verifies.
    let own = sign_confirmation(&device, &request, ConfirmationChannel::OwnerDevicePresence)
        .expect("a proof");
    assert_eq!(verify(&clock, &request, &own, &device_verifier), Ok(()));
}

/// Presence alone (0x01) or with verification (0x05) is accepted and every other flag byte is
/// refused, the backup and extension bits among them.
#[test]
fn flags_matrix() {
    let clock = TestClock::new();
    let request = request(&clock);
    let named = [
        (0x00_u8, false),
        (0x01, true),
        (0x04, false),
        (0x05, true),
        (0x41, false),
        (0x81, false),
        (0x09, false),
        (0x11, false),
    ];
    for (flags, accepted) in named {
        let key = Enrolled::new(flags, 3);
        let proof = key.proof(&request, ConfirmationChannel::EnrolledPresenceSigner);
        let result = verify(&clock, &request, &proof, &key.verifier());
        if accepted {
            assert_eq!(result, Ok(()), "flags {flags:#04x}");
        } else {
            assert_eq!(
                result,
                Err(PairingError::AuthenticationFailed),
                "flags {flags:#04x}"
            );
        }
    }

    // Every byte, and only those two.
    for flags in 0..=u8::MAX {
        let key = Enrolled::new(flags, 3);
        let proof = key.proof(&request, ConfirmationChannel::EnrolledPresenceSigner);
        let result = verify(&clock, &request, &proof, &key.verifier());
        assert_eq!(
            result.is_ok(),
            flags == 0x01 || flags == 0x05,
            "flags {flags:#04x}"
        );
    }

    // A flag byte changed after signing fails, as the verification flag added to presence does.
    let key = Enrolled::new(0x01, 3);
    let mut proof = key.proof(&request, ConfirmationChannel::EnrolledPresenceSigner);
    proof.authenticator = Some(SecurityKeyAuthenticator {
        flags: 0x05,
        counter: 3,
    });
    assert_eq!(
        verify(&clock, &request, &proof, &key.verifier()),
        Err(PairingError::AuthenticationFailed)
    );
}

/// A proof answers the request it was made for and nothing else, and only until that request
/// expires.
#[test]
fn a_proof_for_another_request_or_after_expiry_is_refused() {
    let clock = TestClock::new();
    let request_a = request(&clock);
    let request_b = {
        let mut other = request_a.clone();
        other.nonce = Nonce256::from_bytes([9; 32]);
        other
    };
    let key = Enrolled::new(0x05, 1);
    let proof = key.proof(&request_a, ConfirmationChannel::EnrolledPresenceSigner);
    assert_eq!(verify(&clock, &request_a, &proof, &key.verifier()), Ok(()));

    // Offered as the answer to another challenge: refused as another challenge's proof.
    assert_eq!(
        verify(&clock, &request_b, &proof, &key.verifier()),
        Err(PairingError::OwnerConfirmationRequired)
    );

    // The proof's own request swapped for the other one, signature kept: the request now matches,
    // and the signature, made over the first request, fails.
    let mut swapped = proof.clone();
    swapped.request = request_b.clone();
    assert_eq!(
        verify(&clock, &request_b, &swapped, &key.verifier()),
        Err(PairingError::AuthenticationFailed)
    );

    // The last moment before expiry still verifies; the moment of expiry does not.
    clock.advance(CONFIRMATION_LIFETIME_MS - 1);
    assert_eq!(verify(&clock, &request_a, &proof, &key.verifier()), Ok(()));
    clock.advance(1);
    assert_eq!(
        verify(&clock, &request_a, &proof, &key.verifier()),
        Err(PairingError::OwnerConfirmationRequired)
    );
}

/// The enrolment message and the confirmation message never verify across: a signature made for
/// the one is refused as the other, for the same request and the same key.
#[test]
fn an_enrolment_assertion_is_never_a_confirmation_and_the_reverse() {
    let clock = TestClock::new();
    let request = request(&clock);
    let key = Enrolled::new(0x01, 5);
    let enrol = SigningTranscript::from_canonical_bytes(
        PRESENCE_ENROL_DOMAIN,
        key.declaration
            .enrol_signing_input(&request)
            .expect("a message"),
    )
    .expect("a transcript");
    let enrolment = key.key.sign(&enrol).expect("a signature");
    let public = *key.key.key().public();

    // The assertion verifies as an assertion.
    assert_eq!(
        security_key::verify(
            &public,
            PRESENCE_APPLICATION,
            &enrol,
            enrolment.flags,
            enrolment.counter,
            &enrolment.signature,
        ),
        Ok(())
    );

    // It is not a confirmation: the member, the key identifier and the flags are right, and the
    // signature is over the other message.
    let mut as_confirmation = key.proof(&request, ConfirmationChannel::EnrolledPresenceSigner);
    as_confirmation.signature = enrolment.signature;
    assert_eq!(
        verify(&clock, &request, &as_confirmation, &key.verifier()),
        Err(PairingError::AuthenticationFailed)
    );

    // A confirmation is not an assertion.
    let confirmation = key.proof(&request, ConfirmationChannel::EnrolledPresenceSigner);
    let authenticator = confirmation.authenticator.expect("a member");
    assert!(
        security_key::verify(
            &public,
            PRESENCE_APPLICATION,
            &enrol,
            authenticator.flags,
            authenticator.counter,
            &confirmation.signature,
        )
        .is_err()
    );
}
