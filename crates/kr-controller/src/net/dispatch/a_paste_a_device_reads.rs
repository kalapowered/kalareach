//! Synthetic paired owners against a real transfer store. No terminal input is sent.

use std::sync::Arc;
use std::time::Duration;

use kr_protocol::envelope::{ControlFrame, Outcome, ParamsValue, Request, Response};
use kr_protocol::error::{ErrorCode, ProtocolError};
use kr_protocol::grant::{Grant, GrantExpiry, SessionSelector};
use kr_protocol::ids::{
    ActionId, CapabilityId, DraftId, DraftRevision, RequestId, SessionId, TransferId,
};
use kr_protocol::insertion::{DraftAnswer, DraftStep, PasteBegin, PasteSettlement};
use kr_protocol::method::{Method, MethodVersion};
use kr_protocol::paste::{
    InputPasteReadParams, InputPasteReadResult, PASTE_SETTLEMENT_CAPABILITY, PasteAction,
};
use kr_protocol::scalars::{CanonicalSet, Digest256, Nullable, TimestampMs, U64};
use kr_protocol::signal::SignalAgent;
use kr_protocol::transfer::{DraftRecord, InsertionState};
use kr_worker::privacy::PrivacyGeneration;

use super::RemoteConnection;
use super::a_share_that_names_a_current_decision::holding_grant;
use super::write_boundary::Recording;
use crate::privacy::Published;
use crate::service::a_close_a_worker_never_answers::{self as fake, Silent};
use crate::service::a_paste_through_the_rendezvous::{for_actor, report_of};

async fn world() -> Silent {
    let (_, _, clocks) = crate::service::net::tests::manual_clocks();
    fake::silent_world_open_on(clocks).await
}

fn grant(world: &Silent) -> Grant {
    let (mut g, _) = crate::service::net::tests::granted(
        GrantExpiry::Never,
        world.controller.policy().authority_revision(),
    );
    g.history.lower_bound_ms = Nullable::some(TimestampMs::new(0));
    g
}

fn paired(world: &Silent, key: u8, rights: Grant, recording: &Arc<Recording>) -> RemoteConnection {
    let device = holding_grant(&world.controller, key, rights);
    let mut peer = RemoteConnection::for_test_writing_to(
        &world.controller,
        device,
        Box::new(Arc::clone(recording)),
    );
    let selected: CanonicalSet<_> =
        [CapabilityId::new(PASTE_SETTLEMENT_CAPABILITY).expect("capability")]
            .into_iter()
            .collect();
    peer.paste_settlement = kr_protocol::paste::supports_paste_settlement(&selected);
    peer
}

fn request(session_id: SessionId, draft_id: DraftId, action: Option<PasteAction>) -> Request {
    Request {
        request_id: RequestId::new(19),
        method: Method::InputPasteRead.into(),
        method_version: MethodVersion::V1,
        params: ParamsValue::from_typed(&InputPasteReadParams {
            session_id,
            draft_id,
            action: Nullable(action),
        })
        .expect("params"),
    }
}

fn answer(frame: &ControlFrame) -> Result<InputPasteReadResult, ProtocolError> {
    let ControlFrame::Response(Response {
        request_id,
        outcome,
    }) = frame
    else {
        panic!("expected a response")
    };
    assert_eq!(*request_id, RequestId::new(19));
    match outcome {
        Outcome::Ok(body) => Ok(body.to_typed().expect("closed paste read result")),
        Outcome::Error(error) => Err(error.clone()),
    }
}

fn privacy(world: &Silent, generation: u64, private: bool) {
    world.controller.privacy.state().set(Published {
        generation: PrivacyGeneration::new(generation),
        private,
        ..Published::default()
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn paste_read_uses_only_the_current_owner_session_and_selected_link() {
    let w = world().await;
    let sink = Arc::new(Recording::default());
    let owner = paired(&w, 71, grant(&w), &sink);
    let actor = owner.device.principal();
    let (draft, handle) = for_actor(&w, &actor);
    let q = request(w.session_id, draft.draft_id, None);
    let view = answer(&owner.read(&q).await).expect("owner");
    assert_eq!(view.environment_id, w.environment_id);
    assert_eq!(view.session_id, w.session_id);
    assert_eq!(view.draft_id, draft.draft_id);
    assert_eq!(view.revision, draft.revision);
    assert_eq!(view.files.len(), 1);
    let file = &view.files[0];
    assert_eq!(file.transfer_id, handle.transfer_id);
    assert_eq!(file.original_file_name, "photo.png");
    assert_eq!(file.byte_len.get(), 9);
    assert_eq!(file.binding_occurrence.0, Some(draft.revision));
    assert_eq!(file.state, InsertionState::Recorded);
    assert!(view.settlement.0.is_none());
    assert_eq!(
        w.controller
            .transfer()
            .service()
            .draft(&actor, draft.draft_id)
            .expect("untouched"),
        draft
    );
    let foreign = paired(&w, 72, grant(&w), &sink);
    let unknown = answer(
        &foreign
            .read(&request(
                w.session_id,
                DraftId::new(kr_ipc::new_uuid()),
                None,
            ))
            .await,
    )
    .expect_err("absent");
    let denied = answer(&foreign.read(&q).await).expect_err("foreign");
    assert_eq!(denied.code, unknown.code);
    assert!(!denied.message.contains("photo.png"));
    let other = request(SessionId::new(kr_ipc::new_uuid()), draft.draft_id, None);
    assert!(answer(&owner.read(&other).await).is_err());
    let mut legacy = paired(&w, 73, grant(&w), &sink);
    legacy.paste_settlement = false;
    assert_eq!(
        answer(&legacy.read(&q).await).unwrap_err().code,
        ErrorCode::UnsupportedCapability
    );
    assert!(answer(&owner.read(&q).await).is_ok());
    assert!(crate::service::Controller::read_not_listed(&q).is_some());
    assert!(answer(&w.controller.read_method(&actor, &q, false).await).is_err());
    w.serving.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn paste_read_denies_insufficient_view_selector_and_history_before_disclosure() {
    let w = world().await;
    let sink = Arc::new(Recording::default());
    for i in 0..4u8 {
        let mut access = grant(&w);
        match i {
            0 => access.actions = CanonicalSet::new(),
            1 => {
                access.session_selector = SessionSelector::These {
                    session_ids: [SessionId::new(kr_ipc::new_uuid())].into_iter().collect(),
                }
            }
            2 => access.history.lower_bound_ms = Nullable::null(),
            _ => access.history.lower_bound_ms = Nullable::some(TimestampMs::new(u64::MAX)),
        }
        let peer = paired(&w, 74 + i, access, &sink);
        let (draft, _) = for_actor(&w, &peer.device.principal());
        let q = request(w.session_id, draft.draft_id, None);
        let denied =
            answer(&peer.read(&q).await).expect_err("view must hold over the named session");
        assert!(!denied.message.contains("photo.png"));
    }
    w.serving.abort();
}

fn claim(
    w: &Silent,
    peer: &RemoteConnection,
    draft: &DraftRecord,
    transfer_id: TransferId,
) -> PasteBegin {
    let facts = w
        .controller
        .transfer()
        .service()
        .insertion_facts(&peer.device.principal(), w.session_id, draft.draft_id)
        .expect("facts");
    assert_eq!(facts.revision, draft.revision);
    PasteBegin {
        action_id: ActionId::new(kr_ipc::new_uuid()),
        draft_id: draft.draft_id,
        transfer_id,
        shown_revision: draft.revision,
        binding_occurrence: draft.revision,
        attempt: facts.bindings[0].attempt,
        payload_digest: Digest256::from_bytes([37; 32]),
        product: SignalAgent::ClaudeCode,
        group: U64::new(4242),
        deadline_boot_ms: U64::new(u64::MAX),
    }
}

async fn step(w: &Silent, peer: &RemoteConnection, step: DraftStep) -> DraftAnswer {
    w.controller
        .transfer()
        .draft_step(
            w.session_id,
            peer.device.principal(),
            step,
            w.controller.privacy.state(),
        )
        .await
}

async fn settled(outcome: PasteSettlement, withheld: bool) {
    let w = world().await;
    let peer = paired(&w, 81, grant(&w), &Arc::new(Recording::default()));
    let (draft, handle) = for_actor(&w, &peer.device.principal());
    let begin = claim(&w, &peer, &draft, handle.transfer_id);
    let action = PasteAction {
        action_id: begin.action_id,
        payload_digest: begin.payload_digest,
        transfer_id: begin.transfer_id,
        shown_revision: begin.shown_revision,
        binding_occurrence: begin.binding_occurrence,
    };
    let q = |a| request(w.session_id, draft.draft_id, Some(a));
    assert!(
        answer(&peer.read(&q(action.clone())).await)
            .unwrap()
            .settlement
            .0
            .is_none()
    );
    assert!(matches!(
        step(&w, &peer, DraftStep::PasteBegin(begin.clone())).await,
        DraftAnswer::PasteClaim(_)
    ));
    let pending = answer(&peer.read(&q(action.clone())).await).unwrap();
    assert!(pending.settlement.0.is_none());
    assert!(!pending.files[0].eligible);
    if withheld {
        privacy(&w, 1, true);
    }
    let live = step(&w, &peer, report_of(&begin, outcome)).await;
    let DraftAnswer::PasteReported(reported) = live else {
        panic!("report refused: {live:?}")
    };
    assert_eq!(reported.settlement, outcome);
    if withheld {
        assert!(answer(&peer.read(&q(action.clone())).await).is_err());
        privacy(&w, 2, false);
    }
    let result = answer(&peer.read(&q(action.clone())).await).unwrap();
    assert_eq!(result.revision, reported.draft_revision);
    if withheld {
        assert!(result.settlement.0.is_none());
    } else {
        let proof = result.settlement.0.expect("exact record");
        assert_eq!(proof.action, action);
        assert_eq!(proof.draft_revision, reported.draft_revision);
        assert_eq!(proof.settlement, outcome);
    }
    for i in 0..5 {
        let mut other = action.clone();
        match i {
            0 => other.action_id = ActionId::new(kr_ipc::new_uuid()),
            1 => other.payload_digest = Digest256::from_bytes([38; 32]),
            2 => other.transfer_id = TransferId::new(kr_ipc::new_uuid()),
            3 => other.shown_revision = DraftRevision::new(action.shown_revision.get() + 1),
            _ => other.binding_occurrence = DraftRevision::new(1),
        }
        assert_ne!(other, action);
        let read = answer(&peer.read(&q(other)).await).unwrap();
        assert!(read.settlement.0.is_none());
        assert_eq!(read.revision, reported.draft_revision);
    }
    let list = answer(
        &peer
            .read(&request(w.session_id, draft.draft_id, None))
            .await,
    )
    .unwrap();
    assert!(list.settlement.0.is_none());
    assert_eq!(list.revision, reported.draft_revision);
    w.serving.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn paste_read_requires_all_five_correlators_and_preserves_the_open_request() {
    settled(PasteSettlement::PastedWithOpenRequest, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn paste_read_never_turns_unknown_or_restored_into_a_confirmation() {
    settled(PasteSettlement::Unknown, false).await;
    settled(PasteSettlement::Restored, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn paste_read_cannot_recover_a_private_outcome_after_privacy_ends() {
    settled(PasteSettlement::PastedWithOpenRequest, true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn paste_read_checks_privacy_again_at_the_write() {
    let w = world().await;
    let sink = Arc::new(Recording::default());
    let peer = paired(&w, 82, grant(&w), &sink);
    let (draft, _) = for_actor(&w, &peer.device.principal());
    let q = request(w.session_id, draft.draft_id, None);
    let held = peer
        .answer_now(ControlFrame::Request(q))
        .await
        .expect("answer");
    assert!(answer(held.frame()).is_ok());
    privacy(&w, 1, true);
    assert!(peer.write_answer(peer.output(), held).await);
    let frames = sink.frames();
    assert_eq!(frames.len(), 1);
    assert!(answer(&frames[0]).is_err());
    w.serving.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn paste_read_withdrawn_after_the_snapshot_releases_no_files() {
    let w = world().await;
    let peer = paired(&w, 83, grant(&w), &Arc::new(Recording::default()));
    let (draft, _) = for_actor(&w, &peer.device.principal());
    let q = request(w.session_id, draft.draft_id, None);
    let (arrived, resume) = w.controller.pause_after_the_store_read();
    let read = peer.read(&q);
    tokio::pin!(read);
    tokio::select! {
        _ = &mut read => panic!("did not pause"),
        done = tokio::time::timeout(Duration::from_secs(30),arrived) => done.unwrap().unwrap(),
    }
    w.controller.deregister(peer.connection_id());
    resume.send(()).unwrap();
    let frame = tokio::time::timeout(Duration::from_secs(30), read)
        .await
        .unwrap();
    assert!(answer(&frame).is_err());
    w.serving.abort();
}
