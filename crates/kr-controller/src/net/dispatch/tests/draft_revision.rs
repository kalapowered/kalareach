use kr_protocol::action::{DRAFT_REVISION_KEY, SUPERSEDES_ACTION_KEY, SUPERSEDES_REVISION_KEY};
use kr_protocol::envelope::{ControlFrame, MutationRequest, Outcome, ParamsValue, Response};
use kr_protocol::error::ErrorCode;
use kr_protocol::ids::{ActionId, ActorId, DraftId};
use kr_protocol::method::Method;
use kr_protocol::scalars::Nullable;

use super::super::{RemoteConnection, a_prompt_stamp::stamps};
use super::{
    a_draft_holding_an_attachment, a_local_prompt, a_prompt_naming, a_published_attachment,
    bound_to_a_draft, confirmed_draft, error_of, prompting_and_viewing,
    prompts_the_worker_was_asked_to_take, the_attachments_of,
};
use crate::service::a_close_a_worker_never_answers as fake;
use crate::service::a_read_that_meets_a_worker_on_its_way_out::{self as scripted, Scripted};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Route {
    Local,
    Paired,
}

fn accepted(frame: &ControlFrame) {
    assert!(
        matches!(
            frame,
            ControlFrame::Response(Response {
                outcome: Outcome::Ok(_),
                ..
            })
        ),
        "{frame:?}"
    );
}

fn with_supersession(request: &mut MutationRequest, previous: ActionId) {
    let kr_cbor::CanonicalValue::Map(mut map) = request.expected.clone().into_value() else {
        panic!("expected a map")
    };
    map.insert(
        SUPERSEDES_ACTION_KEY.to_owned(),
        kr_cbor::to_canonical_value(&previous).expect("action"),
    )
    .expect("key");
    map.insert(
        SUPERSEDES_REVISION_KEY.to_owned(),
        kr_cbor::CanonicalValue::integer(3).expect("revision"),
    )
    .expect("key");
    request.expected = ParamsValue::new(kr_cbor::CanonicalValue::Map(map));
}

async fn guards(route: Route, method: Method) {
    let script = Scripted::new();
    script.accepts_prompts(true);
    let world = scripted::scripted(&script).await;
    let controller = &world.controller;
    let admission = fake::admission(controller, world.accepted).await;
    let local = admission.connection_id;
    let device = prompting_and_viewing(controller, 41);
    let connection = &RemoteConnection::for_test(controller, device.clone());
    let actor = match route {
        Route::Local => ActorId::new("local:test").expect("a principal"),
        Route::Paired => connection.device.principal(),
    };
    let owner = &actor;
    let draft = a_draft_holding_an_attachment(controller, world.environment_id, owner, "first.bin");
    let service = controller.transfer().service();
    let shown = service.draft(owner, draft).expect("reads draft");
    let make = |n| {
        let mut request = match route {
            Route::Local => a_local_prompt(
                &world,
                &admission,
                ActionId::new(kr_ipc::new_uuid()),
                Nullable::some(draft),
                Nullable::null(),
            ),
            Route::Paired => a_prompt_naming(&world, connection, method, n, draft),
        };
        request.method = method.into();
        request
    };
    let send = |request: MutationRequest| async move {
        match route {
            Route::Local => controller.perform(owner, local, None, request).await,
            Route::Paired => connection.mutate(&request).await,
        }
    };
    let mut missing = make(1);
    missing.expected = ParamsValue::empty();
    let refused = send(missing).await;
    assert_eq!(error_of(&refused).code, ErrorCode::InvalidArgument);
    let mut malformed = make(2);
    malformed.expected = ParamsValue::from_typed(&std::collections::BTreeMap::from([(
        DRAFT_REVISION_KEY,
        "2",
    )]))
    .expect("encodes");
    assert_eq!(
        error_of(&send(malformed).await).code,
        ErrorCode::InvalidArgument
    );
    let mut inline = make(3);
    let mut params: kr_protocol::agent::AgentPromptParams =
        inline.params.to_typed().expect("prompt");
    params.draft_id = Nullable::null();
    params.text = Nullable::some(kr_protocol::agent::PromptText::new("inline").expect("text"));
    inline.params = ParamsValue::from_typed(&params).expect("encodes");
    assert_eq!(
        error_of(&send(inline).await).code,
        ErrorCode::InvalidArgument
    );
    let other = ActorId::new("local:other").expect("another principal");
    let foreign =
        a_draft_holding_an_attachment(controller, world.environment_id, &other, "private.bin");
    for (n, id) in [(4, foreign), (5, DraftId::new(kr_ipc::new_uuid()))] {
        let mut request = make(n);
        let mut params: kr_protocol::agent::AgentPromptParams =
            request.params.to_typed().expect("prompt");
        params.draft_id = Nullable::some(id);
        request.params = ParamsValue::from_typed(&params).expect("encodes");
        let answer = send(request).await;
        assert_eq!(error_of(&answer).code, ErrorCode::InvalidArgument);
        assert_eq!(error_of(&answer).message, "the draft is unavailable");
    }
    assert!(!super::is_submitted(controller, &other, foreign));
    assert!(stamps(&world, foreign).is_empty());

    let mut stale = make(6);
    with_supersession(&mut stale, ActionId::new(kr_ipc::new_uuid()));
    let before = stale.clone();
    let second = a_published_attachment(controller, world.environment_id, owner, "second.bin");
    let (arrived, release) = controller.transfer().pause_before_the_record();
    let add = async {
        tokio::time::timeout(std::time::Duration::from_secs(10), arrived)
            .await
            .expect("prompt arrived")
            .expect("record");
        let changed = bound_to_a_draft(controller, owner, &shown, &second);
        release.send(()).expect("resume");
        changed
    };
    let (answer, changed) = tokio::join!(send(stale), add);
    let conflict = error_of(&answer);
    assert_eq!(conflict.code, ErrorCode::DraftConflict);
    assert_eq!(conflict.message, "the draft changed after it was confirmed");
    assert_eq!(changed.attachments.len(), 2);
    if route == Route::Paired {
        assert_eq!(
            error_of(&send(before.clone()).await).code,
            ErrorCode::OutcomeUnknown
        );
    }
    let stale_text = make(7);
    service
        .draft_update(
            owner,
            &kr_protocol::transfer::DraftUpdateParams {
                draft_id: draft,
                expected_revision: changed.revision,
                text: "the other window".to_owned(),
            },
            None,
        )
        .expect("edits the text");
    let answer = send(stale_text).await;
    assert_eq!(error_of(&answer).code, ErrorCode::DraftConflict);
    assert_eq!(
        error_of(&answer).message,
        "the draft changed after it was confirmed"
    );
    assert!(prompts_the_worker_was_asked_to_take(&script).is_empty());
    assert!(stamps(&world, draft).is_empty());
    assert_eq!(retention_rows(&world, draft), 0);
    assert!(
        the_attachments_of(controller, owner, draft)
            .iter()
            .all(|f| !f.submitted)
    );

    let mut current = make(8);
    with_supersession(&mut current, before.action_id);
    assert_ne!(current.action_id, before.action_id);
    accepted(&send(current.clone()).await);
    let sent = prompts_the_worker_was_asked_to_take(&script);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].mutation.expected, current.expected);
    assert_eq!(sent[0].mutation.action_id, current.action_id);
    assert!(
        the_attachments_of(controller, owner, draft)
            .iter()
            .all(|f| f.submitted)
    );
    let markers = stamps(&world, draft);
    assert_eq!(markers.len(), 2);
    assert_eq!(retention_rows(&world, draft), 1);
    let late = a_published_attachment(controller, world.environment_id, owner, "later.bin");
    let ordered = service.draft(owner, draft).expect("reads the draft");
    bound_to_a_draft(controller, owner, &ordered, &late);
    let after = stamps(&world, draft);
    assert_eq!(after, markers);

    // A repeat is owed its receipt even when the new session link does not offer admission.
    if route == Route::Paired {
        let mut old = RemoteConnection::for_test(controller, device);
        old.draft_revision_negotiated = false;
        accepted(&old.mutate(&current).await);
    } else {
        accepted(&send(current.clone()).await);
    }
    let mut conflict = current;
    conflict.expected = confirmed_draft(controller, owner, draft);
    with_supersession(&mut conflict, before.action_id);
    assert_eq!(error_of(&send(conflict).await).code, ErrorCode::IdConflict);
    assert_eq!(prompts_the_worker_was_asked_to_take(&script).len(), 1);
    assert_eq!(stamps(&world, draft), after);
    assert_eq!(retention_rows(&world, draft), 1);
    world.serving.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn local_send() {
    guards(Route::Local, Method::AgentPromptSubmit).await
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn local_queue() {
    guards(Route::Local, Method::AgentPromptQueue).await
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn paired_send() {
    guards(Route::Paired, Method::AgentPromptSubmit).await
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn paired_queue() {
    guards(Route::Paired, Method::AgentPromptQueue).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_device_and_worker_must_both_support_the_revision() {
    for old_worker in [false, true] {
        let script = Scripted::new();
        script.accepts_prompts(true);
        if old_worker {
            script.withhold_draft_revision();
        }
        let world = scripted::scripted(&script).await;
        let controller = &world.controller;
        let mut connection =
            RemoteConnection::for_test(controller, prompting_and_viewing(controller, 42));
        connection.draft_revision_negotiated = old_worker;
        let actor = connection.device.principal();
        let draft =
            a_draft_holding_an_attachment(controller, world.environment_id, &actor, "old.bin");
        for (n, method) in [
            (1, Method::AgentPromptSubmit),
            (2, Method::AgentPromptQueue),
        ] {
            let mut request = a_prompt_naming(&world, &connection, method, n, draft);
            let result = connection.mutate(&request).await;
            assert_eq!(error_of(&result).code, ErrorCode::UnsupportedCapability);
            // An unsupported link must not claim the action ID.
            assert!(
                connection
                    .devices
                    .action_route(&actor, request.action_id)
                    .expect("read route")
                    .is_none()
            );
            request.expected = ParamsValue::empty();
            let mut params: kr_protocol::agent::AgentPromptParams =
                request.params.to_typed().expect("prompt");
            params.draft_id = Nullable::null();
            params.text =
                Nullable::some(kr_protocol::agent::PromptText::new("inline").expect("text"));
            request.params = ParamsValue::from_typed(&params).expect("encodes");
            accepted(&connection.mutate(&request).await);
        }
        assert!(stamps(&world, draft).is_empty());
        assert!(!super::is_submitted(controller, &actor, draft));
        let sent = prompts_the_worker_was_asked_to_take(&script);
        assert_eq!(sent.len(), 2);
        assert!(
            sent.iter()
                .all(|m| m.mutation.expected == ParamsValue::empty())
        );
        world.serving.abort();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_old_local_worker_can_answer_a_receipt_but_cannot_take_a_new_draft() {
    let script = Scripted::new();
    script.accepts_prompts(true);
    script.withhold_draft_revision();
    let world = scripted::scripted(&script).await;
    let controller = &world.controller;
    let actor = ActorId::new("local:test").expect("local");
    let admission = fake::admission(controller, world.accepted).await;
    let draft = a_draft_holding_an_attachment(controller, world.environment_id, &actor, "old.bin");
    for method in [Method::AgentPromptSubmit, Method::AgentPromptQueue] {
        let mut request = a_local_prompt(
            &world,
            &admission,
            ActionId::new(kr_ipc::new_uuid()),
            Nullable::some(draft),
            Nullable::null(),
        );
        request.method = method.into();
        let answer = controller
            .perform(&actor, admission.connection_id, None, request.clone())
            .await;
        assert_eq!(error_of(&answer).code, ErrorCode::UnsupportedCapability);
        request.action_id = ActionId::new(kr_ipc::new_uuid());
        script.holds_a_refused_prompt(
            &request,
            &actor,
            kr_protocol::error::ProtocolError::new(ErrorCode::DraftConflict, "previous refusal"),
        );
        accepted(
            &controller
                .perform(&actor, admission.connection_id, None, request)
                .await,
        );
    }
    assert!(prompts_the_worker_was_asked_to_take(&script).is_empty());
    assert_eq!(script.forwarded().len(), 4);
    assert!(stamps(&world, draft).is_empty());
    assert!(!super::is_submitted(controller, &actor, draft));
    world.serving.abort();
}

fn retention_rows(world: &fake::Silent, id: DraftId) -> i64 {
    let path = kr_transfer::staging::StagingArea::store_path(&world._temp.environment());
    let reader =
        rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .expect("opens the journal");
    reader
        .query_row(
            "SELECT COUNT(*) FROM draft_prompts WHERE draft_id=?1",
            rusqlite::params![id.get().as_bytes().to_vec()],
            |row| row.get(0),
        )
        .expect("reads prompt count")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_draft_plus_inline_text_cannot_record_but_an_existing_receipt_still_answers() {
    use super::super::forwarding::OwnClaim;
    let script = Scripted::new();
    script.accepts_prompts(true);
    let world = scripted::scripted(&script).await;
    let controller = &world.controller;
    let admission = fake::admission(controller, world.accepted).await;
    let connection = RemoteConnection::for_test(controller, prompting_and_viewing(controller, 49));
    let local = ActorId::new("local:test").expect("local");
    for route in [Route::Local, Route::Paired] {
        let actor = match route {
            Route::Local => local.clone(),
            Route::Paired => connection.device.principal(),
        };
        let draft =
            a_draft_holding_an_attachment(controller, world.environment_id, &actor, "mixed.bin");
        for (n, method) in [
            (1, Method::AgentPromptSubmit),
            (2, Method::AgentPromptQueue),
        ] {
            let mut request = match route {
                Route::Local => a_local_prompt(
                    &world,
                    &admission,
                    ActionId::new(kr_ipc::new_uuid()),
                    Nullable::some(draft),
                    Nullable::null(),
                ),
                Route::Paired => a_prompt_naming(&world, &connection, method, n, draft),
            };
            request.method = method.into();
            let mut params: kr_protocol::agent::AgentPromptParams =
                request.params.to_typed().expect("prompt");
            params.text =
                Nullable::some(kr_protocol::agent::PromptText::new("inline").expect("text"));
            request.params = ParamsValue::from_typed(&params).expect("encodes");
            let answer = match route {
                Route::Local => {
                    controller
                        .perform(&actor, admission.connection_id, None, request.clone())
                        .await
                }
                Route::Paired => connection.mutate(&request).await,
            };
            let error = error_of(&answer);
            assert_eq!(error.code, ErrorCode::InvalidArgument);
            assert_eq!(
                error.message,
                params.validate().expect_err("the two forms cannot coexist")
            );
            let mut earlier = request;
            earlier.action_id = ActionId::new(kr_ipc::new_uuid());
            let refusal =
                kr_protocol::error::ProtocolError::new(ErrorCode::DraftConflict, "retained");
            match route {
                Route::Local => {
                    script.holds_a_refused_prompt(&earlier, &actor, refusal);
                    accepted(
                        &controller
                            .perform(&actor, admission.connection_id, None, earlier)
                            .await,
                    );
                }
                Route::Paired => {
                    assert!(
                        connection
                            .claim_route(
                                &earlier,
                                Some(world.session_id),
                                connection.admitted_at().await.expect("authorised"),
                                &OwnClaim::none()
                            )
                            .is_ok()
                    );
                    script.kept_without_a_result(earlier.action_id, method, refusal);
                    assert!(matches!(
                        connection.mutate(&earlier).await,
                        ControlFrame::Receipt(_)
                    ));
                }
            }
            assert_eq!(retention_rows(&world, draft), 0);
            assert!(stamps(&world, draft).is_empty());
            assert!(!super::is_submitted(controller, &actor, draft));
            assert!(prompts_the_worker_was_asked_to_take(&script).is_empty());
        }
    }
    // Only the four zero-deadline probes from the local caller reached the worker.
    assert_eq!(script.forwarded().len(), 4);
    world.serving.abort();
}
