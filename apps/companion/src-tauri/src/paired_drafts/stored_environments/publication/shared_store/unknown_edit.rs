#![cfg(test)]

use super::*;
use std::os::unix::fs::PermissionsExt as _;

#[derive(Clone, Copy)]
enum Failure {
    Lock,
    Stage,
}

async fn unresolved(failure: Failure, lost: bool, check_claim: bool) {
    let root = tempfile::tempdir().unwrap();
    let data = root.path();
    let (_, file) = example(false);
    let host = host();
    let mut a = Window::open(data, &host, &file).await;
    let first = a.app.paired_drafts();
    let session = file.session_id;
    first.write_main(&a.paired, None, &file).unwrap();
    let path = first.path(key_of_file(&file)).unwrap();
    let raw = fs::read(&path).unwrap();
    let local = note(data, None, session, "Original local note");
    let (request, task) = a.start(&file, "sent to the host once").await;
    let edited = Note::edit(data, session, local);
    let lock = data.join("paired-drafts.lock");
    let deny = match failure {
        Failure::Lock => lock,
        Failure::Stage => first.root().unwrap(),
    };
    let mode = fs::metadata(&deny).unwrap().permissions();
    fs::set_permissions(
        &deny,
        fs::Permissions::from_mode(match failure {
            Failure::Lock => 0o400,
            Failure::Stage => 0o500,
        }),
    )
    .unwrap();
    let action_id = request.action_id;
    let expected = if lost {
        drop(a.replies);
        ClientError::SubmissionUncertain { action_id }
    } else {
        let reply = ProtocolError::new(ErrorCode::OutcomeUnknown, "unknown");
        a.answer(&request, Reply::Error(reply.clone()));
        ClientError::OutcomeUnknown {
            action_id,
            error: reply,
        }
    };
    let actual = timeout(LIMIT, task).await.unwrap().unwrap().unwrap_err();
    let shown = confirmation(&file);
    let claim = first.claim_shown(&a.paired.who(), session, &shown).await;
    let refused = claim.is_err();
    drop(claim);
    let view = first.kept(&a.paired, session);
    let unchanged = fs::read(&path).unwrap();
    fs::set_permissions(&deny, mode).unwrap();
    assert_eq!(unchanged, raw);
    assert!(a.requests.try_recv().is_err());
    let pending = a.paired.session.submitted_actions().await;
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].action_id, action_id);
    edited.check(data, session);
    if check_claim {
        assert!(refused, "a failed invalidation authorised the stale draft");
    }
    assert_eq!(
        actual.code,
        ErrorCode::OutcomeUnknown,
        "storage masked the uncertain edit"
    );
    assert_eq!(actual.retry, RetryCategory::OutcomeUnknown);
    assert_eq!(actual, CommandError::from(expected));
    let visible = view.unwrap();
    assert!(visible.made);
    assert_eq!(visible.draft_id, file.draft_id);
    assert_eq!(visible.revision, None);
    assert_eq!(visible.attachments, reply(&file).attachments);
    assert!(refused);
    assert!(
        first
            .claim_shown(&a.paired.who(), session, &shown)
            .await
            .is_err()
    );
    assert_eq!(first.kept(&a.paired, session).unwrap().revision, None);
    let mut saved = file.clone();
    saved.revision = None;
    assert_eq!(
        fs::read(&path).unwrap(),
        serde_json::to_vec(&saved).unwrap()
    );
    let fresh = Window::open(data, &host, &file).await;
    assert_eq!(
        fresh
            .app
            .paired_drafts()
            .kept(&fresh.paired, session)
            .unwrap()
            .revision,
        None
    );
    edited.check(data, session);
}

#[tokio::test]
async fn unknown_reply_survives_a_failed_lock() {
    unresolved(Failure::Lock, false, false).await;
}

#[tokio::test]
async fn lost_reply_survives_a_failed_stage() {
    unresolved(Failure::Stage, true, false).await;
}

#[tokio::test]
async fn a_storage_failure_does_not_authorise_the_previous_revision() {
    unresolved(Failure::Stage, false, true).await;
}

#[tokio::test]
async fn a_replacement_survives_recovery_from_a_failed_invalidation() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path();
    let (_, file) = example(false);
    let host = host();
    let mut a = Window::open(data, &host, &file).await;
    let b = Window::open(data, &host, &file).await;
    let first = a.app.paired_drafts();
    let second = b.app.paired_drafts();
    let session = file.session_id;
    first.write_main(&a.paired, None, &file).unwrap();
    let path = first.path(key_of_file(&file)).unwrap();
    let (request, task) = a.start(&file, "first edit").await;
    let dir = first.root().unwrap();
    let mode = fs::metadata(&dir).unwrap().permissions();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o500)).unwrap();
    a.answer(
        &request,
        Reply::Error(ProtocolError::new(ErrorCode::OutcomeUnknown, "unknown")),
    );
    let error = timeout(LIMIT, task).await.unwrap().unwrap().unwrap_err();
    fs::set_permissions(&dir, mode).unwrap();
    assert!(matches!(
        error.code,
        ErrorCode::OutcomeUnknown | ErrorCode::ResourceUnavailable
    ));
    let replacement = same_view(&file);
    second
        .write_main(&b.paired, Some(&file), &replacement)
        .unwrap();
    let bytes = fs::read(&path).unwrap();
    assert_eq!(
        first.kept(&a.paired, session).unwrap().revision,
        file.revision
    );
    let current = confirmation(&replacement);
    assert!(
        first
            .claim_shown(&a.paired.who(), session, &current)
            .await
            .is_ok()
    );
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert!(a.requests.try_recv().is_err());
}
