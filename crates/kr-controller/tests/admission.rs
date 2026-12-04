//! Create admission: the limit, the idempotent create token, and display-number allocation.
//!
//! Every one of these happens before a worker exists, which is the point: a host that refused a
//! session after spawning one would have a shell nobody asked for.

use kr_controller::error::ControllerError;
use kr_controller::registry::{LaunchPhase, Registry};
use kr_protocol::ids::{ActorId, AuthorityRevision};
use kr_protocol::scalars::{Digest256, TimestampMs};

fn actor(name: &str) -> ActorId {
    ActorId::new(name).expect("a principal")
}

fn digest(byte: u8) -> Digest256 {
    Digest256::from_bytes([byte; 32])
}

/// The recorded create request. Its contents do not matter here; that it is recorded does.
fn intent() -> Vec<u8> {
    vec![0xa0]
}

fn registry() -> (kr_ipc::testing::TempHost, Registry) {
    let host = kr_ipc::testing::TempHost::create();
    let registry = Registry::open(
        host.environment().registry_database(),
        host.environment_id(),
    )
    .expect("opens the registry");
    (host, registry)
}

/// KR-REQ-07.07, KR-REQ-24.05: the create is reserved durably, with the actor, the token and the
/// payload digest, and a retry of the same intent resolves to the same reservation, also after the
/// registry is opened again, so no retry allocates a second session.
#[test]
fn a_repeated_create_token_resolves_to_the_same_reservation() {
    let (host, mut registry) = registry();
    let token = kr_ipc::new_uuid();
    let first = registry
        .reserve(
            &actor("local:501"),
            token,
            digest(1),
            &intent(),
            TimestampMs::new(1),
        )
        .expect("reserves");
    assert!(!first.deduplicated);
    let second = registry
        .reserve(
            &actor("local:501"),
            token,
            digest(1),
            &intent(),
            TimestampMs::new(2),
        )
        .expect("resolves to the same intent");
    assert!(second.deduplicated);
    assert_eq!(second.reservation, first.reservation);
    assert_eq!(
        registry.occupancy().expect("counts"),
        1,
        "one session, not two"
    );

    // The reservation is on disk before anything is launched, so a daemon that opens the registry
    // afterwards, as one restarting does, resolves the same retry to the same reservation.
    drop(registry);
    let mut reopened = Registry::open(
        host.environment().registry_database(),
        host.environment_id(),
    )
    .expect("reopens the registry");
    let after = reopened
        .reserve(
            &actor("local:501"),
            token,
            digest(1),
            &intent(),
            TimestampMs::new(3),
        )
        .expect("resolves to the same intent");
    assert!(after.deduplicated);
    assert_eq!(after.reservation, first.reservation);
    assert_eq!(reopened.occupancy().expect("counts"), 1);
}

#[test]
fn the_same_token_with_a_different_payload_is_refused() {
    let (_host, mut registry) = registry();
    let token = kr_ipc::new_uuid();
    registry
        .reserve(
            &actor("local:501"),
            token,
            digest(1),
            &intent(),
            TimestampMs::new(1),
        )
        .expect("reserves");
    let error = registry
        .reserve(
            &actor("local:501"),
            token,
            digest(2),
            &intent(),
            TimestampMs::new(2),
        )
        .expect_err("refuses");
    assert!(matches!(error, ControllerError::IdConflict { .. }));
    assert_eq!(registry.occupancy().expect("counts"), 1);
}

#[test]
fn the_same_token_from_another_actor_is_a_different_intent() {
    let (_host, mut registry) = registry();
    let token = kr_ipc::new_uuid();
    let first = registry
        .reserve(
            &actor("local:501"),
            token,
            digest(1),
            &intent(),
            TimestampMs::new(1),
        )
        .expect("reserves");
    let second = registry
        .reserve(
            &actor("local:502"),
            token,
            digest(1),
            &intent(),
            TimestampMs::new(2),
        )
        .expect("reserves");
    assert!(!second.deduplicated);
    assert_ne!(second.reservation.session_id, first.reservation.session_id);
}

/// KR-REQ-06.02: every new execution is given a new random session identifier. No create reuses
/// one, even when the same actor sends the same request again under a new create token.
#[test]
fn every_new_execution_is_given_a_new_session_identifier() {
    let (_host, mut registry) = registry();
    let mut seen = std::collections::BTreeSet::new();
    for _ in 0..8 {
        let admission = registry
            .reserve(
                &actor("local:501"),
                kr_ipc::new_uuid(),
                digest(7),
                &intent(),
                TimestampMs::new(1),
            )
            .expect("reserves");
        assert!(!admission.deduplicated);
        assert_eq!(admission.reservation.session_id.get().version(), 4);
        assert!(
            seen.insert(admission.reservation.session_id),
            "a new execution reused a session identifier"
        );
    }
}

/// KR-REQ-07.14: an environment admits 128 live or creating sessions unless its owner sets another
/// limit, refuses past the limit with `SESSION_LIMIT` before anything is reserved, and never evicts
/// a session to make room.
#[test]
fn the_limit_refuses_before_anything_is_spawned_and_never_evicts() {
    let (_host, mut registry) = registry();
    assert_eq!(
        kr_protocol::limits::DEFAULT_MAX_SESSIONS_PER_ENVIRONMENT,
        128
    );
    assert_eq!(
        registry.session_limit().expect("reads the limit"),
        128,
        "a new environment starts at the default"
    );
    registry.set_session_limit(3).expect("sets the limit");
    let mut reserved = Vec::new();
    for _ in 0..3 {
        let admission = registry
            .reserve(
                &actor("local:501"),
                kr_ipc::new_uuid(),
                digest(9),
                &intent(),
                TimestampMs::new(1),
            )
            .expect("reserves");
        reserved.push(admission.reservation);
    }
    let error = registry
        .reserve(
            &actor("local:501"),
            kr_ipc::new_uuid(),
            digest(9),
            &intent(),
            TimestampMs::new(2),
        )
        .expect_err("refuses");
    assert_eq!(
        error.code(),
        kr_protocol::error::ErrorCode::SessionLimit,
        "the refusal a caller is given is SESSION_LIMIT"
    );
    match error {
        ControllerError::SessionLimit { live, limit, .. } => {
            assert_eq!(live, 3);
            assert_eq!(limit, 3);
        }
        other => panic!("the limit is named: {other}"),
    }
    // Nothing was evicted to make room.
    assert_eq!(registry.occupancy().expect("counts"), 3);

    // Closing one releases the capacity it held.
    registry
        .set_phase(reserved[0].reservation_id, LaunchPhase::Closed)
        .expect("closes");
    assert_eq!(registry.occupancy().expect("counts"), 2);
    registry
        .reserve(
            &actor("local:501"),
            kr_ipc::new_uuid(),
            digest(9),
            &intent(),
            TimestampMs::new(3),
        )
        .expect("the freed capacity is usable");
}

/// KR-REQ-07.48: display numbers are allocated in increasing order within an environment and never
/// reused, also after the registry is opened again, while each session's true identity is its
/// protocol UUID.
#[test]
fn display_numbers_increase_and_are_never_reused() {
    let (host, mut registry) = registry();
    let mut reservations = Vec::new();
    for _ in 0..4 {
        let admission = registry
            .reserve(
                &actor("local:501"),
                kr_ipc::new_uuid(),
                digest(3),
                &intent(),
                TimestampMs::new(1),
            )
            .expect("reserves");
        reservations.push(admission.reservation);
    }
    let numbers: Vec<u64> = reservations
        .iter()
        .map(|reservation| reservation.display_number.get())
        .collect();
    assert_eq!(numbers, vec![1, 2, 3, 4]);

    // Closing the highest one does not hand its number back.
    registry
        .set_phase(reservations[3].reservation_id, LaunchPhase::Closed)
        .expect("closes");
    let next = registry
        .reserve(
            &actor("local:501"),
            kr_ipc::new_uuid(),
            digest(3),
            &intent(),
            TimestampMs::new(2),
        )
        .expect("reserves");
    assert_eq!(next.reservation.display_number.get(), 5);
    assert_eq!(
        registry.closed_reservations().expect("lists").len(),
        1,
        "the closed session keeps its row, and its number"
    );

    // Each session is its UUID: five reservations, five identities, and the closed one keeps both
    // its number and its identity.
    let mut identities: Vec<_> = reservations
        .iter()
        .chain(std::iter::once(&next.reservation))
        .map(|reservation| reservation.session_id)
        .collect();
    identities.sort();
    identities.dedup();
    assert_eq!(identities.len(), 5, "no two sessions share an identity");
    let closed = registry
        .reservation_for_session(reservations[3].session_id)
        .expect("reads")
        .expect("the closed session is still recorded");
    assert_eq!(closed.display_number.get(), 4);

    // A daemon that opens the registry again goes on from where the numbers stood.
    drop(registry);
    let mut reopened = Registry::open(
        host.environment().registry_database(),
        host.environment_id(),
    )
    .expect("reopens the registry");
    let later = reopened
        .reserve(
            &actor("local:501"),
            kr_ipc::new_uuid(),
            digest(3),
            &intent(),
            TimestampMs::new(3),
        )
        .expect("reserves");
    assert_eq!(later.reservation.display_number.get(), 6);
}

/// KR-REQ-02.05, KR-REQ-24.04: the environment registry belongs to the controller and holds its
/// persistent generation, which every new daemon advances before it reaches a worker, so the
/// generation it presents is always ahead of the one it replaced.
#[test]
fn the_generation_advances_and_is_remembered_across_opens() {
    let host = kr_ipc::testing::TempHost::create();
    let path = host.environment().registry_database();
    {
        let mut registry = Registry::open(&path, host.environment_id()).expect("opens");
        assert_eq!(registry.generation().expect("reads").get(), 0);
        assert_eq!(registry.advance_generation().expect("advances").get(), 1);
        assert_eq!(registry.advance_generation().expect("advances").get(), 2);
    }
    let mut reopened = Registry::open(&path, host.environment_id()).expect("reopens");
    assert_eq!(reopened.generation().expect("reads").get(), 2);
    assert_eq!(
        reopened.advance_generation().expect("advances").get(),
        3,
        "a replacement daemon is strictly ahead of the one it replaced"
    );
}

/// KR-REQ-07.08: the private startup exchange binds one launched worker to its reservation: the
/// first claim records the worker's key before the worker is told anything, and a second claimant
/// for the same reservation is refused and fences it.
#[test]
fn one_launched_process_gets_one_rendezvous_admission() {
    let (_host, mut registry) = registry();
    let admission = registry
        .reserve(
            &actor("local:501"),
            kr_ipc::new_uuid(),
            digest(1),
            &intent(),
            TimestampMs::new(1),
        )
        .expect("reserves");
    let reservation = admission.reservation.reservation_id;
    registry
        .set_phase(reservation, LaunchPhase::Spawned)
        .expect("marks the launch attempt");

    let key = kr_protocol::scalars::AuthorisationKey::from_bytes([7; 32]);
    let claimed = registry
        .claim_rendezvous(reservation, key)
        .expect("admits the first claim");
    assert_eq!(claimed.phase, LaunchPhase::Claimed);
    assert_eq!(
        claimed.claimed_key,
        Some(key),
        "the key is durable before the worker is told anything"
    );

    let second = registry
        .claim_rendezvous(
            reservation,
            kr_protocol::scalars::AuthorisationKey::from_bytes([8; 32]),
        )
        .expect_err("refuses the second claim");
    assert!(matches!(second, ControllerError::RendezvousRefused { .. }));
    assert_eq!(
        registry
            .reservation(reservation)
            .expect("reads")
            .expect("present")
            .phase,
        LaunchPhase::Fenced,
        "two processes claiming one reservation fences it"
    );
}

/// KR-REQ-07.09: a launch that was fenced cannot be brought back by a late report from the worker
/// it launched.
#[test]
fn a_ready_report_cannot_revive_a_fenced_reservation() {
    let (_host, mut registry) = registry();
    let admission = registry
        .reserve(
            &actor("local:501"),
            kr_ipc::new_uuid(),
            digest(1),
            &intent(),
            TimestampMs::new(1),
        )
        .expect("reserves");
    let reservation = admission.reservation;
    registry
        .set_phase(reservation.reservation_id, LaunchPhase::Fenced)
        .expect("fences");
    let record = kr_controller::registry::WorkerRecord {
        session_id: reservation.session_id,
        display_number: reservation.display_number,
        public_key: kr_protocol::scalars::AuthorisationKey::from_bytes([9; 32]),
        process_identity: kr_protocol::identity::ProcessStartIdentity::new(
            4242,
            kr_protocol::identity::ProcessStartSource::MacosProcBsdInfo,
            77,
        ),
        endpoint: "/tmp/kr-test.sock".to_owned(),
        profile: kr_protocol::identity::WorkerProfile::HeadlessUser,
        state: kr_protocol::session::SessionState::Live,
        acknowledged_revision: kr_protocol::ids::AuthorityRevision::new(0),
    };
    assert!(
        registry
            .record_worker(
                reservation.reservation_id,
                &record,
                &kr_protocol::identity::DesktopBinding::none()
            )
            .is_err(),
        "a late ready report does not answer the question fencing asked"
    );
}

/// KR-REQ-07.09: an unresolved launch that was fenced keeps its place in the environment until
/// something confirms it never started, so nothing replaces it while it may still be running.
#[test]
fn a_fenced_reservation_keeps_its_slot_and_a_failed_one_does_not() {
    let (_host, mut registry) = registry();
    let admission = registry
        .reserve(
            &actor("local:501"),
            kr_ipc::new_uuid(),
            digest(1),
            &intent(),
            TimestampMs::new(1),
        )
        .expect("reserves");
    let reservation = admission.reservation.reservation_id;
    registry
        .set_phase(reservation, LaunchPhase::Fenced)
        .expect("fences");
    assert_eq!(
        registry.occupancy().expect("counts"),
        1,
        "an unresolved execution still occupies the environment"
    );
    registry
        .set_phase(reservation, LaunchPhase::Failed)
        .expect("resolves");
    assert_eq!(
        registry.occupancy().expect("counts"),
        0,
        "a launch confirmed not to have started occupies nothing"
    );
}

#[test]
fn a_registry_written_by_the_previous_schema_is_brought_forward() {
    let host = kr_ipc::testing::TempHost::create();
    let path = host.environment().registry_database();
    // The version 1 shape, written directly: reservations without a recorded create request and
    // without a claimed key.
    let legacy = rusqlite::Connection::open(&path).expect("opens");
    legacy
        .execute_batch(
            "CREATE TABLE schema_version (version INTEGER NOT NULL);
             INSERT INTO schema_version (version) VALUES (1);
             CREATE TABLE environment (
                 environment_id BLOB PRIMARY KEY,
                 generation     INTEGER NOT NULL,
                 next_display   INTEGER NOT NULL,
                 session_limit  INTEGER NOT NULL
             );
             CREATE TABLE reservations (
                 reservation_id    BLOB PRIMARY KEY,
                 actor_id          TEXT NOT NULL,
                 create_token      BLOB NOT NULL,
                 payload_digest    BLOB NOT NULL,
                 session_id        BLOB NOT NULL UNIQUE,
                 display_number    INTEGER NOT NULL UNIQUE,
                 phase             TEXT NOT NULL,
                 launcher_pid      INTEGER,
                 launcher_source   TEXT,
                 launcher_start    INTEGER,
                 created_at_ms     INTEGER NOT NULL,
                 UNIQUE (actor_id, create_token)
             );
             CREATE TABLE workers (
                 session_id       BLOB PRIMARY KEY,
                 display_number   INTEGER NOT NULL,
                 public_key       BLOB NOT NULL,
                 process_pid      INTEGER NOT NULL,
                 process_source   TEXT NOT NULL,
                 process_start    INTEGER NOT NULL,
                 endpoint         TEXT NOT NULL,
                 profile          TEXT NOT NULL,
                 state            TEXT NOT NULL
             );
             CREATE TABLE tombstones (
                 session_id BLOB PRIMARY KEY,
                 record     BLOB NOT NULL,
                 closed_at_ms INTEGER NOT NULL
             );",
        )
        .expect("creates the previous schema");
    legacy
        .execute(
            "INSERT INTO reservations (reservation_id, actor_id, create_token, payload_digest,
                 session_id, display_number, phase, created_at_ms)
             VALUES (?1, 'local:501', ?2, ?3, ?4, 3, 'live', 100)",
            rusqlite::params![
                vec![1_u8; 16],
                vec![2_u8; 16],
                vec![3_u8; 32],
                vec![4_u8; 16],
            ],
        )
        .expect("records a reservation the previous build made");
    drop(legacy);

    let registry =
        Registry::open(&path, host.environment_id()).expect("brings the registry forward");
    let session =
        kr_protocol::ids::SessionId::new(kr_protocol::scalars::Uuid::from_bytes([4_u8; 16]));
    let carried = registry
        .reservation_for_session(session)
        .expect("reads")
        .expect("the reservation survived");
    assert_eq!(carried.display_number.get(), 3);
    assert_eq!(carried.phase, LaunchPhase::Live);
    assert_eq!(
        carried.create_intent, None,
        "a reservation the previous build wrote genuinely has no recorded request"
    );
    assert_eq!(carried.claimed_key, None);
    // And the whole chain lands on a registry this build can run a daemon from. Version 1 issued
    // no authority revisions and accepted no configuration document, so both come forward saying
    // exactly that rather than claiming anything about what a worker answered.
    assert_eq!(
        registry.authority_revision().expect("the revision").get(),
        0
    );
    assert_eq!(registry.fence_owed().expect("the fence record"), None);
    assert_eq!(
        registry
            .accepted_configuration()
            .expect("the acceptance record"),
        kr_controller::registry::AcceptedConfiguration::default(),
        "nothing has been accepted, so the next start puts the document it finds through acceptance"
    );
    assert!(registry.workers().expect("the workers").is_empty());
}

/// A worker's own failure report resolves the claim it made, and a fenced reservation's claim is
/// not its to resolve.
///
/// What the daemon does with that answer is give the directory it prepared for that worker back.
/// A reservation somebody fenced while the report was in flight is still a question waiting for an
/// answer, so the report settles nothing about it and it keeps what it was given.
#[test]
fn only_the_reservation_a_failure_report_claimed_is_resolved_by_it() {
    let (_host, mut registry) = registry();
    let reservation = registry
        .reserve(
            &actor("local:501"),
            kr_ipc::new_uuid(),
            digest(1),
            &intent(),
            TimestampMs::new(1),
        )
        .expect("reserves")
        .reservation;
    let key = kr_protocol::scalars::AuthorisationKey::from_bytes([9_u8; 32]);
    registry
        .set_phase(reservation.reservation_id, LaunchPhase::Spawned)
        .expect("moves to spawned");
    registry
        .claim_rendezvous(reservation.reservation_id, key)
        .expect("the worker claims its reservation");
    assert!(
        registry
            .resolve_claim(reservation.reservation_id, LaunchPhase::Failed)
            .expect("resolves"),
        "the report resolves the claim the worker made"
    );
    assert!(
        !registry
            .resolve_claim(reservation.reservation_id, LaunchPhase::Failed)
            .expect("resolves nothing twice"),
        "and says so only once"
    );

    let fenced = registry
        .reserve(
            &actor("local:501"),
            kr_ipc::new_uuid(),
            digest(2),
            &intent(),
            TimestampMs::new(2),
        )
        .expect("reserves")
        .reservation;
    registry
        .set_phase(fenced.reservation_id, LaunchPhase::Spawned)
        .expect("moves to spawned");
    registry
        .claim_rendezvous(fenced.reservation_id, key)
        .expect("the worker claims its reservation");
    registry.fence(fenced.reservation_id).expect("fences it");
    assert!(
        !registry
            .resolve_claim(fenced.reservation_id, LaunchPhase::Failed)
            .expect("resolves"),
        "a fenced reservation is not the report's to resolve"
    );
}

/// A reservation after the worker's claim, with a key of its own.
fn claimed_reservation(
    registry: &mut Registry,
    number: u8,
) -> kr_controller::registry::Reservation {
    let reservation = registry
        .reserve(
            &actor("local:501"),
            kr_ipc::new_uuid(),
            digest(number),
            &intent(),
            TimestampMs::new(1),
        )
        .expect("reserves")
        .reservation;
    registry
        .set_phase(reservation.reservation_id, LaunchPhase::Spawned)
        .expect("moves to spawned");
    registry
        .claim_rendezvous(
            reservation.reservation_id,
            kr_protocol::scalars::AuthorisationKey::from_bytes([number; 32]),
        )
        .expect("the worker claims its reservation")
}

/// A claim returns the row it committed: claimed, with the worker's key, as a read after it shows.
#[test]
fn a_claim_returns_the_row_it_committed() {
    let (_host, mut registry) = registry();
    let claimed = claimed_reservation(&mut registry, 5);
    assert_eq!(claimed.phase, LaunchPhase::Claimed);
    assert_eq!(
        claimed.claimed_key,
        Some(kr_protocol::scalars::AuthorisationKey::from_bytes(
            [5_u8; 32]
        )),
        "the row carries the key the claim wrote"
    );
    assert_eq!(
        registry
            .reservation(claimed.reservation_id)
            .expect("reads")
            .expect("the row is there"),
        claimed,
        "and equals what a read after the claim shows"
    );
    let refused = registry
        .claim_rendezvous(
            claimed.reservation_id,
            kr_protocol::scalars::AuthorisationKey::from_bytes([6_u8; 32]),
        )
        .expect_err("a second claim is refused");
    assert!(
        matches!(
            refused,
            kr_controller::ControllerError::RendezvousRefused { .. }
        ),
        "{refused:?}"
    );
    assert_eq!(
        registry
            .reservation(claimed.reservation_id)
            .expect("reads")
            .expect("the row is there")
            .phase,
        LaunchPhase::Fenced,
        "and the second claim fences the first"
    );
}

/// A connection that is not the launcher's fences a reservation whose launch is still open, and
/// leaves one that has failed or closed as it is: a failed launch is not made a question again, and
/// a closed session is not reopened as one.
#[test]
fn a_stray_connection_after_a_failed_launch_leaves_the_row_failed() {
    let (_host, mut registry) = registry();
    let phase_of = |registry: &Registry, id| {
        registry
            .reservation(id)
            .expect("reads")
            .expect("the row is there")
            .phase
    };
    let open = claimed_reservation(&mut registry, 7);
    assert!(
        registry.fence(open.reservation_id).expect("fences"),
        "a launch that is still open is changed"
    );
    assert_eq!(
        phase_of(&registry, open.reservation_id),
        LaunchPhase::Fenced,
        "a launch that is still open is fenced"
    );

    let failed = claimed_reservation(&mut registry, 8);
    assert!(
        registry
            .resolve_claim(failed.reservation_id, LaunchPhase::Failed)
            .expect("the launch fails")
    );
    assert!(
        !registry.fence(failed.reservation_id).expect("fences"),
        "a failed launch is not changed"
    );
    assert_eq!(
        phase_of(&registry, failed.reservation_id),
        LaunchPhase::Failed,
        "a failed launch stays failed"
    );

    let closed = claimed_reservation(&mut registry, 9);
    registry
        .set_phase(closed.reservation_id, LaunchPhase::Closed)
        .expect("closes");
    assert!(
        !registry.fence(closed.reservation_id).expect("fences"),
        "a closed session is not changed"
    );
    assert_eq!(
        phase_of(&registry, closed.reservation_id),
        LaunchPhase::Closed,
        "a closed session stays closed"
    );
}

/// KR-REQ-07.10: a create token stays bound to the session it made after that session has closed.
/// The closed session's row is its tombstone, so a replay of the same request, however late,
/// resolves to the session that already ran rather than starting another.
#[test]
fn a_token_whose_session_has_closed_still_resolves_to_that_session() {
    let (_host, mut registry) = registry();
    let token = kr_ipc::new_uuid();
    let first = registry
        .reserve(
            &actor("local:501"),
            token,
            digest(4),
            &intent(),
            TimestampMs::new(1),
        )
        .expect("reserves")
        .reservation;
    registry
        .set_phase(first.reservation_id, LaunchPhase::Closed)
        .expect("the session closes");

    let replayed = registry
        .reserve(
            &actor("local:501"),
            token,
            digest(4),
            &intent(),
            TimestampMs::new(1_000_000_000),
        )
        .expect("a replay is answered rather than refused");
    assert!(
        replayed.deduplicated,
        "the replay is the request it repeats"
    );
    assert_eq!(replayed.reservation.session_id, first.session_id);
    assert_eq!(replayed.reservation.phase, LaunchPhase::Closed);
    assert_eq!(
        registry.occupancy().expect("counts"),
        0,
        "and nothing was reserved for it to start"
    );
}

/// KR-REQ-24.01: the controller registry keeps, durably, the environment's identity and its
/// generation, each create reservation with the display number allocated to it, each worker's
/// record and each closed session's tombstone, and a daemon that opens it again reads every one of
/// them back.
#[test]
fn the_registry_reads_back_every_durable_record_it_keeps() {
    let (host, mut registry) = registry();
    let generation = registry.advance_generation().expect("advances");

    // A live session: its reservation, its claim and its worker's record.
    let live = registry
        .reserve(
            &actor("local:501"),
            kr_ipc::new_uuid(),
            digest(5),
            &intent(),
            TimestampMs::new(1),
        )
        .expect("reserves")
        .reservation;
    registry
        .set_phase(live.reservation_id, LaunchPhase::Spawned)
        .expect("spawned");
    let key = kr_protocol::scalars::AuthorisationKey::from_bytes([6; 32]);
    registry
        .claim_rendezvous(live.reservation_id, key)
        .expect("claims");
    let worker = kr_controller::registry::WorkerRecord {
        session_id: live.session_id,
        display_number: live.display_number,
        public_key: key,
        process_identity: kr_protocol::identity::ProcessStartIdentity::new(
            4242,
            kr_protocol::identity::ProcessStartSource::MacosProcBsdInfo,
            77,
        ),
        endpoint: "/tmp/kr-registry-test.sock".to_owned(),
        profile: kr_protocol::identity::WorkerProfile::HeadlessUser,
        state: kr_protocol::session::SessionState::Live,
        acknowledged_revision: kr_protocol::ids::AuthorityRevision::new(0),
    };
    registry
        .record_worker(
            live.reservation_id,
            &worker,
            &kr_protocol::identity::DesktopBinding::none(),
        )
        .expect("records the worker");

    // A closed session: its reservation and its tombstone.
    let closed = registry
        .reserve(
            &actor("local:501"),
            kr_ipc::new_uuid(),
            digest(6),
            &intent(),
            TimestampMs::new(2),
        )
        .expect("reserves")
        .reservation;
    let tombstone = kr_protocol::session::ClosureRecord {
        session_id: closed.session_id,
        session_epoch: kr_protocol::ids::SessionEpoch::V1,
        reason: kr_protocol::session::ClosureReason::CloseRequested,
        root_exit_code: kr_protocol::scalars::Nullable::null(),
        root_signal: kr_protocol::scalars::Nullable::null(),
        terminated: Vec::new(),
        surviving: Vec::new(),
        ownership_coverage: kr_protocol::session::OwnershipCoverage::Incomplete,
        durability: kr_protocol::session::Durability::Durable,
        closed_at_ms: TimestampMs::new(3),
    };
    registry
        .record_closure(&tombstone)
        .expect("records the tombstone");
    drop(registry);

    let reopened = Registry::open(
        host.environment().registry_database(),
        host.environment_id(),
    )
    .expect("reopens the registry");
    assert_eq!(reopened.generation().expect("reads"), generation);
    let kept = reopened
        .reservation(live.reservation_id)
        .expect("reads")
        .expect("the live reservation");
    assert_eq!(kept.session_id, live.session_id);
    assert_eq!(kept.display_number, live.display_number);
    assert_eq!(kept.claimed_key, Some(key));
    let workers = reopened.workers().expect("reads the workers");
    assert_eq!(
        workers
            .iter()
            .find(|record| record.session_id == live.session_id),
        Some(&worker),
        "the worker's record comes back as it was written"
    );
    assert_eq!(
        reopened.closure(closed.session_id).expect("reads"),
        Some(tombstone),
        "and so does the closed session's tombstone"
    );
    let closed_again = reopened
        .reservation(closed.reservation_id)
        .expect("reads")
        .expect("the closed reservation");
    assert_eq!(closed_again.phase, LaunchPhase::Closed);
}

/// KR-REQ-24.01: the controller registry keeps the desktop identity each worker is bound to, the
/// desktop session and the login-session generation it was taken at, and a daemon that opens the
/// registry again reads it back. A headless worker is bound to none and reads back as bound to
/// none. A worker adopted again with nothing stated keeps the identity it was recorded with, and
/// one adopted with a binding to state takes it, whether it had one or none.
#[test]
fn kr_req_24_01_the_registry_keeps_the_desktop_identity_a_worker_is_bound_to() {
    use kr_protocol::identity::{DesktopBinding, WorkerProfile};
    use kr_protocol::ids::DesktopSessionId;
    use kr_protocol::scalars::{Nullable, U64};

    let (host, mut registry) = registry();
    let mut worker_for = |byte: u8, profile: WorkerProfile| {
        let reservation = registry
            .reserve(
                &actor("local:501"),
                kr_ipc::new_uuid(),
                digest(byte),
                &intent(),
                TimestampMs::new(1),
            )
            .expect("reserves")
            .reservation;
        registry
            .set_phase(reservation.reservation_id, LaunchPhase::Spawned)
            .expect("spawned");
        let key = kr_protocol::scalars::AuthorisationKey::from_bytes([byte; 32]);
        registry
            .claim_rendezvous(reservation.reservation_id, key)
            .expect("claims");
        (
            reservation.reservation_id,
            kr_controller::registry::WorkerRecord {
                session_id: reservation.session_id,
                display_number: reservation.display_number,
                public_key: key,
                process_identity: kr_protocol::identity::ProcessStartIdentity::new(
                    4000 + u64::from(byte),
                    kr_protocol::identity::ProcessStartSource::MacosProcBsdInfo,
                    77,
                ),
                endpoint: format!("/tmp/kr-registry-test-{byte}.sock"),
                profile,
                state: kr_protocol::session::SessionState::Live,
                acknowledged_revision: kr_protocol::ids::AuthorityRevision::new(0),
            },
        )
    };
    let (bound_reservation, bound) = worker_for(7, WorkerProfile::DesktopBound);
    let (headless_reservation, headless) = worker_for(8, WorkerProfile::HeadlessUser);
    let (largest_reservation, largest) = worker_for(9, WorkerProfile::DesktopBound);
    let (late_reservation, late) = worker_for(10, WorkerProfile::DesktopBound);
    let (released_reservation, released) = worker_for(11, WorkerProfile::DesktopBound);
    let desktop = DesktopBinding {
        desktop_session_id: Nullable::some(
            DesktopSessionId::new("desktop-501-boot-9-login-4").expect("a desktop identity"),
        ),
        login_generation: Nullable::some(U64::new(4)),
    };
    registry
        .record_worker(bound_reservation, &bound, &desktop)
        .expect("records the desktop-bound worker");
    registry
        .record_worker(headless_reservation, &headless, &DesktopBinding::none())
        .expect("records the headless worker");
    // The largest generation a login can have is kept whole rather than cut to what a signed
    // column holds.
    let last_login = DesktopBinding {
        desktop_session_id: Nullable::some(
            DesktopSessionId::new("desktop-501-boot-9-login-9").expect("a desktop identity"),
        ),
        login_generation: Nullable::some(U64::new(u64::MAX)),
    };
    registry
        .record_worker(largest_reservation, &largest, &last_login)
        .expect("records the worker of the last login");
    // Two more workers, one recorded bound to none and one bound to a desktop, for the adoptions
    // below that state a binding.
    registry
        .record_worker(late_reservation, &late, &DesktopBinding::none())
        .expect("records the worker that binds later");
    registry
        .record_worker(released_reservation, &released, &desktop)
        .expect("records the worker that is released");
    // Adopted again with nothing to state, as recovery does a worker it could not ask.
    registry
        .adopt_worker(&bound, None)
        .expect("adopts the worker");
    // Adopted with a binding to state: a worker recorded bound to none takes it, and one recorded
    // bound to a desktop is bound to none by it.
    let taken = DesktopBinding {
        desktop_session_id: Nullable::some(
            DesktopSessionId::new("desktop-501-boot-9-login-5").expect("a desktop identity"),
        ),
        login_generation: Nullable::some(U64::new(5)),
    };
    registry
        .adopt_worker(&late, Some(&taken))
        .expect("adopts the worker with the binding it states");
    registry
        .adopt_worker(&released, Some(&DesktopBinding::none()))
        .expect("adopts the worker with none to state");
    drop(registry);

    let reopened = Registry::open(
        host.environment().registry_database(),
        host.environment_id(),
    )
    .expect("reopens the registry");
    assert_eq!(
        reopened.desktop_of(bound.session_id).expect("reads"),
        Some(desktop),
        "the desktop a worker is bound to comes back as it was recorded, and survives an adoption"
    );
    assert_eq!(
        reopened.desktop_of(largest.session_id).expect("reads"),
        Some(last_login),
        "the largest generation a login can have comes back whole"
    );
    assert_eq!(
        reopened.desktop_of(headless.session_id).expect("reads"),
        Some(DesktopBinding::none()),
        "a worker bound to no desktop reads back as bound to none"
    );
    assert_eq!(
        reopened.desktop_of(late.session_id).expect("reads"),
        Some(taken),
        "a worker recorded bound to none takes the binding an adoption states"
    );
    assert_eq!(
        reopened.desktop_of(released.session_id).expect("reads"),
        Some(DesktopBinding::none()),
        "and one recorded bound to a desktop is bound to none by an adoption that states none"
    );
    assert_eq!(
        reopened
            .desktop_of(kr_protocol::ids::SessionId::new(
                kr_protocol::scalars::Uuid::from_bytes([0xee; 16])
            ))
            .expect("reads"),
        None,
        "and a session with no worker has none to read"
    );
}

/// Makes the registry file refuse one kind of write, the way a full disk or a failed statement
/// would, by a trigger a second connection installs. The registry in the test finds it on its next
/// statement.
fn refuse_writes(host: &kr_ipc::testing::TempHost, name: &str, trigger: &str) {
    let connection = rusqlite::Connection::open(host.environment().registry_database())
        .expect("opens the registry file");
    connection
        .execute_batch(&format!(
            "CREATE TRIGGER {name} {trigger} BEGIN SELECT RAISE(ABORT, 'refused'); END;"
        ))
        .expect("installs the fault");
}

/// Ends what [`refuse_writes`] started.
fn allow_writes(host: &kr_ipc::testing::TempHost, name: &str) {
    let connection = rusqlite::Connection::open(host.environment().registry_database())
        .expect("opens the registry file");
    connection
        .execute_batch(&format!("DROP TRIGGER {name};"))
        .expect("removes the fault");
}

/// KR-REQ-24.05: the display number a create is allocated and the reservation that carries the
/// work it owes are one commit, whichever of the two writes the registry cannot make. A create that
/// failed takes no number and leaves no reservation behind for a retry to skip or for a restart to
/// find.
#[test]
fn an_allocation_is_committed_with_its_reservation_or_not_at_all() {
    for (name, trigger) in [
        ("refuse_reservations", "BEFORE INSERT ON reservations"),
        (
            "refuse_numbers",
            "BEFORE UPDATE OF next_display ON environment",
        ),
    ] {
        let (host, mut registry) = registry();
        refuse_writes(&host, name, trigger);
        let token = kr_ipc::new_uuid();
        let error = registry
            .reserve(
                &actor("local:501"),
                token,
                digest(1),
                &intent(),
                TimestampMs::new(1),
            )
            .expect_err("a write cannot be made");
        assert!(error.to_string().contains("refused"), "{name}: {error}");
        assert_eq!(registry.occupancy().expect("counts"), 0, "{name}");
        assert!(
            registry
                .reservation_for_token(&actor("local:501"), token)
                .expect("reads")
                .is_none(),
            "{name}: no reservation stands for the token"
        );

        allow_writes(&host, name);
        let admitted = registry
            .reserve(
                &actor("local:501"),
                token,
                digest(1),
                &intent(),
                TimestampMs::new(2),
            )
            .expect("the retry reserves");
        assert!(!admitted.deduplicated, "{name}");
        assert_eq!(
            admitted.reservation.display_number.get(),
            1,
            "{name}: the refused attempt took no display number"
        );
    }
}

/// KR-REQ-24.05: an authority revision and the fence it owes are one commit, whichever of the two
/// the registry cannot write, so the registry never holds a revision it cannot account for or a
/// debt for a revision that was not issued, and a restart finds both. The revision only rises: a
/// floor below the standing revision lowers nothing, and settling the fence ends the debt and
/// leaves the revision where it stood.
#[test]
fn an_authority_revision_is_committed_with_the_fence_it_owes_or_not_at_all() {
    for (name, trigger) in [
        (
            "refuse_debts",
            "BEFORE UPDATE OF fence_owed_revision ON environment",
        ),
        (
            "refuse_revisions",
            "BEFORE UPDATE OF authority_revision ON environment",
        ),
    ] {
        let (host, mut registry) = registry();
        refuse_writes(&host, name, trigger);
        for error in [
            registry
                .advance_authority_revision()
                .expect_err("a write cannot be made"),
            registry
                .advance_authority_revision_to(AuthorityRevision::new(5))
                .expect_err("a write cannot be made"),
        ] {
            assert!(error.to_string().contains("refused"), "{name}: {error}");
        }
        assert_eq!(
            registry.authority_revision().expect("reads").get(),
            0,
            "{name}: no revision stands without the fence it owes"
        );
        assert_eq!(
            registry.fence_owed().expect("reads"),
            None,
            "{name}: no debt stands for a revision that was not issued"
        );
        allow_writes(&host, name);
        let first = registry.advance_authority_revision().expect("advances");
        assert_eq!(first.get(), 1, "{name}");
        assert_eq!(registry.fence_owed().expect("reads"), Some(first), "{name}");
    }

    let (host, mut registry) = registry();
    let first = registry.advance_authority_revision().expect("advances");
    // A daemon that opens the registry again finds the revision and the debt together.
    drop(registry);
    let mut reopened = Registry::open(
        host.environment().registry_database(),
        host.environment_id(),
    )
    .expect("reopens the registry");
    assert_eq!(reopened.authority_revision().expect("reads"), first);
    assert_eq!(reopened.fence_owed().expect("reads"), Some(first));

    let next = reopened
        .advance_authority_revision_to(AuthorityRevision::new(0))
        .expect("advances");
    assert!(
        next > first,
        "a floor below the standing revision lowers nothing"
    );
    assert_eq!(reopened.fence_owed().expect("reads"), Some(next));
    reopened.settle_fence(next).expect("settles");
    assert_eq!(reopened.fence_owed().expect("reads"), None);
    assert_eq!(reopened.authority_revision().expect("reads"), next);
}
