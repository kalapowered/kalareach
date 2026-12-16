//! Checked Clear across an installed host update, using the same paired device.

use super::{Empty, Host, Prepared, Setup, Updated, bind_the_network_at, door};
use kr_client::session::ComposedMutation;
use kr_client::{ClientError, Session};
use kr_protocol::envelope::{ActionTarget, ParamsValue};
use kr_protocol::error::ErrorCode;
use kr_protocol::ids::{ActionId, DraftId, SessionEpoch, SessionId, TransferId};
use kr_protocol::method::Method;
use kr_protocol::scalars::{DurationMs, Nullable};
use kr_protocol::transfer::{
    DraftCreateParams, DraftCreateResult, DraftDiscardParams, DraftDiscardResult, DraftReadParams,
    DraftReadResult, DraftRecord, DraftState, DraftUpdateParams, DraftUpdateResult,
};

const TTL: DurationMs = DurationMs::new(60_000);

async fn create(link: &Session, target: &ActionTarget) -> DraftRecord {
    let result: DraftCreateResult = link
        .mutate(
            Method::DraftCreate,
            target.clone(),
            None,
            &Empty {},
            &DraftCreateParams {
                environment_id: target.environment_id,
                session_id: target.session_id,
                application_instance_id: Nullable::null(),
                device_id: Nullable::null(),
                text: "before the update".to_owned(),
            },
            TTL,
        )
        .await
        .expect("the paired device creates a draft")
        .to_typed()
        .expect("a draft");
    assert_eq!(result.draft.session_id, target.session_id);
    assert_eq!(result.draft.state, DraftState::Open);
    assert!(result.draft.attachments.is_empty());
    result.draft
}

async fn id_only(link: &Session, target: &ActionTarget, draft_id: DraftId) -> ComposedMutation {
    let request = link
        .compose(
            Method::DraftDiscard,
            ActionId::new(kr_ipc::new_uuid()),
            target.clone(),
            None,
            &Empty {},
            &DraftDiscardParams {
                draft_id,
                expected_transfer_ids: None,
                expected_revision: None,
            },
            TTL,
        )
        .await
        .expect("an original discard");
    assert_eq!(
        request.request().params,
        ParamsValue::from_typed(&DraftReadParams { draft_id }).unwrap()
    );
    request
}

fn refused(error: ClientError) -> ErrorCode {
    let ClientError::Host(answer) = error else {
        panic!("expected a host refusal, got {error:?}");
    };
    answer.code
}

async fn old_door(host: &Host, session_id: SessionId) -> (door::Door, ActionTarget, DraftRecord) {
    let endpoint = host.tree.environment().controller_endpoint().unwrap();
    let owner = door::Door::pair_the_first_owner(&endpoint, host.tree.environment_id()).await;
    // This connection exposes the actual negotiated selection, without the input wrapper.
    let link = owner.connect_again().await;
    assert!(!link.transport().supports_draft_clear());
    let target = ActionTarget {
        session_id: Nullable::some(session_id),
        session_epoch: Nullable::some(SessionEpoch::V1),
        ..ActionTarget::environment(host.tree.environment_id())
    };
    let draft = create(&link, &target).await;

    // Exercise the wire even though a current phone would stop on this selection. The list
    // alone must be unknown to this host, even when empty. No revision can mask a missing check.
    for ids in [vec![], vec![TransferId::new(kr_ipc::new_uuid())]] {
        let checked = DraftDiscardParams {
            draft_id: draft.draft_id,
            expected_transfer_ids: Some(ids),
            expected_revision: None,
        };
        let error = link
            .mutate(
                Method::DraftDiscard,
                target.clone(),
                None,
                &Empty {},
                &checked,
                TTL,
            )
            .await
            .expect_err("the old host must refuse the extra parameter");
        assert_eq!(refused(error), ErrorCode::InvalidArgument);
    }
    // An update at the original revision requires the original draft still to be open.
    let answer: DraftUpdateResult = link
        .mutate(
            Method::DraftUpdate,
            target.clone(),
            None,
            &Empty {},
            &DraftUpdateParams {
                draft_id: draft.draft_id,
                expected_revision: draft.revision,
                text: "still here".to_owned(),
            },
            TTL,
        )
        .await
        .expect("neither request discarded or revised the draft")
        .to_typed()
        .unwrap();
    assert_eq!(answer.draft.draft_id, draft.draft_id);
    assert_eq!(answer.draft.revision.get(), draft.revision.get() + 1);
    assert_eq!(answer.draft.text, "still here");
    assert_eq!(answer.draft.state, DraftState::Open);
    assert!(answer.draft.attachments.is_empty());
    link.close();
    (owner, target, answer.draft)
}

async fn across_update(before: Prepared) {
    assert_eq!(
        before.host.daemon_build().await,
        format!("kr-controller/{}", before.one.name())
    );
    let (owner, target, original) = old_door(&before.host, before.session_id).await;
    let first = owner.connect_again().await;
    let ended = id_only(&first, &target, original.draft_id).await;
    let result = first
        .send(&ended)
        .await
        .expect("the previous host discards");
    let actual: DraftDiscardResult = result.to_typed().unwrap();
    assert_eq!(actual.draft_id, original.draft_id);

    let kept = create(&first, &target).await;
    assert_ne!(kept.draft_id, original.draft_id);
    // This frame is kept before transmission. Only the other action has a host record.
    let absent = id_only(&first, &target, kept.draft_id).await;
    assert_ne!(absent.action_id(), ended.action_id());
    let original_link = first.transport().connection_id();
    assert_eq!(first.action_window().await.connection_id, original_link);
    first.close();
    owner.session.close();
    bind_the_network_at(&before.host, &before.one, &owner.host_socket().to_string());
    let updated = before.update().await;
    let next = owner.connect_again().await;
    assert_ne!(next.transport().connection_id(), original_link);
    assert!(next.transport().supports_draft_clear());

    let repeated = next
        .repeat(&ended)
        .await
        .expect("the old host's real answer");
    assert_eq!(repeated.result(), result.result());
    next.settle(ended.action_id()).await;
    let missing = refused(next.repeat(&absent).await.unwrap_err());
    next.settle(absent.action_id()).await;
    let fresh = id_only(&next, &target, kept.draft_id).await;
    assert_ne!(fresh.action_id(), absent.action_id());
    assert_ne!(
        fresh.request().action_window_id,
        absent.request().action_window_id
    );
    assert_eq!(
        refused(next.send(&fresh).await.unwrap_err()),
        ErrorCode::UnsupportedCapability
    );
    next.settle(fresh.action_id()).await;

    let shown: DraftReadResult = next
        .read(
            Method::DraftRead,
            &DraftReadParams {
                draft_id: kept.draft_id,
            },
        )
        .await
        .expect("the previous release's draft still stands");
    assert_eq!(shown.draft_id, kept.draft_id);
    assert_eq!(shown.environment_id, kept.environment_id);
    assert_eq!(shown.session_id, kept.session_id);
    assert_eq!(shown.revision, kept.revision);
    assert_eq!(shown.state, DraftState::Open);
    assert!(shown.files.is_empty());
    let cleared: DraftDiscardResult = next
        .mutate(
            Method::DraftDiscard,
            target,
            None,
            &Empty {},
            &DraftDiscardParams {
                draft_id: shown.draft_id,
                expected_transfer_ids: Some(vec![]),
                expected_revision: Some(shown.revision),
            },
            TTL,
        )
        .await
        .expect("a fresh checked decision can discard this draft")
        .to_typed()
        .unwrap();
    assert_eq!(cleared.draft_id, kept.draft_id);
    next.close();
    updated.the_worker_is_as_it_was().await;
    updated.host.close(&updated.kr_now(), &updated.display);
    updated.host.worker_ended(&updated.worker).await;
    assert_eq!(
        missing,
        ErrorCode::PermissionDenied,
        "the old phone needs the window refusal to release an unanswered discard"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_installed_host_keeps_the_checked_draft_and_the_update_honours_only_recorded_discards() {
    // Build the retained release before timing the live fixture.
    let release = super::previous();
    let setup = Setup {
        network: true,
        ..Setup::default()
    };
    tokio::time::timeout(std::time::Duration::from_secs(600), async {
        let before = Updated::prepare_on(release, setup).await;
        across_update(before).await;
    })
    .await
    .expect("the paired draft check must finish within ten minutes");
}
