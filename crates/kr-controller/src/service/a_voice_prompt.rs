//! A prompt composed and sent by voice: a spoken "tell session N to ...", read back whole, and a
//! spoken "send it to session N", carried out by the session's worker the way that device's own
//! typed prompt is carried.
//!
//! The daemon is the real one: its own grant store, its own device directory, its own voice
//! service with the product grammar, and a worker that speaks the worker's protocol. The worker is
//! the double the other service tests use; it keeps every frame it is forwarded and every agent
//! read it answers, so what reached it is read from there.

use std::sync::Arc;

use kr_crypto::keys::AuthorisationKeyPair;
use kr_protocol::agent::AgentPromptParams;
use kr_protocol::envelope::MutationRequest;
use kr_protocol::error::ErrorCode;
use kr_protocol::ids::{AgentBindingRevision, VoiceSessionId};
use kr_protocol::method::Method;
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::{Nullable, U64};
use kr_protocol::voice::{
    FragmentText, TranscriptFragment, VoiceAction, VoiceDelegateParams, VoiceDelegateResult,
    VoiceDelegationId, VoiceDelegationOutcome, VoiceRefusal, VoiceStopParams,
};

use super::a_delegation_that_is_asked_again::{ask, call_over_for, voice_mutation_of};
use super::a_floor_owed_its_record::until;
use super::a_read_that_meets_a_worker_on_its_way_out::{Scripted, ScriptedAgents, scripted};
use super::a_voice_close::under_a_ceiling_of;
use super::a_voice_grant_on_the_floor::paired_signing_as;
use super::one_barrier_for_every_restriction::{owed, revision};
use super::voice_actions::VoiceBudgets;
use crate::service::Controller;
use crate::service::net::devices::DeviceRecord;

/// Where the composition is said on the call's timeline, in milliseconds.
const COMPOSE_AT: u64 = 1_000;
/// Where a confirmation is said: long after the read-back of any draft here could have ended.
const CONFIRM_AT: u64 = 20_000;

/// A daemon with a live session behind a worker double that runs one agent, a paired device that
/// may prompt it, and a call that device holds, whose voice grant may compose and send a prompt.
struct Talk {
    script: Arc<Scripted>,
    world: super::a_close_a_worker_never_answers::Silent,
    controller: Arc<Controller>,
    device: DeviceRecord,
    voice_session_id: VoiceSessionId,
    number: u64,
}

impl Talk {
    async fn start() -> Self {
        Self::on(
            ScriptedAgents::one(),
            &[VoiceAction::ComposePrompt, VoiceAction::SubmitPrompt],
            &[ActionRight::SessionView, ActionRight::AgentPrompt],
        )
        .await
    }

    /// The same, for a worker whose agents are `agents`, a call whose voice grant permits
    /// `actions` and a device whose own grant carries `rights`.
    async fn on(agents: ScriptedAgents, actions: &[VoiceAction], rights: &[ActionRight]) -> Self {
        let script = Scripted::new();
        script.has_agents(agents);
        script.accepts_prompts(true);
        script.refuses_prompts_validated_under_an_older_revision();
        let world = scripted(&script).await;
        let controller = Arc::clone(&world.controller);
        let key = AuthorisationKeyPair::generate().expect("an identity key");
        let device = paired_signing_as(&controller, 62, *key.public(), rights, None);
        let voice_session_id = call_over_for(
            &controller,
            device.device_id,
            world.session_id,
            actions,
            600,
        )
        .await;
        let number = controller
            .voice_session_number(world.session_id)
            .await
            .expect("the registry reads")
            .expect("the session has a number");
        Self {
            script,
            world,
            controller,
            device,
            voice_session_id,
            number,
        }
    }

    /// What the device says at `offset_ms`, as one fragment.
    fn saying(&self, name: &str, offset_ms: u64, words: &str) -> MutationRequest {
        let params = VoiceDelegateParams {
            voice_session_id: self.voice_session_id,
            delegation_id: VoiceDelegationId::new(name).expect("a delegation"),
            offset_ms: U64::new(offset_ms),
            fragments: vec![TranscriptFragment {
                start_ms: U64::new(offset_ms),
                end_ms: U64::new(offset_ms),
                text: FragmentText::new(words).expect("a fragment"),
            }],
            confirmation: Nullable::null(),
        };
        voice_mutation_of(Method::VoiceDelegate, self.world.environment_id, &params)
    }

    /// The device's request to compose a prompt of `text` for the session.
    fn composing(&self, name: &str, text: &str) -> MutationRequest {
        self.saying(
            name,
            COMPOSE_AT,
            &format!("Tell session {} to {text}.", self.number),
        )
    }

    /// The device's confirmation, naming the session.
    fn confirming(&self, name: &str, offset_ms: u64) -> MutationRequest {
        self.saying(
            name,
            offset_ms,
            &format!("Send it to session {}.", self.number),
        )
    }

    /// What the host answers a delegation the device submits.
    async fn submit(
        &self,
        mutation: &MutationRequest,
    ) -> crate::error::Result<VoiceDelegateResult> {
        ask(
            &self.controller,
            &self.device.principal(),
            self.device.device_id,
            mutation,
        )
        .await
        .map(|answer| answer.to_typed().expect("a delegation result"))
    }

    /// The prompts the worker was forwarded.
    fn prompts(&self) -> Vec<kr_protocol::local::ForwardedMutation> {
        self.script
            .forwarded()
            .into_iter()
            .filter(|forwarded| forwarded.mutation.method == Method::AgentPromptSubmit.into())
            .collect()
    }

    /// The grant the call runs under.
    fn voice_grant_id(&self) -> kr_protocol::ids::GrantId {
        self.controller
            .sharing()
            .grants()
            .records_for_device(self.device.device_id)
            .expect("the store reads")
            .into_iter()
            .map(|record| record.grant)
            .find(|grant| grant.permits(ActionRight::VoiceUse) && grant.parent_grant_id.0.is_some())
            .expect("the call's own voice grant")
            .grant_id
    }

    /// Stops the call, as the device does.
    async fn stop(&self) {
        self.controller
            .voice()
            .coordinator()
            .stop(
                self.device.device_id,
                &VoiceStopParams {
                    voice_session_id: self.voice_session_id,
                },
                kr_ipc::now_ms().get(),
            )
            .await
            .expect("the call is stopped");
    }

    /// What the host kept under the claim of `mutation`, as bytes: nothing when it kept none.
    fn kept(&self, mutation: &MutationRequest) -> Vec<u8> {
        let actor_id = self.device.principal();
        let digest = kr_protocol::digest::mutation_digest(mutation, &actor_id).expect("a digest");
        match self
            .controller
            .sharing()
            .grants()
            .recorded_action(&actor_id, mutation.action_id, &digest)
            .expect("the store reads")
        {
            Some(crate::grants::ActionRecord::Answered { result, .. }) => result,
            _ => Vec::new(),
        }
    }

    /// The refusal the host kept under the claim of `mutation`: nothing when it kept none.
    fn kept_refusal(&self, mutation: &MutationRequest) -> Option<(ErrorCode, String)> {
        let actor_id = self.device.principal();
        let digest = kr_protocol::digest::mutation_digest(mutation, &actor_id).expect("a digest");
        match self
            .controller
            .sharing()
            .grants()
            .recorded_action(&actor_id, mutation.action_id, &digest)
            .expect("the store reads")
        {
            Some(crate::grants::ActionRecord::Refused { code, detail }) => Some((code, detail)),
            _ => None,
        }
    }

    /// Composes a prompt of `text` and checks that it was held and read back.
    async fn composes(&self, name: &str, text: &str) -> MutationRequest {
        let composing = self.composing(name, text);
        let composed = self
            .submit(&composing)
            .await
            .expect("the composition is answered");
        assert_eq!(
            performed(&composed),
            format!("Draft for session {}: {text} End of draft.", self.number),
            "{composed:?}"
        );
        composing
    }
}

/// The words a delegation was told as done, or nothing when it was not.
fn performed(result: &VoiceDelegateResult) -> String {
    match &result.outcome {
        VoiceDelegationOutcome::Performed { summary, .. } => summary.clone(),
        _ => String::new(),
    }
}

/// The reason and the words of a refusal, and nothing when the outcome is not one.
fn refused_with(result: &VoiceDelegateResult) -> (Option<VoiceRefusal>, String) {
    match &result.outcome {
        VoiceDelegationOutcome::Refused { reason, message } => (Some(*reason), message.clone()),
        _ => (None, String::new()),
    }
}

/// Whether `haystack` holds `needle`.
fn holds(haystack: &[u8], needle: &str) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle.as_bytes())
}

/// KR-REQ-15.21: a prompt said to be composed is read from the session's agent, written nowhere and
/// forwarded to no worker, and what the host keeps of the delegation holds none of the words. The
/// person is told the draft, whole; the agent is asked what it is, and the answer names the
/// instance and the binding revision the draft is bound to.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_spoken_prompt_is_composed_from_a_read_of_the_agent_and_forwards_nothing() {
    let talk = Talk::start().await;
    let composing = talk.composes("item_compose", "fix the docs").await;

    assert!(
        talk.prompts().is_empty(),
        "composing writes nothing to the worker"
    );
    assert_eq!(
        talk.script.agent_reads(),
        vec![Method::AgentInstances, Method::AgentCapabilities],
        "composing reads the session's agent, and nothing else of it"
    );
    let kept = talk.kept(&composing);
    assert!(
        !kept.is_empty() && !holds(&kept, "fix the docs"),
        "what the host keeps of a composition says none of it: {kept:?}"
    );
    talk.world.serving.abort();
}

/// KR-REQ-15.21: asking again for a composition that was answered is no second read of the agent
/// and no second read-back: the draft is dropped and the person is told to say the prompt again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn asking_again_for_a_composition_reads_nothing_and_drops_its_draft() {
    let talk = Talk::start().await;
    let composing = talk.composes("item_compose", "fix the docs").await;
    let reads = talk.script.agent_reads().len();

    let again = talk
        .submit(&composing)
        .await
        .expect("the repeat is answered");
    let (reason, message) = refused_with(&again);
    assert_eq!(reason, Some(VoiceRefusal::NotUnderstood), "{again:?}");
    assert!(message.contains("Say the prompt again"), "{message}");
    assert!(!holds(message.as_bytes(), "fix the docs"), "{message}");
    assert_eq!(
        talk.script.agent_reads().len(),
        reads,
        "a repeat of a composition reads nothing from the worker"
    );

    // The draft the first answer held is gone with it.
    let sent = talk
        .submit(&talk.confirming("item_send", CONFIRM_AT))
        .await
        .expect("the confirmation is answered");
    assert_eq!(
        refused_with(&sent).0,
        Some(VoiceRefusal::NotUnderstood),
        "{sent:?}"
    );
    assert!(talk.prompts().is_empty());
    talk.world.serving.abort();
}

/// KR-REQ-15.21: a confirmation that names the session sends the draft that was read back, once, to
/// the instance and at the binding revision the host read when it composed it. The frame is the
/// paired device's own, under the voice grant and the delegation's action identifier, carrying only
/// the right to prompt and the dispatch lease a remote dispatch is owed. The person is told the
/// prompt was handed over, never that it was done; a repeat is answered from the record and sends
/// nothing; and what the host keeps says none of the words.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_confirmed_prompt_reaches_the_worker_once_as_the_draft_that_was_read_back() {
    let talk = Talk::start().await;
    talk.composes("item_compose", "fix the docs").await;
    let sending = talk.confirming("item_send", CONFIRM_AT);

    let sent = talk.submit(&sending).await.expect("the send is answered");
    assert_eq!(
        performed(&sent),
        format!("the prompt was handed to session {}", talk.number),
        "{sent:?}"
    );
    let prompts = talk.prompts();
    assert_eq!(prompts.len(), 1, "one prompt reached the worker");
    let frame = &prompts[0];
    let params: AgentPromptParams = frame.mutation.params.to_typed().expect("prompt parameters");
    assert_eq!(
        params.text.0.as_ref().map(|text| text.as_str()),
        Some("fix the docs")
    );
    assert!(params.draft_id.0.is_none(), "the text is sent inline");
    assert_eq!(
        params.target.binding_revision,
        AgentBindingRevision::new(ScriptedAgents::REVISION),
        "the revision the composition read"
    );
    assert_eq!(
        params.target.subject.application_instance_id,
        ScriptedAgents::instance(0),
        "the instance the composition read"
    );
    assert_eq!(frame.mutation.action_id, sending.action_id);
    assert_eq!(
        frame.mutation.grant_id,
        Nullable::some(talk.voice_grant_id())
    );
    assert_eq!(frame.actor.grant_id, Nullable::some(talk.voice_grant_id()));
    assert_eq!(
        frame.grant_rights,
        std::iter::once(ActionRight::AgentPrompt).collect(),
        "the right to prompt and nothing else"
    );
    assert!(
        frame.lease.is_some(),
        "a prompt is a remote dispatch, and goes under a live dispatch lease"
    );

    let kept = talk.kept(&sending);
    assert!(
        !kept.is_empty() && !holds(&kept, "fix the docs"),
        "what the host keeps of a send says none of the words: {kept:?}"
    );
    let again = talk.submit(&sending).await.expect("the repeat is answered");
    assert_eq!(performed(&again), performed(&sent), "{again:?}");
    assert_eq!(talk.prompts().len(), 1, "a repeat sends nothing");
    until("the prompt lets go of its grant", async || {
        talk.controller.sharing().grants().forwards_held() == 0
    })
    .await;
    talk.world.serving.abort();
}

/// KR-REQ-15.21: a session whose agent cannot take a prompt is not composed for, and the person is
/// told so rather than read a draft that could not be sent. None, two, a suspended and an unusable
/// agent each refuse; nothing is held, so the confirmation that follows finds no draft; and the
/// worker is forwarded no prompt.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_whose_agent_cannot_take_a_prompt_is_not_composed_for() {
    for (name, agents, words) in [
        ("none", ScriptedAgents::none(), "no agent running"),
        ("two", ScriptedAgents::two(), "more than one agent"),
        (
            "suspended",
            ScriptedAgents::one().suspended(),
            "cannot take a prompt now",
        ),
        (
            "unusable",
            ScriptedAgents::one().without_a_usable_prompt(),
            "cannot take a prompt now",
        ),
    ] {
        let talk = Talk::on(
            agents,
            &[VoiceAction::ComposePrompt, VoiceAction::SubmitPrompt],
            &[ActionRight::SessionView, ActionRight::AgentPrompt],
        )
        .await;
        let refused = talk
            .submit(&talk.composing("item_compose", "fix the docs"))
            .await
            .expect_err("the composition is refused");
        assert_eq!(
            refused.code(),
            ErrorCode::InvalidArgument,
            "{name}: {refused}"
        );
        assert!(refused.to_string().contains(words), "{name}: {refused}");

        let sent = talk
            .submit(&talk.confirming("item_send", CONFIRM_AT))
            .await
            .expect("the confirmation is answered");
        let (reason, message) = refused_with(&sent);
        assert_eq!(
            reason,
            Some(VoiceRefusal::NotUnderstood),
            "{name}: {sent:?}"
        );
        assert!(message.contains("no prompt held"), "{name}: {message}");
        assert!(talk.prompts().is_empty(), "{name}: no prompt was forwarded");
        talk.world.serving.abort();
    }
}

/// KR-REQ-15.21: under the default voice grant, which permits composing and not sending, a prompt
/// is composed and read back, and a confirmation that names the session is refused as outside the
/// grant: the worker is forwarded nothing. A device whose own grant lacks the right to prompt has
/// no call grant that can send one, however it is broadened: the send is refused the same way.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_prompt_is_composed_under_the_default_grant_and_sent_only_under_a_broader_one() {
    let default_scope = [
        VoiceAction::Navigate,
        VoiceAction::Status,
        VoiceAction::Brief,
        VoiceAction::ComposePrompt,
    ];
    let talk = Talk::on(
        ScriptedAgents::one(),
        &default_scope,
        &[ActionRight::SessionView, ActionRight::AgentPrompt],
    )
    .await;
    talk.composes("item_compose", "fix the docs").await;
    let sent = talk
        .submit(&talk.confirming("item_send", CONFIRM_AT))
        .await
        .expect("the confirmation is answered");
    assert_eq!(
        refused_with(&sent).0,
        Some(VoiceRefusal::OutsideVoiceGrant),
        "{sent:?}"
    );
    assert!(talk.prompts().is_empty(), "the default grant sends nothing");
    talk.world.serving.abort();

    let talk = Talk::on(
        ScriptedAgents::one(),
        &[VoiceAction::ComposePrompt, VoiceAction::SubmitPrompt],
        &[ActionRight::SessionView],
    )
    .await;
    talk.composes("item_compose", "fix the docs").await;
    let sent = talk
        .submit(&talk.confirming("item_send", CONFIRM_AT))
        .await
        .expect("the confirmation is answered");
    assert_eq!(
        refused_with(&sent).0,
        Some(VoiceRefusal::OutsideVoiceGrant),
        "{sent:?}"
    );
    assert!(
        talk.prompts().is_empty(),
        "a device that may not prompt sends nothing"
    );
    talk.world.serving.abort();
}

/// KR-REQ-15.21: the worker refuses a prompt bound to a binding revision that has moved on since
/// the draft was read back. The person is told the refusal, which the worker's own code names; the
/// draft is gone, so a second confirmation sends nothing; and no second frame reaches the worker.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_binding_that_moved_after_the_read_back_refuses_the_prompt_and_drops_the_draft() {
    let talk = Talk::start().await;
    talk.composes("item_compose", "fix the docs").await;
    talk.script
        .moves_the_binding_to(ScriptedAgents::REVISION + 1);

    let refused = talk
        .submit(&talk.confirming("item_send", CONFIRM_AT))
        .await
        .expect_err("the worker refuses the stale prompt");
    assert_eq!(refused.code(), ErrorCode::StaleSession, "{refused}");
    assert_eq!(
        talk.prompts().len(),
        1,
        "the prompt reached the worker once"
    );

    let again = talk
        .submit(&talk.confirming("item_send_again", CONFIRM_AT))
        .await
        .expect("the second confirmation is answered");
    let (reason, message) = refused_with(&again);
    assert_eq!(reason, Some(VoiceRefusal::NotUnderstood), "{again:?}");
    assert!(message.contains("no prompt held"), "{message}");
    assert_eq!(
        talk.prompts().len(),
        1,
        "no second frame reached the worker"
    );
    talk.world.serving.abort();
}

/// KR-REQ-15.21: a worker that does not answer a prompt inside the time allowed leaves it uncertain.
/// The person is told so, the prompt is not sent again by a repeat of the confirmation or by a
/// second one, and the hold against the voice grant is kept until the deadline the prompt travelled
/// with.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_worker_that_does_not_answer_a_prompt_leaves_it_uncertain_and_never_resends_it() {
    let talk = Talk::start().await;
    *talk.controller.voice_budgets.lock().expect("the budgets") = VoiceBudgets {
        read: VoiceBudgets::STATED.read,
        forward: std::time::Duration::from_millis(300),
    };
    talk.composes("item_compose", "fix the docs").await;
    let sending = talk.confirming("item_send", CONFIRM_AT);
    // The worker takes the prompt and never answers it.
    let (arrived, _never) = talk.script.hold_the_next_prompt();

    let error = talk
        .submit(&sending)
        .await
        .expect_err("the prompt is uncertain");
    arrived.await.expect("the prompt reached the worker");
    assert_eq!(error.code(), ErrorCode::OutcomeUnknown, "{error}");
    assert!(
        !error.to_string().contains("handed"),
        "an unanswered prompt is not told as handed over: {error}"
    );

    let repeated = talk
        .submit(&sending)
        .await
        .expect_err("the prompt is not sent again");
    assert_eq!(repeated.code(), ErrorCode::OutcomeUnknown, "{repeated}");
    let second = talk
        .submit(&talk.confirming("item_send_again", CONFIRM_AT))
        .await
        .expect("the second confirmation is answered");
    assert_eq!(
        refused_with(&second).0,
        Some(VoiceRefusal::NotUnderstood),
        "{second:?}"
    );
    assert_eq!(talk.prompts().len(), 1, "one prompt reached the worker");

    until("the prompt lets go of its grant", async || {
        talk.controller.sharing().grants().forwards_held() == 0
    })
    .await;
    talk.world.serving.abort();
}

/// KR-REQ-15.21: a worker that answers a prompt from a receipt it already held, and not by taking it
/// up, is not believed: the prompt travels under an action no earlier attempt used, so the person
/// is told it is uncertain and never that it was handed over.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_worker_that_answers_a_prompt_from_a_receipt_leaves_it_uncertain() {
    let talk = Talk::start().await;
    talk.script.answers_prompts_as_retained();
    talk.composes("item_compose", "fix the docs").await;

    let error = talk
        .submit(&talk.confirming("item_send", CONFIRM_AT))
        .await
        .expect_err("a retained answer is not a prompt handed over");
    assert_eq!(error.code(), ErrorCode::OutcomeUnknown, "{error}");
    assert!(
        !error.to_string().contains("handed"),
        "a retained answer is not told as handed over: {error}"
    );
    assert_eq!(talk.prompts().len(), 1, "the prompt was sent once");
    talk.world.serving.abort();
}

/// KR-REQ-15.21: a worker that refuses a prompt in words that quote it is told to the person as the
/// refusal its code names, and what the host keeps of that refusal holds none of the prompt: a
/// repeat of the confirmation is answered under the same code, with the words of this host, and no
/// second frame reaches the worker.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_worker_that_refuses_a_prompt_in_words_that_quote_it_leaves_them_out_of_the_record() {
    let talk = Talk::start().await;
    talk.script
        .refuses_prompts_saying("invalid prompt: fix the docs");
    talk.composes("item_compose", "fix the docs").await;
    let sending = talk.confirming("item_send", CONFIRM_AT);

    let refused = talk
        .submit(&sending)
        .await
        .expect_err("the worker refuses the prompt");
    assert_eq!(refused.code(), ErrorCode::InvalidArgument, "{refused}");
    assert_eq!(
        talk.prompts().len(),
        1,
        "the prompt reached the worker once"
    );

    let (code, detail) = talk
        .kept_refusal(&sending)
        .expect("the host keeps the refusal under the delegation's claim");
    assert_eq!(code, ErrorCode::InvalidArgument, "{detail}");
    assert!(
        !detail.contains("fix the docs"),
        "the kept refusal holds the prompt: {detail}"
    );

    let repeated = talk
        .submit(&sending)
        .await
        .expect_err("the kept refusal answers the repeat");
    assert_eq!(repeated.code(), ErrorCode::InvalidArgument, "{repeated}");
    assert!(
        !repeated.to_string().contains("fix the docs"),
        "the repeat's answer holds the prompt: {repeated}"
    );
    assert_eq!(
        talk.prompts().len(),
        1,
        "no second frame reached the worker"
    );
    talk.world.serving.abort();
}

/// KR-REQ-15.21 and 26.16: a ceiling that takes the right to prompt away from every grant, after the
/// prompt is held and before its authority is read, stops it. The authority is read again at the last
/// moment, under the ceiling then in force.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_ceiling_that_comes_in_after_the_prompt_is_held_forwards_nothing() {
    let talk = Talk::start().await;
    talk.composes("item_compose", "fix the docs").await;
    let sending = talk.confirming("item_send", CONFIRM_AT);
    let (arrived, go) = talk.controller.after_a_voice_forward_is_held.arm();

    let controller = Arc::clone(&talk.controller);
    let principal = talk.device.principal();
    let device_id = talk.device.device_id;
    let asking = tokio::spawn({
        let sending = sending.clone();
        async move { ask(&controller, &principal, device_id, &sending).await }
    });
    arrived.await.expect("the prompt is held");
    under_a_ceiling_of(
        &talk.controller,
        &[ActionRight::VoiceUse, ActionRight::SessionView],
        ActionRight::AgentPrompt,
    )
    .await;

    go.send(()).expect("the prompt goes on");
    let refused = asking
        .await
        .expect("the attempt ends")
        .expect_err("the host no longer lets the device prompt");
    assert_eq!(refused.code(), ErrorCode::PermissionDenied, "{refused}");
    assert!(talk.prompts().is_empty(), "nothing reached the worker");
    talk.world.serving.abort();
}

/// KR-REQ-15.21 and 09.12: a withdrawal of the voice grant that lands between the moment a prompt
/// is held and the moment its authority is read again forwards nothing: the read finds the grant
/// gone. The stop owed the fence because the prompt was already held.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_withdrawal_after_the_prompt_is_held_forwards_nothing() {
    let talk = Talk::start().await;
    talk.composes("item_compose", "fix the docs").await;
    let sending = talk.confirming("item_send", CONFIRM_AT);
    let before = revision(&talk.controller).await;
    let (arrived, go) = talk.controller.after_a_voice_forward_is_held.arm();

    let controller = Arc::clone(&talk.controller);
    let principal = talk.device.principal();
    let device_id = talk.device.device_id;
    let asking = tokio::spawn({
        let sending = sending.clone();
        async move { ask(&controller, &principal, device_id, &sending).await }
    });
    arrived.await.expect("the prompt is held");
    talk.stop().await;
    until("the barrier for the stop", async || {
        owed(&talk.controller).is_empty() && revision(&talk.controller).await > before
    })
    .await;

    go.send(()).expect("the prompt goes on");
    let refused = asking
        .await
        .expect("the attempt ends")
        .expect_err("the grant is gone");
    assert_eq!(refused.code(), ErrorCode::PermissionDenied, "{refused}");
    assert!(talk.prompts().is_empty(), "nothing reached the worker");
    talk.world.serving.abort();
}

/// KR-REQ-15.21 and 09.12: a stop that lands before the prompt is held forwards nothing. No hold
/// stands for the stop to see, so it owes no fence and moves no revision, and nothing but the
/// authority read after the hold can refuse the prompt: it finds the grant gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_that_lands_before_the_prompt_is_held_forwards_nothing() {
    let talk = Talk::start().await;
    talk.composes("item_compose", "fix the docs").await;
    let sending = talk.confirming("item_send", CONFIRM_AT);
    let before = revision(&talk.controller).await;
    let (arrived, go) = talk
        .controller
        .sharing()
        .grants()
        .pause_before_a_forward_is_held();

    let controller = Arc::clone(&talk.controller);
    let principal = talk.device.principal();
    let device_id = talk.device.device_id;
    let asking = tokio::spawn({
        let sending = sending.clone();
        async move { ask(&controller, &principal, device_id, &sending).await }
    });
    tokio::task::spawn_blocking(move || arrived.recv_timeout(std::time::Duration::from_secs(30)))
        .await
        .expect("the wait ends")
        .expect("the prompt is about to be held");
    talk.stop().await;
    assert!(
        owed(&talk.controller).is_empty(),
        "no hold stood, so the stop owes no fence"
    );
    assert_eq!(
        revision(&talk.controller).await,
        before,
        "and withdrawing the voice grant moved no revision"
    );

    go.send(()).expect("the prompt goes on");
    let refused = asking
        .await
        .expect("the attempt ends")
        .expect_err("the grant is gone");
    assert_eq!(refused.code(), ErrorCode::PermissionDenied, "{refused}");
    assert!(talk.prompts().is_empty(), "nothing reached the worker");
    talk.world.serving.abort();
}

/// KR-REQ-15.21 and 09.12: stopping the call while a prompt is on its way to the worker owes a fence,
/// which a worker that has installed it answers by refusing the prompt it had not yet taken up. The
/// prompt stays held against its grant until the deadline it travelled with: a refusal that did not
/// come from the worker's own acceptance is not proof that no worker can still take it up.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_while_a_prompt_is_on_its_way_makes_the_worker_refuse_it() {
    let talk = Talk::start().await;
    talk.composes("item_compose", "fix the docs").await;
    let sending = talk.confirming("item_send", CONFIRM_AT);
    let before = revision(&talk.controller).await;
    // The worker has the prompt and has not yet taken it up.
    let (arrived, go) = talk.script.hold_the_next_prompt();

    let controller = Arc::clone(&talk.controller);
    let principal = talk.device.principal();
    let device_id = talk.device.device_id;
    let asking = tokio::spawn({
        let sending = sending.clone();
        async move { ask(&controller, &principal, device_id, &sending).await }
    });
    arrived.await.expect("the prompt reaches the worker");
    talk.stop().await;

    assert_eq!(
        revision(&talk.controller).await,
        before + 1,
        "one barrier retired the debt the stop owed before the stop was answered"
    );
    assert!(owed(&talk.controller).is_empty());

    go.send(()).expect("the worker goes on with the prompt");
    let refused = asking
        .await
        .expect("the attempt ends")
        .expect_err("the worker refuses the prompt");
    assert_eq!(refused.code(), ErrorCode::PermissionDenied, "{refused}");
    assert_eq!(talk.prompts().len(), 1, "the prompt reached the worker");
    assert_eq!(
        talk.controller.sharing().grants().forwards_held(),
        1,
        "and it stays held against its grant until its deadline"
    );
    talk.world.serving.abort();
}

/// KR-REQ-15.21 and 09.12: a stop that comes before the prompt has its link forwards nothing: the
/// stop owes the fence a held prompt is owed and moves the revision, so the admission check that
/// `forwarded_deadline` makes before it takes the lease refuses the prompt, the worker is asked
/// nothing, and the prompt stays held until its deadline.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_before_a_prompt_has_its_link_forwards_nothing() {
    let talk = Talk::start().await;
    talk.composes("item_compose", "fix the docs").await;
    let sending = talk.confirming("item_send", CONFIRM_AT);
    let (arrived, go) = talk.controller.before_a_proxy_is_opened.arm();

    let controller = Arc::clone(&talk.controller);
    let principal = talk.device.principal();
    let device_id = talk.device.device_id;
    let asking = tokio::spawn({
        let sending = sending.clone();
        async move { ask(&controller, &principal, device_id, &sending).await }
    });
    // The prompt has been held and its authority read again; it is about to open its link.
    arrived.await.expect("the prompt reaches the link");
    talk.stop().await;

    go.send(()).expect("the prompt goes on");
    let refused = asking
        .await
        .expect("the attempt ends")
        .expect_err("the prompt is refused");
    assert_eq!(refused.code(), ErrorCode::PermissionDenied, "{refused}");
    assert!(talk.prompts().is_empty(), "nothing reached the worker");
    assert_eq!(
        talk.controller.sharing().grants().forwards_held(),
        1,
        "and it stays held against its grant until its deadline"
    );
    talk.world.serving.abort();
}

/// KR-REQ-24.15: a prompt by voice that waits for the link to the session's worker is refused when
/// the link opens if the authority feed has raised a refusal on remote grants meanwhile, and the
/// worker is asked nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_prompt_by_voice_waiting_for_the_workers_link_is_refused_once_a_feed_refusal_rises() {
    let talk = Talk::start().await;
    talk.composes("item_compose", "fix the docs").await;
    let sending = talk.confirming("item_send", CONFIRM_AT);
    let (arrived, go) = talk.controller.before_a_proxy_is_opened.arm();

    let controller = Arc::clone(&talk.controller);
    let principal = talk.device.principal();
    let device_id = talk.device.device_id;
    let asking = tokio::spawn({
        let sending = sending.clone();
        async move { ask(&controller, &principal, device_id, &sending).await }
    });
    arrived.await.expect("the prompt reaches the link");
    talk.controller
        .raise_the_unverified_withdrawal_refusal()
        .await;

    go.send(()).expect("the prompt goes on");
    let refused = asking
        .await
        .expect("the attempt ends")
        .expect_err("the refusal stops the prompt");
    assert_eq!(refused.code(), ErrorCode::PermissionDenied, "{refused}");
    assert!(
        talk.prompts().is_empty(),
        "a prompt refused at the link reaches no worker"
    );
    talk.world.serving.abort();
}
