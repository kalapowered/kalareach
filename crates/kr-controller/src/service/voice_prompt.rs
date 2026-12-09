//! A prompt composed and sent by voice.
//!
//! A person composes a prompt by speaking it and sends it with a confirmation that names the
//! session. Two host effects belong to that: reading the agent a composed prompt is for, so that the
//! coordinator can hold the draft against the instance and the revision the host saw
//! ([`Controller::voice_compose`]), and carrying the confirmed prompt to the session's worker the
//! way that device's own typed prompt is carried ([`Controller::voice_prompt`]). Neither is
//! the model's: the words are read by this host, the text is the person's own transcript, and what
//! reaches the worker is the draft that was read back.

use std::sync::Arc;

use kr_protocol::actor::{ActorEnvelope, ActorIngress};
use kr_protocol::agent::{
    AgentCapabilitiesParams, AgentCapabilitiesResult, AgentMutationTarget, AgentPromptParams,
    AgentSubject, PromptText,
};
use kr_protocol::envelope::{ActionTarget, MutationRequest, ParamsValue};
use kr_protocol::ids::{ActionWindowId, CapabilityId, RequestId, SessionEpoch, SessionId};
use kr_protocol::method::{Method, MethodVersion};
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::{CanonicalSet, DurationMs, Nullable};
use kr_transport::window::{AcceptedDeadline, DeadlineBound};
use kr_voice::seams::HostReceipt;

use super::voice_close::{Forwarding, lets_go_at};
use crate::error::{ControllerError, Result};
use crate::service::net::proxy::Vouched;

use super::Controller;

/// The line a host receipt for a composition carries. The coordinator ignores it: what a person is
/// told is the read-back, and nothing of this host's read of the agent.
const COMPOSED: &str = "the session's agent was read for a prompt";

impl Controller {
    /// Reads the agent a prompt composed for a session is for, and writes nothing.
    ///
    /// The target is one live agent instance of the session and the binding revision the worker
    /// holds for it, read through `agent.capabilities` (the instance list carries no revision). A
    /// session with no live instance, or with more than one, is refused: a spoken prompt cannot say
    /// which of two agents it is for. So is an instance whose rich requests are suspended, or whose
    /// prompt capability is not usable now, because the read-back would then ask for a
    /// confirmation that the worker must refuse.
    ///
    /// # Errors
    ///
    /// Returns the refusal of the authority, of the read, or of the agent.
    pub(super) async fn voice_compose(
        self: &Arc<Self>,
        proposal: &kr_voice::Proposal,
    ) -> Result<HostReceipt> {
        let session_id = proposal.session_id.ok_or_else(|| {
            ControllerError::InvalidArgument("a prompt names the session it is for".to_owned())
        })?;
        self.voice_authority_now(proposal, session_id)?;
        let deadline = tokio::time::Instant::now() + self.voice_budgets().read;
        let worker = self
            .directory
            .lock()
            .await
            .get(session_id)
            .cloned()
            .ok_or_else(|| ControllerError::UnknownSession {
                session: session_id.to_string(),
            })?;
        let unreadable =
            || ControllerError::supervision("this host could not read the session's agent in time");
        let (agents, _) = self
            .voice_agent_instances(&worker, session_id, deadline)
            .await
            .map_err(|()| unreadable())?;
        let [instance] = agents.as_slice() else {
            return Err(ControllerError::InvalidArgument(if agents.is_empty() {
                "that session has no agent running to send a prompt to".to_owned()
            } else {
                "that session has more than one agent running, and a spoken prompt cannot say \
                 which one it is for"
                    .to_owned()
            }));
        };
        let subject = AgentSubject {
            session_id,
            application_instance_id: *instance,
        };
        let read: AgentCapabilitiesResult = self
            .ask_worker(
                &worker,
                deadline,
                Method::AgentCapabilities,
                &AgentCapabilitiesParams { subject },
            )
            .await
            .ok_or_else(unreadable)?;
        let prompt = CapabilityId::new("agent.prompt").expect("a fixed capability name");
        if read.binding.rich_mutations_suspended
            || !read
                .capabilities
                .record(&prompt)
                .is_some_and(|record| record.state.is_usable())
        {
            return Err(ControllerError::InvalidArgument(
                "that session's agent cannot take a prompt now".to_owned(),
            ));
        }
        // The authority again, after the waits: what was read is not served under authority that
        // was withdrawn while the worker answered.
        self.voice_authority_now(proposal, session_id)?;
        Ok(HostReceipt {
            action_id: proposal.action_id,
            performed: true,
            summary: COMPOSED.to_owned(),
            target: Some(AgentMutationTarget {
                subject,
                binding_revision: read.binding.binding_revision,
            }),
        })
    }

    /// Sends the prompt a voice proposal carries to the session's worker, and reports what the
    /// worker answered.
    ///
    /// The proposal was admitted by the coordinator: this host read the words, a confirmation that
    /// names the draft's session took the draft after the floor a read-back needs (a timing
    /// heuristic: the host cannot prove the draft was spoken or heard), and both grants carry the
    /// right to send a prompt to it. What is done here is what stays true between that decision and
    /// the worker, and it is the close's ([`Self::voice_close`]) with one difference:
    ///
    /// * The prompt is held against its voice grant before anything is read, as a close is, so that
    ///   a stop that comes after the hold owes the fence that makes the worker refuse a prompt it
    ///   has not yet taken up, and one that comes before it finds the grant gone and forwards
    ///   nothing. After a refusal or silence the hold is kept until the deadline the prompt was
    ///   forwarded with has passed.
    /// * A prompt is a remote dispatch, so it carries a live dispatch lease taken when it runs,
    ///   and the lease bounds its deadline ([`Self::prompt_remote_session`]). A close is exempt.
    /// * It travels with the rights of a prompt and nothing else, under the action identifier of
    ///   the delegation, and is sent once: a worker that does not answer inside the time allowed
    ///   leaves it [`ControllerError::Uncertain`], and it is never sent again.
    ///
    /// The receipt says the prompt was handed to the session, which is all this host knows: the
    /// worker accepted it. It says nothing of what the agent then did.
    ///
    /// # Errors
    ///
    /// Returns the refusal of the admission, of the authority read, of the worker, or the
    /// uncertainty of a worker that did not answer.
    pub(super) async fn voice_prompt(
        self: &Arc<Self>,
        proposal: &kr_voice::Proposal,
        admission: &Arc<dyn kr_voice::Admission>,
    ) -> Result<HostReceipt> {
        let session_id = proposal.session_id.ok_or_else(|| {
            ControllerError::InvalidArgument("a prompt names the session it is sent to".to_owned())
        })?;
        let prompt = proposal.prompt.as_ref().ok_or_else(|| {
            ControllerError::InvalidArgument(
                "a prompt is sent only from a draft that was read back".to_owned(),
            )
        })?;
        if prompt.target.subject.session_id != session_id {
            return Err(ControllerError::InvalidArgument(
                "the draft was composed for another session".to_owned(),
            ));
        }
        let Forwarding {
            connection_id,
            allowed,
            deadline,
            standing,
        } = self.voice_forwarding(proposal, admission, "prompt")?;

        let hold = self.sharing.grants().hold_forward(proposal.voice_grant_id);
        #[cfg(test)]
        self.after_a_voice_forward_is_held.wait().await;
        // The revision and the authority are read under the registry, which no barrier advances the
        // revision without: the revision this prompt is validated under is the one in force when
        // its authority was read.
        let (revision, narrowed) = {
            let registry = self.registry.lock().await;
            let revision = registry.authority_revision()?;
            (revision, self.voice_authority_now(proposal, session_id)?)
        };

        let mutation = prompt_of(proposal, session_id, prompt, self.voice_budgets().forward)?;
        let envelope = ActorEnvelope {
            actor_id: kr_transport::listener::device_principal(&proposal.device_id),
            ingress: ActorIngress::PairedDevice,
            device_id: Nullable::some(proposal.device_id),
            grant_id: Nullable::some(proposal.voice_grant_id),
            grant_revision: Nullable::some(revision),
            controller_generation: self.generation,
            connection_id,
        };
        let accepted = AcceptedDeadline {
            deadline,
            bound: DeadlineBound::AuthorityDeadline,
        };
        let (answer, answered) = tokio::sync::oneshot::channel();
        let daemon = Arc::clone(self);
        tokio::spawn(async move {
            let rights: CanonicalSet<ActionRight> =
                std::iter::once(ActionRight::AgentPrompt).collect();
            let sent = daemon
                .prompt_remote_session(
                    &mutation,
                    Vouched {
                        actor: &envelope,
                        grant_rights: &rights,
                        history: Some(&narrowed.history),
                        screen_basis: None,
                        lease: None,
                        items: kr_protocol::question::ItemReach::NONE,
                    },
                    &standing,
                    accepted,
                    kr_protocol::hello::ReceiveLimits::default(),
                )
                .await;
            let _ = answer.send(sent);
        });

        match tokio::time::timeout(allowed, answered).await {
            Ok(Ok(Ok(_))) => {
                // The worker has answered, so nothing is left that could still run.
                drop(hold);
                let named = self
                    .voice_session_number(session_id)
                    .await
                    .ok()
                    .flatten()
                    .map_or_else(|| "the session".to_owned(), |n| format!("session {n}"));
                Ok(HostReceipt {
                    action_id: proposal.action_id,
                    performed: true,
                    summary: format!("the prompt was handed to {named}"),
                    target: None,
                })
            }
            Ok(Ok(Err(refused))) => {
                lets_go_at(hold, deadline, &self.clock);
                Err(refused)
            }
            Ok(Err(_)) | Err(_) => {
                lets_go_at(hold, deadline, &self.clock);
                Err(ControllerError::Uncertain {
                    detail: "this host could not tell whether the prompt reached the session: \
                             its worker did not answer in time, and the prompt is not sent again"
                        .to_owned(),
                })
            }
        }
    }
}

/// The prompt a voice proposal carries, as the worker is sent it.
///
/// Everything in it is fixed by the proposal and by the budget this daemon states once, so the
/// same proposal is always the same mutation: the worker's journal answers an exact retry from the
/// action it already took.
fn prompt_of(
    proposal: &kr_voice::Proposal,
    session_id: SessionId,
    prompt: &kr_voice::PromptSubmission,
    budget: std::time::Duration,
) -> Result<MutationRequest> {
    let text = PromptText::new(prompt.text.as_str()).map_err(|error| {
        ControllerError::InvalidArgument(format!("the draft cannot be sent: {error}"))
    })?;
    let params = AgentPromptParams {
        target: prompt.target,
        draft_id: Nullable::null(),
        text: Nullable::some(text),
    };
    Ok(MutationRequest {
        // The link gives the frame its own request identity; the durable one is the action's.
        request_id: RequestId::new(0),
        method: Method::AgentPromptSubmit.into(),
        method_version: MethodVersion::V1,
        action_id: proposal.action_id,
        grant_id: Nullable::some(proposal.voice_grant_id),
        target: ActionTarget {
            environment_id: proposal.environment_id,
            session_id: Nullable::some(session_id),
            session_epoch: Nullable::some(SessionEpoch::V1),
            application_instance_id: Nullable::some(prompt.target.subject.application_instance_id),
            agent_binding_revision: Nullable::some(prompt.target.binding_revision),
        },
        expected: ParamsValue::empty(),
        action_window_id: ActionWindowId::new("voice:delegation")
            .expect("a fixed window is an opaque identifier"),
        requested_ttl_ms: DurationMs::new(u64::try_from(budget.as_millis()).unwrap_or(u64::MAX)),
        params: ParamsValue::from_typed(&params)
            .map_err(|error| ControllerError::InvalidArgument(error.to_string()))?,
    })
}
