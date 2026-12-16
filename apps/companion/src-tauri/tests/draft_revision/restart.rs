// Lose the first local read after native retirement. Boot a new application on
// the same storage before another read. The controller keeps the real receipt.
use super::*;
use kr_protocol::ids::SessionId;

pub(super) async fn recover(
    phone: Phone,
    tap: &LinkControl,
    paired: Paired,
    session: SessionId,
    method: Method,
    reply: Value,
    delayed: bool,
) {
    let c = &phone.companion;
    let action = &reply["action_id"];
    assert_eq!(tap.sent_actions(method), [action.as_str().unwrap()]);
    let params = |opening: &str| json!({"params":{"action_id":action,"session_id":session},"opening":opening,"pairedDraft":true});
    let leave = |name: &str| {
        c.call("session_leave", json!({"sessionId":session,"opening":name}))
            .unwrap();
    };
    let open = |view: &Companion, name: &str| {
        let state = view
            .call(
                "session_open",
                json!({"sessionId":session,"grantId":null,"opening":name}),
            )
            .unwrap();
        assert_eq!(state["state"], "open");
    };
    assert_eq!(reply["answer_lost"], delayed);
    if delayed {
        leave("current");
        open(c, "later");
        let read = c.call("action_read", params("later")).unwrap();
        assert_eq!(read["receipt"]["action_id"], *action);
        assert_eq!(read["receipt"]["state"], "applied");
    } else {
        assert!(reply["value"].is_object());
    }
    assert_eq!(tap.sent(Method::ActionRead), usize::from(delayed));

    assert_retired(&phone, action);

    // A regular file as the store root makes the real directory read fail.
    let lock = phone.data.path().join("paired-drafts.lock");
    assert!(lock.is_file());
    c.app
        .state::<companion_tauri::AppState>()
        .paired_drafts()
        .keep_at(lock);
    let failed = try_kept(c, session).await.unwrap_err();
    assert_eq!(
        failed["message"],
        companion_tauri::paired_drafts::NEWER_DRAFT
    );
    leave(if delayed { "later" } else { "current" });
    let (boot, next) = stop_after_leave(phone, tap, paired);
    let restarted = boot();
    let c = &restarted.companion;
    support::took_up(c.app.handle()).await;
    connected(c).await;
    first_sweep_ended(&paired_of(c).await).await;
    open(c, "recovered");
    let empty = kept(c, session).await;
    assert_eq!(empty["made"], false);
    assert!(empty["submittedActionId"].is_null());
    assert_eq!(empty.get("submittedLocalId"), Some(&Value::Null));
    assert_eq!(empty["attachments"], json!([]));
    assert_eq!(next.sent(Method::ActionRead), 0);
    assert_retired(&restarted, action);
    let mut absent = params("recovered");
    absent["params"]["action_id"] = json!(kr_ipc::new_uuid());
    let missing = c.call("action_read", absent).unwrap_err();
    assert_eq!(missing["code"], "OUTCOME_UNKNOWN");
    assert_eq!(missing["noPairedProof"], true);
    assert_eq!(next.sent(Method::ActionRead), 0);
    let read = c
        .call("action_read", params("recovered"))
        .expect("paired proof lost after failed read and restart");
    assert_eq!(read["receipt"]["action_id"], *action);
    assert_eq!(read["receipt"]["state"], "applied");
    assert_eq!(read["receipt"]["method"], method.as_str());
    assert_eq!(kept(c, session).await, empty);
    assert_eq!(next.sent(Method::ActionRead), 1);
    assert_eq!(next.sent(method), 0);
    assert_eq!(next.sent(Method::DraftDiscard), 0);
    assert_retired(&restarted, action);
    let fresh = made_draft(&bind(c, session, &handed(c)).unwrap());
    let active = draft_file(&restarted);
    let old = c.call("action_read", params("recovered")).unwrap_err();
    assert_eq!(old["noPairedProof"], true);
    assert_eq!(next.sent(Method::ActionRead), 1);
    assert_eq!(draft_file(&restarted), active);
    assert_eq!(kept(c, session).await["draftId"], json!(fresh));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn submit_direct_after_failed_read_and_restart() {
    check(false, Order::Restart { delayed: false }).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn submit_delayed_after_failed_read_and_restart() {
    check(false, Order::Restart { delayed: true }).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn queue_direct_after_failed_read_and_restart() {
    check(true, Order::Restart { delayed: false }).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn queue_delayed_after_failed_read_and_restart() {
    check(true, Order::Restart { delayed: true }).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn proof_absence_is_distinct_from_an_unreadable_slot_or_a_stale_opening() {
    let adopted = Adopted::start(1).await;
    let session = adopted.workers[0].session_id;
    let (phone, tap) = phone_for(&adopted).await;
    let c = &phone.companion;
    clear_screen(c, session);
    let params = json!({"params":{"action_id":kr_ipc::new_uuid(),"session_id":session},"opening":"clear-review","pairedDraft":true});
    let absent = c.call("action_read", params.clone()).unwrap_err();
    assert_eq!(absent["noPairedProof"], true);
    bind(c, session, &handed(c)).unwrap();
    let (path, legacy) = draft_file(&phone);
    assert_eq!(
        serde_json::from_slice::<Value>(&legacy).unwrap()["version"],
        1
    );
    assert_eq!(
        c.call("action_read", params.clone()).unwrap_err()["noPairedProof"],
        true
    );
    assert_eq!(std::fs::read(&path).unwrap(), legacy);
    std::fs::write(&path, b"{").unwrap();
    let unreadable = c.call("action_read", params.clone()).unwrap_err();
    assert_eq!(unreadable["code"], "OUTCOME_UNKNOWN");
    assert!(unreadable.get("noPairedProof").is_none());
    assert_eq!(std::fs::read(&path).unwrap(), b"{");
    std::fs::write(&path, &legacy).unwrap();
    c.call(
        "session_leave",
        json!({"sessionId":session,"opening":"clear-review"}),
    )
    .unwrap();
    assert!(
        c.call("action_read", params)
            .unwrap_err()
            .get("noPairedProof")
            .is_none()
    );
    assert_eq!(tap.sent(Method::ActionRead), 0);
    assert_eq!(draft_file(&phone).1, legacy);
    adopted.stop().await;
}
