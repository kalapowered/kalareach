//! The enrolled presence signer's store: the registry step that adds it, the one live row a key
//! may hold, and the rows a build that wrote the schema before it left.
//!
//! Every test here writes a real registry database on the internal disk and reads it back through
//! a second connection, which is what a restarted daemon does.
//!
//! | Row | What proves it |
//! | --- | --- |
//! | KR-REQ-10.52 | every test here |

use std::path::Path;
use std::sync::Arc;

use kr_controller::registry::{Registry, SCHEMA_VERSION};
use kr_controller::service::net::devices::DeviceDirectory;
use kr_controller::service::net::invitations::{
    ActionSubject, InvitationRows, PairingAction, prepare,
};
use kr_controller::service::net::lifetimes::GrantLifetimes;
use kr_controller::service::net::owner::Caller;
use kr_controller::service::net::signers::{Enrolled, NewSigner, Removal, SignerRows};
use kr_ipc::clock::ManualSharedClock;
use kr_pairing::platform::{InvitationStore as _, PairingCommitment};
use kr_protocol::confirmation::ConfirmationDisplay;
use kr_protocol::grant::Grant;
use kr_protocol::ids::{
    ActionId, ActorId, AttemptId, ConfirmationId, DeviceId, EnvironmentId, InvitationId,
    PresenceSignerId,
};
use kr_protocol::pairing::{
    ClientBundle, ConfirmationChannel, DevicePublicKeys, OwnerConfirmationProof,
    PRESENCE_APPLICATION, PresenceApplication, PresenceAssertion, PresenceSignerDeclaration,
    PresenceSignerLabel, ProposedGrant, SecurityKeyAlgorithm, SecurityKeyAuthenticator,
};
use kr_protocol::scalars::{AuthorisationKey, Digest256, Nullable, Signature64, TimestampMs, Uuid};
use kr_transport::clock::ManualClock;

/// The schema version the build before this one wrote.
const THE_BASES_VERSION: i64 = 25;

/// A proof as the build before this one stored it, in the bytes it stored: it has no member for an
/// authenticator. The same bytes the protocol's own case reads, frozen.
const BASE_PROOF_HEX: &str = concat!(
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

/// The device whose answer the planted row holds. The build before this one wrote the device of
/// each device answer into `signer_device_id`, beside the actor in `answered_by`.
const ANSWERING_DEVICE: [u8; 16] = [0x31; 16];

/// The proof above as the build before this one stored the answer of a paired owner device. That
/// build accepted answers through three channels: the bootstrap terminal, owner device presence
/// and a paired owner device. This is the last: the same bytes with the one text that names the
/// channel exchanged, and every other byte as it was.
fn base_device_proof() -> Vec<u8> {
    let signer_channel = [&[0x78_u8, 0x18][..], b"enrolled_presence_signer"].concat();
    let device_channel = [&[0x73_u8][..], b"paired_owner_device"].concat();
    let bytes = from_hex(BASE_PROOF_HEX);
    let mut at = bytes
        .windows(signer_channel.len())
        .enumerate()
        .filter(|(_, window)| *window == signer_channel.as_slice())
        .map(|(at, _)| at);
    let (Some(found), None) = (at.next(), at.next()) else {
        panic!("the frozen proof names its channel once");
    };
    [
        &bytes[..found],
        device_channel.as_slice(),
        &bytes[found + signer_channel.len()..],
    ]
    .concat()
}

/// The invitation the earlier commitment row is.
const INVITATION: [u8; 16] = [0x11; 16];

fn environment() -> EnvironmentId {
    EnvironmentId::new(Uuid::from_bytes([7; 16]))
}

/// A commitment as the host stores it.
#[derive(serde::Serialize, serde::Deserialize)]
struct Commitment {
    invitation_id: InvitationId,
    attempt_id: AttemptId,
    device_id: DeviceId,
    grant: Grant,
    client_keys: DevicePublicKeys,
    client_bundle: Nullable<ClientBundle>,
    proposed_grant: ProposedGrant,
    verification_value: String,
    owner_confirmation: OwnerConfirmationProof,
    committed_at_ms: TimestampMs,
}

impl Commitment {
    fn of(commitment: PairingCommitment) -> Self {
        Self {
            invitation_id: commitment.invitation_id,
            attempt_id: commitment.attempt_id,
            device_id: commitment.device_id,
            grant: commitment.grant,
            client_keys: commitment.client_keys,
            client_bundle: Nullable(commitment.client_bundle),
            proposed_grant: commitment.proposed_grant,
            verification_value: commitment.verification_value,
            owner_confirmation: commitment.owner_confirmation,
            committed_at_ms: commitment.committed_at_ms,
        }
    }
}

/// The commitment an earlier build stored for the pairing of invitation `1111...`: its proof is one
/// that holds no authenticator.
fn earlier_commitment() -> Vec<u8> {
    let rows: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/earlier-rows/rows.json"))
            .expect("the earlier rows");
    from_hex(
        rows["pairing_commitments.commitment"]["empty"]
            .as_str()
            .expect("the row that names nothing"),
    )
}

fn from_hex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).expect("hexadecimal"))
        .collect()
}

fn lifetimes(directory: &Arc<DeviceDirectory>) -> Arc<GrantLifetimes> {
    Arc::new(GrantLifetimes::new(
        Arc::clone(directory),
        Arc::new(ManualClock::new()),
        Arc::new(ManualSharedClock::new()),
        kr_ipc::identity::boot_identity().expect("a boot identity"),
        kr_controller::service::WallClock::system(),
        Arc::new(kr_controller::grants::policy::UtcFloor::default()),
    ))
}

/// Opens the database the way a daemon does after its registry: the device directory, the pairing
/// tables and the two handles on them.
fn open_rows(path: &Path) -> (Arc<DeviceDirectory>, InvitationRows, SignerRows) {
    let directory = Arc::new(DeviceDirectory::open(path).expect("the registry database opens"));
    prepare(&directory).expect("the pairing tables exist");
    let invitations = InvitationRows::new(
        Arc::clone(&directory),
        lifetimes(&directory),
        Arc::default(),
    );
    let signers = SignerRows::new(Arc::clone(&directory));
    (directory, invitations, signers)
}

fn connection(path: &Path) -> rusqlite::Connection {
    rusqlite::Connection::open(path).expect("the registry opens")
}

fn recorded_version(path: &Path) -> i64 {
    connection(path)
        .query_row("SELECT version FROM schema_version", [], |row| row.get(0))
        .expect("a version")
}

/// Puts the file back to the shape the build before this one left: no table for presence signers,
/// no column that binds an answer to one, and the version that build wrote.
fn leave_at_the_base(path: &Path) {
    let connection = connection(path);
    connection
        .execute_batch("DROP TABLE IF EXISTS presence_signers;")
        .expect("the table goes");
    if column_present(path, "owner_confirmations", "signer_row_id") {
        connection
            .execute_batch("ALTER TABLE owner_confirmations DROP COLUMN signer_row_id;")
            .expect("the column goes");
    }
    connection
        .execute(
            "UPDATE schema_version SET version = ?1",
            [THE_BASES_VERSION],
        )
        .expect("the version");
}

fn column_present(path: &Path, table: &str, column: &str) -> bool {
    let found: i64 = connection(path)
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info(?1) WHERE name = ?2",
            [table, column],
            |row| row.get(0),
        )
        .expect("the columns");
    found > 0
}

fn object_present(path: &Path, kind: &str, name: &str) -> bool {
    let found: i64 = connection(path)
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = ?1 AND name = ?2",
            [kind, name],
            |row| row.get(0),
        )
        .expect("the schema");
    found > 0
}

fn declaration(key: u8, label: &str) -> PresenceSignerDeclaration {
    PresenceSignerDeclaration {
        algorithm: SecurityKeyAlgorithm::SkSshEd25519,
        public_key: AuthorisationKey::from_bytes([key; 32]),
        application: PresenceApplication::new(PRESENCE_APPLICATION).expect("the application"),
        label: PresenceSignerLabel::new(label).expect("a label"),
    }
}

fn assertion() -> PresenceAssertion {
    PresenceAssertion {
        authenticator: SecurityKeyAuthenticator {
            flags: 0x05,
            counter: 9,
        },
        signature: Signature64::from_bytes([9; 64]),
    }
}

fn signer_id(byte: u8) -> PresenceSignerId {
    PresenceSignerId::new(Uuid::from_bytes([byte; 16]))
}

fn enrolment<'a>(
    byte: u8,
    declaration: &'a PresenceSignerDeclaration,
    assertion: &'a PresenceAssertion,
    at: u64,
) -> NewSigner<'a> {
    NewSigner {
        signer_id: signer_id(byte),
        declaration,
        enrolling_confirmation_id: ConfirmationId::new(Uuid::from_bytes([byte; 16])),
        assertion,
        enrolled_at: TimestampMs::new(at),
    }
}

/// A row written straight into the table under `signer`, which the table's own rules alone judge.
fn insert_row(path: &Path, signer: &NewSigner<'_>) -> Result<usize, rusqlite::Error> {
    connection(path).execute(
        "INSERT INTO presence_signers (signer_id, key_id, algorithm, public_key, application,
             label, enrolling_confirmation_id, enrol_assertion, enrolled_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, x'00', 1)",
        rusqlite::params![
            signer.signer_id.get().as_bytes().as_slice(),
            signer.declaration.key_id().as_bytes().as_slice(),
            signer.declaration.algorithm.as_str(),
            signer.declaration.public_key.as_bytes().as_slice(),
            signer.declaration.application.as_str(),
            signer.declaration.label.as_str(),
            signer.enrolling_confirmation_id.get().as_bytes().as_slice(),
        ],
    )
}

/// The device an answer is bound to, as the file holds it.
fn answering_device_of(path: &Path, confirmation: ConfirmationId) -> Option<Vec<u8>> {
    connection(path)
        .query_row(
            "SELECT signer_device_id FROM owner_confirmations WHERE confirmation_id = ?1",
            [confirmation.get().as_bytes().as_slice()],
            |row| row.get(0),
        )
        .expect("the answer's device column")
}

/// The signer row an answer is bound to, as the file holds it.
fn signer_row_of(path: &Path, confirmation: ConfirmationId) -> Option<Vec<u8>> {
    connection(path)
        .query_row(
            "SELECT signer_row_id FROM owner_confirmations WHERE confirmation_id = ?1",
            [confirmation.get().as_bytes().as_slice()],
            |row| row.get(0),
        )
        .expect("the answer's signer row column")
}

fn rows_held(path: &Path) -> i64 {
    connection(path)
        .query_row("SELECT COUNT(*) FROM presence_signers", [], |row| {
            row.get(0)
        })
        .expect("a count")
}

/// What a registry written by the build before this one holds, read back by this one: the stored
/// proof of a paired owner device's answer (one of the three channels that build accepted answers
/// through; it bound the answer to its device in `signer_device_id` and had no signer row to
/// name), the commitment that embeds one and the answer kept for a request. The file is this
/// build's own with the signer table and the signer-row column dropped and the version put back,
/// and the rows are planted in the shapes that build wrote. The step that brings the file forward
/// rewrites none of them, each reads as it was, each encodes to the bytes it was read from, the
/// answer stays bound to its device, and it names no signer row.
#[test]
fn a_registry_written_at_the_base_reads_back_unchanged() {
    let temp = tempfile::tempdir().expect("a directory on the internal disk");
    let path = temp.path().join("registry.db");
    drop(Registry::open(&path, environment()).expect("a registry"));

    let base_proof = base_device_proof();
    let proof: OwnerConfirmationProof =
        kr_cbor::from_canonical_slice(&base_proof, &kr_cbor::Limits::DEFAULT)
            .expect("this build reads a proof that holds no authenticator");
    let actor = ActorId::new("owner-device").expect("an actor");
    let action = PairingAction {
        actor: actor.clone(),
        action_id: ActionId::new(Uuid::from_bytes([0x21; 16])),
        digest: Digest256::from_bytes([0x22; 32]),
        subject: ActionSubject::Requested(Box::new(proof.request.clone())),
    };
    {
        let (_directory, invitations, _signers) = open_rows(&path);
        invitations
            .record_requested(
                &action,
                &Caller::local(actor.clone()).landed_for_ever(),
                &ConfirmationDisplay::EstablishClock,
            )
            .expect("the answer kept for the request");
    }
    leave_at_the_base(&path);
    let earlier = earlier_commitment();
    {
        let connection = connection(&path);
        connection
            .execute(
                "INSERT INTO owner_confirmations (confirmation_id, action, action_digest, request,
                     channel, signer_key_id, answered_at_ms, answered_by, proof, signer_device_id)
                 VALUES (?1, 'change_host_authority', ?2, ?3, 'paired_owner_device', ?4, 10,
                     'owner-device', ?5, ?6)",
                rusqlite::params![
                    proof.request.confirmation_id.get().as_bytes().as_slice(),
                    proof.request.action_digest.as_bytes().as_slice(),
                    kr_cbor::to_canonical_vec(&proof.request).expect("encodes"),
                    proof.signer_key_id.as_bytes().as_slice(),
                    base_proof,
                    ANSWERING_DEVICE.as_slice(),
                ],
            )
            .expect("the stored proof");
        connection
            .execute(
                "INSERT INTO pairing_commitments (invitation_id, commitment) VALUES (?1, ?2)",
                rusqlite::params![INVITATION.as_slice(), earlier],
            )
            .expect("the stored commitment");
    }
    let held = |path: &Path| -> Vec<Vec<u8>> {
        let connection = connection(path);
        vec![
            connection
                .query_row(
                    "SELECT proof FROM owner_confirmations WHERE confirmation_id = ?1",
                    [proof.request.confirmation_id.get().as_bytes().as_slice()],
                    |row| row.get(0),
                )
                .expect("the stored proof is there"),
            connection
                .query_row(
                    "SELECT commitment FROM pairing_commitments WHERE invitation_id = ?1",
                    [INVITATION.as_slice()],
                    |row| row.get(0),
                )
                .expect("the stored commitment is there"),
            connection
                .query_row(
                    "SELECT subject FROM pairing_actions WHERE actor = ?1 AND action_id = ?2",
                    rusqlite::params![actor.as_str(), action.action_id.get().as_bytes().as_slice()],
                    |row| row.get(0),
                )
                .expect("the kept answer is there"),
        ]
    };
    let before = held(&path);
    assert_eq!(before[0], base_proof);
    assert_eq!(before[1], earlier);
    assert_eq!(recorded_version(&path), THE_BASES_VERSION);
    assert!(!object_present(&path, "table", "presence_signers"));
    assert!(!column_present(
        &path,
        "owner_confirmations",
        "signer_row_id"
    ));
    let confirmation = proof.request.confirmation_id;
    assert_eq!(
        answering_device_of(&path, confirmation),
        Some(ANSWERING_DEVICE.to_vec()),
        "the planted answer is bound to its device"
    );

    drop(Registry::open(&path, environment()).expect("brought forward"));

    assert_eq!(recorded_version(&path), SCHEMA_VERSION);
    assert!(object_present(&path, "table", "presence_signers"));
    assert!(column_present(
        &path,
        "owner_confirmations",
        "signer_row_id"
    ));
    assert_eq!(held(&path), before, "no row was rewritten");
    assert_eq!(
        answering_device_of(&path, confirmation),
        Some(ANSWERING_DEVICE.to_vec()),
        "the step leaves the answer bound to its device"
    );
    assert_eq!(
        signer_row_of(&path, confirmation),
        None,
        "the new column names no signer row for an answer the earlier build wrote"
    );
    let (_directory, invitations, _signers) = open_rows(&path);
    let accepted = invitations
        .acceptance(proof.request.confirmation_id)
        .expect("readable")
        .expect("the stored proof");
    assert_eq!(accepted.proof, proof);
    assert_eq!(accepted.channel, "paired_owner_device");
    assert_eq!(
        accepted.proof.channel,
        ConfirmationChannel::PairedOwnerDevice
    );
    assert_eq!(accepted.proof.authenticator, None);
    assert_eq!(
        kr_cbor::to_canonical_vec(&accepted.proof).expect("encodes"),
        base_proof
    );
    let committed = invitations
        .commitment(InvitationId::new(Uuid::from_bytes(INVITATION)))
        .expect("readable")
        .expect("the stored commitment");
    assert_eq!(
        kr_cbor::to_canonical_vec(&Commitment::of(committed)).expect("encodes"),
        earlier
    );
    assert_eq!(
        invitations
            .action(&actor, action.action_id)
            .expect("readable"),
        Some(action)
    );
}

/// KR-REQ-10.52: a key has one live row. A second enrolment of it answers with the row that
/// stands, and a second live row written into the table is refused by the table itself.
#[test]
fn a_second_live_row_for_one_key_is_refused() {
    let temp = tempfile::tempdir().expect("a directory on the internal disk");
    let path = temp.path().join("registry.db");
    drop(Registry::open(&path, environment()).expect("a registry"));
    let (_directory, _invitations, signers) = open_rows(&path);
    let key = declaration(0x5a, "Desk key");
    let proof = assertion();

    assert_eq!(
        signers
            .enrol(&enrolment(1, &key, &proof, 100))
            .expect("enrols"),
        Enrolled::New
    );
    let renamed = declaration(0x5a, "Another label");
    assert_eq!(
        signers
            .enrol(&enrolment(2, &renamed, &proof, 200))
            .expect("answers"),
        Enrolled::AlreadyLive(signer_id(1))
    );
    let listed = signers.list().expect("lists");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].signer_id, signer_id(1));
    assert_eq!(listed[0].declaration, key);
    assert_eq!(rows_held(&path), 1);

    // The statement checks first; the index is what holds when something else writes the table.
    let refused = insert_row(&path, &enrolment(3, &renamed, &proof, 300))
        .expect_err("a second live row for the key");
    assert!(refused.to_string().contains("UNIQUE"), "{refused}");
    assert_eq!(rows_held(&path), 1);

    let other = declaration(0x5b, "Spare key");
    assert_eq!(
        signers
            .enrol(&enrolment(4, &other, &proof, 400))
            .expect("another key enrols"),
        Enrolled::New
    );
    assert_eq!(signers.list().expect("lists").len(), 2);
}

/// KR-REQ-10.52: removing a signer keeps its row and ends it, and enrolling the same key again
/// makes a new row under a new signer identifier, so the identifier of the ended row does not
/// stand again, now and after the key is back. Nothing binds an answer to a signer row yet, so
/// the case does not try one.
#[test]
fn removal_keeps_a_tombstone_and_a_second_enrolment_is_a_new_row_under_a_new_identifier() {
    let temp = tempfile::tempdir().expect("a directory on the internal disk");
    let path = temp.path().join("registry.db");
    drop(Registry::open(&path, environment()).expect("a registry"));
    let (_directory, _invitations, signers) = open_rows(&path);
    let key = declaration(0x5a, "Desk key");
    let proof = assertion();
    let by = ActorId::new("owner-device").expect("an actor");
    let ended = |path: &Path, byte: u8| -> (Option<i64>, Option<String>) {
        connection(path)
            .query_row(
                "SELECT removed_at_ms, removed_by FROM presence_signers WHERE signer_id = ?1",
                [[byte; 16].as_slice()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("the row is there")
    };

    assert_eq!(
        signers
            .enrol(&enrolment(1, &key, &proof, 100))
            .expect("enrols"),
        Enrolled::New
    );
    assert!(signers.live(signer_id(1)).expect("reads").is_some());
    assert_eq!(ended(&path, 1), (None, None));

    assert_eq!(
        signers
            .remove(signer_id(1), &by, TimestampMs::new(300))
            .expect("removes"),
        Removal::Removed
    );
    assert_eq!(rows_held(&path), 1, "the row stays");
    assert_eq!(
        ended(&path, 1),
        (Some(300), Some("owner-device".to_owned()))
    );
    assert_eq!(signers.live(signer_id(1)).expect("reads"), None);
    assert!(signers.list().expect("lists").is_empty());
    assert_eq!(
        signers
            .remove(signer_id(1), &by, TimestampMs::new(400))
            .expect("answers"),
        Removal::NotLive,
        "a removed signer is not removed twice"
    );
    assert_eq!(
        ended(&path, 1),
        (Some(300), Some("owner-device".to_owned()))
    );

    assert_eq!(
        signers
            .enrol(&enrolment(2, &key, &proof, 500))
            .expect("the same key enrols again"),
        Enrolled::New
    );
    assert_eq!(rows_held(&path), 2, "a new row, beside the old one");
    assert_eq!(
        signers.live(signer_id(1)).expect("reads"),
        None,
        "the old signer does not stand again"
    );
    assert_eq!(
        ended(&path, 1),
        (Some(300), Some("owner-device".to_owned()))
    );
    assert_eq!(ended(&path, 2), (None, None));
    let listed = signers.list().expect("lists");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].signer_id, signer_id(2));
    assert_eq!(listed[0].key_id, key.key_id());
}
