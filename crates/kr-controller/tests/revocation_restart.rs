//! A revocation whose revision could not be published, finished by the next start.
//!
//! One real daemon on the loopback network with a real worker it adopts, and a share the daemon
//! writes and a device redeems. The registry is made to refuse the revision's update after the
//! revocation's own transaction has committed, and the daemon ends there. What the next start finds
//! is the debt the revocation's transaction wrote.

#![cfg(unix)]

mod net_support;

use std::time::Duration;

use kr_protocol::action::RevocationBarrier;
use kr_protocol::confirmation::{ConfirmationSubject, TransferControlSubject};
use kr_protocol::ids::ActorId;
use kr_protocol::method::Method;
use kr_protocol::sharing::{GrantTransferParams, GrantTransferResult, RoleSelection, SessionRole};
use net_support::pairing::{self as calls, Signer};
use net_support::worker::{Adopted, Worker, share, stop_with_workers};
use net_support::{
    Device, Host, RawDevice, delegated, on_the_host, on_the_session, owned_by, recipient,
};

/// KR-REQ-10.45: a revocation commits its withdrawal and the fence debt it owes in one
/// transaction, and the revision follows from the debt. When the registry cannot publish the
/// revision and the daemon ends there, the next start advances it once and the worker fences it;
/// the repeat of the revocation is answered with a barrier that holds at that revision.
///
/// The fault stays in place until the daemon has stopped, so nothing of the first daemon's debt
/// pass can publish the revision before the restart.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_revocation_whose_revision_could_not_be_published_is_finished_by_the_next_start() {
    let Adopted {
        host,
        owner,
        workers,
    } = Adopted::start(1).await;
    let session_id = workers[0].session_id;
    let (device, record) = recipient(&host, &owner).await;
    let granted = share(
        &host,
        session_id,
        &device,
        &record,
        RoleSelection::plain(SessionRole::Controller),
    )
    .await;
    let before = host.controller().policy().authority_revision();

    let mut client = host.client().await;
    let mutation = client
        .compose(
            Method::GrantRevoke,
            kr_protocol::ids::ActionId::new(kr_ipc::new_uuid()),
            on_the_host(&host),
            &kr_protocol::sharing::GrantRevokeParams {
                grant_id: granted.grant_id,
            },
        )
        .await
        .expect("the revocation is composed");
    let registry = rusqlite::Connection::open(host.tree().environment().registry_database())
        .expect("the registry opens");
    registry
        .execute_batch(
            "CREATE TRIGGER refuse_revision BEFORE UPDATE OF authority_revision ON environment
                 BEGIN SELECT RAISE(ABORT, 'no room'); END;",
        )
        .expect("the fault is in place");

    let refused = client
        .repeat(&mutation)
        .await
        .expect("the daemon answers the call");
    assert!(
        refused.is_err(),
        "a revocation whose revision cannot be published is not answered as done"
    );
    assert_eq!(host.controller().policy().authority_revision(), before);
    assert!(
        !host
            .controller()
            .sharing()
            .grants()
            .fence_owed()
            .expect("readable")
            .is_empty(),
        "the withdrawal committed with the fence it owes"
    );

    // The daemon ends with the fault still in place, and the fault is cleared after.
    drop(client);
    let stopped = host.shut_down().await;
    registry
        .execute_batch("DROP TRIGGER refuse_revision;")
        .expect("the fault is cleared");
    drop(registry);
    let settings = stopped.settings().clone();
    let host = stopped.start(settings).await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        let acknowledged = host.controller().policy().authority_revision().get() > before.get()
            && host
                .controller()
                .revision_pending()
                .await
                .expect("the daemon reports what is pending")
                .is_empty();
        if acknowledged {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the start did not advance the revision and have the worker fence it"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        host.controller().policy().authority_revision().get(),
        before.get() + 1,
        "the start advanced the revision once"
    );
    assert!(
        host.controller()
            .sharing()
            .grants()
            .fence_owed()
            .expect("readable")
            .is_empty()
    );

    let mut client = host.client().await;
    let answered: kr_protocol::sharing::RevocationResult = client
        .repeat(&mutation)
        .await
        .expect("the daemon answers")
        .expect("the revocation is answered from the rows")
        .to_typed()
        .expect("a revocation result");
    assert!(answered.revoked_grants.contains(&granted.grant_id));
    assert_eq!(answered.authority_revision.get(), before.get() + 1);
    assert!(answered.barrier.holds(), "{answered:?}");
    let fenced = answered
        .barrier
        .workers
        .iter()
        .find(|reported| reported.session_id == session_id)
        .expect("the worker is in the barrier");
    assert_eq!(
        fenced.acknowledged_revision.0,
        Some(answered.authority_revision),
        "the worker fenced the revision the start advanced to: {fenced:?}"
    );
    // The answer was rebuilt from the rows the withdrawal wrote, not from an answer kept when
    // it was made, so no record of what the entries of a barrier read is kept beside the claim.
    assert_eq!(
        records_beside_the_claims_of_withdrawals(&host),
        vec![None],
        "an answer rebuilt from the rows of a withdrawal has no record of what its entries read"
    );
    stop_with_workers(host, workers).await;
}

/// How many intents the worker of a restart case takes back.
const SEEDED: usize = 3;

/// Announces the revision in force until its barrier holds and no worker owes a name, as a person
/// reads a result again: a worker that is busy for a moment answers the next announcement.
async fn until_the_revision_holds(host: &Host) -> RevocationBarrier {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        let barrier = host
            .controller()
            .announce_authority_revision()
            .await
            .expect("the revision is announced");
        if barrier.holds()
            && barrier
                .workers
                .iter()
                .all(|worker| worker.names_pending.get() == 0)
        {
            return barrier;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the revision did not hold: {barrier:?}"
        );
        tokio::task::yield_now().await;
    }
}

/// How long the daemon's own asks of a worker can take to settle it when they fail on a loaded
/// runner and the product is correct, counted from the daemon's start.
///
/// A daemon asks a worker the registry holds behind the revision in force at its start and at each
/// pass after, five seconds apart. One ask takes fifteen seconds at most: the ten seconds that a
/// notice has to be acknowledged and the five of the worker's exchange. An ask that fails, because
/// its link did not open or its acknowledgement ran out, is made again after a wait counted from
/// its end, ten seconds after the first failure and then twenty, forty and sixty, and at the first
/// pass that falls after the wait. A refusal costs only the pass.
///
/// Nothing in the case limits how many asks fail, since only load makes one fail. The figure covers
/// four in a row, one for each step of that pace, and then the ask that settles the worker: four
/// times (fifteen seconds of ask and five of pass), the waits of 10, 20, 40 and 60 seconds, and
/// fifteen for the last ask. The wait stays at sixty seconds after the fourth failure, so a fifth
/// adds eighty: a runner that fails that many asks in a row is not loaded and the case ends with
/// its message.
const THE_DAEMONS_ASKS_AT_THEIR_SLOWEST: Duration =
    Duration::from_secs(4 * (15 + 5) + (10 + 20 + 40 + 60) + 15);

/// Waits until the daemon's own ask of its worker has been settled: the registry holds the worker as
/// having acknowledged the revision in force.
///
/// A daemon asks a worker the registry holds behind the revision in force by itself, at its start
/// and at each pass after, and announces that revision to it. A worker that finds its dispatch
/// boundary held answers that it will fence it later, and the ask ends there. A revocation made
/// before the ask is settled is a second announcement beside it: the worker joins the two revisions
/// into one fence, and the result of the newer reads the older one, which the worker cannot say what
/// its fence named for.
///
/// The wait ends by `THE_DAEMONS_ASKS_AT_THEIR_SLOWEST`, which covers the pace of the asks.
async fn until_the_daemon_has_settled_its_own_ask(host: &Host) {
    let revision = host.controller().policy().authority_revision().get();
    let deadline = tokio::time::Instant::now() + THE_DAEMONS_ASKS_AT_THEIR_SLOWEST;
    while acknowledged_in_the_registry(host) < revision {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the daemon's own ask did not settle the worker at revision {revision}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The revision the registry holds the worker as having acknowledged.
fn acknowledged_in_the_registry(host: &Host) -> u64 {
    let registry = rusqlite::Connection::open(host.tree().environment().registry_database())
        .expect("the registry opens");
    let held: i64 = registry
        .query_row("SELECT acknowledged_revision FROM workers", [], |row| {
            row.get(0)
        })
        .expect("the worker is recorded");
    u64::try_from(held).expect("a revision")
}

/// A worker that refused a revocation while it was inside a dispatch transition and fenced it by
/// itself afterwards, a daemon that stopped before it asked the worker about that revision again,
/// and a registry that went `later` revisions on without the daemon announcing them. Returns the
/// daemon that started on that registry, once its start has announced the revision in force and
/// the worker has acknowledged it, the workers, and the revision the registry held for the worker.
///
/// `first_acknowledged` says whether the worker had acknowledged an earlier revocation before the
/// refused one: the registry then holds that revision for it, and holds nothing for it otherwise.
async fn a_daemon_restarted_after_a_worker_fenced_alone(
    first_acknowledged: bool,
    later: u64,
) -> (Host, Vec<Worker>, u64) {
    let Adopted {
        host,
        owner: _,
        workers,
    } = Adopted::start(1).await;
    // The case reads whether anything asked the worker again before the stop, and the daemon's own
    // pass asks a pending worker with the announcement's own first exchange, so it does not ask.
    host.controller().hold_the_pass_asks_for_tests(true);
    let worker = &workers[0];
    let mut acknowledged = 0;
    if first_acknowledged {
        host.controller()
            .revoke_authority()
            .await
            .expect("the revocation is recorded");
        let barrier = until_the_revision_holds(&host).await;
        acknowledged = barrier.authority_revision.get();
        assert_eq!(
            acknowledged_in_the_registry(&host),
            acknowledged,
            "the registry holds the revision the worker acknowledged"
        );
    }
    worker.seed_undispatched_intents(&ActorId::new("device:phone").expect("a principal"), SEEDED);

    let boundary = worker.hold_the_dispatch_boundary().await;
    let refused = tokio::time::timeout(
        Duration::from_secs(60),
        host.controller().revoke_authority(),
    )
    .await
    .expect("the revocation reports")
    .expect("the revocation is recorded");
    assert_eq!(refused.pending(), vec![worker.session_id], "{refused:?}");
    let announced = host.controller().announcements_sent_for_tests().len();
    boundary.release();
    worker.service.fence_what_is_owed_for_tests();
    assert_eq!(
        host.controller().announcements_sent_for_tests().len(),
        announced,
        "nothing asked the worker about the refused revision again before the stop"
    );

    let stopped = host.shut_down().await;
    let environment_id = stopped.tree().environment_id();
    let mut registry = kr_controller::registry::Registry::open(
        stopped.tree().environment().registry_database(),
        environment_id,
    )
    .expect("the registry opens");
    // What a revocation commits before it announces, and the daemon stops before it does.
    for _ in 0..later {
        registry
            .advance_authority_revision()
            .expect("the revision advances");
    }
    drop(registry);
    let settings = stopped.settings().clone();
    let host = stopped.start(settings).await;
    (host, workers, acknowledged)
}

/// KR-REQ-10.45, 09.13: a daemon that restarts asks a worker what it fenced alone before the
/// stop, and the result of the revision its start announces names it.
///
/// The worker refused the revocation while it was inside a dispatch transition and fenced it by
/// itself afterwards, so the names are filed under a revision the daemon never asked about. The
/// registry holds the revision before it for the worker, and the daemon's memory of what it told
/// the worker is gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restarted_daemon_names_what_a_worker_fenced_alone_before_it_stopped() {
    let (host, workers, _) = a_daemon_restarted_after_a_worker_fenced_alone(true, 1).await;
    let barrier = until_the_revision_holds(&host).await;
    let reported = barrier
        .workers
        .iter()
        .find(|reported| reported.session_id == workers[0].session_id)
        .expect("the worker is in the barrier");
    assert_eq!(
        reported.rejected_actions.len(),
        SEEDED,
        "every intent the worker took back on its own is named: {reported:?}"
    );
    stop_with_workers(host, workers).await;
}

/// KR-REQ-10.45, 09.13: a worker the registry holds at nought is read as well. It acknowledged
/// nothing before the refused revocation, so the revisions after nought are the ones it may have
/// fenced alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restarted_daemon_reads_a_worker_the_registry_holds_at_nought() {
    let (host, workers, _) = a_daemon_restarted_after_a_worker_fenced_alone(false, 1).await;
    let barrier = until_the_revision_holds(&host).await;
    let reported = barrier
        .workers
        .iter()
        .find(|reported| reported.session_id == workers[0].session_id)
        .expect("the worker is in the barrier");
    assert_eq!(reported.rejected_actions.len(), SEEDED, "{reported:?}");
    stop_with_workers(host, workers).await;
}

/// KR-REQ-10.45, 09.13: a gap of more revisions than a result carries is read for the newest of
/// them, and the result says that the others are not read.
///
/// The worker fenced the refused revision alone, and the registry then went ten revisions on
/// without the daemon announcing them. The worker was told none of those ten, so it cannot say
/// what its fence named for them, and the result says so for the seven it asks about.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restarted_daemon_reads_the_newest_revisions_of_a_long_gap_and_says_the_rest_are_not_read()
 {
    let (host, workers, acknowledged) =
        a_daemon_restarted_after_a_worker_fenced_alone(true, 10).await;
    let barrier = until_the_revision_holds(&host).await;
    let reported = barrier
        .workers
        .iter()
        .find(|reported| reported.session_id == workers[0].session_id)
        .expect("the worker is in the barrier");
    let revision = barrier.authority_revision.get();
    let asked: std::collections::BTreeSet<u64> = host
        .controller()
        .announcements_sent_for_tests()
        .iter()
        .filter(|sent| sent.evidence_from == 0 && sent.revision > acknowledged)
        .filter(|sent| sent.revision < revision)
        .map(|sent| sent.revision)
        .collect();
    assert_eq!(
        asked,
        (revision - 7..revision).collect(),
        "the worker is asked about the newest seven revisions of the gap"
    );
    assert!(
        reported.detail.contains("cannot say") && reported.detail.contains("not read"),
        "the result says what the worker could not answer for and what it did not read: {:?}",
        reported.detail
    );
    stop_with_workers(host, workers).await;
}

/// KR-REQ-10.45, 09.13: a worker made after revisions advanced is read for the revision in force and
/// no earlier one when the daemon restarts, because it was told none of the earlier revisions and
/// owed no fence for them.
///
/// The registry holds nothing for the worker, as for one that acknowledged nothing, but no fence
/// was owed when the daemon stopped, so nothing the worker could have fenced alone is missing.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restarted_daemon_does_not_read_a_worker_made_after_the_revisions_that_passed_when_no_fence_was_owed()
 {
    a_worker_made_after_the_revisions_that_passed_is_revoked_after_a_restart(false).await;
}

/// KR-REQ-10.45, 09.13: the same, where the worker finds its dispatch boundary held when the
/// daemon's own ask of it at the start arrives, as it does for a moment while another exchange is
/// inside it. The worker owes that revision, and the daemon asks again at a later pass.
///
/// The case forces at least one such refusal and no more than that. It does not force what the
/// refusal can lead to: the daemon's next ask can settle the revision before the revocation, and an
/// ask that fails before its notice is delivered gives the later result the same sentence about
/// the earlier revision as a refusal does.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restarted_daemon_does_not_read_a_worker_that_refused_its_first_ask_after_the_revisions_that_passed()
 {
    a_worker_made_after_the_revisions_that_passed_is_revoked_after_a_restart(true).await;
}

/// Three revocations, a stop, a worker made while the daemon is stopped, a start that adopts it,
/// and one more revocation. Asserts that the result of the revision in force at the restart and the
/// result of the last name nothing of the revisions the worker was never told.
///
/// `refuse_the_first_ask` makes the worker refuse every announcement for its dispatch boundary
/// from before the daemon starts until the case has seen the first refusal: at least one refusal of
/// the daemon's own ask at the start, and any other that arrives before the case ends the refusing.
async fn a_worker_made_after_the_revisions_that_passed_is_revoked_after_a_restart(
    refuse_the_first_ask: bool,
) {
    let owner = kr_crypto::keys::DeviceKeys::generate().expect("owner keys");
    let host = Host::start(&owner).await;
    for _ in 0..3 {
        host.controller()
            .revoke_authority()
            .await
            .expect("the revocation is recorded");
    }
    let stopped = host.shut_down().await;
    let worker = Worker::start_reserved(stopped.tree(), 1).await;
    if refuse_the_first_ask {
        worker.service.refuse_announcements_for_tests(true);
    }
    let settings = stopped.settings().clone();
    let host = stopped.start(settings).await;
    if refuse_the_first_ask {
        tokio::time::timeout(
            THE_DAEMONS_ASKS_AT_THEIR_SLOWEST,
            worker.service.refused_for_the_boundary_beyond(0),
        )
        .await
        .expect("the daemon's start asked the worker, which refused for its boundary");
        worker.service.refuse_announcements_for_tests(false);
    }
    let adopted = Adopted {
        host,
        owner,
        workers: vec![worker],
    };
    adopted.until_adopted(&adopted.workers[0]).await;
    until_the_daemon_has_settled_its_own_ask(&adopted.host).await;

    // The daemon's own ask is the first announcement the worker took in, so the result of the
    // revision in force at the restart is where a worker wrongly taken as recovered reads the
    // revisions that passed before it was made.
    let session_id = adopted.workers[0].session_id;
    let detail_of_the_worker = |barrier: &RevocationBarrier| {
        barrier
            .workers
            .iter()
            .find(|reported| reported.session_id == session_id)
            .expect("the worker is in the barrier")
            .detail
            .clone()
    };
    let at_the_restart = until_the_revision_holds(&adopted.host).await;
    let detail = detail_of_the_worker(&at_the_restart);
    assert!(
        detail.is_empty(),
        "the result of the revision in force at the restart says nothing of revisions the worker was never told: {detail:?}"
    );

    adopted
        .host
        .controller()
        .revoke_authority()
        .await
        .expect("the revocation is recorded");
    let barrier = until_the_revision_holds(&adopted.host).await;
    let detail = detail_of_the_worker(&barrier);
    assert!(
        detail.is_empty(),
        "the result says nothing of revisions the worker was never told: {detail:?}"
    );
    adopted.stop().await;
}

/// How many names one page of the worker's evidence carries in the case that needs a fence of more
/// than one acknowledgement carries.
///
/// Each action the fence takes back is a durable commit of its own, and the daemon waits for the
/// worker's acknowledgement for a bound of its own (five seconds). A fence of the five hundred
/// actions a full page holds twice over lasts as long as five hundred durable writes take, which
/// a loaded disk or a hosted Windows runner makes longer than the bound: the daemon then answers
/// the revocation as pending before the worker has fenced, and not with the answer this case reads.
const NAMES_A_PAGE_CARRIES: usize = 8;

/// A daemon whose worker has a fence of more names than one acknowledgement carries, and the
/// revocation of a share the worker is named in, answered once with names still owing.
struct Owing {
    workers: Vec<Worker>,
    /// The revocation or the transfer, as the local owner sent it: repeating it repeats the action.
    mutation: kr_protocol::envelope::MutationRequest,
    by: Revoked,
    session_id: kr_protocol::ids::SessionId,
    owed: usize,
    /// The devices a transfer's arrangement paired and their connections, which stay open while
    /// the answers are read.
    paired: Paired,
    // Declared last: the directory is removed after every field above has let go of its files.
    host: Host,
}

/// The connections of the devices that a transfer's arrangement paired, and the devices. The
/// connections come first: they are dropped before the endpoints they dial from.
#[derive(Default)]
struct Paired {
    connections: Vec<RawDevice>,
    devices: Vec<Device>,
}

/// What the revocation of [`Owing`] revokes: the share's grant, the device that holds it, or the
/// grant that a transfer of control takes back from the device that gives it up.
#[derive(Clone, Copy)]
enum Revoked {
    Grant,
    Device,
    Transfer,
}

/// What the revocation of one arm acts on, once the arm's setup is made.
enum Aim {
    Grant(kr_protocol::sharing::GrantRevokeParams),
    Device(kr_protocol::sharing::DeviceRevokeParams),
    Transfer(GrantTransferParams),
}

/// The barrier of the answer to the revocation of `by`: a transfer of control answers with the
/// revocation of the grant it took back.
fn the_barrier_of(answer: &kr_protocol::envelope::ParamsValue, by: Revoked) -> RevocationBarrier {
    match by {
        Revoked::Grant | Revoked::Device => {
            answer
                .to_typed::<kr_protocol::sharing::RevocationResult>()
                .expect("a revocation result")
                .barrier
        }
        Revoked::Transfer => {
            answer
                .to_typed::<GrantTransferResult>()
                .expect("a transfer result")
                .revoked
                .barrier
        }
    }
}

/// How long the whole arrangement of [`Owing`] may take, every attempt's start, its request and its
/// shutdown included. It ends an arrangement that is stuck and decides nothing.
const ARRANGEMENT_LIMIT: Duration = Duration::from_secs(180);

/// Arranges [`Owing`]. A worker that is busy for a moment refuses the announcement, and the answer
/// is then pending (section 9): nothing has been fenced, so nothing is owing, and a later
/// announcement does not change the answer the daemon kept of the mutation. When it is pending the
/// arrangement is made again on a new daemon and a new worker, after the daemon and the worker of
/// the attempt have been stopped, until an answer holds. One limit bounds the attempts, and a
/// failure says what each attempt answered.
///
/// With `behind`, the worker was inside a dispatch transition when an earlier revision was
/// announced and refused it, and fenced what it owed by itself afterwards: the revocation's
/// announcement then carries that revision, and the names are filed under it.
///
/// A transfer of control answers with the revocation of the grant it took back, and its
/// arrangement is made again in the same way.
async fn a_revocation_that_left_names_owing(behind: bool, by: Revoked) -> Owing {
    let attempts = std::sync::Mutex::new(Vec::new());
    tokio::time::timeout(
        ARRANGEMENT_LIMIT,
        arrange_until_an_answer_holds(&attempts, behind, by),
    )
    .await
    .unwrap_or_else(|_| {
        panic!(
            "no answer to a revocation held within {ARRANGEMENT_LIMIT:?}: {:#?}",
            attempts.lock().expect("the attempts are listed")
        )
    })
}

async fn arrange_until_an_answer_holds(
    attempts: &std::sync::Mutex<Vec<String>>,
    behind: bool,
    by: Revoked,
) -> Owing {
    loop {
        let started = tokio::time::Instant::now();
        let Adopted {
            host,
            owner,
            workers,
        } = Adopted::start(1).await;
        let session_id = workers[0].session_id;
        if behind {
            // A pass of the daemon asks a worker that stands pending. One that falls after the worker
            // fenced the earlier revision and before the second revocation is announced
            // acknowledges that revision, and the announcement then has nothing owed to read from it.
            host.controller().hold_the_pass_asks_for_tests(true);
        }
        let mut paired = Paired::default();
        let aim = match by {
            Revoked::Grant | Revoked::Device => {
                let (device, record) = recipient(&host, &owner).await;
                let granted = share(
                    &host,
                    session_id,
                    &device,
                    &record,
                    RoleSelection::plain(SessionRole::Controller),
                )
                .await;
                if matches!(by, Revoked::Grant) {
                    Aim::Grant(kr_protocol::sharing::GrantRevokeParams {
                        grant_id: granted.grant_id,
                    })
                } else {
                    Aim::Device(kr_protocol::sharing::DeviceRevokeParams {
                        device_id: record.device_id,
                    })
                }
            }
            // The device that gives control up holds a grant below its owner's, and the transfer
            // takes that grant back for a device that has none.
            Revoked::Transfer => {
                let (boss, boss_record) = recipient(&host, &owner).await;
                let (giver, giver_record) = recipient(&host, &owner).await;
                let (taker, taker_record) = recipient(&host, &owner).await;
                let (above, above_connection) =
                    owned_by(&host, session_id, &boss, &boss_record).await;
                let (held, giving) = delegated(
                    &host,
                    session_id,
                    &above.grant,
                    &above_connection,
                    &giver,
                    &giver_record,
                )
                .await;
                paired.connections.extend([above_connection, giving]);
                paired.devices.extend([boss, giver, taker]);
                Aim::Transfer(GrantTransferParams {
                    session_id,
                    from_grant_id: held.grant_id,
                    to_device_id: taker_record.device_id,
                })
            }
        };
        // Two full pages of the worker's evidence and five names more, so that the names an
        // acknowledgement carries are a part of them.
        workers[0].limit_evidence_page_for_tests(NAMES_A_PAGE_CARRIES);
        let owed = NAMES_A_PAGE_CARRIES * 2 + 5;
        workers[0]
            .seed_undispatched_intents(&ActorId::new("device:phone").expect("a principal"), owed);
        host.controller().limit_evidence_pages_for_tests(0);
        if behind {
            let boundary = workers[0].hold_the_dispatch_boundary().await;
            let refused = tokio::time::timeout(
                Duration::from_secs(60),
                host.controller().revoke_authority(),
            )
            .await
            .expect("the revocation reports")
            .expect("the revocation is recorded");
            assert_eq!(refused.pending(), vec![session_id], "{refused:?}");
            boundary.release();
            workers[0].service.fence_what_is_owed_for_tests();
        }

        let mut client = host.client().await;
        let action_id = kr_protocol::ids::ActionId::new(kr_ipc::new_uuid());
        let mutation = match aim {
            Aim::Grant(params) => {
                client
                    .compose(Method::GrantRevoke, action_id, on_the_host(&host), &params)
                    .await
            }
            Aim::Device(params) => {
                client
                    .compose(Method::DeviceRevoke, action_id, on_the_host(&host), &params)
                    .await
            }
            Aim::Transfer(params) => {
                calls::confirm_subject(
                    host.environment_id,
                    &mut client,
                    ConfirmationSubject::TransferControl(Box::new(TransferControlSubject {
                        params: params.clone(),
                        action_id,
                    })),
                    &Signer::OwnerDevice(&owner),
                )
                .await
                .expect("the owner confirms the transfer");
                client
                    .compose(
                        Method::GrantTransfer,
                        action_id,
                        on_the_session(&host, session_id),
                        &params,
                    )
                    .await
            }
        }
        .expect("the revocation is composed");
        let first = the_barrier_of(
            &client
                .repeat(&mutation)
                .await
                .expect("the daemon answers")
                .expect("the revocation is done"),
            by,
        );
        let given = first
            .workers
            .iter()
            .find(|reported| reported.session_id == session_id)
            .expect("the worker is in the barrier");
        if first.holds() {
            assert!(
                given.names_pending.get() > 0,
                "the names did not all arrive with the first answer: {given:?}"
            );
            drop(client);
            return Owing {
                host,
                workers,
                mutation,
                by,
                session_id,
                owed,
                paired,
            };
        }
        attempts
            .lock()
            .expect("the attempts are listed")
            .push(format!(
                "{:?} after {:?}: {}",
                given.state,
                started.elapsed(),
                given.detail
            ));
        drop(client);
        drop(paired);
        // The workers first, while the tree they serve is there to be written to.
        for worker in workers {
            worker.stop().await;
        }
        host.stop().await;
    }
}

/// The record kept beside the claim of each action that withdrew something.
fn records_beside_the_claims_of_withdrawals(host: &Host) -> Vec<Option<Vec<u8>>> {
    let registry = rusqlite::Connection::open(host.tree().environment().registry_database())
        .expect("the registry opens");
    let mut rows = registry
        .prepare("SELECT reads FROM authority_receipts WHERE withdrawn IS NOT NULL")
        .expect("the receipts are read");
    rows.query_map([], |row| row.get(0))
        .expect("the receipts are read")
        .collect::<Result<_, _>>()
        .expect("the records are read")
}

/// The answers the daemon keeps with a record of what the entries of their barrier read.
fn answers_kept_with_a_record(host: &Host) -> i64 {
    let registry = rusqlite::Connection::open(host.tree().environment().registry_database())
        .expect("the registry opens");
    registry
        .query_row(
            "SELECT COUNT(*) FROM authority_receipts
             WHERE result IS NOT NULL AND reads IS NOT NULL AND length(reads) > 0",
            [],
            |row| row.get(0),
        )
        .expect("the receipts are counted")
}

/// Stops the daemon of `owing` with the names still at the worker, starts it again on the same
/// tree, and repeats the revocation or the transfer until its answer carries every name.
async fn the_repeat_after_a_restart_carries_every_name(owing: Owing) {
    let Owing {
        host,
        workers,
        mutation,
        by,
        session_id,
        owed,
        paired: _paired,
    } = owing;
    let stopped = host.shut_down().await;
    let settings = stopped.settings().clone();
    let host = stopped.start(settings).await;
    host.controller()
        .what_workers_hold_is_read_back_for_tests()
        .await;

    let mut client = host.client().await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        let repeated = the_barrier_of(
            &client
                .repeat(&mutation)
                .await
                .expect("the daemon answers")
                .expect("the revocation is answered"),
            by,
        );
        let carried = repeated
            .workers
            .iter()
            .find(|reported| reported.session_id == session_id)
            .expect("the worker is in the barrier");
        if carried.names_pending.get() == 0 {
            assert_eq!(
                carried.rejected_actions_total.get(),
                owed as u64,
                "the repeat carries every name the worker took back: {carried:?}"
            );
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the repeat never carried the names: {carried:?}"
        );
        tokio::task::yield_now().await;
    }
    stop_with_workers(host, workers).await;
}

/// KR-REQ-10.45, 09.13: a restarted daemon collects the names a revocation left owing, which the
/// repeat of that revocation then carries.
///
/// The daemon is stopped with most of the names still at the worker, as a revocation with more
/// names than one announcement collects leaves them. The worker keeps them for the daemon that
/// took none, and the new daemon asks for them again once it has started. The answer was kept with
/// a record of what its entry read.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restarted_daemon_collects_the_names_a_revocation_left_owing() {
    let owing = a_revocation_that_left_names_owing(false, Revoked::Grant).await;
    assert_eq!(
        answers_kept_with_a_record(&owing.host),
        1,
        "the answer was kept with a record of what its entry read"
    );
    the_repeat_after_a_restart_carries_every_name(owing).await;
}

/// KR-REQ-10.45, 09.13: the answer to the revocation of a device is kept with a record of what the
/// entries of its barrier read, as a grant's is, so that a repeat of it after a restart carries
/// every name the worker took back.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restarted_daemon_collects_the_names_a_device_revocation_left_owing() {
    let owing = a_revocation_that_left_names_owing(false, Revoked::Device).await;
    assert_eq!(
        answers_kept_with_a_record(&owing.host),
        1,
        "the answer was kept with a record of what its entry read"
    );
    the_repeat_after_a_restart_carries_every_name(owing).await;
}

/// KR-REQ-10.45, 09.13, 18.03: the answer to a transfer of control is kept with a record of what
/// the entries of its barrier read, as a revocation's is, so that a repeat of it after a restart
/// reads through it and carries every name the worker took back.
///
/// The giving device's grant is revoked through the barrier while the worker holds more names than
/// one acknowledgement carries. The restarted daemon asks for them again, and the repeat of the
/// transfer, which performs nothing again, shows them.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restarted_daemon_collects_the_names_a_transfer_left_owing() {
    let owing = a_revocation_that_left_names_owing(false, Revoked::Transfer).await;
    assert_eq!(
        answers_kept_with_a_record(&owing.host),
        1,
        "the transfer's answer was kept with a record of what its entry read"
    );
    the_repeat_after_a_restart_carries_every_name(owing).await;
}

/// KR-REQ-10.45, 09.13: a worker that was behind keeps no count for ever.
///
/// The worker refused the announcement of one revision, and the announcement of the revocation
/// after it carried that revision: the answer's entry for the worker read both reports, and the
/// names are filed under the first. The registry holds the worker at the revocation's revision, so
/// the restarted daemon tells it that revision alone and its own entry for the revocation reads the
/// revocation's report alone, unless the repeat reads through what the kept answer read. It is the
/// repeat that does: the daemon holds the report of the earlier revision once it has asked the
/// worker, and the repeat then carries every name.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restarted_daemon_collects_the_names_a_worker_that_was_behind_left_owing() {
    the_repeat_after_a_restart_carries_every_name(
        a_revocation_that_left_names_owing(true, Revoked::Grant).await,
    )
    .await;
}

/// KR-REQ-10.45, 09.13: a restarted daemon asks a worker about the newest eight revocations it
/// acknowledged and no older one.
///
/// A worker that is inside a dispatch transition when it is asked answers that it is, and the
/// daemon asks it again a few times: the daemon's other links to the worker present their
/// generation as the start goes on, and that is such a moment. The walk the daemon makes at a start
/// is eight answered exchanges at most for a worker, and the retries of a refusal for now.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restarted_daemon_asks_a_worker_about_the_newest_eight_revocations_only() {
    let Adopted {
        host,
        owner: _,
        workers,
    } = Adopted::start(1).await;
    let newest_eight = revoke_ten_times(&host).await;

    let stopped = host.shut_down().await;
    let settings = stopped.settings().clone();
    let host = stopped.start(settings).await;
    host.controller()
        .what_workers_hold_is_read_back_for_tests()
        .await;
    let asked = revisions_asked_about(&host);
    assert_eq!(
        asked, newest_eight,
        "the worker is asked about the newest eight revisions it acknowledged and no older one"
    );
    stop_with_workers(host, workers).await;
}

/// KR-REQ-10.45, 09.13: a worker that refuses the walk's ask for the moment, with its dispatch
/// boundary held, is asked again, and the walk goes on to the newest eight revisions and no older
/// one.
///
/// The worker is told to find its boundary held by the walk's second ask and by no other: it takes
/// the boundary itself as that ask arrives and keeps it until it has answered, so the ask made
/// again meets it free whenever the daemon makes it. Nothing here waits for a thread of the case to
/// wake or for a pause to pass. Another holder of the boundary (a generation another link presents,
/// the worker's own maintenance) may refuse an ask as well; each refusal is made up for by one ask
/// again, and the case counts them rather than expect one.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restarted_daemons_walk_asks_a_worker_again_that_refused_it_for_the_moment() {
    let Adopted {
        host,
        owner: _,
        workers,
    } = Adopted::start(1).await;
    let newest_eight = revoke_ten_times(&host).await;
    let stopped = host.shut_down().await;

    let service = std::sync::Arc::clone(&workers[0].service);
    let refused_before = service.refusals_for_the_boundary();
    service.hold_the_boundary_for_one_announcement_after(1);
    let settings = stopped.settings().clone();
    let host = stopped.start(settings).await;
    host.controller()
        .what_workers_hold_is_read_back_for_tests()
        .await;

    let refused = service.refusals_for_the_boundary() - refused_before;
    assert!(
        refused >= 1,
        "the walk's second ask met the boundary held and was refused"
    );
    assert_eq!(
        revisions_asked_about(&host),
        newest_eight,
        "the walk went on past the refusal to the newest eight revisions and no older one"
    );
    let first_pages = host
        .controller()
        .announcements_sent_for_tests()
        .iter()
        .filter(|sent| sent.evidence_from == 0)
        .count();
    assert_eq!(
        first_pages,
        newest_eight.len() + refused,
        "each ask that was refused was made again once"
    );
    stop_with_workers(host, workers).await;
}

/// Revokes this host's authority ten times, each held by the worker before the next, and returns the
/// newest eight revisions the registry holds the worker as having acknowledged.
async fn revoke_ten_times(host: &Host) -> std::collections::BTreeSet<u64> {
    for _ in 0..10 {
        host.controller()
            .revoke_authority()
            .await
            .expect("the revocation is recorded");
        until_the_revision_holds(host).await;
    }
    let held = acknowledged_in_the_registry(host);
    assert!(held > 8, "more revocations than a worker keeps names for");
    (held - 7..=held).collect()
}

/// The revisions the daemon asked the worker for the first page of.
fn revisions_asked_about(host: &Host) -> std::collections::BTreeSet<u64> {
    host.controller()
        .announcements_sent_for_tests()
        .iter()
        .filter(|sent| sent.evidence_from == 0)
        .map(|sent| sent.revision)
        .collect()
}
