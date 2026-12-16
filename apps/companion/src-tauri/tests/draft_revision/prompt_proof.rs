// Run through both the Tauri command and the normal paired transport. Only the
// answer changes. The controller's own record remains available for the next read.
use super::*;
use kr_protocol::agent::AgentMutationResult;
use kr_protocol::broker::ActionProvenance;
use kr_protocol::envelope::{ControlFrame, Outcome, ParamsValue};
use kr_protocol::ids::{ActionId, ActorId, AgentBindingRevision, SessionId};
use kr_protocol::receipt::{ActionReadResult, Receipt, ReceiptResponse, ReceiptState};
use kr_protocol::scalars::{Digest256, U64};
use std::sync::Mutex;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Case {
    Malformed,
    Terminal,
    Binding,
    Action,
    Digest,
    GoodReceipt,
    Accepted,
    Generic,
    LateDigest,
    LateAction,
    DirectLeave,
    LateLeave,
    Cleanup,
    LeaveBeforeAnswer,
    EditDuringRead,
}

impl Case {
    fn late(self) -> bool {
        matches!(
            self,
            Self::LateDigest | Self::LateAction | Self::LateLeave | Self::EditDuringRead
        )
    }

    fn intercept(self, control: &LinkControl, actor: ActorId, method: Method) {
        let sent = Mutex::new(None);
        control
            .prompt_filter
            .set(Box::new(move |frame| {
                if let ControlFrame::Mutation(call) = frame
                    && call.method.method() == Some(method)
                {
                    let proof = ReceiptResponse {
                        request_id: call.request_id,
                        receipt: Receipt {
                            action_id: call.action_id,
                            actor_id: actor.clone(),
                            method: call.method.clone(),
                            method_version: call.method_version,
                            revision: U64::new(3),
                            state: ReceiptState::Applied,
                            reason: Nullable::null(),
                            payload_digest: kr_protocol::digest::mutation_digest(call, &actor)
                                .unwrap(),
                            accepted_deadline_ms: Nullable::null(),
                            error: Nullable::null(),
                            error_withheld: false,
                            updated_at_ms: TimestampMs::new(10),
                        },
                    };
                    assert!(sent.lock().unwrap().replace(proof).is_none());
                }
                let ControlFrame::Response(response) = frame else {
                    return None;
                };
                let mut guard = sent.lock().unwrap();
                let proof = guard.as_ref()?;
                if self.late() {
                    let Outcome::Ok(value) = &response.outcome else {
                        return None;
                    };
                    let mut read = value.to_typed::<ActionReadResult>().ok()?;
                    if read.receipt.action_id != proof.receipt.action_id {
                        return None;
                    }
                    assert_eq!(read.receipt.state, ReceiptState::Applied);
                    assert_eq!(read.receipt.payload_digest, proof.receipt.payload_digest);
                    guard.take();
                    match self {
                        Self::LateAction => {
                            read.receipt.action_id = ActionId::new(kr_ipc::new_uuid())
                        }
                        Self::LateDigest | Self::EditDuringRead => {
                            read.receipt.payload_digest = Digest256::from_bytes([0; 32])
                        }
                        _ => return None,
                    }
                    let mut changed = response.clone();
                    changed.outcome = Outcome::Ok(ParamsValue::from_typed(&read).unwrap());
                    return Some(ControlFrame::Response(changed));
                }
                if response.request_id != proof.request_id {
                    return None;
                }
                let mut original = guard.take().unwrap();
                let Outcome::Ok(value) = &response.outcome else {
                    panic!("scripted upstream did not acknowledge")
                };
                let mut confirmed = value.to_typed::<AgentMutationResult>().unwrap();
                assert!(confirmed.provenance.is_authoritative());
                assert_eq!(confirmed.binding_revision, AgentBindingRevision::new(1));
                match self {
                    Self::Malformed | Self::Terminal | Self::Binding => {
                        let mut changed = response.clone();
                        if self == Self::Terminal {
                            confirmed.provenance = ActionProvenance::TerminalInput;
                        }
                        if self == Self::Binding {
                            confirmed.binding_revision = AgentBindingRevision::new(2);
                        }
                        changed.outcome = Outcome::Ok(if self == Self::Malformed {
                            ParamsValue::from_typed(&"invalid acknowledgement").unwrap()
                        } else {
                            ParamsValue::from_typed(&confirmed).unwrap()
                        });
                        return Some(ControlFrame::Response(changed));
                    }
                    Self::Action => original.receipt.action_id = ActionId::new(kr_ipc::new_uuid()),
                    Self::Digest => {
                        original.receipt.payload_digest = Digest256::from_bytes([0; 32])
                    }
                    Self::GoodReceipt => {}
                    Self::Accepted | Self::Generic => {
                        original.receipt.state = ReceiptState::Accepted
                    }
                    _ => return None,
                }
                Some(ControlFrame::Receipt(Box::new(original)))
            }))
            .unwrap_or_else(|_| panic!("one filter per fixture"));
    }
}

// A second file description of this exact lock can exist only while the
// command is in StoreLock::acquire. No delay stands in for that observation.
async fn leave_at_lock(
    phone: &Phone,
    session: SessionId,
    opening: &str,
    release: &tokio::sync::Notify,
) {
    use std::os::unix::fs::MetadataExt as _;
    let lock = std::fs::File::open(phone.data.path().join("paired-drafts.lock")).unwrap();
    kr_flush::lock::try_exclusive(&lock).unwrap();
    let id = lock.metadata().unwrap();
    let handles = || {
        std::fs::read_dir("/proc/self/fd")
            .unwrap()
            .flatten()
            .filter_map(|item| std::fs::metadata(item.path()).ok())
            .filter(|f| f.dev() == id.dev() && f.ino() == id.ino())
            .count()
    };
    assert_eq!(handles(), 1);
    release.notify_one();
    until("the exact file lock has a second opener", || handles() == 2).await;
    let app = phone.companion.app.state::<companion_tauri::AppState>();
    let links = app.paired_links();
    let generation = links.generation();
    assert_eq!(links.opened(), 1);
    links.leave(session, opening);
    assert_eq!(links.opened(), 0);
    assert_eq!(links.generation(), generation);
    kr_flush::lock::release(&lock).unwrap();
}

pub(super) struct Press<'a> {
    pub phone: &'a Phone,
    pub control: &'a LinkControl,
    pub actor: ActorId,
    pub session: SessionId,
    pub method: Method,
    pub command: &'a str,
    pub initial: &'a [u8],
}

impl Press<'_> {
    pub(super) async fn exercise(&self, case: Case, body: Value) {
        let phone = self.phone;
        let c = &phone.companion;
        let control = self.control;
        let session = self.session;
        let method = self.method;
        case.intercept(control, self.actor.clone(), method);
        let pause = Arc::new(tokio::sync::Notify::new());
        *control.next_prompt_reply.lock().unwrap() = Some(Arc::clone(&pause));
        let sending = c.start_call(self.command, body);
        control.until_the_host_answers(1, method).await;
        assert!(!sending.is_finished());
        let action = check_marker(phone, self.initial, method);
        let (path, marked) = draft_file(phone);
        assert_eq!(control.sent_actions(method), [action.as_str().unwrap()]);
        let params = |opening: &str| json!({"params":{"session_id":session,"action_id":action},"opening":opening,"pairedDraft":true});
        let lock = phone.data.path().join("paired-drafts.lock");
        if case == Case::DirectLeave {
            leave_at_lock(phone, session, "current", &pause).await;
        } else {
            if case == Case::LeaveBeforeAnswer {
                c.call(
                    "session_leave",
                    json!({"sessionId":session,"opening":"current"}),
                )
                .unwrap();
                assert!(!sending.is_finished());
                assert_eq!(std::fs::read(&path).unwrap(), marked);
            }
            if case.late() {
                c.app
                    .state::<companion_tauri::AppState>()
                    .paired_links()
                    .lose_connection(session);
            }
            if case == Case::Cleanup {
                std::fs::rename(&lock, lock.with_extension("saved")).unwrap();
                std::fs::create_dir(&lock).unwrap();
            }
            pause.notify_one();
        }
        let reply = tokio::time::timeout(WATCHDOG, sending)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let unknown = json!({"action_id":action,"answer_lost":true,"value":null,"receipt":null});
        match case {
            Case::GoodReceipt => {
                assert_eq!(reply["receipt"]["state"], "applied");
                assert_eq!(reply["action_id"], action);
                assert_eq!(reply["answer_lost"], false);
                assert_retired(phone, &action);
                assert_eq!(kept(c, session).await["made"], false);
                return;
            }
            Case::Accepted | Case::Generic => {
                assert_eq!(reply["receipt"]["state"], "accepted");
                assert_eq!(reply["action_id"], action);
                assert_eq!(reply["answer_lost"], false);
            }
            Case::DirectLeave | Case::Cleanup | Case::LeaveBeforeAnswer => {
                assert!(reply["value"].is_object());
                assert_eq!(reply["answer_lost"], false);
                assert_eq!(
                    std::fs::read(&path).ok().as_deref(),
                    Some(marked.as_slice()),
                    "obsolete worker removed a draft"
                );
                assert_eq!(reply["action_id"], action, "verified result lost its id");
                if case == Case::Cleanup {
                    std::fs::remove_dir(&lock).unwrap();
                    std::fs::rename(lock.with_extension("saved"), &lock).unwrap();
                }
            }
            _ => {
                assert_eq!(std::fs::read(&path).unwrap(), marked);
                assert_eq!(reply, unknown, "unverified command result");
            }
        }
        let open = |name: &str| {
            let status = c
                .call(
                    "session_open",
                    json!({"sessionId":session,"grantId":null,"opening":name}),
                )
                .unwrap();
            assert_eq!(status["state"], "open");
        };
        let mut opening = "current";
        if case.late() {
            c.call(
                "session_leave",
                json!({"sessionId":session,"opening":"current"}),
            )
            .unwrap();
            open("later");
            opening = "later";
            let held = Arc::new(tokio::sync::Notify::new());
            *control.next_action_reply.lock().unwrap() = Some(Arc::clone(&held));
            let reading = c.start_call("action_read", params(opening));
            control.until_the_host_answers(1, Method::ActionRead).await;
            assert!(!reading.is_finished());
            if case == Case::EditDuringRead {
                // The old proof was present at the read, but the edit has now replaced it.
                let next = set_text(c, session, "new note").unwrap();
                assert_eq!(next["revision"], "4");
                let changed = std::fs::read(&path).unwrap();
                assert_ne!(changed, marked);
                assert!(kept(c, session).await["submittedActionId"].is_null());
                held.notify_one();
                let error = tokio::time::timeout(WATCHDOG, reading)
                    .await
                    .unwrap()
                    .unwrap()
                    .expect_err("a stale answer must still be verified");
                assert_eq!(error["code"], "OUTCOME_UNKNOWN");
                assert_eq!(error["retry"], "outcome_unknown");
                assert_eq!(std::fs::read(&path).unwrap(), changed);
                assert_eq!(control.sent(Method::ActionRead), 1);
                return;
            }
            if case == Case::LateLeave {
                leave_at_lock(phone, session, opening, &held).await;
            } else {
                held.notify_one();
            }
            let read = tokio::time::timeout(WATCHDOG, reading)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                std::fs::read(&path).ok().as_deref(),
                Some(marked.as_slice()),
                "obsolete receipt reader removed a draft"
            );
            if case == Case::LateLeave {
                let good = read.unwrap();
                assert_eq!(good["receipt"]["state"], "applied");
                assert_eq!(good["receipt"]["action_id"], action);
            } else {
                let error = read.expect_err("unverified receipt escaped");
                assert_eq!(error["code"], "OUTCOME_UNKNOWN");
                assert_eq!(error["retry"], "outcome_unknown");
            }
        }
        if matches!(
            case,
            Case::DirectLeave | Case::LateLeave | Case::LeaveBeforeAnswer
        ) {
            open("replacement");
            opening = "replacement";
        }
        assert_eq!(std::fs::read(&path).unwrap(), marked);
        assert_eq!(kept(c, session).await["submittedActionId"], action);
        if case == Case::Generic {
            let mut generic = params(opening);
            generic["pairedDraft"] = json!(false);
            let ordinary = c.call("action_read", generic).unwrap();
            assert_eq!(ordinary["receipt"]["state"], "applied");
            assert_eq!(ordinary["receipt"]["action_id"], action);
            assert_eq!(std::fs::read(&path).unwrap(), marked);
            assert_eq!(kept(c, session).await["submittedActionId"], action);
            assert_eq!(control.sent(Method::ActionRead), 1);
        }
        let proof = c.call("action_read", params(opening)).unwrap();
        assert_eq!(proof["receipt"]["state"], "applied");
        assert_eq!(proof["receipt"]["action_id"], action);
        assert_eq!(proof["receipt"]["method"], method.as_str());
        assert_retired(phone, &action);
        assert_eq!(kept(c, session).await["made"], false);
        assert_eq!(
            control.sent(Method::ActionRead),
            1 + usize::from(case.late()) + usize::from(case == Case::Generic)
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn submit_malformed() {
    check(false, Order::Proof(Case::Malformed)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn queue_malformed() {
    check(true, Order::Proof(Case::Malformed)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn submit_terminal() {
    check(false, Order::Proof(Case::Terminal)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn queue_terminal() {
    check(true, Order::Proof(Case::Terminal)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn submit_binding() {
    check(false, Order::Proof(Case::Binding)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn queue_binding() {
    check(true, Order::Proof(Case::Binding)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn submit_wrong_action() {
    check(false, Order::Proof(Case::Action)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn queue_wrong_action() {
    check(true, Order::Proof(Case::Action)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn submit_wrong_digest() {
    check(false, Order::Proof(Case::Digest)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn queue_wrong_digest() {
    check(true, Order::Proof(Case::Digest)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn submit_valid_receipt() {
    check(false, Order::Proof(Case::GoodReceipt)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn queue_valid_receipt() {
    check(true, Order::Proof(Case::GoodReceipt)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn submit_pending() {
    check(false, Order::Proof(Case::Accepted)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn queue_pending() {
    check(true, Order::Proof(Case::Accepted)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn submit_late_digest() {
    check(false, Order::Proof(Case::LateDigest)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn queue_late_digest() {
    check(true, Order::Proof(Case::LateDigest)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn submit_late_action() {
    check(false, Order::Proof(Case::LateAction)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn queue_late_action() {
    check(true, Order::Proof(Case::LateAction)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn submit_direct_leave() {
    check(false, Order::Proof(Case::DirectLeave)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn queue_direct_leave() {
    check(true, Order::Proof(Case::DirectLeave)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn submit_late_leave() {
    check(false, Order::Proof(Case::LateLeave)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn queue_late_leave() {
    check(true, Order::Proof(Case::LateLeave)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn submit_cleanup() {
    check(false, Order::Proof(Case::Cleanup)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn queue_cleanup() {
    check(true, Order::Proof(Case::Cleanup)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn submit_leave_before_answer() {
    check(false, Order::Proof(Case::LeaveBeforeAnswer)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn queue_leave_before_answer() {
    check(true, Order::Proof(Case::LeaveBeforeAnswer)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn submit_bad_receipt_across_edit() {
    check(false, Order::Proof(Case::EditDuringRead)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn generic_receipt_does_not_retire_a_paired_draft() {
    check(false, Order::Proof(Case::Generic)).await;
}
