//! A daemon that starts again in the boot it already ran in, after it left a session of an earlier
//! boot as it was.
//!
//! A session of an earlier boot is closed as the host's restart when the daemon starts in a new
//! boot. Where another recovery holds one of them, the daemon leaves it, and what it leaves must
//! never reach the sessions the boot it runs in has made since: those are running, and a restart
//! of the daemon finds them running.
//!
//! The daemon is the product's own, on a temporary host tree, and the session of the boot it runs
//! in is a worker's own service in this process, adopted at the daemon's start the way a daemon
//! that restarted adopts the workers it left running.

mod net_support;

use std::time::Duration;

use kr_controller::archive::ArchiveService;
use kr_controller::registry::{LaunchPhase, Registry, WorkerRecord};
use kr_crypto::keys::{AuthorisationKeyPair, DeviceKeys};
use kr_protocol::identity::{
    BootIdentity, BootIdentitySource, DesktopBinding, ProcessStartIdentity, WorkerProfile,
};
use kr_protocol::ids::{ActorId, AuthorityRevision, SessionEpoch, SessionId};
use kr_protocol::method::Method;
use kr_protocol::scalars::{Bytes, Digest256, Nullable, TimestampMs, Uuid};
use kr_protocol::session::{
    ClosureReason, ClosureRecord, DisplayNumber, Durability, OwnershipCoverage, SessionReadParams,
    SessionReadResult, SessionState,
};
use net_support::Host;
use net_support::worker::Worker;

/// How long a condition is waited for before the test gives up on it.
const PATIENCE: Duration = Duration::from_secs(60);

/// The display of the session of the earlier boot.
const EARLIER: u64 = 2;

/// The display of the session of the boot the daemon runs in.
const CURRENT: u64 = 1;

/// Reads one session's state at the daemon's local socket.
async fn state_of(host: &Host, session_id: SessionId) -> SessionState {
    let mut client = host.client().await;
    let read: SessionReadResult = client
        .request(Method::SessionRead, &SessionReadParams { session_id })
        .await
        .expect("the call reaches the daemon")
        .expect("the session reads")
        .to_typed()
        .expect("decodes");
    read.session.state
}

/// Records, as an earlier boot left it, a worker whose process has ended, and returns its session.
fn recorded_ended_worker(
    environment: &kr_ipc::paths::EnvironmentPaths,
    ended: &ProcessStartIdentity,
) -> SessionId {
    let session_id = SessionId::new(kr_ipc::new_uuid());
    let display_number = DisplayNumber::new(EARLIER);
    let mut registry = Registry::open(
        environment.registry_database(),
        environment.environment_id(),
    )
    .expect("the registry");
    registry
        .adopt_worker(
            &WorkerRecord {
                session_id,
                display_number,
                public_key: *AuthorisationKeyPair::generate().expect("a key").public(),
                process_identity: ended.clone(),
                endpoint: environment
                    .worker_endpoint(display_number)
                    .expect("an endpoint")
                    .as_text(),
                profile: WorkerProfile::HeadlessUser,
                state: SessionState::Live,
                acknowledged_revision: AuthorityRevision::new(0),
            },
            Some(&DesktopBinding::none()),
        )
        .expect("the worker is recorded");
    session_id
}

/// KR-REQ-24.18: a restart in the boot the daemon already runs in does not close the sessions
/// that boot has made, whatever an earlier start left undone of the boot before it.
///
/// The first start finds a session of an earlier boot that another recovery holds and leaves it.
/// A session is then made in this boot, and the daemon starts again, with that recovery still
/// holding the first. The second start must find the session of this boot running, as it was
/// left, and serve it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restart_in_the_boot_after_a_deferred_recovery_leaves_the_boots_own_session_running() {
    let owner = DeviceKeys::generate().expect("owner keys");
    let stopped = Host::start(&owner).await.shut_down().await;
    let environment = stopped.tree().environment();

    // The environment's last start was in another boot, and a session of it has a worker that has
    // ended.
    let earlier_boot = BootIdentity {
        source: BootIdentitySource::BootTime,
        value: Bytes::new(vec![0x5c; 16]),
    };
    kr_ipc::paths::write_owner_only_file(
        &environment
            .state_dir()
            .join(kr_controller::service::BOOT_FILE),
        &kr_cbor::to_canonical_vec(&earlier_boot).expect("encodes"),
    )
    .expect("the record of the last boot is written");
    let ended = kr_ipc::identity::ended_process_identity(4_000_003);
    let earlier = recorded_ended_worker(&environment, &ended);

    // Another recovery holds that session, so the daemon cannot close it yet.
    let recovery = ArchiveService::new(environment.clone())
        .take_ownership(earlier, DisplayNumber::new(EARLIER), &ended)
        .expect("another recovery holds the session");
    let settings = stopped.settings().clone();
    let host = stopped.start(settings.clone()).await;
    let stopped = host.shut_down().await;

    // A session of this boot, running, and the daemon again.
    let worker = Worker::start(stopped.tree(), CURRENT).await;
    let host = stopped.start(settings).await;

    let deadline = tokio::time::Instant::now() + PATIENCE;
    loop {
        let state = state_of(&host, worker.session_id).await;
        assert_ne!(
            state,
            SessionState::Closed,
            "a session of this boot, whose worker runs, was closed by a restart in this boot"
        );
        if state == SessionState::Live {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the daemon never served the running session: {state:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    drop(recovery);
    net_support::worker::stop_with_workers(host, [worker]).await;
}

/// Records a session whose worker has ended, as it is left in the boot the daemon runs in, with a
/// complete registration (a reservation and a worker) and a journal holding the worker's record of
/// its processes, which names the boot the worker says it ran in.
fn recorded_worker_with_a_record(
    environment: &kr_ipc::paths::EnvironmentPaths,
    ended: &ProcessStartIdentity,
    boot: &BootIdentity,
) -> (SessionId, DisplayNumber) {
    let mut registry = Registry::open(
        environment.registry_database(),
        environment.environment_id(),
    )
    .expect("the registry");
    let reservation = registry
        .reserve(
            &ActorId::new("local:test").expect("a principal"),
            kr_ipc::new_uuid(),
            Digest256::from_bytes([ended.pid.get().to_be_bytes()[7]; 32]),
            b"",
            kr_ipc::now_ms(),
        )
        .expect("reserves")
        .reservation;
    registry
        .record_launch(reservation.reservation_id, ended)
        .expect("records the launcher");
    registry
        .set_phase(reservation.reservation_id, LaunchPhase::Spawned)
        .expect("spawned");
    let key = *AuthorisationKeyPair::generate().expect("a key").public();
    registry
        .claim_rendezvous(reservation.reservation_id, key)
        .expect("claims");
    registry
        .record_worker(
            reservation.reservation_id,
            &WorkerRecord {
                session_id: reservation.session_id,
                display_number: reservation.display_number,
                public_key: key,
                process_identity: ended.clone(),
                endpoint: environment
                    .worker_endpoint(reservation.display_number)
                    .expect("an endpoint")
                    .as_text(),
                profile: WorkerProfile::HeadlessUser,
                state: SessionState::Live,
                acknowledged_revision: AuthorityRevision::new(0),
            },
            &DesktopBinding::none(),
        )
        .expect("records the worker");
    let path = environment.journal_database(reservation.session_id);
    std::fs::create_dir_all(path.parent().expect("a parent")).expect("the journal directory");
    kr_worker::journal::Journal::open(&path)
        .expect("opens")
        .record_owned(
            reservation.session_id,
            &kr_worker::ownership::OwnedRecord {
                boot: Some(boot.clone()),
                root: ended.clone(),
                processes: vec![ended.clone()],
                cgroup: None,
                boundary: "the terminal's process group".to_owned(),
                limits: Vec::new(),
                backends: Vec::new(),
            },
        )
        .expect("records what the session owned");
    (reservation.session_id, reservation.display_number)
}

/// The closure a read of the session answers with, which closes the session of a worker that has
/// ended when nothing has yet.
async fn closure_of(host: &Host, session_id: SessionId) -> ClosureRecord {
    let mut client = host.client().await;
    let read: SessionReadResult = client
        .request(Method::SessionRead, &SessionReadParams { session_id })
        .await
        .expect("the call reaches the daemon")
        .expect("the session reads")
        .to_typed()
        .expect("decodes");
    read.session
        .closure
        .0
        .expect("a session whose worker has ended is closed")
}

/// The registry's closure for the session, read while no daemon runs.
fn recorded_closure(
    environment: &kr_ipc::paths::EnvironmentPaths,
    session_id: SessionId,
) -> Option<ClosureRecord> {
    Registry::open(
        environment.registry_database(),
        environment.environment_id(),
    )
    .expect("the registry")
    .closure(session_id)
    .expect("the registry answers")
}

/// KR-REQ-24.18: a worker that went with an earlier boot is closed as the host's restart by a
/// daemon that started again in the boot, which has forgotten that it left the session: the worker's
/// own record of its processes names the boot it ran in.
///
/// The first start finds the session of an earlier boot held by another recovery and leaves it. The
/// daemon stops, the recovery lets go, and the daemon starts again in the same boot, where it runs
/// no pass over the sessions of an earlier boot. Two sessions that a crash in this boot left are
/// beside it as controls: one whose worker's record names this boot, and one whose record names a
/// boot of another kind, which this host cannot compare with its own. Both close as the crashes they
/// are.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restart_in_the_boot_closes_a_worker_of_an_earlier_boot_as_the_hosts_restart() {
    let owner = DeviceKeys::generate().expect("owner keys");
    let stopped = Host::start(&owner).await.shut_down().await;
    let environment = stopped.tree().environment();

    // The environment's last start was in an earlier boot of this host's kind, and a session of it
    // has a worker that has ended.
    let here = kr_ipc::identity::boot_identity().expect("this boot");
    let mut earlier_value = here.value.as_slice().to_vec();
    earlier_value[0] ^= 0xff;
    let earlier_boot = BootIdentity {
        source: here.source,
        value: Bytes::new(earlier_value),
    };
    kr_ipc::paths::write_owner_only_file(
        &environment
            .state_dir()
            .join(kr_controller::service::BOOT_FILE),
        &kr_cbor::to_canonical_vec(&earlier_boot).expect("encodes"),
    )
    .expect("the record of the last boot is written");
    let ended_earlier = kr_ipc::identity::ended_process_identity(4_000_003);
    let (earlier, earlier_display) =
        recorded_worker_with_a_record(&environment, &ended_earlier, &earlier_boot);

    // Another recovery holds that session for as long as the first daemon runs.
    let recovery = ArchiveService::new(environment.clone())
        .take_ownership(earlier, earlier_display, &ended_earlier)
        .expect("another recovery holds the session");
    let settings = stopped.settings().clone();
    let host = stopped.start(settings.clone()).await;
    let stopped = host.shut_down().await;
    drop(recovery);
    assert!(
        recorded_closure(&environment, earlier).is_none(),
        "the first daemon left the session it could not take"
    );

    // A crash in this boot leaves two more, and the daemon starts again in this boot.
    let ended_here = kr_ipc::identity::ended_process_identity(4_000_004);
    let (here_session, _) = recorded_worker_with_a_record(&environment, &ended_here, &here);
    let ended_unlike = kr_ipc::identity::ended_process_identity(4_000_005);
    let unlike = BootIdentity {
        source: if here.source == BootIdentitySource::BootTime {
            BootIdentitySource::LinuxBootId
        } else {
            BootIdentitySource::BootTime
        },
        value: Bytes::new(vec![0x5c; 16]),
    };
    let (unlike_session, _) = recorded_worker_with_a_record(&environment, &ended_unlike, &unlike);
    let host = stopped.start(settings).await;

    let went_with_the_boot = closure_of(&host, earlier).await;
    assert_eq!(
        went_with_the_boot.reason,
        ClosureReason::HostShutdown,
        "a worker whose record names an earlier boot went with it, whatever this daemon remembers"
    );
    assert!(
        went_with_the_boot.surviving.is_empty(),
        "and owned nothing that outlived the boot: {went_with_the_boot:?}"
    );
    assert_eq!(
        closure_of(&host, here_session).await.reason,
        ClosureReason::WorkerCrash,
        "control: a worker of this boot that ended is a crash"
    );
    assert_eq!(
        closure_of(&host, unlike_session).await.reason,
        ClosureReason::WorkerCrash,
        "control: a record of a boot this host cannot compare with its own is not an earlier boot"
    );
    host.stop().await;
}

/// Waits until the restore list's file holds every change made so far, and fails the case at a
/// bound: a disk that holds a write, or a daemon that never ends one, must not stop the suite.
async fn restore_settled(host: &Host) {
    tokio::time::timeout(PATIENCE, host.controller().restore_settled())
        .await
        .expect("the restore list's file did not settle");
}

fn restore_list(environment: &kr_ipc::paths::EnvironmentPaths) -> kr_controller::restore::List {
    let bytes = kr_ipc::paths::read_owner_only_file(
        &environment
            .state_dir()
            .join(kr_controller::restore::RESTORE_FILE),
        1 << 20,
    )
    .expect("the list is readable")
    .expect("the list is there");
    kr_controller::restore::List::parse(&bytes).expect("the list is one this host wrote")
}

fn listed(session_id: SessionId, order: u64) -> kr_controller::restore::Entry {
    kr_controller::restore::Entry {
        session_id,
        order,
        folder: None,
        last_folder: None,
        closed_at_ms: None,
        state: kr_controller::restore::State::Listed,
        offered_at_ms: None,
    }
}

/// The list is frozen as the offer once, at the first start in a new boot and after that start has
/// written the earlier boot's closures; a start in the same boot freezes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_in_a_new_boot_freezes_the_list_once_and_after_the_closures() {
    use kr_controller::restore::State;

    let owner = DeviceKeys::generate().expect("owner keys");
    let stopped = Host::start(&owner).await.shut_down().await;
    let environment = stopped.tree().environment();
    let here = kr_ipc::identity::boot_identity().expect("this boot");
    let mut earlier_value = here.value.as_slice().to_vec();
    earlier_value[0] ^= 0xff;
    let earlier_boot = BootIdentity {
        source: here.source,
        value: Bytes::new(earlier_value),
    };
    kr_ipc::paths::write_owner_only_file(
        &environment
            .state_dir()
            .join(kr_controller::service::BOOT_FILE),
        &kr_cbor::to_canonical_vec(&earlier_boot).expect("encodes"),
    )
    .expect("the record of the last boot is written");

    // The earlier boot made two sessions: one has a worker that went with the boot, and the
    // other left no worker of its own to find.
    let ended_earlier = kr_ipc::identity::ended_process_identity(4_000_013);
    let (with_a_worker, _) =
        recorded_worker_with_a_record(&environment, &ended_earlier, &earlier_boot);
    let without_a_worker = SessionId::new(Uuid::from_bytes([0x61; 16]));
    let mut list = kr_controller::restore::List {
        version: kr_controller::restore::RECORD_VERSION,
        boot: Some(earlier_boot),
        next_order: 2,
        entries: vec![listed(with_a_worker, 0), listed(without_a_worker, 1)],
    };
    kr_ipc::paths::write_owner_only_file(
        &environment
            .state_dir()
            .join(kr_controller::restore::RESTORE_FILE),
        &list.encode().expect("encodes"),
    )
    .expect("the list is written");

    let settings = stopped.settings().clone();
    let host = stopped.start(settings.clone()).await;
    restore_settled(&host).await;
    let after_the_closures = restore_list(&environment);
    assert_eq!(after_the_closures.boot, Some(here.clone()));
    let offered: Vec<_> = after_the_closures
        .entries
        .iter()
        .map(|entry| (entry.session_id, entry.state))
        .collect();
    assert_eq!(
        offered,
        vec![
            (with_a_worker, State::Offered),
            (without_a_worker, State::Offered)
        ],
        "the session whose worker the start closed is offered: the list is frozen after the closures"
    );
    assert_eq!(
        closure_of(&host, with_a_worker).await.reason,
        ClosureReason::HostShutdown
    );
    assert!(
        after_the_closures.entries[0].closed_at_ms.is_some(),
        "the closure was written before the freeze, so its time is on the entry"
    );
    assert!(after_the_closures.entries[1].closed_at_ms.is_none());
    let stopped = host.shut_down().await;

    // The daemon starts again in this boot, with a session this boot made on the list.
    let ended_here = kr_ipc::identity::ended_process_identity(4_000_014);
    let (made_here, _) = recorded_worker_with_a_record(&environment, &ended_here, &here);
    list = restore_list(&environment);
    list.entries.push(listed(made_here, 2));
    list.next_order = 3;
    kr_ipc::paths::write_owner_only_file(
        &environment
            .state_dir()
            .join(kr_controller::restore::RESTORE_FILE),
        &list.encode().expect("encodes"),
    )
    .expect("the list is written");
    let host = stopped.start(settings).await;
    restore_settled(&host).await;
    let again = restore_list(&environment);
    let state_of_each: Vec<_> = again
        .entries
        .iter()
        .map(|entry| (entry.session_id, entry.state))
        .collect();
    assert_eq!(
        state_of_each,
        vec![
            (with_a_worker, State::Offered),
            (without_a_worker, State::Offered),
            (made_here, State::Listed)
        ],
        "a start in the same boot freezes nothing, so a session of this boot is not offered"
    );
    assert_eq!(
        again.entries[0].offered_at_ms, after_the_closures.entries[0].offered_at_ms,
        "and the offer is the one made at the first start"
    );
    host.stop().await;
}

/// Writes the list as an earlier run of the host left it.
fn write_restore_list(
    environment: &kr_ipc::paths::EnvironmentPaths,
    list: &kr_controller::restore::List,
) {
    kr_ipc::paths::write_owner_only_file(
        &environment
            .state_dir()
            .join(kr_controller::restore::RESTORE_FILE),
        &list.encode().expect("encodes"),
    )
    .expect("the list is written");
}

/// A boot that is not the one the test runs in.
fn another_boot(here: &BootIdentity) -> BootIdentity {
    let mut value = here.value.as_slice().to_vec();
    value[0] ^= 0xff;
    BootIdentity {
        source: here.source,
        value: Bytes::new(value),
    }
}

/// The session and the state of each entry of the list, in its order.
fn states_of(
    list: &kr_controller::restore::List,
) -> Vec<(SessionId, kr_controller::restore::State)> {
    list.entries
        .iter()
        .map(|entry| (entry.session_id, entry.state))
        .collect()
}

/// How the host's record of the boot it last ran in is left.
#[derive(Clone, Copy)]
enum BootRecord {
    Missing,
    Damaged,
}

/// A start in a new boot, where the host's record of the last boot is missing or damaged, so that
/// it closes nothing of the earlier boot. The list's session whose worker has gone, and the one
/// whose worker runs, were both on it. Returns the list as the start left it, the session whose
/// worker has gone and the session whose worker runs, for the case to assert on.
async fn start_with_no_usable_boot_record(
    boot_record: BootRecord,
    pid: u32,
) -> (kr_controller::restore::List, SessionId, SessionId) {
    let owner = DeviceKeys::generate().expect("owner keys");
    let stopped = Host::start(&owner).await.shut_down().await;
    let environment = stopped.tree().environment();
    let here = kr_ipc::identity::boot_identity().expect("this boot");
    let earlier_boot = another_boot(&here);
    let boot_path = environment
        .state_dir()
        .join(kr_controller::service::BOOT_FILE);
    match boot_record {
        BootRecord::Missing => {
            std::fs::remove_file(&boot_path).expect("the record of the last boot is removed");
        }
        BootRecord::Damaged => {
            kr_ipc::paths::write_owner_only_file(&boot_path, b"\xff not a boot")
                .expect("the record of the last boot is damaged");
        }
    }

    // The list was last used in another boot. One session left a worker's row for a worker that
    // has ended; the other's worker runs.
    let ended = kr_ipc::identity::ended_process_identity(pid);
    let gone = recorded_ended_worker(&environment, &ended);
    let worker = Worker::start(stopped.tree(), CURRENT).await;
    write_restore_list(
        &environment,
        &kr_controller::restore::List {
            version: kr_controller::restore::RECORD_VERSION,
            boot: Some(earlier_boot),
            next_order: 2,
            entries: vec![listed(gone, 0), listed(worker.session_id, 1)],
        },
    );

    let settings = stopped.settings().clone();
    let host = stopped.start(settings).await;
    restore_settled(&host).await;
    let after = restore_list(&environment);
    let running = worker.session_id;
    net_support::worker::stop_with_workers(host, [worker]).await;
    (after, gone, running)
}

/// A start whose boot file is missing still offers the sessions of the earlier boot.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_with_no_boot_file_offers_a_session_whose_worker_has_ended() {
    use kr_controller::restore::State;

    let (after, gone, running) =
        start_with_no_usable_boot_record(BootRecord::Missing, 4_000_021).await;
    assert_eq!(
        after.boot,
        Some(kr_ipc::identity::boot_identity().expect("this boot")),
        "the list's own stamp told a new boot, whatever the boot file said"
    );
    assert_eq!(
        states_of(&after),
        vec![(gone, State::Offered), (running, State::Listed)],
        "a worker's row is no evidence that the worker lives: the session whose worker has ended \
         is offered, and the one whose worker the kernel says runs is not"
    );
}

/// A start whose boot file is damaged still offers the sessions of the earlier boot.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_with_a_damaged_boot_file_offers_a_session_whose_worker_has_ended() {
    use kr_controller::restore::State;

    let (after, gone, running) =
        start_with_no_usable_boot_record(BootRecord::Damaged, 4_000_022).await;
    assert_eq!(
        after.boot,
        Some(kr_ipc::identity::boot_identity().expect("this boot")),
        "the list's own stamp told a new boot, whatever the boot file said"
    );
    assert_eq!(
        states_of(&after),
        vec![(gone, State::Offered), (running, State::Listed)],
        "a worker's row is no evidence that the worker lives: the session whose worker has ended \
         is offered, and the one whose worker the kernel says runs is not"
    );
}

/// A closure with the given reason and time.
fn closure_at(session_id: SessionId, reason: ClosureReason, closed_at_ms: u64) -> ClosureRecord {
    ClosureRecord {
        session_id,
        session_epoch: SessionEpoch::V1,
        reason,
        root_exit_code: Nullable::null(),
        root_signal: Nullable::null(),
        terminated: Vec::new(),
        surviving: Vec::new(),
        ownership_coverage: OwnershipCoverage::Incomplete,
        durability: Durability::Durable,
        closed_at_ms: TimestampMs::new(closed_at_ms),
    }
}

/// A closure that the registry holds and the list does not reaches the list before
/// the freeze, as when the host stopped between the registry's write and the list's own call.
///
/// A session closed on request is not offered, and one closed otherwise is offered with the time
/// that the registry gives its closure.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_closure_that_the_registry_holds_and_the_list_lacks_is_applied_before_the_freeze() {
    use kr_controller::restore::State;

    let owner = DeviceKeys::generate().expect("owner keys");
    let stopped = Host::start(&owner).await.shut_down().await;
    let environment = stopped.tree().environment();
    let here = kr_ipc::identity::boot_identity().expect("this boot");
    let earlier_boot = another_boot(&here);
    kr_ipc::paths::write_owner_only_file(
        &environment
            .state_dir()
            .join(kr_controller::service::BOOT_FILE),
        &kr_cbor::to_canonical_vec(&earlier_boot).expect("encodes"),
    )
    .expect("the record of the last boot is written");

    let asked = SessionId::new(Uuid::from_bytes([0x71; 16]));
    let crashed = SessionId::new(Uuid::from_bytes([0x72; 16]));
    let unrecorded = SessionId::new(Uuid::from_bytes([0x73; 16]));
    let crashed_at = 1_700_000_100_000;
    {
        let mut registry = Registry::open(
            environment.registry_database(),
            environment.environment_id(),
        )
        .expect("the registry");
        registry
            .record_closure(&closure_at(
                asked,
                ClosureReason::CloseRequested,
                1_700_000_000_000,
            ))
            .expect("the closure is recorded");
        registry
            .record_closure(&closure_at(crashed, ClosureReason::WorkerCrash, crashed_at))
            .expect("the closure is recorded");
    }
    write_restore_list(
        &environment,
        &kr_controller::restore::List {
            version: kr_controller::restore::RECORD_VERSION,
            boot: Some(earlier_boot),
            next_order: 3,
            entries: vec![listed(asked, 0), listed(crashed, 1), listed(unrecorded, 2)],
        },
    );

    let settings = stopped.settings().clone();
    let host = stopped.start(settings).await;
    restore_settled(&host).await;
    let after = restore_list(&environment);
    assert_eq!(
        states_of(&after),
        vec![(crashed, State::Offered), (unrecorded, State::Offered)],
        "a session that was closed on request is not offered, and the other two sessions are"
    );
    assert_eq!(
        after.entries[0].closed_at_ms,
        Some(crashed_at),
        "the closure's time reached the entry before the freeze"
    );
    assert_eq!(
        after.entries[1].closed_at_ms, None,
        "control: a session with no closure has no time of close"
    );
    host.stop().await;
}
