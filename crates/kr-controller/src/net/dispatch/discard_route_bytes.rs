//! A controller route must be SQL NULL, not a damaged worker identifier.
use super::a_copy_from_a_services_record::EVERY_RIGHT;
use super::a_draft_a_device_writes::result_of;
use super::tests::error_of;
use super::write_boundary::paired_connection;
use crate::service::a_close_a_worker_never_answers::open_session;
use crate::service::net::tests::{daemon_on, manual_clocks};
use kr_protocol::envelope::{ParamsValue, Request};
use kr_protocol::error::ErrorCode;
use kr_protocol::ids::{ActionId, RequestId};
use kr_protocol::method::{Method, MethodVersion};
use kr_protocol::scalars::{Digest256, Nullable, Uuid};
use kr_protocol::transfer::{
    DraftCreateParams, DraftReadCondition, DraftReadParams, DraftReadResult,
};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_malformed_worker_route_cannot_vouch_for_a_controller_discard() {
    let temp = kr_ipc::testing::TempHost::create();
    let (_, _, clocks) = manual_clocks();
    let controller = daemon_on(&temp, clocks).await;
    let session = open_session(&controller).await;
    let (owner, _) = paired_connection(&controller, 76, EVERY_RIGHT);
    let actor = owner.device.principal();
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
    let request = |after_discard| Request {
        request_id: RequestId::new(1),
        method: Method::DraftRead.into(),
        method_version: MethodVersion::V1,
        params: ParamsValue::from_typed(&DraftReadParams {
            draft_id: draft.draft_id,
            after_discard,
        })
        .unwrap(),
    };
    let plain = owner.read(&request(None)).await;
    assert_eq!(
        result_of::<DraftReadResult>(&plain).draft_id,
        draft.draft_id
    );
    let db = rusqlite::Connection::open_with_flags(
        temp.environment().registry_database(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
    )
    .unwrap();
    db.busy_timeout(std::time::Duration::from_secs(10)).unwrap();
    let mut uncertain = Vec::new();
    for (byte, session_width, digest_width, allow) in [
        (1u8, None, Some(32usize), true),
        (2, Some(16usize), Some(32), false),
        (3, None, None, false),
        (4, None, Some(31), false),
        (5, Some(15), Some(32), false),
        (6, Some(0), Some(32), false),
        (7, Some(17), Some(32), false),
    ] {
        let id = Uuid::from_bytes([byte; 16]);
        let condition = DraftReadCondition {
            action_id: ActionId::new(id),
            payload_digest: Digest256::from_bytes([byte; 32]),
        };
        assert_eq!(db.execute("INSERT INTO network_actions(actor_id,action_id,session_id,payload_digest,recorded_at_ms)
                          VALUES(?1,?2,?3,?4,1)",rusqlite::params![actor.as_str(),id.as_bytes().as_slice(),session_width.map(|n|vec![byte;n]),digest_width.map(|n|vec![byte;n])]).unwrap(),1);
        let answer = owner.read(&request(Some(condition))).await;
        let visible = answer == plain;
        println!(
            "D8604 row={byte} session={session_width:?} digest={digest_width:?} visible={visible}"
        );
        if allow {
            assert_eq!(answer, plain);
        } else if visible {
            uncertain.push(byte);
        } else {
            assert_eq!(error_of(&answer).code, ErrorCode::OutcomeUnknown);
        }
    }
    assert_eq!(
        controller
            .transfer()
            .service()
            .draft(&actor, draft.draft_id)
            .unwrap(),
        draft
    );
    assert!(
        uncertain.is_empty(),
        "non-controller routes accepted: {uncertain:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_exact_readable_owner_route_can_release_a_review() {
    let temp = kr_ipc::testing::TempHost::create();
    let (_, _, clocks) = manual_clocks();
    let controller = daemon_on(&temp, clocks).await;
    let session = open_session(&controller).await;
    let (owner, _) = paired_connection(&controller, 77, EVERY_RIGHT);
    let (other, _) = paired_connection(&controller, 78, EVERY_RIGHT);
    let actor = owner.device.principal();
    let foreign = other.device.principal();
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
    let after = DraftReadCondition {
        action_id: ActionId::new(kr_ipc::new_uuid()),
        payload_digest: Digest256::from_bytes([71; 32]),
    };
    let request = |after_discard| Request {
        request_id: RequestId::new(2),
        method: Method::DraftRead.into(),
        method_version: MethodVersion::V1,
        params: ParamsValue::from_typed(&DraftReadParams {
            draft_id: draft.draft_id,
            after_discard,
        })
        .unwrap(),
    };
    let plain = request(None);
    let checked = request(Some(after));
    let ordinary = owner.read(&plain).await;
    assert_eq!(
        result_of::<DraftReadResult>(&ordinary).draft_id,
        draft.draft_id
    );
    let devices = controller.devices();
    for principal in [&foreign, &actor] {
        devices
            .claim_action_route(
                principal,
                after.action_id,
                None,
                after.payload_digest,
                kr_ipc::now_ms(),
            )
            .unwrap();
        let answer = owner.read(&checked).await;
        if *principal == actor {
            assert_eq!(answer, ordinary);
        } else {
            assert_eq!(error_of(&answer).code, ErrorCode::OutcomeUnknown);
        }
    }
    let wrong = DraftReadCondition {
        payload_digest: Digest256::from_bytes([72; 32]),
        ..after
    };
    assert_eq!(
        error_of(&owner.read(&request(Some(wrong))).await).code,
        ErrorCode::OutcomeUnknown
    );
    // Shadow the table only on this temporary directory connection. The real
    // persisted route and the transfer store remain intact.
    devices
        .with(|db| db.execute_batch("CREATE TEMP VIEW network_actions AS SELECT 1 AS unavailable"))
        .unwrap();
    assert!(
        devices
            .holds_controller_route(&actor, after.action_id, after.payload_digest)
            .is_err()
    );
    let unavailable = owner.read(&checked).await;
    let during = owner.read(&plain).await;
    devices
        .with(|db| db.execute_batch("DROP VIEW temp.network_actions"))
        .unwrap();
    assert_eq!(error_of(&unavailable).code, ErrorCode::OutcomeUnknown);
    assert_eq!(during, ordinary);
    assert_eq!(owner.read(&checked).await, ordinary);
    assert_eq!(
        controller
            .transfer()
            .service()
            .draft(&actor, draft.draft_id)
            .unwrap(),
        draft
    );

    // The route still matches if authority changes while the answer is in hand.
    let (arrived, resume) = controller.pause_retained_lookup();
    let pending = owner.read(&checked);
    tokio::pin!(pending);
    tokio::select! {
        reached = tokio::time::timeout(std::time::Duration::from_secs(30), arrived) => {
            reached.unwrap().unwrap();
        }
        early = &mut pending => panic!("review skipped its final check: {early:?}"),
    }
    controller.hold_fence(true);
    resume.send(()).unwrap();
    let withheld = pending.await;
    controller.hold_fence(false);
    assert_eq!(error_of(&withheld).code, ErrorCode::OutcomeUnknown);
    assert_eq!(owner.read(&checked).await, ordinary);
    *owner.scope.lock().unwrap() = super::opening::Scope::Session {
        session_id: kr_protocol::ids::SessionId::new(kr_ipc::new_uuid()),
        grant_id: owner.device.grant.grant_id,
    };
    assert_eq!(
        error_of(&owner.read(&checked).await).code,
        ErrorCode::InvalidArgument
    );
}
