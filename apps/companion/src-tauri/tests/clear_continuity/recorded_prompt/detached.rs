use super::*;
use kr_protocol::error::{ErrorCode, ProtocolError};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Order {
    Direct,
    Before,
    After,
    Restart,
    During,
    DuringBind,
    RefusalFirst,
    InterruptedBind,
    InterruptedBindLive,
    InterruptedBindReadLost,
    InterruptedBindDraftGone,
    InterruptedBindSessionClosed,
    InterruptedBindReadNotServed,
    StoppedBindUnsettled,
    StoppedBindClear,
    StoppedBindRemove,
    LostEdit,
    LostEditRestart,
    LostEditWriteRefused,
    PendingClear,
    Replaced,
    Left,
}

async fn reopen(
    phone: Phone,
    tap: &LinkControl,
    paired: Paired,
    session: SessionId,
) -> (Phone, Arc<LinkControl>, Paired) {
    let (boot, next) = stop_phone(phone, tap, paired, session);
    let restarted = boot();
    let c = &restarted.companion;
    support::took_up(c.app.handle()).await;
    connected(c).await;
    let paired = paired_of(c).await;
    first_sweep_ended(&paired).await;
    clear_screen(c, session);
    (restarted, next, paired)
}

fn check_receipt(c: &Companion, session: SessionId, action: &Value) {
    let reply=c.call("action_read",json!({"params":{"session_id":session,"action_id":action},"opening":"clear-review","pairedDraft":true})).unwrap();
    negative(&reply, action);
}

fn negative(reply: &Value, action: &Value) {
    assert_eq!(reply["receipt"]["action_id"], *action);
    assert!(
        matches!(
            reply["receipt"]["state"].as_str(),
            Some("rejected" | "refused")
        ),
        "expected a terminal negative: {:?}",
        reply["receipt"]["state"]
    );
}

// What a person does when the host lists other files than the phone's copy. Remove names the
// phone's own list and is refused, the host's list is read and shown, and Clear names that list.
// The host refuses the Clear of a draft that a prompt recorded, with its recorded words.
// Returns the host's list as the review showed it and the Clear press on it.
fn read_then_clear(c: &Companion, session: SessionId, own: &Value) -> (Value, Value) {
    assert_eq!(
        c.call("draft_end", own.clone()).unwrap_err()["code"],
        "DRAFT_CONFLICT"
    );
    let review = c.call("draft_read", own.clone()).unwrap();
    assert!(review["localRelease"].is_null());
    assert_eq!(review["draftId"], own["expected"]["draftId"]);
    assert!(!review["revision"].is_null());
    let hosts = remove_shown(session, &review);
    assert_eq!(
        c.call("draft_end", hosts.clone()).unwrap_err()["code"],
        "DRAFT_CONFLICT"
    );
    (review, hosts)
}

async fn check(order: Order) {
    let adopted = Adopted::start(1).await;
    let worker = &adopted.workers[0];
    let session = worker.session_id;
    let upstream = Arc::new(TextOnly::default());
    let instance = worker.register_agent_on(upstream.clone());
    let (phone, tap) = phone_for(&adopted).await;
    let c = &phone.companion;
    let paired = paired_of(c).await;
    first_sweep_ended(&paired).await;
    let opening = if order == Order::Direct {
        "clear-review"
    } else {
        "initial-submit"
    };
    open_as(c, session, opening);
    let actor = kr_transport::listener::device_principal(&paired.device_id);
    let service = adopted.host.controller().transfer().service();
    let id = made_draft(&bind(c, session, &handed(c)).unwrap());
    set_text(c, session, "confirmed").unwrap();
    let first = kept(c, session).await;
    let a = kept_transfer_order(&first)[0];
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
                text: "a separate note".to_owned(),
                attachments: vec![],
            },
            kr_ipc::now_ms(),
        )
        .unwrap()
        .draft;
    let path =
        companion_tauri::drafts::drafts_in(phone.data.path()).join(format!("{}.draft", note.id));
    let words = std::fs::read(&path).unwrap();
    let body = json!({"params":draft_prompt(session,instance,id),"opening":opening,"expected":current_shown(c,session).unwrap()});
    let action = if order == Order::Direct {
        let error = c.call("agent_prompt_submit", body).unwrap_err();
        assert_eq!(error["code"], "INVALID_ARGUMENT");
        assert_eq!(kept(c, session).await, first);
        json!(tap.sent_actions(Method::AgentPromptSubmit)[0])
    } else {
        let gate = Arc::new(tokio::sync::Notify::new());
        *tap.next_prompt_reply.lock().unwrap() = Some(Arc::clone(&gate));
        let sending = c.start_call("agent_prompt_submit", body);
        tap.until_the_host_answers(1, Method::AgentPromptSubmit)
            .await;
        assert!(!sending.is_finished());
        c.app
            .state::<companion_tauri::AppState>()
            .paired_links()
            .lose_connection(session);
        gate.notify_one();
        let reply = tokio::time::timeout(WATCHDOG, sending)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(reply["answer_lost"], true);
        let action = reply["action_id"].clone();
        c.call(
            "session_leave",
            json!({"sessionId":session,"opening":opening}),
        )
        .unwrap();
        clear_screen(c, session);
        assert_eq!(kept(c, session).await["submittedActionId"], action);
        if order == Order::Before {
            check_receipt(c, session, &action);
        }
        action
    };
    assert_eq!(
        tap.sent_actions(Method::AgentPromptSubmit),
        [action.as_str().unwrap()]
    );
    assert_eq!(upstream.0.load(Ordering::SeqCst), 1);
    assert!(service.attachment_handle(&actor, a).unwrap().submitted);
    let extra = handed(c);
    let b: kr_protocol::ids::TransferId =
        serde_json::from_value(extra["transfer_id"].clone()).unwrap();
    assert_ne!(a, b);
    let mut lookup = json!({"params":{"session_id":session,"action_id":action},"opening":"clear-review","pairedDraft":true});
    if matches!(
        order,
        Order::LostEdit | Order::LostEditRestart | Order::LostEditWriteRefused
    ) {
        // The text edit of "I checked; send anyway" reaches the host and its answer is lost.
        tap.lose_only_the_answer_after(tap.sent(Method::DraftUpdate), Method::DraftUpdate);
        let error = set_text(c, session, "changed after the check").unwrap_err();
        assert_eq!(error["code"], "OUTCOME_UNKNOWN");
        let lost: Value = serde_json::from_slice(&draft_file(&phone).1).unwrap();
        assert!(lost["revision"].is_null());
        assert_eq!(lost["submission"]["actionId"], action);
        assert!(lost["submission"]["proof"].is_null());
        // The host commits the edit after the caller was told the connection ended.
        until("the lost text edit committed", || {
            service
                .draft(&actor, id)
                .is_ok_and(|d| d.text == "changed after the check")
        })
        .await;
        let host = service.draft(&actor, id).unwrap();
        let (phone, tap, _paired) = if order == Order::LostEditRestart {
            reopen(phone, &tap, paired, session).await
        } else {
            (phone, tap, paired)
        };
        let c = &phone.companion;
        let mut reads = 1;
        let mut screen = "clear-review";
        if order == Order::LostEditWriteRefused {
            // The write that settles the refusal needs this opening's link. It is lost while
            // the host's answer to the draft read is on its way: the refusal stays held.
            let saved = draft_file(&phone);
            let gate = Arc::new(tokio::sync::Notify::new());
            *tap.next_review_reply.lock().unwrap() = Some(Arc::clone(&gate));
            let reading = c.start_call("action_read", lookup.clone());
            tap.until_the_host_answers(1, Method::DraftRead).await;
            assert!(!reading.is_finished());
            c.app
                .state::<companion_tauri::AppState>()
                .paired_links()
                .lose_connection(session);
            gate.notify_one();
            let held = tokio::time::timeout(WATCHDOG, reading)
                .await
                .unwrap()
                .unwrap()
                .unwrap_err();
            assert_eq!(held["code"], "OUTCOME_UNKNOWN");
            assert_eq!(
                held["heldRefusal"], true,
                "a settle whose write was not made ended the refusal"
            );
            assert_eq!(draft_file(&phone), saved);
            // The lost connection used this opening up: the person leaves the screen and opens
            // the session again under a new opening, and the second read goes by that one.
            c.call(
                "session_leave",
                json!({"sessionId":session,"opening":"clear-review"}),
            )
            .unwrap();
            open_as(c, session, "after-the-loss");
            screen = "after-the-loss";
            lookup["opening"] = json!(screen);
            reads = 2;
        }
        let reply = c.call("action_read", lookup);
        assert!(
            reply.is_ok(),
            "a verified refusal after a lost text answer must end: {reply:?}"
        );
        negative(&reply.unwrap(), &action);
        assert_eq!(tap.sent(Method::ActionRead), reads);
        assert_eq!(tap.sent(Method::DraftRead), reads);
        let after: Value = serde_json::from_slice(&draft_file(&phone).1).unwrap();
        assert!(after.get("submission").is_none());
        assert_eq!(after["version"], 1);
        assert!(!after["revision"].is_null());
        let now = kept(c, session).await;
        assert_eq!(now["revision"], after["revision"]);
        assert_eq!(kept_transfer_order(&now), [a]);
        assert_eq!(service.draft(&actor, id).unwrap(), host);
        assert_eq!(std::fs::read(&path).unwrap(), words);
        // Only the person's own press removes the phone copy, and the host's record stays.
        let mut press = remove_shown(session, &now);
        press["opening"] = json!(screen);
        assert_eq!(
            c.call("draft_end", press.clone()).unwrap_err()["code"],
            "DRAFT_CONFLICT"
        );
        let review = c.call("draft_read", press.clone()).unwrap();
        assert_eq!(review["revision"], now["revision"]);
        assert_eq!(tap.sent(Method::DraftDiscard), 1);
        let discard = tap.discard_frames.lock().unwrap()[0].action_id;
        assert_eq!(
            review["localRelease"],
            json!(discard),
            "a refused prompt after a lost text answer left the phone copy blocked"
        );
        let mut local = press;
        local["localRelease"] = json!(discard);
        c.call("draft_end", local).unwrap();
        assert_eq!(kept(c, session).await["made"], false);
        assert_eq!(service.draft(&actor, id).unwrap(), host);
        assert_eq!(std::fs::read(path).unwrap(), words);
        assert_eq!(
            tap.sent(Method::AgentPromptSubmit),
            usize::from(order != Order::LostEditRestart)
        );
        assert_eq!(upstream.0.load(Ordering::SeqCst), 1);
        adopted.stop().await;
        return;
    }
    // Capture the same checked action on either side of the local revision invalidation.
    let mut binding = None;
    let stopped = matches!(
        order,
        Order::InterruptedBind
            | Order::InterruptedBindLive
            | Order::InterruptedBindReadLost
            | Order::InterruptedBindDraftGone
            | Order::InterruptedBindSessionClosed
            | Order::InterruptedBindReadNotServed
            | Order::StoppedBindUnsettled
            | Order::StoppedBindClear
            | Order::StoppedBindRemove
    );
    if matches!(order, Order::DuringBind | Order::RefusalFirst) || stopped {
        let release = Arc::new(tokio::sync::Notify::new());
        *tap.next_bind_reply.lock().unwrap() = Some(Arc::clone(&release));
        let params = page_bind(session, &extra);
        let add = Method::AgentDraftAddAttachment;
        if stopped {
            // Stop only the caller. The host has already bound the second file.
            let drafts = c.app.state::<companion_tauri::AppState>().paired_drafts();
            let context = paired.clone();
            let target = net_support::on_the_session(&adopted.host, session);
            let request = serde_json::from_value(params).unwrap();
            let task = tokio::spawn(async move { drafts.bind(context, target, request).await });
            tap.until_the_host_answers(2, add).await;
            assert!(!task.is_finished());
            task.abort();
            assert!(task.await.is_err_and(|e| e.is_cancelled()));
            release.notify_one();
            let saved = draft_file(&phone);
            let record: Value = serde_json::from_slice(&saved.1).unwrap();
            assert!(record["revision"].is_null());
            assert_eq!(record["submission"]["actionId"], action);
            let host = service.draft(&actor, id).unwrap();
            assert_eq!(host.attachments.len(), 2);
            let live = matches!(
                order,
                Order::InterruptedBindLive | Order::StoppedBindUnsettled | Order::StoppedBindClear
            );
            let (phone, tap) = if live {
                (phone, tap)
            } else {
                let (phone, tap, _paired) = reopen(phone, &tap, paired, session).await;
                (phone, tap)
            };
            let mut reads = 1;
            if order == Order::InterruptedBindReadLost {
                // The host cannot be read: the verified refusal stays held and says so.
                tap.refuse_request(Some((
                    Method::DraftRead,
                    ProtocolError::new(ErrorCode::OutcomeUnknown, "no final result"),
                )));
                let held = phone
                    .companion
                    .call("action_read", lookup.clone())
                    .unwrap_err();
                tap.refuse_request(None);
                assert_eq!(held["code"], "OUTCOME_UNKNOWN");
                assert_eq!(
                    held["heldRefusal"], true,
                    "the held refusal was not marked for the screen"
                );
                assert!(held["noPairedProof"].is_null());
                // A request the host refuses is not counted among those sent.
                assert_eq!(tap.sent(Method::DraftRead), 0);
                assert_eq!(draft_file(&phone), saved);
                reads = 2;
            }
            let definite = match order {
                // The host holds no such draft: its own words for it.
                Order::InterruptedBindDraftGone => Some(ProtocolError::new(
                    ErrorCode::InvalidArgument,
                    "no draft that this device holds",
                )),
                Order::InterruptedBindSessionClosed => Some(ProtocolError::new(
                    ErrorCode::SessionClosed,
                    "the session has closed",
                )),
                // The host of an earlier build does not list the read.
                Order::InterruptedBindReadNotServed => Some(ProtocolError::new(
                    ErrorCode::PermissionDenied,
                    kr_transport::actor::METHOD_NOT_AVAILABLE,
                )),
                _ => None,
            };
            if let Some(refusal) = definite {
                // A definite answer to the read ends the refusal; it does not hold it for good.
                tap.refuse_request(Some((Method::DraftRead, refusal)));
                let reply = phone.companion.call("action_read", lookup);
                tap.refuse_request(None);
                assert!(
                    reply.is_ok(),
                    "a definite answer to the draft read must end the refusal: {reply:?}"
                );
                negative(&reply.unwrap(), &action);
                assert_eq!(tap.sent(Method::ActionRead), 1);
                // A request the host refuses is not counted among those sent.
                assert_eq!(tap.sent(Method::DraftRead), 0);
                if order == Order::InterruptedBindReadNotServed {
                    // The host keeps the draft and cannot be asked: the record stays as it is.
                    assert_eq!(draft_file(&phone), saved);
                } else {
                    // The host's word that the draft or session is gone is final for the phone's copy.
                    assert_eq!(kept(&phone.companion, session).await["made"], false);
                }
                assert_eq!(service.draft(&actor, id).unwrap(), host);
                assert_eq!(std::fs::read(&path).unwrap(), words);
                assert_eq!(tap.sent(Method::DraftDiscard), 0);
                assert_eq!(upstream.0.load(Ordering::SeqCst), 1);
                adopted.stop().await;
                return;
            }
            let on_disk = || serde_json::from_slice::<Value>(&draft_file(&phone).1).unwrap();
            if order == Order::StoppedBindUnsettled {
                // The refusal was not read: the marker stays and the revision is unknown. That
                // draft is not one the person may release from the phone, whatever list is named.
                let c = &phone.companion;
                let own = remove_shown(session, &kept(c, session).await);
                let (_review, hosts) = read_then_clear(c, session, &own);
                assert_eq!(tap.sent(Method::DraftDiscard), 2);
                let offer = c.call("draft_read", hosts.clone()).unwrap();
                assert!(
                    offer["localRelease"].is_null(),
                    "a draft whose refusal was not read was offered for release"
                );
                let mut local = hosts;
                local["localRelease"] = json!(tap.discard_frames.lock().unwrap()[1].action_id);
                assert_eq!(
                    c.call("draft_end", local).unwrap_err()["code"],
                    "DRAFT_CONFLICT"
                );
                assert_eq!(on_disk(), record);
                assert_eq!(service.draft(&actor, id).unwrap(), host);
                assert_eq!(std::fs::read(&path).unwrap(), words);
                assert_eq!(tap.sent(Method::DraftDiscard), 2);
                assert_eq!(upstream.0.load(Ordering::SeqCst), 1);
                adopted.stop().await;
                return;
            }
            let reply = phone.companion.call("action_read", lookup);
            assert!(
                reply.is_ok(),
                "a verified refusal after a stopped bind must end: {reply:?}"
            );
            negative(&reply.unwrap(), &action);
            // The host lists a file that the stopped bind bound. The refusal ends its association
            // with the prompt. The draft takes no revision and drops no file, and it is marked as
            // apart from the host's list.
            assert_eq!(tap.sent(Method::ActionRead), reads);
            assert_eq!(tap.sent(Method::DraftRead), 1);
            let mut settled = record.clone();
            settled["version"] = json!(1);
            settled["otherFiles"] = json!(true);
            settled.as_object_mut().unwrap().remove("submission");
            assert_eq!(on_disk(), settled);
            assert_eq!(service.draft(&actor, id).unwrap(), host);
            assert_eq!(std::fs::read(&path).unwrap(), words);
            assert_eq!(tap.sent(Method::DraftDiscard), 0);
            if matches!(order, Order::StoppedBindClear | Order::StoppedBindRemove) {
                // Remove names the phone's own list and the host's differs. Clear names the host's
                // reviewed list and the host refuses it with its recorded words. Neither changes
                // the phone's record or the host's draft.
                let c = &phone.companion;
                let own = remove_shown(session, &kept(c, session).await);
                assert!(own["expected"]["revision"].is_null());
                let (review, hosts) = read_then_clear(c, session, &own);
                assert_eq!(kept_transfer_order(&review), [a, b]);
                assert_eq!(tap.sent(Method::DraftDiscard), 2);
                assert_eq!(on_disk(), settled);
                assert_eq!(service.draft(&actor, id).unwrap(), host);
                // The refused Clear offers the one act that is left: remove the phone's copy.
                let offer = c.call("draft_read", hosts.clone()).unwrap();
                let discard = tap.discard_frames.lock().unwrap()[1].action_id;
                assert_eq!(
                    offer["localRelease"],
                    json!(discard),
                    "a draft apart from the host's list had no way off the phone"
                );
                assert_eq!(offer["revision"], review["revision"]);
                assert_eq!(kept_transfer_order(&offer), [a, b]);
                assert_eq!(on_disk(), settled);
                if order == Order::StoppedBindRemove {
                    let mut local = hosts;
                    local["localRelease"] = json!(discard);
                    c.call("draft_end", local).unwrap();
                    assert_eq!(kept(c, session).await["made"], false);
                    assert_eq!(tap.sent(Method::DraftDiscard), 2);
                }
                assert_eq!(service.draft(&actor, id).unwrap(), host);
                assert_eq!(std::fs::read(&path).unwrap(), words);
                assert_eq!(upstream.0.load(Ordering::SeqCst), 1);
                adopted.stop().await;
                return;
            }
            assert_eq!(
                tap.sent(Method::AgentPromptSubmit),
                usize::from(order == Order::InterruptedBindLive)
            );
            assert_eq!(upstream.0.load(Ordering::SeqCst), 1);
            adopted.stop().await;
            return;
        }
        let task = c.start_call(
            "draft_add_attachment",
            json!({"subject":on_session(session),"params":params}),
        );
        tap.until_the_host_answers(2, add).await;
        assert!(!task.is_finished());
        assert!(tap.next_bind_reply.lock().unwrap().is_none());
        let record: Value = serde_json::from_slice(&draft_file(&phone).1).unwrap();
        assert!(record["revision"].is_null());
        assert_eq!(record["submission"]["actionId"], action);
        assert!(record["submission"]["proof"].is_null());
        assert_eq!(service.draft(&actor, id).unwrap().attachments.len(), 2);
        binding = Some((task, release));
    }
    let during = if order == Order::During || binding.is_some() {
        let gate = Arc::new(tokio::sync::Notify::new());
        if order != Order::RefusalFirst {
            *tap.next_action_reply.lock().unwrap() = Some(Arc::clone(&gate));
        }
        let read = c.start_call("action_read", lookup.clone());
        tap.until_the_host_answers(1, Method::ActionRead).await;
        if order != Order::RefusalFirst {
            assert!(!read.is_finished());
        }
        Some((read, gate))
    } else {
        None
    };
    let bound = if let Some((task, release)) = binding {
        assert!(!task.is_finished());
        release.notify_one();
        tokio::time::timeout(WATCHDOG, task)
            .await
            .unwrap()
            .unwrap()
            .unwrap()
    } else {
        bind(c, session, &extra).unwrap()
    };
    assert_eq!(made_draft(&bound), id);
    let current = kept(c, session).await;
    assert_eq!(current["revision"], "4");
    assert_eq!(kept_transfer_order(&current), [a, b]);
    let before = service.draft(&actor, id).unwrap();
    if order == Order::PendingClear {
        let press = remove_shown(session, &current);
        tap.lose_only_the_answer_after(0, Method::DraftDiscard);
        let error = c.call("draft_end", press.clone()).unwrap_err();
        assert_eq!(error["code"], "OUTCOME_UNKNOWN");
        let saved = draft_file(&phone);
        let file: Value = serde_json::from_slice(&saved.1).unwrap();
        assert!(file["discard"].is_object());
        assert_eq!(file["submission"]["actionId"], action);
        check_receipt(c, session, &action);
        assert_eq!(draft_file(&phone), saved);
        assert_eq!(service.draft(&actor, id).unwrap(), before);
        assert_eq!(std::fs::read(path).unwrap(), words);
        assert_eq!(tap.sent(Method::DraftDiscard), 1);
        adopted.stop().await;
        return;
    }
    if matches!(order, Order::Replaced | Order::Left) {
        let gate = Arc::new(tokio::sync::Notify::new());
        *tap.next_action_reply.lock().unwrap() = Some(Arc::clone(&gate));
        let read = c.start_call("action_read", lookup);
        tap.until_the_host_answers(1, Method::ActionRead).await;
        assert!(!read.is_finished());
        let (file, bytes) = draft_file(&phone);
        if order == Order::Replaced {
            let mut saved: Value = serde_json::from_slice(&bytes).unwrap();
            let grant = &mut saved["attachments"][1]["read_grant"];
            assert!(grant.is_object());
            grant["grant_id"] = json!(kr_ipc::new_uuid());
            std::fs::write(&file, serde_json::to_vec(&saved).unwrap()).unwrap();
            assert_ne!(std::fs::read(&file).unwrap(), bytes);
        } else {
            c.call(
                "session_leave",
                json!({"sessionId":session,"opening":"clear-review"}),
            )
            .unwrap();
        }
        let saved = draft_file(&phone);
        gate.notify_one();
        let read = tokio::time::timeout(WATCHDOG, read).await.unwrap().unwrap();
        if order == Order::Replaced {
            negative(&read.unwrap(), &action);
        }
        assert_eq!(draft_file(&phone), saved);
        assert_eq!(service.draft(&actor, id).unwrap(), before);
        assert_eq!(std::fs::read(path).unwrap(), words);
        assert_eq!(tap.sent(Method::DraftDiscard), 0);
        adopted.stop().await;
        return;
    }
    let mut expected: Value = serde_json::from_slice(&draft_file(&phone).1).unwrap();
    if matches!(
        order,
        Order::After | Order::Restart | Order::During | Order::DuringBind
    ) || (order == Order::RefusalFirst && expected.get("submission").is_some())
    {
        assert_eq!(expected["version"], 2);
        assert_eq!(expected["submission"]["actionId"], action);
        assert!(expected["submission"]["proof"].is_null());
        expected.as_object_mut().unwrap().remove("submission");
        expected["version"] = json!(1);
    } else {
        assert!(expected.get("submission").is_none());
    }
    if let Some((read, gate)) = during {
        gate.notify_one();
        negative(
            &tokio::time::timeout(WATCHDOG, read)
                .await
                .unwrap()
                .unwrap()
                .unwrap(),
            &action,
        );
    }
    let (phone, tap, paired) = if order == Order::Restart {
        reopen(phone, &tap, paired, session).await
    } else {
        (phone, tap, paired)
    };
    let c = &phone.companion;
    if matches!(order, Order::After | Order::Restart) {
        check_receipt(c, session, &action);
    }
    assert_eq!(
        tap.sent(Method::ActionRead),
        usize::from(order != Order::Direct)
    );
    assert_eq!(kept(c, session).await, current);
    assert_eq!(service.draft(&actor, id).unwrap(), before);
    assert_eq!(std::fs::read(&path).unwrap(), words);
    let (phone, tap, _paired) = reopen(phone, &tap, paired, session).await;
    let c = &phone.companion;
    assert_eq!(kept(c, session).await, current);
    let press = remove_shown(session, &current);
    assert_eq!(
        c.call("draft_end", press.clone()).unwrap_err()["code"],
        "DRAFT_CONFLICT"
    );
    let review = c.call("draft_read", press.clone()).unwrap();
    assert_eq!(kept_transfer_order(&review), [a, b]);
    assert_eq!(review["revision"], "4");
    assert_eq!(tap.sent(Method::DraftDiscard), 1);
    let discard = tap.discard_frames.lock().unwrap()[0].action_id;
    assert_eq!(
        review["localRelease"],
        json!(discard),
        "recorded refusal left the phone copy blocked"
    );
    let disk: Value = serde_json::from_slice(&draft_file(&phone).1).unwrap();
    assert_eq!(disk, expected);
    let mut local = press;
    local["localRelease"] = json!(discard);
    c.call("draft_end", local).unwrap();
    assert_eq!(tap.sent(Method::DraftRead), 2);
    assert_eq!(tap.sent(Method::DraftDiscard), 1);
    assert_eq!(tap.sent(Method::AgentPromptSubmit), 0);
    assert_eq!(kept(c, session).await["made"], false);
    assert_eq!(service.draft(&actor, id).unwrap(), before);
    assert_eq!(std::fs::read(path).unwrap(), words);
    assert_eq!(upstream.0.load(Ordering::SeqCst), 1);
    adopted.stop().await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_direct_refusal_then_a_bind_preserves_the_host_after_restart() {
    check(Order::Direct).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_verified_refusal_before_a_bind_preserves_the_host_after_restart() {
    check(Order::Before).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_verified_refusal_after_a_bind_releases_only_the_phone_copy() {
    check(Order::After).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_verified_refusal_after_a_bind_and_restart_releases_only_the_phone_copy() {
    check(Order::Restart).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_bind_during_the_receipt_read_keeps_the_current_files_and_allows_review() {
    check(Order::During).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_refusal_cannot_change_a_pending_clear() {
    check(Order::PendingClear).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_refusal_cannot_change_a_replacement_at_the_same_revision() {
    check(Order::Replaced).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_refusal_cannot_change_a_draft_after_leaving_the_opening() {
    check(Order::Left).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_read_started_during_a_bind_releases_only_the_reviewed_phone_copy_after_restart() {
    check(Order::DuringBind).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_refusal_answered_before_the_bind_reply_preserves_new_files_after_restart() {
    check(Order::RefusalFirst).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_stopped_bind_settles_the_refusal_and_keeps_the_draft_unconfirmed_after_restart() {
    check(Order::InterruptedBind).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_stopped_bind_settles_the_refusal_and_keeps_the_draft_unconfirmed() {
    check(Order::InterruptedBindLive).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_stopped_bind_with_an_unreadable_host_holds_the_refusal_and_then_settles_it() {
    check(Order::InterruptedBindReadLost).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_stopped_bind_whose_draft_the_host_answers_is_gone_ends_the_refusal_and_removes_the_phone_copy()
 {
    check(Order::InterruptedBindDraftGone).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_stopped_bind_whose_session_the_host_answers_is_closed_ends_the_refusal_and_removes_the_phone_copy()
 {
    check(Order::InterruptedBindSessionClosed).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_stopped_bind_on_a_host_that_does_not_serve_the_read_ends_the_refusal() {
    check(Order::InterruptedBindReadNotServed).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_refused_clear_of_a_draft_apart_from_the_host_list_offers_removal_from_the_phone() {
    check(Order::StoppedBindClear).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn removing_a_draft_apart_from_the_host_list_after_restart_drops_only_the_phone_copy() {
    check(Order::StoppedBindRemove).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_stopped_bind_whose_refusal_was_not_read_cannot_be_released_from_the_phone() {
    check(Order::StoppedBindUnsettled).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_lost_text_answer_gets_its_revision_from_the_host_and_releases_the_phone_copy() {
    check(Order::LostEdit).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_lost_text_answer_gets_its_revision_from_the_host_after_restart() {
    check(Order::LostEditRestart).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_settle_whose_write_is_not_made_holds_the_refusal_and_then_settles_it() {
    check(Order::LostEditWriteRefused).await;
}
