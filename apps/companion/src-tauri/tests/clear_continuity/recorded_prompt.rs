// The worker refuses draft prompts. Its controller has already recorded the
// draft, so a checked Clear and a stale list have different host responses.
use super::*;
mod detached;
use kr_protocol::envelope::{ControlFrame, Outcome};
use kr_worker::broker::{
    BrokerError, PendingTransmission, UpstreamBody, UpstreamDispatch, UpstreamRequest,
};
use std::sync::Mutex;

#[derive(Debug, Default)]
struct TextOnly(AtomicUsize);

impl UpstreamDispatch for TextOnly {
    fn admit(&self, request: &UpstreamRequest) -> Result<(), BrokerError> {
        assert!(matches!(
            &request.body,
            UpstreamBody::Prompt { draft: Some(_), .. }
        ));
        self.0.fetch_add(1, Ordering::SeqCst);
        Err(BrokerError::invalid("this connection carries text only"))
    }

    fn submit(&self, _: &UpstreamRequest) -> Result<PendingTransmission, BrokerError> {
        panic!("the worker rejected the draft before dispatch")
    }
}

const RECORDED: &str = "a prompt sent this draft to a session, so it is kept as the record of what the session was sent";

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn remove_from_phone_leaves_the_host_copy_and_asks_the_host_nothing() {
    removal(Mode::Local).await;
}

/// The press for Remove from phone: the session, the draft and the marker's action as shown, never a
/// review or a link.
pub(super) fn local_press(press: &Value, shown: &Value) -> Value {
    json!({"sessionId":press["sessionId"],"expected":press["expected"],"marker":shown["submittedActionId"]})
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Local,
    Generic,
}

async fn removal(mode: Mode) {
    let adopted = Adopted::start(1).await;
    let worker = &adopted.workers[0];
    let session = worker.session_id;
    let upstream = Arc::new(TextOnly::default());
    let instance = worker.register_agent_on(upstream.clone());
    let (phone, tap) = phone_for(&adopted).await;
    let c = &phone.companion;
    let paired = paired_of(c).await;
    first_sweep_ended(&paired).await;
    clear_screen(c, session);
    let actor = kr_transport::listener::device_principal(&paired.device_id);
    let service = adopted.host.controller().transfer().service();
    let id = made_draft(&bind(c, session, &handed(c)).unwrap());
    let _ = set_text(c, session, "confirmed").unwrap();
    let shown = kept(c, session).await;
    let press = remove_shown(session, &shown);
    let body = json!({"params":draft_prompt(session,instance,id),"opening":"clear-review","expected":press["expected"]});
    let result = c.call("agent_prompt_submit", body).unwrap_err();
    assert_eq!(result["code"], "INVALID_ARGUMENT");
    assert_eq!(tap.sent(Method::AgentPromptSubmit), 1);
    assert_eq!(upstream.0.load(Ordering::SeqCst), 1);
    let before = service.draft(&actor, id).unwrap();
    let transfer = kept_transfer_order(&shown)[0];
    assert!(
        service
            .attachment_handle(&actor, transfer)
            .unwrap()
            .submitted
    );
    assert_eq!(kept(c, session).await, shown);
    let bytes = draft_file(&phone);
    let seen = Arc::new(Mutex::new(None));
    let record = Arc::clone(&seen);
    let request_id = Mutex::new(None);
    tap.prompt_filter
        .set(Box::new(move |frame| {
            match frame {
                ControlFrame::Mutation(call)
                    if call.method.method() == Some(Method::DraftDiscard) =>
                {
                    *request_id.lock().unwrap() = Some(call.request_id);
                }
                ControlFrame::Response(answer)
                    if *request_id.lock().unwrap() == Some(answer.request_id) =>
                {
                    if let Outcome::Error(error) = &answer.outcome {
                        *record.lock().unwrap() = Some((error.code, error.message.clone()));
                        if mode == Mode::Generic {
                            // Change only the answer to the checked discard. A refusal
                            // before dispatch does not exercise the host conflict path.
                            let mut changed = answer.clone();
                            let mut other = error.clone();
                            other.message.push('.');
                            changed.outcome = Outcome::Error(other);
                            return Some(ControlFrame::Response(changed));
                        }
                    }
                }
                _ => {}
            }
            None
        }))
        .unwrap_or_else(|_| panic!("one probe per phone"));
    if mode == Mode::Generic {
        let conflict = c.call("draft_end", press.clone()).unwrap_err();
        assert_eq!(conflict["code"], "DRAFT_CONFLICT");
        assert_eq!(
            *seen.lock().unwrap(),
            Some((ErrorCode::DraftConflict, RECORDED.to_owned()))
        );
        let list = c.call("draft_read", press.clone()).unwrap();
        assert_eq!(list["revision"], shown["revision"]);
        assert!(list.get("localRelease").is_none());
        assert_eq!(tap.sent(Method::DraftDiscard), 1);
        assert_eq!(tap.sent(Method::DraftRead), 1);
        assert_eq!(draft_file(&phone), bytes);
        assert_eq!(service.draft(&actor, id).unwrap(), before);
        // The host's words decide nothing about the person's own press.
        c.call("draft_remove_local", local_press(&press, &shown))
            .unwrap();
        assert_eq!(tap.sent(Method::DraftDiscard), 1);
        assert_eq!(tap.sent(Method::DraftRead), 1);
        assert_eq!(kept(c, session).await["made"], false);
        assert_eq!(service.draft(&actor, id).unwrap(), before);
        adopted.stop().await;
        return;
    }
    let refusal = c.call("draft_end", press.clone()).unwrap_err();
    let wire = seen.lock().unwrap().clone();
    println!("controller response {wire:?} local {refusal}");
    assert_eq!(refusal["code"], "DRAFT_CONFLICT");
    assert_eq!(tap.sent(Method::DraftDiscard), 1);
    let sent = tap.discard_frames.lock().unwrap()[0].clone();
    let digest = kr_protocol::digest::mutation_digest(&sent, &actor).unwrap();
    let row = service
        .retained_action(&actor, sent.action_id.get(), "draft.discard", digest)
        .unwrap();
    println!("transfer record {row:?}");
    let review = c.call("draft_read", press.clone()).unwrap();
    assert_eq!(review["revision"], shown["revision"]);
    assert_eq!(kept_transfer_order(&review), [transfer]);
    assert_eq!(tap.sent(Method::DraftRead), 1);
    assert_eq!(draft_file(&phone), bytes);
    assert_eq!(service.draft(&actor, id).unwrap(), before);
    assert!(
        matches!(row,Some(kr_transfer::RetainedOutcome::Error{code:ErrorCode::DraftConflict,detail}) if detail==RECORDED)
    );
    assert_eq!(wire, Some((ErrorCode::DraftConflict, RECORDED.to_owned())));
    assert!(
        review.get("localRelease").is_none(),
        "a review offers no removal of the phone's copy"
    );
    let local = local_press(&press, &shown);
    // A press that names another revision than the one kept removes nothing.
    let mut stale = local.clone();
    stale["expected"]["revision"] = Value::Null;
    assert!(c.call("draft_remove_local", stale).is_err());
    assert_eq!(draft_file(&phone), bytes);
    c.call("draft_remove_local", local.clone()).unwrap();
    // The press asks the host for nothing: no read and no second discard.
    assert_eq!(tap.sent(Method::DraftRead), 1);
    assert_eq!(tap.sent(Method::DraftDiscard), 1);
    assert_eq!(kept(c, session).await["made"], false);
    assert!(!bytes.0.exists());
    assert_eq!(service.draft(&actor, id).unwrap(), before);
    assert!(
        service
            .attachment_handle(&actor, transfer)
            .unwrap()
            .submitted
    );
    // A press for a draft that is no longer kept leaves nothing to remove.
    c.call("draft_remove_local", local).unwrap();
    assert_eq!(tap.sent(Method::DraftDiscard), 1);
    adopted.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_conflict_in_other_words_leaves_the_same_press_to_the_person() {
    removal(Mode::Generic).await;
}
