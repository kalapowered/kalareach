use super::*;
use kr_protocol::receipt::ReceiptState;

fn pending(error: &Value) {
    assert_eq!(error["code"], "OUTCOME_UNKNOWN");
    assert_eq!(error["retry"], "outcome_unknown");
    assert_eq!(error["user_action"], "check_the_outcome");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_check_needs_another_main_connection_and_only_a_fresh_read_can_retire_the_marker() {
    let adopted = Adopted::start(1).await;
    let worker = &adopted.workers[0];
    let session = worker.session_id;
    let upstream = Arc::new(net_support::worker::Upstream::default());
    let instance = worker.register_agent(Arc::clone(&upstream));
    let (phone, tap) = phone_for(&adopted).await;
    let c = &phone.companion;
    let state = c.app.state::<companion_tauri::AppState>();
    let paired = paired_of(c).await;
    first_sweep_ended(&paired).await;
    open_as(c, session, "first");
    let handle = handed(c);
    let id = made_draft(&bind(c, session, &handle).unwrap());
    let edit = set_text(c, session, "exactly once").unwrap();
    assert_eq!(edit["revision"], "3");
    let expected = current_shown(c, session).unwrap();
    let params = draft_prompt(session, instance, id);
    let pause = Arc::new(tokio::sync::Notify::new());
    *tap.next_prompt_reply.lock().unwrap() = Some(Arc::clone(&pause));
    let sending = c.start_call(
        "agent_prompt_submit",
        json!({"params":params,"expected":expected,"opening":"first"}),
    );
    tap.until_the_host_answers(1, Method::AgentPromptSubmit)
        .await;
    c.call(
        "session_leave",
        json!({"sessionId":session,"opening":"first"}),
    )
    .unwrap();
    assert!(!sending.is_finished());
    pause.notify_one();
    let sent = tokio::time::timeout(WATCHDOG, sending)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(sent["value"].is_object() && sent["receipt"].is_null());
    assert_eq!(sent["answer_lost"], false);
    let action = sent["action_id"].clone();
    assert_eq!(
        tap.sent_actions(Method::AgentPromptSubmit),
        [action.as_str().unwrap()]
    );
    clear_screen(c, session);
    let original = draft_file(&phone);
    let shown = kept(c, session).await;
    assert_eq!(shown["submittedActionId"], action);
    let ids = kept_transfer_order(&shown);
    assert_eq!(ids.len(), 1);
    let actor = kr_transport::listener::device_principal(&paired.device_id);
    let host = adopted.host.controller().transfer().service();
    let prior = host.draft(&actor, id).unwrap();
    assert_eq!(prior.text, "exactly once");
    let note = state
        .drafts()
        .save(
            companion_tauri::drafts::SaveParams {
                id: None,
                expected_revision: None,
                session_id: session,
                application_instance_id: None,
                agent_binding_revision: None,
                state: kr_protocol::transfer::DraftState::Open,
                text: "a different local edit".to_owned(),
                attachments: vec![],
            },
            kr_ipc::now_ms(),
        )
        .unwrap()
        .draft;
    let local =
        companion_tauri::drafts::drafts_in(phone.data.path()).join(format!("{}.draft", note.id));
    let bytes = std::fs::read(&local).unwrap();

    let connection = paired.session.transport().connection_id();
    let window = paired.session.action_window().await;
    let mut press = remove_shown(session, &shown);
    tap.lose_only_the_answer_after(0, Method::DraftDiscard);
    pending(&c.call("draft_end", press.clone()).unwrap_err());
    let mut first = tap.discard_frames.lock().unwrap()[0].clone();
    assert_eq!(first.action_window_id, window.action_window_id);
    let checked: DraftDiscardParams = first.params.to_typed().unwrap();
    assert_eq!(checked.draft_id, id);
    assert_eq!(checked.expected_revision, Some(prior.revision));
    assert_eq!(checked.expected_transfer_ids.as_ref(), Some(&ids));
    let digest = kr_protocol::digest::mutation_digest(&first, &actor).unwrap();
    let recorded = || {
        host.retained_action(&actor, first.action_id.get(), "draft.discard", digest)
            .unwrap()
    };
    until("the submitted draft refused Clear", || {
        matches!(
            recorded(),
            Some(kr_transfer::RetainedOutcome::Error {
                code: ErrorCode::DraftConflict,
                ..
            })
        )
    })
    .await;
    let refused = recorded().unwrap();
    let saved = draft_file(&phone);
    let blocked = kept(c, session).await;
    assert_eq!(blocked["submittedActionId"], action);
    assert_eq!(blocked["discardPending"], true);
    assert_eq!(blocked["attachments"], shown["attachments"]);
    let receipt = |opening: &str| {
        c.call(
            "action_read",
            json!({"params":{"session_id":session,"action_id":action},"opening":opening,"pairedDraft":true}),
        )
        .unwrap()["receipt"]
            .clone()
    };
    let delivered = receipt("clear-review");
    assert_eq!(delivered["action_id"], action);
    assert_eq!(delivered["state"], json!(ReceiptState::Applied));
    assert_eq!(draft_file(&phone), saved);
    assert_eq!(
        c.call(
            "agent_prompt_submit",
            json!({"params":params,"expected":expected,"opening":"clear-review"})
        )
        .unwrap_err()["code"],
        "DRAFT_CONFLICT"
    );
    assert_eq!(draft_file(&phone), saved);

    for expired in [false, true] {
        if expired {
            state.paired_drafts().armed_ago_for_test(
                first.action_id,
                Duration::from_millis(window.valid_for_ms.get() + 31_000),
            );
            c.call(
                "session_leave",
                json!({"sessionId":session,"opening":"clear-review"}),
            )
            .unwrap();
            open_as(c, session, "new-screen");
            press["opening"] = json!("new-screen");
        }
        assert_eq!(
            paired_of(c).await.session.transport().connection_id(),
            connection
        );
        let error = c.call("draft_read", press.clone()).unwrap_err();
        pending(&error);
        assert_eq!(tap.sent(Method::DraftDiscard), 1);
        assert_eq!(tap.sent(Method::DraftRead), 0);
        assert_eq!(tap.sent(Method::AgentPromptSubmit), 1);
        assert_eq!(draft_file(&phone), saved);
        assert_eq!(kept(c, session).await, blocked);
        assert_eq!(host.draft(&actor, id).unwrap(), prior);
    }
    // Restore the exact request to verify the client's refusal without reissuing it.
    first.request_id = RequestId::new(0);
    let restored = kr_client::session::ComposedMutation::restored(
        first.clone(),
        window.issued_at_ms.get(),
        window.valid_for_ms.get(),
        paired.session.reach(),
    );
    assert!(matches!(
        paired.session.repeat(&restored).await,
        Err(kr_client::ClientError::Misdirected { repeating: true })
    ));
    assert_eq!(tap.sent(Method::DraftDiscard), 1);
    c.call(
        "session_leave",
        json!({"sessionId":session,"opening":"new-screen"}),
    )
    .unwrap();
    paired.session.transport().close();
    let fresh = on_another_connection(c, &paired.session).await;
    connected(c).await;
    first_sweep_ended(&fresh).await;
    assert_ne!(fresh.session.transport().connection_id(), connection);
    assert_eq!(draft_file(&phone), saved);
    assert_eq!(tap.sent(Method::DraftDiscard), 1);
    open_as(c, session, "after-reconnect");
    press["opening"] = json!("after-reconnect");
    let review = c.call("draft_read", press).unwrap();
    assert_eq!(review["revision"], shown["revision"]);
    assert_eq!(kept_transfer_order(&review), ids);
    let mut lookup = tap.discard_frames.lock().unwrap()[1].clone();
    lookup.request_id = first.request_id;
    assert_eq!(
        kr_cbor::to_canonical_vec(&lookup).unwrap(),
        kr_cbor::to_canonical_vec(&first).unwrap()
    );
    assert_eq!(recorded(), Some(refused));
    assert_eq!(draft_file(&phone), original);
    assert_eq!(kept(c, session).await, shown);
    c.call(
        "session_leave",
        json!({"sessionId":session,"opening":"after-reconnect"}),
    )
    .unwrap();
    open_as(c, session, "back-again");
    assert_eq!(receipt("back-again"), delivered);
    assert_eq!(kept(c, session).await["made"], false);
    assert_retired(&phone, &action);
    let (path, proof) = draft_file(&phone);
    assert_eq!(path, original.0);
    let retired: Value = serde_json::from_slice(&proof).unwrap();
    let previous: Value = serde_json::from_slice(&original.1).unwrap();
    assert_eq!(retired["draftId"], json!(id));
    assert_eq!(retired["delivery"], previous["submission"]["delivery"]);
    assert_eq!(std::fs::read(local).unwrap(), bytes);
    assert_eq!(host.draft(&actor, id).unwrap(), prior);
    assert_eq!(tap.sent(Method::ActionRead), 2);
    assert_eq!(tap.sent(Method::DraftDiscard), 2);
    assert_eq!(tap.sent(Method::DraftRead), 1);
    assert_eq!(tap.sent(Method::AgentPromptSubmit), 1);
    assert_eq!(tap.sent(Method::AgentPromptQueue), 0);
    assert_eq!(upstream.prompts().len(), 1);
    adopted.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn fresh_clear_keeps_a_missing_draft_until_a_separate_edit_or_add_reports_it_gone() {
    let adopted = Adopted::start(2).await;
    let (phone, tap) = phone_for(&adopted).await;
    let c = &phone.companion;
    let paired = paired_of(c).await;
    first_sweep_ended(&paired).await;
    let actor = kr_transport::listener::device_principal(&paired.device_id);
    let service = adopted.host.controller().transfer().service();
    for (index, worker) in adopted.workers.iter().enumerate() {
        let session = worker.session_id;
        clear_screen(c, session);
        let id = made_draft(&bind(c, session, &handed(c)).unwrap());
        let shown = kept(c, session).await;
        let original = draft_file(&phone);
        let params = DraftDiscardParams {
            draft_id: id,
            expected_transfer_ids: Some(kept_transfer_order(&shown)),
            expected_revision: Some(DraftRevision::new(2)),
        };
        service.draft_discard(&actor, &params, None).unwrap();
        assert!(matches!(
            service.draft(&actor, id),
            Err(kr_transfer::TransferError::UnknownDraft { .. })
        ));
        let refusal = c
            .call("draft_end", remove_shown(session, &shown))
            .unwrap_err();
        assert_eq!(refusal["code"], "INVALID_ARGUMENT");
        assert_eq!(tap.sent(Method::DraftDiscard), index + 1);
        assert_eq!(kept(c, session).await, shown);
        assert_eq!(draft_file(&phone), original);
        let (gone, message) = if index == 0 {
            (
                set_text(c, session, "unsent").unwrap_err(),
                companion_tauri::paired_drafts::GONE_FOR_TEXT,
            )
        } else {
            (
                bind(c, session, &handed(c)).unwrap_err(),
                companion_tauri::paired_drafts::GONE,
            )
        };
        assert_eq!(gone["code"], "PERMISSION_DENIED");
        assert_eq!(gone["message"], message);
        assert!(!original.0.try_exists().unwrap());
        assert_eq!(kept(c, session).await["made"], false);
        assert_eq!(tap.sent(Method::DraftDiscard), index + 1);
        assert_eq!(tap.sent(Method::AgentPromptSubmit), 0);
        assert_eq!(tap.sent(Method::AgentPromptQueue), 0);
        no_dispatch(worker);
    }
    assert_eq!(tap.sent(Method::DraftUpdate), 1);
    assert_eq!(tap.sent(Method::AgentDraftAddAttachment), 3);
    adopted.stop().await;
}
