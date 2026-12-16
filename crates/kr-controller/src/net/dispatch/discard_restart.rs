//! A process boundary between a paired Clear and the next owner's read.
//! Only this test executable runs. Each case has its own host and clocks.
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use kr_ipc::testing::TempHost;
use kr_protocol::envelope::{ActionTarget, ControlFrame, MutationRequest, ParamsValue, Request};
use kr_protocol::error::ErrorCode;
use kr_protocol::ids::{
    ActionId, ControllerGeneration, DeviceId, DraftId, DraftRevision, RequestId, SessionEpoch,
};
use kr_protocol::method::{Method, MethodVersion};
use kr_protocol::scalars::{Digest256, DurationMs, Nullable};
use kr_protocol::transfer::{
    DraftCreateParams, DraftDiscardParams, DraftDiscardResult, DraftReadCondition, DraftReadParams,
    DraftReadResult, DraftRecord,
};

use super::RemoteConnection;
use super::a_copy_from_a_services_record::EVERY_RIGHT;
use super::a_draft_a_device_writes::result_of;
use super::tests::error_of;
use super::write_boundary::paired_connection;
use crate::service::a_close_a_worker_never_answers as fake;
use crate::service::net::tests::{clocks_that_pass_with_the_boot_and_a_step, daemon_on};
use crate::service::{Controller, ControllerSetup};

const CHILD: &str = "KR_TEST_DISCARD_RESTART_CHILD";
const STOPPED: i32 = 86;

#[derive(serde::Serialize, serde::Deserialize)]
struct Before {
    generation: ControllerGeneration,
    device: DeviceId,
    request: MutationRequest,
    digest: Digest256,
    draft: DraftRecord,
    answer: Option<ControlFrame>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stop {
    Claimed,
    Committed,
    Refused,
}

impl Before {
    fn check(&self, controller: &Controller, retained: bool, removed: bool) {
        let actor = kr_transport::listener::device_principal(&self.device);
        let id = self.request.action_id;
        assert_eq!(
            kr_protocol::digest::mutation_digest(&self.request, &actor).unwrap(),
            self.digest
        );
        let route = controller
            .devices()
            .action_route(&actor, id)
            .unwrap()
            .expect("the device route survives");
        assert_eq!(route.session_id, None);
        assert_eq!(route.payload_digest, Some(self.digest));
        let service = controller.transfer().service();
        let method = Method::DraftDiscard.as_str();
        assert_eq!(
            service
                .retained_action(&actor, id.get(), method, self.digest)
                .unwrap()
                .is_some(),
            retained
        );
        assert!(
            !service
                .claim_is_open(&actor, id.get(), method, self.digest)
                .unwrap()
        );
        let current = service.draft(&actor, self.draft.draft_id);
        if removed {
            assert!(matches!(
                current,
                Err(kr_transfer::TransferError::UnknownDraft { .. })
            ));
        } else {
            assert_eq!(current.unwrap(), self.draft);
        }
    }

    fn stop(&self, temp: &TempHost) -> ! {
        // The parent reads only the test's original request and expectations.
        // All host state must come from reopening the real stores.
        std::fs::write(
            temp.root().join("before.cbor"),
            kr_cbor::to_canonical_vec(self).unwrap(),
        )
        .unwrap();
        std::process::exit(STOPPED)
    }
}

async fn first_process(stop: Stop) -> ! {
    let temp = TempHost::create();
    let (_, clocks) = clocks_that_pass_with_the_boot_and_a_step();
    let controller = daemon_on(&temp, clocks).await;
    let session = fake::open_session(&controller).await;
    let (first, _) = paired_connection(&controller, 71, EVERY_RIGHT);
    let actor = first.device.principal();
    let draft = controller
        .transfer()
        .service()
        .draft_create(
            &actor,
            &DraftCreateParams {
                environment_id: temp.environment_id(),
                device_id: Nullable::null(),
                session_id: Nullable::some(session),
                application_instance_id: Nullable::null(),
                text: "fixture".to_owned(),
            },
            None,
            None,
            None,
        )
        .unwrap()
        .draft;
    let params = DraftDiscardParams {
        draft_id: draft.draft_id,
        expected_transfer_ids: Some(vec![]),
        expected_revision: Some(if stop == Stop::Refused {
            DraftRevision::new(draft.revision.get() + 1)
        } else {
            draft.revision
        }),
    };
    let request = MutationRequest {
        request_id: RequestId::new(1),
        method: Method::DraftDiscard.into(),
        method_version: MethodVersion::V1,
        action_id: ActionId::new(kr_ipc::new_uuid()),
        grant_id: Nullable::null(),
        target: ActionTarget {
            session_id: Nullable::some(session),
            session_epoch: Nullable::some(SessionEpoch::V1),
            ..ActionTarget::environment(temp.environment_id())
        },
        expected: ParamsValue::empty(),
        action_window_id: first
            .windows
            .issue(first.connection_id(), controller.boot_epoch)
            .unwrap()
            .action_window_id,
        requested_ttl_ms: DurationMs::new(60_000),
        params: ParamsValue::from_typed(&params).unwrap(),
    };
    let mut before = Before {
        generation: controller.generation(),
        device: first.device.device_id,
        digest: kr_protocol::digest::mutation_digest(&request, &actor).unwrap(),
        request,
        draft,
        answer: None,
    };
    assert!(
        controller
            .devices()
            .action_route(&actor, before.request.action_id)
            .unwrap()
            .is_none()
    );
    if stop == Stop::Claimed {
        let (arrived, _never_release) = controller.transfer().pause_after_the_outer_check();
        tokio::select! {
            answer = first.mutate(&before.request) => panic!("unexpected answer before the stop: {answer:?}"),
            reached = tokio::task::spawn_blocking(move || arrived.recv_timeout(Duration::from_secs(30))) => {
                reached.unwrap().expect("discard reached the service boundary");
                before.check(&controller,false,false);
                let peer = RemoteConnection::for_test(&controller, first.device.clone());
                let held=peer.read(&after(&before,condition(&before))).await;
                assert_eq!(error_of(&held).code,ErrorCode::OutcomeUnknown);
                before.check(&controller,false,false);
                before.stop(&temp)
            }
        }
    }
    let answer = first.mutate(&before.request).await;
    if stop == Stop::Committed {
        assert_eq!(
            result_of::<DraftDiscardResult>(&answer).draft_id,
            before.draft.draft_id
        );
    } else {
        assert_eq!(error_of(&answer).code, ErrorCode::DraftConflict);
    }
    before.answer = Some(answer);
    before.check(&controller, true, stop == Stop::Committed);
    before.stop(&temp)
}

async fn restart(stop: Stop, case: &str) {
    if std::env::var_os(CHILD).is_some() {
        first_process(stop).await;
    }
    let outer = TempHost::create();
    let root = outer.root().join("first");
    std::fs::create_dir(&root).unwrap();
    let output = tokio::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", case, "--test-threads=1", "--nocapture"])
        .env(CHILD, "1")
        .env("TMPDIR", &root)
        .kill_on_drop(true)
        .output()
        .await
        .unwrap();
    assert_eq!(output.status.code(), Some(STOPPED), "child: {output:?}");
    let mut roots = std::fs::read_dir(root)
        .unwrap()
        .map(|item| item.unwrap().path())
        .filter(|p| p.join("before.cbor").is_file());
    let first = roots.next().expect("a stopped controller");
    assert!(roots.next().is_none());
    let bytes = std::fs::read(first.join("before.cbor")).unwrap();
    let before: Before = kr_cbor::from_canonical_slice(&bytes, &kr_cbor::Limits::DEFAULT).unwrap();
    assert_eq!(before.answer.is_some(), stop != Stop::Claimed);
    let paths = kr_ipc::paths::HostPaths::new(first.join("r"), first.join("s")).unwrap();
    let environment_id = paths.open_environment_id().unwrap();
    assert_eq!(environment_id, before.draft.environment_id);
    let environment = paths.environment(environment_id);
    if stop == Stop::Claimed {
        older_rows(&environment, &before);
    }
    let secrets = environment.secrets_dir();
    let setup = ControllerSetup {
        paths: environment,
        environment_id,
        identity: Box::new(move || {
            let store = kr_crypto::store::open_store_in(&secrets).unwrap();
            Ok(kr_ipc::verify::ControllerIdentity::open(
                store.store.as_ref(),
                environment_id,
                false,
            )
            .unwrap())
        }),
        ..fake::setup(&outer)
    };
    let (step, clocks) = clocks_that_pass_with_the_boot_and_a_step();
    let controller = Controller::start_on_clocks(setup, clocks).await.unwrap();
    assert!(controller.generation().get() > before.generation.get());
    tokio::time::timeout(Duration::from_secs(60), async {
        controller.transfer().until_a_sweep_has_ended().await;
        controller.attention().until_maintenance_has_waited().await;
    })
    .await
    .unwrap();
    let stored = controller
        .devices()
        .record_for_device(before.device)
        .unwrap()
        .expect("the original device");
    let connection = RemoteConnection::for_test(&controller, stored);
    let removed = stop == Stop::Committed;
    before.check(&controller, before.answer.is_some(), removed);
    let (activity, _keep_paused) = controller.transfer().pause_after_the_outer_check();
    check_read(&connection, &before, stop, false).await;
    before.check(&controller, before.answer.is_some(), removed);
    for negotiated in [true, false] {
        let mut next = RemoteConnection::for_test(&controller, connection.device.clone());
        next.draft_clear_negotiated = negotiated;
        let answer = next.mutate(&before.request).await;
        if let Some(expected) = &before.answer {
            assert_eq!(&answer, expected);
        } else {
            assert_eq!(error_of(&answer).code, ErrorCode::OutcomeUnknown);
        }
        before.check(&controller, before.answer.is_some(), removed);
    }
    if before.answer.is_some() {
        // Exercise the real cutoff and the daemon's proof of the clock, with no SQL edits.
        let day = 86_400_000;
        step.store(
            kr_protocol::limits::DEDUPLICATION_RETENTION.get() - day,
            Ordering::SeqCst,
        );
        let sweep = controller
            .transfer()
            .sweep(&Arc::downgrade(&controller))
            .await
            .unwrap();
        assert_eq!(sweep.forgotten_actions, 0);
        before.check(&controller, true, removed);
        step.fetch_add(2 * day, Ordering::SeqCst);
        let sweep = controller
            .transfer()
            .sweep(&Arc::downgrade(&controller))
            .await
            .unwrap();
        assert_eq!(sweep.forgotten_actions, 1);
        before.check(&controller, false, removed);
        check_read(&connection, &before, stop, true).await;
        before.check(&controller, false, removed);
        let answer = connection.mutate(&before.request).await;
        assert_eq!(error_of(&answer).code, ErrorCode::OutcomeUnknown);
        before.check(&controller, false, removed);
    }
    assert_eq!(
        activity.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Empty),
        "a replay re-entered the effect"
    );
    println!(
        "D8604 {stop:?} generation={}=>{} retained={} expired={} removed={removed}",
        before.generation.get(),
        controller.generation().get(),
        before.answer.is_some(),
        before.answer.is_some()
    );
}

fn review(params: DraftReadParams) -> Request {
    Request {
        request_id: RequestId::new(2),
        method: Method::DraftRead.into(),
        method_version: MethodVersion::V1,
        params: ParamsValue::from_typed(&params).unwrap(),
    }
}

fn condition(before: &Before) -> DraftReadCondition {
    DraftReadCondition {
        action_id: before.request.action_id,
        payload_digest: before.digest,
    }
}

fn after(before: &Before, check: DraftReadCondition) -> Request {
    review(DraftReadParams {
        draft_id: before.draft.draft_id,
        after_discard: Some(check),
    })
}

async fn check_read(connection: &RemoteConnection, before: &Before, stop: Stop, expired: bool) {
    // Require the same parameter bytes and the same ordinary owner answer across versions.
    #[derive(serde::Serialize)]
    struct Earlier {
        draft_id: DraftId,
    }
    let draft_id = before.draft.draft_id;
    let plain = review(DraftReadParams::plain(draft_id));
    assert_eq!(
        plain.params,
        ParamsValue::from_typed(&Earlier { draft_id }).unwrap()
    );
    let ordinary = connection.read(&plain).await;
    let exact = condition(before);
    let checked = connection.read(&after(before, exact)).await;
    if stop == Stop::Committed {
        // A deleted draft is never a successful review, even if the receipt has expired.
        assert_eq!(error_of(&ordinary).code, ErrorCode::InvalidArgument);
        assert_eq!(checked, ordinary);
    } else {
        let shown: DraftReadResult = result_of(&ordinary);
        assert_eq!(shown.draft_id, draft_id);
        assert_eq!(shown.environment_id, before.draft.environment_id);
        assert_eq!(shown.session_id, before.draft.session_id);
        assert_eq!(shown.revision, before.draft.revision);
        assert_eq!(shown.state, before.draft.state);
        assert!(shown.files.is_empty());
        if stop == Stop::Refused && !expired {
            assert_eq!(error_of(&checked).code, ErrorCode::OutcomeUnknown);
        } else {
            // This is only a snapshot after quiescence. Exact repeat must still be unknown.
            assert_eq!(checked, ordinary);
            let mut wrong = exact;
            wrong.payload_digest = Digest256::from_bytes([0x71; 32]);
            assert_ne!(wrong.payload_digest, exact.payload_digest);
            assert_eq!(
                error_of(&connection.read(&after(before, wrong)).await).code,
                ErrorCode::OutcomeUnknown
            );
            let absent = DraftReadCondition {
                action_id: ActionId::new(kr_ipc::new_uuid()),
                ..exact
            };
            assert_eq!(
                error_of(&connection.read(&after(before, absent)).await).code,
                ErrorCode::OutcomeUnknown
            );
        }
    }
    if stop == Stop::Claimed {
        let controller = &connection.controller;
        let mut unselected = RemoteConnection::for_test(controller, connection.device.clone());
        unselected.draft_clear_negotiated = false;
        for query in [&plain, &after(before, exact)] {
            assert_eq!(
                error_of(&unselected.read(query).await).code,
                ErrorCode::UnsupportedCapability
            );
        }
        let actor = connection.device.principal();
        let stale = legacy_condition();
        let legacy = controller
            .devices()
            .action_route(&actor, stale.action_id)
            .unwrap()
            .unwrap();
        assert!(legacy.payload_digest.is_none());
        assert_eq!(
            error_of(&connection.read(&after(before, stale)).await).code,
            ErrorCode::OutcomeUnknown
        );
        let worker = worker_condition();
        let held = controller
            .devices()
            .action_route(&actor, worker.action_id)
            .unwrap()
            .unwrap();
        assert_eq!(held.session_id, before.draft.session_id.0);
        assert_eq!(held.payload_digest, Some(worker.payload_digest));
        assert_eq!(
            error_of(&connection.read(&after(before, worker)).await).code,
            ErrorCode::OutcomeUnknown
        );
        check_local(controller, before).await;
        assert_eq!(connection.read(&after(before, exact)).await, ordinary);
    }
}

async fn check_local(controller: &Arc<Controller>, before: &Before) {
    // Give the local caller a real draft of its own. A foreign draft would fail both reads.
    let owner = kr_protocol::ids::ActorId::new("local:test").unwrap();
    let service = controller.transfer().service();
    let draft = service
        .draft_create(
            &owner,
            &DraftCreateParams {
                environment_id: before.draft.environment_id,
                device_id: Nullable::null(),
                session_id: Nullable::null(),
                application_instance_id: Nullable::null(),
                text: "local fixture".to_owned(),
            },
            None,
            None,
            None,
        )
        .unwrap()
        .draft;
    let plain = review(DraftReadParams::plain(draft.draft_id));
    let ordinary = controller.local_read(&owner, &plain).await.0;
    assert_eq!(
        result_of::<DraftReadResult>(&ordinary).draft_id,
        draft.draft_id
    );
    let params = DraftReadParams {
        draft_id: draft.draft_id,
        after_discard: Some(condition(before)),
    };
    assert!(service.draft_read(&owner, &params).is_err());
    let checked = controller.local_read(&owner, &review(params)).await.0;
    assert_eq!(error_of(&checked).code, ErrorCode::UnsupportedCapability);
    assert_eq!(controller.local_read(&owner, &plain).await.0, ordinary);
    assert_eq!(service.draft(&owner, draft.draft_id).unwrap(), draft);
}

fn legacy_condition() -> DraftReadCondition {
    DraftReadCondition {
        action_id: ActionId::new(kr_protocol::scalars::Uuid::from_bytes([42; 16])),
        payload_digest: Digest256::from_bytes([42; 32]),
    }
}

fn worker_condition() -> DraftReadCondition {
    DraftReadCondition {
        action_id: ActionId::new(kr_protocol::scalars::Uuid::from_bytes([43; 16])),
        payload_digest: Digest256::from_bytes([43; 32]),
    }
}

// Seed two independent old rows only while the first process is gone. Leave the
// original claim and the whole transfer journal untouched.
fn older_rows(environment: &kr_ipc::paths::EnvironmentPaths, before: &Before) {
    let actor = kr_transport::listener::device_principal(&before.device);
    let db = rusqlite::Connection::open_with_flags(
        environment.registry_database(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
    )
    .unwrap();
    let old = legacy_condition();
    let worker = worker_condition();
    let session = before.draft.session_id.0.unwrap();
    assert_eq!(db.execute(
        "INSERT INTO network_actions (actor_id,action_id,session_id,payload_digest,recorded_at_ms)
         VALUES (?1,?2,NULL,NULL,1),(?1,?3,?4,?5,1)",
        rusqlite::params![actor.as_str(),old.action_id.get().as_bytes().as_slice(),
            worker.action_id.get().as_bytes().as_slice(),session.get().as_bytes().as_slice(),
            worker.payload_digest.as_bytes().as_slice()]).unwrap(),2);
}

macro_rules! restart_case {
    ($name:ident, $stop:ident) => {
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn $name() {
            restart(
                Stop::$stop,
                concat!(
                    "service::net::dispatch::discard_restart::",
                    stringify!($name)
                ),
            )
            .await;
        }
    };
}

restart_case!(claimed_without_an_answer_after_process_exit, Claimed);
restart_case!(
    committed_answer_then_real_expiry_after_process_exit,
    Committed
);
restart_case!(refused_answer_then_real_expiry_after_process_exit, Refused);
