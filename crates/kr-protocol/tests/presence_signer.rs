//! The presence signer's protocol surface: the proof's optional authenticator member, the signer's
//! key identifier and the three methods that manage signers.

use kr_cbor::{CanonicalMap, CanonicalValue, Limits};
use kr_protocol::actor::ActorIngress;
use kr_protocol::authority::{ConfirmationRequirement, EffectClass, IdempotencyBehaviour};
use kr_protocol::ids::{ConfirmationId, DeviceId};
use kr_protocol::method::{Method, MethodGroup};
use kr_protocol::pairing::{
    ConfirmationChannel, KeyPurpose, OwnerConfirmationProof, OwnerConfirmationRequest,
    PRESENCE_APPLICATION, PRESENCE_ENROL_DOMAIN, PresenceApplication, PresenceSignerDeclaration,
    PresenceSignerLabel, SecurityKeyAlgorithm, SecurityKeyAuthenticator, SensitiveAction, key_id,
    presence_signer_key_id,
};
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::{
    AuthorisationKey, CanonicalSet, Digest256, EndpointKey, KeyId, Nonce256, Nullable, Signature64,
    TimestampMs, Uuid,
};
use kr_protocol::wire;

/// The bytes the proof below had before it could carry an authenticator, as the code before that
/// member encoded it. They are frozen: a host that stored such a proof reads it back unchanged.
const OLD_PROOF_HEX: &str = concat!(
    "a4676368616e6e656c7818656e726f6c6c65645f70726573656e63655f736967",
    "6e65726772657175657374a9656e6f6e63655820050505050505050505050505",
    "050505050505050505050505050505050505050566616374696f6e756368616e",
    "67655f686f73745f617574686f726974796d616374696f6e5f64696765737458",
    "2002020202020202020202020202020202020202020202020202020202020202",
    "026d657870697265735f61745f6d731903e86e686f73745f6465766963655f69",
    "6450030303030303030303030303030303036f636f6e6669726d6174696f6e5f",
    "696450010101010101010101010101010101017064657374696e6174696f6e5f",
    "6b657973f670686f73745f656e64706f696e745f696458200404040404040404",
    "0404040404040404040404040404040404040404040404047264657374696e61",
    "74696f6e5f72696768747380697369676e617475726558400707070707070707",
    "0707070707070707070707070707070707070707070707070707070707070707",
    "0707070707070707070707070707070707070707070707076d7369676e65725f",
    "6b65795f69645820060606060606060606060606060606060606060606060606",
    "0606060606060606",
);

/// The expected identifier of [`SIGNER_KEY`] under [`PRESENCE_APPLICATION`].
const SIGNER_KEY_ID_HEX: &str = "ab1a937ea826f1ada8ca4193bac2797abaf155cff054f962298129c9b29a966b";

const SIGNER_KEY: [u8; 32] = [0x5a; 32];

fn proof(authenticator: Option<SecurityKeyAuthenticator>) -> OwnerConfirmationProof {
    OwnerConfirmationProof {
        request: OwnerConfirmationRequest {
            confirmation_id: ConfirmationId::new(Uuid::from_bytes([1; 16])),
            action: SensitiveAction::ChangeHostAuthority,
            action_digest: Digest256::from_bytes([2; 32]),
            destination_keys: Nullable::null(),
            destination_rights: CanonicalSet::new(),
            host_device_id: DeviceId::new(Uuid::from_bytes([3; 16])),
            host_endpoint_id: EndpointKey::from_bytes([4; 32]),
            nonce: Nonce256::from_bytes([5; 32]),
            expires_at_ms: TimestampMs::new(1_000),
        },
        channel: ConfirmationChannel::EnrolledPresenceSigner,
        signer_key_id: KeyId::from_bytes([6; 32]),
        signature: Signature64::from_bytes([7; 64]),
        authenticator,
    }
}

fn authenticator() -> SecurityKeyAuthenticator {
    SecurityKeyAuthenticator {
        flags: 0x05,
        counter: 0x0102_0304,
    }
}

/// `value` with `entries` added to its top-level map.
fn with(value: &impl serde::Serialize, entries: &[(&str, CanonicalValue)]) -> CanonicalValue {
    let CanonicalValue::Map(map) = kr_cbor::to_canonical_value(value).expect("a value") else {
        unreachable!("a map");
    };
    let mut all = map.into_entries();
    all.extend(
        entries
            .iter()
            .map(|(key, value)| ((*key).to_owned(), value.clone())),
    );
    CanonicalValue::Map(CanonicalMap::from_entries(all).expect("distinct keys"))
}

/// The proof as a schema that predates the authenticator member declares it.
#[derive(Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct OlderProof {
    request: OwnerConfirmationRequest,
    channel: ConfirmationChannel,
    signer_key_id: KeyId,
    signature: Signature64,
}

/// A proof stored before the member existed decodes, and encodes to the bytes it was read from.
#[test]
fn an_old_proof_decodes_and_re_encodes_unchanged() {
    let bytes = hex::decode(OLD_PROOF_HEX).expect("hex");
    let decoded = wire::decode::<OwnerConfirmationProof>(&bytes, &Limits::DEFAULT);
    assert!(
        decoded.is_ok(),
        "a proof stored before the member is read: {decoded:?}"
    );
    let read = decoded.expect("read above");
    assert_eq!(read.authenticator, None);
    assert_eq!(read, proof(None));
    assert_eq!(kr_cbor::to_canonical_vec(&read).expect("bytes"), bytes);
    assert_eq!(
        kr_cbor::to_canonical_vec(&proof(None)).expect("bytes"),
        bytes
    );
}

/// A proof with no authenticator has no member for it on the wire, and one with an authenticator
/// carries exactly the two fields and reads back.
#[test]
fn the_member_is_absent_from_the_wire_when_unused() {
    let unused = kr_cbor::to_canonical_value(&proof(None)).expect("a value");
    let CanonicalValue::Map(unused) = unused else {
        unreachable!("a map");
    };
    assert_eq!(unused.get("authenticator"), None);
    assert_eq!(unused.len(), 4);

    let used = proof(Some(authenticator()));
    let bytes = kr_cbor::to_canonical_vec(&used).expect("bytes");
    assert_ne!(
        bytes,
        kr_cbor::to_canonical_vec(&proof(None)).expect("bytes")
    );
    let CanonicalValue::Map(member) = kr_cbor::to_canonical_value(&used).expect("a value") else {
        unreachable!("a map");
    };
    let Some(CanonicalValue::Map(member)) = member.get("authenticator") else {
        panic!("the member is on the wire when it is used");
    };
    assert_eq!(member.len(), 2);
    assert_eq!(
        member.get("flags"),
        Some(&CanonicalValue::integer(5).expect("in range"))
    );
    assert_eq!(
        member.get("counter"),
        Some(&CanonicalValue::integer(0x0102_0304).expect("in range"))
    );
    let read: OwnerConfirmationProof =
        wire::decode(&bytes, &Limits::DEFAULT).expect("a proof with its member");
    assert_eq!(read, used);

    // Both fields keep their widths: a flags byte past 255 and a counter past 32 bits are refused.
    for (flags, counter, what) in [(256_i128, 1_i128, "flags"), (5, 1_i128 << 32, "counter")] {
        let wide = CanonicalMap::from_entries([
            (
                "flags".to_owned(),
                CanonicalValue::integer(flags).expect("in range"),
            ),
            (
                "counter".to_owned(),
                CanonicalValue::integer(counter).expect("in range"),
            ),
        ])
        .expect("distinct keys");
        let refused = with(
            &proof(None),
            &[("authenticator", CanonicalValue::Map(wide))],
        );
        assert!(
            wire::from_value::<OwnerConfirmationProof>(&refused).is_err(),
            "{what} past its width"
        );
    }
}

/// An explicit null is not a second spelling of an absent member: the one encoding the type writes
/// has no member, so the null does not re-encode to itself and is refused.
#[test]
fn explicit_null_is_refused() {
    let nulled = with(&proof(None), &[("authenticator", CanonicalValue::Null)]);
    let bytes = kr_cbor::encode(&nulled);
    let refused = wire::decode::<OwnerConfirmationProof>(&bytes, &Limits::DEFAULT);
    assert!(refused.is_err(), "null is refused");
    let error = refused.expect_err("null is refused");
    assert_eq!(error.rule(), "non_canonical", "{error}");
    assert_eq!(wire::refusal_code(&error).as_str(), "INVALID_ARGUMENT");
    // The same proof with the member left out is read.
    let left_out = kr_cbor::to_canonical_value(&proof(None)).expect("a value");
    let read = wire::from_value::<OwnerConfirmationProof>(&left_out);
    assert_eq!(read.expect("the member left out"), proof(None));
}

/// The published schema says what the wire accepts: the member may be absent and is never null, so
/// a client type generated from it cannot hold a proof that the host refuses.
#[test]
fn the_schema_declares_the_member_optional_and_never_null() {
    let schema = kr_protocol::schema::schema_for::<OwnerConfirmationProof>();
    let member = &schema["properties"]["authenticator"];
    assert_eq!(
        member["$ref"], "#/$defs/SecurityKeyAuthenticator",
        "the member is the authenticator and nothing else: {member}"
    );
    for alternative in ["anyOf", "oneOf", "type"] {
        assert!(
            member.get(alternative).is_none(),
            "the member has no {alternative}, so it has no null arm: {member}"
        );
    }
    let required: Vec<&str> = schema["required"]
        .as_array()
        .expect("a required list")
        .iter()
        .map(|name| name.as_str().expect("a name"))
        .collect();
    assert_eq!(
        required,
        ["request", "channel", "signer_key_id", "signature"],
        "the member is not required"
    );
}

/// A receiver whose schema predates the member refuses a proof that carries it as a schema it does
/// not support, and never reads it as a proof with no authenticator.
#[test]
fn an_unknown_member_is_refused_by_an_older_schema() {
    let used = kr_cbor::to_canonical_value(&proof(Some(authenticator()))).expect("a value");
    let error = wire::from_value::<OlderProof>(&used).expect_err("refused by the older schema");
    assert_eq!(error.rule(), "unknown_field", "{error}");
    assert_eq!(wire::refusal_code(&error).as_str(), "UNSUPPORTED_SCHEMA");
    // The same schema reads a proof that does not carry it.
    let unused = kr_cbor::to_canonical_value(&proof(None)).expect("a value");
    assert!(wire::from_value::<OlderProof>(&unused).is_ok());
}

/// The signer's identifier is `SHA256(CBOR(["kr-presence-signer-id/1", algorithm, key,
/// application]))`: derived here from the bytes alone, and frozen.
#[test]
fn the_signer_key_id_vector() {
    let application = PresenceApplication::new(PRESENCE_APPLICATION).expect("the application");
    let id = presence_signer_key_id(
        SecurityKeyAlgorithm::SkSshEd25519,
        &SIGNER_KEY,
        &application,
    );

    let mut cbor = vec![0x84, 0x77];
    cbor.extend_from_slice(b"kr-presence-signer-id/1");
    cbor.extend_from_slice(&[0x78, 26]);
    cbor.extend_from_slice(b"sk-ssh-ed25519@openssh.com");
    cbor.extend_from_slice(&[0x58, 32]);
    cbor.extend_from_slice(&SIGNER_KEY);
    cbor.push(0x6d);
    cbor.extend_from_slice(b"ssh:kalareach");
    assert_eq!(id.as_bytes(), &kr_cbor::sha256(&cbor));
    assert_eq!(hex::encode(id.as_bytes()), SIGNER_KEY_ID_HEX);

    // The domain is inside the hash: the same 32 bytes as a device key, under any purpose, are
    // another identifier, and so is another key.
    for purpose in KeyPurpose::ALL {
        assert_ne!(id, key_id(purpose, &SIGNER_KEY), "{purpose:?}");
    }
    let mut other = SIGNER_KEY;
    other[31] ^= 1;
    assert_ne!(
        id,
        presence_signer_key_id(SecurityKeyAlgorithm::SkSshEd25519, &other, &application)
    );
}

/// The three methods are registered with the rows the design gives them.
#[test]
fn every_new_method_has_its_row() {
    let local = [ActorIngress::LocalIpc];
    let local_and_paired = [ActorIngress::LocalIpc, ActorIngress::PairedDevice];
    let rows: [(
        Method,
        &str,
        EffectClass,
        &[ActorIngress],
        ConfirmationRequirement,
    ); 3] = [
        (
            Method::OwnerSignerEnrol,
            "owner.signer.enrol",
            EffectClass::Write,
            &local,
            ConfirmationRequirement::Always,
        ),
        (
            Method::OwnerSignerList,
            "owner.signer.list",
            EffectClass::Read,
            &local_and_paired,
            ConfirmationRequirement::None,
        ),
        (
            Method::OwnerSignerRemove,
            "owner.signer.remove",
            EffectClass::Write,
            &local_and_paired,
            ConfirmationRequirement::None,
        ),
    ];
    for (method, name, effect, ingress, confirmation) in rows {
        let entry = method.entry();
        assert_eq!(entry.name, name);
        assert_eq!(Method::from_wire(name), Some(method));
        assert_eq!(entry.group, MethodGroup::OwnerConfirmation, "{name}");
        assert_eq!(entry.effect, effect, "{name}");
        assert_eq!(entry.ingress, ingress, "{name}");
        assert_eq!(entry.confirmation, confirmation, "{name}");
        assert_eq!(
            entry.unconditional_rights().collect::<Vec<ActionRight>>(),
            vec![ActionRight::HostManage],
            "{name} asks for host management and nothing else"
        );
        let idempotency = if effect == EffectClass::Read {
            IdempotencyBehaviour::IdempotentRead
        } else {
            IdempotencyBehaviour::ActionDeduplicated
        };
        assert_eq!(entry.idempotency, idempotency, "{name}");
        // The signer methods are held on an exclusively managed host, on purpose.
        assert!(
            !kr_protocol::method::LOCAL_RECOVERY.contains(&method),
            "{name} is not a recovery method"
        );
    }
    assert_eq!(Method::ALL.len(), kr_protocol::method::REGISTRY.len());
}

/// The enrolment message is `CBOR(["kr-signer-enrol/1", request, declaration])`, one definition for
/// the host and the owner's computer, and it is not the confirmation message for the same request:
/// the domain is the first element of each, so a signature over the one is never one over the other.
#[test]
fn the_enrolment_message_is_one_definition_and_differs_from_the_confirmation_message() {
    let request = proof(None).request;
    let declaration = PresenceSignerDeclaration {
        algorithm: SecurityKeyAlgorithm::SkSshEd25519,
        public_key: AuthorisationKey::from_bytes(SIGNER_KEY),
        application: PresenceApplication::new(PRESENCE_APPLICATION).expect("the application"),
        label: PresenceSignerLabel::new("Desk key").expect("a label"),
    };
    let enrolment = declaration
        .enrol_signing_input(&request)
        .expect("a message");
    let confirmation = request
        .signing_input(ConfirmationChannel::EnrolledPresenceSigner)
        .expect("a message");

    // Built here from the parts: an array of three, the domain first.
    let expected = kr_cbor::encode(&CanonicalValue::Array(vec![
        CanonicalValue::text(PRESENCE_ENROL_DOMAIN),
        kr_cbor::to_canonical_value(&request).expect("the request"),
        kr_cbor::to_canonical_value(&declaration).expect("the declaration"),
    ]));
    assert_eq!(enrolment, expected);
    assert_eq!(enrolment[..2], [0x83, 0x71]);
    assert_eq!(&enrolment[2..19], b"kr-signer-enrol/1");
    assert_eq!(PRESENCE_ENROL_DOMAIN, "kr-signer-enrol/1");

    // Not the confirmation's message: another domain first, and another length.
    assert_ne!(enrolment, confirmation);
    assert_ne!(enrolment[..19], confirmation[..19]);

    // The declaration is inside it: another key, application text or label is another message.
    let mut other = declaration.clone();
    other.public_key = AuthorisationKey::from_bytes([0x5b; 32]);
    assert_ne!(
        enrolment,
        other.enrol_signing_input(&request).expect("a message")
    );
    let mut other = declaration.clone();
    other.label = PresenceSignerLabel::new("Another key").expect("a label");
    assert_ne!(
        enrolment,
        other.enrol_signing_input(&request).expect("a message")
    );

    // So is the request: one bit of its nonce.
    let mut other = request.clone();
    other.nonce = Nonce256::from_bytes([6; 32]);
    assert_ne!(
        enrolment,
        declaration.enrol_signing_input(&other).expect("a message")
    );
}
