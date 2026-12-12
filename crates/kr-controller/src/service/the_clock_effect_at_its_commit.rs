//! What the establishment of the host's clock asks again where it commits.
//!
//! An establishment spends the owner's confirmation, ends the host's distrust of its clock and a
//! lost clock continuity, and records its action, all in one transaction that commits while the
//! connection's registration is held standing. The owner's confirmation, the registration, the
//! fence this host may owe and the deadline the request was admitted under can each change while
//! it waits for the clock or for the directory's connection, so these tests stop the effect before
//! it takes either, or inside its commit, with a pause of this host's own, change one thing, and
//! let it go on. One more case changes it after the commit's guard has asked and before the
//! directory's connection is held, which the ask inside the transaction answers.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kr_protocol::confirmation::{HostClockEstablishParams, HostClockEstablishResult};
use kr_protocol::error::ErrorCode;
use kr_protocol::ids::ActionId;
use kr_protocol::method::Method;

use super::a_policy_commit_and_an_owner_answer::{Rig, finish};
use super::an_owner_establishes_the_clock::{
    Door, code, confirmed_at, distrusting, paired, proven, registry,
};
use crate::service::net::devices::CommitFn;
use crate::service::net::owner::Caller;

/// Where the effect is stopped.
#[derive(Clone, Copy, Debug)]
enum At {
    /// After it chose the confirmation it spends, before it takes the clock and the directory.
    BeforeTheClock,
    /// After the effect is handed to its commit's guard, before the guard holds the registration
    /// and asks it, and before the clock and the directory's connection are taken.
    BeforeTheRegistrationHold,
}

/// What lapses while the effect waits.
#[derive(Clone, Copy, Debug)]
enum Lapse {
    /// The host gains an owner, which ends the terminal's authority.
    AnOwnerAppears,
    /// The deadline the request was admitted under passes.
    TheDeadlinePasses,
    /// The host owes a fence it could not raise.
    AFenceIsOwed,
    /// The connection's registration is withdrawn.
    TheRegistrationIsWithdrawn,
}

/// Stops the effect at `at`, lets `lapse` happen, and lets it go on: it is refused, and nothing it
/// would have written is.
async fn an_establishment_that_lapses_while_it_waits(at: At, lapse: Lapse) {
    let what = format!("{lapse:?} {at:?}");
    let (temp, controller, continuous, ..) = distrusting().await;
    let door = Door::open(&temp, &controller).await;
    let challenge = door.challenge().await;
    door.answer(&challenge.request).await.expect("answered");
    let pauses = &controller.owner_authority().pauses;
    let (arrived, go) = match at {
        At::BeforeTheClock => pauses.before_the_transaction.arm(),
        At::BeforeTheRegistrationHold => pauses.before_the_registration_hold.arm(),
    };
    let attempt = tokio::spawn({
        let door = door.clone();
        async move { door.establish().await }
    });
    arrived.await.expect("the effect reached the wait");

    match lapse {
        Lapse::AnOwnerAppears => {
            registry(&temp)
                .execute(
                    "INSERT INTO host_owner (id, how, established_at_ms) VALUES (0, 'migrated', 1)",
                    [],
                )
                .expect("the host gains an owner");
        }
        Lapse::TheDeadlinePasses => continuous.advance(Duration::from_secs(61)),
        Lapse::AFenceIsOwed => controller.hold_fence(true),
        Lapse::TheRegistrationIsWithdrawn => {
            controller.admitted_write().remove(&door.connection_id());
        }
    }
    go.send(()).expect("the effect goes on");
    let refused = attempt.await.expect("the effect ends");

    let expected = match lapse {
        Lapse::AnOwnerAppears => ErrorCode::OwnerConfirmationRequired,
        _ => ErrorCode::PermissionDenied,
    };
    assert_eq!(code(refused), expected, "{what}");
    assert!(
        !proven(&controller),
        "{what}: the host still distrusts its clock"
    );
    assert_eq!(confirmed_at(&temp), None, "{what}: nothing was written");

    // The control: what lapsed is restored and the same confirmation, which the refusal left
    // answered, establishes the clock. A host that gained an owner stays one.
    match lapse {
        Lapse::AnOwnerAppears => return,
        Lapse::AFenceIsOwed => controller.hold_fence(false),
        Lapse::TheDeadlinePasses | Lapse::TheRegistrationIsWithdrawn => {}
    }
    let door = Door::open(&temp, &controller).await;
    door.establish()
        .await
        .unwrap_or_else(|error| panic!("{what}: the same confirmation establishes it: {error:?}"));
    assert!(proven(&controller), "{what}");
}

/// KR-REQ-09.19, KR-REQ-10.53: authority that lapses while an establishment waits is asked again
/// where it commits. Waiting for the clock, a host that gains an owner no longer takes the
/// terminal's confirmation, and a deadline that passed, a fence the host owes and a registration
/// that was withdrawn each refuse the effect; so do the last three when the effect waits to be
/// handed to its guard, which asks the registration as it takes the hold. Each leaves the clock
/// distrusted and the owner's confirmation answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn authority_that_lapses_while_the_establishment_waits_stops_it() {
    for (at, lapse) in [
        (At::BeforeTheClock, Lapse::AnOwnerAppears),
        (At::BeforeTheClock, Lapse::TheDeadlinePasses),
        (At::BeforeTheClock, Lapse::AFenceIsOwed),
        (At::BeforeTheClock, Lapse::TheRegistrationIsWithdrawn),
        (At::BeforeTheRegistrationHold, Lapse::TheDeadlinePasses),
        (At::BeforeTheRegistrationHold, Lapse::AFenceIsOwed),
        (
            At::BeforeTheRegistrationHold,
            Lapse::TheRegistrationIsWithdrawn,
        ),
    ] {
        an_establishment_that_lapses_while_it_waits(at, lapse).await;
    }
}

/// KR-REQ-09.19, KR-REQ-10.05: a confirmation has a short life on the host's own monotonic clock,
/// and the effect asks it again where it commits. The owner's answer is chosen, the challenge runs
/// out while the effect waits (at either stop, both before the clock and the directory are
/// taken), and the effect is refused as needing a
/// confirmation: nothing is written and the host still distrusts its clock. The control is a new
/// confirmation inside its life, which establishes the clock.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_confirmation_that_runs_out_while_the_establishment_waits_is_not_spent() {
    for at in [At::BeforeTheClock, At::BeforeTheRegistrationHold] {
        let what = format!("{at:?}");
        let (temp, controller, ..) = distrusting().await;
        let door = Door::open(&temp, &controller).await;
        let challenge = door.challenge().await;
        door.answer(&challenge.request).await.expect("answered");
        let pauses = &controller.owner_authority().pauses;
        let (arrived, go) = match at {
            At::BeforeTheClock => pauses.before_the_transaction.arm(),
            At::BeforeTheRegistrationHold => pauses.before_the_registration_hold.arm(),
        };
        let attempt = tokio::spawn({
            let door = door.clone();
            async move { door.establish().await }
        });
        arrived.await.expect("the effect reached the wait");
        controller
            .owner_authority()
            .pass(Duration::from_secs(10 * 60));
        go.send(()).expect("the effect goes on");
        let refused = attempt.await.expect("the effect ends");

        assert_eq!(
            code(refused),
            ErrorCode::OwnerConfirmationRequired,
            "{what}"
        );
        assert!(
            !proven(&controller),
            "{what}: the host still distrusts its clock"
        );
        assert_eq!(confirmed_at(&temp), None, "{what}: nothing was written");

        let door = Door::open(&temp, &controller).await;
        door.the_owner_establishes().await;
        assert!(
            proven(&controller),
            "{what}: a new confirmation establishes it"
        );
    }
}

/// KR-REQ-09.19, KR-REQ-10.05: the signer of the confirmation an establishment chose can lose its
/// authority before the effect commits. An owner device answers the challenge, the effect chooses
/// that answer, the device is revoked while the effect waits, and the commit refuses: the answer
/// was given under authority this host no longer holds, and nothing is written. The control is a
/// new confirmation, which the person at the terminal gives.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_signer_revoked_while_the_establishment_waits_cannot_spend_its_answer() {
    let (temp, controller, ..) = distrusting().await;
    let keys = kr_crypto::keys::DeviceKeys::generate().expect("keys");
    let device = paired(
        &controller,
        &keys,
        0x41,
        &[kr_protocol::rights::ActionRight::HostManage],
        kr_protocol::grant::GrantExpiry::Never,
    );
    let door = Door::open(&temp, &controller).await;
    let challenge = door.challenge().await;
    door.answer_as_device(&challenge.request, &keys)
        .await
        .expect("the owner device answers");
    let (arrived, go) = controller
        .owner_authority()
        .pauses
        .before_the_transaction
        .arm();
    let attempt = tokio::spawn({
        let door = door.clone();
        async move { door.establish().await }
    });
    arrived.await.expect("the effect chose the device's answer");

    controller
        .devices()
        .revoke(device.device_id, kr_ipc::now_ms())
        .expect("the device is revoked");
    go.send(()).expect("the effect goes on");

    assert_eq!(
        code(attempt.await.expect("the effect ends")),
        ErrorCode::OwnerConfirmationRequired
    );
    assert!(!proven(&controller), "the host still distrusts its clock");
    assert_eq!(confirmed_at(&temp), None, "nothing was written");

    door.the_owner_establishes().await;
    assert!(proven(&controller));
}

/// KR-REQ-09.12, KR-REQ-09.19: the registration an establishment was admitted under is held
/// standing from the check to the commit, so a withdrawal is ordered wholly before the effect or
/// wholly after it. The effect is stopped inside its commit, after every row is written and
/// checked and before the commit, and a withdrawal started there does not complete until the
/// effect has committed: it reads the clock as established when it does. A connection that ends
/// there is noted as ended and returns at once, and its registration goes with the commit's end.
///
/// That the withdrawal waits is decided by the lock a withdrawal takes: the registrations are held
/// against it while the effect commits, and the withdrawal has arrived at the lock before the
/// effect goes on. The thread's own reading afterwards shows the order the lock gave.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_withdrawal_started_inside_the_commit_completes_after_it() {
    use std::sync::atomic::Ordering;

    let (temp, controller, ..) = distrusting().await;
    let door = Door::open(&temp, &controller).await;
    let challenge = door.challenge().await;
    door.answer(&challenge.request).await.expect("answered");
    let (arrived, go) = controller.owner_authority().pauses.inside_the_commit.arm();
    let attempt = tokio::spawn({
        let door = door.clone();
        async move { door.establish().await }
    });
    arrived.await.expect("the effect reached its commit");
    let connection_id = door.connection_id();

    controller.deregister(connection_id);
    assert!(
        controller.admitted_read().contains_key(&connection_id),
        "a connection that ends inside the commit is withdrawn when the commit has ended"
    );

    let withdrawal = {
        let controller = Arc::clone(&controller);
        let database = temp.environment().registry_database();
        std::thread::spawn(move || {
            drop(controller.admitted_withdraw());
            rusqlite::Connection::open(database)
                .expect("opens the registry")
                .query_row(
                    "SELECT confirmed_at_ms FROM network_clock WHERE id = 0",
                    [],
                    |row| row.get::<_, Option<i64>>(0),
                )
                .expect("the clock record is readable")
        })
    };
    while controller.withdrawals_waiting.load(Ordering::SeqCst) == 0 {
        tokio::task::yield_now().await;
    }
    assert!(
        controller.commit_hold.try_write().is_err(),
        "the registrations are held against a withdrawal while the effect commits"
    );
    assert!(
        !withdrawal.is_finished(),
        "the withdrawal has not completed inside the commit"
    );
    go.send(()).expect("the effect commits");

    // The connection that ended inside the commit has no registration left when the answer is told,
    // so the caller is not shown the result of an effect that did commit.
    assert_eq!(
        code(attempt.await.expect("the effect ends")),
        ErrorCode::OutcomeUnknown
    );
    assert!(
        withdrawal.join().expect("the withdrawal ends").is_some(),
        "the withdrawal completed after the commit, and found the clock established"
    );
    assert!(
        !controller.admitted_read().contains_key(&connection_id),
        "the connection that ended is withdrawn once the commit has ended"
    );
    assert!(proven(&controller));
}

/// KR-REQ-09.19: a connection that goes away while an establishment is on its way does not cut it.
/// The future awaiting the effect is dropped inside the commit, and the effect still ends with the
/// clock established and the confirmation spent, both or neither: here both, since it had passed
/// every check. A retry of the action is answered from its record.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_connection_that_goes_away_does_not_cut_the_establishment() {
    let (temp, controller, ..) = distrusting().await;
    let door = Door::open(&temp, &controller).await;
    let challenge = door.challenge().await;
    door.answer(&challenge.request).await.expect("answered");
    let (arrived, go) = controller.owner_authority().pauses.inside_the_commit.arm();
    let original = door.mutation(
        Method::HostClockEstablish,
        ActionId::new(kr_ipc::new_uuid()),
        30_000,
        &HostClockEstablishParams {},
    );
    let revision = controller.admitted_revision(door.connection_id()).ok();
    let deadline = Some(door.accepted().deadline);
    let task = tokio::spawn({
        let controller = Arc::clone(&controller);
        let connection_id = door.connection_id();
        let caller = Caller::local(door.actor_id().clone()).landed(controller.pairing_landing(
            connection_id,
            revision,
            deadline,
        ));
        let mutation = original.clone();
        async move {
            let guard = controller.pairing_guard(connection_id, revision, deadline);
            let life = controller.pairing_life(deadline);
            let retained = controller.pairing_standing(connection_id, revision);
            controller
                .pairing_write(
                    || Ok(()),
                    caller,
                    Method::HostClockEstablish,
                    &mutation,
                    retained,
                    guard,
                    life,
                )
                .await
        }
    });
    arrived.await.expect("the effect reached its commit");

    task.abort();
    assert!(
        task.await
            .expect_err("the future was dropped")
            .is_cancelled()
    );
    go.send(()).expect("the effect commits");

    // The effect holds the challenges until it has finished: listing them waits for it.
    let owner = Arc::clone(controller.owner_authority());
    let caller = Caller::local(door.actor_id().clone());
    tokio::task::spawn_blocking(move || owner.pending(&caller))
        .await
        .expect("the listing ends")
        .expect("the owner lists what it can answer");
    assert!(confirmed_at(&temp).is_some(), "the clock was established");
    assert!(proven(&controller));
    let retried: HostClockEstablishResult = door
        .perform(original)
        .await
        .expect("a retry of the action is answered from its record");
    assert_eq!(retried.confirmation_id, challenge.request.confirmation_id);
}

/// KR-REQ-09.19: two copies of one action meet at the record. While the first holds the challenges
/// and has not yet begun its transaction, an exact copy and a request that reuses the identifier
/// wait for the challenges; when the first has committed, the copy is given its result without
/// spending the second answered confirmation, and the reuse is refused without spending it either.
/// A lookup made before the challenges would find no record and spend the second confirmation.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_copies_of_one_action_establish_the_clock_once() {
    let (temp, controller, ..) = distrusting().await;
    let door = Door::open(&temp, &controller).await;
    let first = door.challenge().await;
    door.answer(&first.request).await.expect("answered");
    let second = door.challenge().await;
    door.answer(&second.request).await.expect("answered");

    let owner = Arc::clone(controller.owner_authority());
    let revision = controller.admitted_revision(door.connection_id()).ok();
    let caller = Caller::local(door.actor_id().clone()).landed(controller.pairing_landing(
        door.connection_id(),
        revision,
        Some(door.accepted().deadline),
    ));
    let guard = controller.pairing_guard(
        door.connection_id(),
        revision,
        Some(door.accepted().deadline),
    );
    let admission = caller.admission();
    let action_id = ActionId::new(kr_ipc::new_uuid());
    let digest = |ttl_ms: u64| {
        kr_protocol::digest::mutation_digest(
            &door.mutation(
                Method::HostClockEstablish,
                action_id,
                ttl_ms,
                &HostClockEstablishParams {},
            ),
            door.actor_id(),
        )
        .expect("a digest")
    };
    let boot = controller.boot_epoch;
    let establish = |ttl_ms: u64| {
        let (owner, caller, guard, admission) = (
            Arc::clone(&owner),
            caller.clone(),
            Arc::clone(&guard),
            Arc::clone(&admission),
        );
        let action = (action_id, digest(ttl_ms));
        tokio::task::spawn_blocking(move || {
            owner.establish_clock(
                &caller,
                action,
                boot,
                guard.as_ref(),
                admission.as_ref(),
                &std::sync::atomic::AtomicBool::new(false),
            )
        })
    };

    let (arrived, go) = owner.pauses.before_the_transaction.arm();
    let committing = establish(30_000);
    arrived
        .await
        .expect("the first copy chose its confirmation and holds the challenges");
    let copy = establish(30_000);
    let reuse = establish(30_001);
    // Both are about to wait for the challenges the first one holds before it is let go.
    while owner.pauses.entered.load(Ordering::SeqCst) < 3 {
        tokio::task::yield_now().await;
    }
    go.send(()).expect("the first copy goes on");

    let result: HostClockEstablishResult = committing
        .await
        .expect("the first copy ends")
        .expect("and establishes the clock");
    assert_eq!(result.confirmation_id, first.request.confirmation_id);
    assert_eq!(
        copy.await.expect("the copy ends").expect("and is answered"),
        result,
        "an exact copy is given the first copy's result"
    );
    assert_eq!(
        code(
            reuse
                .await
                .expect("the reuse ends")
                .map_err(|error| error.to_protocol_error())
        ),
        ErrorCode::IdConflict
    );
    let spent: i64 = registry(&temp)
        .query_row(
            "SELECT COUNT(*) FROM owner_confirmations WHERE consumed_at_ms IS NOT NULL",
            [],
            |row| row.get(0),
        )
        .expect("counts the spent confirmations");
    assert_eq!(
        spent, 1,
        "one confirmation was spent, and the second is still answered"
    );
    assert!(proven(&controller));
}

/// KR-REQ-09.12, KR-REQ-09.19: the registration an establishment was admitted under is asked again
/// inside the transaction, after the waits for the clock's state and the directory's connection.
/// The commit's guard takes the hold and asks, and passes. The deadline the request was admitted
/// under then passes while the directory's connection is held elsewhere, and the effect is refused
/// when it gets the connection: nothing is written and the host still distrusts its clock. The
/// control is the same confirmation, which the refusal left answered. The case owns its runtime
/// and daemon, and the establishment reports through a channel with a failure bound, so an
/// establishment that is stuck fails the case where it waits.
#[test]
fn a_deadline_that_passes_after_the_guard_asked_stops_the_establishment_at_the_connection() {
    // The failure bound of each wait of this case, which no sleep decides.
    const BOUND: Duration = Duration::from_secs(60);

    let mut clock = None;
    let rig = Rig::new(async {
        let (temp, controller, continuous, ..) = distrusting().await;
        clock = Some(continuous);
        (temp, controller)
    });
    let continuous = clock.expect("the daemon started");
    let controller = Arc::clone(&rig.controller);
    let door = rig.runtime.block_on(async {
        let door = Door::open(&rig.temp, &controller).await;
        let challenge = door.challenge().await;
        door.answer(&challenge.request).await.expect("answered");
        door
    });

    let owner = Arc::clone(controller.owner_authority());
    let revision = controller.admitted_revision(door.connection_id()).ok();
    let deadline = Some(door.accepted().deadline);
    let caller = Caller::local(door.actor_id().clone()).landed(controller.pairing_landing(
        door.connection_id(),
        revision,
        deadline,
    ));
    let admission = caller.admission();
    let supplied = controller.pairing_guard(door.connection_id(), revision, deadline);
    let (asked, asked_rx) = std::sync::mpsc::channel::<()>();
    let (go_tx, go) = std::sync::mpsc::channel::<()>();
    let (asked, go) = (Mutex::new(asked), Mutex::new(go));
    // The supplied guard takes the hold and asks the registration, then runs what it is handed.
    // What it is handed here says so, waits to be let go on, and then runs the effect.
    let guard: Arc<CommitFn> = Arc::new(move |commit| {
        supplied(&mut || {
            asked
                .lock()
                .expect("the signal")
                .send(())
                .expect("the case is waiting");
            go.lock()
                .expect("the go")
                .recv_timeout(BOUND)
                .expect("the case lets the effect go on");
            commit()
        })
    });
    let action_id = ActionId::new(kr_ipc::new_uuid());
    let digest = kr_protocol::digest::mutation_digest(
        &door.mutation(
            Method::HostClockEstablish,
            action_id,
            30_000,
            &HostClockEstablishParams {},
        ),
        door.actor_id(),
    )
    .expect("a digest");
    let boot = controller.boot_epoch;
    let (ended_tx, ended) = std::sync::mpsc::channel();
    rig.runtime.spawn_blocking(move || {
        let _ = ended_tx.send(owner.establish_clock(
            &caller,
            (action_id, digest),
            boot,
            guard.as_ref(),
            admission.as_ref(),
            &AtomicBool::new(false),
        ));
    });

    asked_rx
        .recv_timeout(BOUND)
        .expect("the guard took the hold and asked the registration");
    // The connection is held here until the deadline has passed, so the effect reaches it, or
    // waits for it, only after the registration has lapsed.
    controller
        .devices()
        .with(|_| {
            go_tx.send(()).expect("the effect goes on");
            continuous.advance(Duration::from_secs(61));
            Ok(())
        })
        .expect("the directory's connection is held");

    let refused = ended
        .recv_timeout(BOUND)
        .expect("the establishment ended inside its bound");
    assert!(
        refused.is_err(),
        "the establishment is refused: the deadline passed after the guard asked and before the \
         directory's connection was held"
    );
    assert_eq!(
        code(refused.map_err(|error| error.to_protocol_error())),
        ErrorCode::PermissionDenied
    );
    assert!(!proven(&controller), "the host still distrusts its clock");
    assert_eq!(confirmed_at(&rig.temp), None, "nothing was written");

    rig.runtime.block_on(async {
        let door = Door::open(&rig.temp, &controller).await;
        door.establish()
            .await
            .expect("the same confirmation establishes the clock");
    });
    assert!(proven(&controller));
    finish(rig);
}

/// KR-REQ-09.19: a raise of a feed refusal that finds the policy's lock held does not hold up an
/// establishment of the clock at its commit. The raise takes the hold on commits, for writing,
/// before it asks for the policy's lock, and the establishment takes that hold, for reading,
/// before the clock's state and the directory's connection, so it waits for the raise wherever
/// the raise waits. The establishment is stopped where its effect is handed to its commit's guard,
/// holding the challenges and neither the hold nor the directory. A policy commit takes the
/// policy's lock and stops there, and the raise takes the registry's guard and the hold and stops.
/// The establishment then asks for the hold, which the raise holds, and the raise finds the
/// policy's lock held: it lets go of the hold and waits for the lock holding nothing, so the
/// establishment commits while the policy commit still holds the lock. Only then is the policy
/// commit let go: it is made, and the raise takes the lock last. A raise that waited for the lock
/// with the hold taken would keep the establishment from its commit for as long as the policy's
/// lock is held. A watchdog ends the process where they wait for each other.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_feed_refusal_that_finds_the_policy_held_does_not_hold_up_an_establishment_at_its_commit()
{
    const BOUND: Duration = Duration::from_secs(20);

    let finished = Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let finished = Arc::clone(&finished);
        std::thread::spawn(move || {
            std::thread::sleep(BOUND * 3);
            if !finished.load(Ordering::SeqCst) {
                eprintln!(
                    "an establishment at its commit, a raise of a feed refusal and a policy \
                     commit wait for each other"
                );
                std::process::exit(1);
            }
        });
    }
    let (temp, controller, ..) = distrusting().await;
    let door = Door::open(&temp, &controller).await;
    let challenge = door.challenge().await;
    door.answer(&challenge.request).await.expect("answered");

    // The establishment stops where its effect has been handed to its commit's guard, before the
    // guard takes the registration's hold: it holds neither the hold nor the directory.
    let (at_the_guard, let_the_establishment_go) = controller
        .owner_authority()
        .pauses
        .before_the_registration_hold
        .arm();
    let establishing = tokio::spawn({
        let door = door.clone();
        async move { door.establish().await }
    });
    at_the_guard
        .await
        .expect("the establishment reached its commit's guard");

    // The policy commit takes the policy's lock and stops there, before it goes on to the
    // directory.
    let (policy_is_held, held_rx) = std::sync::mpsc::channel();
    let (let_the_commit_go, go_rx) = std::sync::mpsc::channel::<()>();
    let committing = tokio::task::spawn_blocking({
        let controller = Arc::clone(&controller);
        move || {
            controller.update_policy(|policy| {
                policy_is_held
                    .send(())
                    .expect("the case waits for the commit");
                go_rx.recv().expect("the case lets the commit go");
                policy.set_offline_validity(Some(kr_protocol::sharing::OfflineValidityPolicy {
                    maximum_offline_ms: kr_protocol::scalars::DurationMs::new(60 * 60 * 1000),
                    last_synchronised_at_ms: kr_protocol::scalars::Nullable::some(
                        kr_protocol::scalars::TimestampMs::new(kr_ipc::now_ms().get()),
                    ),
                }));
            })
        }
    });
    tokio::task::spawn_blocking(move || held_rx.recv_timeout(BOUND))
        .await
        .expect("the wait for the commit ends")
        .expect("the commit takes the policy's lock");

    // The raise stops once it holds the registry's guard and the hold on commits.
    let (holding, let_the_raise_go) = controller.after_the_hold_of_a_feed_refusal.arm();
    let raising = tokio::spawn({
        let controller = Arc::clone(&controller);
        async move {
            controller
                .move_a_feed_refusal(
                    crate::grants::RemoteRefusal::FEED_REMOVED,
                    true,
                    crate::grants::HostPolicy::feed_removed,
                    crate::grants::HostPolicy::set_feed_removed,
                )
                .await;
        }
    });
    tokio::task::spawn_blocking(move || holding.recv_timeout(BOUND))
        .await
        .expect("the wait for the raise ends")
        .expect("the raise holds the hold on commits");

    // The establishment asks for the hold, which the raise holds, and the raise asks for the
    // policy's lock, which the commit holds. The commit is kept there: the establishment commits
    // only if the raise lets go of the hold to wait for the lock.
    let_the_establishment_go
        .send(())
        .expect("the establishment goes on");
    let_the_raise_go.send(()).expect("the raise goes on");
    tokio::time::timeout(BOUND, establishing)
        .await
        .expect("the establishment commits while the raise waits for the policy's lock")
        .expect("the establishment ends")
        .expect("the owner establishes the clock");
    assert!(
        !raising.is_finished(),
        "the raise still waits for the policy's lock, which the policy commit holds"
    );

    // The policy commit goes on: it is made, and the raise takes the lock last.
    let_the_commit_go.send(()).expect("the commit goes on");
    tokio::time::timeout(BOUND, committing)
        .await
        .expect("the commit is made once the establishment has committed")
        .expect("the commit ends")
        .expect("the policy is written");
    tokio::time::timeout(BOUND, raising)
        .await
        .expect("the raise takes the policy's lock once the commit is made")
        .expect("the raise ends");
    assert!(
        controller.feed_refusal.word() & crate::grants::RemoteRefusal::FEED_REMOVED != 0,
        "the refusal stands"
    );
    finished.store(true, Ordering::SeqCst);
}
