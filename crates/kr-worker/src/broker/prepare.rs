//! Preparing the effect of a component's action, outside the session boundary.
//!
//! A package's component turns an invoked control into a proposed effect. The call is a round trip
//! to the plugin runtime, bounded by the component's own deadline and the allowance for the trip,
//! and it sends nothing. It is made after the action's intent is committed and before the
//! boundary that revalidates it and writes its dispatch marker, with no lock of this worker held.
//! The receipt stays `accepted` while it runs, so a duplicate request, a cancellation and a
//! revocation all find the action.
//!
//! What comes back is a proposal. The broker builds the effect it will compare from the invocation
//! and the declaration, never from the component's words, and refuses a plan that disagrees with
//! either. A component is therefore a veto, and a chooser of the one operation its action declared.
//! The fields of a routed method a plan may carry are not applied: what leaves is the invocation's
//! own validated arguments, so a plan that carries fields, or names a method other than the one the
//! action goes out as, is refused rather than silently reduced.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use kr_plugin_sdk::effect::{
    ActionArgument, ActionInvocation, ArgumentValue, EffectClass as DeclaredClass, ParameterKind,
};
use kr_plugin_sdk::ids::{NodeId, ParameterName};
use kr_plugin_sdk::scalars::SafeInt;
use kr_plugin_service::client::{PluginClient, ROUND_TRIP_ALLOWANCE};
use kr_plugin_service::error::ServiceError;
use kr_plugin_service::protocol::{
    WireArgument, WireNamedArgument, WireOperation, WirePlan, WireToken,
};
use kr_plugin_service::vocabulary::BindingId;
use kr_protocol::admission::ComponentState;
use kr_protocol::agent::PluginActionInvokeParams;
use kr_protocol::broker::{PreparedEffect, PreparedOperation};
use kr_protocol::ids::{ActionId, ActorId, BrokerBindingId, TransferId};
use kr_protocol::insertion::{DraftFacts, InsertionBegin};
use kr_protocol::scalars::{Digest256, Nullable, U64};

use crate::daemon_link::{ClaimHold, ReportSlot};

use crate::broker::error::{BrokerError, Result};
use crate::broker::methods::{Caller, RegisteredAction};
use crate::broker::{Broker, ClaimedAttachment, DraftSnapshot};

/// How many preparations may be inside a component at once, across every connection.
///
/// The plugin runtime lets one connection have sixteen calls running, and a registration or an
/// unbinding is one of them. Staying well below that keeps a burst of invocations from making the
/// runtime refuse the registration of a binding.
pub const MAX_PREPARATIONS: usize = 8;

/// The longest a component's answer is waited for, including the wait for a place among the
/// preparations in progress and the round trip to the runtime; the action's own accepted deadline
/// can shorten it.
///
/// The component runs under its own ten millisecond deadline. This is what a busy binding may take
/// to reach the call.
pub const PREPARATION_DEADLINE: Duration = Duration::from_secs(5);

/// How a component is asked to prepare an action.
///
/// The link to the plugin runtime holds the connection and publishes it here once it has one, and
/// withdraws it when the connection ends. Nothing in the broker holds the connection itself.
#[derive(Debug)]
pub struct ComponentCalls {
    client: Mutex<Option<Arc<PluginClient>>>,
    /// Woken when the connection is published, replaced or withdrawn.
    changed: tokio::sync::Notify,
    /// The calls inside a component now: preparations and encodings together.
    pub(super) running: Arc<tokio::sync::Semaphore>,
    /// The pause a preparation takes between the component's reply and what is made of it, for this
    /// host's own tests.
    #[cfg(feature = "testing")]
    hold: Arc<kr_plugin_service::hold::Hold>,
    /// The same pause for an encoding.
    #[cfg(feature = "testing")]
    pub(super) encode_hold: Arc<kr_plugin_service::hold::Hold>,
}

impl ComponentCalls {
    pub(super) fn new() -> Self {
        Self {
            client: Mutex::new(None),
            changed: tokio::sync::Notify::new(),
            running: Arc::new(tokio::sync::Semaphore::new(MAX_PREPARATIONS)),
            #[cfg(feature = "testing")]
            hold: Arc::default(),
            #[cfg(feature = "testing")]
            encode_hold: Arc::default(),
        }
    }

    /// Holds the next preparation after the component has replied and before its reply is read, and
    /// returns the handle that lets it go. For this host's own tests.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn hold_replies(&self) -> kr_plugin_service::hold::HoldHandle {
        self.hold.set()
    }

    /// Holds the next encoding after the component has replied and before its reply is read, and
    /// returns the handle that lets it go. For this host's own tests.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn hold_encodings(&self) -> kr_plugin_service::hold::HoldHandle {
        self.encode_hold.set()
    }

    /// Publishes the runtime's connection, or withdraws it.
    pub fn set(&self, client: Option<Arc<PluginClient>>) {
        *self
            .client
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = client;
        self.changed.notify_one();
    }

    /// Waits until the connection may have been published, replaced or withdrawn since the last
    /// wait returned. A change that comes first is kept until it is waited for.
    pub async fn changed(&self) {
        self.changed.notified().await;
    }

    /// Returns the runtime's connection, while there is one.
    #[must_use]
    pub fn client(&self) -> Option<Arc<PluginClient>> {
        self.client
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Returns true while `client` is the connection the link holds.
    #[must_use]
    fn is_current(&self, client: &Arc<PluginClient>) -> bool {
        self.client().is_some_and(|held| Arc::ptr_eq(&held, client))
    }
}

/// What the first pass of an action established, which preparing it needs.
#[derive(Debug)]
pub struct PreparationRequest {
    /// The binding whose component prepares the action.
    pub binding_id: BrokerBindingId,
    /// The invocation as it arrived.
    pub params: PluginActionInvokeParams,
    /// The declaration the first pass checked it against, which the second pass finds unchanged.
    pub declared: RegisteredAction,
    /// The arguments, in the declaration's order.
    pub arguments: Vec<WireNamedArgument>,
    /// The hash of the one encoding of the arguments this host will transmit.
    pub argument_hash: Digest256,
    /// The invocation's authority, as the component reads it.
    pub token: WireToken,
    /// What an action that offers an attachment to the agent needs besides.
    pub draft: Option<DraftNeeds>,
    /// Whether privacy mode stood when the invocation was accepted: the arguments a component is
    /// handed were made then, however long the preparation waits for a place.
    pub private: bool,
}

/// What an action that offers an attachment from a draft needs to be prepared: the actor it is for,
/// the action that owns the claim, what the package contributes, the attachment the invocation
/// names, and the place its report will take.
#[derive(Debug)]
pub struct DraftNeeds {
    actor: ActorId,
    action_id: ActionId,
    contribution: kr_plugin_sdk::effect::AttachmentContribution,
    application_instance_id: kr_protocol::ids::ApplicationInstanceId,
    transfer_id: TransferId,
    /// Taken by the claim, which is the only thing that uses it.
    slot: std::sync::Mutex<Option<ReportSlot>>,
}

/// What preparation hands the second pass.
#[derive(Debug)]
pub struct Preparation {
    /// The binding that prepared it.
    pub binding_id: BrokerBindingId,
    /// The declaration the first pass checked it against.
    pub declared: RegisteredAction,
    /// The draft the invocation acts on, as it stood when it was claimed.
    pub draft: Option<DraftSnapshot>,
    /// The effect to compare, or why there is none.
    pub effect: Result<PreparedEffect>,
    /// The offer the control daemon claimed for the action, until the action reports it.
    pub claim: Option<ClaimHold>,
}

/// Where a binding's component stands, as an action meets it.
enum Standing {
    /// Registered with the plugin runtime.
    Registered,
    /// Not registered yet, or not any longer, and the link will register it.
    Waiting(Option<String>),
    /// Never to be registered: the broker refused its component, because the admissions and the
    /// package's manifest name different ones, or the worker disabled it. A package that ships no
    /// component declares no action one prepares, so the action cannot be made.
    Never(String),
}

impl Standing {
    fn of(
        binding: &crate::broker::Binding,
        reported: Option<&(ComponentState, Option<String>)>,
    ) -> Self {
        if let Some(refusal) = binding
            .component
            .as_ref()
            .and_then(|component| component.refusal.as_ref())
        {
            return Self::Never(refusal.clone());
        }
        if let Some(why) = binding.rich_disabled.as_ref() {
            return Self::Never(format!("it is disabled: {why}"));
        }
        match reported {
            Some((ComponentState::Registered, _)) => Self::Registered,
            Some((ComponentState::Disabled, reason)) => Self::Never(
                reason
                    .clone()
                    .unwrap_or_else(|| "the plugin runtime disabled it".to_owned()),
            ),
            // The runtime lost, or refused, the component; the link offers it again after a delay.
            Some((ComponentState::Unavailable, reason)) => Self::Waiting(reason.clone()),
            Some((ComponentState::Pending, reason)) => Self::Waiting(reason.clone()),
            // Nothing reported yet: the link registers a binding it has not seen in its next pass.
            None => Self::Waiting(None),
        }
    }
}

impl Broker {
    /// Returns what this worker asks the control daemon about drafts.
    #[must_use]
    pub fn drafts(&self) -> Arc<crate::daemon_link::Drafts> {
        Arc::clone(&self.drafts)
    }

    /// Records how the package of one binding contributes attachments, as its manifest declares
    /// it. A binding made from a package has this from its manifest; this is for a binding made
    /// without one.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UnknownSubject`] when this broker holds no such binding.
    pub fn register_attachments(
        &self,
        binding_id: BrokerBindingId,
        attachments: Option<kr_plugin_sdk::effect::AttachmentContribution>,
    ) -> Result<()> {
        self.state()
            .bindings
            .get_mut(&binding_id)
            .ok_or_else(|| crate::broker::unknown_binding(binding_id))?
            .attachments = attachments;
        Ok(())
    }

    /// Returns the handle the plugin runtime's link publishes its connection through.
    #[must_use]
    pub fn component_calls(&self) -> Arc<ComponentCalls> {
        Arc::clone(&self.component_calls)
    }

    /// Checks an invocation's arguments against the parameters its action declares.
    ///
    /// Every route an invocation takes is held to the declaration, so an argument no declaration
    /// names, a required one that is missing, and a value of the wrong kind or outside its bounds
    /// are refused before anything is admitted, whatever the action does.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::InvalidArgument`] for any of those.
    pub fn check_declared_arguments(
        declared: &RegisteredAction,
        params: &PluginActionInvokeParams,
    ) -> Result<()> {
        read_arguments(declared, &Self::executable_arguments(params)?).map(|_| ())
    }

    /// Checks that an invocation names a pending request only when its action answers one.
    ///
    /// The resource an invocation names says which request an answer resolves, and it is part of
    /// the subject a plugin action is held under. An action that answers nothing therefore names
    /// none: a call could otherwise change the subject of a prompt by naming an open approval, and
    /// pass the hold an uncertain prompt leaves. An answer that names none is refused where the
    /// answer is read.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::InvalidArgument`] when the action answers no pending request and the
    /// call names one.
    pub fn check_resource_named(
        declared: &RegisteredAction,
        params: &PluginActionInvokeParams,
    ) -> Result<()> {
        if declared.decision.is_none() && params.resource_id.is_present() {
            return Err(BrokerError::invalid(format!(
                "{} answers no pending request, and this call names one",
                params.action
            )));
        }
        Ok(())
    }

    /// Checks what can be checked of a component's action before anything is prepared, and
    /// returns what preparing it needs.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::InvalidArgument`] when the arguments are not the declared ones,
    /// [`BrokerError::ResourceUnavailable`] when the component is not registered with the plugin
    /// runtime yet or any longer (the link registers it, and again after the runtime was lost),
    /// and [`BrokerError::UnsupportedCapability`] when it never will be: the broker refused it
    /// (the admissions and the package's manifest name different components), or it is disabled.
    /// A component the runtime refused is offered again by the link after a delay, so it is
    /// waited for. An action that offers an attachment is refused `UNSUPPORTED_CAPABILITY` when its
    /// package does not contribute attachments by an upload to the upstream, or the action does
    /// not declare the one parameter that names the attachment.
    pub fn prepare_request(
        &self,
        caller: &Caller,
        action_id: ActionId,
        binding_id: BrokerBindingId,
        params: &PluginActionInvokeParams,
    ) -> Result<PreparationRequest> {
        let (declared, standing, attachments) = {
            let held = self.state();
            let binding = held
                .bindings
                .get(&binding_id)
                .ok_or_else(|| crate::broker::unknown_binding(binding_id))?;
            let declared = binding
                .actions
                .get(&params.action)
                .cloned()
                .ok_or_else(|| {
                    BrokerError::unknown(format!(
                        "{} is not an action {} registered",
                        params.action, params.plugin_id
                    ))
                })?;
            (
                declared,
                Standing::of(binding, held.component_states.get(&binding_id)),
                binding.attachments.clone(),
            )
        };
        if !declared.component {
            return Err(BrokerError::invalid(format!(
                "{} is not prepared by a component",
                params.action
            )));
        }
        let encoded = Self::executable_arguments(params)?;
        let invocation = read_arguments(&declared, &encoded)?;
        // What an action that offers an attachment needs is settled before the component's
        // standing, because what can only be mended by a change is said before what can pass.
        let draft = if declared.needs_draft {
            Some(self.draft_needs(
                caller,
                action_id,
                params,
                &declared,
                &invocation,
                attachments.as_ref(),
            )?)
        } else {
            None
        };
        let action = &params.action;
        match standing {
            Standing::Registered => {}
            // What is not there yet, or not there now, can be there when the same request is made
            // again: the link registers the component, and registers it again after the runtime
            // has been lost.
            Standing::Waiting(reason) => {
                return Err(BrokerError::ResourceUnavailable {
                    detail: format!(
                        "{action}'s component is not registered with the plugin runtime yet{}",
                        reason.map_or_else(String::new, |reason| format!(": {reason}"))
                    ),
                });
            }
            // What only a change can mend.
            Standing::Never(reason) => {
                return Err(BrokerError::UnsupportedCapability {
                    detail: format!("{action}'s component cannot be prepared: {reason}"),
                });
            }
        }
        if self.component_calls.client().is_none() {
            return Err(BrokerError::ResourceUnavailable {
                detail: "the plugin runtime is not connected".to_owned(),
            });
        }
        let hash = Digest256::from_bytes(kr_cbor::sha256(&encoded));
        let token = WireToken {
            actor_id: caller.actor_id.to_string(),
            grant_id: caller
                .grant_id
                .map_or_else(String::new, |grant| grant.to_string()),
            binding_revision: params.target.binding_revision.get(),
            thread_revision: None,
            action_id: params.action.to_string(),
            parameter_hash: hash.as_bytes().to_vec(),
            // Set from the deadline of the call when the component is asked.
            expires_at_ms: 0,
        };
        Ok(PreparationRequest {
            binding_id,
            params: params.clone(),
            declared,
            arguments: invocation.iter().map(wire_argument_of).collect(),
            argument_hash: hash,
            token,
            draft,
            private: self.observation.is_private(),
        })
    }

    /// Checks what an action that offers an attachment needs before the component is asked.
    ///
    /// The package must contribute attachments by an upload to the upstream (the only way a worker
    /// offers one), the action must declare the one parameter that names the attachment, this
    /// worker must have a control daemon to read the draft from, and a place for the report of the
    /// offer must be free.
    fn draft_needs(
        &self,
        caller: &Caller,
        action_id: ActionId,
        params: &PluginActionInvokeParams,
        declared: &RegisteredAction,
        invocation: &[ActionArgument],
        attachments: Option<&kr_plugin_sdk::effect::AttachmentContribution>,
    ) -> Result<DraftNeeds> {
        use kr_plugin_sdk::effect::AttachmentInsertion;
        let action = &params.action;
        if !params.draft_id.is_present() {
            return Err(BrokerError::PreconditionFailed {
                detail: format!("{action} acts on a draft and this call named none"),
            });
        }
        let contribution = attachments.ok_or_else(|| BrokerError::UnsupportedCapability {
            detail: format!(
                "{action} offers an attachment and its package declares no attachments"
            ),
        })?;
        if contribution.insertion != AttachmentInsertion::UpstreamUpload {
            return Err(BrokerError::UnsupportedCapability {
                detail: format!(
                    "{action}'s package inserts an attachment by {:?}, and a worker offers one only \
                     by an upload to the upstream",
                    contribution.insertion
                ),
            });
        }
        let mut handles = declared
            .parameters
            .parameters
            .iter()
            .filter(|parameter| matches!(parameter.kind, ParameterKind::AttachmentHandle {}));
        let (Some(parameter), None) = (handles.next(), handles.next()) else {
            return Err(BrokerError::UnsupportedCapability {
                detail: format!("{action} declares no single parameter that names its attachment"),
            });
        };
        let named = invocation
            .iter()
            .find(|argument| argument.name == parameter.name)
            .and_then(|argument| match &argument.value {
                ArgumentValue::AttachmentHandle { handle } => Some(handle.as_str()),
                _ => None,
            })
            .ok_or_else(|| {
                BrokerError::invalid(format!("{action} names no attachment to offer"))
            })?;
        let transfer_id = named.parse::<TransferId>().map_err(|_| {
            BrokerError::invalid(format!("{named} is not the identifier of an attachment"))
        })?;
        if self.drafts.link().is_none() {
            return Err(BrokerError::UnsupportedCapability {
                detail: "this worker has no control daemon to read a draft from".to_owned(),
            });
        }
        let slot = self
            .drafts
            .reserve()
            .ok_or_else(|| BrokerError::ResourceUnavailable {
                detail: "reports of earlier offers are still waiting for the control daemon"
                    .to_owned(),
            })?;
        Ok(DraftNeeds {
            actor: caller.actor_id.clone(),
            action_id,
            contribution: contribution.clone(),
            application_instance_id: params.target.subject.application_instance_id,
            transfer_id,
            slot: std::sync::Mutex::new(Some(slot)),
        })
    }

    /// Asks the component to prepare the action, and compares what it proposes with the
    /// invocation and the declaration.
    ///
    /// An action that offers an attachment first reads the draft from the control daemon and checks
    /// the binding against what its package declares; and once the plan is the invocation's own,
    /// and only if `still_accepted` says the action has not been cancelled or fenced meanwhile, it
    /// claims the binding for the offer. The claim is last, so that everything that can refuse the
    /// action has refused it before a binding is marked.
    ///
    /// One bound covers all of it, from the read of the draft to the claim.
    ///
    /// Nothing here is held across a call: not this broker's lock, not the session's.
    pub async fn prepare(
        &self,
        request: &PreparationRequest,
        within: Duration,
        still_accepted: &(dyn Fn() -> bool + Sync),
    ) -> Preparation {
        let until = tokio::time::Instant::now() + within.min(PREPARATION_DEADLINE);
        let mut claim = None;
        let mut snapshot = None;
        let effect = async {
            // The attempt the binding was at when the draft was read: the claim is made for it, so a
            // binding bound again since is a claim the daemon refuses.
            let mut attempt = None;
            if let Some(needs) = request.draft.as_ref() {
                attempt = Some(self.read_draft(needs, request, until).await?);
            }
            let effect = self.propose(request, until).await?;
            if let (Some(needs), Some(attempt)) = (request.draft.as_ref(), attempt) {
                if !still_accepted() {
                    return Err(BrokerError::PreconditionFailed {
                        detail: format!(
                            "{} was cancelled or revoked while it was prepared",
                            request.params.action
                        ),
                    });
                }
                let (hold, facts, attachment) =
                    self.claim_draft(needs, request, attempt, until).await?;
                snapshot = Some(DraftSnapshot {
                    draft_id: facts.draft_id,
                    revision: U64::new(facts.revision.get()),
                    attachment: Some(attachment),
                });
                claim = Some(hold);
            }
            Ok(effect)
        }
        .await;
        Preparation {
            binding_id: request.binding_id,
            declared: request.declared.clone(),
            draft: snapshot,
            effect,
            claim,
        }
    }

    /// Reads the draft the invocation names and checks that the binding it offers is the one its
    /// package declares an offer for.
    async fn read_draft(
        &self,
        needs: &DraftNeeds,
        request: &PreparationRequest,
        until: tokio::time::Instant,
    ) -> Result<U64> {
        let draft_id = request.params.draft_id.as_ref().copied().ok_or_else(|| {
            BrokerError::PreconditionFailed {
                detail: "this call named no draft".to_owned(),
            }
        })?;
        let facts = self
            .drafts
            .facts(&needs.actor, draft_id, left_until(until))
            .await?;
        check_declared_attachment(needs, &facts, &request.params.action)
    }

    /// Claims the binding for the offer, and holds the claim until the action reports it.
    async fn claim_draft(
        &self,
        needs: &DraftNeeds,
        request: &PreparationRequest,
        attempt: U64,
        until: tokio::time::Instant,
    ) -> Result<(ClaimHold, DraftFacts, ClaimedAttachment)> {
        let draft_id = request.params.draft_id.as_ref().copied().ok_or_else(|| {
            BrokerError::PreconditionFailed {
                detail: "this call named no draft".to_owned(),
            }
        })?;
        let slot = needs
            .slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .ok_or_else(|| BrokerError::PreconditionFailed {
                detail: "the place for this action's report was already used".to_owned(),
            })?;
        let begin =
            InsertionBegin {
                action_id: needs.action_id,
                draft_id,
                transfer_id: needs.transfer_id,
                attempt,
                max_count: U64::new(u64::from(needs.contribution.max_count.get())),
                deadline_boot_ms: U64::new(kr_ipc::clock::boot_elapsed_ms().saturating_add(
                    u64::try_from(left_until(until).as_millis()).unwrap_or(u64::MAX),
                )),
                at_submission: false,
            };
        let (hold, claimed) = self
            .drafts
            .begin(&needs.actor, slot, begin, left_until(until))
            .await?;
        // What the frame to the upstream names comes from the claim and from nowhere else: the
        // binding as the daemon holds it now, and the grant it issued over the one file.
        let attachment = claimed_attachment(&claimed, needs.transfer_id)?;
        Ok((hold, claimed.facts, attachment))
    }

    async fn propose(
        &self,
        request: &PreparationRequest,
        until: tokio::time::Instant,
    ) -> Result<PreparedEffect> {
        let client =
            self.component_calls
                .client()
                .ok_or_else(|| BrokerError::ResourceUnavailable {
                    detail: "the plugin runtime is not connected".to_owned(),
                })?;
        // One bound for the whole of it: the wait for a place and the call both spend the time
        // that is left, and the token the component is given expires with it.
        let place = tokio::time::timeout_at(
            until,
            Arc::clone(&self.component_calls.running).acquire_owned(),
        )
        .await
        .map_err(|_| BrokerError::ResourceUnavailable {
            detail: format!(
                "{MAX_PREPARATIONS} actions are being prepared already, and this one was not \
                 reached in time"
            ),
        })?
        .map_err(|_| BrokerError::ResourceUnavailable {
            detail: "preparations are no longer accepted".to_owned(),
        })?;
        // The client waits for the call's deadline and then for the round trip. With less left
        // than the round trip there is no call to give, and none is made.
        let remaining = until.saturating_duration_since(tokio::time::Instant::now());
        let Some(call) = remaining
            .checked_sub(ROUND_TRIP_ALLOWANCE)
            .filter(|call| call.as_millis() > 0)
        else {
            return Err(BrokerError::ResourceUnavailable {
                detail: "the time to prepare this action ran out before the component was asked"
                    .to_owned(),
            });
        };
        // The connection's words are withheld before the hand-over, not after the answer: a call
        // that is written and then times out may still have been read, and arguments made in
        // privacy mode stay made in it.
        self.observation.expose(request.binding_id, request.private);
        let token = WireToken {
            expires_at_ms: kr_ipc::now_ms()
                .get()
                .saturating_add(u64::try_from(remaining.as_millis()).unwrap_or(u64::MAX)),
            ..request.token.clone()
        };
        let called = client
            .prepare_action(
                BindingId::new(request.binding_id.get()),
                token,
                request.arguments.clone(),
                call,
            )
            .await;
        drop(place);
        #[cfg(feature = "testing")]
        self.component_calls.hold.pause().await;
        // What the runtime says of a component, and what a component says of itself, is made of what
        // it was handed, and a component handed anything in privacy mode, or on a connection it
        // stood on, has its words withheld from what a person is told. A reply that was written on
        // a connection since replaced is judged as withheld: what the lane holds now is the next
        // connection's, and cannot say what this one was handed.
        let withheld =
            self.observation.words_withheld() || !self.component_calls.is_current(&client);
        let called = called.map_err(|error| not_asked(error, withheld))?;
        if let Some(fault) = called.fault {
            return Err(declined(&request.params.action, fault, withheld));
        }
        let plan = called.plan.ok_or_else(|| {
            BrokerError::InvalidArgument(format!(
                "{}'s component answered with no plan",
                request.params.action
            ))
        })?;
        effect_of(&plan, request, withheld)
    }
}

/// What a person is told when the runtime could not be asked to prepare an action.
///
/// The runtime's words, and the reason it disabled a component for, are made of what the component
/// was handed. Once privacy mode has stood on the connection (`withheld`) they are not repeated.
fn not_asked(error: ServiceError, withheld: bool) -> BrokerError {
    match error {
        // What a person has to change: a component the runtime has disabled for the binding's life.
        ServiceError::Disabled { .. } if withheld => BrokerError::UnsupportedCapability {
            detail: "the component is disabled; the runtime's words are withheld for privacy mode"
                .to_owned(),
        },
        ServiceError::Disabled { reason } => BrokerError::UnsupportedCapability {
            detail: format!("the component is disabled: {reason}"),
        },
        // What the runtime refused, in words the component can have chosen.
        ServiceError::Protocol { .. } if withheld => BrokerError::ResourceUnavailable {
            detail: "the plugin runtime refused to ask the component to prepare the action; its \
                     words are withheld for privacy mode"
                .to_owned(),
        },
        // What did not answer this time: a runtime that is gone or slow, and a component that used
        // its whole allowance. Asking again can succeed.
        other => BrokerError::ResourceUnavailable {
            detail: format!("the component could not be asked to prepare the action: {other}"),
        },
    }
}

/// What a person is told when the component declined to prepare an action: its fault, unless the
/// words are withheld.
fn declined(action: &impl std::fmt::Display, fault: String, withheld: bool) -> BrokerError {
    let fault = if withheld {
        "its words are withheld for privacy mode".to_owned()
    } else {
        fault
    };
    BrokerError::InvalidArgument(format!(
        "{action}'s component declined to prepare it: {fault}"
    ))
}

/// Reads an invocation's arguments, as the declaration says each one is.
///
/// The encoding is the one every caller already uses: a JSON object whose members are plain values.
/// What a member's value means is the declared kind of the parameter it names, so the encoding
/// needs no tagging and cannot be read two ways. A value that is not an object, a `null`, a member
/// the declaration does not name, a number that is not a whole number within the exactly
/// representable range, and a value of the wrong kind are all refused, and the list that comes
/// back is in the declaration's order.
///
/// # Errors
///
/// Returns [`BrokerError::InvalidArgument`] for any of those, and for a list the declaration's own
/// schema does not accept (a missing required parameter, a value out of its bounds).
fn read_arguments(declared: &RegisteredAction, encoded: &[u8]) -> Result<Vec<ActionArgument>> {
    let value: serde_json::Value = serde_json::from_slice(encoded).map_err(|error| {
        BrokerError::invalid(format!(
            "{}'s parameters will not read: {error}",
            declared.name
        ))
    })?;
    let serde_json::Value::Object(members) = value else {
        return Err(BrokerError::invalid(format!(
            "{}'s parameters are an object of the declared parameters' values",
            declared.name
        )));
    };
    for name in members.keys() {
        if !declared
            .parameters
            .parameters
            .iter()
            .any(|parameter| parameter.name.as_str() == name)
        {
            return Err(BrokerError::invalid(format!(
                "{} does not declare a parameter named {name}",
                declared.name
            )));
        }
    }
    let mut arguments = Vec::new();
    for parameter in &declared.parameters.parameters {
        let Some(given) = members.get(parameter.name.as_str()) else {
            continue;
        };
        let wrong = || {
            BrokerError::invalid(format!(
                "the parameter {} of {} does not accept this value",
                parameter.name, declared.name
            ))
        };
        let value = match (&parameter.kind, given) {
            (ParameterKind::Text { .. }, serde_json::Value::String(text)) => {
                ArgumentValue::Text { text: text.clone() }
            }
            (ParameterKind::Integer { .. }, serde_json::Value::Number(number)) => {
                let whole = number.as_i64().ok_or_else(wrong)?;
                ArgumentValue::Integer {
                    value: SafeInt::new(whole).map_err(|_| wrong())?,
                }
            }
            (ParameterKind::Boolean {}, serde_json::Value::Bool(decision)) => {
                ArgumentValue::Boolean { value: *decision }
            }
            (ParameterKind::Choice { .. }, serde_json::Value::String(choice)) => {
                ArgumentValue::Choice {
                    choice_id: ParameterName::new(choice.as_str()).map_err(|_| wrong())?,
                }
            }
            (ParameterKind::AttachmentHandle {}, serde_json::Value::String(handle)) => {
                ArgumentValue::AttachmentHandle {
                    handle: handle.clone(),
                }
            }
            (ParameterKind::NodeRef {}, serde_json::Value::String(node)) => {
                ArgumentValue::NodeRef {
                    node_id: NodeId::new(node.as_str()).map_err(|_| wrong())?,
                }
            }
            _ => return Err(wrong()),
        };
        arguments.push(ActionArgument {
            name: parameter.name.clone(),
            value,
        });
    }
    declared
        .parameters
        .check(&ActionInvocation {
            action_id: kr_plugin_sdk::ids::ActionName::new(declared.name.as_str())
                .map_err(|error| BrokerError::invalid(format!("{}: {error}", declared.name)))?,
            resource_id: Nullable::null(),
            arguments: arguments.clone(),
        })
        .map_err(|error| {
            BrokerError::invalid(format!("{}'s parameters: {error}", declared.name))
        })?;
    Ok(arguments)
}

fn wire_argument_of(argument: &ActionArgument) -> WireNamedArgument {
    WireNamedArgument {
        name: argument.name.to_string(),
        value: match &argument.value {
            ArgumentValue::Text { text } => WireArgument::Text(text.clone()),
            ArgumentValue::Integer { value } => WireArgument::Integer(value.get()),
            ArgumentValue::Boolean { value } => WireArgument::Boolean(*value),
            ArgumentValue::Choice { choice_id } => WireArgument::Choice(choice_id.to_string()),
            ArgumentValue::AttachmentHandle { handle } => {
                WireArgument::AttachmentHandle(handle.clone())
            }
            ArgumentValue::NodeRef { node_id } => WireArgument::NodeRef(node_id.to_string()),
        },
    }
}

/// The attachment a claim made over, as the frame to the upstream names it.
///
/// A claim whose grant covers another file than the binding it claimed is not one this worker
/// offers: the frame would send the receiver to a file that is not the attachment.
fn claimed_attachment(
    claim: &kr_protocol::insertion::InsertionClaim,
    transfer_id: TransferId,
) -> Result<ClaimedAttachment> {
    let binding = claim
        .facts
        .bindings
        .iter()
        .find(|binding| binding.transfer_id == transfer_id)
        .filter(|_| claim.grant.transfer_id == transfer_id)
        .ok_or_else(|| BrokerError::PreconditionFailed {
            detail: format!("the claim made for {transfer_id} does not cover it"),
        })?;
    Ok(ClaimedAttachment {
        transfer_id,
        media_type: binding.media_type.clone(),
        byte_len: binding.byte_len,
        content_digest: binding.content_digest,
        path: claim.grant.host_path.clone(),
        expires_at_ms: claim.grant.expires_at_ms,
        environment_id: claim.grant.environment_id,
    })
}

/// What is left of a bound.
fn left_until(until: tokio::time::Instant) -> Duration {
    until.saturating_duration_since(tokio::time::Instant::now())
}

/// Checks the draft against what the action's package declares it offers: the draft is for the
/// instance the call names, holds the attachment as a binding, and the attachment is what the
/// package's contribution accepts.
///
/// What the control daemon owns it decides when it claims the binding: that the draft is open, that
/// the binding is `recorded` and is a typed submission, and how many attachments the draft may
/// hold, which the claim is given the package's figure for. This checks what only the worker sees,
/// the package's declaration, so that an attachment the package would not take is refused before
/// anything is claimed.
fn check_declared_attachment(
    needs: &DraftNeeds,
    facts: &DraftFacts,
    action: &kr_protocol::broker::ActionName,
) -> Result<U64> {
    let contribution = &needs.contribution;
    let moved = |detail: String| BrokerError::PreconditionFailed { detail };
    if let Some(named) = facts.application_instance_id.as_ref()
        && *named != needs.application_instance_id
    {
        return Err(moved(format!(
            "{action} acts on a draft for another application instance"
        )));
    }
    let binding = facts
        .bindings
        .iter()
        .find(|binding| binding.transfer_id == needs.transfer_id)
        .ok_or_else(|| {
            BrokerError::invalid(format!(
                "{} is not bound to the draft {action} acts on",
                needs.transfer_id
            ))
        })?;
    if binding.byte_len.get() > contribution.max_bytes.get() {
        return Err(BrokerError::invalid(format!(
            "the package accepts {} bytes of an attachment and this one is {}",
            contribution.max_bytes.get(),
            binding.byte_len.get()
        )));
    }
    let media_type = binding.media_type.to_ascii_lowercase();
    let accepted = contribution.accepted_media_types.iter().any(|accepted| {
        let accepted = accepted.to_ascii_lowercase();
        accepted.strip_suffix("/*").map_or_else(
            || accepted == media_type,
            |family| {
                media_type
                    .split_once('/')
                    .is_some_and(|(kind, _)| kind == family)
            },
        )
    });
    if !accepted {
        return Err(BrokerError::invalid(format!(
            "the package does not accept {} as an attachment",
            binding.media_type
        )));
    }
    let declared = contribution
        .external_destination
        .as_ref()
        .map(|label| label.as_str());
    if binding.external_destination.as_ref().map(String::as_str) != declared {
        return Err(moved(format!(
            "the attachment was recorded to go to {:?} and the package declares {:?}",
            binding.external_destination.as_ref(),
            declared
        )));
    }
    Ok(binding.attempt)
}

/// Builds the effect to compare from the invocation, refusing a plan that disagrees with it.
///
/// The worker checks what it can before anything is claimed for the plan: that the plan is for the
/// action invoked, that it is of the class the declaration implies, that it carries the arguments
/// the component was given, and that its operation is the one the action declared. The broker
/// compares the operation again, against the declaration in force when the plan comes back, and
/// decides whether the binding holds the grant it needs, when the effect is validated.
fn effect_of(
    plan: &WirePlan,
    request: &PreparationRequest,
    withheld: bool,
) -> Result<PreparedEffect> {
    let action = &request.params.action;
    // A name the component chose is made of what it was handed, so it is not repeated once its
    // words are withheld.
    let named = |chosen: &str| {
        if withheld {
            "a name withheld for privacy mode".to_owned()
        } else {
            chosen.to_owned()
        }
    };
    if plan.action_id != action.as_str() {
        return Err(BrokerError::invalid(format!(
            "the component prepared {} and {action} was invoked",
            named(&plan.action_id)
        )));
    }
    let expected = request.declared.operation.map(class_of);
    if expected != Some(plan.class) {
        return Err(BrokerError::invalid(format!(
            "{action} is declared {} and the component prepared it as {}",
            expected.map_or("with no operation", |class| class.as_str()),
            plan.class.as_str()
        )));
    }
    if plan.arguments != request.arguments {
        return Err(BrokerError::invalid(format!(
            "the component prepared {action} with arguments other than the ones it was given"
        )));
    }
    let operation = match &plan.operation {
        WireOperation::UpstreamMethod { method, fields } => {
            if !fields.is_empty() {
                return Err(BrokerError::invalid(format!(
                    "the component's plan for {action} fills in fields of a routed method, and \
                     what leaves is the invocation's own arguments"
                )));
            }
            if method != action.as_str() {
                return Err(BrokerError::invalid(format!(
                    "the component's plan for {action} names the method {}, and the action \
                     goes out as {action}",
                    named(method)
                )));
            }
            PreparedOperation::UpstreamSubmit
        }
        WireOperation::UpstreamCancel => PreparedOperation::UpstreamCancel,
        WireOperation::UpstreamAttachment { attachment_id } => {
            let named_attachment = request
                .draft
                .as_ref()
                .map(|needs| needs.transfer_id.to_string());
            if named_attachment.as_deref() != Some(attachment_id.as_str()) {
                return Err(BrokerError::invalid(format!(
                    "the component's plan for {action} offers {}, and the invocation names {}",
                    named(attachment_id),
                    named_attachment.as_deref().unwrap_or("no attachment")
                )));
            }
            PreparedOperation::UpstreamAttachment
        }
        WireOperation::TerminalText(_) => PreparedOperation::TerminalText,
        WireOperation::Present => {
            return Err(BrokerError::invalid(format!(
                "the component's plan for {action} only redraws its document, and a presentation \
                 is a package's presentation implementation"
            )));
        }
    };
    // The operation the declaration names is the only one this action carries, and a plan that
    // proposes another is refused here, before anything is claimed for it. The broker compares it
    // again against the declaration in force when the plan comes back to be validated.
    if request.declared.operation != Some(operation) {
        return Err(BrokerError::invalid(format!(
            "the component's plan for {action} prepares a different operation than the one the \
             action declares"
        )));
    }
    Ok(PreparedEffect {
        action: action.clone(),
        class: kr_protocol::authority::EffectClass::Write,
        operation,
        draft_id: request.params.draft_id,
        argument_hash: request.argument_hash,
    })
}

/// The class an operation belongs to, as a package declares it.
const fn class_of(operation: PreparedOperation) -> DeclaredClass {
    match operation {
        PreparedOperation::UpstreamSubmit => DeclaredClass::UpstreamPrompt,
        PreparedOperation::UpstreamCancel => DeclaredClass::UpstreamCancel,
        PreparedOperation::UpstreamAttachment => DeclaredClass::UpstreamAttachment,
        PreparedOperation::TerminalText => DeclaredClass::TerminalInput,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// KR-REQ-24.27: what the runtime says when it will not ask a component to prepare an action
    /// (a refusal, or the reason it disabled the component for) is made of what the component was
    /// handed, so once privacy mode has stood on the connection a person is not told it. The words
    /// are told when it has not. The window in which the runtime has disabled a component and the
    /// worker has not yet heard of it cannot be held open by a running worker, so the mapping is
    /// decided here; the words a component declines with are shown through the product in
    /// kr-controller's `plugin_actions`.
    #[test]
    fn kr_req_24_27_the_words_a_refusal_carries_are_withheld_once_privacy_mode_has_stood() {
        let words = "an account number the component was handed";
        let told = |error: BrokerError| match error {
            BrokerError::UnsupportedCapability { detail }
            | BrokerError::ResourceUnavailable { detail } => detail,
            other => panic!("unexpected {other:?}"),
        };
        for error in [
            ServiceError::Disabled {
                reason: words.to_owned(),
            },
            ServiceError::Protocol {
                detail: words.to_owned(),
            },
        ] {
            assert!(told(not_asked(error.clone(), false)).contains(words));
            let withheld = told(not_asked(error, true));
            assert!(!withheld.contains(words), "{withheld}");
            assert!(withheld.contains("withheld"), "{withheld}");
        }
    }
    use kr_protocol::ids::{DraftId, DraftRevision, EnvironmentId, GrantId};
    use kr_protocol::insertion::{BindingFacts, InsertionClaim};
    use kr_protocol::scalars::{TimestampMs, Uuid};
    use kr_protocol::transfer::{AttachmentReadGrant, DraftState, InsertionMethod, InsertionState};

    fn transfer(byte: u8) -> TransferId {
        TransferId::new(Uuid::from_bytes([byte; 16]))
    }

    /// A claim over the attachment `bound`, with a grant over the file of the attachment `granted`.
    fn claim(bound: u8, granted: u8) -> InsertionClaim {
        InsertionClaim {
            facts: DraftFacts {
                draft_id: DraftId::new(Uuid::from_bytes([1; 16])),
                revision: DraftRevision::new(3),
                state: DraftState::Open,
                session_id: Nullable::null(),
                application_instance_id: Nullable::null(),
                bindings: vec![BindingFacts {
                    transfer_id: transfer(bound),
                    attempt: U64::new(1),
                    insertion_method: InsertionMethod::TypedSubmission,
                    state: InsertionState::Inserting,
                    media_type: "image/png".to_owned(),
                    byte_len: U64::new(64),
                    content_digest: Digest256::from_bytes([7; 32]),
                    external_destination: Nullable::null(),
                }],
            },
            grant: AttachmentReadGrant {
                grant_id: GrantId::new(Uuid::from_bytes([2; 16])),
                environment_id: EnvironmentId::new(Uuid::from_bytes([3; 16])),
                transfer_id: transfer(granted),
                insertion_method: InsertionMethod::TypedSubmission,
                host_path: "/staging/file.png".to_owned(),
                expires_at_ms: TimestampMs::new(9),
            },
        }
    }

    /// The frame names the file of the attachment the offer is for. A claim whose grant covers
    /// another file, or whose facts do not hold the binding, would send the receiver to a file that
    /// is not the attachment, and the worker offers nothing on it.
    #[test]
    fn a_claim_over_another_file_than_the_attachment_is_not_offered() {
        let named = claimed_attachment(&claim(5, 5), transfer(5)).expect("a claim that covers it");
        assert_eq!(named.transfer_id, transfer(5));
        assert_eq!(named.path, "/staging/file.png");
        assert_eq!(named.byte_len, U64::new(64));

        let other_grant = claimed_attachment(&claim(5, 6), transfer(5));
        assert!(
            matches!(other_grant, Err(BrokerError::PreconditionFailed { .. })),
            "{other_grant:?}"
        );
        let other_binding = claimed_attachment(&claim(6, 5), transfer(5));
        assert!(
            matches!(other_binding, Err(BrokerError::PreconditionFailed { .. })),
            "{other_binding:?}"
        );
    }
}
