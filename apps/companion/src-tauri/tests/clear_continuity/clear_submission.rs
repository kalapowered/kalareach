use super::*;

async fn refused(reopen_while_pending: bool) {
    let adopted = Adopted::start(1).await;
    let worker = &adopted.workers[0];
    let session = worker.session_id;
    let upstream = Arc::new(net_support::worker::Upstream::default());
    let instance = worker.register_agent(Arc::clone(&upstream));
    let (phone, tap) = phone_for(&adopted).await;
    let c = &phone.companion;
    let paired = paired_of(c).await;
    first_sweep_ended(&paired).await;
    open_as(c, session, "prompt");
    let attachment = handed(c);
    let id = made_draft(&bind(c, session, &attachment).unwrap());
    let updated = set_text(c, session, "sent once").unwrap();
    assert_eq!(updated["revision"], "3");
    let note = c
        .app
        .state::<companion_tauri::AppState>()
        .drafts()
        .save(
            companion_tauri::drafts::SaveParams {
                id: None,
                expected_revision: None,
                session_id: session,
                application_instance_id: None,
                agent_binding_revision: None,
                state: kr_protocol::transfer::DraftState::Open,
                text: "a newer local note".to_owned(),
                attachments: vec![],
            },
            kr_ipc::now_ms(),
        )
        .unwrap()
        .draft;
    let note_path =
        companion_tauri::drafts::drafts_in(phone.data.path()).join(format!("{}.draft", note.id));
    let note_bytes = std::fs::read(&note_path).unwrap();
    let body = json!({"params":draft_prompt(session,instance,id),"opening":"prompt","expected":current_shown(c,session).unwrap()});
    let pause = Arc::new(tokio::sync::Notify::new());
    *tap.next_prompt_reply.lock().unwrap() = Some(Arc::clone(&pause));
    let sending = c.start_call("agent_prompt_submit", body);
    tap.until_the_host_answers(1, Method::AgentPromptSubmit)
        .await;
    assert_eq!(upstream.prompts().len(), 1);
    assert!(!sending.is_finished());
    c.app
        .state::<companion_tauri::AppState>()
        .paired_links()
        .lose_connection(session);
    pause.notify_one();
    let lost = tokio::time::timeout(WATCHDOG, sending)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(lost["answer_lost"], true);
    let action = lost["action_id"].clone();
    assert_eq!(
        tap.sent_actions(Method::AgentPromptSubmit),
        [action.as_str().unwrap().to_owned()]
    );
    c.call(
        "session_leave",
        json!({"sessionId":session,"opening":"prompt"}),
    )
    .unwrap();
    clear_screen(c, session);
    let shown = kept(c, session).await;
    assert_eq!(shown["submittedActionId"], action);
    let original = draft_file(&phone);
    let ids = kept_transfer_order(&shown);
    assert_eq!(ids.len(), 1);
    let actor = kr_transport::listener::device_principal(&paired.device_id);
    let service = adopted.host.controller().transfer().service();
    let before = service.draft(&actor, id).unwrap();
    assert_eq!(before.text, "sent once");
    assert!(service.attachment_handle(&actor, ids[0]).unwrap().submitted);
    let press = remove_shown(session, &shown);
    if reopen_while_pending {
        tap.lose_only_the_answer_after(0, Method::DraftDiscard);
    }
    let refusal = c.call("draft_end", press.clone()).unwrap_err();
    assert_eq!(tap.sent(Method::DraftDiscard), 1);
    let sent = tap.discard_frames.lock().unwrap()[0].clone();
    let params: DraftDiscardParams = sent.params.to_typed().unwrap();
    assert_eq!(params.draft_id, id);
    assert_eq!(params.expected_revision, Some(before.revision));
    assert_eq!(params.expected_transfer_ids.as_ref(), Some(&ids));
    let digest = kr_protocol::digest::mutation_digest(&sent, &actor).unwrap();
    until("checked Clear recorded a refusal", || {
        matches!(
            service
                .retained_action(&actor, sent.action_id.get(), "draft.discard", digest)
                .unwrap(),
            Some(kr_transfer::RetainedOutcome::Error {
                code: ErrorCode::DraftConflict,
                ..
            })
        )
    })
    .await;
    let (phone, control, opening) = if reopen_while_pending {
        assert_eq!(refusal["code"], "OUTCOME_UNKNOWN");
        let pending = draft_file(&phone);
        let (boot, next) = stop_phone(phone, &tap, paired, session);
        let phone = boot();
        let c = &phone.companion;
        support::took_up(c.app.handle()).await;
        connected(c).await;
        let fresh = paired_of(c).await;
        first_sweep_ended(&fresh).await;
        assert_eq!(draft_file(&phone), pending);
        let blocked = kept(c, session).await;
        assert_eq!(blocked["discardPending"], true);
        assert_eq!(next.sent(Method::DraftDiscard), 0);
        assert_eq!(
            blocked["submittedActionId"], action,
            "restart lost the pending draft's submission"
        );
        open_as(c, session, "after-restart");
        (phone, next, "after-restart")
    } else {
        assert_eq!(refusal["code"], "DRAFT_CONFLICT");
        (phone, tap, "clear-review")
    };
    let c = &phone.companion;
    let mut read = press;
    read["opening"] = json!(opening);
    let mut forged = read.clone();
    forged["localRelease"] = json!(sent.action_id);
    let review = c.call("draft_read", read).unwrap();
    assert!(review.get("localRelease").is_none());
    assert!(c.call("draft_end", forged).is_err());
    assert_eq!(review["draftId"], shown["draftId"]);
    assert_eq!(review["revision"], shown["revision"]);
    assert_eq!(kept_transfer_order(&review), ids);
    assert_eq!(control.sent(Method::DraftRead), 1);
    assert_eq!(control.sent(Method::DraftDiscard), 1);
    assert_eq!(
        control.discard_frames.lock().unwrap()[0].action_id,
        sent.action_id
    );
    assert_eq!(upstream.prompts().len(), 1);
    assert_eq!(service.draft(&actor, id).unwrap(), before);
    assert_eq!(std::fs::read(&note_path).unwrap(), note_bytes);
    c.call(
        "session_leave",
        json!({"sessionId":session,"opening":opening}),
    )
    .unwrap();
    open_as(c, session, "back");
    let again = kept(c, session).await;
    assert_eq!(again["discardPending"], false);
    assert_eq!(
        again["submittedActionId"], action,
        "the refused Clear lost its original submission"
    );
    assert_eq!(again, shown);
    assert_eq!(draft_file(&phone), original);
    assert_eq!(control.sent(Method::ActionRead), 0);
    assert_eq!(control.sent(Method::AgentPromptQueue), 0);
    assert_eq!(
        control.sent(Method::AgentPromptSubmit),
        usize::from(!reopen_while_pending)
    );
    adopted.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_refused_clear_retains_the_action_across_a_review_and_a_new_visit() {
    refused(false).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_lost_clear_reopens_with_the_marker_and_recovers_the_same_refusal() {
    refused(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn add_to_a_pending_clear_changes_no_host_row_or_grant() {
    let adopted = Adopted::start(1).await;
    let session = adopted.workers[0].session_id;
    let (phone, tap) = phone_for(&adopted).await;
    let c = &phone.companion;
    let paired = paired_of(c).await;
    first_sweep_ended(&paired).await;
    clear_screen(c, session);
    let first = handed(c);
    let id = made_draft(&bind(c, session, &first).unwrap());
    let extra = handed(c);
    let actor = kr_transport::listener::device_principal(&paired.device_id);
    let service = adopted.host.controller().transfer().service();
    let moved = service
        .draft_update(
            &actor,
            &DraftUpdateParams {
                draft_id: id,
                expected_revision: DraftRevision::new(2),
                text: "changed".to_owned(),
            },
            None,
        )
        .unwrap()
        .draft;
    let grant = moved.attachments[0].read_grant.as_ref().unwrap();
    let shown = kept(c, session).await;
    tap.lose_only_the_answer_after(0, Method::DraftDiscard);
    assert_eq!(
        c.call("draft_end", remove_shown(session, &shown))
            .unwrap_err()["code"],
        "OUTCOME_UNKNOWN"
    );
    paired.session.transport().close();
    let next = on_another_connection(c, &paired.session).await;
    connected(c).await;
    first_sweep_ended(&next).await;
    let blocked = kept(c, session).await;
    assert_eq!(blocked["discardPending"], true);
    assert_eq!(blocked["attachments"], shown["attachments"]);
    assert_eq!(kept_transfer_order(&blocked).len(), 1);
    let stored = draft_file(&phone);
    let listed = open(c);
    let extra_id = serde_json::from_value(extra["transfer_id"].clone()).unwrap();
    let extra_before = service.attachment_handle(&actor, extra_id).unwrap();
    let before = [
        Method::DraftCreate,
        Method::DraftDiscard,
        Method::AgentDraftAddAttachment,
        Method::DraftUpdate,
        Method::DraftRead,
        Method::AgentPromptSubmit,
        Method::AgentPromptQueue,
    ];
    let counts = before.map(|m| tap.sent(m));
    assert_eq!(
        bind(c, session, &extra).unwrap_err()["code"],
        "DRAFT_CONFLICT"
    );
    assert_eq!(before.map(|m| tap.sent(m)), counts);
    assert_eq!(open(c), listed);
    assert_eq!(draft_file(&phone), stored);
    assert_eq!(kept(c, session).await, blocked);
    assert_eq!(service.draft(&actor, id).unwrap(), moved);
    assert_eq!(&service.read_grant(grant.grant_id).unwrap(), grant);
    assert_eq!(
        service.attachment_handle(&actor, extra_id).unwrap(),
        extra_before
    );
    adopted.stop().await;
}
