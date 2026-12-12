//! The pairing and owner-confirmation methods, as the daemon serves them to its two ingresses.
//!
//! A local caller and a paired device reach the same handlers, and each arrives with a
//! [`Caller`] the ingress built from what it authenticated: the operating-system identity of a
//! local socket, or the device record an authorised connection was admitted under. What a caller
//! may then do is the pairing service's decision, not the ingress's: the issuing owner of an
//! invitation is exact, and an owner device is a live device whose grant holds host management.
//!
//! The pairing state machines are synchronous and write their records before they answer, so each
//! call runs on a blocking thread, and the daemon's own tasks never wait on a disk write. A
//! mutation carries its admission with it onto that thread: the registration and the deadline it
//! was admitted under are asked again inside the transaction that writes its effect, because the
//! wait for the thread, for the invitation's lock, for the owner's confirmation and for the
//! database can each outlast either.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use kr_pairing::confirm::HostEnrolment;
use kr_protocol::actor::ActorIngress;
use kr_protocol::confirmation::{
    ConfirmationSubject, HostClockEstablishParams, OwnerConfirmationCompleteParams,
    OwnerConfirmationPendingParams, OwnerConfirmationRequestParams, TransferControlPlan,
};
use kr_protocol::envelope::{MutationRequest, ParamsValue};
use kr_protocol::error::ErrorCode;
use kr_protocol::ids::{AuthorityRevision, ConnectionId};
use kr_protocol::invitation::{PairCancelParams, PairConfirmParams, PairInviteParams};
use kr_protocol::method::Method;
use kr_protocol::preauth::PairStatusParams;
use kr_protocol::scalars::Digest256;
use kr_transport::clock::ContinuousInstant;

pub use super::devices::CommitFn;
pub use super::invitations::Admission;
use super::invitations::noted_as_a_copy;
use super::owner::{Caller, Listed};
use super::pairing::PairingHost;
use super::rendezvous::Life;
use crate::authority::AdmittedMutation;
use crate::error::{ControllerError, Result};
use crate::given::{Given, Recorded};
use crate::service::Controller;

/// Returns true for the methods this module serves.
///
/// `pair.redeem` and `pair.finish` are not among them: an unpaired candidate reaches those through
/// the transport's pre-authorisation surface, which [`PairingHost`] implements directly.
#[must_use]
pub const fn serves(method: Method) -> bool {
    matches!(
        method,
        Method::PairInvite
            | Method::PairConfirm
            | Method::PairCancel
            | Method::PairStatus
            | Method::OwnerConfirmationRequest
            | Method::OwnerConfirmationPending
            | Method::OwnerConfirmationComplete
            | Method::HostClockEstablish
            | Method::OwnerSignerEnrol
            | Method::OwnerSignerList
            | Method::OwnerSignerRemove
    )
}

/// The refusal of a presence signer's method: this host records no presence signer, so no owner
/// confirmation of one can stand.
fn no_presence_signer() -> ControllerError {
    ControllerError::Refused {
        code: ErrorCode::OwnerConfirmationRequired,
        detail: "no owner confirmation of a presence signer can stand on this host".to_owned(),
    }
}

/// What a pairing mutation carries to its effect so that the effect can hold its registration
/// standing through its commit: runs the commit it is handed while the registration, the fence and
/// the deadline it was admitted under are held (`Controller::pairing_guard`).
pub type CommitGuard = Arc<CommitFn>;

impl Controller {
    /// Returns the check a recorded answer of one pairing mutation is owed: its connection's
    /// registration under the revision it was admitted at, and the fence this host owes, without
    /// the deadline a receipt outlives. A mutation admitted under no revision has no registration
    /// to answer under.
    pub(crate) fn pairing_standing(
        self: &Arc<Self>,
        connection_id: ConnectionId,
        admitted: Option<AuthorityRevision>,
    ) -> Admission {
        let controller = Arc::clone(self);
        Arc::new(move || controller.check_retained_answer(connection_id, admitted))
    }

    /// Returns how much of its time one mutation has left: what its accepted deadline leaves on the
    /// continuous clock, read each time it is asked.
    ///
    /// A mutation that carries no freshness has none left, so nothing is sent again for it.
    pub(crate) fn pairing_life(self: &Arc<Self>, deadline: Option<ContinuousInstant>) -> Life {
        let controller = Arc::clone(self);
        Arc::new(move || {
            deadline.map_or(std::time::Duration::ZERO, |deadline| {
                deadline.saturating_duration_since(controller.continuous_now())
            })
        })
    }

    /// Returns the guard of one mutation's commit: its registration under the revision it was
    /// admitted at and the deadline it was accepted with, held from the check to the end of the
    /// commit it is handed ([`Self::under_registration`]).
    ///
    /// The guard asks the registration once as it takes the hold. A commit that waits for a lock
    /// after that, as the establishment of the clock does for the clock trust state and the
    /// directory's connection, asks the registration again once it holds them
    /// ([`Self::pairing_admission`]); the hold is taken before either, in the order on
    /// `Controller::commit_hold`.
    ///
    /// A mutation that carries no freshness at all may be answered from what this host already
    /// holds and may not write, so its guard refuses.
    pub(crate) fn pairing_guard(
        self: &Arc<Self>,
        connection_id: ConnectionId,
        admitted: Option<AuthorityRevision>,
        deadline: Option<ContinuousInstant>,
    ) -> CommitGuard {
        let (Some(admitted_revision), Some(deadline)) = (admitted, deadline) else {
            return Arc::new(|_| {
                Err(ControllerError::WindowExpired {
                    detail: "this action carries no freshness, so it may be answered from what \
                             this host holds and may not write"
                        .to_owned(),
                })
            });
        };
        let controller = Arc::clone(self);
        let carried = AdmittedMutation {
            connection_id,
            admitted_revision,
            deadline: Some(deadline),
        };
        Arc::new(move |commit| {
            #[cfg(test)]
            controller.owner.pauses.before_the_registration_hold.wait();
            controller
                .under_registration(&carried, commit)
                .and_then(|committed| committed)
        })
    }

    /// Serves one pairing or owner-confirmation read.
    ///
    /// # Errors
    ///
    /// Returns `HOST_NOT_CONFIGURED` on a host that is not on the network, and the refusal the
    /// pairing service decides.
    pub(crate) async fn pairing_read(
        self: &Arc<Self>,
        caller: Caller,
        method: Method,
        params: &ParamsValue,
    ) -> Result<ParamsValue> {
        match method {
            Method::PairStatus => {
                let pairing = self.pairing_service()?;
                let params: PairStatusParams = decode(params)?;
                if caller.device.is_some() {
                    blocking(move || pairing.device_status(&caller, &params)).await
                } else {
                    blocking(move || pairing.owner_status(&caller, &params)).await
                }
            }
            // The challenges are the daemon's, networked or not.
            Method::OwnerConfirmationPending => {
                let setup = decode_pending_params(params)?.setup;
                let listed = self.pairing_pending(caller, setup).await?;
                encode(&listed.full)
            }
            Method::OwnerSignerList => Err(no_presence_signer()),
            _ => Err(ControllerError::InvalidArgument(format!(
                "{} is not a read the pairing service serves",
                method.as_str()
            ))),
        }
    }

    /// Lists the owner's outstanding confirmations for `caller`: both lists and the bound of the
    /// lease the first was decided under, which the local door writes the reply under.
    ///
    /// # Errors
    ///
    /// Returns the refusal of a caller without owner authority.
    pub(crate) async fn pairing_pending(
        self: &Arc<Self>,
        caller: Caller,
        setup: bool,
    ) -> Result<Listed> {
        let owner = Arc::clone(&self.owner);
        tokio::task::spawn_blocking(move || owner.pending_for(&caller, setup))
            .await
            .map_err(|_| ControllerError::Uncertain {
                detail: "the pairing step stopped before it answered".to_owned(),
            })?
    }

    /// Returns what a repeated pairing mutation is owed, when its action already has an outcome.
    ///
    /// Asked before a first admission's freshness, like every other retained action on this host.
    pub(crate) async fn pairing_retained(
        self: &Arc<Self>,
        caller: Caller,
        method: Method,
        mutation: &MutationRequest,
    ) -> Option<Recorded<Result<ParamsValue>>> {
        self.pairing_retained_answer(caller, method, mutation)
            .await
            .map(Recorded::read)
    }

    /// The frame the record gives, before it is marked as read from a record.
    async fn pairing_retained_answer(
        self: &Arc<Self>,
        caller: Caller,
        method: Method,
        mutation: &MutationRequest,
    ) -> Option<Result<ParamsValue>> {
        if !serves(method) {
            return None;
        }
        let digest = match mutation_digest(mutation, &caller) {
            Ok(digest) => digest,
            Err(error) => return Some(Err(error)),
        };
        let action = (mutation.action_id, digest);
        // The owner-confirmation methods and the establishment of the clock are answered from the
        // daemon's own authority, which a host off the network has; the rest are the pairing
        // service's, which only a host on the network has.
        let owner = Arc::clone(&self.owner);
        let pairing = if matches!(
            method,
            Method::OwnerConfirmationRequest
                | Method::OwnerConfirmationComplete
                | Method::HostClockEstablish
        ) {
            None
        } else {
            Some(self.pairing_service().ok()?)
        };
        let mutation = mutation.clone();
        tokio::task::spawn_blocking(move || match (method, pairing) {
            (Method::OwnerConfirmationRequest, _) => owner
                .requested(&caller, action)
                .map(|answer| answer.and_then(|answer| encode(&answer))),
            (Method::OwnerConfirmationComplete, _) => owner
                .completed(&caller, action)
                .map(|answer| answer.and_then(|answer| encode(&answer))),
            (Method::HostClockEstablish, _) => owner
                .established(&caller, action)
                .map(|answer| answer.and_then(|answer| encode(&answer))),
            (_, Some(pairing)) => pairing.retained(&caller, &mutation, digest),
            (_, None) => None,
        })
        .await
        .unwrap_or_else(|_| {
            Some(Err(ControllerError::Uncertain {
                detail: "the pairing lookup stopped before it answered".to_owned(),
            }))
        })
    }

    /// Serves one pairing or owner-confirmation mutation.
    ///
    /// An answer read from the record of an earlier submission of the action is given as a copy,
    /// and goes back only while `retained` ([`Self::pairing_standing`]) says the authority the
    /// mutation arrived under stands. The copy is found by the service's own look, after the one
    /// the door made, and the answer is read first, so a refusal replaces what the record held.
    ///
    /// # Errors
    ///
    /// Returns `HOST_NOT_CONFIGURED` on a host that is not on the network, and the refusal the
    /// pairing service decides.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn pairing_write(
        self: &Arc<Self>,
        claim_setup: impl FnOnce() -> Result<()>,
        caller: Caller,
        method: Method,
        mutation: &MutationRequest,
        retained: Admission,
        guard: CommitGuard,
        life: Life,
    ) -> Given<Result<ParamsValue>> {
        let copied = Arc::new(AtomicBool::new(false));
        let answer = self
            .write_pairing(claim_setup, caller, method, mutation, guard, life, &copied)
            .await;
        // Another request's use of the action's identifier, however the pairing store came to meet
        // it, is no copy of a record, but it tells the caller of another attempt, so it goes back
        // under the same check.
        let reused = matches!(
            &answer,
            Err(ControllerError::Refused {
                code: ErrorCode::IdConflict,
                ..
            } | ControllerError::IdConflict { .. })
        );
        let copied = copied.load(Ordering::Acquire);
        Given::checked(answer, copied, reused, || retained())
    }

    /// [`Self::pairing_write`], setting `copied` when the answer is the one an earlier submission
    /// of the action recorded.
    #[allow(clippy::too_many_arguments)]
    async fn write_pairing(
        self: &Arc<Self>,
        claim_setup: impl FnOnce() -> Result<()>,
        caller: Caller,
        method: Method,
        mutation: &MutationRequest,
        guard: CommitGuard,
        life: Life,
        copied: &Arc<AtomicBool>,
    ) -> Result<ParamsValue> {
        let action = (mutation.action_id, mutation_digest(mutation, &caller)?);
        // The admission of the methods that ask their standing inside their own writes comes from
        // the landing the caller carries, the same parts that the records of a request and of an
        // answer take.
        let admission = caller.admission();
        let copied = Arc::clone(copied);
        match method {
            // The effect that spends an owner's confirmation of the clock, and the confirmation
            // of it, are the daemon's own: a host off the network has no pairing service and
            // still has a clock. The effect is one blocking step, which a connection that goes
            // away does not cut.
            Method::HostClockEstablish => {
                let _: HostClockEstablishParams = decode(&mutation.params)?;
                let owner = Arc::clone(&self.owner);
                let boot = self.boot_epoch;
                blocking(move || {
                    owner.establish_clock(
                        &caller,
                        action,
                        boot,
                        guard.as_ref(),
                        admission.as_ref(),
                        &copied,
                    )
                })
                .await
            }
            Method::OwnerConfirmationComplete => {
                let params: OwnerConfirmationCompleteParams = decode(&mutation.params)?;
                let owner = Arc::clone(&self.owner);
                blocking(move || owner.complete(&caller, &params, action, &copied)).await
            }
            Method::OwnerConfirmationRequest => {
                let params: OwnerConfirmationRequestParams = decode(&mutation.params)?;
                if !caller.may_confirm(&params.subject) {
                    return Err(caller.refusal_to_confirm());
                }
                if matches!(params.subject, ConfirmationSubject::EstablishClock) {
                    let owner = Arc::clone(&self.owner);
                    let on_the_network = self.network_guard().is_some();
                    let stopped = self.proxy_login_stop_clause();
                    let closed = self.route_closed_network_clause();
                    return blocking(move || {
                        // A host that has an owner is confirmed by an owner device, and a device
                        // reaches a host only over its network: asking would leave a challenge
                        // nobody can answer.
                        if !on_the_network && owner.enrolment()? == HostEnrolment::Enrolled {
                            return Err(ControllerError::NotConfigured(match (closed, stopped) {
                                // The route is closed, or the proxy stopped this host's network:
                                // the reason says why, and a closed route comes first.
                                (Some(clause), _) => format!(
                                    "this host has an owner, whose device is the only thing that \
                                     can confirm its clock, and this host is not on the network: {clause}"
                                ),
                                (None, Some(clause)) => format!(
                                    "this host has an owner, whose device is the only thing that \
                                     can confirm its clock, and this host is not on the network: {clause}"
                                ),
                                (None, None) => "this host has an owner, whose device is the only thing \
                                         that can confirm its clock, and it is not on the \
                                         network; select a network and restart it"
                                    .to_owned(),
                            }));
                        }
                        owner.request_clock(&caller, action, &copied)
                    })
                    .await;
                }
                // Making the host exclusively organisation-managed, or ending that, is described by
                // this host's policy: the organisations it is enrolled in are what the owner is
                // shown, and a change this host would refuse is not put to the owner.
                if let ConfirmationSubject::SetExclusiveManagement { exclusive } = &params.subject {
                    let controller = Arc::clone(self);
                    let owner = Arc::clone(&self.owner);
                    let exclusive = *exclusive;
                    return blocking(move || {
                        // The owner authority is the host's own, not the network's: a host with
                        // no owner device left to confirm ending exclusive management is asked at
                        // its terminal, and that works off the network, as the clock's does.
                        owner.require_owner(&caller)?;
                        if let Some(requested) = owner.requested(&caller, action) {
                            return noted_as_a_copy(requested, &copied);
                        }
                        let resolved = controller.organisation_exclusive_resolved(exclusive)?;
                        owner.request(&caller, resolved, action, &copied)
                    })
                    .await;
                }
                let pairing = self.pairing_service()?;
                // A transfer of control is described by the daemon, from the grant and the two
                // devices it holds, and only the person at this machine asks for it: an owner
                // device answers a challenge, it does not open one for control of a session.
                if let ConfirmationSubject::TransferControl(subject) = &params.subject {
                    if caller.device.is_some() || caller.ingress != ActorIngress::LocalIpc {
                        return Err(ControllerError::PermissionDenied {
                            detail: "the person at this machine asks for the confirmation of a \
                                     transfer of control"
                                .to_owned(),
                        });
                    }
                    let plan =
                        self.transfer_plan(&caller.actor_id, &subject.params, subject.action_id)?;
                    let resolved = super::owner::Resolved {
                        action: TransferControlPlan::sensitive_action(),
                        digest: plan
                            .action_digest()
                            .map_err(|error| ControllerError::InvalidArgument(error.to_string()))?,
                        destination: Some(plan.to_keys),
                        rights: plan.actions.clone(),
                        display: plan.display(),
                        bootstrap: false,
                    };
                    return blocking(move || {
                        pairing.request_resolved(&caller, resolved, action, &copied)
                    })
                    .await;
                }
                // An invitation proposes only access this host can answer for. A requirement the
                // host cannot honour is refused before anyone is asked to confirm it, and only to
                // the owner: what it refuses with says whether this host is enrolled in a named
                // organisation, and at which revision.
                if let ConfirmationSubject::IssueInvitation { proposed_grant, .. } = &params.subject
                {
                    let controller = Arc::clone(self);
                    let proposed_grant = proposed_grant.clone();
                    return blocking(move || {
                        pairing.require_owner(&caller)?;
                        controller.check_organisation_proposal(&proposed_grant)?;
                        pairing.request_confirmation(&caller, &params, action, &copied)
                    })
                    .await;
                }
                // An organisation's enrolment is described by this host's policy: the chain is
                // verified first, and an owner is shown the keys it pins.
                if let ConfirmationSubject::EnrolOrganisation(enrol) = &params.subject {
                    let controller = Arc::clone(self);
                    let enrol = enrol.clone();
                    return blocking(move || {
                        pairing.require_owner(&caller)?;
                        let resolved = controller.organisation_enrol_resolved(&enrol)?;
                        pairing.request_resolved(&caller, resolved, action, &copied)
                    })
                    .await;
                }
                if let ConfirmationSubject::PluginSetup(request) = &params.subject {
                    use crate::sharing::OwnerConfirmations;
                    if !caller.setup_negotiated
                        || caller.device.as_ref().map(|device| device.device_id)
                            != Some(request.device_id)
                        || mutation.grant_id.0 != Some(request.grant_id)
                        || request.action_id == mutation.action_id
                    {
                        return Err(ControllerError::PermissionDenied {
                            detail: "setup requires a separate action from this paired device"
                                .to_owned(),
                        });
                    }
                    let owner = Arc::clone(&pairing);
                    let asker = caller.clone();
                    let target = request.clone();
                    let digest = tokio::task::spawn_blocking(move || {
                        owner.require_owner(&asker)?;
                        owner.owner().setup_pairing(&target, &asker.actor_id)
                    })
                    .await
                    .map_err(|_| ControllerError::Uncertain {
                        detail: "setup authority could not be read".to_owned(),
                    })??;
                    let revision = self.setup_winner(request).await?;
                    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
                    let resolved = self
                        .catalogue
                        .resolve_setup(
                            *request.clone(),
                            caller.actor_id.clone(),
                            pairing.host_device_id(),
                            digest,
                            revision,
                            deadline,
                        )
                        .await
                        .map_err(|error| ControllerError::refused(&error))?;
                    let (catalogue, selection, resolved) = self
                        .catalogue
                        .lock_setup(deadline, resolved)
                        .await
                        .map_err(|error| ControllerError::refused(&error))?;
                    claim_setup()?;
                    #[cfg(feature = "testing")]
                    self.catalogue
                        .reached(crate::catalogue::TestingPoint::AfterSetupClaim);
                    return blocking(move || {
                        let _catalogue = catalogue;
                        selection
                            .check_after_claim()
                            .map_err(|error| ControllerError::refused(&error))?;
                        pairing.request_resolved(&caller, resolved, action, &copied)
                    })
                    .await;
                }
                // A repository's root and an installation are described by the catalogue, from
                // the exact request and the records it holds, and the pairing service issues the
                // challenge for what it resolved.
                if matches!(
                    params.subject,
                    ConfirmationSubject::CatalogueAdd(_) | ConfirmationSubject::PluginInstall(_)
                ) {
                    // Only the owner asks, and that is decided before the catalogue reads or
                    // fetches anything for the subject: what it refuses with names the
                    // repository and the release, which a device without owner authority has no
                    // right to learn. A retried request was answered earlier, with the challenge
                    // it was given.
                    let owner = Arc::clone(&pairing);
                    let asker = caller.clone();
                    tokio::task::spawn_blocking(move || owner.require_owner(&asker))
                        .await
                        .map_err(|_| ControllerError::Uncertain {
                            detail: "the pairing step stopped before it answered".to_owned(),
                        })??;
                    let resolved = self
                        .catalogue
                        .resolve_confirmation(&params.subject)
                        .await
                        .map_err(|error| ControllerError::Refused {
                            code: error.code,
                            detail: error.message,
                        })?;
                    return blocking(move || {
                        pairing.request_resolved(&caller, resolved, action, &copied)
                    })
                    .await;
                }
                blocking(move || pairing.request_confirmation(&caller, &params, action, &copied))
                    .await
            }
            Method::PairInvite => {
                let pairing = self.pairing_service()?;
                let params: PairInviteParams = decode(&mutation.params)?;
                let network_config = self
                    .network_guard()
                    .ok_or_else(|| not_on_network(self.route_closed_network_clause()))?
                    .network_config()?;
                let controller = Arc::clone(self);
                blocking(move || {
                    // The owner's alone, as the request for the confirmation is: the check is made
                    // here as well because a confirmation covers the invitation's digest and not
                    // what this host can answer for.
                    pairing.require_owner(&caller)?;
                    controller.check_organisation_proposal(&params.proposed_grant)?;
                    pairing.invite(&caller, &params, action, network_config, &admission, &life)
                })
                .await
            }
            Method::PairConfirm => {
                let pairing = self.pairing_service()?;
                let params: PairConfirmParams = decode(&mutation.params)?;
                // The grant is issued at the authority revision in force when it is written.
                let revision = self.authority_revision().await?;
                let confirmed = blocking(move || {
                    pairing.confirm(
                        &caller, &params, action, revision, &admission, &life, &copied,
                    )
                })
                .await?;
                // A device that now manages this host is a key the feed may be told can remove it.
                if let Some(runtime) = self.feed_runtime() {
                    runtime.wake();
                }
                Ok(confirmed)
            }
            Method::PairCancel => {
                let pairing = self.pairing_service()?;
                let params: PairCancelParams = decode(&mutation.params)?;
                blocking(move || {
                    pairing.cancel(&caller, &params, action, &admission, &life, &copied)
                })
                .await
            }
            Method::OwnerSignerEnrol | Method::OwnerSignerRemove => Err(no_presence_signer()),
            _ => Err(ControllerError::InvalidArgument(format!(
                "{} is not a mutation the pairing service serves",
                method.as_str()
            ))),
        }
    }

    /// Returns the pairing service of a host on the network.
    fn pairing_service(&self) -> Result<Arc<PairingHost>> {
        self.network_guard()
            .map(|guard| Arc::clone(guard.pairing()))
            .ok_or_else(|| not_on_network(self.route_closed_network_clause()))
    }
}

/// Returns the digest a repeated mutation must match: the whole envelope, freshness window
/// included, under the actor that sent it, as every retained action on this host is keyed.
fn mutation_digest(mutation: &MutationRequest, caller: &Caller) -> Result<Digest256> {
    kr_protocol::digest::mutation_digest(mutation, &caller.actor_id)
        .map_err(|error| ControllerError::InvalidArgument(error.to_string()))
}

/// Runs one synchronous pairing step on a blocking thread and encodes its answer.
async fn blocking<T, F>(step: F) -> Result<ParamsValue>
where
    T: serde::Serialize + Send + 'static,
    F: FnOnce() -> Result<T> + Send + 'static,
{
    let answer =
        tokio::task::spawn_blocking(step)
            .await
            .map_err(|_| ControllerError::Uncertain {
                detail: "the pairing step stopped before it answered".to_owned(),
            })??;
    ParamsValue::from_typed(&answer)
        .map_err(|error| ControllerError::InvalidArgument(error.to_string()))
}

/// Decodes the parameters of the owner's list of outstanding confirmations:
/// the one decode that every door of that read makes.
///
/// # Errors
///
/// Returns the refusal of parameters that name an unknown member.
pub(crate) fn decode_pending_params(
    params: &ParamsValue,
) -> Result<OwnerConfirmationPendingParams> {
    decode(params)
}

fn encode<T: serde::Serialize>(value: &T) -> Result<ParamsValue> {
    ParamsValue::from_typed(value)
        .map_err(|error| ControllerError::InvalidArgument(error.to_string()))
}

fn decode<T: kr_protocol::wire::WireMessage>(params: &ParamsValue) -> Result<T> {
    params
        .to_typed()
        .map_err(|error| ControllerError::InvalidArgument(error.to_string()))
}

/// What a pairing request says of a host that is not on the network: why, when its route to its
/// services is closed (`closed` is that clause), and what to select otherwise.
fn not_on_network(closed: Option<String>) -> ControllerError {
    ControllerError::NotConfigured(match closed {
        Some(clause) => format!("this host is not on the network, so it pairs nothing: {clause}"),
        None => {
            "this host is not on the network, so it pairs nothing; select a network and restart it"
                .to_owned()
        }
    })
}
