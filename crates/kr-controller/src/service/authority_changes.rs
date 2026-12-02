//! The grant and device mutations, each under a durable claim, and the grant and device lists.

use std::collections::BTreeMap;

use kr_ipc::client::BoundLink;
use kr_protocol::agent::{AgentApprovalInspectParams, AgentApprovalInspectResult, AgentSubject};
use kr_protocol::broker::{DecoderLedgerEntry, MAX_PROJECTION_SUMMARY_LEN};
use kr_protocol::envelope::{ControlFrame, MutationRequest, ParamsValue};
use kr_protocol::error::{ErrorCode, ProtocolError};
use kr_protocol::gateway::{PendingKind, PendingResource};
use kr_protocol::grant::{Grant, GrantExpiry};
use kr_protocol::hostinfo::export::{ContentClass, Sentence};
use kr_protocol::ids::{ActorId, PendingResourceId, SessionId};
use kr_protocol::method::Method;
use kr_protocol::projection::AgentResourceSnapshotContinuation;
use kr_protocol::question::{QuestionReadParams, QuestionReadResult};
use kr_protocol::recovery::{EventsSnapshotParams, EventsSnapshotResult};
use kr_protocol::scalars::{CanonicalSet, Nullable};
use kr_protocol::sharing::{
    MAX_NAMED_RESOURCES, NamedApprovalPreview, NamedQuestionPreview, RoleSelection,
};

use kr_client::services::own_voice::{Settled as StartSettled, StoredCalls, words};

use crate::error::{ControllerError, Result};
use crate::given::{Given, Recorded, Settled};

use super::barrier::HostWithdrawal;
use super::organisation::OrganisationIntent;
use super::revocation::Audience;
use super::{Controller, encode, net, parse};

/// Who an authority change is made for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AuthorityCaller {
    /// The owner at this machine, over local IPC. It acts as this host.
    Owner,
    /// A paired device, acting as itself.
    Device(kr_protocol::ids::DeviceId),
}

impl Controller {
    /// Answers an authority change this host already holds a claim on, before freshness is asked
    /// for.
    ///
    /// Section 9 keeps a receipt readable after the window that admitted it has gone, and a retry
    /// of a revocation that could not reach its record would otherwise be told its window is gone
    /// rather than what happened. What the answer is, for each state a claim can be in, is
    /// [`Self::recorded_authority_change`].
    pub(super) async fn retained_authority_answer(
        &self,
        actor_id: &ActorId,
        mutation: &MutationRequest,
    ) -> Option<Recorded<ControlFrame>> {
        let digest = kr_protocol::digest::mutation_digest(mutation, actor_id).ok()?;
        match self
            .sharing
            .grants()
            .recorded_action(actor_id, mutation.action_id, &digest)
        {
            Ok(Some(record)) => Some(
                self.recorded_authority_change(actor_id, mutation, record)
                    .await
                    .respond(mutation.request_id),
            ),
            Ok(None) => None,
            Err(error) => Some(
                Recorded::read(Err(error.found_unreadable("authority changes")))
                    .respond(mutation.request_id),
            ),
        }
    }

    /// The same answer, for a caller that cannot wait: a paired device's preview-key registration.
    ///
    /// Every state is answered here but an unfinished revocation, whose answer waits for any fence
    /// it still owes; this gives none for one, and the claim the caller then takes answers it.
    pub(super) fn retained_authority_change(
        &self,
        actor_id: &ActorId,
        mutation: &MutationRequest,
    ) -> Option<Recorded<ControlFrame>> {
        let digest = kr_protocol::digest::mutation_digest(mutation, actor_id).ok()?;
        match self
            .sharing
            .grants()
            .recorded_action(actor_id, mutation.action_id, &digest)
        {
            Ok(Some(record)) => self
                .answer_without_fence(actor_id, mutation, &record)
                .map(|answer| Recorded::read(answer).respond(mutation.request_id)),
            Ok(None) => None,
            Err(error) => Some(
                Recorded::read(Err(error.found_unreadable("authority changes")))
                    .respond(mutation.request_id),
            ),
        }
    }

    /// What this host recorded of a declaration of a device's keys under this action, from the
    /// outcome the device directory recorded beside the keys: a completion or a refusal alike. A
    /// row that cannot be read, or whose outcome cannot be decoded, is not one that is absent: the
    /// declaration may have been made.
    pub(super) fn retained_declaration(
        &self,
        actor_id: &ActorId,
        mutation: &MutationRequest,
    ) -> Option<Recorded<ControlFrame>> {
        let digest = kr_protocol::digest::mutation_digest(mutation, actor_id).ok()?;
        match self
            .devices
            .recorded_declaration(actor_id, mutation.action_id)
        {
            Ok(Some(recorded)) => Some(
                Recorded::read(declaration_answer(mutation, &digest, recorded))
                    .respond(mutation.request_id),
            ),
            Ok(None) => None,
            Err(error) => Some(
                Recorded::read(Err(error.found_unreadable("device key declarations")))
                    .respond(mutation.request_id),
            ),
        }
    }

    /// Claims one authority change for this attempt, or reads what an earlier attempt's claim
    /// holds.
    ///
    /// [`crate::grants::ActionClaim::Claimed`] is this attempt's hold: it wrote the claim and is
    /// the one attempt that may perform the change. Anything else is answered by
    /// [`Self::recorded_authority_change`], and nothing is performed.
    ///
    /// Every method that claims here is one of [`super::RETAINED_AUTHORITY_ANSWERS`], which the
    /// stored-formats table pairs with the type of the answer the claim keeps: in a build with
    /// debug assertions, a method that claims here without being listed fails the first test that
    /// runs it. The other paths that claim in the same
    /// receipts (`claimed_action`, a device's session rename, the voice and machine group flows)
    /// do not pass through this check.
    fn claim_authority_change(
        &self,
        actor_id: &ActorId,
        mutation: &MutationRequest,
        now_ms: u64,
    ) -> Result<crate::grants::ActionClaim> {
        debug_assert!(
            mutation
                .method
                .method()
                .is_some_and(|method| super::RETAINED_AUTHORITY_ANSWERS.contains(&method)),
            "{} keeps an answer in the registry's receipts and is in no list of the methods that do",
            mutation.method.as_str()
        );
        let digest = kr_protocol::digest::mutation_digest(mutation, actor_id)
            .map_err(|error| ControllerError::InvalidArgument(error.to_string()))?;
        // A share is the one change here whose second attempt, under a fresh action, repeats an
        // effect nobody can undo: another grant and another invitation. So a fresh share of the
        // subject of one that is still running is refused, at both doors, which end here. Params
        // that do not parse name no subject, and are refused as they are where the share is made.
        let subject = (mutation.method.method() == Some(Method::GrantCreate))
            .then(|| {
                mutation
                    .params
                    .to_typed::<kr_protocol::sharing::GrantCreateParams>()
                    .ok()
            })
            .flatten()
            .map(|params| crate::grants::ShareSubject {
                session_id: params.session_id,
                recipient_device_id: params.recipient_device_id,
            });
        match subject {
            Some(subject) => self.sharing.grants().claim_share(
                actor_id,
                mutation.action_id,
                &digest,
                now_ms,
                &subject,
            ),
            None => {
                self.sharing
                    .grants()
                    .claim_action(actor_id, mutation.action_id, &digest, now_ms)
            }
        }
    }

    /// The answer an authority change an earlier attempt claimed is owed.
    ///
    /// A change that happened is answered with what it produced, and one that was refused with its
    /// refusal. One whose attempt is still running is told so, which is transient: the payload is
    /// the same one, so this is not a conflict, and the caller asks again for the answer. One whose
    /// attempt ended without recording what it did is never performed again, however long ago it
    /// was claimed: an attempt is not known to have stopped short of its effect, and section 9 does
    /// not dispatch an identifier again because its receipt is incomplete. It is answered from
    /// what this host's own records prove the change did ([`Self::answer_without_fence`],
    /// [`Self::revocation_on_record`]), and otherwise as an outcome this host does not know.
    pub(super) async fn recorded_authority_change(
        &self,
        actor_id: &ActorId,
        mutation: &MutationRequest,
        record: crate::grants::ActionRecord,
    ) -> Recorded<Result<ParamsValue>> {
        Recorded::read(
            self.authority_change_on_record(actor_id, mutation, record)
                .await,
        )
    }

    /// What `record` says an authority change came to.
    async fn authority_change_on_record(
        &self,
        actor_id: &ActorId,
        mutation: &MutationRequest,
        record: crate::grants::ActionRecord,
    ) -> Result<ParamsValue> {
        // An organisation change that restricts work already admitted keeps a marker for its
        // answer, which is built from the barrier as it stands now: the marker says the change
        // committed, and the fence it owed is raised or finished before the caller is told.
        if let Some(marker) = self.organisation_marker(mutation, &record) {
            return self.answered_from_the_barrier(marker).await;
        }
        match self.answer_without_fence(actor_id, mutation, &record) {
            Some(Ok(answer)) => match &record {
                crate::grants::ActionRecord::Answered { reads, .. } => {
                    self.revocation_read_again(actor_id, mutation, answer, reads.as_deref())
                        .await
                }
                _ => Ok(answer),
            },
            Some(answer) => answer,
            None => self.revocation_on_record(actor_id, mutation).await,
        }
    }

    /// The answer a revocation was given, with the names its workers have given since.
    ///
    /// A revocation answers when its barrier has held, and the names a busy worker had not given
    /// by then are collected afterwards ([`Self::collect_names_owed`]). The answer is kept as it
    /// was given, so a retry of the same action reads the barrier of its revision as it stands
    /// now, and takes from it what a worker has named since. It takes a worker's live entry only
    /// when that entry carries at least the names the kept answer gave: the daemon holds a report
    /// of a revision only for a while, and after a restart or a number of later revisions the live
    /// entry says nothing of it, which is not a worker with no names. So a worker the daemon no
    /// longer holds a report of keeps the answer it was given, and so does a repeat whose live
    /// barrier cannot be read.
    ///
    /// `reads` is what the entries of the answer read when it was made, as it was kept with it
    /// ([`crate::authority::KeptReads`]); an answer kept without it, or with one this build cannot
    /// read, is read as one whose entries' reads are not known.
    async fn revocation_read_again(
        &self,
        actor_id: &ActorId,
        mutation: &MutationRequest,
        answer: ParamsValue,
        reads: Option<&[u8]>,
    ) -> Result<ParamsValue> {
        let kept = reads
            .and_then(crate::authority::KeptReads::decode)
            .unwrap_or_default();
        // A worker that was pending in the answer is owed a look too: it may have acknowledged
        // since, and its entry then names what it took back.
        let owes = |result: &kr_protocol::sharing::RevocationResult| {
            result
                .barrier
                .workers
                .iter()
                .any(|worker| worker.names_pending.get() > 0 || !worker.state.holds())
        };
        match mutation.method.method() {
            Some(Method::GrantRevoke | Method::DeviceRevoke) => {
                let Ok(given) = answer.to_typed::<kr_protocol::sharing::RevocationResult>() else {
                    return Ok(answer);
                };
                if !owes(&given) {
                    return Ok(answer);
                }
                let named = match mutation.method.method() {
                    Some(Method::GrantRevoke) => Some(
                        parse::<kr_protocol::sharing::GrantRevokeParams>(&mutation.params)?
                            .grant_id,
                    ),
                    _ => None,
                };
                let Some(barrier) = self
                    .with_the_names_since(Audience::of(actor_id), named, &given, &kept)
                    .await
                else {
                    return Ok(answer);
                };
                let mut refreshed = kr_protocol::sharing::RevocationResult::bounded(
                    given.authority_revision,
                    given.revoked_grants.iter().copied(),
                    barrier,
                );
                refreshed.revoked_grants_total = given.revoked_grants_total;
                encode(&refreshed)
            }
            Some(Method::GrantTransfer) => {
                let Ok(given) = answer.to_typed::<kr_protocol::sharing::GrantTransferResult>()
                else {
                    return Ok(answer);
                };
                if !owes(&given.revoked) {
                    return Ok(answer);
                }
                let Some(barrier) = self
                    .with_the_names_since(Audience::Host, None, &given.revoked, &kept)
                    .await
                else {
                    return Ok(answer);
                };
                // Cut around the replacement grant it travels beside, as it was first answered.
                let mut refreshed = kr_protocol::sharing::GrantTransferResult::bounded(
                    given.replacement.clone(),
                    given.revoked.authority_revision,
                    given.revoked.revoked_grants.iter().copied(),
                    barrier,
                );
                refreshed.revoked.revoked_grants_total = given.revoked.revoked_grants_total;
                encode(&refreshed)
            }
            _ => Ok(answer),
        }
    }

    /// The barrier of `given` as it reads now: [`barrier_read_again`] of it and the barrier as it
    /// stands, with the sessions whose closure the registry holds. `None` when the barrier as it
    /// stands cannot be read.
    ///
    /// A worker that was pending is asked again first. Its entry takes the state of what it says
    /// when that is an answer (the revision acknowledged, or installed with no names held for it),
    /// with the names of `given` kept, and the worker's ending when the registry holds its
    /// closure.
    ///
    /// The entry of the barrier as it stands also reads the revisions that `kept` says the answer's
    /// entry for the worker read, which a daemon that started since does not carry in memory: a
    /// derived read, in which nothing the announcements recorded changes
    /// ([`crate::authority::AuthorityBarrier`]). With it the entry can be the authority on what it
    /// lacks ([`daemon_is_the_authority`]).
    async fn with_the_names_since(
        &self,
        audience: Audience,
        named: Option<kr_protocol::ids::GrantId>,
        given: &kr_protocol::sharing::RevocationResult,
        kept: &crate::authority::KeptReads,
    ) -> Option<kr_protocol::action::RevocationBarrier> {
        let pending = given.barrier.pending();
        self.ask_again(&pending).await;
        let (live, now_reads) = self
            .barrier_as_it_stands_reading(given.authority_revision, &kept.through())
            .await
            .ok()?;
        let live = self.barrier_for(audience, named, live).ok()?;
        // A worker that ended and names nothing is not in the barrier as it stands, so the
        // registry's closure is what says that a pending one has ended.
        let registry = self.registry.lock().await;
        let closed = pending
            .into_iter()
            .filter(|session_id| live.workers.iter().all(|now| now.session_id != *session_id))
            .filter(|session_id| {
                registry
                    .closure(*session_id)
                    .is_ok_and(|closure| closure.is_some())
            })
            .collect();
        drop(registry);
        Some(barrier_read_again(
            &given.barrier,
            &live,
            &closed,
            kept,
            &now_reads,
        ))
    }

    /// Asks each of `sessions` for its acknowledgement of the revision in force, together, each
    /// bounded as the pass's asks are ([`Controller::ask_within_the_bound`]): one deadline for the
    /// whole ask, so that none ends with an exchange on the wire. A worker whose earlier
    /// presentation has not been decided is not asked: another link would only leave a second
    /// presentation behind it.
    async fn ask_again(&self, sessions: &[kr_protocol::ids::SessionId]) {
        let Some(controller) = self.me.upgrade() else {
            return;
        };
        let asks = sessions
            .iter()
            .copied()
            .filter(|session_id| !controller.presentation_in_flight(*session_id))
            .map(|session_id| {
                let controller = std::sync::Arc::clone(&controller);
                async move {
                    let _ = controller
                        .ask_within_the_bound(session_id, tokio::time::Instant::now())
                        .await;
                }
            });
        super::barrier::all_at_once(asks).await;
    }

    /// The answer a record is owed, when nothing has to run first: every state but an unfinished
    /// revocation, whose answer waits for any fence it still owes.
    ///
    /// A grant and the invitation that carries it take identities derived from the actor and the
    /// action and are written in one commit, so finding them is finding what this action wrote, and
    /// the answer is rebuilt from what was written rather than proposed again. Nothing else outside
    /// a revocation names the action that changed it: a device's record can hold the key a
    /// registration asked for because another action registered the same key, a destination's
    /// credential says nothing about which request set it, and a voice change is not an authority
    /// change.
    fn answer_without_fence(
        &self,
        actor_id: &ActorId,
        mutation: &MutationRequest,
        record: &crate::grants::ActionRecord,
    ) -> Option<Result<ParamsValue>> {
        match record {
            // A result this host kept and cannot read back leaves open what the change came to.
            crate::grants::ActionRecord::Answered { result, .. } => Some(
                decoded(result)
                    .map_err(|_| ControllerError::record_unreadable("authority changes")),
            ),
            crate::grants::ActionRecord::Refused { code, detail } => {
                Some(Err(ControllerError::Refused {
                    code: *code,
                    detail: detail.clone(),
                }))
            }
            // A share whose attempt ended without its store saying whether it wrote anything is
            // still read as running, and what it wrote is read as it is for an ended one; where
            // nothing is found it is not known.
            crate::grants::ActionRecord::InFlight
                if mutation.method.method() == Some(Method::GrantCreate)
                    && self.sharing.grants().doubted(actor_id, mutation.action_id) =>
            {
                Some(self.what_a_share_came_to(actor_id, mutation, |_| {
                    ControllerError::Uncertain {
                        detail: "this action's share ended without this host's store saying \
                                 whether it was written; the host says what it did once it \
                                 restarts, and asking again under this action then answers"
                            .to_owned(),
                    }
                }))
            }
            crate::grants::ActionRecord::InFlight => {
                Some(Err(ControllerError::attempt_still_running()))
            }
            crate::grants::ActionRecord::Unfinished => match mutation.method.method() {
                Some(Method::GrantRevoke | Method::DeviceRevoke | Method::GrantTransfer) => None,
                // This host wrote the share and the claim in one database, so an attempt that
                // ended, which cannot be running, either wrote the share or wrote nothing.
                Some(Method::GrantCreate) => {
                    Some(self.what_a_share_came_to(actor_id, mutation, |earlier| {
                        if earlier {
                            unfinished_and_unknown()
                        } else {
                            nothing_was_shared()
                        }
                    }))
                }
                _ => Some(Err(unfinished_and_unknown())),
            },
        }
    }

    /// What a share that no attempt is running for came to, from what it wrote.
    ///
    /// A grant and the invitation that carries it take identities derived from the actor and the
    /// action and are written in one commit with nothing else, so finding them is finding what the
    /// action wrote, and the answer is rebuilt from them rather than proposed again. Where they are
    /// not found, `absent` says what that means, told whether a build before identities were
    /// scoped to the actor wrote a share for the action, which this host cannot attribute to the
    /// actor: with none of either, the share was never written. A registry that cannot be read, or
    /// holds a row for the share that cannot be decoded, has not said that it was never made.
    fn what_a_share_came_to(
        &self,
        actor_id: &ActorId,
        mutation: &MutationRequest,
        absent: impl FnOnce(bool) -> ControllerError,
    ) -> Result<ParamsValue> {
        let unreadable = |_| ControllerError::record_unreadable("authority changes");
        let (grant_id, invitation_id) =
            kr_protocol::sharing::share_identities(actor_id, mutation.action_id.get());
        if let Some(shared) = self
            .sharing
            .shared(grant_id, invitation_id)
            .map_err(unreadable)?
        {
            return encode(&shared);
        }
        let earlier = self
            .sharing
            .shared_under_earlier_identities(mutation.action_id.get())
            .map_err(unreadable)?;
        Err(absent(earlier))
    }

    /// What an unfinished revocation did, answered the way a revocation that finds its work done
    /// is answered, once this host's records show nothing is left for it to do.
    ///
    /// Nothing is left for a grant revocation once the grant it names stands revoked, because its
    /// descendants went with it and none can be delegated from it since. Nothing is left for a
    /// transfer once the grant it gives up stands revoked and the one it writes is on record, which
    /// are one commit. Nothing is left for a
    /// device revocation once the device's own record stands revoked, its last write, and so does
    /// every grant the device holds: grants withdrawn beside a live record are not a finished
    /// withdrawal, and a record revoked some other way says nothing of the grants. Answering then
    /// and performing the revocation again would come to the same thing, so it is answered, and
    /// never performed. The answer names what the action's own revocation withdrew, as its claim
    /// records it ([`crate::grants::GrantDirectory::recorded_withdrawal`]), and nothing when it
    /// withdrew nothing. Any fence still owed runs first, so the answer's revision and barrier are
    /// ones that hold; a fence is always safe to raise, and it is the one the earlier attempt owed.
    /// Anything short of that, and a claim an earlier build left with no record of what it
    /// withdrew, is an outcome this host does not know.
    async fn revocation_on_record(
        &self,
        actor_id: &ActorId,
        mutation: &MutationRequest,
    ) -> Result<ParamsValue> {
        // A record that cannot be read here, or that is read and cannot be decoded, says nothing of
        // whether the earlier attempt carried the change out, so the repeat is told that what became
        // of it is not known, and not a transient word, which says nothing took effect, or a
        // refusal of the argument. The request's own parameters cannot fail to decode: a claim
        // exists for the same request. The completion below only raises what the earlier attempt
        // owed, which is safe to do again, and keeps the words of its own failures.
        let left = self
            .what_an_unfinished_revocation_left(actor_id, mutation)
            .map_err(|_| ControllerError::record_unreadable("authority changes"))?
            .ok_or_else(unfinished_and_unknown)?;
        match left {
            OnRecord::Transferred {
                replacement,
                withdrawn,
            } => encode(
                &self
                    .complete_transfer(
                        *replacement,
                        withdrawn.into_iter().collect(),
                        self.publish_debts(&[]),
                        None,
                    )
                    .await?,
            ),
            OnRecord::Revoked { named, withdrawn } => encode(
                &self
                    .complete_revocation(
                        Audience::of(actor_id),
                        named,
                        withdrawn.into_iter().collect(),
                        self.publish_debts(&[]),
                        None,
                    )
                    .await?,
            ),
        }
    }

    /// What this host's records show an unfinished revocation left, when they show that nothing is
    /// left for it to do ([`Self::revocation_on_record`]), and `None` when they do not.
    ///
    /// # Errors
    ///
    /// Returns the failure of a read, or of the request's own parameters.
    fn what_an_unfinished_revocation_left(
        &self,
        actor_id: &ActorId,
        mutation: &MutationRequest,
    ) -> Result<Option<OnRecord>> {
        // The grant a revocation names, whose sessions its answer may name to a device.
        let mut named = None;
        let nothing_left = match mutation.method.method() {
            Some(Method::GrantRevoke) => {
                let params: kr_protocol::sharing::GrantRevokeParams = parse(&mutation.params)?;
                named = Some(params.grant_id);
                self.sharing
                    .grants()
                    .record(params.grant_id)?
                    .is_some_and(|record| record.revoked_at_ms.is_some())
            }
            Some(Method::DeviceRevoke) => {
                let params: kr_protocol::sharing::DeviceRevokeParams = parse(&mutation.params)?;
                self.devices
                    .record_for_device(params.device_id)?
                    .is_some_and(|record| record.revoked_at_ms.is_some())
                    && self
                        .sharing
                        .grants()
                        .records_for_device(params.device_id)?
                        .iter()
                        .all(|held| held.revoked_at_ms.is_some())
            }
            Some(Method::GrantTransfer) => {
                let params: kr_protocol::sharing::GrantTransferParams = parse(&mutation.params)?;
                self.sharing
                    .grants()
                    .record(params.from_grant_id)?
                    .is_some_and(|record| record.revoked_at_ms.is_some())
                    && self
                        .sharing
                        .grants()
                        .record(kr_protocol::sharing::transfer_identity(
                            actor_id,
                            mutation.action_id,
                        ))?
                        .is_some()
            }
            _ => false,
        };
        if !nothing_left {
            return Ok(None);
        }
        let Some(withdrawn) = self
            .sharing
            .grants()
            .recorded_withdrawal(actor_id, mutation.action_id)?
        else {
            return Ok(None);
        };
        if mutation.method.method() == Some(Method::GrantTransfer) {
            let Some(written) =
                self.sharing
                    .grants()
                    .record(kr_protocol::sharing::transfer_identity(
                        actor_id,
                        mutation.action_id,
                    ))?
            else {
                return Ok(None);
            };
            return Ok(Some(OnRecord::Transferred {
                replacement: Box::new(written.grant),
                withdrawn,
            }));
        }
        Ok(Some(OnRecord::Revoked { named, withdrawn }))
    }

    /// Keeps what a claimed action came to, under the hold that claimed it.
    ///
    /// A result is kept, and so is a refusal the action was decided against: one whose code says
    /// the same request cannot succeed if it is sent again, which is the answer the action is owed
    /// from then on. A failure that says the request might succeed later, a store that could not
    /// be written or a resource that was busy, says nothing final about the action, so nothing is
    /// kept for it: the claim stays unfinished, and a retry is answered from what this host's
    /// records prove the action did.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::Uncertain`] when a result cannot be recorded: the action was
    /// carried out, so the caller is not told the store failed, which says nothing took effect.
    /// The claim stays unfinished, and a retry is answered from what this host's records prove.
    /// A refusal that cannot be recorded is not an error of its own: the caller is given the
    /// refusal, and a retry reads the action as unfinished.
    pub(super) fn settle_claim(
        &self,
        hold: &crate::grants::ClaimHold,
        outcome: &Result<ParamsValue>,
    ) -> Result<()> {
        let now_ms = kr_ipc::now_ms().get();
        match outcome {
            Ok(result) => self
                .sharing
                .grants()
                .retain_result(hold, &kr_cbor::encode(result.as_value()), now_ms)
                .map_err(|unrecorded| ControllerError::Uncertain {
                    detail: format!(
                        "this action was carried out and this host could not record what it came \
                         to: {unrecorded}"
                    ),
                }),
            Err(error)
                if matches!(
                    error.code().retry_category(),
                    kr_protocol::error::RetryCategory::NoRetry
                        | kr_protocol::error::RetryCategory::ConfigurationChange
                ) =>
            {
                if let Err(unrecorded) = self.sharing.grants().retain_refusal(
                    hold,
                    error.code(),
                    &error.to_string(),
                    now_ms,
                ) {
                    eprintln!("kr-controller: could not record an action's refusal: {unrecorded}");
                }
                Ok(())
            }
            Err(_) => Ok(()),
        }
    }

    /// Lists the grants `issuer` may see: the grants it issued, and everything delegated from them.
    ///
    /// A local caller is the operating-system owner of this environment, so the issuer it lists
    /// grants for is this host itself, which sees every grant here. A paired device lists as
    /// itself, and sees what its own delegation authority reaches.
    pub(crate) fn grant_list(
        &self,
        issuer: kr_protocol::ids::DeviceId,
        params: &ParamsValue,
    ) -> Result<ParamsValue> {
        let params: kr_protocol::sharing::GrantListParams = parse(params)?;
        let mut result = self.sharing.list_for_issuer(
            issuer,
            params.session_id.as_ref().copied(),
            params.include_resolved,
            self.settled_now_ms(),
        )?;
        // A device's pairing bounds everything the device does, so a grant ends no later than its
        // recipient's pairing does, whatever its own expiry says: a share written before this host
        // refused one that outlasts the pairing is listed with the end it really has. Only the
        // person at this machine is told so. A paired device that delegates is told the grant's own
        // end and nothing of another device's pairing, as a refusal of a share it makes is worded
        // the same whichever way the recipient cannot carry it.
        let local = issuer == self.sharing.host_device_id();
        for summary in result.grants.iter_mut().filter(|_| local) {
            let Some(record) = self
                .devices
                .record_for_device(summary.grant.recipient_device_id)?
            else {
                continue;
            };
            if let GrantExpiry::At { expires_at_ms } = record.grant.expiry {
                let earlier = summary
                    .ends_at_ms
                    .as_ref()
                    .map_or(expires_at_ms, |own| (*own).min(expires_at_ms));
                summary.ends_at_ms = Nullable::some(earlier);
            }
        }
        encode(&result)
    }

    /// Tells a paired device what is offered to it and what it holds, a page at a time.
    ///
    /// The device is the one its connection authenticated as; nothing in the request names one, so
    /// a device cannot ask about another. An offer is an open invitation that names the device,
    /// for a session still open and not run out on the host's clocks; a share is an active,
    /// unrevoked grant over such a session. The query reads the columns an offer needs and never
    /// the preview, so no text its issuer was shown, and no question or approval text, can leave
    /// through it. Every filter is applied before a page is cut, so a page is full whenever more
    /// follow it, and the key a next page resumes after is the last entry listed.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the grants or the registry cannot be read, and a
    /// `STORAGE_UNAVAILABLE` refusal when a grant's standing cannot be decided until the clock
    /// floor it would stand on is written down.
    pub(crate) async fn grant_held(
        &self,
        device_id: kr_protocol::ids::DeviceId,
        params: &ParamsValue,
    ) -> Result<ParamsValue> {
        use kr_protocol::sharing::{
            GRANT_HELD_PAGE, GrantHeldParams, GrantHeldResult, HeldShare, OfferKey, ShareKey,
            ShareOffer,
        };
        /// How many rows one read of the store takes before the filters that need the registry.
        const CHUNK: usize = 128;

        let params: GrantHeldParams = parse(params)?;
        let pairing_ends =
            self.devices
                .record_for_device(device_id)?
                .and_then(|record| match record.grant.expiry {
                    GrantExpiry::At { expires_at_ms } => Some(expires_at_ms),
                    GrantExpiry::Never => None,
                });
        let sooner = |own: kr_protocol::scalars::TimestampMs| {
            pairing_ends.map_or(own, |pairing| own.min(pairing))
        };
        let grants = self.sharing.grants();
        let lifetimes = self.lifetimes();
        let in_force = |record: &crate::grants::GrantRecord| -> Result<bool> {
            match lifetimes.stored_standing(grants, record)? {
                net::lifetimes::GrantStanding::InForce => Ok(true),
                net::lifetimes::GrantStanding::OutOfForce => Ok(false),
                net::lifetimes::GrantStanding::Unrecorded => {
                    Err(crate::grants::store::unrecorded())
                }
            }
        };
        let mut offers = Vec::new();
        let mut offers_more = false;
        let mut cursor = params
            .offers_after
            .as_ref()
            .map(|key: &OfferKey| (key.issued_at_ms.get(), key.invitation_id));
        'offers: loop {
            let chunk = grants.offers_after(device_id, cursor, CHUNK)?;
            let exhausted = chunk.len() < CHUNK;
            for offer in chunk {
                cursor = Some((offer.issued_at_ms, offer.invitation_id));
                let record = &offer.grant;
                let Some(session_id) = record.session_id else {
                    continue;
                };
                let Some(display_number) = self.open_session_number(session_id).await? else {
                    continue;
                };
                if !in_force(record)? {
                    continue;
                }
                let GrantExpiry::At { expires_at_ms } = record.grant.expiry else {
                    continue;
                };
                if offers.len() == GRANT_HELD_PAGE {
                    offers_more = true;
                    break 'offers;
                }
                offers.push(ShareOffer {
                    invitation_id: offer.invitation_id,
                    grant_id: record.grant.grant_id,
                    session_id,
                    display_number,
                    role: Nullable(crate::sharing::roles::describes(&record.grant.actions)),
                    actions: record.grant.actions.clone(),
                    history_from_ms: record
                        .grant
                        .history
                        .lower_bound_ms
                        .as_ref()
                        .copied()
                        .unwrap_or(kr_protocol::scalars::TimestampMs::new(offer.issued_at_ms)),
                    includes_live_screen: record.grant.history.include_live_screen,
                    notices: kr_protocol::sharing::AuthorityNotice::for_actions(
                        &record.grant.actions,
                    ),
                    issued_at_ms: kr_protocol::scalars::TimestampMs::new(offer.issued_at_ms),
                    ends_at_ms: sooner(expires_at_ms),
                });
            }
            if exhausted {
                break;
            }
        }

        let mut shares = Vec::new();
        let mut shares_more = false;
        let mut cursor = params
            .shares_after
            .as_ref()
            .map(|key: &ShareKey| (key.issued_at_ms.get(), key.grant_id));
        'shares: loop {
            let chunk = grants.shares_after(device_id, cursor, CHUNK)?;
            let exhausted = chunk.len() < CHUNK;
            for record in chunk {
                cursor = Some((record.issued_at_ms, record.grant.grant_id));
                // A voice grant is the voice coordinator's own, and is never listed. It is left
                // out here, after the page was read, so the length of the page still says whether
                // the store has more.
                if record
                    .grant
                    .permits(kr_protocol::rights::ActionRight::VoiceUse)
                {
                    continue;
                }
                let Some(session_id) = record.session_id else {
                    continue;
                };
                let Some(display_number) = self.open_session_number(session_id).await? else {
                    continue;
                };
                if !in_force(&record)? {
                    continue;
                }
                if shares.len() == GRANT_HELD_PAGE {
                    shares_more = true;
                    break 'shares;
                }
                let ends_at_ms = match record.grant.expiry {
                    GrantExpiry::At { expires_at_ms } => Some(sooner(expires_at_ms)),
                    GrantExpiry::Never => pairing_ends,
                };
                shares.push(HeldShare {
                    issued_at_ms: kr_protocol::scalars::TimestampMs::new(record.issued_at_ms),
                    grant: record.grant,
                    display_number,
                    ends_at_ms: Nullable(ends_at_ms),
                });
            }
            if exhausted {
                break;
            }
        }
        encode(&GrantHeldResult {
            offers,
            offers_more,
            shares,
            shares_more,
        })
    }

    /// The number of a session that is still open, and none for one that is not.
    ///
    /// A session is open while its reservation is neither closed nor failed. A session this host
    /// has no reservation for is not one it can tell a device about.
    async fn open_session_number(
        &self,
        session_id: SessionId,
    ) -> Result<Option<kr_protocol::session::DisplayNumber>> {
        let registry = self.registry.lock().await;
        open_number(&registry, session_id)
    }

    /// The session an invitation shares, when this host holds the invitation for `device_id`.
    fn invitation_session(
        &self,
        invitation_id: kr_protocol::ids::InvitationId,
        device_id: kr_protocol::ids::DeviceId,
    ) -> Result<Option<SessionId>> {
        let grants = self.sharing.grants();
        let Some(invitation) = grants
            .invitation(invitation_id)?
            .filter(|invitation| invitation.recipient_device_id == device_id)
        else {
            return Ok(None);
        };
        Ok(grants
            .record(invitation.grant_id)?
            .and_then(|record| record.session_id))
    }

    /// How one device's pairing stands, as this host decides it.
    ///
    /// Whether a pairing has run out is decided as admission decides it, on both clocks: the
    /// settled UTC expiry and the deadline anchored on the continuous clock. It is not read from
    /// the device record, which changes only when the host first finds the end.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the pairing's lifetime cannot be read or an end found cannot be
    /// written down.
    pub(crate) fn pairing_facts(
        &self,
        record: &net::devices::DeviceRecord,
    ) -> Result<PairingFacts> {
        let ends_at_ms = match record.grant.expiry {
            GrantExpiry::At { expires_at_ms } => Some(expires_at_ms.get()),
            GrantExpiry::Never => None,
        };
        let in_force = record.is_paired() && self.lifetimes().in_force(record)?;
        let all_sessions = matches!(
            record.grant.session_selector,
            kr_protocol::grant::SessionSelector::Any
        ) && record
            .grant
            .environment_selector
            .admits(self.paths.environment_id());
        Ok(PairingFacts {
            ends_at_ms,
            in_force,
            all_sessions,
        })
    }

    /// Refuses a share that a recipient's pairing cannot carry.
    ///
    /// A device's pairing bounds everything it does, so a share to a device this host does not
    /// pair with, one that was revoked, one whose pairing has run out, or one that would outlast
    /// its pairing, is a share that ends early or never works. It is refused here, with the reason,
    /// and never clamped to the pairing's end: an invitation silently shortened is one whose issuer
    /// believes something untrue about it. A paired device that delegates is told in one sentence
    /// that does not say anything about another device's pairing, because `device.list` needs
    /// `host.manage` and this would be a way round it.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::PermissionDenied`] for a recipient this host does not pair with
    /// and [`ControllerError::InvalidArgument`] for a share that would outlast its recipient's
    /// pairing or whose lifetime is out of bounds.
    pub(super) fn check_recipient_pairing(
        &self,
        caller: AuthorityCaller,
        request: &crate::sharing::ShareRequest,
    ) -> Result<Grant> {
        let delegating = matches!(caller, AuthorityCaller::Device(_));
        let recipient = |detail: &str| recipient_refusal(delegating, detail);
        let record = self
            .devices
            .record_for_device(request.recipient_device_id)?
            .ok_or_else(|| recipient("this host does not pair with that device"))?;
        if record.revoked_at_ms.is_some() {
            return Err(recipient(
                "that device was revoked, and a share to it would never work",
            ));
        }
        let facts = self.pairing_facts(&record)?;
        if !facts.in_force {
            return Err(recipient(
                "that device's pairing has run out; it has to be paired again before a session \
                 is shared with it",
            ));
        }
        let proposed = crate::sharing::roles::compile(
            &request.selection,
            request.session_id,
            request.lifetime_ms,
            request.now_ms,
        )?;
        if let (
            GrantExpiry::At {
                expires_at_ms: share_ends,
            },
            Some(pairing_ends),
        ) = (proposed.expiry, facts.ends_at_ms)
            && share_ends.get() > pairing_ends
        {
            // A paired device that delegates gets the same refusal, with the same code, for every
            // way a recipient cannot carry the share, so none of them tells it anything of
            // another device's pairing.
            if delegating {
                return Err(ControllerError::PermissionDenied {
                    detail: DELEGATED_SHARE_REFUSAL.to_owned(),
                });
            }
            return Err(ControllerError::InvalidArgument(format!(
                "that device's pairing ends in {}, before this share would; choose a shorter \
                 lifetime or pair the device again",
                how_long(pairing_ends.saturating_sub(request.now_ms))
            )));
        }
        Ok(record.grant)
    }

    /// Whether the recipient's pairing is still in force now, from memory alone, for the check made
    /// inside the transaction that writes a share.
    ///
    /// [`Self::check_recipient_pairing`] decides before the session's worker is asked and before
    /// the waits for the registry and the grant store, and a pairing that runs out during them is
    /// one a share written after would have been written to a device that can no longer use it.
    /// It anchored the pairing's lifetime, so this reads the clocks and nothing else, as a check
    /// inside a transaction on the grant store's connection has to.
    pub(super) fn recipient_still_paired(
        &self,
        caller: AuthorityCaller,
        recipient_device_id: kr_protocol::ids::DeviceId,
        pairing: &Grant,
    ) -> Result<()> {
        if self.lifetimes().in_force_now(recipient_device_id, pairing) {
            return Ok(());
        }
        Err(recipient_refusal(
            matches!(caller, AuthorityCaller::Device(_)),
            "that device's pairing has run out; it has to be paired again before a session is \
             shared with it",
        ))
    }

    /// Lists the paired devices, with when each pairing ends and how the authority feed stands.
    ///
    /// Section 10 shows the feed's staleness beside the list because an offline host cannot apply
    /// a revocation it has not received, and a person deciding whether a revocation has taken
    /// effect needs to know whether the host has read the feed lately: a list that looked current
    /// because nothing had contradicted it would be worse than no list.
    pub(super) async fn device_list(&self, params: &ParamsValue) -> Result<ParamsValue> {
        let params: kr_protocol::sharing::DeviceListParams = parse(params)?;
        let records = self.devices.devices()?;
        let status = self.authority_feed_reading().status;
        // The revision in force is the registry's. The feed's accepted revision is what it has
        // seen and the policy's is what it was last told, and either can be behind the allocator
        // after a revocation this daemon took by another path.
        let authority_revision = {
            let registry = self.registry.lock().await;
            registry.authority_revision()?
        };
        let mut devices = Vec::new();
        for record in records {
            if record.revoked_at_ms.is_some() && !params.include_revoked {
                continue;
            }
            let pairing = self.pairing_facts(&record)?;
            devices.push(kr_protocol::sharing::DeviceSummary {
                device_id: record.device_id,
                display_name: record.device_name.as_str().to_owned(),
                grant_id: record.grant.grant_id,
                paired_at_ms: record.paired_at_ms,
                revoked: record.revoked_at_ms.is_some(),
                keys: kr_protocol::scalars::Nullable(record.public_keys()),
                manages_host: record
                    .grant
                    .actions
                    .contains(&kr_protocol::rights::ActionRight::HostManage),
                platform: record.platform,
                grant_expires_at_ms: kr_protocol::scalars::Nullable(
                    pairing
                        .ends_at_ms
                        .map(kr_protocol::scalars::TimestampMs::new),
                ),
                grant_expired: !pairing.in_force,
                all_sessions: pairing.all_sessions,
            });
        }
        devices.sort_by_key(|device| device.device_id);
        encode(&kr_protocol::sharing::DeviceListResult {
            devices,
            authority_revision,
            feed_synchronised_at_ms: status.last_synchronised_at_ms,
            feed_stale: status.stale,
            feed_removed: status.removed_at_ms.0.is_some(),
        })
    }

    /// Lists the notification destinations that have a rule, a paired device's and the owner's.
    ///
    /// A destination that was removed stays in the journal as the name of what was sent to it,
    /// with no rule, and is not listed. What is listed is what the owner configured and what a
    /// paired device's registration made: where it sends, the grant it is told under, and whether
    /// it is in force. Nothing a credential is made of is read, and the answer says nothing of
    /// whether one is kept.
    pub(super) fn delivery_destination_list(&self, params: &ParamsValue) -> Result<ParamsValue> {
        let _: kr_protocol::delivery::DeliveryDestinationListParams = parse(params)?;
        let records = self.delivery.with(|producer| {
            producer
                .journal()
                .destinations()
                .map_err(|error| ControllerError::Storage {
                    operation: "read the delivery destinations",
                    detail: error.to_string(),
                })
        })?;
        let mut destinations: Vec<_> = records
            .iter()
            .filter_map(destination_summary)
            .collect::<Vec<_>>();
        destinations.sort_by(|first, second| first.destination_id.cmp(&second.destination_id));
        encode(&kr_protocol::delivery::DeliveryDestinationListResult { destinations })
    }

    /// Records the four keys a device paired before this host kept them all declares, once.
    ///
    /// The device is the one the connection authenticated as, and the declaration is signed by the
    /// authorisation key this host recorded when it committed the pairing: that key is what binds
    /// the two new keys to the device the owner approved, as the signed bundle bound the other two.
    /// The transport and authorisation keys must be the ones on record and the four must be four
    /// different keys. A record that already holds its keys answers a declaration of the same keys
    /// with the record and a declaration of any others with a refusal: a declaration completes a
    /// record, it never replaces a key.
    ///
    /// The declaration's own checks come first, before the registry is taken: the keys they
    /// compare never change for a device, and the write checks its pairing again. The admission
    /// the declaration carries, the write and the record of the outcome are then one transaction
    /// in the device directory, taken with the registry held, so a revocation or a deadline that
    /// passed while this waited stops the write, and whatever the declaration ends as is kept with
    /// it. A retry of the same action is answered from that record; a failure to reach a store
    /// keeps nothing.
    ///
    /// # Errors
    ///
    /// Returns the refusal the device is given: [`ControllerError::PermissionDenied`] for a device
    /// this host no longer pairs with, for keys that are not the recorded ones, for a signature
    /// that does not verify, for a declaration of keys other than the ones on record and for an
    /// admission that has lapsed; [`ControllerError::InvalidArgument`] for malformed parameters or
    /// a key declared for two purposes; [`ControllerError::IdConflict`] for an action identifier
    /// this host recorded with another request; and a storage error when a store cannot be
    /// reached.
    pub(crate) async fn device_keys_declared(
        &self,
        actor_id: &ActorId,
        device_id: kr_protocol::ids::DeviceId,
        mutation: &MutationRequest,
        carried: crate::authority::AdmittedMutation,
    ) -> Given<Result<ParamsValue>> {
        let digest = match kr_protocol::digest::mutation_digest(mutation, actor_id) {
            Ok(digest) => digest,
            Err(error) => {
                return Given::fresh(Err(ControllerError::InvalidArgument(error.to_string())));
            }
        };
        let declared = match self.declared_keys(device_id, mutation) {
            Ok(declared) => declared,
            Err(error) => return Given::fresh(Err(error)),
        };
        let recorded = {
            let registry = self.registry.lock().await;
            self.devices.declare_keys(
                actor_id,
                mutation.action_id,
                digest,
                device_id,
                declared,
                || self.check_admission(&registry, &carried),
                kr_ipc::now_ms(),
            )
        };
        match recorded {
            Ok(recorded) => {
                recorded.map(|recorded| declaration_answer(mutation, &digest, recorded))
            }
            Err(error) => Given::fresh(Err(error)),
        }
    }

    /// Makes a declaration's own checks, the ones made before its transaction.
    ///
    /// The outer error is a store that could not be read, which decides nothing; the inner one is
    /// a refusal, which a retry of the same declaration would meet again.
    fn declared_keys(
        &self,
        device_id: kr_protocol::ids::DeviceId,
        mutation: &MutationRequest,
    ) -> Result<std::result::Result<kr_protocol::pairing::DevicePublicKeys, ProtocolError>> {
        let denied = |detail: &str| {
            Err(ProtocolError::new(
                ErrorCode::PermissionDenied,
                detail.to_owned(),
            ))
        };
        let params: kr_protocol::sharing::DeviceKeysCompleteParams = match parse(&mutation.params) {
            Ok(params) => params,
            Err(refusal) => return Ok(Err(refusal.to_protocol_error())),
        };
        let Some(record) = self
            .devices
            .record_for_device(device_id)?
            .filter(net::devices::DeviceRecord::is_paired)
        else {
            return Ok(denied("this host does not pair with that device"));
        };
        let keys = params.keys;
        if keys.transport != record.endpoint_id || keys.authorisation != record.authorisation {
            return Ok(denied(
                "the declared transport and authorisation keys are not the ones this host \
                 recorded at pairing",
            ));
        }
        if !keys.purposes_are_distinct() {
            return Ok(Err(ProtocolError::new(
                ErrorCode::InvalidArgument,
                "each of a device's four keys is a different key",
            )));
        }
        let declaration = kr_protocol::sharing::DeviceKeysDeclaration { device_id, keys };
        if kr_crypto::sign::verify_object(
            &record.authorisation,
            kr_protocol::sharing::DEVICE_KEYS_DOMAIN,
            &declaration,
            &params.signature,
        )
        .is_err()
        {
            return Ok(denied(
                "the declaration is not signed by the authorisation key this host recorded for \
                 the device",
            ));
        }
        Ok(Ok(keys))
    }

    /// Performs one authority change under a durable claim, and records what it came to.
    ///
    /// The claim comes first. An authority change is exactly the effect a retry must not repeat:
    /// two `grant.revoke` calls under one action identifier would otherwise advance the revision
    /// twice and fence the host twice for one withdrawal. Only the attempt that writes the claim
    /// performs the change; any other is answered from the record
    /// ([`Self::recorded_authority_change`]), and that answer is given as a copy.
    ///
    /// A change that raised the barrier that withdrew the whole host, its own connection with it,
    /// settles with the proof of it ([`HostWithdrawal`]): its result is then told while that
    /// revision is still the one in force.
    pub(crate) async fn authority_change(
        &self,
        actor_id: &ActorId,
        caller: AuthorityCaller,
        mutation: &MutationRequest,
        method: Method,
        carried: crate::authority::AdmittedMutation,
    ) -> Settled<Result<ParamsValue>> {
        let mut withdrew = None;
        let given = self
            .change_authority(actor_id, caller, mutation, method, carried, &mut withdrew)
            .await;
        Settled::withdrawing(given, withdrew)
    }

    /// The change itself; `withdrew` is set by an effect whose own barrier withdrew the host.
    async fn change_authority(
        &self,
        actor_id: &ActorId,
        caller: AuthorityCaller,
        mutation: &MutationRequest,
        method: Method,
        carried: crate::authority::AdmittedMutation,
        withdrew: &mut Option<HostWithdrawal>,
    ) -> Given<Result<ParamsValue>> {
        // A device makes three of these: a share, its revocation and a redemption. The others are
        // the owner's at this machine, and their answers are written for the owner: a device is
        // refused before anything is claimed, whatever route sent it here.
        if matches!(caller, AuthorityCaller::Device(_))
            && !matches!(
                method,
                Method::GrantCreate | Method::GrantRevoke | Method::GrantRedeem
            )
        {
            return Given::fresh(Err(ControllerError::PermissionDenied {
                detail: format!("{} is made by the owner at this machine", method.as_str()),
            }));
        }
        // An enrolment is confirmed by the owner for exactly one chain, so the confirmation is
        // spent before the action is claimed. A request that finds none is refused here, with
        // nothing written under its action, and an owner's client may ask again with a new
        // identifier for each poll.
        let intent = match method {
            Method::OrganisationEnrol => match self.organisation_enrol_intent(mutation) {
                Ok(intent) => Some(OrganisationIntent::Enrol(Box::new(intent))),
                Err(refusal) => return Given::fresh(Err(refusal)),
            },
            Method::OrganisationExclusiveSet => {
                match self.organisation_exclusive_intent(mutation) {
                    Ok(intent) => Some(OrganisationIntent::Exclusive(intent)),
                    Err(refusal) => return Given::fresh(Err(refusal)),
                }
            }
            _ => None,
        };
        let claimed_at_ms = kr_ipc::now_ms().get();
        let claimed = match self.claim_authority_change(actor_id, mutation, claimed_at_ms) {
            Ok(claimed) => claimed,
            // Another attempt claimed the action for another payload between the lookup that found
            // nothing and this claim: what that says of its record goes back only under this
            // attempt's authority, as its answer does.
            Err(error) => return self.conflict_given(&carried, error).await.map(Err),
        };
        let hold = match claimed {
            crate::grants::ActionClaim::Claimed { hold } => hold,
            crate::grants::ActionClaim::Recorded(record) => {
                // An earlier attempt recorded this action between the lookup that found nothing
                // and this claim.
                return self
                    .retained_given(
                        &carried,
                        self.recorded_authority_change(actor_id, mutation, record)
                            .await,
                    )
                    .await;
            }
        };
        let outcome = match (method, intent) {
            (Method::OrganisationEnrol, Some(OrganisationIntent::Enrol(intent))) => {
                self.organisation_enrol(carried, &hold, *intent).await
            }
            (Method::OrganisationExclusiveSet, Some(OrganisationIntent::Exclusive(intent))) => {
                self.organisation_exclusive(carried, &hold, intent, withdrew)
                    .await
            }
            (method, _) => match method {
                Method::GrantCreate => {
                    self.grant_create(actor_id, caller, mutation, carried, claimed_at_ms, &hold)
                        .await
                }
                Method::GrantRedeem => self.grant_redeem(mutation, caller, carried, &hold).await,
                Method::GrantRevoke => {
                    self.grant_revoke(actor_id, caller, mutation, carried, &hold, withdrew)
                        .await
                }
                Method::GrantTransfer => {
                    self.grant_transfer(actor_id, mutation, carried, &hold)
                        .await
                }
                Method::DeviceRevoke => {
                    self.device_revoke(mutation, carried, &hold, withdrew).await
                }
                Method::OrganisationWithdraw => {
                    self.organisation_withdraw(mutation, carried, &hold, withdrew)
                        .await
                }
                Method::DevicePreviewKeyUpdate => {
                    self.device_preview_key_update(actor_id, mutation, carried)
                        .await
                }
                Method::DeliveryDestinationSecretSet => {
                    self.delivery_destination_secret_set(mutation, carried)
                        .await
                }
                Method::VoiceCredentialSet => self.voice_credential_set(mutation, carried).await,
                Method::VoiceCredentialRemove => {
                    self.voice_credential_remove(mutation, carried).await
                }
                Method::VoiceCredentialForgetCalls => {
                    self.voice_credential_forget_calls(mutation, carried).await
                }
                Method::DeliveryDestinationConfigure => {
                    self.delivery_destination_configure(mutation, carried).await
                }
                Method::DeliveryDestinationRemove => {
                    self.delivery_destination_remove(mutation, carried).await
                }
                _ => Err(ControllerError::InvalidArgument(format!(
                    "{} is not an authority change this daemon serves",
                    method.as_str()
                ))),
            },
        };
        // Recorded before the hold goes, so a retry finds the answer rather than a claim with
        // neither an answer nor an attempt behind it. An enrolment that succeeded wrote its answer
        // in the transaction that enrolled this host, and a second write of it could only report
        // a storage failure for an action that is done.
        let kept = matches!(
            method,
            Method::OrganisationEnrol
                | Method::OrganisationWithdraw
                | Method::OrganisationExclusiveSet
        ) && outcome.is_ok();
        if !kept && let Err(unrecorded) = self.settle_claim(&hold, &outcome) {
            // A share that was written and whose result could not be kept is one whose store
            // cannot be trusted to say what it did, so its subject stays held until a restart.
            if method == Method::GrantCreate {
                hold.doubt();
            }
            return Given::fresh(Err(unrecorded));
        }
        drop(hold);
        Given::fresh(outcome)
    }

    /// Keeps the credential an external notification destination sends with.
    ///
    /// The owner's own act at this machine: the method is served on the local socket alone,
    /// because a credential decides who reads what a destination delivers. The credential is
    /// checked for the shape its service issues and then goes to the host's secret store; the
    /// answer names the destination, the kind, whether it is in force, and who can read what it
    /// delivers, and has no field the credential fits in. The action is claimed and retained like
    /// every authority change here, by a digest over the whole request, which covers a window
    /// identifier this host never writes down, so the retained digest cannot be used to test a
    /// guess of the credential.
    ///
    /// The admission is asked again under the registry lock, which is held across the write, so a
    /// withdrawal that completes while this waited stops it.
    async fn delivery_destination_secret_set(
        &self,
        mutation: &MutationRequest,
        carried: crate::authority::AdmittedMutation,
    ) -> Result<ParamsValue> {
        let params = secret_params(&mutation.params)?;
        let destination_id = destination_identifier(&params.destination_id)?;
        crate::push::external::check_secret(&params.secret)
            .map_err(ControllerError::InvalidArgument)?;
        let kind = params.secret.kind();
        let registry = self.registry.lock().await;
        self.check_admission(&registry, &carried)?;
        let stored = self
            .delivery
            .store_secret(&destination_id, &params.secret)?;
        drop(registry);
        encode(&kr_protocol::delivery::DeliveryDestinationSecretSetResult {
            destination_id: params.destination_id,
            kind,
            in_force: stored.in_force,
            recipients_can_read: kr_delivery::destination::DestinationKind::for_credential(kind)
                .who_can_read()
                .to_owned(),
        })
    }

    /// Keeps the login the host's proxy asks for, in the host's secret store.
    ///
    /// The owner's own act at this machine, on the local socket alone. The proxy and the login are
    /// checked for their shape, and the login goes to the store and nowhere else: not to the
    /// registry, not to an answer, not to a log. The action is not claimed and no answer is kept:
    /// the answer is one fixed word, and a repeat keeps the login the request names, in place of
    /// any login kept since, and gives the same answer when it succeeds, so nothing of the
    /// request, not even a digest of it, is written to the registry. The admission is asked again
    /// under the registry lock, which is held across the write, so a withdrawal that completes
    /// while this waited stops it. The daemon that is running keeps the login it started with:
    /// the change is marked for the doctor and applies at the next start.
    pub(super) async fn network_proxy_login_set(
        &self,
        mutation: &MutationRequest,
        carried: crate::authority::AdmittedMutation,
    ) -> Result<ParamsValue> {
        let (item, name) = {
            let (origin, line) = proxy_login_params(&mutation.params)?;
            (
                crate::service::net::proxy_login::item_bytes(&origin, line.expose()),
                crate::service::net::proxy_login::item_name(self.paths.environment_id())
                    .map_err(ControllerError::registry)?,
            )
        };
        let registry = self.registry.lock().await;
        self.check_admission(&registry, &carried)?;
        self.secret_store()
            .set(&name, item.expose())
            .map_err(ControllerError::registry)?;
        drop(registry);
        self.proxy_changed
            .store(1, std::sync::atomic::Ordering::SeqCst);
        encode(&kr_protocol::network_proxy::NetworkProxyLoginResult {
            applies_at_next_start: true,
        })
    }

    /// Removes the login the host's proxy asks for from the host's secret store, on the same terms
    /// as [`Self::network_proxy_login_set`]: a repeat removes any login kept since, or finds
    /// nothing to remove, and gives the same answer when it succeeds.
    pub(super) async fn network_proxy_login_clear(
        &self,
        mutation: &MutationRequest,
        carried: crate::authority::AdmittedMutation,
    ) -> Result<ParamsValue> {
        proxy_login_clear_params(&mutation.params)?;
        let name = crate::service::net::proxy_login::item_name(self.paths.environment_id())
            .map_err(ControllerError::registry)?;
        let registry = self.registry.lock().await;
        self.check_admission(&registry, &carried)?;
        self.secret_store()
            .delete(&name)
            .map_err(ControllerError::registry)?;
        drop(registry);
        self.proxy_changed
            .store(2, std::sync::atomic::Ordering::SeqCst);
        encode(&kr_protocol::network_proxy::NetworkProxyLoginResult {
            applies_at_next_start: true,
        })
    }

    /// Keeps the key for voice calls on the owner's own account in the host's secret store.
    ///
    /// The key goes to the secret store and nowhere else: not to a journal, and not to anything
    /// this returns. The mutation is claimed like every authority change here, by a digest over
    /// the whole request, which covers a window identifier this host never writes down, so the
    /// retained digest cannot be used to test a guess of the key.
    ///
    /// The admission is asked again under the registry lock, which is held across the write, so a
    /// withdrawal that completes while this waited stops it.
    async fn voice_credential_set(
        &self,
        mutation: &MutationRequest,
        carried: crate::authority::AdmittedMutation,
    ) -> Result<ParamsValue> {
        let params = voice_credential_set_params(&mutation.params)?;
        kr_protocol::voice_credential::check_voice_key(&params.key)
            .map_err(|rule| ControllerError::InvalidArgument(rule.to_owned()))?;
        let registry = self.registry.lock().await;
        self.check_admission(&registry, &carried)?;
        // A key in use is not replaced: a call that is starting, running or not confirmed closed
        // is paid for with it, and its closure needs the key that made it. The check and the
        // write are one step under the registry's own lock, which a start takes to be admitted,
        // so no start reads the old key and has it replaced before it is done with it.
        let put = self
            .own_voice
            .registry()
            .while_idle(|| self.voice_credentials.put(params.kind, &params.key))
            .map_err(|refusal| match refusal {
                kr_client::services::StartRefusal::RecordUnreadable(_) => {
                    refused_voice(words::RECORD_UNREADABLE)
                }
                _ => refused_voice(words::KEY_IN_USE),
            })?;
        put?;
        drop(registry);
        encode(&kr_protocol::voice_credential::VoiceCredentialSetResult {
            kind: params.kind,
            in_force: true,
        })
    }

    /// Deletes the key for voice calls on the owner's own account.
    ///
    /// Removing a key that is not held answers as removing one that is, with `removed` false, so a
    /// repeat is harmless.
    async fn voice_credential_remove(
        &self,
        mutation: &MutationRequest,
        carried: crate::authority::AdmittedMutation,
    ) -> Result<ParamsValue> {
        let params: kr_protocol::voice_credential::VoiceCredentialRemoveParams =
            mutation.params.to_typed().map_err(|_| {
                ControllerError::InvalidArgument(VOICE_REMOVE_PARAMS_REFUSAL.to_owned())
            })?;
        {
            let registry = self.registry.lock().await;
            self.check_admission(&registry, &carried)?;
        }
        // Settle before delete: nothing starts, the calls this host controls end, a start in
        // flight is waited for, and each stored call is closed with the key still in the store.
        let provider = &self.own_voice;
        if provider
            .registry()
            .fence_after_reconcile(kr_client::services::own_voice::SETTLE_BOUND)
            .await
            .is_none()
        {
            return Err(refused_voice(words::STILL_CLOSING));
        }
        // A start in flight is waited for first, through the publication of its call, so that the
        // call it gives out is one the next step finds and ends.
        let settled = provider.settle().await;
        self.end_host_calls(kr_protocol::voice_host::VoiceEndReason::CredentialRemoved)
            .await;
        if !provider.registry().quiesce(CLEANUP_BOUND).await {
            // A task that still runs may read the key and write a row, and the call it holds may
            // not be in the record yet. The key and every row stay as they are, and the fence
            // stays until that task has ended: no start is admitted and no key is put meanwhile.
            // A call the end did not close is hung up once, so that it does not run to its
            // deadline at the owner's cost.
            provider.hang_up_live_calls().await;
            provider.registry().unfence_when_quiet();
            return Err(refused_voice(words::STILL_CLOSING));
        }
        let left = provider.close_stored_calls().await;
        // No stored call with a session id stands, so each was confirmed closed: a late session
        // that was hung up is closed, whatever the start reported.
        let settled = if left == StoredCalls::NoneLeft && settled == StartSettled::MayStillRun {
            StartSettled::LateSessionClosed
        } else {
            settled
        };
        let outcome = match left {
            StoredCalls::NoneLeft => {
                // The admission is asked again under the registry lock, which is held across the
                // deletion, so a withdrawal that completed while this waited stops it.
                let registry = self.registry.lock().await;
                self.check_admission(&registry, &carried)
                    .and_then(|()| self.voice_credentials.delete(params.kind))
            }
            StoredCalls::OnlyCreating => Err(refused_voice(words::CREATION_NOT_LEARNED)),
            StoredCalls::NotConfirmed => Err(refused_voice(words::NOT_CONFIRMED_CLOSED)),
        };
        provider.registry().unfence();
        encode(
            &kr_protocol::voice_credential::VoiceCredentialRemoveResult {
                kind: params.kind,
                removed: outcome?,
                late_start: late_start_of(settled),
            },
        )
    }

    /// Forgets the host's record of calls on the owner's own key, and keeps the key.
    ///
    /// The same fence and settle as a removal: no call starts, the calls this host controls end,
    /// a start in flight is waited for at most 45 seconds after it asked, and the answer says
    /// which of three things is true by what that start did.
    async fn voice_credential_forget_calls(
        &self,
        mutation: &MutationRequest,
        carried: crate::authority::AdmittedMutation,
    ) -> Result<ParamsValue> {
        let params: kr_protocol::voice_credential::VoiceCredentialForgetCallsParams =
            mutation.params.to_typed().map_err(|_| {
                ControllerError::InvalidArgument(VOICE_FORGET_PARAMS_REFUSAL.to_owned())
            })?;
        {
            let registry = self.registry.lock().await;
            self.check_admission(&registry, &carried)?;
        }
        let provider = &self.own_voice;
        if provider
            .registry()
            .fence_after_reconcile(kr_client::services::own_voice::SETTLE_BOUND)
            .await
            .is_none()
        {
            return Err(refused_voice(words::STILL_CLOSING));
        }
        let settled = provider.settle().await;
        self.end_host_calls(kr_protocol::voice_host::VoiceEndReason::CredentialRemoved)
            .await;
        if !provider.registry().quiesce(CLEANUP_BOUND).await {
            // A task that still runs may read the key and write a row: every row stays as it is
            // and the fence stays until that task has ended. A call the end did not close is hung
            // up once, so that it does not run to its deadline at the owner's cost.
            provider.hang_up_live_calls().await;
            provider.registry().unfence_when_quiet();
            return Err(refused_voice(words::STILL_CLOSING));
        }
        // A call whose close was confirmed is hung up no more. One bounded best-effort hangup of
        // each call that is still live, before its record goes.
        provider.hang_up_live_calls().await;
        let forgotten = provider.ledger().forget_all();
        provider.registry().unfence();
        let forgotten = forgotten.map_err(|_| refused_voice(words::NOT_FORGOTTEN))?;
        encode(
            &kr_protocol::voice_credential::VoiceCredentialForgetCallsResult {
                kind: params.kind,
                calls_forgotten: u32::try_from(forgotten).unwrap_or(u32::MAX),
                late_start: late_start_of(settled),
            },
        )
    }

    /// Creates or replaces an external notification destination.
    ///
    /// The owner's own act at this machine, on the local socket alone: where content goes, and
    /// under which grant, decides who reads what a session says. The grant has to stand when the
    /// destination is made, which is what section 25 means by a configured destination and an
    /// explicit rule or grant; a destination whose grant stops standing is told nothing, as every
    /// pass asks the grant again. A service that sends with a credential is configured with it:
    /// the credential in the request is kept once the destination is written, and a refused
    /// configuration keeps none; one kept earlier ([`Self::delivery_destination_secret_set`])
    /// serves when the request gives none.
    ///
    /// The admission is asked again under the registry lock, which is held across the write, so a
    /// withdrawal that completes while this waited stops it.
    async fn delivery_destination_configure(
        &self,
        mutation: &MutationRequest,
        carried: crate::authority::AdmittedMutation,
    ) -> Result<ParamsValue> {
        let params = configure_params(&mutation.params)?;
        let destination_id = validate_configuration(&params)?;
        if let Some(secret) = params.secret.as_ref() {
            crate::push::external::check_secret(secret)
                .map_err(ControllerError::InvalidArgument)?;
        }
        let rule = kr_delivery::destination::DeliveryRule {
            name: params.rule_name.clone(),
            grant_id: Some(params.grant_id),
        };
        let kind = kr_delivery::destination::DestinationKind::for_external(params.kind);
        let record = kr_delivery::destination::DestinationRecord {
            id: destination_id,
            destination: kr_delivery::destination::Destination::External(
                kr_delivery::destination::ExternalDestination {
                    kind,
                    endpoint: params.endpoint,
                    idempotency: params.idempotency_header.0.map_or(
                        kr_delivery::destination::Idempotency::Unsupported,
                        |field| kr_delivery::destination::Idempotency::Supported { field },
                    ),
                    credential: None,
                },
            ),
            rule: Some(rule.clone()),
            enabled: true,
            configured_at_ms: kr_protocol::scalars::TimestampMs::new(self.settled_now_ms()),
        };
        let registry = self.registry.lock().await;
        // Asked where the row is written, under the registry's lock and the journal's: a grant
        // that stops standing while this waited, or that is revoked by a call that holds the
        // registry, is found here and not after.
        let admitted = || {
            self.check_admission(&registry, &carried)?;
            if self.delivery_runtime().recipient_scope(&rule).is_none() {
                return Err(ControllerError::InvalidArgument(
                    "that grant does not stand: it was not found, has not been redeemed, has run \
                     out or was revoked, its device is no longer paired, or it carries no right a \
                     notification can ask for"
                        .to_owned(),
                ));
            }
            Ok(())
        };
        admitted()?;
        // A credential given with the configuration is kept once the record is written.
        let wrote = match params.secret.as_ref() {
            Some(secret) => self
                .delivery
                .configure_with_secret_if(&record, secret, &admitted)?,
            None => self.delivery.configure_if(&record, &admitted)?,
        };
        if !wrote {
            return Err(ControllerError::PermissionDenied {
                detail: "the destination was not admitted".to_owned(),
            });
        }
        drop(registry);
        encode(&kr_protocol::delivery::DeliveryDestinationConfigureResult {
            destination_id: record.id.to_string(),
            kind: params.kind,
            in_force: record.enabled,
            recipients_can_read: kind.who_can_read().to_owned(),
        })
    }

    /// Removes a notification destination, and what is kept for it.
    ///
    /// An external destination goes with its credential, and what was queued for it and not sent
    /// is taken back. A paired device's destination is ended as unpairing ends it, without
    /// unpairing the device: the authorisation behind it is owed a revocation, so the device's
    /// installation issues another before it registers again.
    async fn delivery_destination_remove(
        &self,
        mutation: &MutationRequest,
        carried: crate::authority::AdmittedMutation,
    ) -> Result<ParamsValue> {
        let params = remove_params(&mutation.params)?;
        let destination_id = destination_identifier(&params.destination_id)?;
        let registry = self.registry.lock().await;
        self.check_admission(&registry, &carried)?;
        let removal = self.end_destination(&destination_id)?;
        drop(registry);
        encode(&kr_protocol::delivery::DeliveryDestinationRemoveResult {
            destination_id: params.destination_id,
            found: removal.found,
            revoked: kr_protocol::scalars::U64::new(removal.revoked),
            unresolved: kr_protocol::scalars::U64::new(removal.unresolved),
            fenced: kr_protocol::scalars::U64::new(removal.fenced),
        })
    }

    /// Shares a session: compiles the role, previews it, and writes the grant and its invitation.
    ///
    /// A session whose worker this daemon has not reached since it started is not shared, with a
    /// span of earlier text or without ([`Self::require_reached_worker`]). The questions and
    /// approvals the share names are previewed as the session's worker holds them
    /// now ([`Self::named_previews`]), before anything is written. The owner at this machine shares
    /// as this host. A paired device shares as itself and only by delegation: from a share it
    /// holds, to a grant that narrows it, and decided before the session's worker is asked for
    /// anything, so what the device is shown never exceeds what the grant it delegates from
    /// reaches.
    async fn grant_create(
        &self,
        actor_id: &ActorId,
        caller: AuthorityCaller,
        mutation: &MutationRequest,
        carried: crate::authority::AdmittedMutation,
        claimed_at_ms: u64,
        hold: &crate::grants::ClaimHold,
    ) -> Result<ParamsValue> {
        let params: kr_protocol::sharing::GrantCreateParams = parse(&mutation.params)?;
        if params.owner_confirmation.is_present() {
            return Err(ControllerError::InvalidArgument(
                "an owner confirmation is completed through the owner-confirmation methods, and \
                 a local caller acts under its authenticated operating-system identity"
                    .to_owned(),
            ));
        }
        let (grant_id, invitation_id) =
            kr_protocol::sharing::share_identities(actor_id, mutation.action_id.get());
        let mut request = crate::sharing::ShareRequest {
            invitation_id,
            grant_id,
            environment_id: self.paths.environment_id(),
            session_id: params.session_id,
            issuer_device_id: match caller {
                AuthorityCaller::Owner => self.host_device_id(),
                AuthorityCaller::Device(device_id) => device_id,
            },
            recipient_device_id: params.recipient_device_id,
            parent_grant_id: params.parent_grant_id.as_ref().copied(),
            selection: params.selection.clone(),
            lifetime_ms: params.lifetime_ms.as_ref().map(|lifetime| lifetime.get()),
            accepted_notices: params.accepted_notices.clone(),
            live_screen: None,
            named_questions: Vec::new(),
            named_approvals: Vec::new(),
            authority_revision: self.policy().authority_revision(),
            owner_confirmed: false,
            // The moment the claim was written, which is when this host accepted the action: the
            // invitation's lifetime runs from it.
            now_ms: claimed_at_ms,
        };
        if matches!(caller, AuthorityCaller::Device(_)) {
            // The floor goes down first, as for any delegation, so a parent that expired before
            // this request is refused as expired. Then the delegation is decided from the grants
            // alone: the session's worker is read for the preview only for a request its parent
            // already allows.
            self.settled_now_ms();
            let allowed = self.sharing.delegation_allowed(&request);
            self.settle_floor();
            allowed?;
        }
        let pairing = self.check_recipient_pairing(caller, &request)?;
        // An invitation for a session that is not open is one nobody can use. This is asked before
        // the session's worker is, so a session that has closed is refused as closed whatever the
        // share names, and again below under the registry's lock, where a closure that lands in
        // between is found.
        let registry = self.registry.lock().await;
        require_open_session(&registry, params.session_id)?;
        drop(registry);
        self.require_reached_worker(params.session_id).await?;
        let named = self
            .named_previews(params.session_id, &params.selection)
            .await?;
        request.live_screen = named.live_screen;
        request.named_questions = named.questions;
        request.named_approvals = named.approvals;
        // A delegation decides its parent's expiry at the moment it writes. The floor goes down
        // first, so a parent that expired before this request is refused as expired rather than
        // as a reading this host has not written down; a lapse found at the write itself is owed
        // its record, which is written before the refusal goes back.
        if request.parent_grant_id.is_some() {
            self.settled_now_ms();
        }
        // The admission is checked under the registry lock, and again inside the transaction that
        // writes the grant. Between the two are the preview, the delegation checks and the wait
        // for the grant store's own lock, and a window that was open when this began can be shut
        // by the time the write happens.
        let registry = self.registry.lock().await;
        self.check_admission(&registry, &carried)?;
        let writing = std::cell::Cell::new(false);
        let result = self.sharing.share(&request, || {
            self.check_admission(&registry, &carried)?;
            require_open_session(&registry, request.session_id)?;
            self.recipient_still_paired(caller, request.recipient_device_id, &pairing)?;
            // The checks are done: what follows inside the transaction is the grant, the
            // invitation and the commit.
            writing.set(true);
            Ok(())
        });
        drop(registry);
        self.settle_floor();
        // A store that fails once the share is being written, the commit included, has not said
        // that nothing was written: the transaction may stand after a restart. So the caller is
        // not told a transient word, which says nothing took effect, and the subject stays held
        // until a restart. Any other storage failure, one before the transaction began among
        // them, ended an attempt that wrote nothing.
        let shared = match result {
            Err(error) if writing.get() && error.code() == ErrorCode::StorageUnavailable => {
                hold.doubt();
                return Err(ControllerError::Uncertain {
                    detail: format!(
                        "this host's store failed while the share was written, so it is not known \
                         whether it was: {error}"
                    ),
                });
            }
            result => result?,
        };
        // The share is written, so a result that cannot be encoded is not a refusal of it: nothing
        // is kept for it, and the subject stays held as it does for a result that cannot be kept.
        encode(&shared).map_err(|error| {
            hold.doubt();
            ControllerError::Uncertain {
                detail: format!(
                    "the share was written and its answer could not be encoded: {error}"
                ),
            }
        })
    }

    /// Refuses a share of a session whose worker this daemon has not reached since it started.
    ///
    /// The directory holds a worker only after it proved itself live to this run, so a worker in
    /// it began in this boot, and so did every text it made, even when the host's boot identity
    /// repeats an earlier one. A worker that a previous daemon started and this one has not adopted
    /// yet is looked for once, as a repeat of a create looks for it. A storage failure of that look
    /// is returned as it is; any other error of it only means the worker was not found. No lock is
    /// held.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::UnknownSession`] when the directory still holds no worker for the
    /// session, and the storage error of the look.
    async fn require_reached_worker(&self, session_id: SessionId) -> Result<()> {
        if self.directory.lock().await.get(session_id).is_none() {
            match self.recover_claim_for(session_id).await {
                Err(error) if error.code() == ErrorCode::StorageUnavailable => return Err(error),
                Ok(()) | Err(_) => {}
            }
        }
        if self.directory.lock().await.get(session_id).is_none() {
            return Err(ControllerError::UnknownSession {
                session: session_id.to_string(),
            });
        }
        Ok(())
    }

    /// What the issuer of a share is shown of the current questions and approvals it names, as the
    /// session's worker holds them now.
    ///
    /// Section 10 lets an invitation name active questions and approval resources, previewed to
    /// the issuer even when they were created before the history cutoff. The session's worker holds
    /// them, so it is asked, on this daemon's own link to it, whose reads are the local owner's: a
    /// question by `question.read`, previewed while it is open, and an approval by the resource
    /// snapshot, which says which instance holds it and whether a decoder interpreted it, and then
    /// by its record under that instance, previewed while it can still be decided, pending or
    /// claimed ([`read_previews`]). A share naming nothing asks nothing.
    ///
    /// The link is taken out of its slot for the exchange and put back only once the exchange is
    /// whole ([`super::workers::WorkerLink`]); one that fails, runs out of time or is abandoned is
    /// closed instead, and the worker's lease stops renewing with it, since a link given back part
    /// way through a request would be read by the next caller as its own answer. The whole of the
    /// exchange, the wait for the link included, is bounded by [`super::workers::WORKER_EXCHANGE`];
    /// running out of time while another operation holds the link leaves that operation's link, and
    /// the lease, as they were.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::InvalidArgument`] for a share naming more than
    /// [`MAX_NAMED_RESOURCES`] questions and approvals together, before anything is asked, for one
    /// naming what the worker holds no current record of, and for an approval whose request no
    /// preview can show; [`ControllerError::UnknownSession`] for a worker that left the directory
    /// since the share was checked; `RESOURCE_UNAVAILABLE` when the worker cannot be reached,
    /// answers with something
    /// else or does not answer in time; and any other refusal as the worker gave it.
    async fn named_previews(
        &self,
        session_id: SessionId,
        selection: &RoleSelection,
    ) -> Result<NamedPreviews> {
        let named = selection.named_questions.len() + selection.named_approvals.len();
        if named == 0 && !selection.include_live_screen {
            return Ok(NamedPreviews::default());
        }
        if named > MAX_NAMED_RESOURCES {
            return Err(ControllerError::InvalidArgument(format!(
                "an invitation names at most {MAX_NAMED_RESOURCES} questions and approvals \
                 together, and this one names {named}"
            )));
        }
        let exchange = async {
            let mut link =
                self.worker_client_of(session_id)
                    .await
                    .map_err(|error| match error {
                        ControllerError::UnknownSession { .. } => error,
                        other => unreachable_worker(other),
                    })?;
            match read_previews(link.client(), session_id, selection).await {
                Ok(previews) => {
                    link.give_back();
                    Ok(previews)
                }
                Err(PreviewFailure::Refused(error)) => {
                    link.give_back();
                    Err(error)
                }
                // A link that failed part way is not given back, and is given up when it goes out
                // of scope here, as it is when this exchange runs out of time or is abandoned.
                Err(PreviewFailure::Link(error)) => Err(unreachable_worker(error)),
            }
        };
        tokio::time::timeout(super::workers::WORKER_EXCHANGE, exchange)
            .await
            .unwrap_or_else(|_| {
                Err(ControllerError::Refused {
                    code: ErrorCode::ResourceUnavailable,
                    detail: "the session's worker did not say in time what this invitation names"
                        .to_owned(),
                })
            })
    }

    /// Redeems a session invitation for the device that calls, and activates the grant it carries.
    ///
    /// The answer is written beside the action's claim in the commit that activates the grant, so
    /// a redemption that committed is answered to every repeat of its action, whatever happens to
    /// this attempt afterwards. The admission is checked under the registry lock and again inside
    /// that commit.
    async fn grant_redeem(
        &self,
        mutation: &MutationRequest,
        caller: AuthorityCaller,
        carried: crate::authority::AdmittedMutation,
        hold: &crate::grants::ClaimHold,
    ) -> Result<ParamsValue> {
        let AuthorityCaller::Device(device_id) = caller else {
            return Err(ControllerError::PermissionDenied {
                detail: "an invitation is redeemed by the device it names".to_owned(),
            });
        };
        let params: kr_protocol::sharing::GrantRedeemParams = parse(&mutation.params)?;
        let session_id = self.invitation_session(params.invitation_id, device_id)?;
        // Written down before the decision that stands on it, so an invitation that ran out is
        // refused as expired rather than as a reading this host has not recorded.
        let now_ms = self.settled_now_ms();
        // The workers this daemon has reached, taken before the registry's lock: the store is
        // handed the set and never asks for the directory itself.
        let reached = self.directory.lock().await.reached();
        let registry = self.registry.lock().await;
        self.check_admission(&registry, &carried)?;
        let redeemed = self.sharing.redeem(
            params.invitation_id,
            device_id,
            now_ms,
            &reached,
            // Asked after the invitation's own state, so a withdrawn, expired or used invitation
            // is refused in those words, and with the registry held, so a session cannot close
            // between the question and the write. A session that is not open is one `grant.held`
            // does not offer.
            || {
                self.check_admission(&registry, &carried)?;
                match session_id {
                    Some(session_id) if open_number(&registry, session_id)?.is_none() => {
                        Err(ControllerError::PermissionDenied {
                            detail: "the session this invitation shares is no longer open"
                                .to_owned(),
                        })
                    }
                    _ => Ok(()),
                }
            },
            Some(hold),
        );
        drop(registry);
        self.settle_floor();
        encode(&kr_protocol::sharing::GrantRedeemResult {
            invitation_id: params.invitation_id,
            grant: redeemed?,
        })
    }

    /// The live grant `device_id` holds that `grant_id` was delegated from, however far up, when
    /// there is one.
    ///
    /// A grant is delegated from the grant its record names as its parent, and the parent's own
    /// record names its parent in turn. The nearest ancestor that this device holds, active, not
    /// revoked, is the one a revocation of `grant_id` is decided under. A grant the device holds
    /// itself is not its own ancestor. The walk goes to the top of the chain, however long it is,
    /// so `None` always means that no grant above this one is held by the device, never that the
    /// search stopped.
    ///
    /// # Errors
    ///
    /// Returns a storage error when a record cannot be read, and a refusal when the records name
    /// each other as parents or a grant names a parent the host does not hold, which no host
    /// writes: a chain that cannot be walked to its top is not one with no ancestor held.
    pub(crate) fn delegating_ancestor(
        &self,
        device_id: kr_protocol::ids::DeviceId,
        grant_id: kr_protocol::ids::GrantId,
    ) -> Result<Option<kr_protocol::ids::GrantId>> {
        let grants = self.sharing.grants();
        let Some(mut below) = grants.record(grant_id)? else {
            return Ok(None);
        };
        let mut seen = std::collections::HashSet::from([grant_id]);
        while let Some(parent_id) = below.grant.parent_grant_id.as_ref().copied() {
            if !seen.insert(parent_id) {
                return Err(ControllerError::PermissionDenied {
                    detail: "this host's grants name each other as parents".to_owned(),
                });
            }
            let Some(parent) = grants.record(parent_id)? else {
                return Err(ControllerError::PermissionDenied {
                    detail: "a grant of this host names a parent that it does not hold".to_owned(),
                });
            };
            if parent.grant.recipient_device_id == device_id
                && parent.is_active()
                && parent.revoked_at_ms.is_none()
            {
                return Ok(Some(parent_id));
            }
            below = parent;
        }
        Ok(None)
    }

    /// The live grant `device_id` holds that `grant_id` was delegated from, or a refusal.
    ///
    /// A grant that does not exist and one with no such ancestor are refused alike, so a refusal
    /// says nothing of which grants exist.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::PermissionDenied`] when this device holds no live grant that the
    /// named one descends from, and what [`Self::delegating_ancestor`] returns otherwise.
    pub(crate) fn require_delegating_ancestor(
        &self,
        device_id: kr_protocol::ids::DeviceId,
        grant_id: kr_protocol::ids::GrantId,
    ) -> Result<kr_protocol::ids::GrantId> {
        let denied = || ControllerError::PermissionDenied {
            detail: "this device holds no grant that this one was delegated from".to_owned(),
        };
        match self.delegating_ancestor(device_id, grant_id) {
            Ok(Some(ancestor)) => Ok(ancestor),
            Ok(None) => Err(denied()),
            // A chain this host cannot walk is the owner's to read, and says nothing to a device of
            // which grants exist: it is refused in the words of every other refusal here.
            Err(ControllerError::PermissionDenied { detail }) => {
                eprintln!("kr-controller: a revocation by device {device_id} met {detail}");
                Err(denied())
            }
            Err(error) => Err(error),
        }
    }

    /// Revokes a grant, its descendants, and everything they were being used for.
    async fn grant_revoke(
        &self,
        actor_id: &ActorId,
        caller: AuthorityCaller,
        mutation: &MutationRequest,
        carried: crate::authority::AdmittedMutation,
        hold: &crate::grants::ClaimHold,
        withdrew: &mut Option<HostWithdrawal>,
    ) -> Result<ParamsValue> {
        let params: kr_protocol::sharing::GrantRevokeParams = parse(&mutation.params)?;
        // A paired device revokes what it delegated, and what was delegated on from that: a grant
        // below one it holds. The door decided it from the grants as they stood then. Decided
        // again here, so a request that waited for the claim is held to the grants as they stand;
        // a share revoked after this point is caught where the revocation is written, which asks
        // the admission again and finds the share's revocation advanced the revision.
        if let AuthorityCaller::Device(device_id) = caller {
            self.require_delegating_ancestor(device_id, params.grant_id)?;
        }
        let (revoked, proof) = self
            .revoke_grant_proving(
                params.grant_id,
                Audience::of(actor_id),
                Some(&carried),
                Some(hold),
            )
            .await?;
        *withdrew = proof;
        encode(&revoked)
    }

    /// Hands a session's control to another paired device, on the owner's confirmation.
    ///
    /// The plan is built from this host's own records, so it is what an owner device was shown
    /// when the host described the transfer for the same action, and the answer an owner device
    /// recorded for exactly that plan is spent here, once, before anything is written. A transfer
    /// whose grant is gone, not redeemed or revoked, whose devices are not paired, or whose plan
    /// hands over more than the grant carries, is refused before the confirmation is spent. One
    /// that fails at the write, because the grant ran out or a device was revoked after the plan
    /// was built, has spent it and writes nothing, and the action keeps that refusal. The grant
    /// written is the one the plan builds, and the grant it gives up is revoked in the same
    /// commit.
    async fn grant_transfer(
        &self,
        actor_id: &ActorId,
        mutation: &MutationRequest,
        carried: crate::authority::AdmittedMutation,
        hold: &crate::grants::ClaimHold,
    ) -> Result<ParamsValue> {
        use crate::sharing::OwnerConfirmations as _;

        let params: kr_protocol::sharing::GrantTransferParams = parse(&mutation.params)?;
        let plan = self.transfer_plan(actor_id, &params, mutation.action_id)?;
        let pairing = self
            .network
            .get()
            .map(|guard| std::sync::Arc::clone(guard.pairing()))
            .ok_or_else(|| {
                ControllerError::NotConfigured(match self.route_closed_network_clause() {
                    Some(clause) => format!(
                        "this transfer needs an owner device's confirmation, and this host is not \
                         on the network, so it has none to ask: {clause}"
                    ),
                    None => "this transfer needs an owner device's confirmation, and this host is \
                             not on the network, so it has none to ask; select a network and \
                             restart it"
                        .to_owned(),
                })
            })?;
        let digest = plan
            .action_digest()
            .map_err(|error| ControllerError::InvalidArgument(error.to_string()))?;
        let confirmed = pairing.accept_recorded(&crate::sharing::ExactAction {
            action: kr_protocol::confirmation::TransferControlPlan::sensitive_action(),
            digest,
            destination: Some(&plan.to_keys),
            rights: &plan.actions,
        })?;
        encode(
            &self
                .transfer_control(
                    &plan,
                    &confirmed,
                    pairing.clock(),
                    Some(&carried),
                    Some(hold),
                )
                .await?,
        )
    }

    /// What a transfer of control would do, as this host's records state it.
    ///
    /// It is the plan an owner device is shown when it is asked to confirm the transfer, and the
    /// plan the transfer then writes, so it is built here once from the grant given up and the two
    /// devices. Nothing in it is a caller's word but the three things it names: the session, the
    /// grant and the receiving device.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::PermissionDenied`] for a grant this host does not hold or that
    /// carries no control to transfer, for a device that is not paired with all four of its keys
    /// held, for a giving device that holds a grant the given-up one was delegated from, for a
    /// chain of grants that cannot be walked to its top, and for a plan that hands over more than
    /// the grant carries; and a storage error when a record cannot be read.
    pub(crate) fn transfer_plan(
        &self,
        actor_id: &ActorId,
        params: &kr_protocol::sharing::GrantTransferParams,
        action_id: kr_protocol::ids::ActionId,
    ) -> Result<kr_protocol::confirmation::TransferControlPlan> {
        let denied = |detail: &str| ControllerError::PermissionDenied {
            detail: detail.to_owned(),
        };
        let source = self
            .sharing
            .grants()
            .record(params.from_grant_id)?
            .ok_or_else(|| denied("this host holds no such grant"))?;
        if !source.is_active() || source.revoked_at_ms.is_some() {
            return Err(denied(
                "a grant that nobody redeemed, or that was revoked, carries no control to transfer",
            ));
        }
        let paired = |device_id| {
            self.devices
                .record_for_device(device_id)
                .map(|record| record.filter(net::devices::DeviceRecord::is_paired))
        };
        let from = paired(source.grant.recipient_device_id)?
            .ok_or_else(|| denied("the transferring device is not paired with this host"))?;
        let to = paired(params.to_device_id)?
            .ok_or_else(|| denied("the receiving device is not paired with this host"))?;
        // A device that holds a grant this one was delegated from keeps control of the session
        // through it, and could revoke the replacement through it, so handing the session over
        // would hand over nothing. Who holds an ancestor does not change, so it is settled here,
        // before an owner is asked to confirm.
        if self
            .delegating_ancestor(from.device_id, source.grant.grant_id)?
            .is_some()
        {
            return Err(denied(
                "the transferring device holds a grant that this one was delegated from, so it \
                 would keep control of the session",
            ));
        }
        // The receiving device's grant ends where the one it replaces does, and no pairing carries
        // a grant past its own end: refused here, before an owner is asked to confirm what the
        // write would refuse.
        if !self.pairing_facts(&to)?.in_force {
            return Err(denied("the receiving device's pairing has run out"));
        }
        if let (
            GrantExpiry::At {
                expires_at_ms: share_ends,
            },
            GrantExpiry::At {
                expires_at_ms: pairing_ends,
            },
        ) = (source.grant.expiry, to.grant.expiry)
            && share_ends.get() > pairing_ends.get()
        {
            return Err(denied(
                "the receiving device's pairing ends before the access it would be given",
            ));
        }
        let to_keys = to.public_keys().ok_or_else(|| {
            denied("this host does not hold all four keys of the receiving device")
        })?;
        let actions = crate::sharing::transfer::transferable_actions(&source.grant);
        if actions.is_empty() {
            return Err(denied(
                "the transferring grant carries nothing to hand over",
            ));
        }
        let plan = kr_protocol::confirmation::TransferControlPlan {
            environment_id: self.paths.environment_id(),
            session_id: params.session_id,
            source_grant_id: source.grant.grant_id,
            parent_grant_id: source.grant.parent_grant_id,
            issuer_device_id: source.grant.issuer_device_id,
            from_device_id: from.device_id,
            from_device_name: from.device_name.clone(),
            to_device_id: to.device_id,
            to_device_name: to.device_name.clone(),
            to_keys,
            to_key_revision: to.device_key_revision,
            new_grant_id: kr_protocol::sharing::transfer_identity(actor_id, action_id),
            environment_selector: source.grant.environment_selector.clone(),
            actions,
            history: source.grant.history.clone(),
            expiry: source.grant.expiry,
            organisation: source.grant.organisation,
        };
        crate::sharing::transfer::check_transfer(&plan, &source.grant)?;
        Ok(plan)
    }

    /// Revokes a device, every grant it holds, and everything they were being used for.
    async fn device_revoke(
        &self,
        mutation: &MutationRequest,
        carried: crate::authority::AdmittedMutation,
        hold: &crate::grants::ClaimHold,
        withdrew: &mut Option<HostWithdrawal>,
    ) -> Result<ParamsValue> {
        let params: kr_protocol::sharing::DeviceRevokeParams = parse(&mutation.params)?;
        let (revoked, proof) = self
            .revoke_device_authority_proving(params.device_id, Some(&carried), Some(hold))
            .await?;
        *withdrew = proof;
        encode(&revoked)
    }

    /// Registers or rotates a paired device's notification-preview key under the action it
    /// arrived with, and keeps what it produced.
    ///
    /// The action's result is retained the way every other authority change's is: claimed before
    /// the effect, recorded after it, and returned to a repeat of the same action whatever has
    /// happened since. A device whose answer was lost asks again with the same action and is told
    /// what it was told the first time, even after a later rotation or once the window this
    /// action was admitted in has closed; a new action with an old revision is still refused. An
    /// attempt that ended without recording its answer is not performed again, and the repeat is
    /// told the outcome is not known: the device's record may hold that key because another action
    /// registered it.
    ///
    /// # Errors
    ///
    /// Returns what [`Self::device_preview_key_update`] refused with, a conflict when the action
    /// identifier was used for a different registration, a refusal while another attempt under the
    /// same action has not finished, and an unknown outcome for an attempt that ended unrecorded.
    pub async fn preview_key_update_action(
        &self,
        actor_id: &ActorId,
        mutation: &MutationRequest,
        carried: crate::authority::AdmittedMutation,
    ) -> Given<Result<ParamsValue>> {
        let mut origin = crate::given::Origin::Fresh;
        let hold = match self.claim_authority_change(actor_id, mutation, kr_ipc::now_ms().get()) {
            Ok(crate::grants::ActionClaim::Claimed { hold }) => hold,
            Ok(crate::grants::ActionClaim::Recorded(record)) => {
                let answer = self
                    .retained_under_authority(
                        &carried,
                        &mut origin,
                        self.recorded_authority_change(actor_id, mutation, record),
                    )
                    .await;
                return Given::from_origin(answer, origin);
            }
            Err(error) => {
                let answer = self
                    .conflict_under_authority(&carried, &mut origin, error)
                    .await;
                return Given::from_origin(Err(answer), origin);
            }
        };
        let outcome = self
            .device_preview_key_update(actor_id, mutation, carried)
            .await;
        if let Err(error) = self.settle_claim(&hold, &outcome) {
            return Given::fresh(Err(error));
        }
        drop(hold);
        Given::fresh(outcome)
    }

    /// Registers a paired device's push destination under the action it arrived with, and keeps
    /// what it produced.
    ///
    /// Retained like every authority change here: claimed before the effect, recorded after it, and
    /// returned to a repeat of the same action. A registration that fails is refused under its
    /// action; the device asks again under a new one.
    ///
    /// # Errors
    ///
    /// Returns what [`Self::device_push_register`] refused with, a conflict when the action
    /// identifier was used for a different registration, a refusal while another attempt under the
    /// same action has not finished, and an unknown outcome for an attempt that ended unrecorded.
    pub async fn push_register_action(
        &self,
        actor_id: &ActorId,
        mutation: &MutationRequest,
        carried: crate::authority::AdmittedMutation,
    ) -> Given<Result<ParamsValue>> {
        let mut origin = crate::given::Origin::Fresh;
        let hold = match self.claim_authority_change(actor_id, mutation, kr_ipc::now_ms().get()) {
            Ok(crate::grants::ActionClaim::Claimed { hold }) => hold,
            Ok(crate::grants::ActionClaim::Recorded(record)) => {
                let answer = self
                    .retained_under_authority(
                        &carried,
                        &mut origin,
                        self.recorded_authority_change(actor_id, mutation, record),
                    )
                    .await;
                return Given::from_origin(answer, origin);
            }
            Err(error) => {
                let answer = self
                    .conflict_under_authority(&carried, &mut origin, error)
                    .await;
                return Given::from_origin(Err(answer), origin);
            }
        };
        let outcome = self.device_push_register(actor_id, mutation, carried).await;
        if let Err(error) = self.settle_claim(&hold, &outcome) {
            return Given::fresh(Err(error));
        }
        drop(hold);
        Given::fresh(outcome)
    }

    /// Makes a paired device a destination this host delivers notifications to.
    ///
    /// Section 16 has the installation obtain the delivery credential from the gateway and pass it
    /// to the host through the paired channel. What the pairing recorded is the rest: the device,
    /// its grant, its preview key and its stored-envelope key. This puts the two together, after
    /// checking what a device's word does not establish:
    ///
    /// 1. The credential names the official gateway and a lifetime section 16 allows, and its
    ///    installation is the one this device's own authorisation key names
    ///    ([`crate::push::check_offered_credential`]), so a device cannot register another's.
    /// 2. No other destination, in service or not, names the installation or the authorisation,
    ///    and no revocation of the authorisation is owed.
    /// 3. The gateway takes the bearer and holds the authorisation for this host's key
    ///    ([`crate::push::runtime::DeliveryRuntime::confirm`]), asked outside every lock this host
    ///    holds. The authorisation's identifier, expiry and revision are still the device's word.
    ///
    /// Nothing is changed until all three hold. Then, with the registry held and the admission
    /// asked again where the row is written, the destination is written, and a revocation of the
    /// authorisation it sent under before is written down in the same transaction; and last the
    /// credential goes to the secret store and memory. A host that stops between the two has a
    /// destination with no credential, which delivers nothing until the device registers again,
    /// and not a credential nothing names. A device that registers again keeps the state of its
    /// preview-key rotation.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::InvalidArgument`] for a credential or a device that fails a
    /// check, and for an authorisation the gateway refuses; a transient refusal when the gateway
    /// could not be asked or did not answer as the gateway does; what the admission refuses with;
    /// and a storage error when a store cannot be written.
    pub async fn device_push_register(
        &self,
        actor_id: &ActorId,
        mutation: &MutationRequest,
        carried: crate::authority::AdmittedMutation,
    ) -> Result<ParamsValue> {
        let params: kr_protocol::push::DevicePushRegisterParams = parse(&mutation.params)?;
        let Some(device_id) = self.paired_device(actor_id) else {
            return Err(ControllerError::InvalidArgument(
                "only a paired device registers its own push destination".to_owned(),
            ));
        };
        let now_ms = self.settled_now_ms();
        let paired = |device_id: kr_protocol::ids::DeviceId| {
            self.devices
                .record_for_device(device_id)?
                .filter(|record| record.is_paired())
                .ok_or_else(|| {
                    ControllerError::InvalidArgument(format!(
                        "device {device_id} is not paired or has been revoked"
                    ))
                })
        };
        let recorded = paired(device_id)?;
        if recorded.notification_preview.is_none() {
            return Err(ControllerError::InvalidArgument(
                "this device has no notification-preview key on record; it declares its keys \
                 first"
                    .to_owned(),
            ));
        }
        let offered = params.credential;
        crate::push::check_offered_credential(
            &offered,
            &recorded.authorisation,
            now_ms,
            &self.gateways,
        )?;
        let destination_id = kr_delivery::destination::DestinationId::new(device_id.to_string())
            .map_err(|error| ControllerError::InvalidArgument(error.to_string()))?;
        self.refuse_a_destination_held_by_another(&destination_id, &offered)?;
        let registering =
            self.what_is_registered(&destination_id, &offered, params.previews_enabled)?;
        let credentials = std::sync::Arc::clone(self.delivery_runtime().credentials());
        // The gateway is asked off the runtime's threads and outside every lock this host holds:
        // it can take as long as its deadlines allow, and nothing else waits for it.
        let runtime = std::sync::Arc::clone(self.delivery_runtime());
        let for_gateway = offered.clone();
        tokio::task::spawn_blocking(move || runtime.confirm(device_id, &for_gateway, registering))
            .await
            .map_err(|_| ControllerError::Refused {
                code: ErrorCode::ResourceUnavailable,
                detail: "the check of the credential stopped before it finished".to_owned(),
            })?
            .map_err(|confirmation| match confirmation {
                // The gateway's own answer about this credential: asking again with it is asking
                // for the same refusal, and the device has to issue another.
                crate::push::Confirmation::Refused(detail) => ControllerError::InvalidArgument(
                    format!("the gateway does not confirm the authorisation: {detail}"),
                ),
                crate::push::Confirmation::NotAsked(detail) => ControllerError::Refused {
                    code: ErrorCode::UpstreamUnavailable,
                    detail: format!(
                        "the gateway could not be asked about the authorisation: {detail}"
                    ),
                },
                crate::push::Confirmation::Limited(detail) => ControllerError::Refused {
                    code: ErrorCode::RateLimited,
                    detail,
                },
            })?;
        let registry = self.registry.lock().await;
        // The gateway is asked again whether it is one the host allows, with the registry held:
        // the list moves under the registry too, so a gateway taken out of it while this one was
        // answering has its credentials let go of before this registration is written or after it
        // is refused, and never between.
        if !self.gateways.allows(offered.gateway_origin.as_str()) {
            return Err(ControllerError::InvalidArgument(
                "this host no longer delivers through that gateway; its installation requests an \
                 authorisation from another"
                    .to_owned(),
            ));
        }
        // Asked again with the registry held, which is where destinations are written: another
        // device's registration for the same installation can have finished while the gateway was
        // answering this one.
        self.refuse_a_destination_held_by_another(&destination_id, &offered)?;
        // The device's record and the destination are read again with the registry held, because
        // both can have moved while the gateway was answering: a key rotation that landed in the
        // directory must not be written back over by the key this registration read before it.
        let recorded = paired(device_id)?;
        let preview_key = recorded.notification_preview.ok_or_else(|| {
            ControllerError::InvalidArgument("no preview key on record".to_owned())
        })?;
        let existing = self.delivery.with(|producer| {
            producer
                .journal()
                .destination(&destination_id)
                .map_err(|error| ControllerError::Storage {
                    operation: "read a delivery destination",
                    detail: error.to_string(),
                })
        })?;
        let previous = existing
            .as_ref()
            .and_then(kr_delivery::destination::DestinationRecord::as_push);
        let push = kr_delivery::destination::PushDestination {
            installation_id: offered.installation_id,
            sender_record_id: offered.sender_record_id,
            preview_keys: previous.map_or_else(
                || {
                    kr_delivery::destination::PreviewKeys::only(
                        preview_key,
                        recorded.device_key_revision.get(),
                    )
                },
                |held| held.preview_keys.clone(),
            ),
            previews_enabled: params.previews_enabled,
            mailbox_key: recorded.stored_envelope,
        };
        let record = crate::push::DeliveryModule::push_destination(
            destination_id,
            push,
            kr_delivery::destination::DeliveryRule {
                name: "the paired device's own grant".to_owned(),
                grant_id: Some(recorded.grant.grant_id),
            },
            now_ms,
        );
        // The admission, asked where the row is written: the connection's admission, and the
        // device's own grant on both of its clocks, from memory alone.
        let admitted = || {
            self.check_admission(&registry, &carried)?;
            if self.lifetimes().in_force_now(device_id, &recorded.grant) {
                Ok(())
            } else {
                Err(ControllerError::PermissionDenied {
                    detail: "this device's grant has run out, so it can register no destination; \
                             pairing a new device gives notifications one that stands"
                        .to_owned(),
                })
            }
        };
        admitted()?;
        // An authorisation this destination sent under before, and does not now, is revoked: the
        // debt is written in the transaction that moves the destination off it.
        // A record out of service with no rule is one an earlier removal or unpairing ended, whose
        // revocation is owed or paid: it is not owed a second time.
        let replaced = previous
            .filter(|_| {
                existing
                    .as_ref()
                    .is_some_and(|record| record.enabled || record.rule.is_some())
            })
            .map(|held| held.sender_record_id)
            .filter(|old| *old != offered.sender_record_id);
        let owing_origin = replaced.map(|old| {
            credentials
                .held_origin(old)
                .unwrap_or_else(|| self.gateways.official().to_owned())
        });
        let owing = replaced
            .zip(owing_origin.as_deref())
            .map(|(old, origin)| (old, origin, now_ms));
        if !self.delivery.configure_owing(&record, &admitted, owing)? {
            return Err(ControllerError::PermissionDenied {
                detail: "the registration was not admitted".to_owned(),
            });
        }
        credentials
            .keep(offered.clone())
            .map_err(|detail| ControllerError::Storage {
                operation: "keep a delivery credential",
                detail,
            })?;
        if let Some(old) = replaced {
            self.retire_sender(old, &credentials);
        }
        drop(registry);
        if replaced.is_some() {
            self.delivery_runtime().sweep_revocations_soon();
        }
        encode(&kr_protocol::push::DevicePushRegisterResult {
            device_id,
            installation_id: offered.installation_id,
            sender_record_id: offered.sender_record_id,
            credential_expires_at_ms: offered.expires_at_ms,
        })
    }

    /// Says which allowance a registration is counted in: a change of the choice of previews when
    /// it keeps the authorisation and installation the destination in service names and takes the
    /// other choice, and a new credential otherwise. The bearer is confirmed either way. Read
    /// before the gateway is asked and not held, so a destination that moves meanwhile has only
    /// been counted in the other allowance.
    fn what_is_registered(
        &self,
        destination_id: &kr_delivery::destination::DestinationId,
        offered: &kr_protocol::push::PushDeliveryCredential,
        previews_enabled: bool,
    ) -> Result<crate::push::runtime::Registering> {
        use crate::push::runtime::Registering::{NewCredential, PreviewsChoice};

        let held = self.delivery.with(|producer| {
            producer
                .journal()
                .destination(destination_id)
                .map_err(|error| ControllerError::Storage {
                    operation: "read a delivery destination",
                    detail: error.to_string(),
                })
        })?;
        Ok(held
            .filter(|record| record.enabled)
            .as_ref()
            .and_then(kr_delivery::destination::DestinationRecord::as_push)
            .filter(|held| {
                held.sender_record_id == offered.sender_record_id
                    && held.installation_id == offered.installation_id
                    && held.previews_enabled != previews_enabled
            })
            .map_or(NewCredential, |_| PreviewsChoice))
    }

    /// Refuses a registration whose installation or authorisation another device's destination
    /// holds. The journal allows one destination for an installation, and the delivery budget is
    /// counted for it, so a device must not be able to take another's.
    fn refuse_a_destination_held_by_another(
        &self,
        destination_id: &kr_delivery::destination::DestinationId,
        offered: &kr_protocol::push::PushDeliveryCredential,
    ) -> Result<()> {
        // An authorisation is named by its identifier alone, so a gateway that issues one the host
        // holds from another is refused: the credential held for it, and the debt owed for it,
        // would otherwise be this gateway's or that one's by chance.
        if self
            .delivery_runtime()
            .credentials()
            .held_origin(offered.sender_record_id)
            .is_some_and(|origin| origin != offered.gateway_origin.as_str())
        {
            return Err(ControllerError::InvalidArgument(
                "that authorisation is held for another gateway".to_owned(),
            ));
        }
        self.delivery.with(|producer| {
            let storage = |error: kr_delivery::DeliveryError| ControllerError::Storage {
                operation: "read the delivery destinations",
                detail: error.to_string(),
            };
            if producer
                .journal()
                .revocation_owed(offered.sender_record_id)
                .map_err(storage)?
            {
                return Err(ControllerError::InvalidArgument(
                    "that authorisation is being revoked; its installation requests a new one"
                        .to_owned(),
                ));
            }
            let destinations = producer.journal().destinations().map_err(storage)?;
            for other in destinations
                .iter()
                .filter(|other| other.id != *destination_id)
            {
                let Some(push) = other.as_push() else {
                    continue;
                };
                // Named by every destination that names it, in service or kept out of service as
                // the name of what was sent to it. The journal allows one destination for an
                // installation whatever became of it; an authorisation is refused for the same
                // reason here, because each start removes the stored item of one a destination
                // out of service names.
                if push.sender_record_id == offered.sender_record_id
                    || push.installation_id == offered.installation_id
                {
                    return Err(ControllerError::InvalidArgument(
                        "that installation or authorisation already receives notifications for \
                         another device"
                            .to_owned(),
                    ));
                }
            }
            Ok(())
        })
    }

    /// Writes down that this host owes the gateway a revocation of one authorisation.
    ///
    /// The gateway's origin is read from the credential held, which is gone once the authorisation
    /// is let go, so this is written first.
    fn owe_revocation(
        &self,
        sender_record_id: kr_protocol::ids::PushSenderRecordId,
        credentials: &crate::push::credentials::HeldCredentials,
    ) -> Result<()> {
        let origin = credentials
            .held_origin(sender_record_id)
            .unwrap_or_else(|| self.gateways.official().to_owned());
        let now_ms = self.settled_now_ms();
        self.delivery.with(|producer| {
            producer
                .journal_mut()
                .owe_revocation(sender_record_id, &origin, now_ms)
                .map_err(|error| ControllerError::Storage {
                    operation: "write down a revocation owed to the gateway",
                    detail: error.to_string(),
                })
        })
    }

    /// Lets go of an authorisation this host no longer delivers under: the held credential and its
    /// item in the secret store.
    fn retire_sender(
        &self,
        sender_record_id: kr_protocol::ids::PushSenderRecordId,
        credentials: &crate::push::credentials::HeldCredentials,
    ) {
        if let Err(detail) = credentials.forget(sender_record_id) {
            eprintln!(
                "kr-controller: a delivery credential could not be removed from the secret \
                 store: {detail}"
            );
        }
    }

    /// Lets go of every credential held for a gateway this host no longer allows, and writes down
    /// that the host owes that gateway a revocation of each authorisation.
    ///
    /// The debt is written before the credential is let go of, as unpairing writes it, so a host
    /// that stops between the two still knows what it owes and does not load the credential
    /// again. The destination stays: its device is still paired, and holds no credential until it
    /// registers one from a gateway the host allows. The host asks the gateway for the revocations
    /// at once, and again until it has made them.
    ///
    /// Returns why a credential could not be let go of, when the debt for it could not be written
    /// down. That credential stays held and stays unusable, and the next time the document is put
    /// into force the host tries again. A secret store that will not give an item up is reported
    /// and does not hold anything back: the debt asks for it again.
    pub(super) fn let_go_of_credentials_outside_the_gateways(&self) -> Option<Sentence> {
        let credentials = std::sync::Arc::clone(self.delivery_runtime().credentials());
        let outside = credentials.outside();
        if outside.is_empty() {
            return None;
        }
        let now_ms = self.settled_now_ms();
        let mut failure = None;
        for (sender_record_id, origin) in outside {
            let written = self.delivery.with(|producer| {
                producer
                    .journal_mut()
                    .owe_revocation(sender_record_id, &origin, now_ms)
                    .map_err(|error| ControllerError::Storage {
                        operation: "write down a revocation owed to the gateway",
                        detail: error.to_string(),
                    })
            });
            match written {
                Ok(()) => self.retire_sender(sender_record_id, &credentials),
                Err(error) => {
                    failure.get_or_insert_with(|| {
                        Sentence::new()
                            .stated(
                                "the credentials of a push gateway the document does not list \
                                 were not let go of, because the revocation they owe could not \
                                 be written down: ",
                            )
                            .withheld(ContentClass::Message, &error.to_string())
                    });
                }
            }
        }
        self.delivery_runtime().sweep_revocations_soon();
        failure
    }

    /// Ends a device's push destination, as [`Self::end_push_destination`] does, and says so on
    /// stderr when it cannot: unpairing and a start have nobody to tell.
    pub(super) fn retire_push_destination(&self, device_id: kr_protocol::ids::DeviceId) {
        if let Err(error) = self.end_push_destination(device_id) {
            eprintln!("kr-controller: a device's push destination was not ended: {error}");
        }
    }

    /// Ends a device's push destination: the destination, the credential held for it and its item
    /// in the secret store, and owes the gateway a revocation of the authorisation behind it.
    ///
    /// Section 16: "Unpairing calls `push.sender.revoke` and removes credentials; revoked records
    /// cannot renew." The revocation is written down before anything is removed, so a host that
    /// stops part way knows what it owes, and it is asked for at once and then until the gateway
    /// has taken it ([`crate::push::DeliveryModule::settle_revocations`]). The origin is read from
    /// the credential held, which is gone once this has run.
    ///
    /// A device that has no destination has nothing to end, and ending one twice is ending it
    /// once.
    ///
    /// # Errors
    ///
    /// Returns why the destination could not be read, the debt written down or the destination
    /// removed. The destination then stays, so the next start or the next call finds it again.
    fn end_push_destination(
        &self,
        device_id: kr_protocol::ids::DeviceId,
    ) -> Result<kr_delivery::journal::DestinationRemoval> {
        let nothing = kr_delivery::journal::DestinationRemoval::default();
        let Ok(destination_id) =
            kr_delivery::destination::DestinationId::new(device_id.to_string())
        else {
            return Ok(nothing);
        };
        let now_ms = self.settled_now_ms();
        let credentials = std::sync::Arc::clone(self.delivery_runtime().credentials());
        let found = self.delivery.with(|producer| {
            producer
                .journal()
                .destination(&destination_id)
                .map_err(|error| ControllerError::Storage {
                    operation: "read a delivery destination",
                    detail: error.to_string(),
                })
        })?;
        let Some(record) = found else {
            return Ok(nothing);
        };
        let Some(push) = record.as_push() else {
            return Ok(nothing);
        };
        // A destination already out of service, kept without a rule as the name of what was
        // sent, was ended before: its revocation is owed or paid, and is not owed a second time.
        if !record.enabled && record.rule.is_none() {
            return Ok(nothing);
        }
        let sender_record_id = push.sender_record_id;
        self.owe_revocation(sender_record_id, &credentials)?;
        let removal = self.delivery.remove(&destination_id, now_ms)?;
        self.retire_sender(sender_record_id, &credentials);
        self.delivery_runtime().sweep_revocations_soon();
        Ok(removal)
    }

    /// Removes the destination configured under one identifier, whatever it is.
    fn end_destination(
        &self,
        destination_id: &kr_delivery::destination::DestinationId,
    ) -> Result<kr_delivery::journal::DestinationRemoval> {
        if let Ok(device_id) = destination_id
            .as_str()
            .parse::<kr_protocol::ids::DeviceId>()
        {
            return self.end_push_destination(device_id);
        }
        self.delivery.remove(destination_id, self.settled_now_ms())
    }

    /// Ends the push destination of every device that is no longer paired, at a start and by the
    /// watch that runs while the daemon does.
    ///
    /// A device is revoked, or its grant runs out, and a host stops before it has ended the
    /// destination: nothing is delivered to it either way, because its grant no longer reaches
    /// anything, but the destination, the credential and the authorisation would stay. A grant
    /// that runs out while the daemon runs is found by whatever asks about it, and a device nothing
    /// is delivered to is asked about here: a destination out of service because the provider
    /// rejected its token still holds its rule and its credential, which is renewed for as long as
    /// it is held. An ending that failed is tried again by the next call. Returns how many
    /// destinations it ended; one that could not be ended is reported on standard error.
    ///
    /// # Errors
    ///
    /// Returns an error when the destinations or the device directory cannot be read.
    pub fn recover_push_destinations(&self) -> Result<usize> {
        let destinations = self.delivery.with(|producer| {
            producer
                .journal()
                .destinations()
                .map_err(|error| ControllerError::Storage {
                    operation: "read the delivery destinations",
                    detail: error.to_string(),
                })
        })?;
        let mut ended = 0;
        for destination in destinations {
            // A destination already ended keeps no rule, and has nothing more to end.
            if destination.as_push().is_none() || destination.rule.is_none() {
                continue;
            }
            let Ok(device_id) = destination
                .id
                .as_str()
                .parse::<kr_protocol::ids::DeviceId>()
            else {
                continue;
            };
            let paired = match self.devices.record_for_device(device_id)? {
                Some(record) if record.is_paired() => {
                    // Asking where the grant stands is what finds an end and writes it down. An
                    // answer that cannot be had, such as a clock this host distrusts, writes
                    // nothing and leaves the device paired.
                    let _ = self.lifetimes().paired_standing(&record);
                    self.devices
                        .record_for_device(device_id)?
                        .is_some_and(|record| record.is_paired())
                }
                _ => false,
            };
            if !paired {
                match self.end_push_destination(device_id) {
                    Ok(_) => ended += 1,
                    Err(error) => eprintln!(
                        "kr-controller: a device's push destination was not ended: {error}"
                    ),
                }
            }
        }
        Ok(ended)
    }

    /// Brings the device directory up to the preview keys the delivery journal holds.
    ///
    /// A key update writes the delivery journal first and the device directory second. A host that
    /// stopped between the two has a journal one registration ahead, and nothing else would put
    /// the directory right if the device never asked again. So a start compares the two for every
    /// paired device the journal delivers to and records in the directory what the journal already
    /// holds. The journal is never moved back: it is the store that took the registration first.
    ///
    /// Returns how many devices it brought up to date.
    ///
    /// # Errors
    ///
    /// Returns an error when either store cannot be read or the directory cannot be written.
    pub fn recover_preview_keys(&self) -> Result<usize> {
        let destinations = self.delivery.with(|producer| {
            producer
                .journal()
                .destinations()
                .map_err(|error| ControllerError::Storage {
                    operation: "read the delivery destinations",
                    detail: error.to_string(),
                })
        })?;
        let mut recovered = 0;
        for destination in destinations {
            let Some(push) = destination.as_push() else {
                continue;
            };
            let Ok(device_id) = destination
                .id
                .as_str()
                .parse::<kr_protocol::ids::DeviceId>()
            else {
                continue;
            };
            let Some(record) = self.devices.record_for_device(device_id)? else {
                continue;
            };
            let revision = kr_protocol::ids::DeviceKeyRevision::new(push.preview_keys.revision);
            if record.revoked_at_ms.is_some() || record.device_key_revision >= revision {
                continue;
            }
            // Finishing what the journal already took: nothing refuses it any more.
            if self.devices.update_preview_key(
                device_id,
                push.preview_keys.current,
                revision,
                || Ok(()),
            )? == net::devices::PreviewKeyOutcome::Recorded
            {
                recovered += 1;
            }
        }
        Ok(recovered)
    }

    /// Rotates a paired device's notification-preview key and revision, under the admission it was
    /// asked under.
    ///
    /// The admission travels into the writes. Both stores are written with the registry held, and
    /// the admission is asked there, after every wait: its deadline on the continuous clock, the
    /// authority it was admitted under, and the device's own grant on both clocks, so a bound that
    /// ran out while the effect waited for its turn stops it. The journal is written first, because
    /// it can refuse a registration for a reason the directory knows nothing about, and the
    /// admission is asked immediately before that write. Once the journal has taken the
    /// registration the directory is completed without asking again: a registration the journal
    /// holds is one the host owes the directory, and refusing the second half would answer a
    /// registration that took effect as one that did not. When the journal writes nothing, because
    /// it holds no destination for the device or already holds this registration, the admission is
    /// asked inside the directory's own write instead.
    ///
    /// # Errors
    ///
    /// Returns what the admission refuses with, [`ControllerError::InvalidArgument`] for a
    /// revision that does not follow the recorded one, and a storage error when a store cannot be
    /// reached.
    pub async fn device_preview_key_update(
        &self,
        actor_id: &ActorId,
        mutation: &MutationRequest,
        carried: crate::authority::AdmittedMutation,
    ) -> Result<ParamsValue> {
        let params: kr_protocol::sharing::DevicePreviewKeyUpdateParams = parse(&mutation.params)?;
        // Section 16 registers this key through the device's own authenticated channel, so the
        // caller has to be a paired device and the device has to be the one it names. An actor
        // this host cannot resolve to a paired device is not one of them: a revocation between
        // the connection's admission and this write leaves exactly that, and it refuses here.
        if self.paired_device(actor_id) != Some(params.device_id) {
            return Err(ControllerError::InvalidArgument(
                "a paired device may register only its own preview key".to_owned(),
            ));
        }
        let now_ms = self.settled_now_ms();
        let destination_id =
            kr_delivery::destination::DestinationId::new(params.device_id.to_string())
                .map_err(|error| ControllerError::InvalidArgument(error.to_string()))?;
        // What the device directory already holds decides whether this registration is one at all,
        // and it is read before anything is written so that a registration neither store will take
        // changes neither of them.
        let recorded = self
            .devices
            .record_for_device(params.device_id)?
            .filter(|record| record.revoked_at_ms.is_none())
            .ok_or_else(|| {
                ControllerError::InvalidArgument(format!(
                    "device {} is not paired or has been revoked",
                    params.device_id
                ))
            })?;
        if recorded.device_key_revision > params.revision
            || (recorded.device_key_revision == params.revision
                && recorded.notification_preview != Some(params.notification_preview))
        {
            return Err(ControllerError::InvalidArgument(format!(
                "revision {} does not follow the recorded revision {}",
                params.revision.get(),
                recorded.device_key_revision.get()
            )));
        }
        let registry = self.registry.lock().await;
        // The admission, asked where both stores are about to be written: the connection's
        // admission, and the device's own grant on both of its clocks, from memory alone so that it
        // is safe inside the directory's transaction.
        let admitted = || {
            self.check_admission(&registry, &carried)?;
            if self
                .lifetimes()
                .in_force_now(params.device_id, &recorded.grant)
            {
                Ok(())
            } else {
                Err(ControllerError::PermissionDenied {
                    detail: "this device's grant has run out, so it cannot rotate its key; the \
                             owner can invite a device this host has not paired before"
                        .to_owned(),
                })
            }
        };
        // The delivery journal is written first, because it is the store that can refuse a
        // registration for a reason the directory knows nothing about: section 16 keeps one
        // replaced key, so a rotation while an earlier replacement still has notifications
        // outstanding is refused. A refusal therefore leaves both stores as they were. Both take
        // the same registration again without complaint, so a resubmission after a lost answer,
        // and a restart between the two writes, both end with the two agreeing.
        let journal_took_it = match self.delivery.update_preview_key(
            &destination_id,
            params.notification_preview,
            params.revision.get(),
            now_ms,
            &admitted,
        ) {
            Ok(wrote) => wrote,
            Err(ControllerError::InvalidArgument(message))
                if message.contains("is not a destination this host has configured") =>
            {
                // The device has registered a key before this host configured it as a delivery
                // destination. The directory holds the key, and configuring the destination takes
                // it from there.
                false
            }
            Err(error) => return Err(error),
        };
        let outcome = if journal_took_it {
            self.devices.update_preview_key(
                params.device_id,
                params.notification_preview,
                params.revision,
                || Ok(()),
            )?
        } else {
            self.devices.update_preview_key(
                params.device_id,
                params.notification_preview,
                params.revision,
                admitted,
            )?
        };
        drop(registry);
        match outcome {
            net::devices::PreviewKeyOutcome::Recorded
            | net::devices::PreviewKeyOutcome::AlreadyRecorded => {}
            net::devices::PreviewKeyOutcome::RevisionBehind(recorded) => {
                return Err(ControllerError::InvalidArgument(format!(
                    "revision {} does not follow the recorded revision {}",
                    params.revision.get(),
                    recorded.get()
                )));
            }
            net::devices::PreviewKeyOutcome::NotPaired => {
                return Err(ControllerError::InvalidArgument(format!(
                    "device {} is not paired or has been revoked",
                    params.device_id
                )));
            }
        }
        encode(&kr_protocol::sharing::DevicePreviewKeyUpdateResult {
            device_id: params.device_id,
            revision: params.revision,
            notification_preview: params.notification_preview,
        })
    }

    /// This host's own device identity, derived from its environment.
    #[must_use]
    pub(crate) fn host_device_id(&self) -> kr_protocol::ids::DeviceId {
        kr_protocol::ids::DeviceId::new(self.paths.environment_id().get())
    }
}

/// What a paired device is told when a share it delegates cannot be carried by its recipient's
/// pairing: one sentence that names nothing of another device's pairing.
const DELEGATED_SHARE_REFUSAL: &str =
    "this host cannot share the session with that device for that long";

/// How one device's pairing stands ([`Controller::pairing_facts`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PairingFacts {
    /// When the pairing ends, in UTC milliseconds. None for a pairing that never ends.
    pub(crate) ends_at_ms: Option<u64>,
    /// Whether the pairing is in force now, on both clocks.
    pub(crate) in_force: bool,
    /// Whether the pairing admits every session of this environment.
    pub(crate) all_sessions: bool,
}

/// The refusal of a share its recipient cannot carry. A paired device that delegates is given one
/// sentence whatever the reason, because the reasons would tell it of another device's pairing.
fn recipient_refusal(delegating: bool, detail: &str) -> ControllerError {
    ControllerError::PermissionDenied {
        detail: if delegating {
            DELEGATED_SHARE_REFUSAL.to_owned()
        } else {
            detail.to_owned()
        },
    }
}

/// Whether a session's reservation is for a session that is open: neither closed nor failed.
pub(super) fn reservation_is_open(reservation: &crate::registry::Reservation) -> bool {
    !matches!(
        reservation.phase,
        crate::registry::LaunchPhase::Closed | crate::registry::LaunchPhase::Failed
    )
}

impl Controller {
    /// Refuses a read that needs `session_id` open when the registry holds it closed, or holds no
    /// reservation for it. The registry is looked at under its lock, at this moment.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::SessionClosed`] for a session that ran and has closed,
    /// [`ControllerError::UnknownSession`] for one this host holds no running reservation for, and
    /// the registry's own error when the reservation cannot be read.
    pub(crate) async fn require_open(&self, session_id: SessionId) -> Result<()> {
        let registry = self.registry.lock().await;
        require_open_session(&registry, session_id)
    }
}

/// Refuses a request that needs `session_id` open when it is not.
///
/// A session that ran and has closed is refused as closed. One this host has no reservation for,
/// and one whose launch failed and so never ran, is refused as unknown.
///
/// # Errors
///
/// Returns [`ControllerError::SessionClosed`] or [`ControllerError::UnknownSession`] for a session
/// that is not open, and a registry error when the reservation cannot be read.
fn require_open_session(registry: &crate::registry::Registry, session_id: SessionId) -> Result<()> {
    match registry.reservation_for_session(session_id)? {
        Some(reservation) if reservation_is_open(&reservation) => Ok(()),
        Some(reservation) if matches!(reservation.phase, crate::registry::LaunchPhase::Closed) => {
            Err(ControllerError::SessionClosed {
                session: session_id.to_string(),
            })
        }
        Some(_) | None => Err(ControllerError::UnknownSession {
            session: session_id.to_string(),
        }),
    }
}

/// A span in words a person reads in a refusal: whole days, hours or minutes, rounded down.
fn how_long(ms: u64) -> String {
    let minutes = ms / 60_000;
    match minutes {
        0 => "less than a minute".to_owned(),
        1 => "1 minute".to_owned(),
        2..=119 => format!("{minutes} minutes"),
        120..=2_879 => format!("{} hours", minutes / 60),
        _ => format!("{} days", minutes / 1_440),
    }
}

/// The one refusal of parameters that do not read as `delivery.destination.secret.set`'s.
const SECRET_PARAMS_REFUSAL: &str = "delivery.destination.secret.set takes a destination_id and \
     one secret: {kind: slack or discord, webhook_url}, {kind: telegram, bot_token} or {kind: \
     email, account: {server, port, security, username, password, from_address}}";

/// Reads the parameters of `delivery.destination.secret.set`.
///
/// They carry a credential, and a decoder's own account of what it could not read quotes what it
/// was given: a webhook address sent where the object belongs, a field named with a token. So
/// every refusal here is one fixed sentence that repeats nothing the request carried.
pub(super) fn secret_params(
    params: &ParamsValue,
) -> Result<kr_protocol::delivery::DeliveryDestinationSecretSetParams> {
    params
        .to_typed()
        .map_err(|_| ControllerError::InvalidArgument(SECRET_PARAMS_REFUSAL.to_owned()))
}

/// The one refusal of parameters that do not read as `network.proxy_login.set`'s.
const PROXY_LOGIN_PARAMS_REFUSAL: &str = "network.proxy_login.set takes the proxy as an origin \
     with no user name or password, and a login of a user name, a colon and a password, where \
     the user name is not empty and neither part has a control character or more than 255 bytes";

/// The one refusal of parameters that do not read as `network.proxy_login.clear`'s.
const PROXY_LOGIN_CLEAR_REFUSAL: &str = "network.proxy_login.clear takes no parameters";

/// Reads the parameters of `network.proxy_login.set`: the proxy's canonical origin and the line of
/// the login.
///
/// They carry a password, and a decoder's own account of what it could not read quotes what it was
/// given, so every refusal here is one fixed sentence that repeats nothing the request carried.
pub(super) fn proxy_login_params(
    params: &ParamsValue,
) -> Result<(String, kr_crypto::secret::SecretVec)> {
    let refused = || ControllerError::InvalidArgument(PROXY_LOGIN_PARAMS_REFUSAL.to_owned());
    let params: kr_protocol::network_proxy::NetworkProxyLoginSetParams =
        params.to_typed().map_err(|_| refused())?;
    let proxy: kr_transport::config::ProxyUrl = params.proxy.parse().map_err(|_| refused())?;
    let line = kr_crypto::secret::SecretVec::new(params.login.expose().as_bytes().to_vec());
    kr_transport::proxy::ProxyCredential::parse_line(&line).map_err(|_| refused())?;
    Ok((proxy.to_string(), line))
}

/// Reads the parameters of `network.proxy_login.clear`, which has none.
pub(super) fn proxy_login_clear_params(params: &ParamsValue) -> Result<()> {
    params
        .to_typed::<kr_protocol::network_proxy::NetworkProxyLoginClearParams>()
        .map(|_| ())
        .map_err(|_| ControllerError::InvalidArgument(PROXY_LOGIN_CLEAR_REFUSAL.to_owned()))
}

/// The one refusal of parameters that do not read as `voice.credential.set`'s.
const VOICE_SET_PARAMS_REFUSAL: &str = "voice.credential.set takes one provider and one key: \
     {kind: openai_live, key}";

/// The one refusal of parameters that do not read as `voice.credential.forget_calls`'s.
const VOICE_FORGET_PARAMS_REFUSAL: &str = "voice.credential.forget_calls takes one provider: \
    {kind: \"openai_live\"}";

/// What the owner is told when this host keeps or refuses a key because of a call.
fn refused_voice(detail: &str) -> ControllerError {
    ControllerError::Refused {
        code: kr_protocol::error::ErrorCode::ResourceUnavailable,
        detail: detail.to_owned(),
    }
}

/// What became of a call that was still starting, as the protocol says it.
fn late_start_of(
    settled: kr_client::services::own_voice::Settled,
) -> kr_protocol::voice_credential::VoiceLateStart {
    use kr_client::services::own_voice::Settled;
    use kr_protocol::voice_credential::VoiceLateStart;
    match settled {
        Settled::NothingStarting => VoiceLateStart::None,
        Settled::LateSessionClosed => VoiceLateStart::Closed,
        Settled::MayStillRun => VoiceLateStart::MayStillRun,
    }
}

/// How long a removal waits for the tasks of the calls it ended to finish their records.
const CLEANUP_BOUND: std::time::Duration = std::time::Duration::from_secs(20);

/// The one refusal of parameters that do not read as `voice.credential.remove`'s.
const VOICE_REMOVE_PARAMS_REFUSAL: &str = "voice.credential.remove takes one provider: {kind: \
     openai_live}";

/// Reads the parameters of `voice.credential.set`.
///
/// They carry a key, and a decoder's own account of what it could not read quotes what it was
/// given, so every refusal here is one fixed sentence that repeats nothing the request carried.
pub(super) fn voice_credential_set_params(
    params: &ParamsValue,
) -> Result<kr_protocol::voice_credential::VoiceCredentialSetParams> {
    params
        .to_typed()
        .map_err(|_| ControllerError::InvalidArgument(VOICE_SET_PARAMS_REFUSAL.to_owned()))
}

/// The one refusal of parameters that do not read as `delivery.destination.configure`'s.
const CONFIGURE_PARAMS_REFUSAL: &str = "delivery.destination.configure takes a destination_id, a \
     kind (webhook, slack, discord, telegram or email), an endpoint, an idempotency_header or \
     null, a rule_name and a grant_id, and a secret where the service sends with one";

/// Reads the parameters of `delivery.destination.configure`.
///
/// An endpoint can carry a token, and a decoder's own account of what it could not read quotes
/// what it was given, so every refusal here is one fixed sentence.
pub(super) fn configure_params(
    params: &ParamsValue,
) -> Result<kr_protocol::delivery::DeliveryDestinationConfigureParams> {
    params
        .to_typed()
        .map_err(|_| ControllerError::InvalidArgument(CONFIGURE_PARAMS_REFUSAL.to_owned()))
}

/// One destination as the list says it, or none for a destination that was removed.
fn destination_summary(
    record: &kr_delivery::destination::DestinationRecord,
) -> Option<kr_protocol::delivery::DeliveryDestinationSummary> {
    use kr_delivery::destination::{DestinationKind, Idempotency};
    use kr_protocol::delivery::DeliveryDestinationKind as Listed;

    let rule = record.rule.as_ref()?;
    let (endpoint, idempotency_header) = match record.as_external() {
        Some(external) => (
            listed_endpoint(external),
            match &external.idempotency {
                Idempotency::Supported { field } => Some(field.clone()),
                Idempotency::Unsupported => None,
            },
        ),
        None => (None, None),
    };
    Some(kr_protocol::delivery::DeliveryDestinationSummary {
        destination_id: record.id.to_string(),
        kind: match record.destination.kind() {
            DestinationKind::Push => Listed::Push,
            DestinationKind::Webhook => Listed::Webhook,
            DestinationKind::Slack => Listed::Slack,
            DestinationKind::Email => Listed::Email,
            DestinationKind::Discord => Listed::Discord,
            DestinationKind::Telegram => Listed::Telegram,
        },
        endpoint: kr_protocol::scalars::Nullable(endpoint),
        idempotency_header: kr_protocol::scalars::Nullable(idempotency_header),
        rule_name: rule.name.clone(),
        grant_id: kr_protocol::scalars::Nullable(rule.grant_id),
        in_force: record.enabled,
        configured_at_ms: record.configured_at_ms,
    })
}

/// Where an external destination sends, as the list says it.
///
/// A webhook's address can carry a token in its query or fragment, so the list gives the address
/// without them; the other kinds' endpoints are a channel, a chat or a mailbox, and are given as
/// configured. An address that cannot be read again is not given at all.
fn listed_endpoint(external: &kr_delivery::destination::ExternalDestination) -> Option<String> {
    if external.kind != kr_delivery::destination::DestinationKind::Webhook {
        return Some(external.endpoint.clone());
    }
    let mut address = url::Url::parse(&external.endpoint).ok()?;
    address.set_query(None);
    address.set_fragment(None);
    Some(address.into())
}

/// Reads the parameters of `delivery.destination.remove`.
pub(super) fn remove_params(
    params: &ParamsValue,
) -> Result<kr_protocol::delivery::DeliveryDestinationRemoveParams> {
    params.to_typed().map_err(|_| {
        ControllerError::InvalidArgument(
            "delivery.destination.remove takes a destination_id".to_owned(),
        )
    })
}

/// The headers a request is framed with, which a destination's retry claim cannot name: the
/// transport sets them, and a value of the owner's would break every request to the destination.
const FRAMING_HEADERS: [&str; 11] = [
    "connection",
    "content-length",
    "content-type",
    "expect",
    "host",
    "keep-alive",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

/// Checks what a configuration asks that does not depend on this host's records, and returns the
/// identifier it names.
///
/// The identifier is bounded and is not a paired device's: that destination is made by the
/// device's own registration, and a configuration under its identifier would take it over. The
/// rule's name is a printable label, and the header a webhook deduplicates by is a header name.
/// Every refusal repeats nothing of the request.
pub(super) fn validate_configuration(
    params: &kr_protocol::delivery::DeliveryDestinationConfigureParams,
) -> Result<kr_delivery::destination::DestinationId> {
    let destination_id = destination_identifier(&params.destination_id)?;
    if params
        .destination_id
        .parse::<kr_protocol::ids::DeviceId>()
        .is_ok()
    {
        return Err(ControllerError::InvalidArgument(
            "a destination identifier of that shape belongs to a paired device, whose destination \
             is made by the device's own registration"
                .to_owned(),
        ));
    }
    if params.rule_name.is_empty()
        || params.rule_name.len() > 128
        || params.rule_name.chars().any(char::is_control)
    {
        return Err(ControllerError::InvalidArgument(
            "a rule's name is 1 to 128 bytes with no control characters".to_owned(),
        ));
    }
    if let Some(header) = params.idempotency_header.as_ref()
        && (header.is_empty()
            || header.len() > 64
            || !header
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            || FRAMING_HEADERS
                .iter()
                .any(|framing| framing.eq_ignore_ascii_case(header)))
    {
        return Err(ControllerError::InvalidArgument(
            "an idempotency header is a header name of letters, digits and hyphens, up to 64 \
             bytes, that is not one a request is framed with"
                .to_owned(),
        ));
    }
    Ok(destination_id)
}

/// Reads a notification destination's identifier out of a request.
pub(super) fn destination_identifier(
    text: &str,
) -> Result<kr_delivery::destination::DestinationId> {
    kr_delivery::destination::DestinationId::new(text).map_err(|_| {
        ControllerError::InvalidArgument(
            "a destination identifier is 1 to 128 bytes with no control characters".to_owned(),
        )
    })
}

/// The answer to a share whose attempt ended without recording what it did, when the records show
/// that it wrote nothing: nothing was shared under the action, and it is not performed again.
fn nothing_was_shared() -> ControllerError {
    ControllerError::Refused {
        code: ErrorCode::DraftConflict,
        detail:
            "an earlier attempt at this action ended before it shared anything, so nothing was \
                 shared under this action and it is not performed again; share again under a new \
                 action"
                .to_owned(),
    }
}

/// What an unfinished revocation's records show it did, once they show nothing left to do.
enum OnRecord {
    /// A grant or a device revocation: the grants it withdrew, and the grant it named.
    Revoked {
        named: Option<kr_protocol::ids::GrantId>,
        withdrawn: Vec<kr_protocol::ids::GrantId>,
    },
    /// A transfer: the grant it wrote and the grants it withdrew.
    Transferred {
        replacement: Box<kr_protocol::grant::Grant>,
        withdrawn: Vec<kr_protocol::ids::GrantId>,
    },
}

/// The answer to an action whose attempt ended without recording what it did, when this host's
/// records do not show what it did either.
fn unfinished_and_unknown() -> ControllerError {
    ControllerError::Uncertain {
        detail: "an earlier attempt at this action ended without recording what it did, and this \
                 host's records do not show it; it is not performed again, so read what it \
                 concerns before asking under a new action"
            .to_owned(),
    }
}

/// What the issuer of a share is shown of the questions and approvals it names.
#[derive(Default)]
struct NamedPreviews {
    questions: Vec<NamedQuestionPreview>,
    approvals: Vec<NamedApprovalPreview>,
    /// The visible lines of the screen, when the share includes the screen.
    live_screen: Option<kr_protocol::sharing::LiveScreenPreview>,
}

/// Why the session's worker could not say what a share names.
enum PreviewFailure {
    /// The link to the worker failed, and nothing is known about the share.
    Link(kr_ipc::IpcError),
    /// The worker answered, and its answer decides the share.
    Refused(ControllerError),
}

/// The refusal of a share whose worker could not be asked, or answered with something else: it says
/// nothing about the share, so it is transient and is not kept as the action's answer.
fn unreachable_worker(error: impl std::fmt::Display) -> ControllerError {
    ControllerError::Refused {
        code: ErrorCode::ResourceUnavailable,
        detail: format!(
            "the session's worker could not be asked what this invitation names: {error}"
        ),
    }
}

/// The refusal of a share naming a question the session's worker holds no open record of.
///
/// One text for a question it does not hold, another session's and one already answered,
/// cancelled or expired: which of them it was is nothing the issuer needs to share it.
fn no_open_question() -> PreviewFailure {
    PreviewFailure::Refused(ControllerError::InvalidArgument(
        "this invitation names a question this session holds no open record of, so its issuer \
         cannot be shown it"
            .to_owned(),
    ))
}

/// The refusal of a share naming an approval the session's worker holds no current record of:
/// one it does not hold, a resource that is not an approval a decoder interpreted, and one that has
/// ended, with one text.
fn no_current_approval() -> PreviewFailure {
    PreviewFailure::Refused(ControllerError::InvalidArgument(
        "this invitation names an approval this session holds no current record of, one still \
         pending or claimed, so its issuer cannot be shown it"
            .to_owned(),
    ))
}

/// A refusal the worker gave that is not one of the answers read as "no current record".
fn as_the_worker_gave_it(error: ProtocolError) -> PreviewFailure {
    PreviewFailure::Refused(ControllerError::Refused {
        code: error.code,
        detail: error.message,
    })
}

/// Reads an answer of the worker as `T` in the shape of its level, or refuses the share as
/// unreachable: a worker that answers a read with something else has said nothing about it.
fn answered_as<T: kr_protocol::wire::WireMessage>(
    level: kr_protocol::retained::Level,
    value: &ParamsValue,
) -> std::result::Result<T, PreviewFailure> {
    level
        .decode_value(value)
        .map_err(|error| PreviewFailure::Refused(unreachable_worker(error)))
}

/// The visible lines of the session's screen, as the share's recipient would first see them.
///
/// The worker cuts them to the scope the share would carry and says when it had to cut them;
/// [`crate::sharing::SharingService::preview`] then refuses a screen that was cut, because a
/// preview that says less than the recipient will see is the thing the preview is there to
/// prevent.
async fn read_screen(
    client: &mut BoundLink,
    session_id: SessionId,
    selection: &RoleSelection,
) -> std::result::Result<kr_protocol::sharing::LiveScreenPreview, PreviewFailure> {
    let answered = client
        .request(
            Method::SessionScreenPreview,
            &kr_protocol::sharing::SessionScreenPreviewParams {
                session_id,
                history: selection.history(),
            },
        )
        .await
        .map_err(PreviewFailure::Link)?;
    let result: kr_protocol::sharing::SessionScreenPreviewResult = match answered {
        Ok(value) => answered_as(client.level(), &value)?,
        Err(error) => return Err(as_the_worker_gave_it(error)),
    };
    let Some(screen) = result.screen.0 else {
        return Err(PreviewFailure::Refused(ControllerError::InvalidArgument(
            "the session's worker showed no screen for a share that includes it".to_owned(),
        )));
    };
    Ok(screen)
}

/// Reads, on one link to the session's worker, what it holds of each question and approval
/// `selection` names, and builds what the issuer is shown of each.
///
/// A question is shown while it is open: its text, the revision it is at and when it was asked. An
/// approval is shown while it can still be decided: what it asks ([`what_it_asks`]) and when the
/// broker recorded it. The state and the moment are the record's own, read after the snapshot that
/// found it, so an approval that ended in between is not shown.
async fn read_previews(
    client: &mut BoundLink,
    session_id: SessionId,
    selection: &RoleSelection,
) -> std::result::Result<NamedPreviews, PreviewFailure> {
    let mut previews = NamedPreviews::default();
    if selection.include_live_screen {
        previews.live_screen = Some(read_screen(client, session_id, selection).await?);
    }
    for question_id in &selection.named_questions {
        let answered = client
            .request(
                Method::QuestionRead,
                &QuestionReadParams {
                    session_id,
                    question_id: Nullable::some(*question_id),
                    include_resolved: true,
                },
            )
            .await
            .map_err(PreviewFailure::Link)?;
        let read: QuestionReadResult = match answered {
            Ok(value) => answered_as(client.level(), &value)?,
            // The worker refuses a question it does not hold without saying whether it exists.
            Err(error) if error.code == ErrorCode::PermissionDenied => {
                return Err(no_open_question());
            }
            Err(error) => return Err(as_the_worker_gave_it(error)),
        };
        let Some(question) = read.questions.into_iter().find(|question| {
            question.question_id == *question_id
                && question.session_id == session_id
                && !question.state.is_resolved()
        }) else {
            return Err(no_open_question());
        };
        previews.questions.push(NamedQuestionPreview {
            question_id: question.question_id,
            revision: question.revision,
            question: question.question,
            created_at_ms: question.created_at_ms,
        });
    }
    if selection.named_approvals.is_empty() {
        return Ok(previews);
    }
    let held = holding(client, session_id, &selection.named_approvals).await?;
    for resource_id in &selection.named_approvals {
        let Some(resource) = held.get(resource_id).filter(|resource| {
            resource.kind == PendingKind::Approval && resource.interpretation_verified
        }) else {
            return Err(no_current_approval());
        };
        let answered = client
            .request(
                Method::AgentApprovalInspect,
                &AgentApprovalInspectParams {
                    subject: AgentSubject {
                        session_id,
                        application_instance_id: resource.application_instance_id,
                    },
                    resource_id: *resource_id,
                },
            )
            .await
            .map_err(PreviewFailure::Link)?;
        let record: AgentApprovalInspectResult = match answered {
            Ok(value) => answered_as(client.level(), &value)?,
            // The worker answers a record it does not hold, or no longer holds under that
            // instance, as an unknown subject, with one text for every such case.
            Err(error) if error.code == ErrorCode::StaleSession => {
                return Err(no_current_approval());
            }
            Err(error) => return Err(as_the_worker_gave_it(error)),
        };
        if record.resource_id != *resource_id || record.state.is_terminal() {
            return Err(no_current_approval());
        }
        previews.approvals.push(NamedApprovalPreview {
            resource_id: *resource_id,
            summary: what_it_asks(&record.decoding).map_err(PreviewFailure::Refused)?,
            created_at_ms: record.recorded_at,
        });
    }
    Ok(previews)
}

/// The resources of `named` the session's broker holds, by identity, as one whole snapshot of its
/// resources says, read to its end.
///
/// The snapshot says which instance holds each one, which is what its record is read under. It is
/// read to its last page, so the worker keeps no copy of it for this link, and a snapshot that
/// ended before its last page was read is read again from its first, within the exchange's bound:
/// a part of one snapshot says nothing of what the rest of it held.
async fn holding(
    client: &mut BoundLink,
    session_id: SessionId,
    named: &CanonicalSet<PendingResourceId>,
) -> std::result::Result<BTreeMap<PendingResourceId, PendingResource>, PreviewFailure> {
    'snapshot: loop {
        let mut held = BTreeMap::new();
        let mut from = None;
        loop {
            let answered = client
                .request(
                    Method::EventsSnapshot,
                    &EventsSnapshotParams {
                        session_id,
                        agent_resources_from: Nullable(from.take()),
                    },
                )
                .await
                .map_err(PreviewFailure::Link)?;
            let page: EventsSnapshotResult = match answered {
                Ok(value) => answered_as(client.level(), &value)?,
                Err(error) if error.code == ErrorCode::ResyncRequired => continue 'snapshot,
                Err(error) => return Err(as_the_worker_gave_it(error)),
            };
            let snapshot = page.agent_resources;
            held.extend(
                snapshot
                    .resources
                    .into_iter()
                    .filter(|resource| named.contains(&resource.resource_id))
                    .map(|resource| (resource.resource_id, resource)),
            );
            match snapshot.continue_after.0 {
                Some(after_resource_id) => {
                    from = Some(AgentResourceSnapshotContinuation {
                        snapshot_id: snapshot.snapshot_id,
                        after_resource_id,
                    });
                }
                None => return Ok(held),
            }
        }
    }
}

/// What the issuer is shown an approval asks: its decoder's summary, or where the decoder gave
/// none, the request as the upstream wrote it, whole, when that is text no longer than a summary
/// may be.
///
/// A connector's table can give an approval its decisions and no summary, as the Claude Code
/// channel's does, and then what a view shows is the request itself. A preview cut short would say
/// less than the recipient will read, and bytes that are not text say nothing to a person, so
/// neither is shown and the approval cannot be named.
///
/// # Errors
///
/// Returns [`ControllerError::InvalidArgument`] when the decoder gave no summary and the request is
/// not text of at most [`MAX_PROJECTION_SUMMARY_LEN`] bytes.
fn what_it_asks(decoding: &DecoderLedgerEntry) -> Result<String> {
    if !decoding.projection.summary.trim().is_empty() {
        return Ok(decoding.projection.summary.clone());
    }
    match std::str::from_utf8(decoding.source_bytes.as_slice()) {
        Ok(request) if request.len() <= MAX_PROJECTION_SUMMARY_LEN => Ok(request.to_owned()),
        _ => Err(ControllerError::InvalidArgument(format!(
            "this invitation names an approval whose decoder gave no summary and whose request is \
             not text of at most {MAX_PROJECTION_SUMMARY_LEN} bytes, so no preview can show its \
             issuer what it asks"
        ))),
    }
}

/// Reads back a result the action store kept in its canonical encoding.
pub(super) fn decoded(result: &[u8]) -> Result<ParamsValue> {
    kr_cbor::decode(result, &kr_cbor::Limits::DEFAULT)
        .map(ParamsValue::new)
        .map_err(|error| ControllerError::InvalidArgument(error.to_string()))
}

/// Answers a key declaration from its recorded outcome.
///
/// The record is keyed by the actor and the action, and the digest decides whether this is the
/// same request or a reused identifier.
pub(super) fn declaration_answer(
    mutation: &MutationRequest,
    digest: &kr_protocol::scalars::Digest256,
    recorded: net::devices::RecordedDeclaration,
) -> Result<ParamsValue> {
    if recorded.payload_digest != *digest {
        return Err(ControllerError::IdConflict {
            token: mutation.action_id.to_string(),
        });
    }
    match recorded.outcome {
        net::devices::KeyDeclaration::Completed { device_id, keys } => {
            encode(&kr_protocol::sharing::DeviceKeysCompleteResult { device_id, keys })
        }
        net::devices::KeyDeclaration::Refused { code, message } => Err(ControllerError::Refused {
            code,
            detail: message,
        }),
    }
}

/// The number of a session whose reservation is neither closed nor failed, and none for one that
/// is not open.
///
/// A session this host has no reservation for is not open: it is not one it can tell a device
/// about.
fn open_number(
    registry: &crate::registry::Registry,
    session_id: SessionId,
) -> Result<Option<kr_protocol::session::DisplayNumber>> {
    Ok(registry
        .reservation_for_session(session_id)?
        .filter(reservation_is_open)
        .map(|reservation| reservation.display_number))
}

/// The barrier of a kept answer as it reads now, given the barrier as it stands and the workers
/// of the answer whose session has since closed.
///
/// A worker that was pending takes the daemon's state, acknowledged revision and detail for it when
/// that is an answer, and keeps the names of both entries without reading as more complete than
/// the kept answer where the daemon's entry lacks one ([`with_the_names_of`]); a worker that
/// has ended takes an ending that keeps what the answer held of it. A worker that owed names takes
/// the daemon's entry when [`carries_what_was_given`]. Then every worker that is pending in the
/// barrier as it stands and not in the answer is added: an answer is cut when a host has more
/// workers than a frame carries, and it keeps the workers that have not held before any that has,
/// and a worker made since is pending until it acknowledges. A worker the kept answer shows as
/// holding is not taken for pending, so after a restart the repeat can hold where the barrier as
/// it stands does not yet.
///
/// `kept` is what the answer's entries read when it was made and `now_reads` what the entries of
/// the barrier as it stands read; [`daemon_is_the_authority`] decides from them, for both of those
/// two paths, whether the daemon's entry is the authority on the names its worker has not given.
fn barrier_read_again(
    given: &kr_protocol::action::RevocationBarrier,
    live: &kr_protocol::action::RevocationBarrier,
    closed: &std::collections::BTreeSet<SessionId>,
    kept: &crate::authority::KeptReads,
    now_reads: &std::collections::BTreeMap<SessionId, crate::authority::Reads>,
) -> kr_protocol::action::RevocationBarrier {
    let mut barrier = given.clone();
    for worker in &mut barrier.workers {
        let now = live
            .workers
            .iter()
            .find(|now| now.session_id == worker.session_id);
        let authority = daemon_is_the_authority(kept, now_reads, worker.session_id);
        if !worker.state.holds() {
            match now {
                Some(now) if now.state.holds() || now.acknowledged_revision.0.is_some() => {
                    *worker = with_the_names_of(now, worker, authority);
                }
                None if closed.contains(&worker.session_id) => {
                    *worker = crate::authority::ended_since(worker);
                }
                _ => {}
            }
            continue;
        }
        if worker.names_pending.get() > 0
            && let Some(now) = now
            && carries_what_was_given(now, worker, authority)
        {
            *worker = with_the_larger_totals(now, worker);
        }
    }
    for now in live.workers.iter().filter(|now| !now.state.holds()) {
        if barrier
            .workers
            .iter()
            .all(|worker| worker.session_id != now.session_id)
        {
            barrier.workers.push(now.clone());
        }
    }
    barrier.workers_total =
        kr_protocol::scalars::U64::new(given.workers_total.get().max(live.workers_total.get()));
    barrier
}

/// Whether the daemon's entry for a worker is the authority on the names that its worker has not
/// given, so that the repeat of a kept answer takes what it says of them. ONE rule, for the entry
/// of a worker that was pending in the answer and for the entry of one that held, in one run of the
/// daemon and after a restart.
///
/// It is, when the answer kept a record of what its entry read and the daemon's entry has one, and
/// the daemon's entry accounts for every report that the answer's entry accounted for and reads
/// every revision that it named ([`crate::authority::Reads::covered_by`]). Every name the answer's
/// numbers held then belongs to a report that the daemon's numbers hold, so a name the answer lacked
/// is one the daemon's entry lists or says it lacks, and what it says is missing is what is. Where
/// either record is missing, or the daemon's entry has not read a report the answer's entry
/// accounted for, it cannot be known which names the two entries lack have been given since, and
/// the strict rule holds.
fn daemon_is_the_authority(
    kept: &crate::authority::KeptReads,
    now_reads: &std::collections::BTreeMap<SessionId, crate::authority::Reads>,
    session_id: SessionId,
) -> bool {
    kept.of_worker(session_id)
        .zip(now_reads.get(&session_id))
        .is_some_and(|(kept, now)| kept.covered_by(now))
}

/// The daemon's entry for a worker with every name `given` held of it that the entry lacks, so that
/// no name of either is dropped and the state is the daemon's.
///
/// Every name `given` listed is listed, and each total is at least `given`'s. What the entry says
/// is missing depends on `authority` ([`daemon_is_the_authority`]):
///
/// - Where the daemon's entry is the authority, it is by its own counts and sentences, which say
///   what is so now: nothing is added to them and no sentence of `given`'s stays. A name `given`
///   listed that the entry has lost is listed again, and still counted as no longer held: the count
///   is over by such names and never under.
/// - Otherwise the daemon cannot know what the names the kept answer owed or had lost were. They are
///   counted together with the names the daemon's entry lacks, with no overflow, and a sentence says
///   that up to that many may not be named, because the two counts need not describe the same names
///   and nothing in either entry says which of one's missing names the other lists; no name is taken
///   off the figure. A sentence of `given`'s on revisions the worker had not said what its fence
///   named for, cannot say, or whose fences are not read stays too, unless the daemon's own entry
///   has the very same sentence ([`crate::authority::kept_sentences_beside`]).
///
/// The sentence that this daemon holds no names under the revision goes only when names of `given`
/// go into the entry.
fn with_the_names_of(
    now: &kr_protocol::action::WorkerBarrier,
    given: &kr_protocol::action::WorkerBarrier,
    authority: bool,
) -> kr_protocol::action::WorkerBarrier {
    if stands_in_for(now, given, authority) {
        return now.clone();
    }
    let mut merged = now.clone();
    let mut brought = false;
    for name in &given.rejected_actions {
        if !merged.rejected_actions.contains(name) {
            merged.rejected_actions.push(name.clone());
            brought = true;
        }
    }
    for name in &given.possibly_executed {
        if !merged
            .possibly_executed
            .iter()
            .any(|held| held.action_id == name.action_id && held.actor_id == name.actor_id)
        {
            merged.possibly_executed.push(name.clone());
            brought = true;
        }
    }
    merged.rejected_actions_total = kr_protocol::scalars::U64::new(
        now.rejected_actions_total
            .get()
            .max(given.rejected_actions_total.get())
            .max(merged.rejected_actions.len() as u64),
    );
    merged.possibly_executed_total = kr_protocol::scalars::U64::new(
        now.possibly_executed_total
            .get()
            .max(given.possibly_executed_total.get())
            .max(merged.possibly_executed.len() as u64),
    );
    if authority {
        merged.detail = crate::authority::detail_beside_the_names_of(now, given, brought, None);
        return merged;
    }
    // The names `given` still owed and the ones it had lost, beside the ones the daemon's entry
    // lacks: the sum, since nothing says that they are the same names. The names still to come
    // that the daemon's entry counts stay its own, for it asks for them.
    let owed = given
        .omitted_actions
        .get()
        .saturating_add(given.names_pending.get());
    merged.omitted_actions =
        kr_protocol::scalars::U64::new(now.omitted_actions.get().saturating_add(owed));
    merged.detail = crate::authority::detail_beside_the_names_of(now, given, brought, Some(owed));
    merged
}

/// Whether the daemon's entry for a worker has every name an answer gave of it.
fn keeps_the_names(
    now: &kr_protocol::action::WorkerBarrier,
    given: &kr_protocol::action::WorkerBarrier,
) -> bool {
    given
        .rejected_actions
        .iter()
        .all(|name| now.rejected_actions.contains(name))
        && given.possibly_executed.iter().all(|name| {
            now.possibly_executed
                .iter()
                .any(|held| held.action_id == name.action_id && held.actor_id == name.actor_id)
        })
}

/// Whether the daemon's entry for a worker has totals not below the ones an answer was given with.
fn totals_hold(
    now: &kr_protocol::action::WorkerBarrier,
    given: &kr_protocol::action::WorkerBarrier,
) -> bool {
    now.rejected_actions_total.get() >= given.rejected_actions_total.get()
        && now.possibly_executed_total.get() >= given.possibly_executed_total.get()
}

/// Whether the daemon's entry for a worker says at least as much as the one an answer was given
/// with, so that it stands for it as it is. It lists every name the answer listed, its totals are
/// not below the answer's, and:
///
/// - where it is the authority on what it lacks ([`daemon_is_the_authority`]), that is all;
/// - otherwise the answer owed nothing and had lost nothing, and no sentence of the answer on
///   revisions the worker has not said, cannot say or whose fences are not read would be lost. An
///   entry that lists every name of an empty list says nothing of what the answer owed.
fn stands_in_for(
    now: &kr_protocol::action::WorkerBarrier,
    given: &kr_protocol::action::WorkerBarrier,
    authority: bool,
) -> bool {
    if !keeps_the_names(now, given) || !totals_hold(now, given) {
        return false;
    }
    authority
        || (given.omitted_actions.get() == 0
            && given.names_pending.get() == 0
            && crate::authority::kept_sentences_beside(now, given).is_empty())
}

/// Whether the daemon's entry for a worker now can stand in for the one an answer was given with:
/// the barrier holds for it, the daemon's entry is the authority on what it lacks
/// ([`daemon_is_the_authority`]), fewer names are still to come or the worker has ended since and
/// none can be asked for, and every name the answer gave is in it.
///
/// A higher count of names lost for room does not keep the answer's count when the entry's totals
/// are not below the answer's: a name that two reports carry is charged once for each when one of
/// them goes, though the other lists it, so the count can be over by such names and never under.
/// Where the entry's totals are below the answer's, as they are when a frame cut left the answer's
/// totals above its list, the entry cannot show that the names the answer's totals counted are
/// listed or counted lost, so a higher count of lost names keeps the answer's count.
///
/// The totals alone do not say it. The result of a revision also reads the reports of the revisions
/// its announcement carried, and when one of those goes the names it gave go from the entry while
/// the entry's own totals go on rising as its pages arrive. The record of what the answer's entry
/// read says which reports its count was made of, so the count is replaced only by an entry that
/// reads every one of them. Where it does not, as where the entry has lost the revision's own
/// report, the answer keeps its count, as it does where a frame cut has emptied the answer's own
/// list.
fn carries_what_was_given(
    now: &kr_protocol::action::WorkerBarrier,
    given: &kr_protocol::action::WorkerBarrier,
    authority: bool,
) -> bool {
    let ended_since = now.state == kr_protocol::action::BarrierState::Ended
        && given.state != kr_protocol::action::BarrierState::Ended
        && now.names_pending.get() <= given.names_pending.get();
    now.state.holds()
        && authority
        && (now.names_pending.get() < given.names_pending.get() || ended_since)
        && keeps_the_names(now, given)
        && (totals_hold(now, given) || now.omitted_actions.get() <= given.omitted_actions.get())
}

/// The daemon's entry for a worker, with each total the larger of its own and the answer's.
fn with_the_larger_totals(
    now: &kr_protocol::action::WorkerBarrier,
    given: &kr_protocol::action::WorkerBarrier,
) -> kr_protocol::action::WorkerBarrier {
    let mut taken = now.clone();
    taken.rejected_actions_total = kr_protocol::scalars::U64::new(
        now.rejected_actions_total
            .get()
            .max(given.rejected_actions_total.get()),
    );
    taken.possibly_executed_total = kr_protocol::scalars::U64::new(
        now.possibly_executed_total
            .get()
            .max(given.possibly_executed_total.get()),
    );
    taken
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use kr_delivery::destination::{
        DeliveryRule, Destination, DestinationId, DestinationRecord, PreviewKeys, PushDestination,
    };
    use kr_protocol::envelope::{ActionTarget, MutationRequest, ParamsValue};
    use kr_protocol::error::ErrorCode;
    use kr_protocol::grant::{
        EnvironmentSelector, Grant, GrantExpiry, HistoryScope, SessionSelector,
    };
    use kr_protocol::ids::{
        ActionId, AuthorityRevision, ConnectionId, DeviceId, DeviceKeyRevision, GrantId,
        InstallationId, PushSenderRecordId,
    };
    use kr_protocol::pairing::{DeviceName, DevicePlatform};
    use kr_protocol::rights::ActionRight;
    use kr_protocol::scalars::{
        AuthorisationKey, CanonicalSet, EndpointKey, Nullable, TimestampMs, Uuid,
    };

    use crate::authority::AdmittedMutation;
    use crate::service::Controller;
    use crate::service::admission::AdmittedConnection;
    use crate::service::authority_changes::{barrier_read_again, carries_what_was_given};
    use crate::service::net::devices::DeviceRecord;
    use crate::service::net::tests::{daemon_on, manual_clocks};

    fn uuid(byte: u8) -> Uuid {
        Uuid::from_bytes([byte; 16])
    }

    /// The device the registrations here are for, its destination in the delivery journal and the
    /// clocks the daemon decides on.
    struct Host {
        controller: Arc<Controller>,
        continuous: kr_transport::clock::ManualClock,
        wall: Arc<std::sync::atomic::AtomicU64>,
        device_id: DeviceId,
        // Declared last: the directory is removed after every field above has let go of its files.
        _temp: kr_ipc::testing::TempHost,
    }

    impl Host {
        /// A daemon on clocks this test moves by hand, with one paired device whose grant ends as
        /// `expiry` says and whose first preview key is registered in both stores, or only in the
        /// device directory when `destination` is false.
        async fn start(expiry: GrantExpiry, destination: bool) -> Self {
            let temp = kr_ipc::testing::TempHost::create();
            let (continuous, wall, clocks) = manual_clocks();
            let controller = daemon_on(&temp, clocks).await;
            let device_id = DeviceId::new(uuid(10));
            let initial = kr_crypto::keys::NotificationPreviewKeyPair::generate().expect("a key");
            let record = DeviceRecord {
                device_id,
                endpoint_id: EndpointKey::from_bytes([1; 32]),
                device_key_revision: DeviceKeyRevision::new(1),
                authorisation: AuthorisationKey::from_bytes([2; 32]),
                stored_envelope: None,
                device_name: DeviceName::new("phone").expect("a name"),
                platform: DevicePlatform::Ios,
                grant: Grant {
                    grant_id: GrantId::new(uuid(100)),
                    parent_grant_id: Nullable::null(),
                    issuer_device_id: DeviceId::new(uuid(101)),
                    recipient_device_id: device_id,
                    authority_revision: AuthorityRevision::new(1),
                    environment_selector: EnvironmentSelector::Any,
                    session_selector: SessionSelector::Any,
                    actions: [ActionRight::SessionView].into_iter().collect(),
                    history: HistoryScope {
                        lower_bound_ms: Nullable::null(),
                        include_live_screen: false,
                        named_questions: CanonicalSet::new(),
                        named_approvals: CanonicalSet::new(),
                    },
                    expiry,
                    organisation: Nullable::null(),
                },
                paired_at_ms: TimestampMs::new(wall.load(Ordering::SeqCst)),
                revoked_at_ms: None,
                expired_at_ms: None,
                committed_invitation_id: None,
                notification_preview: Some(*initial.public()),
            };
            controller.devices().commit(&record).expect("a device");
            // The grant's anchor in this boot, as the device's connection took it.
            controller
                .lifetimes()
                .paired(&record)
                .expect("the grant is anchored");
            if destination {
                controller
                    .delivery()
                    .configure(&DestinationRecord {
                        id: DestinationId::new(device_id.to_string()).expect("an identifier"),
                        destination: Destination::Push(Box::new(PushDestination {
                            installation_id: InstallationId::new(uuid(20)),
                            sender_record_id: PushSenderRecordId::new(uuid(30)),
                            preview_keys: PreviewKeys::only(*initial.public(), 1),
                            previews_enabled: true,
                            mailbox_key: None,
                        })),
                        rule: Some(DeliveryRule {
                            name: "anything that wants a person".to_owned(),
                            grant_id: Some(record.grant.grant_id),
                        }),
                        enabled: true,
                        configured_at_ms: TimestampMs::new(wall.load(Ordering::SeqCst)),
                    })
                    .expect("a destination");
            }
            Self {
                _temp: temp,
                controller,
                continuous,
                wall,
                device_id,
            }
        }

        /// An admission that stands now and ends `lifetime` from now on the continuous clock, on a
        /// connection this daemon holds a registration for.
        fn admission(&self, lifetime: Duration) -> AdmittedMutation {
            let connection_id = ConnectionId::new(uuid(77));
            let revision = self.controller.policy().authority_revision();
            self.controller.admitted_write().insert(
                connection_id,
                AdmittedConnection::new(
                    kr_transport::listener::device_principal(&self.device_id),
                    revision,
                ),
            );
            AdmittedMutation {
                connection_id,
                admitted_revision: revision,
                deadline: self.controller.continuous_now().checked_add(lifetime),
            }
        }

        fn registration(
            &self,
            action: u8,
            key: kr_protocol::scalars::NotificationPreviewKey,
        ) -> MutationRequest {
            MutationRequest {
                action_id: ActionId::new(uuid(action)),
                request_id: kr_protocol::ids::RequestId::new(u64::from(action)),
                method: kr_protocol::method::Method::DevicePreviewKeyUpdate.into(),
                method_version: kr_protocol::method::MethodVersion::V1,
                grant_id: Nullable::null(),
                target: ActionTarget::environment(self.controller.paths().environment_id()),
                expected: ParamsValue::empty(),
                action_window_id: kr_protocol::ids::ActionWindowId::new("window-1")
                    .expect("a window"),
                requested_ttl_ms: kr_protocol::scalars::DurationMs::new(30_000),
                params: ParamsValue::from_typed(
                    &kr_protocol::sharing::DevicePreviewKeyUpdateParams {
                        device_id: self.device_id,
                        notification_preview: key,
                        revision: DeviceKeyRevision::new(2),
                    },
                )
                .expect("params"),
            }
        }

        /// The revision each store holds for the device: the directory's, and the journal's when it
        /// holds a destination for it.
        fn revisions(&self) -> (u64, Option<u64>) {
            let directory = self
                .controller
                .devices()
                .record_for_device(self.device_id)
                .expect("a read")
                .expect("the device")
                .device_key_revision
                .get();
            let journal = self
                .controller
                .delivery()
                .with(|producer| {
                    Ok(producer
                        .journal()
                        .destination(
                            &DestinationId::new(self.device_id.to_string()).expect("an identifier"),
                        )
                        .expect("a read")
                        .and_then(|destination| {
                            destination.as_push().map(|push| push.preview_keys.revision)
                        }))
                })
                .expect("a read");
            (directory, journal)
        }
    }

    /// Runs one key registration to the point it is stopped at, with `moves` done to the clocks
    /// while it waits there, and returns what it ended as.
    async fn registered_while(
        host: &Host,
        pause: fn(
            &crate::push::DeliveryModule,
        ) -> (
            std::sync::mpsc::Receiver<()>,
            std::sync::mpsc::SyncSender<()>,
        ),
        lifetime: Duration,
        moves: impl FnOnce(&Host),
    ) -> crate::error::Result<ParamsValue> {
        let rotated = kr_crypto::keys::NotificationPreviewKeyPair::generate().expect("a key");
        let admission = host.admission(lifetime);
        let mutation = host.registration(0x71, *rotated.public());
        let (arrived, go) = pause(host.controller.delivery());
        let controller = Arc::clone(&host.controller);
        let actor = kr_transport::listener::device_principal(&host.device_id);
        let effect = tokio::spawn(async move {
            controller
                .preview_key_update_action(&actor, &mutation, admission)
                .await
                .into_answer_for_test()
        });
        tokio::task::spawn_blocking(move || arrived.recv_timeout(Duration::from_secs(30)))
            .await
            .expect("the wait ends")
            .expect("the effect reached the point it is held at");
        moves(host);
        go.send(()).expect("the effect is waiting");
        effect.await.expect("the effect ends")
    }

    fn before(
        delivery: &crate::push::DeliveryModule,
    ) -> (
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::SyncSender<()>,
    ) {
        delivery.pause_before_key_write()
    }

    fn after(
        delivery: &crate::push::DeliveryModule,
    ) -> (
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::SyncSender<()>,
    ) {
        delivery.pause_after_key_write()
    }

    /// KR-REQ-16.11: a key registration is checked against the admission it carries where it
    /// is written, after it has waited. Its deadline passes on the continuous clock while it is
    /// held before its writes, and both stores are left as they were with the refusal an expired
    /// admission gets; the control, with the deadline still ahead, registers in both.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_key_registration_whose_deadline_passes_while_it_waits_is_refused_at_its_write() {
        for lapses in [false, true] {
            let host = Host::start(GrantExpiry::Never, true).await;
            let outcome = registered_while(&host, before, Duration::from_secs(10), |host| {
                if lapses {
                    host.continuous.advance(Duration::from_secs(11));
                }
            })
            .await;
            if lapses {
                let error = outcome.expect_err("an expired admission writes nothing");
                assert!(
                    matches!(error, crate::error::ControllerError::WindowExpired { .. }),
                    "{error}"
                );
                assert_eq!(host.revisions(), (1, Some(1)), "neither store moved");
            } else {
                outcome.expect("the control registers");
                assert_eq!(host.revisions(), (2, Some(2)));
            }
        }
    }

    /// The device's own grant is decided on both clocks at the write: UTC passes the grant's expiry
    /// while the continuous clock and the admission's deadline are still ahead, and the
    /// registration is refused with both stores as they were. The control: UTC short of the expiry
    /// registers.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_key_registration_whose_devices_grant_ends_in_utc_while_it_waits_is_refused() {
        for lapses in [false, true] {
            let now = kr_ipc::now_ms().get();
            let host = Host::start(
                GrantExpiry::At {
                    expires_at_ms: TimestampMs::new(now + 3_600_000),
                },
                true,
            )
            .await;
            let outcome = registered_while(&host, before, Duration::from_secs(600), |host| {
                if lapses {
                    host.wall
                        .store(now + 3_600_001, std::sync::atomic::Ordering::SeqCst);
                }
            })
            .await;
            if lapses {
                let error = outcome.expect_err("a grant that has run out writes nothing");
                let crate::error::ControllerError::PermissionDenied { detail } = &error else {
                    panic!("a grant that has run out is refused: {error}");
                };
                assert!(detail.contains("invite"), "{detail}");
                assert_eq!(host.revisions(), (1, Some(1)));
            } else {
                outcome.expect("the control registers");
                assert_eq!(host.revisions(), (2, Some(2)));
            }
        }
    }

    /// A registration the journal has taken is finished in the directory whatever has happened to
    /// the admission since: it is not answered as refused when it took effect. The deadline passes
    /// between the two writes and both stores end holding the registration.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_key_registration_the_journal_took_is_completed_after_its_deadline_passes() {
        let host = Host::start(GrantExpiry::Never, true).await;
        registered_while(&host, after, Duration::from_secs(10), |host| {
            host.continuous.advance(Duration::from_secs(11));
        })
        .await
        .expect("a registration the journal took is finished");
        assert_eq!(host.revisions(), (2, Some(2)));
    }

    /// With no destination in the journal the directory's own write is the only one, and it asks
    /// the admission inside its transaction: an expired deadline writes nothing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_key_registration_with_no_destination_asks_its_admission_in_the_directorys_write() {
        let host = Host::start(GrantExpiry::Never, false).await;
        let rotated = kr_crypto::keys::NotificationPreviewKeyPair::generate().expect("a key");
        let admission = host.admission(Duration::from_secs(10));
        host.continuous.advance(Duration::from_secs(11));
        let actor = kr_transport::listener::device_principal(&host.device_id);
        let error = host
            .controller
            .preview_key_update_action(
                &actor,
                &host.registration(0x72, *rotated.public()),
                admission,
            )
            .await
            .into_answer_for_test()
            .expect_err("an expired admission writes nothing");
        assert!(
            matches!(error, crate::error::ControllerError::WindowExpired { .. }),
            "{error}"
        );
        assert_eq!(host.revisions(), (1, None));
        // The control, on a fresh admission.
        let admission = host.admission(Duration::from_secs(10));
        host.controller
            .preview_key_update_action(
                &actor,
                &host.registration(0x73, *rotated.public()),
                admission,
            )
            .await
            .into_answer_for_test()
            .expect("a standing admission registers");
        assert_eq!(host.revisions(), (2, None));
    }

    /// KR-REQ-09.09: a key registration that was already recorded is given back to a repeat only
    /// while this host owes no fence. The control: the same repeat, with nothing owed, is given
    /// the receipt, and is again once the fence is gone.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_recorded_key_registration_is_not_given_back_while_a_fence_is_owed() {
        let host = Host::start(GrantExpiry::Never, false).await;
        let rotated = kr_crypto::keys::NotificationPreviewKeyPair::generate().expect("a key");
        let actor = kr_transport::listener::device_principal(&host.device_id);
        let registration = host.registration(0x74, *rotated.public());
        host.controller
            .preview_key_update_action(
                &actor,
                &registration,
                host.admission(Duration::from_secs(10)),
            )
            .await
            .into_answer_for_test()
            .expect("the registration is made");
        host.controller.hold_fence(true);
        let refused = host
            .controller
            .preview_key_update_action(
                &actor,
                &registration,
                host.admission(Duration::from_secs(10)),
            )
            .await
            .into_answer_for_test()
            .expect_err("a recorded answer is not given back while a fence is owed");
        assert_eq!(refused.code(), ErrorCode::PermissionDenied, "{refused}");
        assert!(refused.to_string().contains("fence"), "{refused}");
        host.controller.hold_fence(false);
        let again = host
            .controller
            .preview_key_update_action(
                &actor,
                &registration,
                host.admission(Duration::from_secs(10)),
            )
            .await;
        assert!(again.is_copied(), "the receipt is a copy of the record");
        again
            .into_answer_for_test()
            .expect("the receipt is given back once nothing is owed");
        assert_eq!(
            host.revisions(),
            (2, None),
            "and the registration was made once"
        );
    }

    /// KR-REQ-26.16, the part about a change affecting authority fencing dispatch before it is
    /// acknowledged: a repeat of a recorded key registration, stopped where its receipt has been
    /// read, is not given the receipt once the revocation of its device has been acknowledged.
    /// The control: the same repeat, let go with no revocation, is given the receipt, and the
    /// registration was made once.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_key_registrations_repeat_is_not_answered_once_its_devices_revocation_is_acknowledged()
     {
        let host = Host::start(GrantExpiry::Never, false).await;
        let rotated = kr_crypto::keys::NotificationPreviewKeyPair::generate().expect("a key");
        let actor = kr_transport::listener::device_principal(&host.device_id);
        let registration = host.registration(0x75, *rotated.public());
        host.controller
            .preview_key_update_action(
                &actor,
                &registration,
                host.admission(Duration::from_secs(10)),
            )
            .await
            .into_answer_for_test()
            .expect("the registration is made");

        // A repeat stopped where its receipt has been read, let go as it is.
        let repeat = |admission: AdmittedMutation| {
            let controller = Arc::clone(&host.controller);
            let actor = actor.clone();
            let registration = registration.clone();
            tokio::spawn(async move {
                controller
                    .preview_key_update_action(&actor, &registration, admission)
                    .await
            })
        };
        let (arrived, release) = host.controller.pause_retained_lookup();
        let waiting = repeat(host.admission(Duration::from_secs(10)));
        tokio::time::timeout(Duration::from_secs(30), arrived)
            .await
            .expect("the repeat reaches the place it is stopped at")
            .expect("the pause is armed");
        release.send(()).expect("the repeat goes on");
        let given = waiting.await.expect("the repeat finishes");
        assert!(given.is_copied(), "the receipt is a copy of the record");
        given
            .into_answer_for_test()
            .expect("with nothing changed the receipt is given back");

        // The same repeat, with the revocation of its device acknowledged while it is stopped.
        let (arrived, release) = host.controller.pause_retained_lookup();
        let waiting = repeat(host.admission(Duration::from_secs(10)));
        tokio::time::timeout(Duration::from_secs(30), arrived)
            .await
            .expect("the repeat reaches the place it is stopped at")
            .expect("the pause is armed");
        let acknowledged = host
            .controller
            .revoke_device_authority(host.device_id, None, None)
            .await
            .expect("the revocation is acknowledged");
        assert!(
            acknowledged
                .barrier
                .workers
                .iter()
                .all(|worker| worker.state != kr_protocol::action::BarrierState::Pending),
            "no barrier is pending when the revocation is acknowledged"
        );
        assert!(
            host.controller
                .admitted_revision(ConnectionId::new(uuid(77)))
                .is_err(),
            "the device's registration is withdrawn by the time the revocation is acknowledged"
        );
        release.send(()).expect("the repeat goes on");
        let refused = waiting.await.expect("the repeat finishes");
        assert!(
            refused.origin() == crate::given::Origin::Withheld,
            "the repeat found the first submission's record and did not register again, and the \
             refusal is a copy the service withheld"
        );
        let withheld = refused
            .into_answer_for_test()
            .expect_err("a revoked device is not given the receipt");
        assert_eq!(withheld.code(), ErrorCode::PermissionDenied, "{withheld}");
        assert_eq!(
            host.revisions().0,
            2,
            "the registration was made once, by the first submission"
        );
    }

    /// KR-REQ-09.13: the daemon's entry for a worker replaces the one an answer was given with only
    /// when it carries every name that answer gave. An entry whose totals are as high but from
    /// which a carried report's names have gone, as the report of an earlier revision does when
    /// the daemon lets it go, is not the same answer with more of it.
    #[test]
    fn a_live_entry_stands_in_for_the_given_one_only_when_it_carries_its_names() {
        use kr_protocol::action::{BarrierState, FencedAction, WorkerBarrier};
        use kr_protocol::ids::{ActorId, SessionId};
        use kr_protocol::scalars::U64;

        let phone = ActorId::new("device:phone").expect("an actor");
        let named = |byte: u8| FencedAction {
            actor_id: phone.clone(),
            action_id: ActionId::new(uuid(byte)),
        };
        let entry = |names: &[u8], total: u64, pending: u64, omitted: u64| WorkerBarrier {
            session_id: SessionId::new(uuid(1)),
            state: BarrierState::Acknowledged,
            acknowledged_revision: Nullable::some(AuthorityRevision::new(5)),
            rejected_actions: names.iter().map(|byte| named(*byte)).collect(),
            rejected_actions_total: U64::new(total),
            possibly_executed: Vec::new(),
            possibly_executed_total: U64::new(0),
            omitted_actions: U64::new(omitted),
            names_pending: U64::new(pending),
            detail: String::new(),
        };
        // The answer named three actions, two of its own report and one of an earlier revision's,
        // and left four to come.
        let given = entry(&[10, 11, 12], 3, 4, 0);

        assert!(
            carries_what_was_given(&entry(&[10, 11, 12, 13, 14, 15, 16], 7, 0, 0), &given, true),
            "everything it gave, and the rest"
        );
        assert!(
            !carries_what_was_given(&entry(&[10, 11, 13, 14, 15, 16, 17], 7, 0, 0), &given, true),
            "the totals are higher and one name it gave is gone"
        );
        assert!(
            carries_what_was_given(&entry(&[10, 11, 12, 13], 4, 0, 1), &given, true),
            "every name it gave is listed and the totals hold: a name that a duplicate charge \
             counts as lost is not a reason to keep the count of names still to come"
        );
        assert!(
            !carries_what_was_given(&entry(&[10, 11, 12], 3, 4, 0), &given, true),
            "no fewer names to come"
        );
        assert!(
            !carries_what_was_given(&entry(&[10, 11, 12, 13], 4, 0, 1), &given, false),
            "the daemon is not the authority on what it lacks"
        );
    }

    /// KR-REQ-09.13: where the totals of the daemon's entry are below the answer's, as they are
    /// when a frame cut left the answer's totals above its list, a higher count of names lost for
    /// room keeps the answer's count of names still to come: the entry cannot show that the names
    /// the answer's totals counted are listed or counted lost. With no more lost it replaces it.
    #[test]
    fn a_higher_count_of_lost_names_keeps_the_count_where_the_totals_are_below_the_answers() {
        use kr_protocol::action::{BarrierState, WorkerBarrier};
        use kr_protocol::scalars::U64;

        let entry = |total: u64, pending: u64, omitted: u64| {
            let mut entry = worker_entry(1, BarrierState::Acknowledged, &[], pending);
            entry.rejected_actions_total = U64::new(total);
            entry.omitted_actions = U64::new(omitted);
            entry
        };
        // The frame cut the answer's list to nothing: forty names counted, three still to come.
        let given: WorkerBarrier = entry(40, 3, 0);

        assert!(
            carries_what_was_given(&entry(2, 0, 0), &given, true),
            "no more lost than the answer said: the entry stands"
        );
        assert!(
            !carries_what_was_given(&entry(2, 0, 1), &given, true),
            "totals below the answer's and one more name lost: the answer's count stays"
        );
        assert!(
            carries_what_was_given(&entry(43, 0, 1), &given, true),
            "totals at or above the answer's: a higher count of lost names does not keep it"
        );
    }

    /// KR-REQ-09.13, KR-REQ-10.45: a name that two reports carry is charged as lost once for each
    /// when one of the reports goes for room, though the other lists it, so a count of names lost
    /// for room can be higher than the answer's with every name listed and none still to come. The
    /// kept answer's entry for revision 5, which carries revision 4, lists the one action that
    /// both reports name and has two names of its own report still to come; they arrive, and the
    /// report of revision 4 goes. The repeat reads no name still to come.
    #[test]
    fn a_duplicate_charge_for_a_name_does_not_keep_the_count_of_names_still_to_come() {
        use std::collections::BTreeMap;

        use kr_protocol::action::{FenceEvidence, FencedAction};
        use kr_protocol::ids::{ControllerGeneration, SessionId};
        use kr_protocol::scalars::U64;

        let revision = AuthorityRevision::new;
        let named = |byte: u8| FencedAction {
            actor_id: kr_protocol::ids::ActorId::new("device:phone").expect("an actor"),
            action_id: ActionId::new(uuid(byte)),
        };
        let page = |names: &[u8], remaining: u64| {
            Some(FenceEvidence {
                rejected_actions: names.iter().map(|byte| named(*byte)).collect(),
                possibly_executed: Vec::new(),
                remaining: U64::new(remaining),
                omitted: U64::new(0),
            })
        };
        let barrier = crate::authority::AuthorityBarrier::new(
            ControllerGeneration::new(7),
            AuthorityRevision::new(3),
        );
        let session = SessionId::new(uuid(1));
        let binding = barrier.bind(session);
        barrier.announced(session, revision(0), &[revision(4), revision(5)]);
        // Revisions 4 and 5 both name the action 10; revision 5's report owes two more.
        assert!(barrier.acknowledge(session, binding, revision(4), page(&[10], 0)));
        assert!(barrier.acknowledge_announced(session, binding, revision(5), page(&[10], 2)));
        let report = || {
            barrier
                .begin_round()
                .report_with_reads(revision(5), [session], &BTreeMap::new())
        };
        let (kept, kept_reads) = report();
        let kept_worker = &kept.workers[0];
        assert!(kept_worker.state.holds(), "{kept_worker:?}");
        assert_eq!(kept_worker.rejected_actions.len(), 1, "{kept_worker:?}");
        assert_eq!(kept_worker.names_pending.get(), 2, "{kept_worker:?}");
        assert_eq!(kept_worker.omitted_actions.get(), 0, "{kept_worker:?}");

        // The two names arrive, and seven later reports make the barrier let go of revision 4's.
        assert!(barrier.acknowledge(session, binding, revision(5), page(&[11, 12], 0)));
        for number in 6..=12 {
            assert!(barrier.acknowledge(session, binding, revision(number), page(&[], 0)));
        }
        let (live, live_reads) = report();
        let live_worker = &live.workers[0];
        assert_eq!(live_worker.rejected_actions.len(), 3, "{live_worker:?}");
        assert_eq!(live_worker.names_pending.get(), 0, "{live_worker:?}");
        assert_eq!(
            live_worker.omitted_actions.get(),
            1,
            "the name revision 4's report held is charged though revision 5's report lists it: \
             {live_worker:?}"
        );

        let read = barrier_read_again(
            &kept,
            &live,
            &std::collections::BTreeSet::new(),
            &crate::authority::KeptReads::of(&kept, &kept_reads),
            &live_reads,
        );
        let worker = &read.workers[0];
        assert_eq!(
            worker.names_pending.get(),
            0,
            "every name is listed and none is still to come: {worker:?}"
        );
        assert_eq!(worker.rejected_actions.len(), 3, "{worker:?}");
    }

    /// A worker's entry as a repeat's merge reads one.
    fn worker_entry(
        session: u8,
        state: kr_protocol::action::BarrierState,
        names: &[u8],
        pending: u64,
    ) -> kr_protocol::action::WorkerBarrier {
        use kr_protocol::action::{FencedAction, WorkerBarrier};
        use kr_protocol::ids::{ActorId, SessionId};
        use kr_protocol::scalars::U64;

        let phone = ActorId::new("device:phone").expect("an actor");
        WorkerBarrier {
            session_id: SessionId::new(uuid(session)),
            state,
            acknowledged_revision: Nullable::null(),
            rejected_actions: names
                .iter()
                .map(|byte| FencedAction {
                    actor_id: phone.clone(),
                    action_id: ActionId::new(uuid(*byte)),
                })
                .collect(),
            rejected_actions_total: U64::new(names.len() as u64),
            possibly_executed: Vec::new(),
            possibly_executed_total: U64::new(0),
            omitted_actions: U64::new(0),
            names_pending: U64::new(pending),
            detail: String::new(),
        }
    }

    /// KR-REQ-09.12, KR-REQ-10.45: a repeat never reads a barrier as holding while a worker that
    /// the kept answer left out is still pending.
    ///
    /// An answer is cut when a host has more workers than a frame carries, and it keeps the workers
    /// that have not held before any that has. The workers it lists can all have acknowledged by
    /// the time of the repeat while one it left out has not; the barrier as it stands names that
    /// one, and the repeated answer, cut again, says so.
    #[test]
    fn a_repeat_reads_a_worker_the_kept_answer_left_out_as_pending_still() {
        use kr_protocol::action::{BarrierState, RevocationBarrier};
        use kr_protocol::scalars::U64;

        let revision = AuthorityRevision::new(5);
        let mut given = RevocationBarrier::new(
            revision,
            vec![worker_entry(1, BarrierState::Pending, &[], 0)],
        );
        given.workers_total = U64::new(2);
        let live = RevocationBarrier::new(
            revision,
            vec![
                worker_entry(1, BarrierState::Acknowledged, &[], 0),
                worker_entry(2, BarrierState::Pending, &[], 0),
            ],
        );

        let read = read_again_strictly(&given, &live, &std::collections::BTreeSet::new());
        assert!(
            !read.holds(),
            "the worker the kept answer left out is still pending: {read:?}"
        );
        assert_eq!(
            read.pending(),
            vec![kr_protocol::ids::SessionId::new(uuid(2))],
            "the pending set holds the worker that was left out, and that worker alone"
        );
        assert_eq!(read.workers_total.get(), 2, "{read:?}");
        let cut =
            kr_protocol::sharing::RevocationResult::bounded(revision, std::iter::empty(), read);
        assert!(
            !cut.barrier.holds(),
            "the answer cut again does not hold either: {:?}",
            cut.barrier
        );
        assert_eq!(cut.barrier.workers_total.get(), 2);
    }

    /// KR-REQ-09.13: the entry that replaces a pending one takes the daemon's state for the worker
    /// and keeps every name the kept answer gave it.
    ///
    /// A pending entry can carry names from the earlier notices of its announcement. When the
    /// daemon's own entry has lost some of them, as it does once a later revision's report has gone,
    /// the worker has still acknowledged: the repeat takes its state, acknowledged revision and
    /// detail, and keeps the names of both entries.
    #[test]
    fn a_pending_entry_is_replaced_by_the_live_one_with_every_name_the_kept_answer_gave() {
        use kr_protocol::action::{BarrierState, RevocationBarrier};

        let revision = AuthorityRevision::new(5);
        let given = RevocationBarrier::new(
            revision,
            vec![worker_entry(1, BarrierState::Pending, &[10, 11], 0)],
        );
        let lost_one = RevocationBarrier::new(
            revision,
            vec![worker_entry(1, BarrierState::Acknowledged, &[10, 12], 0)],
        );
        let kept_all = RevocationBarrier::new(
            revision,
            vec![worker_entry(
                1,
                BarrierState::Acknowledged,
                &[10, 11, 12],
                0,
            )],
        );
        let nobody = std::collections::BTreeSet::new();

        let read = read_again(
            &given,
            &lost_one,
            &nobody,
            Some(&reads(&[], &[5])),
            Some(&reads(&[5], &[])),
        );
        assert_eq!(
            read.workers[0].state,
            BarrierState::Acknowledged,
            "the worker acknowledged: {read:?}"
        );
        let mut names: Vec<_> = read.workers[0]
            .rejected_actions
            .iter()
            .map(|name| name.action_id)
            .collect();
        names.sort();
        let mut every: Vec<_> = [10, 11, 12]
            .iter()
            .map(|byte| ActionId::new(uuid(*byte)))
            .collect();
        every.sort();
        assert_eq!(names, every, "no name of either entry is dropped: {read:?}");
        assert_eq!(read.workers[0].rejected_actions_total.get(), 3);
        assert!(read.holds(), "{read:?}");
        let read = read_again(
            &given,
            &kept_all,
            &nobody,
            Some(&reads(&[], &[5])),
            Some(&reads(&[5], &[])),
        );
        assert_eq!(
            read.workers[0], kept_all.workers[0],
            "an entry that carries every name it gave is taken as it is"
        );
    }

    /// KR-REQ-09.13: after a restart the daemon holds no report of an earlier notice of the
    /// announcement, and a repeat still reads the worker that acknowledged as holding, with the
    /// names the kept answer carried.
    ///
    /// The worker answered an earlier notice, whose names the kept answer carries, and failed the
    /// last. The new daemon's entry for it has no such names, and a repeat that kept the pending
    /// entry for that reason would read it pending for as long as the daemon runs.
    #[test]
    fn after_a_restart_a_repeat_reads_an_acknowledging_worker_as_holding_with_the_names_it_gave() {
        use kr_protocol::action::{BarrierState, RevocationBarrier};

        let revision = AuthorityRevision::new(5);
        let given = RevocationBarrier::new(
            revision,
            vec![worker_entry(1, BarrierState::Pending, &[10], 0)],
        );
        let live = RevocationBarrier::new(
            revision,
            vec![worker_entry(1, BarrierState::Acknowledged, &[], 0)],
        );

        let read = read_again_strictly(&given, &live, &std::collections::BTreeSet::new());
        assert!(read.holds(), "{read:?}");
        assert_eq!(
            read.workers[0].rejected_actions,
            given.workers[0].rejected_actions
        );
        let pending_live = RevocationBarrier::new(
            revision,
            vec![worker_entry(1, BarrierState::Pending, &[], 0)],
        );
        let read = read_again_strictly(&given, &pending_live, &std::collections::BTreeSet::new());
        assert!(
            !read.holds(),
            "a worker that has not acknowledged is never read as holding: {read:?}"
        );
    }

    /// KR-REQ-09.12, KR-REQ-10.45: a pending entry the barrier as it stands has nothing for is
    /// resolved by the worker's closure, and keeps what the kept answer held of it.
    ///
    /// The barrier lets go of a worker that ended and names nothing, so a worker that was pending
    /// and has closed since is not in it. Without a closure the entry stays pending.
    #[test]
    fn a_pending_entry_with_no_live_entry_is_resolved_by_the_closure_and_keeps_its_names() {
        use kr_protocol::action::{BarrierState, RevocationBarrier};

        let revision = AuthorityRevision::new(5);
        let given = RevocationBarrier::new(
            revision,
            vec![worker_entry(1, BarrierState::Pending, &[10], 0)],
        );
        let live = RevocationBarrier::new(revision, Vec::new());
        let closed: std::collections::BTreeSet<_> = [given.workers[0].session_id].into();

        let read = read_again_strictly(&given, &live, &closed);
        assert_eq!(read.workers[0].state, BarrierState::Ended, "{read:?}");
        assert_eq!(
            read.workers[0].rejected_actions, given.workers[0].rejected_actions,
            "the names the kept answer held are kept"
        );
        assert!(read.holds(), "{read:?}");

        let read = read_again_strictly(&given, &live, &std::collections::BTreeSet::new());
        assert_eq!(
            read.workers[0].state,
            BarrierState::Pending,
            "a worker that has not closed stays pending: {read:?}"
        );
    }

    /// KR-REQ-09.12, KR-REQ-10.45: a repeat whose barrier lacks a name the kept answer held reads as
    /// no more complete than that answer did.
    ///
    /// A fence names 300 actions. The first answer lists 200 of the first page of 256 that reached
    /// the daemon, says that 44 are still to come, and shows the worker pending because it refused
    /// the last notice. The daemon restarts and the worker acknowledges the revision in force: the
    /// new daemon holds no name of this revocation. A repeat that took its counts and its detail
    /// from that entry alone would show the worker acknowledged, with nothing to come and nothing
    /// left out, though 44 names never reached any answer and the answer's own total was higher.
    #[test]
    fn a_repeat_whose_barrier_lacks_a_name_reads_as_incomplete_as_the_kept_answer_did() {
        use kr_protocol::action::{BarrierState, RevocationBarrier};
        use kr_protocol::scalars::U64;

        let revision = AuthorityRevision::new(5);
        let page: Vec<u8> = (0..=u8::MAX).collect();
        assert_eq!(page.len(), kr_protocol::action::MAX_NAMED_FENCED_ACTIONS);
        let mut first = worker_entry(1, BarrierState::Pending, &page[..200], 44);
        first.rejected_actions_total = U64::new(256);
        first.detail = "this worker has not acknowledged revision 5 and has not been confirmed \
                        ended, so the revocation is not complete for it; this worker has not said \
                        what its fence named for 2 of the revisions announced to it with revision \
                        5 or before it, and the next announcement asks"
            .to_owned();
        let given = RevocationBarrier::new(revision, vec![first]);
        let mut restarted = worker_entry(1, BarrierState::Acknowledged, &[], 0);
        restarted.acknowledged_revision = Nullable::some(AuthorityRevision::new(7));
        restarted.detail = "this worker's barrier holds because it installed a later revision, \
                            which fences everything revision 5 would have; this daemon holds no \
                            names under revision 5 itself"
            .to_owned();
        let live = RevocationBarrier::new(revision, vec![restarted]);

        let read = read_again_strictly(&given, &live, &std::collections::BTreeSet::new());
        let worker = &read.workers[0];
        assert!(read.holds(), "the worker acknowledged: {read:?}");
        assert_eq!(
            worker.rejected_actions, given.workers[0].rejected_actions,
            "no name of the kept answer is dropped"
        );
        assert!(
            worker.rejected_actions_total.get() >= 256,
            "the kept answer's total is a minimum: {worker:?}"
        );
        assert!(
            worker.omitted_actions.get() >= 44,
            "the names still to come in the kept answer count as left out: {worker:?}"
        );
        assert!(
            worker.detail.contains("44"),
            "the entry says how many names are left out: {worker:?}"
        );
        assert!(
            worker
                .detail
                .contains("has not said what its fence named for 2 of the revisions"),
            "what the kept answer said of the revisions the worker has not said is kept: {worker:?}"
        );
        assert!(
            !worker.detail.contains("holds no names under revision"),
            "the daemon does hold names here, the kept answer's: {worker:?}"
        );
    }

    /// KR-REQ-09.12: a worker that installed the revision and reported nothing about what its fence
    /// did is still pending in a repeat, because the answer to the question the barrier asks is
    /// half given, and its entry keeps the names the kept answer held.
    #[test]
    fn a_worker_that_installed_the_revision_and_reported_nothing_stays_pending_in_a_repeat() {
        use kr_protocol::action::{BarrierState, RevocationBarrier};

        let revision = AuthorityRevision::new(5);
        let given = RevocationBarrier::new(
            revision,
            vec![worker_entry(1, BarrierState::Pending, &[10], 0)],
        );
        let mut installed = worker_entry(1, BarrierState::Pending, &[], 0);
        installed.acknowledged_revision = Nullable::some(revision);
        let live = RevocationBarrier::new(revision, vec![installed]);

        let read = read_again_strictly(&given, &live, &std::collections::BTreeSet::new());
        assert!(
            !read.holds(),
            "a worker that did not report its fence is never read as holding: {read:?}"
        );
        assert_eq!(read.workers[0].state, BarrierState::Pending, "{read:?}");
        assert_eq!(
            read.workers[0].rejected_actions, given.workers[0].rejected_actions,
            "the names the kept answer held are kept"
        );
        assert_eq!(read.pending(), vec![given.workers[0].session_id]);
    }

    /// KR-REQ-09.12, KR-REQ-10.45: the actions that had already won the dispatch race are names
    /// too, and a repeat keeps those that only the kept answer holds beside those that only the
    /// daemon's entry holds.
    #[test]
    fn a_repeat_keeps_a_possibly_executed_name_that_only_the_kept_answer_holds() {
        use kr_protocol::action::{BarrierState, PossiblyExecutedAction, RevocationBarrier};
        use kr_protocol::ids::ActorId;
        use kr_protocol::method::Method;
        use kr_protocol::receipt::ReceiptState;
        use kr_protocol::scalars::U64;

        let executed = |byte: u8| PossiblyExecutedAction {
            action_id: ActionId::new(uuid(byte)),
            actor_id: ActorId::new("device:phone").expect("an actor"),
            method: Method::AgentApprovalRespond.into(),
            state: ReceiptState::Unknown,
        };
        let revision = AuthorityRevision::new(5);
        let mut first = worker_entry(1, BarrierState::Pending, &[], 0);
        first.possibly_executed = vec![executed(10)];
        first.possibly_executed_total = U64::new(1);
        let given = RevocationBarrier::new(revision, vec![first]);
        let mut now = worker_entry(1, BarrierState::Acknowledged, &[], 0);
        now.acknowledged_revision = Nullable::some(revision);
        now.possibly_executed = vec![executed(11)];
        now.possibly_executed_total = U64::new(1);
        let live = RevocationBarrier::new(revision, vec![now]);

        let read = read_again_strictly(&given, &live, &std::collections::BTreeSet::new());
        let worker = &read.workers[0];
        assert!(read.holds(), "{read:?}");
        assert!(
            worker.possibly_executed.contains(&executed(10)),
            "the name only the kept answer holds is kept: {worker:?}"
        );
        assert!(
            worker.possibly_executed.contains(&executed(11)),
            "the name only the daemon's entry holds is kept: {worker:?}"
        );
        assert_eq!(worker.possibly_executed_total.get(), 2, "{worker:?}");
    }

    /// KR-REQ-09.12: a worker whose session closed since the kept answer is ended in a repeat, and
    /// the entry keeps what the kept answer said of the revisions the worker had not said what its
    /// fence named for, as a worker that can no longer be asked.
    #[test]
    fn a_closure_keeps_what_the_kept_answer_said_the_worker_had_not_said() {
        use kr_protocol::action::{BarrierState, RevocationBarrier};

        let revision = AuthorityRevision::new(5);
        let mut first = worker_entry(1, BarrierState::Pending, &[10], 0);
        first.detail = "this worker has not acknowledged revision 5 and has not been confirmed \
                        ended, so the revocation is not complete for it; this worker has not said \
                        what its fence named for 2 of the revisions announced to it with revision \
                        5 or before it, and the next announcement asks; this worker cannot say \
                        what its fence named for 1 of the revisions announced to it with revision \
                        5 or before it"
            .to_owned();
        let given = RevocationBarrier::new(revision, vec![first]);
        let live = RevocationBarrier::new(revision, Vec::new());
        let closed: std::collections::BTreeSet<_> = [given.workers[0].session_id].into();

        let read = read_again_strictly(&given, &live, &closed);
        let worker = &read.workers[0];
        assert_eq!(worker.state, BarrierState::Ended, "{read:?}");
        assert!(
            worker
                .detail
                .contains("has not said what its fence named for 2 of the revisions"),
            "the revisions the worker had not said are kept: {worker:?}"
        );
        assert!(
            worker
                .detail
                .contains("cannot say what its fence named for 1 of the revisions"),
            "the revisions the worker cannot say are kept: {worker:?}"
        );
        assert!(
            worker.detail.contains("it can no longer be asked")
                && !worker.detail.contains("the next announcement asks"),
            "a worker that has ended is not asked again: {worker:?}"
        );
    }

    /// What an entry read, for the cases that say what each entry read: the revisions whose
    /// reports its numbers account for, and the ones it only names.
    fn reads(accounted: &[u64], named: &[u64]) -> crate::authority::Reads {
        crate::authority::Reads::new(
            accounted
                .iter()
                .map(|r| AuthorityRevision::new(*r))
                .collect(),
            named.iter().map(|r| AuthorityRevision::new(*r)).collect(),
        )
        .expect("a few revisions")
    }

    /// A repeat's read of `given` with `live` as the barrier as it stands, where the kept answer's
    /// entries read `kept` and the daemon's entries read `now`, for every worker; `None` is a record
    /// that is not known.
    fn read_again(
        given: &kr_protocol::action::RevocationBarrier,
        live: &kr_protocol::action::RevocationBarrier,
        closed: &std::collections::BTreeSet<kr_protocol::ids::SessionId>,
        kept: Option<&crate::authority::Reads>,
        now: Option<&crate::authority::Reads>,
    ) -> kr_protocol::action::RevocationBarrier {
        let every = |barrier: &kr_protocol::action::RevocationBarrier,
                     reads: Option<&crate::authority::Reads>| {
            barrier
                .workers
                .iter()
                .filter_map(|worker| reads.map(|reads| (worker.session_id, reads.clone())))
                .collect::<std::collections::BTreeMap<_, _>>()
        };
        barrier_read_again(
            given,
            live,
            closed,
            &crate::authority::KeptReads::of(given, &every(given, kept)),
            &every(live, now),
        )
    }

    /// A repeat's read where no record of what the kept answer's entries read is known.
    fn read_again_strictly(
        given: &kr_protocol::action::RevocationBarrier,
        live: &kr_protocol::action::RevocationBarrier,
        closed: &std::collections::BTreeSet<kr_protocol::ids::SessionId>,
    ) -> kr_protocol::action::RevocationBarrier {
        read_again(given, live, closed, None, None)
    }

    /// The entry a repeat reads for the one worker of `given`, with `now` the barrier's own entry,
    /// where `authority` says that the daemon's entry reads every revision the kept answer's read:
    /// both read revision 5 alone, and account for it. Otherwise no record is known.
    fn read_worker(
        given: kr_protocol::action::WorkerBarrier,
        now: kr_protocol::action::WorkerBarrier,
        authority: bool,
    ) -> kr_protocol::action::WorkerBarrier {
        let own = reads(&[5], &[]);
        let records = authority.then_some(&own);
        read_worker_with(given, now, records, records)
    }

    /// As [`read_worker`], with the record of what each entry read.
    fn read_worker_with(
        given: kr_protocol::action::WorkerBarrier,
        now: kr_protocol::action::WorkerBarrier,
        kept: Option<&crate::authority::Reads>,
        now_reads: Option<&crate::authority::Reads>,
    ) -> kr_protocol::action::WorkerBarrier {
        use kr_protocol::action::RevocationBarrier;

        let revision = AuthorityRevision::new(5);
        let read = read_again(
            &RevocationBarrier::new(revision, vec![given]),
            &RevocationBarrier::new(revision, vec![now]),
            &std::collections::BTreeSet::new(),
            kept,
            now_reads,
        );
        read.workers
            .into_iter()
            .next()
            .expect("the worker is in the answer")
    }

    fn executed_action(byte: u8) -> kr_protocol::action::PossiblyExecutedAction {
        kr_protocol::action::PossiblyExecutedAction {
            action_id: ActionId::new(uuid(byte)),
            actor_id: kr_protocol::ids::ActorId::new("device:phone").expect("an actor"),
            method: kr_protocol::method::Method::AgentApprovalRespond.into(),
            state: kr_protocol::receipt::ReceiptState::Unknown,
        }
    }

    const NOT_SAID_TWO: &str = "this worker has not said what its fence named for 2 of the \
        revisions announced to it with revision 5 or before it, and the next announcement asks";
    const NOT_SAID_ONE: &str = "this worker has not said what its fence named for 1 of the \
        revisions announced to it with revision 5 or before it, and the next announcement asks";
    const NOT_READ: &str = "some of the revisions announced to this worker before revision 5 are \
        not read for what their fences named";
    const HOLDS_NO_NAMES: &str = "this worker's barrier holds because it installed a later \
        revision, which fences everything revision 5 would have; this daemon holds no names \
        under revision 5 itself";

    fn no_longer_held(count: u64) -> String {
        format!(
            "this worker's barrier holds, and {count} of the actions its fence named are no \
             longer held, by this daemon or by the worker that named them, so this names what \
             is held rather than everything the fence found"
        )
    }

    fn missing(worker: &kr_protocol::action::WorkerBarrier) -> u64 {
        worker.omitted_actions.get() + worker.names_pending.get()
    }

    /// KR-REQ-09.12, KR-REQ-10.45: after a restart the figure for the names a repeat lacks covers
    /// the names of both entries, which need not be the same.
    ///
    /// The kept answer lists ten names and owes two. The restarted daemon lists three others and
    /// counts three as no longer held. Five names are missing, and the two entries do not say which
    /// of one's missing names the other lists.
    #[test]
    fn a_repeat_after_a_restart_counts_the_missing_names_of_both_entries() {
        use kr_protocol::action::BarrierState;

        let given = worker_entry(1, BarrierState::Pending, &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9], 2);
        let mut now = worker_entry(1, BarrierState::Acknowledged, &[100, 101, 102], 0);
        now.omitted_actions = kr_protocol::scalars::U64::new(3);
        now.detail = no_longer_held(3);

        let worker = read_worker(given, now, false);
        assert_eq!(worker.rejected_actions.len(), 13, "{worker:?}");
        assert_eq!(missing(&worker), 5, "{worker:?}");
        assert!(
            worker.detail.starts_with(&no_longer_held(3)),
            "the daemon's own sentence stands: {worker:?}"
        );
        assert!(
            worker.detail.contains(
                "together, the two counts give up to 5 of the actions its fence named that may \
                 not be named here: an earlier answer to this revocation gave some as still to \
                 come or no longer held, this daemon lacks some, and the two counts may include \
                 the same actions"
            ),
            "{worker:?}"
        );
    }

    /// KR-REQ-09.12, KR-REQ-10.45: the figure is an upper one, so that it is true when the daemon's
    /// list holds the names the kept answer lacked, and a restart's repeat says so in words.
    ///
    /// The kept answer lists one name of an earlier report and nine of a later one, and owes four.
    /// The restarted daemon lists thirteen of the later one and counts the earlier one's as lost:
    /// every name is listed, and the entry says that up to five may not be.
    #[test]
    fn a_repeat_after_a_restart_words_the_figure_as_an_upper_one_when_every_name_is_listed() {
        use kr_protocol::action::BarrierState;

        let given = worker_entry(
            1,
            BarrierState::Pending,
            &[200, 1, 2, 3, 4, 5, 6, 7, 8, 9],
            4,
        );
        let mut now = worker_entry(
            1,
            BarrierState::Acknowledged,
            &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13],
            0,
        );
        now.omitted_actions = kr_protocol::scalars::U64::new(1);
        now.detail = no_longer_held(1);

        let worker = read_worker(given.clone(), now.clone(), false);
        assert_eq!(worker.rejected_actions.len(), 14, "every name is listed");
        assert_eq!(missing(&worker), 5, "{worker:?}");
        assert!(
            worker
                .detail
                .contains("together, the two counts give up to 5 of the actions"),
            "{worker:?}"
        );
        assert!(
            !worker.detail.contains("in all") && !worker.detail.contains("at least"),
            "the figure is not worded as a lower one: {worker:?}"
        );

        // Where the daemon's entry is the authority its own count stands: it counted the earlier report's name as lost
        // when the report went, and the name the earlier answer listed is listed again, still
        // counted as no longer held.
        let worker = read_worker(given, now.clone(), true);
        assert_eq!(worker.rejected_actions.len(), 14, "{worker:?}");
        assert_eq!(missing(&worker), 1, "{worker:?}");
        assert_eq!(worker.detail, no_longer_held(1), "{worker:?}");
    }

    /// KR-REQ-09.12, KR-REQ-10.45: a kept entry that lists no name does not skip the merge: its
    /// sentences on what the worker has not said stay, and so does the sentence that the daemon
    /// holds no names, which is true while none of the kept answer's go in.
    #[test]
    fn a_kept_entry_with_no_names_keeps_its_sentences_after_a_restart() {
        use kr_protocol::action::BarrierState;

        let mut given = worker_entry(1, BarrierState::Pending, &[], 0);
        given.detail = format!(
            "this worker has not acknowledged revision 5 and has not been confirmed ended, so \
             the revocation is not complete for it; {NOT_SAID_TWO}"
        );
        let mut now = worker_entry(1, BarrierState::Acknowledged, &[], 0);
        now.acknowledged_revision = Nullable::some(AuthorityRevision::new(7));
        now.detail = HOLDS_NO_NAMES.to_owned();

        // No record is known, or the daemon's entry reads the revision alone and not the two the
        // kept sentence is about.
        for (kept, now_reads) in [
            (None, None),
            (Some(reads(&[], &[3, 4, 5])), Some(reads(&[], &[5]))),
        ] {
            let worker = read_worker_with(
                given.clone(),
                now.clone(),
                kept.as_ref(),
                now_reads.as_ref(),
            );
            assert!(
                worker.detail.contains(NOT_SAID_TWO),
                "the kept sentence stays: {worker:?}"
            );
            assert!(
                worker
                    .detail
                    .contains("this daemon holds no names under revision 5 itself"),
                "no name of the kept answer goes in, so the daemon still holds none: {worker:?}"
            );
        }

        // The daemon now reads the report of the revision alone: it lists a name and says nothing
        // of the revisions the kept answer said the worker had not said.
        let now = worker_entry(1, BarrierState::Acknowledged, &[10], 0);
        let worker = read_worker(given, now, false);
        assert!(worker.detail.contains(NOT_SAID_TWO), "{worker:?}");
        assert_eq!(worker.rejected_actions.len(), 1, "{worker:?}");
    }

    /// KR-REQ-09.12, KR-REQ-10.45: a kept entry whose list a frame's cut emptied keeps its totals
    /// and the count of names it owed.
    #[test]
    fn a_kept_entry_whose_list_a_frame_cut_emptied_keeps_its_totals_and_its_owed_count() {
        use kr_protocol::action::BarrierState;

        let mut given = worker_entry(1, BarrierState::Pending, &[], 3);
        given.rejected_actions_total = kr_protocol::scalars::U64::new(40);
        let mut now = worker_entry(1, BarrierState::Acknowledged, &[], 0);
        now.detail = HOLDS_NO_NAMES.to_owned();

        let worker = read_worker(given, now, false);
        assert_eq!(worker.rejected_actions_total.get(), 40, "{worker:?}");
        assert_eq!(missing(&worker), 3, "{worker:?}");
        assert!(
            worker.detail.contains(
                "an earlier answer to this revocation gave up to 3 of the actions its fence \
                 named as still to come or no longer held, and they may not be named here"
            ),
            "the daemon's entry lacks none, so the sentence is the short one: {worker:?}"
        );
        assert!(!worker.detail.contains("together"), "{worker:?}");
    }

    /// KR-REQ-09.12: the total of the actions that may have run is at least the kept answer's,
    /// whether the daemon's list holds the names or lacks them.
    #[test]
    fn a_repeat_keeps_the_possibly_executed_total_of_the_kept_answer() {
        use kr_protocol::action::BarrierState;
        use kr_protocol::scalars::U64;

        let mut given = worker_entry(1, BarrierState::Pending, &[], 0);
        given.possibly_executed = vec![executed_action(10)];
        given.possibly_executed_total = U64::new(5);
        let mut now = worker_entry(1, BarrierState::Acknowledged, &[], 0);
        now.possibly_executed = vec![executed_action(11)];
        now.possibly_executed_total = U64::new(1);
        let worker = read_worker(given.clone(), now, false);
        assert_eq!(worker.possibly_executed.len(), 2, "{worker:?}");
        assert_eq!(worker.possibly_executed_total.get(), 5, "{worker:?}");

        // The daemon lists every name the kept answer listed, with a lower total: it does not
        // stand alone, and the total is not lowered.
        let mut now = worker_entry(1, BarrierState::Acknowledged, &[], 0);
        now.possibly_executed = vec![executed_action(10)];
        now.possibly_executed_total = U64::new(1);
        let worker = read_worker(given, now, false);
        assert_eq!(worker.possibly_executed_total.get(), 5, "{worker:?}");
    }

    /// KR-REQ-09.12: the same for the rejected actions: every name of the kept answer is in the
    /// daemon's list and the total is lower, as it is where a frame cut the kept list.
    #[test]
    fn an_entry_that_lists_every_kept_name_with_a_lower_total_does_not_stand_alone() {
        use kr_protocol::action::BarrierState;

        let mut given = worker_entry(1, BarrierState::Pending, &[10, 11], 0);
        given.rejected_actions_total = kr_protocol::scalars::U64::new(40);
        let now = worker_entry(1, BarrierState::Acknowledged, &[10, 11, 12], 0);

        let worker = read_worker(given, now, false);
        assert_eq!(worker.rejected_actions_total.get(), 40, "{worker:?}");
        assert_eq!(worker.rejected_actions.len(), 3, "{worker:?}");
    }

    /// KR-REQ-09.12, KR-REQ-10.45: after a restart a repeat counts the names the kept answer had
    /// lost beside those it owed and those the daemon lost, and says so in the right form.
    #[test]
    fn a_repeat_counts_what_the_kept_answer_had_lost_and_what_the_daemon_lost() {
        use kr_protocol::action::BarrierState;
        use kr_protocol::scalars::U64;

        // The kept answer had lost seven names; the daemon lacks none.
        let mut given = worker_entry(1, BarrierState::Pending, &[10], 0);
        given.omitted_actions = U64::new(7);
        let now = worker_entry(1, BarrierState::Acknowledged, &[11], 0);
        let worker = read_worker(given, now, false);
        assert_eq!(worker.omitted_actions.get(), 7, "{worker:?}");
        assert!(
            worker.detail.contains(
                "an earlier answer to this revocation gave up to 7 of the actions its fence \
                 named as still to come or no longer held, and they may not be named here"
            ) && !worker.detail.contains("together"),
            "{worker:?}"
        );

        // The kept answer owed two and the daemon counts nine as lost: eleven in all.
        let given = worker_entry(1, BarrierState::Pending, &[10], 2);
        let mut now = worker_entry(1, BarrierState::Acknowledged, &[11], 0);
        now.omitted_actions = U64::new(9);
        now.detail = no_longer_held(9);
        let worker = read_worker(given, now, false);
        assert_eq!(missing(&worker), 11, "{worker:?}");
        assert!(
            worker
                .detail
                .contains("together, the two counts give up to 11 of the actions"),
            "{worker:?}"
        );
    }

    /// KR-REQ-09.12: where the kept answer owed and had lost nothing, a repeat adds no figure and
    /// no sentence about missing names: the daemon's own words stand.
    #[test]
    fn a_repeat_adds_no_upper_figure_when_the_kept_answer_owed_nothing() {
        use kr_protocol::action::BarrierState;

        let given = worker_entry(1, BarrierState::Pending, &[10], 0);
        let mut now = worker_entry(1, BarrierState::Acknowledged, &[11], 0);
        now.omitted_actions = kr_protocol::scalars::U64::new(3);
        now.detail = no_longer_held(3);

        let worker = read_worker(given, now, false);
        assert_eq!(worker.rejected_actions.len(), 2, "{worker:?}");
        assert_eq!(missing(&worker), 3, "{worker:?}");
        assert_eq!(worker.detail, no_longer_held(3), "{worker:?}");
    }

    /// KR-REQ-09.12: the figure is added without overflow.
    #[test]
    fn the_upper_figure_does_not_overflow() {
        use kr_protocol::action::BarrierState;
        use kr_protocol::scalars::U64;

        let mut given = worker_entry(1, BarrierState::Pending, &[10], 0);
        given.omitted_actions = U64::new(u64::MAX);
        let mut now = worker_entry(1, BarrierState::Acknowledged, &[11], 0);
        now.omitted_actions = U64::new(5);
        now.detail = no_longer_held(5);

        let worker = read_worker(given, now, false);
        assert_eq!(worker.omitted_actions.get(), u64::MAX, "{worker:?}");
        assert!(
            worker.detail.contains(&format!(
                "together, the two counts give up to {} of the actions",
                u64::MAX
            )),
            "{worker:?}"
        );
    }

    /// KR-REQ-09.12: what the kept answer said of the revisions the worker had not said what its
    /// fence named for is kept as it says whether the worker can be asked: where the daemon's entry
    /// is for a worker that has ended, it can no longer be asked.
    #[test]
    fn a_kept_sentence_follows_whether_the_worker_can_still_be_asked() {
        use kr_protocol::action::BarrierState;

        let mut given = worker_entry(1, BarrierState::Pending, &[10], 0);
        given.detail = format!("this worker has not acknowledged revision 5; {NOT_SAID_TWO}");

        let now = worker_entry(1, BarrierState::Ended, &[11], 0);
        let worker = read_worker(given.clone(), now, false);
        assert!(
            worker.detail.contains("for 2 of the revisions")
                && worker.detail.contains("and it can no longer be asked")
                && !worker.detail.contains("the next announcement asks"),
            "{worker:?}"
        );

        let now = worker_entry(1, BarrierState::Acknowledged, &[11], 0);
        let worker = read_worker(given, now, false);
        assert!(
            worker.detail.contains("and the next announcement asks")
                && !worker.detail.contains("no longer be asked"),
            "{worker:?}"
        );
    }

    /// KR-REQ-09.12: a kept sentence is said once, and where the daemon is not the authority for
    /// the worker it stays beside any other sentence of its kind: a lower count in the daemon's
    /// sentence does not show that the worker said what the kept sentence names, since the two
    /// counts need not be of the same revisions. It goes only where the daemon's entry reads every
    /// revision the kept entry read.
    #[test]
    fn a_kept_sentence_stays_beside_a_lower_count_unless_the_daemon_reads_what_it_names() {
        use kr_protocol::action::BarrierState;

        let kept_with = |sentence: &str| {
            let mut given = worker_entry(1, BarrierState::Pending, &[10], 0);
            given.detail = format!("this worker has not acknowledged revision 5; {sentence}");
            given
        };
        let now_with = |sentence: &str| {
            let mut now = worker_entry(1, BarrierState::Acknowledged, &[11], 0);
            now.detail = sentence.to_owned();
            now
        };

        let worker = read_worker(kept_with(NOT_SAID_TWO), now_with(NOT_SAID_TWO), false);
        assert_eq!(
            worker.detail.matches("for 2 of the revisions").count(),
            1,
            "the same sentence is said once: {worker:?}"
        );
        let worker = read_worker(kept_with(NOT_SAID_TWO), now_with(NOT_SAID_ONE), false);
        assert!(
            worker.detail.contains("for 1 of the revisions")
                && worker.detail.contains("for 2 of the revisions"),
            "no record: the lower count removes nothing: {worker:?}"
        );
        let worker = read_worker(kept_with(NOT_SAID_TWO), now_with(NOT_SAID_ONE), true);
        assert!(
            worker.detail.contains("for 1 of the revisions")
                && !worker.detail.contains("for 2 of the revisions"),
            "the daemon reads every revision the kept entry read, and says what is so now: \
             {worker:?}"
        );
        let worker = read_worker(kept_with(NOT_SAID_ONE), now_with(NOT_SAID_TWO), false);
        assert!(
            worker.detail.contains("for 1 of the revisions")
                && worker.detail.contains("for 2 of the revisions"),
            "the daemon's count is not lower, so both stand: {worker:?}"
        );
        let worker = read_worker(kept_with(NOT_READ), now_with(""), false);
        assert!(worker.detail.contains(NOT_READ), "{worker:?}");
    }

    /// KR-REQ-09.12, KR-REQ-10.45: a kept pending entry that carried two revisions the worker had
    /// not said what its fence named for keeps that sentence after a restart in which the daemon
    /// reads one of them and not the other. Its own sentence counts one, which is lower, but it
    /// reads the revision the kept entry also named and not the other one, so nothing shows what
    /// that revision's fence named.
    #[test]
    fn a_restarted_daemon_that_reads_one_of_two_unsaid_revisions_keeps_the_two_revision_sentence() {
        use kr_protocol::action::BarrierState;

        let mut given = worker_entry(1, BarrierState::Pending, &[10], 0);
        given.detail = format!("this worker has not acknowledged revision 5; {NOT_SAID_TWO}");
        let mut now = worker_entry(1, BarrierState::Acknowledged, &[11], 0);
        now.detail = NOT_SAID_ONE.to_owned();
        // The kept entry read revision 5 with revisions 3 and 4 unsaid; the restarted daemon holds
        // revision 5's report and an unreported report of revision 4, and none of revision 3.
        let kept = reads(&[], &[3, 4, 5]);
        let now_reads = reads(&[5], &[4]);

        let worker = read_worker_with(given, now, Some(&kept), Some(&now_reads));
        assert!(
            worker.detail.contains("for 2 of the revisions")
                && worker.detail.contains("for 1 of the revisions"),
            "the warning about two revisions stays: {worker:?}"
        );
    }

    /// KR-REQ-09.12, KR-REQ-10.45: owed names of a revision that the daemon's entry does not read
    /// are counted though every name the kept answer listed is in the daemon's list. The kept
    /// answer lists three names and owes two of an earlier revision's report, which its entry read;
    /// the daemon reads the later revision alone, or the answer has no record of what it read.
    #[test]
    fn owed_names_of_a_revision_the_daemon_does_not_read_are_counted() {
        use kr_protocol::action::BarrierState;

        let given = worker_entry(1, BarrierState::Pending, &[1, 2, 3], 2);
        let now = worker_entry(1, BarrierState::Acknowledged, &[1, 2, 3], 0);

        for (kept, now_reads) in [
            (Some(reads(&[4, 5], &[])), Some(reads(&[5], &[]))),
            (None, Some(reads(&[4, 5], &[]))),
            (Some(reads(&[4, 5], &[])), None),
        ] {
            let worker = read_worker_with(
                given.clone(),
                now.clone(),
                kept.as_ref(),
                now_reads.as_ref(),
            );
            assert_eq!(missing(&worker), 2, "{worker:?}");
            assert!(
                worker.detail.contains("up to 2 of the actions"),
                "{worker:?}"
            );
        }
    }

    /// KR-REQ-09.12, KR-REQ-10.45: a repeat shows progress where the daemon's entry reads every
    /// revision the kept answer's read. The names the kept answer owed have arrived, so the repeat
    /// lists them and says that nothing is missing, and the kept sentence goes: the daemon's own
    /// words say what is so now. Where the answer's reads are not known the figure stays.
    #[test]
    fn a_repeat_shows_progress_where_the_daemon_reads_every_revision_the_kept_answer_did() {
        use kr_protocol::action::BarrierState;

        let mut given = worker_entry(1, BarrierState::Pending, &[1, 2, 3], 2);
        given.detail = format!("this worker has not acknowledged revision 5; {NOT_SAID_TWO}");
        let now = worker_entry(1, BarrierState::Acknowledged, &[1, 2, 3, 4, 5], 0);

        let worker = read_worker(given.clone(), now.clone(), true);
        assert_eq!(worker.rejected_actions.len(), 5, "{worker:?}");
        assert_eq!(missing(&worker), 0, "{worker:?}");
        assert_eq!(
            worker.detail, "",
            "the daemon's own words stand, with no sentence: {worker:?}"
        );

        let worker = read_worker(given, now, false);
        assert_eq!(worker.rejected_actions.len(), 5, "{worker:?}");
        assert_eq!(missing(&worker), 2, "{worker:?}");
        assert!(
            worker.detail.contains("up to 2 of the actions"),
            "{worker:?}"
        );
        assert!(worker.detail.contains(NOT_SAID_TWO), "{worker:?}");
    }

    /// KR-REQ-09.12, KR-REQ-10.45: the daemon's entry for a revision whose own report it let go for
    /// room accounts for nothing of it, so it is not the authority on what is missing, whatever
    /// else it says. The kept answer lists eight names and owes forty-four.
    #[test]
    fn an_entry_for_a_revision_whose_report_has_gone_is_not_the_authority() {
        use kr_protocol::action::BarrierState;

        let given = worker_entry(1, BarrierState::Pending, &[1, 2, 3, 4, 5, 6, 7, 8], 44);
        let mut marked = worker_entry(1, BarrierState::Acknowledged, &[], 0);
        marked.acknowledged_revision = Nullable::some(AuthorityRevision::new(9));
        marked.detail = HOLDS_NO_NAMES.to_owned();
        let blank = worker_entry(1, BarrierState::Acknowledged, &[], 0);

        for now in [marked, blank] {
            let worker = read_worker_with(
                given.clone(),
                now,
                Some(&reads(&[5], &[])),
                Some(&reads(&[], &[5])),
            );
            assert_eq!(worker.rejected_actions.len(), 8, "{worker:?}");
            assert_eq!(missing(&worker), 44, "{worker:?}");
            assert!(
                worker.detail.contains("up to 44 of the actions"),
                "{worker:?}"
            );
            assert!(
                !worker.detail.contains("holds no names"),
                "names of the kept answer went in: {worker:?}"
            );
        }
    }

    /// KR-REQ-09.12: a kept record that names a revision which the daemon's entry neither accounts
    /// for nor names does not let the daemon's entry replace the kept answer's sentence on it; once
    /// the daemon's entry reads the revision, if only to say that it names nothing of it, it does.
    #[test]
    fn a_kept_record_that_names_a_revision_the_daemon_does_not_read_keeps_its_sentence() {
        use kr_protocol::action::BarrierState;

        let mut given = worker_entry(1, BarrierState::Pending, &[], 0);
        given.detail = format!("this worker has not acknowledged revision 5; {NOT_SAID_TWO}");
        let now = worker_entry(1, BarrierState::Acknowledged, &[], 0);
        let kept = reads(&[], &[3, 4, 5]);

        let worker = read_worker_with(
            given.clone(),
            now.clone(),
            Some(&kept),
            Some(&reads(&[], &[5])),
        );
        assert!(worker.detail.contains(NOT_SAID_TWO), "{worker:?}");

        let worker = read_worker_with(given, now, Some(&kept), Some(&reads(&[4], &[3, 5])));
        assert!(!worker.detail.contains(NOT_SAID_TWO), "{worker:?}");
    }

    /// KR-REQ-09.12: an entry that accounted for its own revision's report is not replaced by one
    /// that says the daemon holds no names under the revision, which names the revision without a
    /// report: the kept sentence stays.
    #[test]
    fn an_entry_that_holds_no_names_does_not_replace_what_the_kept_answer_accounted_for() {
        use kr_protocol::action::BarrierState;

        let mut given = worker_entry(1, BarrierState::Pending, &[], 0);
        given.detail = format!("this worker has not acknowledged revision 5; {NOT_SAID_TWO}");
        let mut now = worker_entry(1, BarrierState::Acknowledged, &[], 0);
        now.detail = HOLDS_NO_NAMES.to_owned();
        let worker = read_worker_with(
            given.clone(),
            now,
            Some(&reads(&[5], &[])),
            Some(&reads(&[], &[5])),
        );
        assert!(worker.detail.contains(NOT_SAID_TWO), "{worker:?}");
    }

    /// KR-REQ-09.12, KR-REQ-10.45: a kept entry that holds, whose list a frame cut emptied and that
    /// has names still to come, keeps its count where the daemon's entry is not the authority (no
    /// record, or the revision's report lost), and shows that none is still to come once the daemon
    /// reads every revision the answer's entry read and the names have arrived. Each total is the
    /// larger of the two entries', so a daemon's list that has since been cut does not lower the
    /// answer's.
    #[test]
    fn a_frame_cut_holding_entry_keeps_its_count_unless_the_daemon_is_the_authority() {
        use kr_protocol::action::BarrierState;
        use kr_protocol::scalars::U64;

        let mut given = worker_entry(1, BarrierState::Acknowledged, &[], 3);
        given.rejected_actions_total = U64::new(40);
        let blank = worker_entry(1, BarrierState::Acknowledged, &[], 0);
        let mut arrived = worker_entry(1, BarrierState::Acknowledged, &[1, 2], 0);
        arrived.rejected_actions_total = U64::new(43);

        for (now, kept, now_reads) in [
            (&blank, None, None),
            (&blank, Some(reads(&[5], &[])), Some(reads(&[], &[5]))),
            (&arrived, None, Some(reads(&[5], &[]))),
            (&arrived, Some(reads(&[4, 5], &[])), Some(reads(&[5], &[]))),
        ] {
            let worker = read_worker_with(
                given.clone(),
                now.clone(),
                kept.as_ref(),
                now_reads.as_ref(),
            );
            assert_eq!(worker.names_pending.get(), 3, "{worker:?}");
            assert_eq!(worker.rejected_actions_total.get(), 40, "{worker:?}");
        }
        let own = reads(&[5], &[]);
        let worker = read_worker_with(given.clone(), arrived, Some(&own), Some(&own));
        assert_eq!(worker.names_pending.get(), 0, "{worker:?}");
        assert_eq!(worker.rejected_actions_total.get(), 43, "{worker:?}");
        let worker = read_worker_with(given, blank, Some(&own), Some(&own));
        assert_eq!(worker.names_pending.get(), 0, "{worker:?}");
        assert_eq!(
            worker.rejected_actions_total.get(),
            40,
            "the answer's total is not lowered by the daemon's: {worker:?}"
        );
    }

    /// KR-REQ-09.12: a holding entry that the daemon's entry replaces, as the authority, keeps the
    /// total of the actions that may have run at the larger of the two, as it keeps the rejected
    /// total, whether or not the daemon's list holds the names.
    #[test]
    fn a_holding_entry_the_daemon_replaces_keeps_the_larger_possibly_executed_total() {
        use kr_protocol::action::BarrierState;
        use kr_protocol::scalars::U64;

        let mut given = worker_entry(1, BarrierState::Acknowledged, &[], 3);
        given.possibly_executed_total = U64::new(7);
        let mut now = worker_entry(1, BarrierState::Acknowledged, &[1, 2], 0);
        now.possibly_executed_total = U64::new(2);

        let worker = read_worker(given, now, true);
        assert_eq!(worker.names_pending.get(), 0, "{worker:?}");
        assert_eq!(worker.possibly_executed_total.get(), 7, "{worker:?}");
    }

    /// KR-REQ-09.12: where the daemon's entry is the authority and the merge runs because its list
    /// lacks a name the kept answer listed, the kept answer's sentence on the revisions the worker
    /// had not said what its fence named for goes: the daemon's own words say what is so now.
    #[test]
    fn where_the_daemon_is_the_authority_and_a_name_is_put_back_no_kept_sentence_stays() {
        use kr_protocol::action::BarrierState;
        use kr_protocol::scalars::U64;

        let mut given = worker_entry(1, BarrierState::Pending, &[1, 2], 0);
        given.detail = NOT_SAID_TWO.to_owned();
        let mut now = worker_entry(1, BarrierState::Acknowledged, &[1], 0);
        now.rejected_actions_total = U64::new(2);

        let worker = read_worker(given.clone(), now.clone(), true);
        assert_eq!(
            worker.rejected_actions.len(),
            2,
            "the lost name is listed again"
        );
        assert_eq!(worker.detail, "", "{worker:?}");
        let worker = read_worker(given, now, false);
        assert!(worker.detail.contains(NOT_SAID_TWO), "{worker:?}");
    }

    /// KR-REQ-09.12, KR-REQ-10.45: where the daemon's entry is the authority, a pending entry's
    /// repeat keeps each total at the larger of the two entries', as it keeps every name, and adds
    /// no figure of its own to the daemon's words.
    #[test]
    fn where_the_daemon_is_the_authority_each_total_is_the_larger() {
        use kr_protocol::action::BarrierState;
        use kr_protocol::scalars::U64;

        let mut given = worker_entry(1, BarrierState::Pending, &[], 3);
        given.rejected_actions_total = U64::new(40);
        given.possibly_executed_total = U64::new(2);
        let now = worker_entry(1, BarrierState::Acknowledged, &[], 0);

        let worker = read_worker(given, now, true);
        assert_eq!(worker.rejected_actions_total.get(), 40, "{worker:?}");
        assert_eq!(worker.possibly_executed_total.get(), 2, "{worker:?}");
        assert_eq!(missing(&worker), 0, "{worker:?}");
        assert_eq!(worker.detail, "", "{worker:?}");
    }
}
