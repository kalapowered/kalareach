//! Drafts, attachment contributions and the separation of transfer from insertion.

mod support;

use kr_protocol::broker::ActionProvenance;
use kr_protocol::error::ErrorCode;
use kr_protocol::ids::{
    ActionId, ApplicationInstanceId, DeviceId, DraftId, DraftRevision, SessionId,
};
use kr_protocol::insertion::ReportedOutcome;
use kr_protocol::method::Method;
use kr_protocol::scalars::{Nullable, U64, Uuid};
use kr_protocol::transfer::{
    AgentDraftAddAttachmentParams, AttachmentContribution, AttachmentHandle, DraftCreateParams,
    DraftDiscardParams, DraftState, DraftUpdateParams, InsertionMethod, InsertionState,
};
use kr_transfer::service::{Action, Admission};
use support::{Harness, pattern};

fn contribution(
    handle: &AttachmentHandle,
    insertion_method: InsertionMethod,
) -> AttachmentContribution {
    AttachmentContribution {
        operation_id: "attach".to_owned(),
        accepted_media_types: vec![handle.declared_media_type.clone()],
        max_byte_len: U64::new(1024 * 1024),
        max_count: U64::new(4),
        insertion_method,
        external_destination: Nullable::null(),
        model_media_capability: false,
    }
}

fn draft(harness: &Harness) -> kr_protocol::transfer::DraftRecord {
    harness
        .service
        .draft_create(
            &harness.actor,
            &DraftCreateParams {
                environment_id: harness.environment_id(),
                device_id: Nullable::some(DeviceId::new(Uuid::from_bytes([8; 16]))),
                session_id: Nullable::some(SessionId::new(Uuid::from_bytes([9; 16]))),
                application_instance_id: Nullable::some(ApplicationInstanceId::new(
                    Uuid::from_bytes([10; 16]),
                )),
                text: "have a look at this".to_owned(),
            },
            Some(crate::support::a_binding()),
            None,
            None,
        )
        .expect("creates the draft")
        .draft
}

/// KR-REQ-23.41: a draft carries its owner, its revision and its environment, and every update
/// names the revision it expects.
/// KR-REQ-06.08: a draft update is bound to the exact draft revision: one naming another revision
/// is refused, the current one advances it, and the revision it moved past is refused afterwards.
#[test]
fn a_draft_carries_its_owner_revision_and_environment() {
    let harness = Harness::create();
    let created = draft(&harness);
    assert_eq!(created.environment_id, harness.environment_id());
    assert_eq!(created.revision, DraftRevision::new(1));
    assert_eq!(created.state, DraftState::Open);
    assert!(created.attachments.is_empty());
    assert!(created.device_id.is_present());
    assert!(created.session_id.is_present());

    let stale = harness
        .service
        .draft_update(
            &harness.actor,
            &DraftUpdateParams {
                draft_id: created.draft_id,
                expected_revision: DraftRevision::new(99),
                text: "changed".to_owned(),
            },
            None,
        )
        .expect_err("refuses a stale revision");
    assert_eq!(stale.code(), ErrorCode::DraftConflict);
    let updated = harness
        .service
        .draft_update(
            &harness.actor,
            &DraftUpdateParams {
                draft_id: created.draft_id,
                expected_revision: created.revision,
                text: "changed".to_owned(),
            },
            None,
        )
        .expect("updates at the current revision")
        .draft;
    assert_eq!(updated.revision, DraftRevision::new(2));
    assert_eq!(updated.text, "changed");

    // The revision the update was made at is now stale in its turn.
    let superseded = harness
        .service
        .draft_update(
            &harness.actor,
            &DraftUpdateParams {
                draft_id: created.draft_id,
                expected_revision: created.revision,
                text: "changed again".to_owned(),
            },
            None,
        )
        .expect_err("refuses the revision it has moved past");
    assert_eq!(superseded.code(), ErrorCode::DraftConflict);

    // Another principal's draft and an identifier that names nothing are refused the same way, so
    // the refusal is never a signal that something with that identifier exists.
    let other = kr_protocol::ids::ActorId::new("local:someone-else").expect("a valid principal");
    let refusal = harness
        .service
        .draft(&other, created.draft_id)
        .expect_err("refuses another principal");
    let unknown = harness
        .service
        .draft(&harness.actor, DraftId::new(Uuid::from_bytes([200; 16])))
        .expect_err("refuses an identifier that names nothing");
    assert_eq!(refusal.code(), ErrorCode::InvalidArgument);
    assert_eq!(unknown.code(), refusal.code());
}

/// KR-REQ-12.28: `upload.finish`, `agent.draft.add_attachment` and `agent.prompt.submit` are three
/// separate actions, and this service performs only the first two.
#[test]
fn transfer_insertion_and_submission_are_three_separate_actions() {
    let harness = Harness::create();
    let bytes = pattern(512);
    let handle = harness.publish(&bytes, "image/png", "photo.png");
    let created = draft(&harness);

    // Publishing changed nothing about the draft.
    let read = harness
        .service
        .draft(&harness.actor, created.draft_id)
        .expect("reads the draft");
    assert!(
        read.attachments.is_empty(),
        "a published upload is not a binding"
    );
    assert!(!handle.submitted, "and it is not submitted");

    // Binding records the offer and nothing more.
    let bound = harness
        .service
        .draft_add_attachment(
            &harness.actor,
            &AgentDraftAddAttachmentParams {
                draft_id: created.draft_id,
                expected_revision: created.revision,
                transfer_id: handle.transfer_id,
                contribution: contribution(&handle, InsertionMethod::TypedSubmission),
            },
            None,
            None,
        )
        .expect("binds the attachment");
    assert_eq!(bound.attachment.state, InsertionState::Recorded);
    assert!(
        bound.attachment.upstream_evidence.as_ref().is_none(),
        "the adapter was asked; the agent has accepted nothing"
    );
    assert!(
        !bound.attachment.handle.submitted,
        "binding is not submission"
    );

    // Submission is a third action. It changes what retention applies and nothing else.
    assert_eq!(
        harness
            .service
            .record_prompt(
                &harness.actor,
                created.draft_id,
                bound.draft.revision,
                created.session_id.0.expect("a session"),
                crate::support::an_application(),
                crate::support::a_binding(),
                0,
                &Admission::none()
            )
            .expect("records the submission"),
        1
    );
    let read = harness
        .service
        .draft(&harness.actor, created.draft_id)
        .expect("reads the draft");
    assert!(read.attachments[0].handle.submitted);
    assert_eq!(
        read.attachments[0].state,
        InsertionState::Recorded,
        "submitting a draft does not make an agent accept its attachment"
    );

    // The registry keeps the three methods separate too, and the submission is an agent mutation
    // this service does not serve.
    assert_eq!(
        Method::UploadFinish.group(),
        kr_protocol::method::MethodGroup::DraftsAndMedia
    );
    assert_eq!(
        Method::AgentDraftAddAttachment.group(),
        kr_protocol::method::MethodGroup::DraftsAndMedia
    );
    assert_eq!(
        Method::AgentPromptSubmit.group(),
        kr_protocol::method::MethodGroup::AgentMutations
    );
}

/// KR-REQ-11.49: a contribution declares its accepted types, limits, count and insertion method,
/// and the host checks a handle against that declaration.
#[test]
fn a_contribution_declares_what_it_accepts_and_the_host_checks_it() {
    let harness = Harness::create();
    let bytes = pattern(2048);
    let handle = harness.publish(&bytes, "image/png", "photo.png");
    let created = draft(&harness);

    let wrong_type = harness
        .service
        .draft_add_attachment(
            &harness.actor,
            &AgentDraftAddAttachmentParams {
                draft_id: created.draft_id,
                expected_revision: created.revision,
                transfer_id: handle.transfer_id,
                contribution: AttachmentContribution {
                    accepted_media_types: vec!["application/pdf".to_owned()],
                    ..contribution(&handle, InsertionMethod::TypedSubmission)
                },
            },
            None,
            None,
        )
        .expect_err("refuses a type the operation does not accept");
    assert_eq!(wrong_type.code(), ErrorCode::InvalidArgument);

    let too_large = harness
        .service
        .draft_add_attachment(
            &harness.actor,
            &AgentDraftAddAttachmentParams {
                draft_id: created.draft_id,
                expected_revision: created.revision,
                transfer_id: handle.transfer_id,
                contribution: AttachmentContribution {
                    max_byte_len: U64::new(16),
                    ..contribution(&handle, InsertionMethod::TypedSubmission)
                },
            },
            None,
            None,
        )
        .expect_err("refuses a file above the selected model's limit");
    assert_eq!(too_large.code(), ErrorCode::InvalidArgument);

    let none_accepted = harness
        .service
        .draft_add_attachment(
            &harness.actor,
            &AgentDraftAddAttachmentParams {
                draft_id: created.draft_id,
                expected_revision: created.revision,
                transfer_id: handle.transfer_id,
                contribution: AttachmentContribution {
                    max_count: U64::new(0),
                    ..contribution(&handle, InsertionMethod::TypedSubmission)
                },
            },
            None,
            None,
        )
        .expect_err("refuses an operation that accepts nothing");
    assert_eq!(none_accepted.code(), ErrorCode::InvalidArgument);

    let bound = harness
        .service
        .draft_add_attachment(
            &harness.actor,
            &AgentDraftAddAttachmentParams {
                draft_id: created.draft_id,
                expected_revision: created.revision,
                transfer_id: handle.transfer_id,
                contribution: AttachmentContribution {
                    max_count: U64::new(1),
                    ..contribution(&handle, InsertionMethod::TypedSubmission)
                },
            },
            None,
            None,
        )
        .expect("binds the attachment");

    let second = harness.publish(&pattern(256), "image/png", "second.png");
    let over_count = harness
        .service
        .draft_add_attachment(
            &harness.actor,
            &AgentDraftAddAttachmentParams {
                draft_id: created.draft_id,
                expected_revision: bound.draft.revision,
                transfer_id: second.transfer_id,
                contribution: AttachmentContribution {
                    max_count: U64::new(1),
                    ..contribution(&second, InsertionMethod::TypedSubmission)
                },
            },
            None,
            None,
        )
        .expect_err("refuses more attachments than the operation accepts");
    assert_eq!(over_count.code(), ErrorCode::InvalidArgument);
}

/// KR-REQ-11.49 and KR-REQ-14.03: only upstream evidence makes an insertion accepted, and bytes
/// written into the terminal are not evidence. A failure keeps both the draft and the completed
/// upload. The offer that failed is offered again as a new attempt of the same binding, under a
/// new action, and the draft holds one binding throughout.
#[test]
fn a_failed_insertion_keeps_the_draft_and_the_upload_and_only_evidence_accepts() {
    let harness = Harness::create();
    let bytes = pattern(1024);
    let handle = harness.publish(&bytes, "image/png", "photo.png");
    let created = draft(&harness);
    let session = created.session_id.0.expect("a session");
    let bound = harness
        .service
        .draft_add_attachment(
            &harness.actor,
            &AgentDraftAddAttachmentParams {
                draft_id: created.draft_id,
                expected_revision: created.revision,
                transfer_id: handle.transfer_id,
                contribution: contribution(&handle, InsertionMethod::TypedSubmission),
            },
            None,
            None,
        )
        .expect("binds the attachment");
    assert_eq!(bound.attachment.state, InsertionState::Recorded);

    let first = ActionId::new(Uuid::from_bytes([61; 16]));
    harness
        .claim(session, created.draft_id, handle.transfer_id, first)
        .expect("claims the binding for the first offer");
    let begin = harness.begin_of(session, created.draft_id, handle.transfer_id, first);
    assert_eq!(
        harness
            .report(
                session,
                &begin,
                ReportedOutcome::Failed {
                    detail: "the composer was not empty".to_owned(),
                },
            )
            .expect("records the failure"),
        InsertionState::Failed
    );
    let read = harness
        .service
        .draft(&harness.actor, created.draft_id)
        .expect("the draft is still there");
    assert_eq!(read.text, "have a look at this");
    assert_eq!(read.attachments.len(), 1);
    assert_eq!(read.attachments[0].state, InsertionState::Failed);
    assert_eq!(
        read.attachments[0].failure_detail.0.as_deref(),
        Some("the composer was not empty")
    );
    assert!(read.attachments[0].upstream_evidence.as_ref().is_none());
    harness
        .service
        .attachment_handle(&harness.actor, handle.transfer_id)
        .expect("the completed upload is still there");

    // Acceptance needs evidence, and empty evidence is not evidence. A write into the terminal is
    // not either.
    let again = harness
        .service
        .draft_add_attachment(
            &harness.actor,
            &AgentDraftAddAttachmentParams {
                draft_id: created.draft_id,
                expected_revision: read.revision,
                transfer_id: handle.transfer_id,
                contribution: contribution(&handle, InsertionMethod::TypedSubmission),
            },
            None,
            None,
        )
        .expect("binds it again, as a new attempt of the same binding");
    assert_eq!(
        again.draft.attachments.len(),
        1,
        "one binding, not a second"
    );
    let second = ActionId::new(Uuid::from_bytes([62; 16]));
    harness
        .claim(session, created.draft_id, handle.transfer_id, second)
        .expect("claims the new attempt");
    let begin = harness.begin_of(session, created.draft_id, handle.transfer_id, second);
    for (outcome, code) in [
        (
            ReportedOutcome::AcceptedByAgent {
                provenance: ActionProvenance::UpstreamTypedRpc,
                evidence: "   ".to_owned(),
            },
            ErrorCode::InvalidArgument,
        ),
        (
            ReportedOutcome::AcceptedByAgent {
                provenance: ActionProvenance::TerminalInput,
                evidence: "the path was typed".to_owned(),
            },
            ErrorCode::PermissionDenied,
        ),
    ] {
        let refusal = harness
            .report(session, &begin, outcome)
            .expect_err("is not acceptance");
        assert_eq!(refusal.code(), code);
    }
    assert_eq!(
        harness
            .report(
                session,
                &begin,
                ReportedOutcome::AcceptedByAgent {
                    provenance: ActionProvenance::UpstreamTypedRpc,
                    evidence: "upstream part msg_01H".to_owned(),
                },
            )
            .expect("records the acceptance"),
        InsertionState::AcceptedByAgent
    );
    let accepted = harness
        .service
        .draft(&harness.actor, created.draft_id)
        .expect("reads the draft");
    assert_eq!(accepted.attachments.len(), 1);
    assert_eq!(
        accepted.attachments[0].upstream_evidence.0.as_deref(),
        Some("upstream part msg_01H")
    );
    assert!(accepted.attachments[0].failure_detail.as_ref().is_none());
}

/// KR-REQ-11.49: an operation that claims a model media capability cannot present unsupported
/// media as an image.
#[test]
fn unsupported_media_is_never_offered_as_a_model_image() {
    let harness = Harness::create();
    // Bytes that are not an image at all, declared as one.
    let handle = harness.publish(b"this is not a picture", "image/png", "photo.png");
    assert!(
        !handle.presented_as_image,
        "nothing decoded, so nothing is presented as an image"
    );
    assert!(handle.preview.as_ref().is_none());
    let created = draft(&harness);
    let refusal = harness
        .service
        .draft_add_attachment(
            &harness.actor,
            &AgentDraftAddAttachmentParams {
                draft_id: created.draft_id,
                expected_revision: created.revision,
                transfer_id: handle.transfer_id,
                contribution: AttachmentContribution {
                    model_media_capability: true,
                    ..contribution(&handle, InsertionMethod::TypedSubmission)
                },
            },
            None,
            None,
        )
        .expect_err("refuses to present a file as a model image");
    assert_eq!(refusal.code(), ErrorCode::InvalidArgument);

    // It still transfers as a file: the operation just does not claim a media capability for it.
    harness
        .service
        .draft_add_attachment(
            &harness.actor,
            &AgentDraftAddAttachmentParams {
                draft_id: created.draft_id,
                expected_revision: created.revision,
                transfer_id: handle.transfer_id,
                contribution: contribution(&handle, InsertionMethod::ManualTerminalWorkflow),
            },
            None,
            None,
        )
        .expect("binds it as a file");
}

/// KR-REQ-23.41: a binding cannot name an attachment that is not published, and the draft's
/// revision has to be current.
#[test]
fn a_binding_needs_a_published_attachment_and_the_current_revision() {
    let harness = Harness::create();
    let bytes = pattern(256);
    let begun = harness
        .begin(&bytes, "image/png", "photo.png")
        .expect("reserves the upload");
    let created = draft(&harness);
    let unpublished = harness
        .service
        .draft_add_attachment(
            &harness.actor,
            &AgentDraftAddAttachmentParams {
                draft_id: created.draft_id,
                expected_revision: created.revision,
                transfer_id: begun.transfer_id,
                contribution: AttachmentContribution {
                    operation_id: "attach".to_owned(),
                    accepted_media_types: vec!["image/png".to_owned()],
                    max_byte_len: U64::new(1024),
                    max_count: U64::new(1),
                    insertion_method: InsertionMethod::TypedSubmission,
                    external_destination: Nullable::null(),
                    model_media_capability: false,
                },
            },
            None,
            None,
        )
        .expect_err("refuses an attachment that is not published");
    assert_eq!(unpublished.code(), ErrorCode::ResourceUnavailable);

    harness
        .send_all(begun.transfer_id, &bytes)
        .expect("sends every chunk");
    let handle = harness
        .finish(begun.transfer_id, &bytes)
        .expect("publishes the attachment")
        .handle;
    let stale = harness
        .service
        .draft_add_attachment(
            &harness.actor,
            &AgentDraftAddAttachmentParams {
                draft_id: created.draft_id,
                expected_revision: DraftRevision::new(77),
                transfer_id: handle.transfer_id,
                contribution: contribution(&handle, InsertionMethod::TypedSubmission),
            },
            None,
            None,
        )
        .expect_err("refuses a stale revision");
    assert_eq!(stale.code(), ErrorCode::DraftConflict);
    let bound = harness
        .service
        .draft_add_attachment(
            &harness.actor,
            &AgentDraftAddAttachmentParams {
                draft_id: created.draft_id,
                expected_revision: created.revision,
                transfer_id: handle.transfer_id,
                contribution: contribution(&handle, InsertionMethod::TypedSubmission),
            },
            None,
            None,
        )
        .expect("binds at the current revision");
    assert_eq!(bound.draft.revision, DraftRevision::new(2));
}

/// KR-REQ-14.01, KR-REQ-23.41: a binding needs the attachment and the draft to belong to the same
/// principal, and to the same session where both name one.
#[test]
fn a_binding_needs_one_principal_and_one_session() {
    let harness = Harness::create();
    let bytes = pattern(256);
    let session = SessionId::new(Uuid::from_bytes([21; 16]));
    let other_session = SessionId::new(Uuid::from_bytes([22; 16]));

    let begun = harness
        .begin_for(&bytes, "image/png", "photo.png", Nullable::some(session))
        .expect("reserves the upload");
    harness
        .send_all(begun.transfer_id, &bytes)
        .expect("sends every chunk");
    let handle = harness
        .finish(begun.transfer_id, &bytes)
        .expect("publishes the attachment")
        .handle;

    // A draft for another session cannot hold it: the attachment would be retained against one
    // session while a draft for another held it.
    let elsewhere = harness
        .service
        .draft_create(
            &harness.actor,
            &DraftCreateParams {
                environment_id: harness.environment_id(),
                device_id: Nullable::null(),
                session_id: Nullable::some(other_session),
                application_instance_id: Nullable::null(),
                text: "not this session".to_owned(),
            },
            None,
            None,
            None,
        )
        .expect("creates the draft")
        .draft;
    let refusal = harness
        .service
        .draft_add_attachment(
            &harness.actor,
            &AgentDraftAddAttachmentParams {
                draft_id: elsewhere.draft_id,
                expected_revision: elsewhere.revision,
                transfer_id: handle.transfer_id,
                contribution: contribution(&handle, InsertionMethod::TypedSubmission),
            },
            None,
            None,
        )
        .expect_err("refuses another session's draft");
    assert_eq!(refusal.code(), ErrorCode::InvalidArgument);

    // Another principal's draft cannot hold it either, and neither can this principal's draft hold
    // another principal's attachment.
    let other = kr_protocol::ids::ActorId::new("local:someone-else").expect("a valid principal");
    let theirs = harness
        .service
        .draft_create(
            &other,
            &DraftCreateParams {
                environment_id: harness.environment_id(),
                device_id: Nullable::null(),
                session_id: Nullable::some(session),
                application_instance_id: Nullable::null(),
                text: "someone else's draft".to_owned(),
            },
            None,
            None,
            None,
        )
        .expect("creates their draft")
        .draft;
    let refusal = harness
        .service
        .draft_add_attachment(
            &other,
            &AgentDraftAddAttachmentParams {
                draft_id: theirs.draft_id,
                expected_revision: theirs.revision,
                transfer_id: handle.transfer_id,
                contribution: contribution(&handle, InsertionMethod::TypedSubmission),
            },
            None,
            None,
        )
        .expect_err("refuses another principal's attachment");
    assert_eq!(
        refusal.code(),
        ErrorCode::InvalidArgument,
        "and the refusal is the one an unknown identifier gets"
    );

    // The draft for the attachment's own session, under its own principal, does hold it.
    let mine = harness
        .service
        .draft_create(
            &harness.actor,
            &DraftCreateParams {
                environment_id: harness.environment_id(),
                device_id: Nullable::null(),
                session_id: Nullable::some(session),
                application_instance_id: Nullable::null(),
                text: "this session".to_owned(),
            },
            None,
            None,
            None,
        )
        .expect("creates the draft")
        .draft;
    harness
        .service
        .draft_add_attachment(
            &harness.actor,
            &AgentDraftAddAttachmentParams {
                draft_id: mine.draft_id,
                expected_revision: mine.revision,
                transfer_id: handle.transfer_id,
                contribution: contribution(&handle, InsertionMethod::TypedSubmission),
            },
            None,
            None,
        )
        .expect("binds the attachment");
}

/// KR-REQ-23.41: a read grant is narrow, expires, and is refused once it has.
#[test]
fn a_read_grant_is_narrow_and_expires() {
    let harness = Harness::create();
    let bytes = pattern(512);
    let handle = harness.publish(&bytes, "image/png", "photo.png");
    let created = draft(&harness);
    let bound = harness
        .service
        .draft_add_attachment(
            &harness.actor,
            &AgentDraftAddAttachmentParams {
                draft_id: created.draft_id,
                expected_revision: created.revision,
                transfer_id: handle.transfer_id,
                contribution: contribution(&handle, InsertionMethod::ManualTerminalWorkflow),
            },
            None,
            None,
        )
        .expect("binds the attachment");
    let grant = bound
        .attachment
        .read_grant
        .as_ref()
        .expect("a readable path")
        .clone();
    assert_eq!(
        grant.expires_at_ms.get(),
        support::START_MS + kr_transfer::service::READ_GRANT_LIFETIME_MS
    );
    assert_eq!(
        grant.insertion_method,
        InsertionMethod::ManualTerminalWorkflow
    );
    harness
        .service
        .read_grant(grant.grant_id)
        .expect("resolves while it holds");

    harness
        .clock
        .advance(kr_transfer::service::READ_GRANT_LIFETIME_MS);
    let refusal = harness
        .service
        .read_grant(grant.grant_id)
        .expect_err("refuses an expired grant");
    assert_eq!(refusal.code(), ErrorCode::PermissionDenied);
}

/// KR-REQ-11.49: a declared external destination is recorded with the binding and disclosed by the
/// draft, and one that is declared without being named is refused.
#[test]
fn a_declared_external_destination_is_recorded_and_disclosed() {
    let harness = Harness::create();
    let bytes = pattern(512);
    let handle = harness.publish(&bytes, "image/png", "shot.png");
    let draft = draft(&harness);
    let mut declared = contribution(&handle, InsertionMethod::TypedSubmission);
    declared.external_destination = Nullable::some("amp-service:media-uploads".to_owned());

    let bound = harness
        .service
        .draft_add_attachment(
            &harness.actor,
            &AgentDraftAddAttachmentParams {
                draft_id: draft.draft_id,
                transfer_id: handle.transfer_id,
                expected_revision: draft.revision,
                contribution: declared.clone(),
            },
            None,
            None,
        )
        .expect("binds the attachment");
    assert_eq!(
        bound.attachment.external_destination,
        Nullable::some("amp-service:media-uploads".to_owned()),
        "the destination the operation declared is disclosed on the binding"
    );

    // The disclosure is a row, not a value that lived only in the reply: a client that reads the
    // draft later still learns where the bytes go.
    let reread = harness
        .service
        .draft(&harness.actor, draft.draft_id)
        .expect("reads the draft back");
    assert_eq!(
        reread.attachments[0].external_destination,
        Nullable::some("amp-service:media-uploads".to_owned())
    );

    // A destination declared without being named is refused, because an unnamed destination
    // discloses nothing.
    let second = harness.publish(&bytes, "image/png", "second.png");
    let mut blank = contribution(&second, InsertionMethod::TypedSubmission);
    blank.external_destination = Nullable::some("   ".to_owned());
    let refusal = harness
        .service
        .draft_add_attachment(
            &harness.actor,
            &AgentDraftAddAttachmentParams {
                draft_id: draft.draft_id,
                transfer_id: second.transfer_id,
                expected_revision: reread.revision,
                contribution: blank.clone(),
            },
            None,
            None,
        )
        .expect_err("refuses an unnamed destination");
    assert_eq!(refusal.code(), ErrorCode::InvalidArgument);

    // So is one longer than a person reads.
    let mut long = contribution(&second, InsertionMethod::TypedSubmission);
    long.external_destination =
        Nullable::some("d".repeat(kr_protocol::transfer::MAX_EXTERNAL_DESTINATION_LEN + 1));
    let refusal = harness
        .service
        .draft_add_attachment(
            &harness.actor,
            &AgentDraftAddAttachmentParams {
                draft_id: draft.draft_id,
                transfer_id: second.transfer_id,
                expected_revision: reread.revision,
                contribution: long,
            },
            None,
            None,
        )
        .expect_err("refuses an unbounded destination");
    assert_eq!(refusal.code(), ErrorCode::InvalidArgument);

    // The refusals changed nothing: the draft still holds exactly the one binding that was made.
    let after = harness
        .service
        .draft(&harness.actor, draft.draft_id)
        .expect("reads the draft back");
    assert_eq!(after.attachments.len(), 1);
    assert_eq!(after.revision, reread.revision);
}

/// KR-REQ-24.09: ending a session fails what its agent never confirmed and leaves what it did, for
/// a draft that targets the session. A binding the agent accepted stays accepted, one a worker was
/// offering when it went fails and its read grant is revoked, a prompt, a binding or an adapter's
/// late report for the ended session is refused, and an upload that belongs to the ended session
/// cannot be bound to a draft that names none.
#[test]
fn ending_a_session_fails_only_the_insertions_its_agent_never_confirmed() {
    let harness = Harness::create();
    let session = SessionId::new(Uuid::from_bytes([21; 16]));
    let draft_for = |harness: &Harness, session: SessionId| {
        harness
            .service
            .draft_create(
                &harness.actor,
                &DraftCreateParams {
                    environment_id: harness.environment_id(),
                    device_id: Nullable::null(),
                    session_id: Nullable::some(session),
                    application_instance_id: Nullable::null(),
                    text: "for the session".to_owned(),
                },
                None,
                None,
                None,
            )
            .expect("creates the draft")
            .draft
    };
    let sessionless = |harness: &Harness| {
        harness
            .service
            .draft_create(
                &harness.actor,
                &DraftCreateParams {
                    environment_id: harness.environment_id(),
                    device_id: Nullable::null(),
                    session_id: Nullable::null(),
                    application_instance_id: Nullable::null(),
                    text: "no session yet".to_owned(),
                },
                None,
                None,
                None,
            )
            .expect("creates the draft")
            .draft
    };
    let bind = |harness: &Harness, draft: &kr_protocol::transfer::DraftRecord, name: &str| {
        let handle = harness.publish(&pattern(70 + name.len()), "image/png", name);
        let bound = harness
            .service
            .draft_add_attachment(
                &harness.actor,
                &AgentDraftAddAttachmentParams {
                    draft_id: draft.draft_id,
                    expected_revision: draft.revision,
                    transfer_id: handle.transfer_id,
                    contribution: contribution(&handle, InsertionMethod::TypedSubmission),
                },
                None,
                None,
            )
            .expect("binds the attachment");
        (bound.draft, handle)
    };

    // A draft for the session, two bindings: one the agent accepted, and one a worker was offering
    // when it went. Then the draft is sent.
    let (draft_one, first) = bind(&harness, &draft_for(&harness, session), "first.png");
    let (draft_one, second) = bind(&harness, &draft_one, "second.png");
    let accepting = ActionId::new(Uuid::from_bytes([71; 16]));
    harness
        .claim(session, draft_one.draft_id, second.transfer_id, accepting)
        .expect("claims the binding for an offer");
    harness
        .report(
            session,
            &harness.begin_of(session, draft_one.draft_id, second.transfer_id, accepting),
            ReportedOutcome::AcceptedByAgent {
                provenance: ActionProvenance::UpstreamTypedRpc,
                evidence: "the agent's own part".to_owned(),
            },
        )
        .expect("records the agent's evidence");
    let offering = ActionId::new(Uuid::from_bytes([72; 16]));
    let offered = harness
        .claim(session, draft_one.draft_id, first.transfer_id, offering)
        .expect("claims the other binding for an offer");
    let offering_begin = harness.begin_of(session, draft_one.draft_id, first.transfer_id, offering);

    let accepted_before = harness
        .service
        .draft(&harness.actor, draft_one.draft_id)
        .expect("reads the draft")
        .attachments
        .into_iter()
        .find(|attachment| attachment.handle.transfer_id == second.transfer_id)
        .expect("the accepted binding is there");

    let failed = harness
        .service
        .end_session_insertions(&std::collections::BTreeSet::from([session]))
        .expect("ends the session's insertions");
    assert_eq!(failed, 1, "only the binding nobody confirmed");
    assert!(
        harness.service.read_grant(offered.grant.grant_id).is_err(),
        "the grant of the offer that ended with its session is revoked"
    );
    let read = harness
        .service
        .draft(&harness.actor, draft_one.draft_id)
        .expect("reads the draft");
    let state_of = |transfer_id| {
        read.attachments
            .iter()
            .find(|attachment| attachment.handle.transfer_id == transfer_id)
            .expect("the binding is there")
            .state
    };
    assert_eq!(state_of(first.transfer_id), InsertionState::Failed);
    assert_eq!(
        state_of(second.transfer_id),
        InsertionState::AcceptedByAgent
    );
    let accepted_after = read
        .attachments
        .iter()
        .find(|attachment| attachment.handle.transfer_id == second.transfer_id)
        .expect("the accepted binding is there");
    assert_eq!(
        accepted_after, &accepted_before,
        "an insertion the agent accepted is untouched, evidence and all"
    );

    // The session has ended: a later prompt, binding and report are each refused as such.
    let other = sessionless(&harness);
    let prompt = harness
        .service
        .record_prompt(
            &harness.actor,
            other.draft_id,
            other.revision,
            session,
            crate::support::an_application(),
            crate::support::a_binding(),
            0,
            &Admission::none(),
        )
        .expect_err("a prompt for an ended session");
    assert_eq!(prompt.code(), ErrorCode::SessionClosed);
    let report = harness
        .report(
            session,
            &offering_begin,
            ReportedOutcome::AcceptedByAgent {
                provenance: ActionProvenance::UpstreamTypedRpc,
                evidence: "a report that came late".to_owned(),
            },
        )
        .expect_err("a report for an ended session");
    assert_eq!(report.code(), ErrorCode::SessionClosed);

    // An upload that belongs to the ended session cannot be offered to a draft that names none.
    let owned = harness
        .begin_for(
            &pattern(90),
            "image/png",
            "owned.png",
            Nullable::some(session),
        )
        .expect("reserves an upload for the session");
    harness
        .send_all(owned.transfer_id, &pattern(90))
        .expect("sends it");
    let owned = harness
        .finish(owned.transfer_id, &pattern(90))
        .expect("publishes it")
        .handle;
    let refusal = harness
        .service
        .draft_add_attachment(
            &harness.actor,
            &AgentDraftAddAttachmentParams {
                draft_id: other.draft_id,
                expected_revision: other.revision,
                transfer_id: owned.transfer_id,
                contribution: contribution(&owned, InsertionMethod::TypedSubmission),
            },
            None,
            None,
        )
        .expect_err("an upload of an ended session");
    assert_eq!(refusal.code(), ErrorCode::SessionClosed);
}

/// KR-REQ-24.09: an insertion whose upload belongs to the session that ends fails with it, though
/// its draft names no session and was never sent to one, and an insertion whose upload belongs to
/// another session stays. The draft takes one revision for the one binding.
#[test]
fn ending_a_session_fails_an_insertion_whose_upload_it_owns_though_the_draft_names_none() {
    let harness = Harness::create();
    let ending = SessionId::new(Uuid::from_bytes([31; 16]));
    let staying = SessionId::new(Uuid::from_bytes([32; 16]));
    let upload_of = |session: SessionId, name: &str| {
        let bytes = pattern(60 + name.len());
        let begun = harness
            .begin_for(&bytes, "image/png", name, Nullable::some(session))
            .expect("reserves an upload for the session");
        harness
            .send_all(begun.transfer_id, &bytes)
            .expect("sends it");
        harness
            .finish(begun.transfer_id, &bytes)
            .expect("publishes it")
            .handle
    };
    let owned = upload_of(ending, "owned.png");
    let other = upload_of(staying, "other.png");

    let bound = |draft: &kr_protocol::transfer::DraftRecord,
                 handle: &kr_protocol::transfer::AttachmentHandle| {
        harness
            .service
            .draft_add_attachment(
                &harness.actor,
                &AgentDraftAddAttachmentParams {
                    draft_id: draft.draft_id,
                    expected_revision: draft.revision,
                    transfer_id: handle.transfer_id,
                    contribution: contribution(handle, InsertionMethod::TypedSubmission),
                },
                None,
                None,
            )
            .expect("binds the attachment")
            .draft
    };
    let created = harness
        .service
        .draft_create(
            &harness.actor,
            &DraftCreateParams {
                environment_id: harness.environment_id(),
                device_id: Nullable::null(),
                session_id: Nullable::null(),
                application_instance_id: Nullable::null(),
                text: "names no session".to_owned(),
            },
            None,
            None,
            None,
        )
        .expect("creates the draft")
        .draft;
    let current = bound(&bound(&created, &owned), &other);

    let failed = harness
        .service
        .end_session_insertions(&std::collections::BTreeSet::from([ending]))
        .expect("ends the session's insertions");
    assert_eq!(failed, 1, "only the binding whose upload the session owns");
    let read = harness
        .service
        .draft(&harness.actor, current.draft_id)
        .expect("reads the draft");
    let state_of = |transfer_id| {
        read.attachments
            .iter()
            .find(|attachment| attachment.handle.transfer_id == transfer_id)
            .expect("the binding is there")
            .state
    };
    assert_eq!(state_of(owned.transfer_id), InsertionState::Failed);
    assert_eq!(state_of(other.transfer_id), InsertionState::Recorded);
    assert_eq!(read.revision.get(), current.revision.get() + 1);
}

/// KR-REQ-24.09: the end of a session's worker fails the insertion its agent never confirmed, and
/// that never makes a draft unreadable. A draft grown to the largest size the service takes is
/// still readable afterwards, because a failed binding carries no reason text, and a binding for
/// the ended session's draft is refused from then on.
#[test]
fn ending_a_session_fails_its_unconfirmed_insertion_and_leaves_a_full_draft_readable() {
    let harness = Harness::create();
    let handle = harness.publish(&pattern(64), "image/png", "photo.png");
    let created = draft(&harness);
    let session = created.session_id.0.expect("a session");
    let mut current = harness
        .service
        .draft_add_attachment(
            &harness.actor,
            &AgentDraftAddAttachmentParams {
                draft_id: created.draft_id,
                expected_revision: created.revision,
                transfer_id: handle.transfer_id,
                contribution: contribution(&handle, InsertionMethod::TypedSubmission),
            },
            None,
            None,
        )
        .expect("binds the attachment")
        .draft;

    // Grow the text to the largest the service takes: a refused update changes nothing, so the
    // search ends holding the last text that was accepted.
    let (mut accepted, mut refused) = (0_usize, 1024 * 1024_usize);
    while refused - accepted > 1 {
        let middle = accepted + (refused - accepted) / 2;
        match harness.service.draft_update(
            &harness.actor,
            &DraftUpdateParams {
                draft_id: current.draft_id,
                expected_revision: current.revision,
                text: "a".repeat(middle),
            },
            None,
        ) {
            Ok(updated) => {
                current = updated.draft;
                accepted = middle;
            }
            Err(error) => {
                assert_eq!(error.code(), ErrorCode::QuotaExceeded, "{error:?}");
                refused = middle;
            }
        }
    }
    assert!(accepted > 1024, "the search found a limit near the budget");

    // A second draft for the same session, small enough to take a binding.
    let another = draft(&harness);
    let failed = harness
        .service
        .end_session_insertions(&std::collections::BTreeSet::from([session]))
        .expect("ends the session's insertions");
    assert_eq!(failed, 1);
    let read = harness
        .service
        .draft(&harness.actor, current.draft_id)
        .expect("a draft at its size limit is still readable");
    assert_eq!(read.attachments[0].state, InsertionState::Failed);
    assert_eq!(read.text.len(), accepted, "the text is what it was");
    let kept = &read.attachments[0].handle;
    assert_eq!(
        kept.transfer_id, handle.transfer_id,
        "the file is what it was"
    );
    assert_eq!(kept.content_digest, handle.content_digest);
    assert_eq!(kept.byte_len, handle.byte_len);

    // A draft is not made for the ended session, and a binding for the draft it had is refused.
    let refused_draft = harness
        .service
        .draft_create(
            &harness.actor,
            &DraftCreateParams {
                environment_id: harness.environment_id(),
                device_id: Nullable::null(),
                session_id: Nullable::some(session),
                application_instance_id: Nullable::null(),
                text: "for a session that is gone".to_owned(),
            },
            None,
            None,
            None,
        )
        .expect_err("a draft for an ended session is refused");
    assert_eq!(refused_draft.code(), ErrorCode::SessionClosed);
    let late = harness.publish(&pattern(65), "image/png", "later.png");
    let ended_draft = harness
        .service
        .draft(&harness.actor, another.draft_id)
        .expect("the second draft is readable");
    let refusal = harness
        .service
        .draft_add_attachment(
            &harness.actor,
            &AgentDraftAddAttachmentParams {
                draft_id: ended_draft.draft_id,
                expected_revision: ended_draft.revision,
                transfer_id: late.transfer_id,
                contribution: contribution(&late, InsertionMethod::TypedSubmission),
            },
            None,
            None,
        )
        .expect_err("a binding for an ended session is refused");
    assert_eq!(refusal.code(), ErrorCode::SessionClosed);
}

/// KR-REQ-24.09: a binding found `recorded` for a session that is already ended is failed the next
/// time the session is ended, because the end reads every `recorded` binding and not only those of
/// sessions it newly ends. Such a binding is left by a build that does not know the record of ended
/// sessions, running over a journal still at the unsettled version, and by a stop between the
/// start's closure step and a settling that gives an unassigned upload to an ended session. SQL
/// writes one here.
#[test]
fn a_binding_recorded_for_an_already_ended_session_is_failed_when_the_session_is_ended_again() {
    let harness = Harness::create();
    let handle = harness.publish(&pattern(64), "image/png", "photo.png");
    let created = draft(&harness);
    let session = created.session_id.0.expect("a session");
    harness
        .service
        .draft_add_attachment(
            &harness.actor,
            &AgentDraftAddAttachmentParams {
                draft_id: created.draft_id,
                expected_revision: created.revision,
                transfer_id: handle.transfer_id,
                contribution: contribution(&handle, InsertionMethod::TypedSubmission),
            },
            None,
            None,
        )
        .expect("binds the attachment");
    let sessions = std::collections::BTreeSet::from([session]);
    assert_eq!(
        harness
            .service
            .end_session_insertions(&sessions)
            .expect("ends the session's insertions"),
        1
    );
    assert_eq!(
        harness
            .service
            .end_session_insertions(&sessions)
            .expect("ends them again"),
        0,
        "nothing is left to fail"
    );

    // A binding written beneath the service: asked, and not confirmed.
    rusqlite::Connection::open(kr_transfer::StagingArea::store_path(
        &harness.host.environment(),
    ))
    .expect("opens the journal")
    .execute("UPDATE draft_attachments SET state = 'recorded'", [])
    .expect("writes the binding");
    let before = harness
        .service
        .draft(&harness.actor, created.draft_id)
        .expect("reads the draft");
    assert_eq!(before.attachments[0].state, InsertionState::Recorded);

    assert_eq!(
        harness
            .service
            .end_session_insertions(&sessions)
            .expect("ends the session's insertions again"),
        1
    );
    let after = harness
        .service
        .draft(&harness.actor, created.draft_id)
        .expect("reads the draft");
    assert_eq!(after.attachments[0].state, InsertionState::Failed);
    let kept = &after.attachments[0].handle;
    assert_eq!(
        kept.transfer_id, handle.transfer_id,
        "the file is what it was"
    );
    assert_eq!(kept.content_digest, handle.content_digest);
}

/// KR-REQ-24.09: an insertion whose upload names no session still fails with the session its draft
/// targets, or the session its draft was sent to, and a late report for it is refused by the same
/// session. The service gives a bound upload its draft's session, so SQL clears it here, as a
/// journal written before it did would hold it.
#[test]
fn ending_a_session_fails_an_insertion_by_its_draft_when_its_upload_names_no_session() {
    let harness = Harness::create();
    let targeted_session = SessionId::new(Uuid::from_bytes([41; 16]));
    let sent_session = SessionId::new(Uuid::from_bytes([42; 16]));
    let bind_for = |draft: &kr_protocol::transfer::DraftRecord, name: &str| {
        let handle = harness.publish(&pattern(50 + name.len()), "image/png", name);
        harness
            .service
            .draft_add_attachment(
                &harness.actor,
                &AgentDraftAddAttachmentParams {
                    draft_id: draft.draft_id,
                    expected_revision: draft.revision,
                    transfer_id: handle.transfer_id,
                    contribution: contribution(&handle, InsertionMethod::TypedSubmission),
                },
                None,
                None,
            )
            .expect("binds the attachment")
            .draft
    };
    let create = |session: Nullable<SessionId>| {
        harness
            .service
            .draft_create(
                &harness.actor,
                &DraftCreateParams {
                    environment_id: harness.environment_id(),
                    device_id: Nullable::null(),
                    session_id: session,
                    application_instance_id: Nullable::null(),
                    text: "a draft".to_owned(),
                },
                None,
                None,
                None,
            )
            .expect("creates the draft")
            .draft
    };

    // One draft targets the first session. Another names none and is sent to the second.
    let targeting = bind_for(&create(Nullable::some(targeted_session)), "targeted.png");
    let sent = bind_for(&create(Nullable::null()), "sent.png");
    harness
        .service
        .record_prompt(
            &harness.actor,
            sent.draft_id,
            sent.revision,
            sent_session,
            crate::support::an_application(),
            crate::support::a_binding(),
            0,
            &Admission::none(),
        )
        .expect("sends the draft to the session");
    rusqlite::Connection::open(kr_transfer::StagingArea::store_path(
        &harness.host.environment(),
    ))
    .expect("opens the journal")
    .execute("UPDATE uploads SET session_id = NULL", [])
    .expect("clears the uploads' sessions");

    let failed = harness
        .service
        .end_session_insertions(&std::collections::BTreeSet::from([
            targeted_session,
            sent_session,
        ]))
        .expect("ends the sessions' insertions");
    assert_eq!(failed, 2, "one by the draft's target, one by its prompt");
    for (draft, reporting_session) in [
        (targeting.draft_id, targeted_session),
        (sent.draft_id, sent_session),
    ] {
        let read = harness
            .service
            .draft(&harness.actor, draft)
            .expect("reads the draft");
        assert_eq!(read.attachments[0].state, InsertionState::Failed);

        // A late report is refused by the draft's own session, there being no other to match: the
        // upload names none and the report carries none.
        let report = harness
            .report(
                reporting_session,
                &kr_protocol::insertion::InsertionBegin {
                    action_id: ActionId::new(Uuid::from_bytes([73; 16])),
                    draft_id: draft,
                    transfer_id: read.attachments[0].handle.transfer_id,
                    attempt: U64::new(0),
                    max_count: U64::new(4),
                    deadline_boot_ms: U64::new(0),
                    at_submission: false,
                },
                ReportedOutcome::AcceptedByAgent {
                    provenance: ActionProvenance::UpstreamTypedRpc,
                    evidence: "a report that came late".to_owned(),
                },
            )
            .expect_err("a report for an ended session");
        assert_eq!(report.code(), ErrorCode::SessionClosed);
    }
}

/// The action a draft call is performed under: `id` is the caller's durable identifier, and the
/// payload stands for what the call carries.
fn draft_action(harness: &Harness, id: Uuid, method: &str, payload: &[u8]) -> Action {
    Action {
        actor_id: harness.actor.clone(),
        action_id: id,
        method: method.to_owned(),
        payload_digest: support::digest(payload),
        admission: Admission::none(),
    }
}

/// KR-REQ-09.07: an action identifier reused with another payload is `ID_CONFLICT` on a draft update
/// and on a binding as it is everywhere else. It is not the draft's own conflict, which says the
/// revision moved, and which a direct caller of the service would read as a reason to read the
/// draft again and retry under the same identifier.
#[test]
fn a_draft_action_reused_with_another_payload_is_an_id_conflict() {
    let harness = Harness::create();
    let created = draft(&harness);
    let update = |text: &str, expected: DraftRevision| DraftUpdateParams {
        draft_id: created.draft_id,
        expected_revision: expected,
        text: text.to_owned(),
    };

    let update_id = kr_ipc::new_uuid();
    let first = harness
        .service
        .draft_update(
            &harness.actor,
            &update("one", created.revision),
            Some(&draft_action(&harness, update_id, "draft.update", b"one")),
        )
        .expect("performs the update");
    let reused = harness
        .service
        .draft_update(
            &harness.actor,
            &update("two", first.draft.revision),
            Some(&draft_action(&harness, update_id, "draft.update", b"two")),
        )
        .expect_err("the identifier belongs to the first update");
    assert_eq!(reused.code(), ErrorCode::IdConflict);
    let after = harness
        .service
        .draft(&harness.actor, created.draft_id)
        .expect("reads the draft");
    assert_eq!(after.text, "one", "the second payload was not applied");
    assert_eq!(after.revision, first.draft.revision);

    let attach = |name: &str| {
        let bytes = pattern(64);
        let begun = harness
            .begin(&bytes, "image/png", name)
            .expect("reserves the upload");
        harness
            .send_all(begun.transfer_id, &bytes)
            .expect("sends every chunk");
        harness
            .finish(begun.transfer_id, &bytes)
            .expect("publishes the attachment")
            .handle
    };
    let (one, other) = (attach("one.png"), attach("other.png"));
    let bind = |handle: &AttachmentHandle, expected: DraftRevision| AgentDraftAddAttachmentParams {
        draft_id: created.draft_id,
        expected_revision: expected,
        transfer_id: handle.transfer_id,
        contribution: contribution(handle, InsertionMethod::TypedSubmission),
    };
    let bind_id = kr_ipc::new_uuid();
    let bound = harness
        .service
        .draft_add_attachment(
            &harness.actor,
            &bind(&one, first.draft.revision),
            Some(&draft_action(
                &harness,
                bind_id,
                "agent.draft.add_attachment",
                b"one",
            )),
            None,
        )
        .expect("binds the first attachment");
    let reused = harness
        .service
        .draft_add_attachment(
            &harness.actor,
            &bind(&other, bound.draft.revision),
            Some(&draft_action(
                &harness,
                bind_id,
                "agent.draft.add_attachment",
                b"other",
            )),
            None,
        )
        .expect_err("the identifier belongs to the first binding");
    assert_eq!(reused.code(), ErrorCode::IdConflict);
    let after = harness
        .service
        .draft(&harness.actor, created.draft_id)
        .expect("reads the draft");
    assert_eq!(
        after.attachments.len(),
        1,
        "the second binding was not made"
    );

    // The control: the same payload under the same identifier is a repeat, and is answered with
    // what the first attempt produced.
    let repeated = harness
        .service
        .draft_add_attachment(
            &harness.actor,
            &bind(&one, first.draft.revision),
            Some(&draft_action(
                &harness,
                bind_id,
                "agent.draft.add_attachment",
                b"one",
            )),
            None,
        )
        .expect("a repeat is answered");
    assert_eq!(repeated.draft.revision, bound.draft.revision);
}

/// KR-REQ-12.06 and KR-REQ-14.11: a prompt for another application than the one a draft was
/// written for is a conflict, and a draft that is wrong in its session is refused as that whichever
/// application the prompt is for. A draft that names no application is sent to any.
#[test]
fn a_draft_for_another_application_is_a_conflict_and_a_wrong_session_keeps_its_own_refusal() {
    let harness = Harness::create();
    let create = |application_instance_id: Nullable<ApplicationInstanceId>| {
        harness
            .service
            .draft_create(
                &harness.actor,
                &DraftCreateParams {
                    environment_id: harness.environment_id(),
                    device_id: Nullable::null(),
                    session_id: Nullable::null(),
                    application_instance_id,
                    text: "have a look at this".to_owned(),
                },
                application_instance_id
                    .0
                    .map(|_| crate::support::a_binding()),
                None,
                None,
            )
            .expect("creates the draft")
            .draft
    };
    let session = SessionId::new(Uuid::from_bytes([9; 16]));
    let other_session = SessionId::new(Uuid::from_bytes([11; 16]));
    let elsewhere = ApplicationInstanceId::new(Uuid::from_bytes([12; 16]));
    let written = create(Nullable::some(support::an_application()));
    let record = |draft: &kr_protocol::transfer::DraftRecord, session, application| {
        harness.service.record_prompt(
            &harness.actor,
            draft.draft_id,
            draft.revision,
            session,
            application,
            crate::support::a_binding(),
            0,
            &Admission::none(),
        )
    };

    let conflict =
        record(&written, session, elsewhere).expect_err("written for another application");
    assert_eq!(conflict.code(), ErrorCode::DraftConflict);
    // Nothing was recorded, so the prompt for what the draft was written for is the first record.
    record(&written, session, support::an_application()).expect("records the prompt");
    // A draft sent to a session is wrong for another whatever application the prompt is for, and
    // keeps that refusal.
    let wrong = record(&written, other_session, elsewhere).expect_err("sent to another session");
    assert_eq!(wrong.code(), ErrorCode::InvalidArgument);

    // A draft that names no application is sent by a prompt for any.
    let open = create(Nullable::null());
    record(&open, session, elsewhere).expect("a draft that names no application goes to any");
}

/// KR-REQ-12.06: a draft that names an application is sent only under the binding revision it was
/// written under. A prompt that names a higher or a lower one is refused as a conflict that records
/// nothing, and one that names the same revision records the draft. A draft that names an
/// application and holds no revision is refused whichever revision the prompt names, and a draft
/// that names no application is held to none.
#[test]
fn kr_req_12_06_a_draft_keeps_the_binding_revision_it_was_written_under() {
    use kr_protocol::ids::AgentBindingRevision;

    let harness = Harness::create();
    let create = |application: Nullable<ApplicationInstanceId>,
                  revision: Option<AgentBindingRevision>| {
        harness
            .service
            .draft_create(
                &harness.actor,
                &DraftCreateParams {
                    environment_id: harness.environment_id(),
                    device_id: Nullable::null(),
                    session_id: Nullable::null(),
                    application_instance_id: application,
                    text: "have a look at this".to_owned(),
                },
                revision,
                None,
                None,
            )
            .expect("creates the draft")
            .draft
    };
    let session = SessionId::new(Uuid::from_bytes([9; 16]));
    let other_session = SessionId::new(Uuid::from_bytes([11; 16]));
    let record = |draft: &kr_protocol::transfer::DraftRecord, session, revision: u64| {
        harness.service.record_prompt(
            &harness.actor,
            draft.draft_id,
            draft.revision,
            session,
            support::an_application(),
            AgentBindingRevision::new(revision),
            0,
            &Admission::none(),
        )
    };

    let written = create(
        Nullable::some(support::an_application()),
        Some(AgentBindingRevision::new(2)),
    );
    let ahead = record(&written, session, 3).expect_err("a prompt for a later revision");
    assert_eq!(ahead.code(), ErrorCode::DraftConflict);
    assert!(
        ahead
            .to_string()
            .contains("written under binding revision 2"),
        "{ahead}"
    );
    let behind = record(&written, session, 1).expect_err("a prompt for an earlier revision");
    assert_eq!(behind.code(), ErrorCode::DraftConflict);
    // Neither refusal recorded the draft as sent to the session, so another session still takes it
    // under the revision it was written under.
    let recorded = record(&written, other_session, 2);
    assert!(
        recorded.is_ok(),
        "the revision it was written under records it: {recorded:?}"
    );

    let unbound = create(Nullable::some(support::an_application()), None);
    let refused = record(&unbound, session, 1).expect_err("no revision was kept");
    assert_eq!(refused.code(), ErrorCode::DraftConflict);
    assert!(
        refused
            .to_string()
            .contains("holds no binding revision for this draft"),
        "{refused}"
    );

    let open = create(Nullable::null(), None);
    let sent = record(&open, session, 5);
    assert!(
        sent.is_ok(),
        "a draft that names no application is held to no revision: {sent:?}"
    );
}

/// KR-REQ-12.06: no draft that names an application is made while the journal holds sessions of an
/// earlier build, because a build that ignores the revision could send it under another: not while
/// the sessions are owed their noting, and not while they are noted and held. A repeat of a create
/// that was performed is answered from its record, a draft that names no application is made, and a
/// draft that names one is made once the sessions have been settled.
#[test]
fn kr_req_12_06_no_draft_that_names_an_application_is_made_while_the_journal_is_owed_its_sessions()
{
    use kr_protocol::ids::AgentBindingRevision;

    let harness = Harness::create();
    let journal = kr_transfer::staging::StagingArea::store_path(&harness.host.environment());
    let set_version = |version: i64| {
        rusqlite::Connection::open(&journal)
            .expect("opens")
            .execute("UPDATE schema_version SET version = ?1", [version])
            .expect("a version");
    };
    let params = |application: Nullable<ApplicationInstanceId>| DraftCreateParams {
        environment_id: harness.environment_id(),
        device_id: Nullable::null(),
        session_id: Nullable::null(),
        application_instance_id: application,
        text: "have a look at this".to_owned(),
    };
    let named = || Nullable::some(support::an_application());
    let revision = Some(AgentBindingRevision::new(1));
    let action = |id: u8| Action {
        actor_id: harness.actor.clone(),
        action_id: Uuid::from_bytes([id; 16]),
        method: "draft.create".to_owned(),
        payload_digest: support::digest(b"create"),
        admission: Admission::none(),
    };

    let first = harness
        .service
        .draft_create(
            &harness.actor,
            &params(named()),
            revision,
            Some(&action(1)),
            None,
        )
        .expect("made in a journal this build made");

    // The journal is now one that still holds sessions of an earlier build, which are not yet noted.
    set_version(2);
    assert_eq!(
        harness.service.noting().expect("reads the noting"),
        kr_transfer::Noting::Owed
    );
    let repeat = harness.service.draft_create(
        &harness.actor,
        &params(named()),
        revision,
        Some(&action(1)),
        None,
    );
    assert!(
        repeat
            .as_ref()
            .is_ok_and(|repeat| repeat.draft.draft_id == first.draft.draft_id),
        "a repeat is answered from its record: {repeat:?}"
    );
    let refused = harness
        .service
        .draft_create(
            &harness.actor,
            &params(named()),
            revision,
            Some(&action(2)),
            None,
        )
        .expect_err("a new create that names an application is refused");
    assert!(
        matches!(refused, kr_transfer::TransferError::StoreUnavailable { .. }),
        "{refused:?}"
    );
    let unnamed = harness.service.draft_create(
        &harness.actor,
        &params(Nullable::null()),
        None,
        Some(&action(3)),
        None,
    );
    assert!(
        unnamed.is_ok(),
        "a draft that names no application is made: {unnamed:?}"
    );

    // The host notes the sessions of the earlier build when it starts over the journal, and holds
    // them until none can run a worker: a daemon serves a create in this state, not in the one above.
    harness
        .service
        .note_unseen_prompt_sessions(&std::collections::BTreeSet::from([SessionId::new(
            Uuid::from_bytes([9; 16]),
        )]))
        .expect("notes the session");
    assert_eq!(
        harness.service.noting().expect("reads the noting"),
        kr_transfer::Noting::Held
    );
    let held_repeat = harness.service.draft_create(
        &harness.actor,
        &params(named()),
        revision,
        Some(&action(1)),
        None,
    );
    assert!(
        held_repeat
            .as_ref()
            .is_ok_and(|repeat| repeat.draft.draft_id == first.draft.draft_id),
        "a repeat is answered from its record while the sessions are held: {held_repeat:?}"
    );
    let held_refused = harness
        .service
        .draft_create(
            &harness.actor,
            &params(named()),
            revision,
            Some(&action(2)),
            None,
        )
        .expect_err(
            "a new create that names an application is refused while the sessions are held",
        );
    assert!(
        matches!(
            held_refused,
            kr_transfer::TransferError::StoreUnavailable { .. }
        ),
        "{held_refused:?}"
    );
    let held_unnamed = harness.service.draft_create(
        &harness.actor,
        &params(Nullable::null()),
        None,
        Some(&action(4)),
        None,
    );
    assert!(
        held_unnamed.is_ok(),
        "a draft that names no application is made while the sessions are held: {held_unnamed:?}"
    );

    // No noted session can run a worker any more: the journal is settled, and the create goes
    // through.
    harness
        .service
        .settle_unseen_prompt_sessions()
        .expect("settles the journal");
    assert_eq!(
        harness.service.noting().expect("reads the noting"),
        kr_transfer::Noting::Done
    );
    let made = harness.service.draft_create(
        &harness.actor,
        &params(named()),
        revision,
        Some(&action(2)),
        None,
    );
    assert!(
        made.is_ok(),
        "made once the sessions have been settled: {made:?}"
    );
}

/// KR-REQ-12.06: a journal that a build before the binding revision wrote, with a draft and a
/// session that can still run a worker, is opened by the service at its version, and holds the first
/// draft that names an application back until that session has ended and the journal is settled.
/// The draft the earlier build wrote stays unsendable, and the same create that was refused is made
/// once the journal is settled.
#[test]
fn kr_req_12_06_a_journal_of_an_earlier_build_with_a_session_still_active_refuses_the_first_draft_that_names_an_application()
 {
    use kr_protocol::ids::{ActorId, AgentBindingRevision};
    use kr_transfer::staging::StagingArea;

    let host = kr_ipc::testing::TempHost::create();
    let paths = host.environment();
    StagingArea::prepare_root(&paths).expect("the service's directory");
    let journal = StagingArea::store_path(&paths);
    let actor = ActorId::new("local:transfer-test").expect("a valid principal");
    let earlier_session = SessionId::new(Uuid::from_bytes([9; 16]));
    let old_draft = DraftId::new(Uuid::from_bytes([0x0B; 16]));
    let recorded_version = || -> i64 {
        rusqlite::Connection::open(&journal)
            .expect("opens")
            .query_row("SELECT version FROM schema_version", [], |row| row.get(0))
            .expect("reads the version")
    };
    let has_the_column = || -> bool {
        rusqlite::Connection::open(&journal)
            .expect("opens")
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('drafts')
                  WHERE name = 'agent_binding_revision'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .expect("reads the schema")
            == 1
    };

    // The journal as a build before the revision was kept left it: at version 2, with the table of
    // drafts as that build made it and a draft that names an application and targets a session.
    {
        let earlier = rusqlite::Connection::open(&journal).expect("makes the journal");
        earlier
            .execute_batch(
                "CREATE TABLE schema_version (version INTEGER NOT NULL);
                 INSERT INTO schema_version (version) VALUES (2);
                 CREATE TABLE drafts (
                     draft_id BLOB PRIMARY KEY, environment_id BLOB NOT NULL,
                     actor_id TEXT NOT NULL, device_id BLOB, session_id BLOB,
                     application_instance_id BLOB, revision INTEGER NOT NULL,
                     state TEXT NOT NULL, text TEXT NOT NULL, created_at_ms INTEGER NOT NULL,
                     updated_at_ms INTEGER NOT NULL);",
            )
            .expect("writes the tables");
        earlier
            .execute(
                "INSERT INTO drafts (draft_id, environment_id, actor_id, session_id,
                                     application_instance_id, revision, state, text,
                                     created_at_ms, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, 1, 'open', 'an old draft', 1, 1)",
                rusqlite::params![
                    old_draft.get().as_bytes().as_slice(),
                    paths.environment_id().get().as_bytes().as_slice(),
                    actor.as_str(),
                    earlier_session.get().as_bytes().as_slice(),
                    support::an_application().get().as_bytes().as_slice(),
                ],
            )
            .expect("writes the draft");
    }
    assert_eq!(recorded_version(), 2);
    assert!(!has_the_column());

    let service = kr_transfer::TransferService::with_clock(
        &paths,
        std::sync::Arc::new(kr_transfer::ManualClock::new(support::START_MS)),
    )
    .expect("the service opens the journal and migrates it");
    // The migration left the version for the settling and added no column: the binding revisions are
    // kept in the store beside the journal.
    assert_eq!(recorded_version(), 2);
    assert!(!has_the_column());
    assert_eq!(
        service.noting().expect("reads the noting"),
        kr_transfer::Noting::Owed
    );
    // The draft the earlier build wrote is read through the service, and no prompt can send it.
    let old = service
        .record_prompt(
            &actor,
            old_draft,
            DraftRevision::new(1),
            earlier_session,
            support::an_application(),
            AgentBindingRevision::new(1),
            0,
            &Admission::none(),
        )
        .expect_err("a draft with no revision is not sent");
    assert_eq!(old.code(), ErrorCode::DraftConflict);
    assert!(
        old.to_string()
            .contains("holds no binding revision for this draft"),
        "{old}"
    );

    // The host's start notes the sessions it knows, and holds them until none can run a worker.
    service
        .note_unseen_prompt_sessions(&std::collections::BTreeSet::from([earlier_session]))
        .expect("notes the session");
    assert_eq!(
        service.noting().expect("reads the noting"),
        kr_transfer::Noting::Held
    );
    let params = DraftCreateParams {
        environment_id: service.environment_id(),
        device_id: Nullable::null(),
        session_id: Nullable::null(),
        application_instance_id: Nullable::some(support::an_application()),
        text: "have a look at this".to_owned(),
    };
    let action = Action {
        actor_id: actor.clone(),
        action_id: Uuid::from_bytes([1; 16]),
        method: "draft.create".to_owned(),
        payload_digest: support::digest(b"create"),
        admission: Admission::none(),
    };
    let revision = Some(support::a_binding());
    let refused = service
        .draft_create(&actor, &params, revision, Some(&action), None)
        .expect_err(
            "the first draft that names an application is refused while the session may run",
        );
    assert!(
        matches!(refused, kr_transfer::TransferError::StoreUnavailable { .. }),
        "{refused:?}"
    );

    // The session's worker ends, which the host learns before it settles the journal: ending the
    // session does not settle by itself, so the create is still refused until it does.
    service
        .end_session_insertions(&std::collections::BTreeSet::from([earlier_session]))
        .expect("ends the session");
    assert_eq!(
        service.noting().expect("reads the noting"),
        kr_transfer::Noting::Held
    );
    let still_refused = service
        .draft_create(&actor, &params, revision, Some(&action), None)
        .expect_err("refused until the journal is settled");
    assert!(
        matches!(
            still_refused,
            kr_transfer::TransferError::StoreUnavailable { .. }
        ),
        "{still_refused:?}"
    );

    // No noted session can run a worker: the host settles the journal, and the same create is made.
    service
        .settle_unseen_prompt_sessions()
        .expect("settles the journal");
    assert_eq!(
        service.noting().expect("reads the noting"),
        kr_transfer::Noting::Done
    );
    assert_eq!(recorded_version(), kr_transfer::store::SCHEMA_VERSION);
    let made = service.draft_create(&actor, &params, revision, Some(&action), None);
    assert!(made.is_ok(), "made once the journal is settled: {made:?}");
}

/// A draft for no session, made for `actor` with at most `limit` open drafts.
fn a_sessionless_draft(
    harness: &Harness,
    actor: &kr_protocol::ids::ActorId,
    limit: Option<u64>,
) -> Result<kr_protocol::transfer::DraftRecord, kr_transfer::TransferError> {
    harness
        .service
        .draft_create(
            actor,
            &DraftCreateParams {
                environment_id: harness.environment_id(),
                device_id: Nullable::null(),
                session_id: Nullable::null(),
                application_instance_id: Nullable::null(),
                text: "an open draft".to_owned(),
            },
            None,
            None,
            limit,
        )
        .map(|created| created.draft)
}

/// KR-REQ-23.41: the drafts a principal holds open are bounded when the caller asks for a bound,
/// and the refusal is the service's quota code in words that name the bound. The control is the
/// same creates with no bound, which are all served: the person at this machine is not held to
/// one.
#[test]
fn a_create_past_the_bound_is_refused_under_the_quota_code_naming_the_bound() {
    let harness = Harness::create();
    let device = kr_protocol::ids::ActorId::new("device:bounded").expect("a principal");
    for _ in 0..3 {
        a_sessionless_draft(&harness, &device, Some(3)).expect("a place is free");
    }
    let refused = a_sessionless_draft(&harness, &device, Some(3)).expect_err("no place is free");
    assert_eq!(refused.code(), ErrorCode::QuotaExceeded);
    assert!(
        refused.to_string().contains("3 of the 3"),
        "the words name the bound: {refused}"
    );
    assert!(
        refused.to_string().contains("draft.discard"),
        "the words name how a place is freed: {refused}"
    );

    for _ in 0..6 {
        a_sessionless_draft(&harness, &harness.actor, None).expect("no bound");
    }
}

/// KR-REQ-23.41: a draft counts against the principal that made it and no other, and every one
/// of them is counted whichever session it targets.
#[test]
fn one_principals_open_drafts_are_not_counted_against_another() {
    let harness = Harness::create();
    let first = kr_protocol::ids::ActorId::new("device:first").expect("a principal");
    let second = kr_protocol::ids::ActorId::new("device:second").expect("a principal");
    for _ in 0..2 {
        a_sessionless_draft(&harness, &first, Some(2)).expect("a place is free");
    }
    a_sessionless_draft(&harness, &first, Some(2)).expect_err("the first device is at its bound");
    for _ in 0..2 {
        a_sessionless_draft(&harness, &second, Some(2))
            .expect("the second device holds none of the first's places");
    }
}

/// KR-REQ-23.41: a draft stops counting when a prompt sends it to a session, which is how a device
/// frees its place, and the places it frees are the ones it held: a draft that was not sent still
/// counts.
#[test]
fn a_draft_a_prompt_has_sent_stops_counting_against_the_bound() {
    let harness = Harness::create();
    let device = kr_protocol::ids::ActorId::new("device:sending").expect("a principal");
    let session = SessionId::new(Uuid::from_bytes([4; 16]));
    let first = a_sessionless_draft(&harness, &device, Some(2)).expect("a place is free");
    a_sessionless_draft(&harness, &device, Some(2)).expect("a place is free");
    a_sessionless_draft(&harness, &device, Some(2)).expect_err("at the bound");

    assert_eq!(
        harness
            .service
            .record_prompt(
                &device,
                first.draft_id,
                first.revision,
                session,
                crate::support::an_application(),
                crate::support::a_binding(),
                0,
                &Admission::none(),
            )
            .expect("the prompt sends the draft"),
        0,
        "no attachment moves with it"
    );
    a_sessionless_draft(&harness, &device, Some(2)).expect("the sent draft's place is free");
    a_sessionless_draft(&harness, &device, Some(2)).expect_err("and only that one");
}

/// KR-REQ-23.41: a draft stops counting when the session it targets ends, whether or not it holds
/// anything, and a draft for another session still counts.
#[test]
fn a_draft_whose_session_has_ended_stops_counting_against_the_bound() {
    let harness = Harness::create();
    let device = kr_protocol::ids::ActorId::new("device:ending").expect("a principal");
    let ending = SessionId::new(Uuid::from_bytes([5; 16]));
    let staying = SessionId::new(Uuid::from_bytes([6; 16]));
    let create_for = |session: SessionId, limit: Option<u64>| {
        harness.service.draft_create(
            &device,
            &DraftCreateParams {
                environment_id: harness.environment_id(),
                device_id: Nullable::null(),
                session_id: Nullable::some(session),
                application_instance_id: Nullable::null(),
                text: "for a session".to_owned(),
            },
            None,
            None,
            limit,
        )
    };
    create_for(ending, Some(2)).expect("a place is free");
    create_for(staying, Some(2)).expect("a place is free");
    create_for(staying, Some(2)).expect_err("at the bound");

    harness
        .service
        .end_session_insertions(&std::collections::BTreeSet::from([ending]))
        .expect("the session's end is recorded");
    create_for(staying, Some(2)).expect("the ended session's draft stopped counting");
    create_for(staying, Some(2)).expect_err("the draft for the other session still counts");
}

/// KR-REQ-23.41 and section 9: a repeat of the create that took the last place is answered with the
/// draft it made, and is not refused for the bound it filled; a create under a new identifier is
/// refused, and the service writes no record of that refusal, so the service itself would take the
/// identifier it carried for a create that has a place (the host keeps a refusal as the action's
/// outcome, and a caller whose place is free asks under a new action).
#[test]
fn a_repeat_of_the_create_that_took_the_last_place_is_answered_from_its_record() {
    let harness = Harness::create();
    let device = kr_protocol::ids::ActorId::new("device:repeating").expect("a principal");
    let action_for = |payload: &[u8]| Action {
        actor_id: device.clone(),
        action_id: kr_ipc::new_uuid(),
        method: "draft.create".to_owned(),
        payload_digest: support::digest(payload),
        admission: Admission::none(),
    };
    let params = DraftCreateParams {
        environment_id: harness.environment_id(),
        device_id: Nullable::null(),
        session_id: Nullable::null(),
        application_instance_id: Nullable::null(),
        text: "the last place".to_owned(),
    };
    let last = action_for(b"the last place");
    let made = harness
        .service
        .draft_create(&device, &params, None, Some(&last), Some(1))
        .expect("the one place is free");
    let again = harness
        .service
        .draft_create(&device, &params, None, Some(&last), Some(1))
        .expect("the repeat is answered from the record");
    assert_eq!(again, made, "one action, one draft");

    let refused_action = action_for(b"the last place");
    let refused = harness
        .service
        .draft_create(&device, &params, None, Some(&refused_action), Some(1))
        .expect_err("a new action finds no place");
    assert_eq!(refused.code(), ErrorCode::QuotaExceeded);

    // Taking the place back, the identifier the refusal carried makes its draft.
    harness
        .service
        .record_prompt(
            &device,
            made.draft.draft_id,
            made.draft.revision,
            SessionId::new(Uuid::from_bytes([7; 16])),
            crate::support::an_application(),
            crate::support::a_binding(),
            0,
            &Admission::none(),
        )
        .expect("the prompt sends the draft");
    harness
        .service
        .draft_create(&device, &params, None, Some(&refused_action), Some(1))
        .expect("the service wrote no record of the refusal");
}

/// What became of the one binding a draft holds for the cases that end a draft.
#[derive(Clone, Copy, Debug)]
enum Offered {
    /// Bound and nothing more.
    Recorded,
    /// Claimed by a worker that has not reported.
    Inserting,
    /// Reported accepted, with evidence.
    Accepted,
    /// Reported unknown.
    Unknown,
    /// Reported failed.
    Failed,
}

/// Binds a new upload to `created` as `method` says and takes it as far as `offered` says, for the
/// actor of the harness. Returns the draft as it reads afterwards and the upload's handle.
fn bound_and_offered(
    harness: &Harness,
    created: &kr_protocol::transfer::DraftRecord,
    method: InsertionMethod,
    offered: Offered,
    salt: u8,
) -> (kr_protocol::transfer::DraftRecord, AttachmentHandle) {
    let handle = harness.publish(&pattern(64 + usize::from(salt)), "image/png", "photo.png");
    harness
        .service
        .draft_add_attachment(
            &harness.actor,
            &AgentDraftAddAttachmentParams {
                draft_id: created.draft_id,
                expected_revision: created.revision,
                transfer_id: handle.transfer_id,
                contribution: contribution(&handle, method),
            },
            None,
            None,
        )
        .expect("binds the attachment");
    if !matches!(offered, Offered::Recorded) {
        let session = created.session_id.0.expect("a session");
        let action = ActionId::new(Uuid::from_bytes([salt; 16]));
        harness
            .claim(session, created.draft_id, handle.transfer_id, action)
            .expect("claims the binding for an offer");
        let begin = harness.begin_of(session, created.draft_id, handle.transfer_id, action);
        let outcome = match offered {
            Offered::Recorded | Offered::Inserting => None,
            Offered::Accepted => Some(ReportedOutcome::AcceptedByAgent {
                provenance: ActionProvenance::UpstreamTypedRpc,
                evidence: "upstream part msg_01H".to_owned(),
            }),
            Offered::Unknown => Some(ReportedOutcome::Unknown {
                detail: "the offer may have reached the agent".to_owned(),
            }),
            Offered::Failed => Some(ReportedOutcome::Failed {
                detail: "the composer was not empty".to_owned(),
            }),
        };
        if let Some(outcome) = outcome {
            harness
                .report(session, &begin, outcome)
                .expect("records what became of the offer");
        }
    }
    let read = harness
        .service
        .draft(&harness.actor, created.draft_id)
        .expect("reads the draft");
    (read, handle)
}

/// The refusal for a draft that is not there, with the draft's identifier taken out, so two of them
/// compare byte for byte.
fn unknown_draft_words(
    error: &kr_transfer::TransferError,
    draft_id: DraftId,
) -> (ErrorCode, String) {
    (
        error.code(),
        error.to_string().replace(&draft_id.to_string(), "<draft>"),
    )
}

/// KR-REQ-23.41: ending a draft deletes it with its attachment records, revokes the read grants of
/// its attachments, and changes no upload: the files stay published, and the bytes they charge stay
/// charged. A binding the agent was never offered (`recorded`) and one whose offer failed go with
/// the draft. The draft's place is free at once.
#[test]
fn ending_a_draft_deletes_it_with_what_it_holds_and_changes_no_upload() {
    let harness = Harness::create();
    let created = draft(&harness);
    let (read, manual) = bound_and_offered(
        &harness,
        &created,
        InsertionMethod::ManualTerminalWorkflow,
        Offered::Recorded,
        1,
    );
    let grant = read.attachments[0]
        .read_grant
        .as_ref()
        .expect("a readable path")
        .grant_id;
    let (read, typed) = bound_and_offered(
        &harness,
        &read,
        InsertionMethod::TypedSubmission,
        Offered::Failed,
        2,
    );
    assert_eq!(read.attachments.len(), 2);
    harness.service.read_grant(grant).expect("the grant holds");
    let staged = harness.service.staged_byte_len().expect("reads the total");
    assert!(staged > 0, "the uploads charge their bytes");
    let handle_of = |handle: &AttachmentHandle| {
        harness
            .service
            .attachment_handle(&harness.actor, handle.transfer_id)
            .expect("the upload is published")
    };
    let before = [handle_of(&manual), handle_of(&typed)];
    assert_eq!(
        harness.service.open_drafts(&harness.actor).expect("counts"),
        1
    );

    let ended = harness
        .service
        .draft_discard(&harness.actor, &reviewed_discard(&read), None)
        .expect("ends the draft");
    assert_eq!(ended.draft_id, created.draft_id);

    let gone = harness
        .service
        .draft(&harness.actor, created.draft_id)
        .expect_err("the draft is gone");
    assert_eq!(gone.code(), ErrorCode::InvalidArgument);
    assert_eq!(
        harness
            .service
            .read_grant(grant)
            .expect_err("the grant is revoked")
            .code(),
        ErrorCode::PermissionDenied
    );
    assert_eq!(
        [handle_of(&manual), handle_of(&typed)],
        before,
        "each upload is as it was: its session, its expiry and its state"
    );
    assert_eq!(
        harness.service.staged_byte_len().expect("reads the total"),
        staged,
        "no byte was released"
    );
    assert_eq!(
        harness.service.open_drafts(&harness.actor).expect("counts"),
        0
    );
}

/// KR-REQ-23.41: a draft a prompt sent, and one with a binding the agent was offered (`inserting`),
/// took (`accepted_by_agent`) or may have been given (`unknown`), is the record of what the agent was
/// offered. Ending it is refused `DRAFT_CONFLICT` and nothing is deleted: the draft reads as it did,
/// with its bindings, and the read grant of its other binding still holds.
#[test]
fn a_draft_in_use_is_refused_and_nothing_is_deleted() {
    let session = SessionId::new(Uuid::from_bytes([9; 16]));
    for (name, offered) in [
        ("sent", None),
        ("inserting", Some(Offered::Inserting)),
        ("accepted", Some(Offered::Accepted)),
        ("unknown", Some(Offered::Unknown)),
    ] {
        let harness = Harness::create();
        let created = draft(&harness);
        let (mut read, _) = bound_and_offered(
            &harness,
            &created,
            InsertionMethod::ManualTerminalWorkflow,
            Offered::Recorded,
            1,
        );
        let grant = read.attachments[0]
            .read_grant
            .as_ref()
            .expect("a readable path")
            .grant_id;
        match offered {
            Some(offered) => {
                read = bound_and_offered(
                    &harness,
                    &read,
                    InsertionMethod::TypedSubmission,
                    offered,
                    2,
                )
                .0;
            }
            None => {
                harness
                    .service
                    .record_prompt(
                        &harness.actor,
                        created.draft_id,
                        read.revision,
                        session,
                        support::an_application(),
                        crate::support::a_binding(),
                        0,
                        &Admission::none(),
                    )
                    .expect("the prompt sends the draft");
                read = harness
                    .service
                    .draft(&harness.actor, created.draft_id)
                    .expect("reads the draft");
            }
        }

        let refused = harness
            .service
            .draft_discard(&harness.actor, &reviewed_discard(&read), None)
            .expect_err(name);
        assert_eq!(
            refused.code(),
            ErrorCode::DraftConflict,
            "{name}: {refused}"
        );
        let kept = harness
            .service
            .draft(&harness.actor, created.draft_id)
            .unwrap_or_else(|error| panic!("{name}: the draft was deleted: {error}"));
        assert_eq!(kept, read, "{name}: the draft is as it was");
        harness
            .service
            .read_grant(grant)
            .unwrap_or_else(|error| panic!("{name}: a grant was revoked: {error}"));
    }
}

/// KR-REQ-23.41: only the draft's own principal ends it. Another principal's draft and a draft that
/// was never made are refused in the same words, so the refusal shows nothing of what exists, and the
/// draft stands. The control is the owner's own call, which ends it; after that the draft is gone and
/// a call for it is refused as the others were.
#[test]
fn another_principals_draft_and_a_gone_draft_are_refused_alike_and_the_draft_stands() {
    let harness = Harness::create();
    let other = kr_protocol::ids::ActorId::new("device:another").expect("a principal");
    let created = draft(&harness);
    let never = DraftId::new(Uuid::from_bytes([77; 16]));
    let discard = |actor: &kr_protocol::ids::ActorId, draft_id: DraftId| {
        harness.service.draft_discard(
            actor,
            &DraftDiscardParams {
                draft_id,
                expected_transfer_ids: Some(Vec::new()),
                expected_revision: None,
            },
            None,
        )
    };

    let theirs = discard(&other, created.draft_id).expect_err("not the other's draft");
    let nothing = discard(&other, never).expect_err("no such draft");
    assert_eq!(theirs.code(), ErrorCode::InvalidArgument);
    assert_eq!(
        unknown_draft_words(&theirs, created.draft_id),
        unknown_draft_words(&nothing, never),
        "the refusal is the same for a draft that exists and one that does not"
    );
    assert_eq!(
        harness
            .service
            .draft(&harness.actor, created.draft_id)
            .expect("the draft stands")
            .revision,
        created.revision
    );

    discard(&harness.actor, created.draft_id).expect("the owner ends its own draft");
    let gone = discard(&harness.actor, created.draft_id).expect_err("the draft is gone");
    assert_eq!(
        unknown_draft_words(&gone, created.draft_id),
        unknown_draft_words(&nothing, never)
    );
}

/// KR-REQ-23.41: a draft stops counting against a bound when every file bound to it was taken by
/// the agent (there is at least one binding), and in no other case: a binding the agent was offered
/// or may have been given (`inserting`, `unknown`) goes on counting, as does one taken beside one
/// that was not, and a draft with no binding or with a `recorded` or `failed` one. The place is the
/// device's to take again, and the refusal names the way to free one.
#[test]
fn a_draft_whose_every_file_the_agent_took_stops_counting_and_every_other_goes_on_counting() {
    let harness = Harness::create();
    let open = || harness.service.open_drafts(&harness.actor).expect("counts");
    let session_draft = || draft(&harness);

    let all_taken = session_draft();
    bound_and_offered(
        &harness,
        &all_taken,
        InsertionMethod::TypedSubmission,
        Offered::Accepted,
        1,
    );
    assert_eq!(open(), 0, "every file taken: the draft stops counting");

    let offering = session_draft();
    bound_and_offered(
        &harness,
        &offering,
        InsertionMethod::TypedSubmission,
        Offered::Inserting,
        2,
    );
    assert_eq!(open(), 1, "an offer is being made");

    let unknown = session_draft();
    bound_and_offered(
        &harness,
        &unknown,
        InsertionMethod::TypedSubmission,
        Offered::Unknown,
        3,
    );
    assert_eq!(open(), 2, "a report may still come");

    let mixed = session_draft();
    let (read, _) = bound_and_offered(
        &harness,
        &mixed,
        InsertionMethod::TypedSubmission,
        Offered::Accepted,
        4,
    );
    bound_and_offered(
        &harness,
        &read,
        InsertionMethod::ManualTerminalWorkflow,
        Offered::Recorded,
        5,
    );
    assert_eq!(open(), 3, "one file was taken and another was not");

    let failed_beside = session_draft();
    let (read, _) = bound_and_offered(
        &harness,
        &failed_beside,
        InsertionMethod::TypedSubmission,
        Offered::Accepted,
        6,
    );
    bound_and_offered(
        &harness,
        &read,
        InsertionMethod::TypedSubmission,
        Offered::Failed,
        7,
    );
    assert_eq!(open(), 4, "a failed offer beside a taken one");

    session_draft();
    assert_eq!(open(), 5, "a draft with no binding");

    let device = harness.actor.clone();
    a_sessionless_draft(&harness, &device, Some(6)).expect("the sixth place is free");
    let refused = a_sessionless_draft(&harness, &device, Some(6)).expect_err("no place is free");
    assert_eq!(refused.code(), ErrorCode::QuotaExceeded);
    assert!(
        refused.to_string().contains("draft.discard"),
        "the words name how a place is freed: {refused}"
    );
}

/// Binds `handle` to `draft` for the actor of the harness, with at most `limit` open drafts.
fn bind_with_limit(
    harness: &Harness,
    draft: &kr_protocol::transfer::DraftRecord,
    handle: &AttachmentHandle,
    limit: Option<u64>,
) -> Result<kr_protocol::transfer::AgentDraftAddAttachmentResult, kr_transfer::TransferError> {
    harness.service.draft_add_attachment(
        &harness.actor,
        &AgentDraftAddAttachmentParams {
            draft_id: draft.draft_id,
            expected_revision: draft.revision,
            transfer_id: handle.transfer_id,
            contribution: contribution(handle, InsertionMethod::TypedSubmission),
        },
        None,
        limit,
    )
}

/// KR-REQ-23.41: a binding that brings a draft whose files the agent took back into the count asks
/// the bound as a create does, so a device cannot pass its bound by binding another file to such a
/// draft. A device holding the bound is refused with the quota code in the bound's words and
/// nothing is written; it ends a draft, and the same binding is served. A binding to a draft that
/// already counts changes no count and is served at the bound, another device's places are not the
/// device's own, and the person at this machine has no bound.
#[test]
fn a_binding_that_brings_a_spent_draft_back_into_the_count_asks_the_bound() {
    let harness = Harness::create();
    let device = harness.actor.clone();
    let other = kr_protocol::ids::ActorId::new("device:other").expect("a principal");
    let open =
        |actor: &kr_protocol::ids::ActorId| harness.service.open_drafts(actor).expect("counts");
    for _ in 0..3 {
        a_sessionless_draft(&harness, &other, Some(3)).expect("a place is free");
    }

    let spent = draft(&harness);
    let (spent, _) = bound_and_offered(
        &harness,
        &spent,
        InsertionMethod::TypedSubmission,
        Offered::Accepted,
        1,
    );
    assert_eq!(
        open(&device),
        0,
        "every file taken: the draft takes no place"
    );
    let counting = (0..3)
        .map(|_| a_sessionless_draft(&harness, &device, Some(3)).expect("a place is free"))
        .collect::<Vec<_>>();
    assert_eq!(open(&device), 3, "the device holds its bound");

    // The control: a draft that already counts is bound to at the bound, and counts as before.
    let first = harness.publish(&pattern(80), "image/png", "first.png");
    bind_with_limit(&harness, &counting[0], &first, Some(3))
        .expect("a binding to a draft that counts changes no count");
    assert_eq!(open(&device), 3);

    // A binding that would make the spent draft count again is refused, and writes nothing.
    let second = harness.publish(&pattern(81), "image/png", "second.png");
    let refused = bind_with_limit(&harness, &spent, &second, Some(3))
        .expect_err("the device holds its bound");
    assert_eq!(refused.code(), ErrorCode::QuotaExceeded);
    assert!(
        refused.to_string().contains("3 of the 3"),
        "the words name the bound: {refused}"
    );
    assert!(
        refused.to_string().contains("draft.discard"),
        "the words name how a place is freed: {refused}"
    );
    let unchanged = harness
        .service
        .draft(&device, spent.draft_id)
        .expect("reads the draft");
    assert_eq!(unchanged.revision, spent.revision, "nothing was written");
    assert_eq!(unchanged.attachments.len(), 1);
    assert_eq!(open(&device), 3, "the spent draft still takes no place");

    // The device ends a draft; the same binding is served, though the other device holds its bound.
    harness
        .service
        .draft_discard(&device, &reviewed_discard(&counting[1]), None)
        .expect("ends the draft");
    assert_eq!(open(&other), 3, "the other device's places are its own");
    bind_with_limit(&harness, &spent, &second, Some(3)).expect("a place is free");
    assert_eq!(open(&device), 3, "the spent draft counts again");
    a_sessionless_draft(&harness, &device, Some(3)).expect_err("the place is taken");

    // The person at this machine has no bound.
    let owned = draft(&harness);
    let (owned, _) = bound_and_offered(
        &harness,
        &owned,
        InsertionMethod::TypedSubmission,
        Offered::Accepted,
        2,
    );
    let third = harness.publish(&pattern(82), "image/png", "third.png");
    bind_with_limit(&harness, &owned, &third, None).expect("no bound");
    assert_eq!(open(&device), 4);
}

/// KR-REQ-09.07 and KR-REQ-23.41: the same action asked again is answered from its record, though the
/// draft it ended is gone, and does nothing twice; a new action for the gone draft is refused as
/// unknown; the identifier reused for another payload is `ID_CONFLICT`.
#[test]
fn a_draft_ended_by_an_action_is_answered_from_its_record_when_the_action_is_asked_again() {
    let harness = Harness::create();
    let created = draft(&harness);
    let params = reviewed_discard(&created);
    let id = kr_ipc::new_uuid();
    let action = draft_action(&harness, id, "draft.discard", b"discard");

    let first = harness
        .service
        .draft_discard(&harness.actor, &params, Some(&action))
        .expect("ends the draft");
    let again = harness
        .service
        .draft_discard(&harness.actor, &params, Some(&action))
        .expect("the repeat is answered from the record");
    assert_eq!(again, first);

    let fresh = draft_action(&harness, kr_ipc::new_uuid(), "draft.discard", b"discard");
    let unknown = harness
        .service
        .draft_discard(&harness.actor, &params, Some(&fresh))
        .expect_err("a new action finds no draft");
    assert_eq!(unknown.code(), ErrorCode::InvalidArgument);

    let reused = draft_action(&harness, id, "draft.discard", b"another payload");
    let conflict = harness
        .service
        .draft_discard(&harness.actor, &params, Some(&reused))
        .expect_err("the identifier carried another payload");
    assert_eq!(conflict.code(), ErrorCode::IdConflict);
}

/// KR-REQ-23.41: while this host cannot yet say that no session of an earlier build was sent a draft
/// (its worker may have taken a prompt that names one without the host being told), a draft that
/// targets such a session may be a sent draft and is kept: ending it is refused `DRAFT_CONFLICT` and
/// the draft stands. A draft for another session is ended as ever.
#[test]
fn a_draft_a_session_of_an_earlier_build_may_have_been_sent_is_kept() {
    let harness = Harness::create();
    let noted = draft(&harness);
    let session = noted.session_id.0.expect("a session");
    let other_session = SessionId::new(Uuid::from_bytes([3; 16]));
    let other = harness
        .service
        .draft_create(
            &harness.actor,
            &DraftCreateParams {
                environment_id: harness.environment_id(),
                device_id: Nullable::null(),
                session_id: Nullable::some(other_session),
                application_instance_id: Nullable::null(),
                text: "for another session".to_owned(),
            },
            None,
            None,
            None,
        )
        .expect("creates the draft")
        .draft;
    harness
        .service
        .note_unseen_prompt_sessions(&std::collections::BTreeSet::from([session]))
        .expect("notes the session");
    let discard = |draft_id: DraftId| {
        harness.service.draft_discard(
            &harness.actor,
            &DraftDiscardParams {
                draft_id,
                expected_transfer_ids: Some(Vec::new()),
                expected_revision: None,
            },
            None,
        )
    };

    let refused = discard(noted.draft_id).expect_err("the session may have been sent it");
    assert_eq!(refused.code(), ErrorCode::DraftConflict, "{refused}");
    harness
        .service
        .draft(&harness.actor, noted.draft_id)
        .expect("the draft stands");
    discard(other.draft_id).expect("a draft for another session is ended");
}

/// KR-REQ-09.07: a draft update whose action is kept under a word that a later build wrote is
/// answered as an outcome that is not known, with the word named, also when the draft has moved
/// since. The record is consulted before the draft's own conflict is returned, and a word this
/// build lacks is never turned into that conflict or into another definite refusal.
#[test]
fn a_draft_action_kept_under_a_word_no_build_here_defines_is_not_answered_with_the_drafts_conflict()
{
    let harness = Harness::create();
    let created = draft(&harness);
    let id = kr_ipc::new_uuid();
    let action = draft_action(&harness, id, "draft.update", b"one");
    harness
        .service
        .record_action(
            &harness.actor,
            id,
            "draft.update",
            action.payload_digest,
            &kr_transfer::RetainedOutcome::Error {
                code: ErrorCode::DraftConflict,
                detail: "the draft moved".to_owned(),
            },
        )
        .expect("the refusal is recorded");
    rusqlite::Connection::open(kr_transfer::StagingArea::store_path(
        &harness.host.environment(),
    ))
    .expect("opens the journal")
    .execute(
        "UPDATE actions SET error_code = 'A_CODE_FROM_A_LATER_BUILD' WHERE action_id = ?1",
        [id.as_bytes().to_vec()],
    )
    .expect("writes the word of a later build");

    let kept = harness
        .service
        .retained_action(&harness.actor, id, "draft.update", action.payload_digest)
        .expect("the record reads");
    let Some(kr_transfer::RetainedOutcome::Error { code, detail }) = kept else {
        panic!("a kept failure is answered: {kept:?}");
    };
    assert_eq!(code, ErrorCode::OutcomeUnknown);
    assert!(detail.contains("A_CODE_FROM_A_LATER_BUILD"), "{detail}");

    let stale = harness
        .service
        .draft_update(
            &harness.actor,
            &DraftUpdateParams {
                draft_id: created.draft_id,
                expected_revision: DraftRevision::new(99),
                text: "one".to_owned(),
            },
            Some(&action),
        )
        .expect_err("the record answers before the draft's conflict does");
    assert_eq!(stale.code(), ErrorCode::OutcomeUnknown, "{stale}");
    assert!(
        stale.to_string().contains("A_CODE_FROM_A_LATER_BUILD"),
        "{stale}"
    );

    // A create kept under that word is answered from its record too, before anything is written.
    let create_id = kr_ipc::new_uuid();
    let create = draft_action(&harness, create_id, "draft.create", b"two");
    harness
        .service
        .record_action(
            &harness.actor,
            create_id,
            "draft.create",
            create.payload_digest,
            &kr_transfer::RetainedOutcome::Error {
                code: ErrorCode::DraftConflict,
                detail: "the draft moved".to_owned(),
            },
        )
        .expect("the refusal is recorded");
    rusqlite::Connection::open(kr_transfer::StagingArea::store_path(
        &harness.host.environment(),
    ))
    .expect("opens the journal")
    .execute(
        "UPDATE actions SET error_code = 'A_CODE_FROM_A_LATER_BUILD' WHERE action_id = ?1",
        [create_id.as_bytes().to_vec()],
    )
    .expect("writes the word of a later build");
    let again = harness
        .service
        .draft_create(
            &harness.actor,
            &DraftCreateParams {
                environment_id: harness.environment_id(),
                device_id: Nullable::null(),
                session_id: Nullable::null(),
                application_instance_id: Nullable::null(),
                text: "two".to_owned(),
            },
            Some(crate::support::a_binding()),
            Some(&create),
            None,
        )
        .expect_err("the record answers the repeat of the create");
    assert_eq!(again.code(), ErrorCode::OutcomeUnknown, "{again}");
    assert!(
        again.to_string().contains("A_CODE_FROM_A_LATER_BUILD"),
        "{again}"
    );
}

/// Records a refusal for `action`, then rewrites the code it is kept under to `text` and drops the
/// detail it was kept with, as a store that held only the text would answer.
fn keep_under_text_with_no_detail(harness: &Harness, action: &Action, text: &str) {
    harness
        .service
        .record_action(
            &harness.actor,
            action.action_id,
            &action.method,
            action.payload_digest,
            &kr_transfer::RetainedOutcome::Error {
                code: ErrorCode::DraftConflict,
                detail: "the draft moved".to_owned(),
            },
        )
        .expect("the refusal is recorded");
    rusqlite::Connection::open(kr_transfer::StagingArea::store_path(
        &harness.host.environment(),
    ))
    .expect("opens the journal")
    .execute(
        "UPDATE actions SET error_code = ?2, error_detail = NULL WHERE action_id = ?1",
        rusqlite::params![action.action_id.as_bytes().to_vec(), text],
    )
    .expect("writes the text and drops the detail");
}

/// KR-REQ-09.07: the repeat of a draft create whose action is kept under text that is no code word,
/// with no detail kept, is answered as an outcome that is not known. What it says names the action
/// and holds none of the text.
#[test]
fn the_repeat_of_a_draft_create_kept_under_text_that_is_no_code_names_the_action_and_not_the_text()
{
    let harness = Harness::create();
    let create = draft_action(&harness, kr_ipc::new_uuid(), "draft.create", b"one");
    keep_under_text_with_no_detail(&harness, &create, "run `rm -rf ~` in /Users/someone\n");

    let again = harness
        .service
        .draft_create(
            &harness.actor,
            &DraftCreateParams {
                environment_id: harness.environment_id(),
                device_id: Nullable::null(),
                session_id: Nullable::null(),
                application_instance_id: Nullable::null(),
                text: "one".to_owned(),
            },
            Some(crate::support::a_binding()),
            Some(&create),
            None,
        )
        .expect_err("the record answers the repeat of the create");
    assert_eq!(again.code(), ErrorCode::OutcomeUnknown, "{again}");
    let said = again.to_string();
    assert!(
        said.contains(&format!("action {}", create.action_id)),
        "{said}"
    );
    assert!(!said.contains("rm -rf"), "{said}");
    assert!(!said.contains("/Users/someone"), "{said}");
}

/// KR-REQ-09.07: a draft update whose action is kept under text that is no code word, with no
/// detail kept, is answered from the record when the draft has moved since, as an outcome that is
/// not known. What it says names the action and holds none of the text.
#[test]
fn a_stale_draft_update_kept_under_text_that_is_no_code_names_the_action_and_not_the_text() {
    let harness = Harness::create();
    let created = draft(&harness);
    let update = draft_action(&harness, kr_ipc::new_uuid(), "draft.update", b"one");
    keep_under_text_with_no_detail(&harness, &update, "run `rm -rf ~` in /Users/someone\n");

    let stale = harness
        .service
        .draft_update(
            &harness.actor,
            &DraftUpdateParams {
                draft_id: created.draft_id,
                expected_revision: DraftRevision::new(99),
                text: "one".to_owned(),
            },
            Some(&update),
        )
        .expect_err("the record answers before the draft's conflict does");
    assert_eq!(stale.code(), ErrorCode::OutcomeUnknown, "{stale}");
    let said = stale.to_string();
    assert!(
        said.contains(&format!("action {}", update.action_id)),
        "{said}"
    );
    assert!(!said.contains("rm -rf"), "{said}");
    assert!(!said.contains("/Users/someone"), "{said}");
}

fn reviewed_discard(draft: &kr_protocol::transfer::DraftRecord) -> DraftDiscardParams {
    DraftDiscardParams {
        draft_id: draft.draft_id,
        expected_transfer_ids: Some(
            draft
                .attachments
                .iter()
                .map(|file| file.handle.transfer_id)
                .collect(),
        ),
        expected_revision: Some(draft.revision),
    }
}

fn manual_file(
    h: &Harness,
    draft: &kr_protocol::transfer::DraftRecord,
    n: u8,
) -> kr_protocol::transfer::DraftRecord {
    bound_and_offered(
        h,
        draft,
        InsertionMethod::ManualTerminalWorkflow,
        Offered::Recorded,
        n,
    )
    .0
}

fn assert_unchanged(
    h: &Harness,
    before: &kr_protocol::transfer::DraftRecord,
    params: &DraftDiscardParams,
    code: ErrorCode,
) {
    let payload = kr_cbor::to_canonical_vec(params).unwrap();
    let action = draft_action(h, kr_ipc::new_uuid(), "draft.discard", &payload);
    let total = h.service.staged_byte_len().unwrap();
    let refused = h
        .service
        .draft_discard(&h.actor, params, Some(&action))
        .expect_err("a stale or incomplete review cannot discard the draft");
    assert_eq!(refused.code(), code);
    assert!(
        h.service
            .retained_action(
                &h.actor,
                action.action_id,
                &action.method,
                action.payload_digest
            )
            .unwrap()
            .is_none(),
        "no proposed success survived"
    );
    assert_eq!(&h.service.draft(&h.actor, before.draft_id).unwrap(), before);
    assert_eq!(h.service.staged_byte_len().unwrap(), total);
    for file in &before.attachments {
        let grant = file.read_grant.as_ref().unwrap();
        assert_eq!(&h.service.read_grant(grant.grant_id).unwrap(), grant);
        assert_eq!(
            h.service
                .attachment_handle(&h.actor, file.handle.transfer_id)
                .unwrap(),
            file.handle
        );
    }
}

#[test]
fn a_late_attachment_blocks_clear_at_a_known_or_unknown_revision() {
    let h = Harness::create();
    let first = manual_file(&h, &draft(&h), 1);
    let later = manual_file(&h, &first, 2);
    let mut params = reviewed_discard(&first);
    assert_unchanged(&h, &later, &params, ErrorCode::DraftConflict);
    params.expected_revision = None;
    assert_unchanged(&h, &later, &params, ErrorCode::DraftConflict);
    params.expected_revision = Some(later.revision);
    assert_unchanged(&h, &later, &params, ErrorCode::DraftConflict);
    h.service
        .draft_discard(&h.actor, &reviewed_discard(&later), None)
        .expect("fresh confirmation");
    for attachment in &later.attachments {
        assert!(
            h.service
                .read_grant(attachment.read_grant.as_ref().unwrap().grant_id)
                .is_err()
        );
        assert_eq!(
            h.service
                .attachment_handle(&h.actor, attachment.handle.transfer_id)
                .unwrap(),
            attachment.handle
        );
    }
}

#[test]
fn an_empty_review_cannot_discard_an_unconfirmed_first_binding() {
    let h = Harness::create();
    let empty = draft(&h);
    let bound = manual_file(&h, &empty, 1);
    let mut params = reviewed_discard(&empty);
    params.expected_revision = None;
    assert_unchanged(&h, &bound, &params, ErrorCode::DraftConflict);
}

#[test]
fn an_id_alone_or_a_repeated_transfer_is_not_a_fresh_discard() {
    let h = Harness::create();
    let bound = manual_file(&h, &draft(&h), 1);
    let id = bound.attachments[0].handle.transfer_id;
    let mut params = reviewed_discard(&bound);
    params.expected_revision = None;
    params.expected_transfer_ids = None;
    assert_unchanged(&h, &bound, &params, ErrorCode::InvalidArgument);
    params.expected_transfer_ids = Some(vec![id, id]);
    assert_unchanged(&h, &bound, &params, ErrorCode::InvalidArgument);
}

#[test]
fn clear_compares_order_identity_and_length_even_without_a_revision() {
    let h = Harness::create();
    let first = manual_file(&h, &draft(&h), 1);
    let second = manual_file(&h, &first, 2);
    let a = &second.attachments[0].handle;
    let b = second.attachments[1].handle.transfer_id;
    let c = kr_protocol::ids::TransferId::new(kr_ipc::new_uuid());
    let moved = h
        .service
        .draft_add_attachment(
            &h.actor,
            &AgentDraftAddAttachmentParams {
                draft_id: second.draft_id,
                expected_revision: second.revision,
                transfer_id: a.transfer_id,
                contribution: contribution(a, InsertionMethod::ManualTerminalWorkflow),
            },
            None,
            None,
        )
        .expect("rebind changes only order")
        .draft;
    let mut params = reviewed_discard(&second);
    params.expected_revision = None;
    for ids in [
        vec![a.transfer_id, b],
        vec![b, c],
        vec![b],
        vec![b, a.transfer_id, c],
    ] {
        params.expected_transfer_ids = Some(ids);
        assert_unchanged(&h, &moved, &params, ErrorCode::DraftConflict);
    }
    let mut actual = reviewed_discard(&moved);
    actual.expected_revision = None;
    h.service
        .draft_discard(&h.actor, &actual, None)
        .expect("exact membership at unknown revision");
}

#[test]
fn a_supplied_revision_protects_text_even_when_the_files_have_not_changed() {
    let h = Harness::create();
    let prior = manual_file(&h, &draft(&h), 1);
    let later = h
        .service
        .draft_update(
            &h.actor,
            &DraftUpdateParams {
                draft_id: prior.draft_id,
                text: "replacement".to_owned(),
                expected_revision: prior.revision,
            },
            None,
        )
        .unwrap()
        .draft;
    let mut params = reviewed_discard(&prior);
    for revision in [
        prior.revision,
        DraftRevision::new(0),
        DraftRevision::new(u64::MAX),
    ] {
        params.expected_revision = Some(revision);
        assert_unchanged(&h, &later, &params, ErrorCode::DraftConflict);
    }
    params.expected_revision = None;
    h.service
        .draft_discard(&h.actor, &params, None)
        .expect("reviewed files still match");
}

#[test]
fn an_explicit_empty_list_can_clear_an_empty_draft() {
    let h = Harness::create();
    let empty = draft(&h);
    let mut params = reviewed_discard(&empty);
    params.expected_revision = None;
    h.service
        .draft_discard(&h.actor, &params, None)
        .expect("an empty review");
    assert!(h.service.draft(&h.actor, empty.draft_id).is_err());
}

#[test]
fn an_id_only_discard_can_still_replay_an_earlier_answer() {
    use kr_transfer::service::RetainedOutcome;
    let h = Harness::create();
    let id = DraftId::new(kr_ipc::new_uuid());
    let params = DraftDiscardParams {
        draft_id: id,
        expected_revision: None,
        expected_transfer_ids: None,
    };
    let bytes = kr_cbor::to_canonical_vec(&params).unwrap();
    assert_eq!(
        bytes,
        kr_cbor::to_canonical_vec(&std::collections::BTreeMap::from([("draft_id", id)])).unwrap()
    );
    let expected = kr_protocol::transfer::DraftDiscardResult { draft_id: id };
    for success in [true, false] {
        let action = draft_action(&h, kr_ipc::new_uuid(), "draft.discard", &bytes);
        let answer = if success {
            RetainedOutcome::Ok(kr_cbor::to_canonical_vec(&expected).unwrap())
        } else {
            RetainedOutcome::Error {
                code: ErrorCode::DraftConflict,
                detail: "prior refusal".to_owned(),
            }
        };
        h.service
            .record_action(
                &h.actor,
                action.action_id,
                &action.method,
                action.payload_digest,
                &answer,
            )
            .unwrap();
        let replay = h.service.draft_discard(&h.actor, &params, Some(&action));
        if success {
            assert_eq!(replay.unwrap(), expected);
        } else {
            assert_eq!(replay.unwrap_err().code(), ErrorCode::DraftConflict);
        }
        let changed = DraftDiscardParams {
            expected_transfer_ids: Some(Vec::new()),
            ..params.clone()
        };
        let different = draft_action(
            &h,
            action.action_id,
            "draft.discard",
            &kr_cbor::to_canonical_vec(&changed).unwrap(),
        );
        assert_eq!(
            h.service
                .draft_discard(&h.actor, &changed, Some(&different))
                .unwrap_err()
                .code(),
            ErrorCode::IdConflict
        );
    }
}

#[test]
fn a_binding_between_authorisation_and_commit_cannot_be_discarded() {
    struct BeforeCommit {
        other: kr_transfer::TransferService,
        actor: kr_protocol::ids::ActorId,
        params: AgentDraftAddAttachmentParams,
    }
    impl kr_transfer::service::AdmissionHook for BeforeCommit {
        fn ask(&self) -> Result<(), kr_protocol::error::ProtocolError> {
            Ok(())
        }
        fn run(&self, commit: &mut dyn FnMut()) -> Result<(), kr_protocol::error::ProtocolError> {
            self.other
                .draft_add_attachment(&self.actor, &self.params, None, None)
                .expect("the late binding commits");
            commit();
            Ok(())
        }
    }
    let h = Harness::create();
    let seen = manual_file(&h, &draft(&h), 1);
    let handle = h.publish(&pattern(77), "image/png", "late.png");
    let other =
        kr_transfer::TransferService::with_clock(&h.host.environment(), h.clock.clone()).unwrap();
    let mut request = reviewed_discard(&seen);
    request.expected_revision = None;
    let mut action = draft_action(
        &h,
        kr_ipc::new_uuid(),
        "draft.discard",
        &kr_cbor::to_canonical_vec(&request).unwrap(),
    );
    action.admission = Admission::new(std::sync::Arc::new(BeforeCommit {
        actor: h.actor.clone(),
        other,
        params: AgentDraftAddAttachmentParams {
            draft_id: seen.draft_id,
            expected_revision: seen.revision,
            transfer_id: handle.transfer_id,
            contribution: contribution(&handle, InsertionMethod::ManualTerminalWorkflow),
        },
    }));
    let refused = h
        .service
        .draft_discard(&h.actor, &request, Some(&action))
        .expect_err("a stale or incomplete review cannot discard the draft");
    assert_eq!(refused.code(), ErrorCode::DraftConflict);
    let actual = h.service.draft(&h.actor, seen.draft_id).unwrap();
    assert_eq!(actual.attachments.len(), 2);
    assert_eq!(actual.attachments[1].handle.transfer_id, handle.transfer_id);
    assert!(
        h.service
            .retained_action(
                &h.actor,
                action.action_id,
                &action.method,
                action.payload_digest
            )
            .unwrap()
            .is_none()
    );
    for file in actual.attachments {
        h.service
            .read_grant(file.read_grant.as_ref().unwrap().grant_id)
            .expect("the grant survives");
    }
}

#[test]
fn the_review_names_only_the_target_revision_and_ordered_file_metadata() {
    use kr_protocol::transfer::DraftReadParams;
    let h = Harness::create();
    let a = manual_file(&h, &draft(&h), 1);
    let ab = manual_file(&h, &a, 2);
    let first = &ab.attachments[0].handle;
    let moved = h
        .service
        .draft_add_attachment(
            &h.actor,
            &AgentDraftAddAttachmentParams {
                draft_id: a.draft_id,
                expected_revision: ab.revision,
                transfer_id: first.transfer_id,
                contribution: contribution(first, InsertionMethod::ManualTerminalWorkflow),
            },
            None,
            None,
        )
        .unwrap()
        .draft;
    let before = h.service.staged_byte_len().unwrap();
    let params = DraftReadParams {
        draft_id: moved.draft_id,
    };
    let review = h
        .service
        .draft_read(&h.actor, &params)
        .expect("the owner reviews the files");
    assert_eq!(
        review.files[0].transfer_id,
        ab.attachments[1].handle.transfer_id
    );
    assert_eq!(review.files[1].transfer_id, first.transfer_id);
    let files = moved
        .attachments
        .iter()
        .map(|entry| {
            serde_json::json!({
                "transfer_id":entry.handle.transfer_id,
                "original_file_name":entry.handle.original_file_name,
                "byte_len":entry.handle.byte_len
            })
        })
        .collect::<Vec<_>>();
    assert_eq!(
        serde_json::to_value(&review).unwrap(),
        serde_json::json!({
            "draft_id":moved.draft_id,
            "environment_id":moved.environment_id,
            "session_id":moved.session_id,
            "application_instance_id":moved.application_instance_id,
            "state":moved.state,
            "revision":moved.revision,
            "files":files
        })
    );
    assert_eq!(h.service.draft_read(&h.actor, &params).unwrap(), review);
    assert_eq!(h.service.draft(&h.actor, moved.draft_id).unwrap(), moved);
    assert_eq!(h.service.staged_byte_len().unwrap(), before);
}

#[test]
fn a_foreign_draft_and_a_missing_one_give_the_same_review_refusal() {
    use kr_protocol::transfer::DraftReadParams;
    let h = Harness::create();
    let current = manual_file(&h, &draft(&h), 1);
    let params = DraftReadParams {
        draft_id: current.draft_id,
    };
    let other = kr_protocol::ids::ActorId::new("device:another").unwrap();
    let denied = h.service.draft_read(&other, &params).unwrap_err();
    let action = draft_action(&h, kr_ipc::new_uuid(), "draft.discard", b"private");
    let checked = reviewed_discard(&current);
    h.service
        .draft_discard(&h.actor, &checked, Some(&action))
        .unwrap();
    let gone = h.service.draft_read(&other, &params).unwrap_err();
    assert_eq!(denied.code(), ErrorCode::InvalidArgument);
    assert_eq!(denied.to_string(), gone.to_string());
    assert_eq!(
        h.service
            .draft_discard(&other, &checked, Some(&action))
            .unwrap_err()
            .to_string(),
        gone.to_string()
    );
    assert_eq!(
        h.service
            .draft_discard(&h.actor, &checked, Some(&action))
            .unwrap()
            .draft_id,
        params.draft_id
    );
}

#[test]
fn expired_uploads_stay_in_the_review_and_the_membership_check() {
    let h = Harness::create();
    let current = manual_file(&h, &draft(&h), 1);
    let id = current.attachments[0].handle.transfer_id;
    let params = kr_protocol::transfer::DraftReadParams {
        draft_id: current.draft_id,
    };
    let before = h.service.draft_read(&h.actor, &params).unwrap();
    h.clock
        .advance(kr_protocol::transfer::UNUSED_ATTACHMENT_LIFETIME.get() + 1);
    let sweep = h.service.sweep(&kr_transfer::RetainEverything).unwrap();
    assert_eq!(sweep.expired_attachments, 1);
    assert!(h.service.attachment_handle(&h.actor, id).is_err());
    let after = h.service.draft_read(&h.actor, &params).unwrap();
    assert_eq!(after, before);
    assert_eq!(after.files[0].transfer_id, id);
    let mut request = reviewed_discard(&current);
    request.expected_revision = None;
    request.expected_transfer_ids = Some(Vec::new());
    assert_eq!(
        h.service
            .draft_discard(&h.actor, &request, None)
            .unwrap_err()
            .code(),
        ErrorCode::DraftConflict
    );
    request.expected_transfer_ids = Some(vec![id]);
    h.service
        .draft_discard(&h.actor, &request, None)
        .expect("the expired binding was reviewed");
}

#[test]
fn a_draft_read_without_a_target_or_files_returns_an_empty_list() {
    let h = Harness::create();
    let created = a_sessionless_draft(&h, &h.actor, None).unwrap();
    let read = h
        .service
        .draft_read(
            &h.actor,
            &kr_protocol::transfer::DraftReadParams {
                draft_id: created.draft_id,
            },
        )
        .unwrap();
    assert_eq!(read.session_id, Nullable::null());
    assert_eq!(read.application_instance_id, Nullable::null());
    assert_eq!(read.revision, created.revision);
    assert!(read.files.is_empty());
}

fn rebind_request(
    draft: &kr_protocol::transfer::DraftRecord,
    handle: &AttachmentHandle,
    method: InsertionMethod,
) -> AgentDraftAddAttachmentParams {
    AgentDraftAddAttachmentParams {
        draft_id: draft.draft_id,
        expected_revision: draft.revision,
        transfer_id: handle.transfer_id,
        contribution: contribution(handle, method),
    }
}

#[test]
fn a_manual_rebind_revokes_only_the_superseded_grant_even_before_clear() {
    let h = Harness::create();
    let method = InsertionMethod::ManualTerminalWorkflow;
    let a = manual_file(&h, &draft(&h), 1);
    let both = manual_file(&h, &a, 2);
    let handle = &both.attachments[0].handle;
    let old = both.attachments[0].read_grant.as_ref().unwrap();
    let sibling = both.attachments[1].read_grant.as_ref().unwrap();
    let other = h
        .service
        .draft_add_attachment(
            &h.actor,
            &rebind_request(&draft(&h), handle, method),
            None,
            None,
        )
        .unwrap();
    let separate = other.attachment.read_grant.as_ref().unwrap();
    let resolve = |id| h.service.read_grant(id);
    assert_eq!(resolve(old.grant_id).unwrap(), *old);
    let changed = h
        .service
        .draft_add_attachment(&h.actor, &rebind_request(&both, handle, method), None, None)
        .unwrap();
    let new = changed.attachment.read_grant.as_ref().unwrap();
    assert_ne!(old.grant_id, new.grant_id);
    let before_clear = resolve(old.grant_id).err().map(|e| e.code());
    for grant in [new, sibling, separate] {
        assert_eq!(resolve(grant.grant_id).unwrap(), *grant);
    }
    h.service
        .draft_discard(&h.actor, &reviewed_discard(&changed.draft), None)
        .unwrap();
    let after_clear = resolve(old.grant_id).err().map(|e| e.code());
    for grant in [new, sibling] {
        assert_eq!(
            resolve(grant.grant_id).unwrap_err().code(),
            ErrorCode::PermissionDenied
        );
    }
    assert_eq!(resolve(separate.grant_id).unwrap(), *separate);
    assert_eq!(
        h.service
            .attachment_handle(&h.actor, handle.transfer_id)
            .unwrap(),
        *handle
    );
    assert_eq!(
        (before_clear, after_clear),
        (
            Some(ErrorCode::PermissionDenied),
            Some(ErrorCode::PermissionDenied)
        ),
        "superseded grant before and after Clear"
    );
}

#[test]
fn replacing_a_manual_binding_without_a_new_grant_revokes_the_old_one() {
    let h = Harness::create();
    let prior = manual_file(&h, &draft(&h), 1);
    let file = &prior.attachments[0];
    let old = file.read_grant.as_ref().unwrap();
    assert_eq!(h.service.read_grant(old.grant_id).unwrap(), *old);
    let changed = h
        .service
        .draft_add_attachment(
            &h.actor,
            &rebind_request(&prior, &file.handle, InsertionMethod::TypedSubmission),
            None,
            None,
        )
        .unwrap();
    assert!(changed.attachment.read_grant.as_ref().is_none());
    assert_eq!(
        h.service.read_grant(old.grant_id).err().map(|e| e.code()),
        Some(ErrorCode::PermissionDenied),
        "the typed binding superseded the manual grant"
    );
}

#[test]
fn a_failed_rebind_keeps_the_previous_grant_and_revision() {
    let h = Harness::create();
    let first = manual_file(&h, &draft(&h), 1);
    let file = &first.attachments[0];
    let grant = file.read_grant.as_ref().unwrap();
    let request = rebind_request(
        &first,
        &file.handle,
        InsertionMethod::ManualTerminalWorkflow,
    );
    let db =
        rusqlite::Connection::open(kr_transfer::StagingArea::store_path(&h.host.environment()))
            .unwrap();
    // Fail after the replacement row, before the new grant commits.
    db.execute_batch(
        "CREATE TRIGGER refuse_grant BEFORE INSERT ON grants
                      BEGIN SELECT RAISE(ABORT, 'reject replacement grant'); END;",
    )
    .unwrap();
    let failure = h
        .service
        .draft_add_attachment(&h.actor, &request, None, None)
        .unwrap_err();
    assert!(
        matches!(failure, kr_transfer::TransferError::StoreUnavailable { .. }),
        "{failure:?}"
    );
    assert_eq!(h.service.draft(&h.actor, first.draft_id).unwrap(), first);
    assert_eq!(h.service.read_grant(grant.grant_id).unwrap(), *grant);
    db.execute_batch("DROP TRIGGER refuse_grant").unwrap();
    let changed = manual_file(&h, &first, 2);
    let stale = h
        .service
        .draft_add_attachment(&h.actor, &request, None, None)
        .unwrap_err();
    assert_eq!(stale.code(), ErrorCode::DraftConflict);
    assert_eq!(h.service.draft(&h.actor, first.draft_id).unwrap(), changed);
    assert_eq!(h.service.read_grant(grant.grant_id).unwrap(), *grant);
}

mod review_order {
    use super::*;
    use kr_protocol::ids::ActorId;
    use kr_protocol::transfer::{DraftReadParams, DraftReadResult, DraftRecord};
    use kr_transfer::TransferService;

    fn two_files(h: &Harness) -> DraftRecord {
        let mut file = draft(h);
        for (name, size) in [("first.png", 65), ("second.png", 66)] {
            let handle = h.publish(&pattern(size), "image/png", name);
            file = h
                .service
                .draft_add_attachment(
                    &h.actor,
                    &rebind_request(&file, &handle, InsertionMethod::TypedSubmission),
                    None,
                    None,
                )
                .unwrap()
                .draft;
        }
        assert!(
            file.attachments
                .iter()
                .all(|item| !item.read_grant.is_present())
        );
        file
    }

    fn review(h: &Harness, seen: &DraftRecord) -> kr_transfer::Result<DraftReadResult> {
        h.service.draft_read(
            &h.actor,
            &DraftReadParams {
                draft_id: seen.draft_id,
            },
        )
    }

    fn check_list_and_text(
        h: &Harness,
        seen: &DraftRecord,
        names: [usize; 2],
        note: &str,
    ) -> DraftReadResult {
        let shown = review(h, seen).unwrap();
        let record = h.service.draft(&h.actor, seen.draft_id).unwrap();
        assert_eq!(record.text, note);
        assert_eq!(shown.draft_id, seen.draft_id);
        assert_eq!(shown.environment_id, seen.environment_id);
        assert_eq!(shown.session_id, seen.session_id);
        assert_eq!(shown.application_instance_id, seen.application_instance_id);
        assert_eq!(shown.revision, record.revision);
        assert_eq!(shown.state, record.state);
        assert_eq!(shown.files.len(), 2);
        assert_eq!(record.attachments.len(), 2);
        for ((file, item), index) in shown.files.iter().zip(&record.attachments).zip(names) {
            let expected = &seen.attachments[index].handle;
            assert_eq!(file.transfer_id, expected.transfer_id);
            assert_eq!(file.original_file_name, expected.original_file_name);
            assert_eq!(file.byte_len, expected.byte_len);
            assert_eq!(item.handle.transfer_id, expected.transfer_id);
            assert!(!item.read_grant.is_present());
        }
        shown
    }

    #[test]
    fn the_review_keeps_an_application_target_and_its_files_when_the_session_ends() {
        let h = Harness::create();
        let seen = two_files(&h);
        let session = seen.session_id.0.unwrap();
        assert_eq!(
            seen.application_instance_id.0,
            Some(support::an_application())
        );
        let prior = check_list_and_text(&h, &seen, [0, 1], &seen.text);
        assert_eq!(prior.state, DraftState::Open);
        h.service
            .end_session_insertions(&std::collections::BTreeSet::from([session]))
            .unwrap();
        let after = check_list_and_text(&h, &seen, [0, 1], &seen.text);
        assert_eq!(after.state, DraftState::Orphaned);
        assert!(after.revision > prior.revision);
        assert_eq!(after.files, prior.files);
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Change {
        Clear,
        Edit,
        Rebind,
        Prompt,
    }
    const EDIT: &str = "updated note";

    impl Change {
        fn apply(
            self,
            service: &TransferService,
            actor: &ActorId,
            draft: &DraftRecord,
            action: Option<&Action>,
        ) -> kr_transfer::Result<()> {
            match self {
                Self::Clear => {
                    service.draft_discard(actor, &reviewed_discard(draft), action)?;
                }
                Self::Edit => {
                    service.draft_update(
                        actor,
                        &DraftUpdateParams {
                            draft_id: draft.draft_id,
                            expected_revision: draft.revision,
                            text: EDIT.to_owned(),
                        },
                        action,
                    )?;
                }
                Self::Rebind => {
                    let first = &draft.attachments[0].handle;
                    service.draft_add_attachment(
                        actor,
                        &rebind_request(draft, first, InsertionMethod::TypedSubmission),
                        action,
                        None,
                    )?;
                }
                Self::Prompt => {
                    let admission = action.map_or_else(Admission::none, |a| a.admission.clone());
                    service.record_prompt(
                        actor,
                        draft.draft_id,
                        draft.revision,
                        draft.session_id.0.unwrap(),
                        support::an_application(),
                        support::a_binding(),
                        2,
                        &admission,
                    )?;
                }
            }
            Ok(())
        }
    }

    // Both services check the same draft. Commit the competing change on the other
    // connection after the outer call's first read and before its write transaction.
    struct First {
        service: TransferService,
        actor: ActorId,
        seen: DraftRecord,
        change: Change,
    }

    impl kr_transfer::service::AdmissionHook for First {
        fn ask(&self) -> Result<(), kr_protocol::error::ProtocolError> {
            Ok(())
        }
        fn run(&self, commit: &mut dyn FnMut()) -> Result<(), kr_protocol::error::ProtocolError> {
            self.change
                .apply(&self.service, &self.actor, &self.seen, None)
                .expect("the first change commits");
            commit();
            Ok(())
        }
    }

    fn race(first: Change, second: Change) {
        let h = Harness::create();
        let seen = two_files(&h);
        let original = check_list_and_text(&h, &seen, [0, 1], &seen.text);
        let other = TransferService::with_clock(&h.host.environment(), h.clock.clone()).unwrap();
        let method = match second {
            Change::Clear => "draft.discard",
            Change::Edit => "draft.update",
            Change::Rebind => "agent.draft.add_attachment",
            Change::Prompt => "agent.prompt.submit",
        };
        let payload = match second {
            Change::Clear => kr_cbor::to_canonical_vec(&reviewed_discard(&seen)),
            Change::Edit => kr_cbor::to_canonical_vec(&DraftUpdateParams {
                draft_id: seen.draft_id,
                expected_revision: seen.revision,
                text: EDIT.to_owned(),
            }),
            Change::Rebind => kr_cbor::to_canonical_vec(&rebind_request(
                &seen,
                &seen.attachments[0].handle,
                InsertionMethod::TypedSubmission,
            )),
            // A prompt uses just the admission hook. Its worker keeps the receipt.
            Change::Prompt => kr_cbor::to_canonical_vec(&seen.draft_id),
        }
        .unwrap();
        let mut action = draft_action(&h, kr_ipc::new_uuid(), method, &payload);
        action.admission = Admission::new(std::sync::Arc::new(First {
            service: other,
            actor: h.actor.clone(),
            seen: seen.clone(),
            change: first,
        }));
        let error = second
            .apply(&h.service, &h.actor, &seen, Some(&action))
            .expect_err("the second write must fail");
        let code = if second == Change::Prompt {
            ErrorCode::InvalidArgument
        } else {
            ErrorCode::DraftConflict
        };
        assert_eq!(error.code(), code, "{first:?} before {second:?}: {error:?}");
        assert!(
            h.service
                .retained_action(
                    &h.actor,
                    action.action_id,
                    &action.method,
                    action.payload_digest
                )
                .unwrap()
                .is_none()
        );
        let journal = kr_transfer::Store::open(
            kr_transfer::StagingArea::store_path(&h.host.environment()),
            h.environment_id(),
        )
        .unwrap();
        let destination = if first == Change::Prompt {
            seen.session_id.0
        } else {
            None
        };
        assert_eq!(journal.draft_sent_to(seen.draft_id).unwrap(), destination);
        for item in &seen.attachments {
            assert_eq!(
                h.service
                    .attachment_handle(&h.actor, item.handle.transfer_id)
                    .unwrap()
                    .transfer_id,
                item.handle.transfer_id
            );
        }
        if first == Change::Clear {
            assert_eq!(
                review(&h, &seen).unwrap_err().code(),
                ErrorCode::InvalidArgument
            );
            assert_eq!(
                h.service.draft(&h.actor, seen.draft_id).unwrap_err().code(),
                ErrorCode::InvalidArgument
            );
        } else {
            let note = if first == Change::Edit {
                EDIT
            } else {
                seen.text.as_str()
            };
            let order = if first == Change::Rebind {
                [1, 0]
            } else {
                [0, 1]
            };
            let current = check_list_and_text(&h, &seen, order, note);
            if first == Change::Prompt {
                assert_eq!(current, original);
                assert_eq!(
                    Change::Clear
                        .apply(&h.service, &h.actor, &seen, None)
                        .unwrap_err()
                        .code(),
                    ErrorCode::DraftConflict
                );
            } else {
                assert_eq!(current.revision.get(), original.revision.get() + 1);
            }
        }
    }

    #[test]
    fn edit_before_clear() {
        race(Change::Edit, Change::Clear);
    }
    #[test]
    fn clear_before_edit() {
        race(Change::Clear, Change::Edit);
    }
    #[test]
    fn rebind_before_clear() {
        race(Change::Rebind, Change::Clear);
    }
    #[test]
    fn clear_before_rebind() {
        race(Change::Clear, Change::Rebind);
    }
    #[test]
    fn prompt_before_clear() {
        race(Change::Prompt, Change::Clear);
    }
    #[test]
    fn clear_before_prompt() {
        race(Change::Clear, Change::Prompt);
    }
}
