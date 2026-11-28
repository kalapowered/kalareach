//! What a daemon holds of the owner's limits as the document is edited, and what the rows say of
//! the sessions that run beside them.

use kr_protocol::hostinfo::configuration::{Change, ConfiguredLimits};
use kr_protocol::hostinfo::{CeilingValue, EffectiveConfiguration};
use kr_protocol::scalars::Nullable;

use super::a_close_a_worker_never_answers::{self as world, Silent};
use crate::config::{AcceptedLimits, HardLimits};

/// The report's row for one limit.
fn row(report: &EffectiveConfiguration, key: &str) -> CeilingValue {
    report
        .ceilings
        .iter()
        .find(|ceiling| ceiling.key == key)
        .unwrap_or_else(|| panic!("the report has a {key} ceiling"))
        .clone()
}

/// The words of one row, when it has any.
fn words(report: &EffectiveConfiguration, key: &str) -> Option<String> {
    row(report, key)
        .narrowed_by
        .as_ref()
        .map(|said| said.clone().render())
}

/// The registry's row for the fake worker of `silent`, as a worker that reported itself has one.
fn recorded(silent: &Silent) -> crate::registry::WorkerRecord {
    let descriptor = &silent.worker.descriptor;
    crate::registry::WorkerRecord {
        session_id: silent.session_id,
        display_number: descriptor.display_number,
        public_key: descriptor.worker_public_key,
        process_identity: descriptor.process_start_identity.clone(),
        endpoint: descriptor.endpoint.clone(),
        profile: kr_protocol::identity::WorkerProfile::HeadlessUser,
        state: kr_protocol::session::SessionState::Live,
        acknowledged_revision: kr_protocol::ids::AuthorityRevision::new(0),
    }
}

/// KR-REQ-09.22: a running session no worker has confirmed a limit for is counted by the four
/// rows that carry words, and not by the attachment count's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_worker_the_host_walks_is_counted_as_not_having_confirmed_a_limit() {
    let silent = world::fake_worker(None).await;
    let controller = &silent.controller;
    controller
        .registry
        .lock()
        .await
        .adopt_worker(
            &recorded(&silent),
            Some(&kr_protocol::identity::DesktopBinding::none()),
        )
        .expect("the registry records the worker");

    let report = controller.effective_configuration().await;
    for key in [
        "limits.control_frame_bytes",
        "limits.input_frame_bytes",
        "limits.outstanding_mutations",
        "limits.send_queue_bytes",
    ] {
        assert_eq!(
            words(&report, key).as_deref(),
            Some(
                "1 running session has not yet confirmed this value, so its endpoint may still \
                 hold an earlier one"
            ),
            "{key}"
        );
    }
    assert_eq!(words(&report, "limits.attachments_per_host"), None);
    silent.serving.abort();
}

/// A reservation recorded in `registry` the way a create records one, and nothing more.
fn reserved(registry: &mut crate::registry::Registry, token: u8) -> crate::registry::Reservation {
    registry
        .reserve(
            &kr_protocol::ids::ActorId::new(format!("local:{}", kr_ipc::paths::current_uid()))
                .expect("a principal"),
            kr_ipc::new_uuid(),
            kr_protocol::scalars::Digest256::from_bytes([token; 32]),
            &[0xa0],
            kr_protocol::scalars::TimestampMs::new(1),
        )
        .expect("a reservation")
        .reservation
}

/// A reservation that a worker claimed, which holds the key of that worker.
fn claimed(registry: &mut crate::registry::Registry, token: u8) -> crate::registry::Reservation {
    let reservation = reserved(registry, token);
    registry
        .set_phase(
            reservation.reservation_id,
            crate::registry::LaunchPhase::Spawned,
        )
        .expect("the launch is spawned");
    registry
        .claim_rendezvous(
            reservation.reservation_id,
            kr_protocol::scalars::AuthorisationKey::from_bytes([token; 32]),
        )
        .expect("the worker claims it")
}

/// KR-REQ-09.22: the walk that finds the sessions whose worker may still run also reads the
/// reservations that no worker row shows. A worker that claimed its reservation and was lost before
/// its ready report has no row, and a reservation that was fenced after its claim and before its
/// ready report has none either, so the start of a daemon finds those sessions only by this walk: a
/// claimed reservation, and a fenced one that holds a worker's key. A fenced reservation that
/// nobody claimed handed no one a specification, and a launch that this run made is not a session
/// of an earlier run.
#[test]
fn the_walk_finds_a_session_by_its_reservation_when_no_worker_row_shows_it() {
    let directory = tempfile::tempdir().expect("a directory");
    let mut registry = crate::registry::Registry::open(
        directory.path().join("registry.sqlite3"),
        kr_protocol::ids::EnvironmentId::new(kr_ipc::new_uuid()),
    )
    .expect("a registry");
    let a_claim = claimed(&mut registry, 1);
    let fenced_after_a_claim = claimed(&mut registry, 2);
    registry
        .fence(fenced_after_a_claim.reservation_id)
        .expect("the claimed reservation is fenced");
    let fenced_before_any_claim = reserved(&mut registry, 3);
    registry
        .fence(fenced_before_any_claim.reservation_id)
        .expect("the reservation is fenced");
    let made_by_this_run = claimed(&mut registry, 4);
    assert!(
        registry.workers().expect("reads").is_empty(),
        "no worker row shows any of these sessions"
    );

    // At the start of a daemon no launch is its own.
    let at_the_start = super::configuration::sessions_with_a_worker(&registry, |_| false)
        .expect("the registry reads");
    assert!(
        at_the_start.contains(&a_claim.session_id),
        "a claimed reservation: {at_the_start:?}"
    );
    assert!(
        at_the_start.contains(&fenced_after_a_claim.session_id),
        "a reservation fenced after its claim: {at_the_start:?}"
    );
    assert!(
        !at_the_start.contains(&fenced_before_any_claim.session_id),
        "a reservation fenced before any claim: {at_the_start:?}"
    );
    assert!(
        at_the_start.contains(&made_by_this_run.session_id),
        "no launch is this run's yet: {at_the_start:?}"
    );
    assert_eq!(at_the_start.len(), 3, "{at_the_start:?}");

    // Later, the daemon says which launches it made.
    let made_here = made_by_this_run.reservation_id;
    let later = super::configuration::sessions_with_a_worker(&registry, |reservation_id| {
        reservation_id == made_here
    })
    .expect("the registry reads");
    assert!(
        !later.contains(&made_by_this_run.session_id),
        "a launch of this run is not a session of an earlier run: {later:?}"
    );
    assert_eq!(
        later.len(),
        2,
        "the claimed one and the one fenced after its claim: {later:?}"
    );
}

/// KR-REQ-09.22: a registry that cannot be read gives a count that says it is unknown, on the four
/// rows that carry words, and not a count of none.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_registry_that_cannot_be_read_leaves_the_count_unknown_and_not_none() {
    let silent = world::fake_worker(None).await;
    let controller = &silent.controller;
    rusqlite::Connection::open(controller.paths.registry_database())
        .expect("opens the registry's file")
        .execute_batch("DROP TABLE reservations")
        .expect("the registry's table goes");

    let report = controller.effective_configuration().await;
    for key in [
        "limits.control_frame_bytes",
        "limits.input_frame_bytes",
        "limits.outstanding_mutations",
        "limits.send_queue_bytes",
    ] {
        assert_eq!(
            words(&report, key).as_deref(),
            Some(
                "the number of running sessions that hold an earlier maximum or have not yet \
                 confirmed this value could not be read, so any running session may still hold an \
                 earlier one; run `kr doctor` again"
            ),
            "{key}"
        );
    }
    assert_eq!(words(&report, "limits.attachments_per_host"), None);
    silent.serving.abort();
}

/// KR-REQ-09.22: the sequence of the limits in force advances by one exactly when an acceptance
/// changes a number: an edit moves it, a reading that changes nothing does not, a limit written by
/// hand outside its range keeps the number last accepted, and a document nobody can read leaves
/// every number and says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_limits_in_force_advance_their_sequence_only_when_a_number_changes() {
    let silent = world::fake_worker(None).await;
    let controller = &silent.controller;
    let start = controller.limits_in_force();
    assert_eq!(start.sequence, 1);
    assert_eq!(start.accepted, AcceptedLimits::default());
    controller.effective_configuration().await;
    assert_eq!(controller.limits_in_force(), start, "nothing moved");

    let owner = Change::Limits(Some(ConfiguredLimits {
        input_frame_bytes: Nullable::some(4_096),
        ..ConfiguredLimits::default()
    }));
    drop(crate::config::apply(&controller.paths, &owner, HardLimits::default()).expect("an edit"));
    let report = controller.effective_configuration().await;
    let held = controller.limits_in_force();
    assert_eq!(held.sequence, 2);
    assert_eq!(held.accepted.input_frame_bytes, 4_096);
    assert_eq!(
        row(&report, "limits.input_frame_bytes").value.render(),
        "4096"
    );
    controller.effective_configuration().await;
    assert_eq!(
        controller.limits_in_force(),
        held,
        "the same numbers order nothing"
    );

    // Written by hand below the floor: the number last accepted stays, and the row says why.
    let by_hand = kr_protocol::hostinfo::configuration::ConfigurationDocument {
        ceilings: kr_protocol::hostinfo::configuration::ConfigurationCeilings {
            limits: Some(ConfiguredLimits {
                input_frame_bytes: Nullable::some(100),
                ..ConfiguredLimits::default()
            }),
            ..Default::default()
        },
        ..kr_protocol::hostinfo::configuration::ConfigurationDocument::empty()
    };
    let path = kr_worker::config::document_path(&controller.paths);
    kr_ipc::paths::write_owner_only_file(
        &path,
        kr_protocol::hostinfo::configuration::contents(&by_hand).as_bytes(),
    )
    .expect("writes the document");
    let report = controller.effective_configuration().await;
    assert_eq!(controller.limits_in_force(), held);
    let input = row(&report, "limits.input_frame_bytes");
    assert!(input.refused);
    assert_eq!(input.value.render(), "4096");

    // A document nobody can read decides nothing: the numbers stay and the row says so.
    kr_ipc::paths::write_owner_only_file(&path, b"not a document").expect("writes the file");
    let report = controller.effective_configuration().await;
    assert_eq!(controller.limits_in_force(), held);
    let said = words(&report, "limits.input_frame_bytes").expect("the words");
    assert!(
        said.contains(
            "this host is still enforcing the number it last accepted, because this document \
             did not decide it"
        ),
        "{said}"
    );
    silent.serving.abort();
}
