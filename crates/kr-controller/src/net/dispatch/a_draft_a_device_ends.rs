//! What the door does with `draft.discard`, the write by which a paired device ends a draft of its
//! own.
//!
//! The transfer service performs it under the device's own principal, so a device ends its own
//! drafts and no one else's, and the refusal for another principal's draft is the one for a draft
//! that is not there. An ended draft frees its place against the bound at once. The action is an
//! ordinary one: the same action asked again, on this connection or another, is answered from the
//! record, and a copy that reaches the service after the first has ended the draft is told as the
//! copy it is.

use kr_protocol::envelope::{ControlFrame, MutationRequest, ParamsValue};
use kr_protocol::error::ErrorCode;
use kr_protocol::ids::{ActorId, DraftId, SessionId};
use kr_protocol::method::Method;
use kr_protocol::scalars::{Nullable, U64, Uuid};
use kr_protocol::transfer::{
    AgentDraftAddAttachmentParams, AgentDraftAddAttachmentResult, AttachmentContribution,
    DraftCreateResult, DraftDiscardParams, DraftDiscardResult, DraftUpdateParams,
    DraftUpdateResult, InsertionMethod,
};

use super::a_copy_from_a_services_record::{EVERY_RIGHT, mutation_of, two_copies};
use super::a_draft_a_device_writes::{
    a_draft_for, create_params, manual_contribution, result_of, the_owner,
    two_copies_stopped_in_the_service, write_naming,
};
use super::write_boundary::paired_connection;
use crate::service::a_close_a_worker_never_answers as fake;
use crate::transfer::DEVICE_OPEN_DRAFTS;

/// A `draft.discard` of `draft_id` on `connection`, for a draft that names no session.
fn discard(
    world: &fake::Silent,
    connection: &super::RemoteConnection,
    request_id: u64,
    draft_id: DraftId,
) -> MutationRequest {
    discard_naming(world, connection, request_id, draft_id, None)
}

/// A `draft.discard` of `draft_id` on `connection`, naming `session`: a draft written for a session
/// is written only by a request that names it.
fn discard_naming(
    world: &fake::Silent,
    connection: &super::RemoteConnection,
    request_id: u64,
    draft_id: DraftId,
    session: Option<SessionId>,
) -> MutationRequest {
    write_naming(
        world,
        connection,
        Method::DraftDiscard,
        request_id,
        &DraftDiscardParams {
            draft_id,
            expected_transfer_ids: Some(vec![]),
            expected_revision: None,
        },
        session,
    )
}

/// The refusal in `answer`, with `draft_id` taken out of its words so that two compare byte for
/// byte.
fn refusal_without(answer: &ControlFrame, draft_id: DraftId) -> (ErrorCode, String) {
    let refusal = super::tests::error_of(answer);
    (
        refusal.code,
        refusal.message.replace(&draft_id.to_string(), "<draft>"),
    )
}

/// KR-REQ-23.41: a device ends a draft of its own, and only that. Another device's draft, the local
/// owner's draft and a draft that never existed are refused in the same words, `INVALID_ARGUMENT`,
/// so the refusal shows nothing of what exists, and the drafts they name stand. The control is the
/// device's own draft, which is ended and answered with its identifier.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_ends_a_draft_of_its_own_and_is_told_alike_of_every_draft_that_is_not() {
    let world = fake::fake_worker(None).await;
    let controller = &world.controller;
    let service = controller.transfer().service();
    let (connection, _) = paired_connection(controller, 51, EVERY_RIGHT);
    let device = connection.device.principal();
    let (other, _) = paired_connection(controller, 52, EVERY_RIGHT);
    let other_device = other.device.principal();
    let owner = the_owner();
    let theirs = a_draft_for(&world, &other_device, None);
    let owners = a_draft_for(&world, &owner, None);
    let own = a_draft_for(&world, &device, None);
    let never = DraftId::new(Uuid::from_bytes([0x66; 16]));

    let mut told = Vec::new();
    for (request_id, draft_id) in [(1, theirs.draft_id), (2, owners.draft_id), (3, never)] {
        let answer = connection
            .mutate(&discard(&world, &connection, request_id, draft_id))
            .await;
        told.push(refusal_without(&answer, draft_id));
    }
    assert_eq!(told[0].0, ErrorCode::InvalidArgument, "{told:?}");
    assert!(
        told.iter().all(|one| *one == told[0]),
        "the refusal is one for every draft that is not the device's: {told:?}"
    );
    service
        .draft(&other_device, theirs.draft_id)
        .expect("the other device's draft stands");
    service
        .draft(&owner, owners.draft_id)
        .expect("the owner's draft stands");

    let ended: DraftDiscardResult = result_of(
        &connection
            .mutate(&discard(&world, &connection, 4, own.draft_id))
            .await,
    );
    assert_eq!(ended.draft_id, own.draft_id);
    assert!(
        service.draft(&device, own.draft_id).is_err(),
        "the device's own draft is gone"
    );
    world.serving.abort();
}

/// KR-REQ-23.41: an ended draft frees its place at once. A device at the bound is refused a create
/// that names the bound and `draft.discard`; it ends one draft and the next create is served, with
/// no session's end between; and it is at the bound again after. Another device's create is
/// served throughout.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_ended_draft_frees_its_place_at_once() {
    let world = fake::fake_worker(None).await;
    let controller = &world.controller;
    let (connection, _) = paired_connection(controller, 53, EVERY_RIGHT);
    let device = connection.device.principal();
    for _ in 1..DEVICE_OPEN_DRAFTS {
        a_draft_for(&world, &device, None);
    }
    let session = world.session_id;
    let create = |request_id: u64| {
        write_naming(
            &world,
            &connection,
            Method::DraftCreate,
            request_id,
            &create_params(&world, Some(session), None, "one more"),
            Some(session),
        )
    };

    let last: DraftCreateResult = result_of(&connection.mutate(&create(1)).await);
    let refused = connection.mutate(&create(2)).await;
    let refusal = super::tests::error_of(&refused);
    assert_eq!(refusal.code, ErrorCode::QuotaExceeded, "{refusal:?}");
    assert!(
        refusal.message.contains("draft.discard"),
        "the words name how a place is freed: {refusal:?}"
    );

    let (another, _) = paired_connection(controller, 54, EVERY_RIGHT);
    let _: DraftCreateResult = result_of(
        &another
            .mutate(&write_naming(
                &world,
                &another,
                Method::DraftCreate,
                1,
                &create_params(&world, Some(session), None, "the other device's"),
                Some(session),
            ))
            .await,
    );

    let _: DraftDiscardResult = result_of(
        &connection
            .mutate(&discard_naming(
                &world,
                &connection,
                3,
                last.draft.draft_id,
                Some(session),
            ))
            .await,
    );
    let _: DraftCreateResult = result_of(&connection.mutate(&create(4)).await);
    assert_eq!(
        super::tests::error_of(&connection.mutate(&create(5)).await).code,
        ErrorCode::QuotaExceeded,
        "the freed place is taken"
    );
    world.serving.abort();
}

/// A device's draft for the session of `world`, with one upload of its own bound to it.
fn a_draft_with_a_file(
    world: &fake::Silent,
    device: &ActorId,
) -> (
    kr_protocol::transfer::DraftRecord,
    kr_protocol::ids::TransferId,
) {
    let session = world.session_id;
    let service = world.controller.transfer().service();
    let draft = a_draft_for(world, device, Some(session));
    let handle = super::tests::a_published_attachment_for(
        &world.controller,
        world.environment_id,
        device,
        "taken.bin",
        Some(session),
    );
    service
        .draft_add_attachment(
            device,
            &AgentDraftAddAttachmentParams {
                draft_id: draft.draft_id,
                expected_revision: draft.revision,
                transfer_id: handle.transfer_id,
                contribution: AttachmentContribution {
                    operation_id: "attach".to_owned(),
                    accepted_media_types: vec![handle.declared_media_type.clone()],
                    max_byte_len: U64::new(1024),
                    max_count: U64::new(4),
                    insertion_method: InsertionMethod::TypedSubmission,
                    external_destination: Nullable::null(),
                    model_media_capability: false,
                },
            },
            None,
            None,
        )
        .expect("binds the file");
    (draft, handle.transfer_id)
}

/// The agent of `session` takes the file bound to a draft, as a worker reports it.
fn the_agent_takes(
    world: &fake::Silent,
    device: &ActorId,
    draft_id: DraftId,
    transfer_id: kr_protocol::ids::TransferId,
) {
    use kr_protocol::broker::ActionProvenance;
    use kr_protocol::insertion::{InsertionBegin, InsertionReport, ReportedOutcome};

    let session: SessionId = world.session_id;
    let service = world.controller.transfer().service();
    let action_id = kr_protocol::ids::ActionId::new(kr_ipc::new_uuid());
    let facts = service
        .insertion_facts(device, session, draft_id)
        .expect("reads the draft's facts");
    let attempt = facts
        .bindings
        .iter()
        .find(|binding| binding.transfer_id == transfer_id)
        .expect("the file is bound")
        .attempt;
    let clock = kr_ipc::clock::ManualSharedClock::new();
    clock.advance(std::time::Duration::from_millis(1_000));
    service
        .insertion_begin(
            device,
            session,
            &InsertionBegin {
                action_id,
                draft_id,
                transfer_id,
                attempt,
                max_count: U64::new(4),
                deadline_boot_ms: U64::new(61_000),
                at_submission: false,
            },
            &clock,
        )
        .expect("claims the binding for an offer");
    service
        .record_insertion_outcome(
            device,
            session,
            &InsertionReport {
                action_id,
                draft_id,
                transfer_id,
                attempt,
                outcome: ReportedOutcome::AcceptedByAgent {
                    provenance: ActionProvenance::UpstreamTypedRpc,
                    evidence: "upstream part msg_01H".to_owned(),
                },
            },
        )
        .expect("records the acceptance");
}

/// KR-REQ-23.41: a draft whose files the agent took stops counting against the bound. A device
/// holding the bound is refused a create; the agent takes the files of one of its drafts; the next
/// create is served, and the device is at the bound again after.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_create_is_served_once_the_agent_has_taken_the_files_of_a_draft() {
    let world = fake::fake_worker(None).await;
    let controller = &world.controller;
    let (connection, _) = paired_connection(controller, 55, EVERY_RIGHT);
    let device = connection.device.principal();
    let (draft, transfer_id) = a_draft_with_a_file(&world, &device);
    for _ in 1..DEVICE_OPEN_DRAFTS {
        a_draft_for(&world, &device, None);
    }
    let session = world.session_id;
    let create = |request_id: u64| {
        write_naming(
            &world,
            &connection,
            Method::DraftCreate,
            request_id,
            &create_params(&world, Some(session), None, "one more"),
            Some(session),
        )
    };
    assert_eq!(
        super::tests::error_of(&connection.mutate(&create(1)).await).code,
        ErrorCode::QuotaExceeded,
        "the device holds the bound"
    );

    the_agent_takes(&world, &device, draft.draft_id, transfer_id);
    let _: DraftCreateResult = result_of(&connection.mutate(&create(2)).await);
    assert_eq!(
        super::tests::error_of(&connection.mutate(&create(3)).await).code,
        ErrorCode::QuotaExceeded,
        "the place is taken, and the bound holds"
    );
    controller
        .transfer()
        .service()
        .draft(&device, draft.draft_id)
        .expect("the draft whose files were taken is still there");
    world.serving.abort();
}

/// A `agent.draft.add_attachment` of `handle` to `draft_id`, at the revision the draft of `actor` has
/// now, for the session of `world`.
fn a_binding(
    world: &fake::Silent,
    connection: &super::RemoteConnection,
    request_id: u64,
    actor: &ActorId,
    draft_id: DraftId,
    handle: &kr_protocol::transfer::AttachmentHandle,
) -> MutationRequest {
    let revision = world
        .controller
        .transfer()
        .service()
        .draft(actor, draft_id)
        .expect("the draft")
        .revision;
    write_naming(
        world,
        connection,
        Method::AgentDraftAddAttachment,
        request_id,
        &AgentDraftAddAttachmentParams {
            draft_id,
            expected_revision: revision,
            transfer_id: handle.transfer_id,
            contribution: manual_contribution(handle),
        },
        Some(world.session_id),
    )
}

/// KR-REQ-23.41: a file bound to a draft whose files the agent took makes the draft count again, so
/// the binding is asked the bound as a create is. A device holding the bound is refused the binding
/// with the quota code in words that name `draft.discard`, and nothing is bound; it ends one draft
/// and the same binding is served. Another device's binding to a draft of its own is served
/// throughout.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_binding_that_makes_a_spent_draft_count_again_is_asked_the_bound() {
    let world = fake::fake_worker(None).await;
    let controller = &world.controller;
    let service = controller.transfer().service();
    let session = world.session_id;
    let (connection, _) = paired_connection(controller, 56, EVERY_RIGHT);
    let device = connection.device.principal();
    let (spent, transfer_id) = a_draft_with_a_file(&world, &device);
    the_agent_takes(&world, &device, spent.draft_id, transfer_id);
    let counting = (0..DEVICE_OPEN_DRAFTS)
        .map(|_| a_draft_for(&world, &device, None))
        .collect::<Vec<_>>();
    assert_eq!(
        service.open_drafts(&device).expect("counts"),
        DEVICE_OPEN_DRAFTS,
        "the device holds its bound"
    );

    let second = super::tests::a_published_attachment_for(
        controller,
        world.environment_id,
        &device,
        "second.bin",
        Some(session),
    );
    let bind = |connection: &super::RemoteConnection,
                request_id: u64,
                draft_id: DraftId,
                actor: &ActorId,
                handle: &kr_protocol::transfer::AttachmentHandle| {
        a_binding(&world, connection, request_id, actor, draft_id, handle)
    };
    let attachments = |actor: &ActorId, draft_id: DraftId| {
        service
            .draft(actor, draft_id)
            .expect("the draft")
            .attachments
            .len()
    };

    let refused = connection
        .mutate(&bind(&connection, 1, spent.draft_id, &device, &second))
        .await;
    let refusal = super::tests::error_of(&refused);
    assert_eq!(refusal.code, ErrorCode::QuotaExceeded, "{refusal:?}");
    assert!(
        refusal.message.contains("draft.discard"),
        "the words name how a place is freed: {refusal:?}"
    );
    assert_eq!(attachments(&device, spent.draft_id), 1, "nothing was bound");

    let (another, _) = paired_connection(controller, 57, EVERY_RIGHT);
    let another_actor = another.device.principal();
    let (theirs, their_transfer) = a_draft_with_a_file(&world, &another_actor);
    the_agent_takes(&world, &another_actor, theirs.draft_id, their_transfer);
    let their_second = super::tests::a_published_attachment_for(
        controller,
        world.environment_id,
        &another_actor,
        "second.bin",
        Some(session),
    );
    let _: AgentDraftAddAttachmentResult = result_of(
        &another
            .mutate(&bind(
                &another,
                1,
                theirs.draft_id,
                &another_actor,
                &their_second,
            ))
            .await,
    );

    let _: DraftDiscardResult = result_of(
        &connection
            .mutate(&discard(&world, &connection, 2, counting[0].draft_id))
            .await,
    );
    let _: AgentDraftAddAttachmentResult = result_of(
        &connection
            .mutate(&bind(&connection, 3, spent.draft_id, &device, &second))
            .await,
    );
    assert_eq!(attachments(&device, spent.draft_id), 2);
    assert_eq!(
        service.open_drafts(&device).expect("counts"),
        DEVICE_OPEN_DRAFTS,
        "the draft counts again, and the device is at its bound"
    );
    world.serving.abort();
}

/// KR-REQ-23.41: a binding is counted against what the registry holds, as a create is. A device
/// holds its bound, and one of its counting drafts targets a session that the registry will hold
/// closed, the write that ends that draft not having been made. A binding that would bring a spent
/// draft back is refused while the registry holds no closure. Once it holds the closure, the next
/// binding settles it before it counts and is served, with no create between.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_binding_at_the_bound_settles_the_closures_the_registry_holds_before_it_counts() {
    use crate::service::a_read_that_meets_a_worker_on_its_way_out::closure_of;

    let world = fake::fake_worker(None).await;
    let controller = &world.controller;
    let service = controller.transfer().service();
    let (connection, _) = paired_connection(controller, 61, EVERY_RIGHT);
    let device = connection.device.principal();
    let (spent, transfer_id) = a_draft_with_a_file(&world, &device);
    the_agent_takes(&world, &device, spent.draft_id, transfer_id);
    let elsewhere = SessionId::new(kr_ipc::new_uuid());
    a_draft_for(&world, &device, Some(elsewhere));
    for _ in 1..DEVICE_OPEN_DRAFTS {
        a_draft_for(&world, &device, None);
    }
    assert_eq!(
        service.open_drafts(&device).expect("counts"),
        DEVICE_OPEN_DRAFTS,
        "the device holds its bound"
    );
    let second = super::tests::a_published_attachment_for(
        controller,
        world.environment_id,
        &device,
        "second.bin",
        Some(world.session_id),
    );

    let refused = connection
        .mutate(&a_binding(
            &world,
            &connection,
            1,
            &device,
            spent.draft_id,
            &second,
        ))
        .await;
    assert_eq!(
        super::tests::error_of(&refused).code,
        ErrorCode::QuotaExceeded,
        "no closure is recorded: the bound holds"
    );
    assert_eq!(
        controller.transfer().second_tries(),
        1,
        "the refusal was given after one second try and no more"
    );

    controller
        .registry
        .lock()
        .await
        .record_closure(&closure_of(elsewhere))
        .expect("the registry records the closure");
    let _: AgentDraftAddAttachmentResult = result_of(
        &connection
            .mutate(&a_binding(
                &world,
                &connection,
                2,
                &device,
                spent.draft_id,
                &second,
            ))
            .await,
    );
    assert_eq!(
        service
            .draft(&device, spent.draft_id)
            .expect("the draft")
            .attachments
            .len(),
        2,
        "the binding was made"
    );
    assert_eq!(
        service.open_drafts(&device).expect("counts"),
        DEVICE_OPEN_DRAFTS,
        "the draft of the closed session stopped counting and the spent draft took its place"
    );
    world.serving.abort();
}

/// How long a case waits for a call to reach the place it is stopped at.
const WAIT_BOUND: std::time::Duration = std::time::Duration::from_secs(30);

/// Waits until the call stopped at the pause `arrived` belongs to has reached it, and fails the case
/// if `answered` ends first.
async fn until_it_stops<T: std::fmt::Debug>(
    arrived: std::sync::mpsc::Receiver<()>,
    answered: &mut (impl std::future::Future<Output = T> + Unpin),
) {
    let waiting = tokio::task::spawn_blocking(move || arrived.recv_timeout(WAIT_BOUND));
    tokio::pin!(waiting);
    tokio::select! {
        arrived = &mut waiting => {
            arrived
                .expect("the waiting thread finishes")
                .expect("the call reaches the service");
        }
        early = &mut *answered => panic!("the call was answered before the service: {early:?}"),
    }
}

/// KR-REQ-23.41: a binding's refusal at the bound is kept as the action's outcome, so, as for a
/// create, it is not given on a count that a draft for a closed session, inserted after the door
/// settled, filled. A device holds the bound less one and a spent draft. A create for a session that
/// is still live, on one connection, and a binding to the spent draft, on another, each pass the
/// door's settle and stop before the service, when the create's draft is not yet in the store. The
/// session closes in the registry. The create inserts its draft, which fills the last place, and the
/// binding is then counted against it: it is tried again after the closed sessions are settled once
/// more, and is served.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_binding_is_tried_again_after_a_second_settle_before_a_refusal_at_the_bound_is_kept() {
    use crate::service::a_read_that_meets_a_worker_on_its_way_out::closure_of;

    let world = fake::fake_worker(None).await;
    let controller = &world.controller;
    controller.transfer().until_a_sweep_has_ended().await;
    let service = controller.transfer().service();
    let (creating, _) = paired_connection(controller, 63, EVERY_RIGHT);
    let binding_connection = super::RemoteConnection::for_test(controller, creating.device.clone());
    let device = creating.device.principal();
    let (spent, transfer_id) = a_draft_with_a_file(&world, &device);
    the_agent_takes(&world, &device, spent.draft_id, transfer_id);
    for _ in 1..DEVICE_OPEN_DRAFTS {
        a_draft_for(&world, &device, None);
    }
    assert_eq!(
        service.open_drafts(&device).expect("counts"),
        DEVICE_OPEN_DRAFTS - 1,
        "the device holds one place fewer than its bound"
    );
    let second = super::tests::a_published_attachment_for(
        controller,
        world.environment_id,
        &device,
        "second.bin",
        Some(world.session_id),
    );
    let closing = SessionId::new(kr_ipc::new_uuid());

    let (create_arrived, create_release) = controller.transfer().pause_after_the_outer_check();
    let create = creating.answer_now(ControlFrame::Mutation(Box::new(write_naming(
        &world,
        &creating,
        Method::DraftCreate,
        1,
        &create_params(&world, Some(closing), None, "for a session about to close"),
        Some(closing),
    ))));
    tokio::pin!(create);
    until_it_stops(create_arrived, &mut create).await;

    let (binding_arrived, binding_release) = controller.transfer().pause_after_the_outer_check();
    let binding = binding_connection.answer_now(ControlFrame::Mutation(Box::new(a_binding(
        &world,
        &binding_connection,
        2,
        &device,
        spent.draft_id,
        &second,
    ))));
    tokio::pin!(binding);
    until_it_stops(binding_arrived, &mut binding).await;

    controller
        .registry
        .lock()
        .await
        .record_closure(&closure_of(closing))
        .expect("the registry records the closure");
    create_release.send(()).expect("the create goes on");
    let _: DraftCreateResult = result_of(create.await.expect("the create is answered").frame());
    assert_eq!(
        service.open_drafts(&device).expect("counts"),
        DEVICE_OPEN_DRAFTS,
        "the create's draft fills the last place: the service was not told of the closure"
    );

    binding_release.send(()).expect("the binding goes on");
    let _: AgentDraftAddAttachmentResult =
        result_of(binding.await.expect("the binding is answered").frame());
    assert_eq!(
        controller.transfer().second_tries(),
        1,
        "the binding was served by its second try"
    );
    assert_eq!(
        service.open_drafts(&device).expect("counts"),
        DEVICE_OPEN_DRAFTS,
        "the closed session's draft stopped counting and the spent draft took its place"
    );
    world.serving.abort();
}

/// KR-REQ-23.41 and KR-REQ-09.09: an exact repeat of a discard that another copy performed while this
/// one was on its way to the service is told as the copy it is. The draft the first copy ended is
/// gone when the second reaches the service, and the service answers it from the record; the door
/// does not refuse it as a draft it does not know, which would tell a device that ended its draft
/// that it never had one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_copy_of_a_discard_that_reaches_the_service_after_the_draft_is_gone_is_answered_from_the_record()
 {
    let world = fake::fake_worker(None).await;
    let controller = &world.controller;
    let (connection, _) = paired_connection(controller, 56, EVERY_RIGHT);
    let device = connection.device.principal();
    let own = a_draft_for(&world, &device, None);
    let mutation = discard(&world, &connection, 91, own.draft_id);

    let (copied, fresh) = two_copies(controller, &connection, &mutation).await;
    for answered in [&copied, &fresh] {
        let ended: DraftDiscardResult = result_of(answered.frame());
        assert_eq!(ended.draft_id, own.draft_id);
    }
    assert!(
        copied
            .asked
            .as_ref()
            .is_some_and(super::decision::Asked::is_kept),
        "the copy that read the record is held as a kept answer"
    );
    assert!(
        fresh.asked.as_ref().is_some_and(|asked| !asked.is_kept()),
        "the copy that performed is a fresh answer"
    );
    world.serving.abort();
}

/// KR-REQ-23.41 and KR-REQ-09.09
/// The first claimant acts. A copy must wait for a recorded answer to learn the result.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_discard_copied_inside_the_service_is_answered_from_the_record_and_told_as_a_copy() {
    let world = fake::fake_worker(None).await;
    let controller = &world.controller;
    let (connection, _) = paired_connection(controller, 59, EVERY_RIGHT);
    let device = connection.device.principal();
    let own = a_draft_for(&world, &device, None);
    let mutation = discard(&world, &connection, 92, own.draft_id);

    let (fresh, pending) =
        two_copies_stopped_in_the_service(controller, &connection, &mutation).await;
    assert_eq!(
        super::tests::error_of(pending.frame()).code,
        ErrorCode::OutcomeUnknown
    );
    let copied = connection
        .answer_now(ControlFrame::Mutation(Box::new(mutation.clone())))
        .await
        .expect("the later copy is answered");
    for answered in [&copied, &fresh] {
        let ended: DraftDiscardResult = result_of(answered.frame());
        assert_eq!(ended.draft_id, own.draft_id);
    }
    assert!(
        copied
            .asked
            .as_ref()
            .is_some_and(super::decision::Asked::is_kept),
        "the copy that read the record is held as a kept answer"
    );
    assert!(
        fresh.asked.as_ref().is_some_and(|asked| !asked.is_kept()),
        "the copy that performed is a fresh answer"
    );
    world.serving.abort();
}

/// Serves `action` twice, the first copy stopped before its effect, and between the two copies' ends
/// serves `then`: the second copy performs the action, `then` follows it, and the first copy goes on
/// to meet what both did to the draft. Returns the first copy's answer and the second's.
async fn a_copy_that_meets_a_draft_ended_meanwhile(
    controller: &std::sync::Arc<crate::service::Controller>,
    connection: &super::RemoteConnection,
    action: &MutationRequest,
    then: &MutationRequest,
) -> (super::Answered, super::Answered) {
    let (arrived, go) = controller.before_the_effect.arm();
    let first = connection.answer_now(ControlFrame::Mutation(Box::new(action.clone())));
    tokio::pin!(first);
    tokio::select! {
        arrived = tokio::time::timeout(std::time::Duration::from_secs(30), arrived) => {
            arrived
                .expect("the first copy reaches the place it is stopped at")
                .expect("the pause is armed");
        }
        early = &mut first => panic!("the first copy was answered before its effect: {early:?}"),
    }
    let performed = connection
        .answer_now(ControlFrame::Mutation(Box::new(action.clone())))
        .await
        .expect("the second copy is answered");
    let ended = connection
        .answer_now(ControlFrame::Mutation(Box::new(then.clone())))
        .await
        .expect("the discard is answered");
    let _: DraftDiscardResult = result_of(ended.frame());
    go.send(()).expect("the first copy goes on");
    (first.await.expect("the first copy is answered"), performed)
}

/// KR-REQ-23.41 and KR-REQ-09.09: a copy of an update, or of a binding, whose draft another copy
/// changed and a discard then ended while it was on its way is answered from the record the other
/// copy made, as a copy: the door does not refuse it as a draft it does not know. The control is a
/// new update of the same gone draft, which is refused as unknown and does nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_copy_of_an_update_or_a_binding_whose_draft_was_ended_meanwhile_is_answered_from_the_record()
 {
    let world = fake::fake_worker(None).await;
    let controller = &world.controller;
    let session = world.session_id;
    let (connection, _) = paired_connection(controller, 60, EVERY_RIGHT);
    let device = connection.device.principal();

    let updated = a_draft_for(&world, &device, None);
    let update = write_naming(
        &world,
        &connection,
        Method::DraftUpdate,
        93,
        &DraftUpdateParams {
            draft_id: updated.draft_id,
            expected_revision: updated.revision,
            text: "the second words".to_owned(),
        },
        None,
    );
    // The second copy performs the update; the discard that follows ends the draft before the first
    // copy, stopped at the door, goes on.
    let (copied, performed) = a_copy_that_meets_a_draft_ended_meanwhile(
        controller,
        &connection,
        &update,
        &discard(&world, &connection, 94, updated.draft_id),
    )
    .await;
    let _: DraftUpdateResult = result_of(performed.frame());
    let _: DraftUpdateResult = result_of(copied.frame());
    assert!(
        copied
            .asked
            .as_ref()
            .is_some_and(super::decision::Asked::is_kept),
        "the update the draft's end followed is told as the copy it is"
    );
    let stale = connection
        .mutate(&write_naming(
            &world,
            &connection,
            Method::DraftUpdate,
            95,
            &DraftUpdateParams {
                draft_id: updated.draft_id,
                expected_revision: updated.revision,
                text: "a new action".to_owned(),
            },
            None,
        ))
        .await;
    assert_eq!(
        super::tests::error_of(&stale).code,
        ErrorCode::InvalidArgument,
        "a new action for the gone draft is refused as unknown"
    );

    let bound = a_draft_for(&world, &device, Some(session));
    let handle = super::tests::a_published_attachment_for(
        controller,
        world.environment_id,
        &device,
        "meanwhile.bin",
        Some(session),
    );
    let bind = write_naming(
        &world,
        &connection,
        Method::AgentDraftAddAttachment,
        96,
        &AgentDraftAddAttachmentParams {
            draft_id: bound.draft_id,
            expected_revision: bound.revision,
            transfer_id: handle.transfer_id,
            contribution: manual_contribution(&handle),
        },
        Some(session),
    );
    let (copied, performed) = a_copy_that_meets_a_draft_ended_meanwhile(
        controller,
        &connection,
        &bind,
        &write_naming(
            &world,
            &connection,
            Method::DraftDiscard,
            97,
            &DraftDiscardParams {
                draft_id: bound.draft_id,
                expected_transfer_ids: Some(vec![handle.transfer_id]),
                expected_revision: None,
            },
            Some(session),
        ),
    )
    .await;
    let _: AgentDraftAddAttachmentResult = result_of(performed.frame());
    let _: AgentDraftAddAttachmentResult = result_of(copied.frame());
    assert!(
        copied
            .asked
            .as_ref()
            .is_some_and(super::decision::Asked::is_kept),
        "the binding the draft's end followed is told as the copy it is"
    );
    world.serving.abort();
}

/// KR-REQ-09.09: a first discard is withheld while this host owes a fence it could not raise, as
/// every write is: it is refused at the ask and the draft stands. The control is the same discard
/// once the fence is gone, which ends it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_first_discard_is_refused_while_a_fence_is_owed_and_the_draft_stands() {
    let world = fake::fake_worker(None).await;
    let controller = &world.controller;
    let service = controller.transfer().service();
    let (connection, _) = paired_connection(controller, 57, EVERY_RIGHT);
    let device = connection.device.principal();
    let own = a_draft_for(&world, &device, None);

    controller.hold_fence(true);
    let refused = connection
        .mutate(&discard(&world, &connection, 1, own.draft_id))
        .await;
    controller.hold_fence(false);
    assert_eq!(
        super::tests::error_of(&refused).code,
        ErrorCode::PermissionDenied,
        "{refused:?}"
    );
    service
        .draft(&device, own.draft_id)
        .expect("the draft stands");
    let _: DraftDiscardResult = result_of(
        &connection
            .mutate(&discard(&world, &connection, 2, own.draft_id))
            .await,
    );
}

/// KR-REQ-09.09 and 26.16: the record of a performed discard is not given back to a repeat while
/// this host owes a fence it could not raise: the record is withheld and the repeat is told the
/// fence's refusal. The control is the same repeat with nothing owed, which is given the record, and
/// again once the fence is gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_copy_of_a_performed_discard_is_withheld_while_a_fence_is_owed() {
    use crate::service::the_fence_at_every_effect::{
        admitted, carried, daemon, mutation_of as local_mutation, refused_for_a_fence,
    };

    let (temp, controller, _clock) = daemon().await;
    let (connection_id, actor_id) = admitted(&controller).await;
    let draft = controller
        .transfer()
        .service()
        .draft_create(
            &actor_id,
            &kr_protocol::transfer::DraftCreateParams {
                environment_id: temp.environment_id(),
                device_id: Nullable::null(),
                session_id: Nullable::null(),
                application_instance_id: Nullable::null(),
                text: "to be ended".to_owned(),
            },
            None,
            None,
            None,
        )
        .expect("the owner's draft")
        .draft;
    let mutation = local_mutation(
        &temp,
        Method::DraftDiscard,
        ParamsValue::from_typed(&DraftDiscardParams {
            draft_id: draft.draft_id,
            expected_transfer_ids: Some(vec![]),
            expected_revision: None,
        })
        .expect("encodes"),
    );
    let attempt = || {
        controller.transfer().write(
            &actor_id,
            &mutation,
            Method::DraftDiscard,
            crate::transfer::TransferAdmission::new(
                std::sync::Arc::clone(&controller),
                carried(&controller, connection_id),
            ),
            None,
        )
    };

    let first = attempt().await;
    assert!(!first.is_copied(), "the first attempt performs");
    first.into_answer_for_test().expect("the draft is ended");
    let copy = attempt().await;
    assert!(copy.is_copied(), "the repeat is given the record");
    copy.into_answer_for_test()
        .expect("with nothing owed the repeat is answered from the record");

    controller.hold_fence(true);
    let refused = attempt()
        .await
        .into_withheld()
        .expect_err("a fence this host owes stops the record");
    refused_for_a_fence(&refused);
    controller.hold_fence(false);
    attempt()
        .await
        .into_answer_for_test()
        .expect("once the fence is gone it is answered again");
}

/// KR-REQ-23.41: the person at this machine ends the owner's own drafts at the local door, and
/// cannot end a device's: the owner is told of a device's draft what a device is told of the
/// owner's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_owner_ends_its_own_draft_at_the_local_door_and_none_of_a_devices() {
    let world = fake::fake_worker(None).await;
    let controller = &world.controller;
    let service = controller.transfer().service();
    let (connection, _) = paired_connection(controller, 58, EVERY_RIGHT);
    let device = connection.device.principal();
    let owner = the_owner();
    let theirs = a_draft_for(&world, &device, None);
    let owners = a_draft_for(&world, &owner, None);
    let admission = fake::admission(controller, world.accepted).await;

    let at_the_local_door = |request_id: u64, draft_id: DraftId| {
        let window = controller
            .windows
            .issue(admission.connection_id, controller.boot_epoch)
            .expect("a window");
        let mut local = mutation_of(
            &world,
            &connection,
            Method::DraftDiscard,
            request_id,
            ParamsValue::from_typed(&DraftDiscardParams {
                draft_id,
                expected_transfer_ids: Some(vec![]),
                expected_revision: None,
            })
            .expect("encodes"),
        );
        local.action_window_id = window.action_window_id;
        local
    };
    let refused = controller
        .perform(
            &owner,
            admission.connection_id,
            None,
            at_the_local_door(1, theirs.draft_id),
        )
        .await;
    assert_eq!(
        super::tests::error_of(&refused).code,
        ErrorCode::InvalidArgument,
        "{refused:?}"
    );
    service
        .draft(&device, theirs.draft_id)
        .expect("the device's draft stands");

    let ended = controller
        .perform(
            &owner,
            admission.connection_id,
            None,
            at_the_local_door(2, owners.draft_id),
        )
        .await;
    let ended: DraftDiscardResult = result_of(&ended);
    assert_eq!(ended.draft_id, owners.draft_id);
    assert!(
        service.draft(&owner, owners.draft_id).is_err(),
        "the owner's draft is gone"
    );
    world.serving.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bind_on_another_connection_stops_clear_of_the_earlier_list() {
    race_bind_and_clear(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bind_waiting_on_another_connection_cannot_restore_a_cleared_draft() {
    race_bind_and_clear(false).await;
}

async fn race_bind_and_clear(bind_first: bool) {
    use super::tests::error_of;
    use kr_protocol::transfer::DraftReadResult;

    let world = fake::fake_worker(None).await;
    let controller = &world.controller;
    let service = controller.transfer().service();
    let (clearing, _) = paired_connection(controller, 73, EVERY_RIGHT);
    let adding = super::RemoteConnection::for_test(controller, clearing.device.clone());
    assert_ne!(adding.connection_id(), clearing.connection_id());
    let actor = clearing.device.principal();
    let session = Some(world.session_id);
    let id = a_draft_for(&world, &actor, session).draft_id;
    let publish = |name| {
        super::tests::a_published_attachment_for(
            controller,
            world.environment_id,
            &actor,
            name,
            session,
        )
    };
    let a = publish("earlier.bin");
    let b = publish("later.bin");
    let first = a_binding(&world, &adding, 1, &actor, id, &a);
    let _: AgentDraftAddAttachmentResult = result_of(&adding.mutate(&first).await);
    let shown: DraftReadResult = result_of(&clearing.read(&read_draft_request(id)).await);
    assert_eq!(shown.files.len(), 1);
    assert_eq!(shown.files[0].transfer_id, a.transfer_id);
    let earlier = service.draft(&actor, id).unwrap();
    let grant = earlier.attachments[0].read_grant.as_ref().unwrap().grant_id;
    assert!(service.read_grant(grant).is_ok());

    // Compare the membership by itself. A stale revision must not decide the race.
    let clear = write_naming(
        &world,
        &clearing,
        Method::DraftDiscard,
        2,
        &DraftDiscardParams {
            draft_id: id,
            expected_transfer_ids: Some(vec![a.transfer_id]),
            expected_revision: None,
        },
        session,
    );
    let bind = a_binding(&world, &adding, 3, &actor, id, &b);
    let (arrived, go) = controller.transfer().pause_after_the_outer_check();
    let (clear_answer, bind_answer) = if bind_first {
        let waiting = clearing.mutate(&clear);
        tokio::pin!(waiting);
        until_it_stops(arrived, &mut waiting).await;
        let added = adding.mutate(&bind).await;
        go.send(()).expect("Clear resumes after the bind");
        (waiting.await, added)
    } else {
        let waiting = adding.mutate(&bind);
        tokio::pin!(waiting);
        until_it_stops(arrived, &mut waiting).await;
        let cleared = clearing.mutate(&clear).await;
        go.send(()).expect("the bind resumes after Clear");
        (cleared, waiting.await)
    };
    if bind_first {
        let added: AgentDraftAddAttachmentResult = result_of(&bind_answer);
        assert_eq!(added.attachment.handle.transfer_id, b.transfer_id);
        assert_eq!(error_of(&clear_answer).code, ErrorCode::DraftConflict);
        let after: DraftReadResult = result_of(&clearing.read(&read_draft_request(id)).await);
        assert_eq!(after.revision, added.draft.revision);
        assert_eq!(after.files.len(), 2);
        assert_eq!(after.files[0].transfer_id, a.transfer_id);
        assert_eq!(after.files[1].transfer_id, b.transfer_id);
        let kept = service.draft(&actor, id).unwrap();
        assert_eq!(kept.revision, added.draft.revision);
        assert_eq!(kept.attachments.len(), 2);
        assert_eq!(kept.attachments[0].handle.transfer_id, a.transfer_id);
        assert_eq!(kept.attachments[1].handle.transfer_id, b.transfer_id);
        assert!(service.read_grant(grant).is_ok());
        for file in kept.attachments {
            let grant = file.read_grant.as_ref().unwrap().grant_id;
            assert!(service.read_grant(grant).is_ok());
        }
    } else {
        let result: DraftDiscardResult = result_of(&clear_answer);
        assert_eq!(result.draft_id, id);
        assert_eq!(error_of(&bind_answer).code, ErrorCode::InvalidArgument);
        assert!(service.draft(&actor, id).is_err());
        assert!(service.read_grant(grant).is_err());
    }
    // Each result belongs to its original action even on the other connection.
    assert_eq!(adding.mutate(&clear).await, clear_answer);
    assert_eq!(clearing.mutate(&bind).await, bind_answer);
    world.serving.abort();
}

fn read_draft_request(draft_id: DraftId) -> kr_protocol::envelope::Request {
    kr_protocol::envelope::Request {
        request_id: kr_protocol::ids::RequestId::new(1),
        method: Method::DraftRead.into(),
        method_version: kr_protocol::method::MethodVersion::V1,
        params: ParamsValue::from_typed(&kr_protocol::transfer::DraftReadParams::plain(draft_id))
            .expect("read parameters"),
    }
}

#[derive(serde::Serialize)]
struct OldDiscard {
    draft_id: DraftId,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn checked_clear_rejects_invalid_first_admissions_without_a_claim() {
    use super::tests::error_of;
    use kr_protocol::ids::TransferId;

    let world = fake::fake_worker(None).await;
    let controller = &world.controller;
    let service = controller.transfer().service();
    let (connection, _) = paired_connection(controller, 61, EVERY_RIGHT);
    let actor = connection.device.principal();
    let draft = a_draft_for(&world, &actor, None);
    let id = draft.draft_id;
    let checked = discard(&world, &connection, 1, id);
    let partial = DraftDiscardParams {
        draft_id: id,
        expected_transfer_ids: None,
        expected_revision: Some(draft.revision),
    };
    let transfer = TransferId::new(kr_ipc::new_uuid());
    let duplicate = DraftDiscardParams {
        draft_id: id,
        expected_transfer_ids: Some(vec![transfer, transfer]),
        expected_revision: None,
    };

    for (params, code) in [
        (
            ParamsValue::from_typed(&OldDiscard { draft_id: id }).unwrap(),
            ErrorCode::UnsupportedCapability,
        ),
        (
            ParamsValue::from_typed(&partial).unwrap(),
            ErrorCode::InvalidArgument,
        ),
        (
            ParamsValue::from_typed(&duplicate).unwrap(),
            ErrorCode::InvalidArgument,
        ),
        (ParamsValue::empty(), ErrorCode::InvalidArgument),
    ] {
        let mut request = checked.clone();
        request.params = params;
        let reply = connection.mutate(&request).await;
        assert_eq!(error_of(&reply).code, code, "{reply:?}");
        let digest = kr_protocol::digest::mutation_digest(&request, &actor).unwrap();
        let action = request.action_id.get();
        assert!(
            service
                .retained_action(&actor, action, "draft.discard", digest)
                .unwrap()
                .is_none()
        );
        assert!(
            !service
                .claim_is_open(&actor, action, "draft.discard", digest)
                .unwrap()
        );
        assert_eq!(service.draft(&actor, id).unwrap(), draft);
    }
    // Reuse the same identifier to prove none of those requests spent it.
    let result: DraftDiscardResult = result_of(&connection.mutate(&checked).await);
    assert_eq!(result.draft_id, id);
    world.serving.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn checked_clear_preserves_the_exact_legacy_success_and_refusal() {
    use super::tests::error_of;
    use kr_transfer::service::RetainedOutcome;

    let world = fake::fake_worker(None).await;
    let controller = &world.controller;
    let service = controller.transfer().service();
    let (mut connection, _) = paired_connection(controller, 62, EVERY_RIGHT);
    let actor = connection.device.principal();
    connection.draft_clear_negotiated = false;
    for success in [true, false] {
        let id = if success {
            DraftId::new(kr_ipc::new_uuid())
        } else {
            a_draft_for(&world, &actor, None).draft_id
        };
        let request = write_naming(
            &world,
            &connection,
            Method::DraftDiscard,
            2,
            &OldDiscard { draft_id: id },
            None,
        );
        let frame = ControlFrame::Mutation(Box::new(request));
        let bytes = kr_cbor::to_canonical_vec(&frame).expect("original unchecked frame");
        let ControlFrame::Mutation(original) =
            kr_cbor::from_canonical_slice::<ControlFrame>(&bytes, &kr_cbor::Limits::DEFAULT)
                .unwrap()
        else {
            panic!("expected a mutation")
        };
        let digest = kr_protocol::digest::mutation_digest(&original, &actor).unwrap();
        let result = DraftDiscardResult { draft_id: id };
        let retained = if success {
            RetainedOutcome::Ok(kr_cbor::to_canonical_vec(&result).unwrap())
        } else {
            RetainedOutcome::Error {
                code: ErrorCode::DraftConflict,
                detail: "previously in use".to_owned(),
            }
        };
        service
            .record_action(
                &actor,
                original.action_id.get(),
                "draft.discard",
                digest,
                &retained,
            )
            .unwrap();
        let answer = connection
            .answer_now(frame.clone())
            .await
            .expect("answered");
        assert!(
            answer
                .asked
                .as_ref()
                .is_some_and(super::decision::Asked::is_kept)
        );
        if success {
            assert_eq!(result_of::<DraftDiscardResult>(answer.frame()), result);
        } else {
            let refusal = error_of(answer.frame());
            assert_eq!(refusal.code, ErrorCode::DraftConflict);
            assert_eq!(refusal.message, "previously in use");
            assert!(service.draft(&actor, id).is_ok());
        }
        assert_eq!(
            kr_cbor::to_canonical_vec(&ControlFrame::Mutation(original.clone())).unwrap(),
            bytes
        );
        let mut changed = *original;
        changed.params = discard(&world, &connection, 3, id).params;
        let conflict = connection.mutate(&changed).await;
        assert_eq!(
            error_of(&conflict).code,
            ErrorCode::IdConflict,
            "{conflict:?}"
        );
    }
    world.serving.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn checked_clear_compares_the_latest_files_and_preserves_grants_on_mismatch() {
    use super::tests::error_of;
    use kr_protocol::transfer::{DraftReadFile, DraftReadResult};

    let world = fake::fake_worker(None).await;
    let controller = &world.controller;
    let service = controller.transfer().service();
    let (connection, _) = paired_connection(controller, 63, EVERY_RIGHT);
    let actor = connection.device.principal();
    let session = Some(world.session_id);
    let initial = a_draft_for(&world, &actor, session);
    let id = initial.draft_id;
    let add = |name: &str| {
        let file = super::tests::a_published_attachment_for(
            controller,
            world.environment_id,
            &actor,
            name,
            session,
        );
        service
            .draft_add_attachment(
                &actor,
                &AgentDraftAddAttachmentParams {
                    draft_id: id,
                    expected_revision: service.draft(&actor, id).unwrap().revision,
                    transfer_id: file.transfer_id,
                    contribution: manual_contribution(&file),
                },
                None,
                None,
            )
            .unwrap()
    };
    let first = add("first.bin");
    let a = first.attachment.handle.transfer_id;
    let clear = |n, ids, revision| {
        write_naming(
            &world,
            &connection,
            Method::DraftDiscard,
            n,
            &DraftDiscardParams {
                draft_id: id,
                expected_transfer_ids: Some(ids),
                expected_revision: revision,
            },
            session,
        )
    };
    let reviewed = clear(3, vec![a], None);
    let later = add("later.bin");
    let b = later.attachment.handle.transfer_id;
    let revision = later.draft.revision;
    let snapshot = service.draft(&actor, id).unwrap();
    let grants: Vec<_> = snapshot
        .attachments
        .iter()
        .map(|item| item.read_grant.as_ref().unwrap().grant_id)
        .collect();
    assert_eq!(grants.len(), 2);

    let response = connection.read(&read_draft_request(id)).await;
    let actual: DraftReadResult = result_of(&response);
    let expected = DraftReadResult {
        draft_id: id,
        environment_id: world.environment_id,
        session_id: Nullable(session),
        application_instance_id: Nullable::null(),
        state: snapshot.state,
        revision,
        files: snapshot
            .attachments
            .iter()
            .map(|item| DraftReadFile {
                transfer_id: item.handle.transfer_id,
                original_file_name: item.handle.original_file_name.clone(),
                byte_len: item.handle.byte_len,
            })
            .collect(),
    };
    assert_eq!(actual, expected);
    assert_eq!(
        actual
            .files
            .iter()
            .map(|file| file.transfer_id)
            .collect::<Vec<_>>(),
        [a, b]
    );

    for request in [
        reviewed.clone(),
        clear(4, vec![b, a], Some(revision)),
        clear(5, vec![a, b], Some(first.draft.revision)),
        clear(6, vec![], None),
        clear(7, vec![b], Some(revision)),
    ] {
        let reply = connection.mutate(&request).await;
        assert_eq!(error_of(&reply).code, ErrorCode::DraftConflict, "{reply:?}");
        assert_eq!(service.draft(&actor, id).unwrap(), snapshot);
        for grant in &grants {
            assert!(service.read_grant(*grant).is_ok());
        }
    }

    let exact = clear(8, vec![a, b], None);
    let mut changed = exact.clone();
    changed.action_id = reviewed.action_id;
    changed.action_window_id = reviewed.action_window_id.clone();
    let conflict = connection.mutate(&changed).await;
    assert_eq!(error_of(&conflict).code, ErrorCode::IdConflict);
    assert_eq!(service.draft(&actor, id).unwrap(), snapshot);
    let ended: DraftDiscardResult = result_of(&connection.mutate(&exact).await);
    assert_eq!(ended.draft_id, id);
    assert!(service.draft(&actor, id).is_err());
    for grant in grants {
        assert!(service.read_grant(grant).is_err());
    }
    let replay = connection.mutate(&reviewed).await;
    assert_eq!(
        error_of(&replay).code,
        ErrorCode::DraftConflict,
        "the original mismatch survives deletion"
    );
    world.serving.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn checked_clear_read_requires_the_owner_stored_scope_and_current_authority() {
    use super::tests::error_of;
    use kr_protocol::transfer::DraftReadResult;

    let world = fake::fake_worker(None).await;
    let controller = &world.controller;
    let (connection, _) = paired_connection(controller, 64, EVERY_RIGHT);
    let actor = connection.device.principal();
    let own = a_draft_for(&world, &actor, Some(world.session_id));
    let foreign = a_draft_for(&world, &the_owner(), Some(world.session_id));
    let missing = DraftId::new(kr_ipc::new_uuid());
    let unknown = connection.read(&read_draft_request(missing)).await;
    let denied = connection.read(&read_draft_request(foreign.draft_id)).await;
    assert_eq!(
        refusal_without(&denied, foreign.draft_id),
        refusal_without(&unknown, missing)
    );
    assert_eq!(error_of(&unknown).code, ErrorCode::InvalidArgument);
    let read = read_draft_request(own.draft_id);
    let shown: DraftReadResult = result_of(&connection.read(&read).await);
    assert_eq!(shown.session_id.0, Some(world.session_id));
    assert!(shown.files.is_empty());

    let (arrived, go) = controller.pause_retained_lookup();
    let pending = connection.read(&read);
    tokio::pin!(pending);
    tokio::select! {
        stopped = tokio::time::timeout(std::time::Duration::from_secs(30), arrived) => {
            stopped.expect("read reaches its final check").expect("pause armed");
        }
        answer = &mut pending => panic!("read completed before its final check: {answer:?}"),
    }
    controller.hold_fence(true);
    go.send(()).expect("release the read");
    let withheld = pending.await;
    controller.hold_fence(false);
    assert_eq!(error_of(&withheld).code, ErrorCode::OutcomeUnknown);
    *connection.scope.lock().unwrap() = super::opening::Scope::Session {
        session_id: SessionId::new(kr_ipc::new_uuid()),
        grant_id: connection.device.grant.grant_id,
    };
    let elsewhere = connection.read(&read).await;
    assert_eq!(error_of(&elsewhere).code, ErrorCode::InvalidArgument);
    world.serving.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_later_arrival_can_claim_clear_first_but_the_earlier_one_cannot_execute_it() {
    use super::tests::error_of;

    let world = fake::fake_worker(None).await;
    let controller = &world.controller;
    let (connection, _) = paired_connection(controller, 77, EVERY_RIGHT);
    let actor = connection.device.principal();
    let draft = a_draft_for(&world, &actor, None);
    let request = discard(&world, &connection, 1, draft.draft_id);
    let (entered, resume) = controller.before_the_effect.arm();
    let early = connection.mutate(&request);
    tokio::pin!(early);
    tokio::select! {
        hit = tokio::time::timeout(WAIT_BOUND, entered) => hit.unwrap().unwrap(),
        answer = &mut early => panic!("the first caller did not pause: {answer:?}"),
    }
    let (arrived, release) = controller.transfer().pause_after_the_outer_check();
    let winner = connection.mutate(&request);
    tokio::pin!(winner);
    until_it_stops(arrived, &mut winner).await;
    resume.send(()).unwrap();
    let copy = tokio::time::timeout(WAIT_BOUND, early).await.unwrap();
    let before = controller
        .transfer()
        .service()
        .draft(&actor, draft.draft_id);
    release.send(()).unwrap();
    let answer = winner.await;
    assert_eq!(
        result_of::<DraftDiscardResult>(&answer).draft_id,
        draft.draft_id
    );
    assert_eq!(before.expect("a second execution cleared the draft"), draft);
    assert_eq!(error_of(&copy).code, ErrorCode::OutcomeUnknown);
    assert_eq!(connection.mutate(&request).await, answer);
    world.serving.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_discard_keeps_its_arrival_after_the_wait_ends_until_the_write_finishes() {
    use super::tests::error_of;
    use crate::service::net::arrivals::request_of;
    use crate::testing::{EffectWait, HeldTimer, with_effect_wait};

    let timer = HeldTimer::held();
    let world = with_effect_wait(EffectWait::held_by(timer.clone()), fake::fake_worker(None)).await;
    let controller = &world.controller;
    let (first, _) = paired_connection(controller, 78, EVERY_RIGHT);
    let actor = first.device.principal();
    let draft = a_draft_for(&world, &actor, None);
    let request = discard(&world, &first, 1, draft.draft_id);
    let key = request_of(&actor, &request).unwrap();
    let active = || controller.arrivals().another_carries(&key, None);
    let (arrived, release) = controller.transfer().pause_after_the_outer_check();
    let original = first.mutate(&request);
    tokio::pin!(original);
    until_it_stops(arrived, &mut original).await;
    let (_, finish) = tokio::time::timeout(WAIT_BOUND, timer.next_wait())
        .await
        .unwrap();
    finish.notify_one();
    let timed = tokio::time::timeout(WAIT_BOUND, original).await.unwrap();
    assert_eq!(error_of(&timed).code, ErrorCode::OutcomeUnknown);
    let held = active();
    let next = super::RemoteConnection::for_test(controller, first.device.clone());
    // The caller has stopped waiting. The exact route still has a live writer and no receipt.
    use kr_protocol::transfer::{DraftReadCondition, DraftReadParams, DraftReadResult};
    assert!(
        controller
            .devices()
            .holds_controller_route(&actor, key.1, key.2)
            .unwrap()
    );
    assert!(
        controller
            .transfer()
            .service()
            .retained_action(&actor, key.1.get(), Method::DraftDiscard.as_str(), key.2)
            .unwrap()
            .is_none()
    );
    let mut review = read_draft_request(draft.draft_id);
    let shown: DraftReadResult = result_of(&next.read(&review).await);
    assert_eq!(shown.draft_id, draft.draft_id);
    review.params = ParamsValue::from_typed(&DraftReadParams {
        draft_id: draft.draft_id,
        after_discard: Some(DraftReadCondition {
            action_id: key.1,
            payload_digest: key.2,
        }),
    })
    .unwrap();
    assert_eq!(
        error_of(&next.read(&review).await).code,
        ErrorCode::OutcomeUnknown
    );
    let pending = next.mutate(&request).await;
    let mut changed = request.clone();
    changed.params = ParamsValue::from_typed(&DraftDiscardParams {
        draft_id: draft.draft_id,
        expected_transfer_ids: Some(vec![]),
        expected_revision: Some(draft.revision),
    })
    .unwrap();
    let conflict = next.mutate(&changed).await;
    let still_held = active();
    release.send(()).unwrap();
    let answer = tokio::time::timeout(WAIT_BOUND, async {
        loop {
            let frame = next.mutate(&request).await;
            if !active()
                && let ControlFrame::Response(reply) = &frame
                && matches!(&reply.outcome, kr_protocol::envelope::Outcome::Ok(_))
            {
                break frame;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(error_of(&pending).code, ErrorCode::OutcomeUnknown);
    assert_eq!(error_of(&conflict).code, ErrorCode::IdConflict);
    assert_eq!(
        result_of::<DraftDiscardResult>(&answer).draft_id,
        draft.draft_id
    );
    assert!(
        held && still_held,
        "lost the live discard when the waiter ended"
    );
    assert!(!active());
    world.serving.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_discard_that_expires_after_claim_allows_review_but_cannot_run_again() {
    use super::tests::error_of;
    use crate::service::net::arrivals::request_of;
    use kr_protocol::transfer::{DraftReadCondition, DraftReadParams, DraftReadResult};
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    let (clock, wall, clocks) = crate::service::net::tests::manual_clocks();
    let world = fake::silent_world_open_on(clocks).await;
    let controller = &world.controller;
    let service = controller.transfer().service();
    let (connection, _) = paired_connection(controller, 79, EVERY_RIGHT);
    let actor = connection.device.principal();
    let (initial, file) = a_draft_with_a_file(&world, &actor);
    let id = initial.draft_id;
    let draft = service.draft(&actor, id).unwrap();
    let mut read = read_draft_request(id);
    let shown: DraftReadResult = result_of(&connection.read(&read).await);
    assert_eq!(shown.revision, draft.revision);
    assert_eq!(shown.files.len(), 1);
    assert_eq!(shown.files[0].transfer_id, file);
    let request = write_naming(
        &world,
        &connection,
        Method::DraftDiscard,
        2,
        &DraftDiscardParams {
            draft_id: id,
            expected_transfer_ids: Some(vec![file]),
            expected_revision: Some(draft.revision),
        },
        Some(world.session_id),
    );
    let key = request_of(&actor, &request).unwrap();
    let active = || controller.arrivals().another_carries(&key, None);
    let (arrived, release) = controller.transfer().pause_after_the_outer_check();
    let original = connection.mutate(&request);
    tokio::pin!(original);
    until_it_stops(arrived, &mut original).await;
    assert!(active());
    assert!(
        controller
            .devices()
            .holds_controller_route(&actor, key.1, key.2)
            .unwrap()
    );

    // Expire the accepted deadline before the first commit, within the same action window.
    let elapsed = request.requested_ttl_ms.get() + 1;
    clock.advance(Duration::from_millis(elapsed));
    wall.fetch_add(elapsed, Ordering::SeqCst);
    release.send(()).unwrap();
    let answer = tokio::time::timeout(WAIT_BOUND, original).await.unwrap();
    assert_eq!(error_of(&answer).code, ErrorCode::PermissionDenied);
    assert!(!active());

    read.params = ParamsValue::from_typed(&DraftReadParams {
        draft_id: id,
        after_discard: Some(DraftReadCondition {
            action_id: key.1,
            payload_digest: key.2,
        }),
    })
    .unwrap();
    let review: DraftReadResult = result_of(&connection.read(&read).await);
    assert_eq!(review, shown);
    let repeat = connection.mutate(&request).await;
    assert_eq!(error_of(&repeat).code, ErrorCode::OutcomeUnknown);
    assert_eq!(service.draft(&actor, id).unwrap(), draft);
    assert!(
        service
            .retained_action(&actor, key.1.get(), "draft.discard", key.2)
            .unwrap()
            .is_none()
    );
    world.serving.abort();
}
