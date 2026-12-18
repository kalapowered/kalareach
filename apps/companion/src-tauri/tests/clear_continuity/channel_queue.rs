use super::*;
use kr_protocol::broker::{
    InstanceCapabilityIdentity, InstanceCapabilityRecord, InstanceCapabilityState,
    InstanceEvidenceSource, InstanceInvalidation,
};
use kr_protocol::ids::{AgentTurnId, CapabilityId, CapabilityRevision};
use kr_worker::broker::{
    BrokerError, PendingTransmission, UpstreamBody, UpstreamDispatch, UpstreamRequest,
};

// Match the channel's refusal at admission and its lack of acknowledgement after a write.
// The worker's channel tests exercise the transport. This case covers the paired phone.
#[derive(Debug, Default)]
struct Channel {
    rejected: AtomicUsize,
    writes: AtomicUsize,
}

impl UpstreamDispatch for Channel {
    fn admit(&self, request: &UpstreamRequest) -> Result<(), BrokerError> {
        match &request.body {
            UpstreamBody::Prompt { draft: Some(_), .. } => {
                self.rejected.fetch_add(1, Ordering::SeqCst);
                Err(BrokerError::UnsupportedCapability {
                    detail:
                        "This channel accepts text only. It cannot send a draft or attachments."
                            .to_owned(),
                })
            }
            UpstreamBody::Prompt {
                draft: None,
                text,
                attachments,
                ..
            } => {
                assert_eq!(text.as_deref(), Some("Check this report."));
                assert!(attachments.is_empty());
                Ok(())
            }
            _ => panic!("unexpected operation"),
        }
    }

    fn submit(&self, request: &UpstreamRequest) -> Result<PendingTransmission, BrokerError> {
        assert!(matches!(
            &request.body,
            UpstreamBody::Prompt { draft: None, .. }
        ));
        self.writes.fetch_add(1, Ordering::SeqCst);
        Ok(PendingTransmission::settled(Err(BrokerError::ChannelEnd {
            detail: "The channel confirms no delivery.".to_owned(),
        })))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn rejects_a_channel_draft_then_queues_the_text_once() {
    let adopted = Adopted::start(1).await;
    let worker = &adopted.workers[0];
    let session = worker.session_id;
    let channel = Arc::new(Channel::default());
    let instance = worker.register_agent_on(channel.clone());
    worker
        .service
        .broker()
        .record_capability(InstanceCapabilityRecord {
            capability_id: CapabilityId::new("agent.prompt.queue").unwrap(),
            capability_version: "1".to_owned(),
            application_instance_id: instance,
            identity: InstanceCapabilityIdentity::default(),
            revision: CapabilityRevision::new(1),
            state: InstanceCapabilityState::QualifiedAvailable,
            source: InstanceEvidenceSource::HostProbe,
            invalidated_by: [InstanceInvalidation::BindingChanged].into_iter().collect(),
            disabled_reason: Nullable::null(),
            observed_at: TimestampMs::new(1),
        })
        .unwrap();
    worker
        .service
        .broker()
        .set_turn(instance, Some(AgentTurnId::new("turn-1").unwrap()))
        .unwrap();
    let (phone, tap) = phone_for(&adopted).await;
    let c = &phone.companion;
    let paired = paired_of(c).await;
    first_sweep_ended(&paired).await;
    clear_screen(c, session);
    let actor = kr_transport::listener::device_principal(&paired.device_id);
    let service = adopted.host.controller().transfer().service();
    let id = made_draft(&bind(c, session, &handed(c)).unwrap());
    let _ = set_text(c, session, "Check this report.").unwrap();
    let shown = kept(c, session).await;
    let press = remove_shown(session, &shown);
    let mut params = draft_prompt(session, instance, id);
    let body = json!({"params":params, "opening":"clear-review", "expected":press["expected"],
        "localId":format!("local:{session}:1-ipc")});
    let refusal = c.call("agent_prompt_queue", body).unwrap_err();
    assert_eq!(refusal["code"], "UNSUPPORTED_CAPABILITY");
    assert_eq!(refusal["retry"], "configuration_change");
    assert_eq!(refusal["user_action"], "update");
    assert_eq!(channel.rejected.load(Ordering::SeqCst), 1);
    assert_eq!(channel.writes.load(Ordering::SeqCst), 0);
    let before = service.draft(&actor, id).unwrap();
    assert_eq!(shown, kept(c, session).await);
    let transfer = kept_transfer_order(&shown)[0];
    assert!(
        service
            .attachment_handle(&actor, transfer)
            .unwrap()
            .submitted
    );
    assert_eq!(
        c.call("draft_end", press.clone()).unwrap_err()["code"],
        "DRAFT_CONFLICT"
    );
    let review = c.call("draft_read", press.clone()).unwrap();
    assert_eq!(review["revision"], shown["revision"]);
    assert_eq!(kept_transfer_order(&review), [transfer]);
    assert!(review.get("localRelease").is_none());
    // Remove from phone is a press of its own: it needs no review and asks the host nothing.
    c.call(
        "draft_remove_local",
        json!({"sessionId":press["sessionId"],"expected":press["expected"],"marker":shown["submittedActionId"]}),
    )
    .unwrap();
    assert_eq!(tap.sent(Method::DraftDiscard), 1);
    assert_eq!(tap.sent(Method::DraftRead), 1);
    assert_eq!(kept(c, session).await["made"], false);
    assert_eq!(service.draft(&actor, id).unwrap(), before);
    params["draft_id"] = Value::Null;
    params["text"] = json!("Check this report.");
    let result = c.call(
        "agent_prompt_queue",
        json!({"params":params,"opening":"clear-review"}),
    );
    assert_eq!(channel.writes.load(Ordering::SeqCst), 1);
    assert_eq!(tap.sent(Method::AgentPromptSubmit), 0);
    assert_eq!(tap.sent(Method::AgentPromptQueue), 2);
    assert_eq!(service.draft(&actor, id).unwrap(), before);
    let status = result.unwrap();
    assert!(status["action_id"].is_string());
    assert_eq!(status["answer_lost"], false);
    assert!(status["value"].is_null());
    assert!(status["receipt"].is_null());
    adopted.stop().await;
}
