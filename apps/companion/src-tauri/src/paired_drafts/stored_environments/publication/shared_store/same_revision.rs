#![cfg(test)]

use super::*;
use kr_protocol::agent::{AgentMutationTarget, AgentPromptParams, AgentSubject};
use kr_protocol::ids::{AgentBindingRevision, ApplicationInstanceId};
use kr_protocol::receipt::ReceiptState;

async fn compose(window: &Window, file: &DraftFile, method: Method) -> ComposedMutation {
    let instance = ApplicationInstanceId::new(Uuid::from_bytes([91; 16]));
    let binding_revision = AgentBindingRevision::new(1);
    let target = ActionTarget {
        application_instance_id: Nullable::some(instance),
        agent_binding_revision: Nullable::some(binding_revision),
        ..file.target.clone()
    };
    let params = AgentPromptParams {
        target: AgentMutationTarget {
            subject: AgentSubject {
                session_id: file.session_id,
                application_instance_id: instance,
            },
            binding_revision,
        },
        draft_id: Nullable(file.draft_id),
        text: Nullable::null(),
    };
    let expected = std::collections::BTreeMap::from([(
        kr_protocol::action::DRAFT_REVISION_KEY,
        file.revision.unwrap(),
    )]);
    window
        .paired
        .session
        .compose(
            method,
            ActionId::new(kr_ipc::new_uuid()),
            target,
            None,
            &expected,
            &params,
            MUTATION_TTL,
        )
        .await
        .unwrap()
}

async fn overlap(method: Method, late: Option<ReceiptState>) {
    let root = tempfile::tempdir().unwrap();
    let data = root.path();
    let (_, file) = example(false);
    let host = host();
    let pairing = PairingId::of(&host);
    let mut a = Window::open(data, &host, &file).await;
    let mut b = Window::open(data, &host, &file).await;
    let first = a.app.paired_drafts();
    let second = b.app.paired_drafts();
    assert!(!Arc::ptr_eq(&first, &second));
    let shown = confirmation(&file);
    let session = file.session_id;
    first.write_main(&a.paired, None, &file).unwrap();
    let path = first.path(key_of_file(&file)).unwrap();
    let original = fs::read(&path).unwrap();
    let initial = note(data, None, session, "Original local note");
    let x = compose(&a, &file, method).await;
    let y = compose(&b, &file, method).await;
    assert_ne!(x.action_id(), y.action_id());
    let mut same = x.request().clone();
    same.action_id = y.action_id();
    assert_eq!(&same, y.request());
    let old = first
        .claim_shown(&a.paired.who(), session, &shown)
        .await
        .unwrap();
    let marked = late.map(|_| old.publish_for_race(&pairing, &x).unwrap());
    if marked.is_some() {
        assert_eq!(
            second.kept(&b.paired, session).unwrap().submitted_action_id,
            Some(x.action_id())
        );
    }
    let current = timeout(LIMIT, second.claim_shown(&b.paired.who(), session, &shown))
        .await
        .unwrap()
        .unwrap();
    let next = current.publish_for_race(&pairing, &y).unwrap();
    let saved = fs::read(&path).unwrap();
    assert_eq!(saved, serde_json::to_vec(&next).unwrap());
    assert_ne!(saved, original);
    assert_eq!(next.version, 2);
    assert_eq!(next.submitted_action(), Some(y.action_id()));
    let entry = serde_json::to_value(&next).unwrap();
    let slot = entry["submission"].as_object().unwrap();
    assert_eq!(slot.len(), 5);
    assert!(slot["delivery"].is_string() && slot["proof"].is_string());
    let mut plain = next.clone();
    plain.set_submission(None);
    assert_eq!(serde_json::to_vec(&plain).unwrap(), original);
    let edited = Note::edit(data, session, initial);
    if let Some(state) = late {
        old.finish_for_race(&pairing, &x, marked.as_ref().unwrap(), state);
    } else {
        assert_eq!(
            old.publish_for_race(&pairing, &x).unwrap_err().code,
            ErrorCode::DraftConflict
        );
    }
    drop(old);
    assert_eq!(
        fs::read(&path).unwrap(),
        saved,
        "the earlier action changed the later mark"
    );
    let reopened = Drafts::default();
    reopened.keep_at(crate::open_transfers::kept_in(data));
    let view = reopened.kept(&a.paired, session).unwrap();
    assert_eq!(view.submitted_action_id, Some(y.action_id()));
    assert_eq!(view.revision, file.revision);
    assert_eq!(view.draft_id, file.draft_id);
    let mut displayed = file.clone();
    displayed.keep_latest();
    assert_eq!(view.attachments, displayed.attachments);
    edited.check(data, session);
    current.finish_for_race(&pairing, &y, &next, ReceiptState::Applied);
    let proof = Retired::new(&next).unwrap();
    assert_eq!(proof.retired, y.action_id());
    assert_eq!(
        fs::read(&path).unwrap(),
        serde_json::to_vec(&proof).unwrap(),
        "the current action did not retire its own entry"
    );
    assert!(!reopened.kept(&a.paired, session).unwrap().made);
    edited.check(data, session);
    assert!(a.requests.try_recv().is_err() && b.requests.try_recv().is_err());
}

#[tokio::test]
async fn stale_publish_cannot_overwrite_a_new_submit_at_the_same_revision() {
    overlap(Method::AgentPromptSubmit, None).await;
}
#[tokio::test]
async fn old_applied_cannot_retire_the_next_submit_at_the_same_revision() {
    overlap(Method::AgentPromptSubmit, Some(ReceiptState::Applied)).await;
}
#[tokio::test]
async fn old_applied_cannot_retire_the_next_queue_at_the_same_revision() {
    overlap(Method::AgentPromptQueue, Some(ReceiptState::Applied)).await;
}
#[tokio::test]
async fn old_refusal_cannot_unmark_the_next_queue_at_the_same_revision() {
    overlap(Method::AgentPromptQueue, Some(ReceiptState::Refused)).await;
}
