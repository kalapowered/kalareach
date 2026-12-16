//! A prompt a caller at this machine sends to a session's agent, passed to the session's worker.
//!
//! A prompt that names a draft sends the draft's attachments to the session, and a submitted
//! attachment follows that session's retention instead of the seven-day window of an unused one.
//! The transfer service is this daemon's, so the record that says so is made here, before the
//! prompt is sent to the worker: nothing the worker then does, and nothing that happens to the
//! connection that hears its answer, decides whether a file this host was asked to hand to a
//! session is kept. A paired device's prompt is recorded as it arrives. This one is first put to
//! the worker with no lifetime, which the worker answers only from a receipt it holds, and is
//! recorded only when the worker says it holds none; any other answer is the caller's answer and
//! records nothing. The worker serves a prompt that names a draft only to this daemon, so no route
//! to the session's agent leaves a draft unrecorded.
//!
//! A prompt that carries its text inline names no draft and records nothing. A caller at this
//! machine may send it here or to the worker's own socket, and the worker answers it the same
//! either way.

use std::sync::Arc;

use kr_protocol::envelope::{MutationRequest, ParamsValue};
use kr_protocol::error::ErrorCode;
use kr_protocol::ids::ConnectionId;
use kr_protocol::scalars::{CanonicalSet, U64};
use kr_transport::window::AcceptedDeadline;

use crate::error::{ControllerError, Result};
use crate::given::Given;

use super::admission::remaining_deadline;
use super::close::Ended;
use super::routes::local_actor;
use super::{Controller, parse};

/// The longest this daemon holds its link to a worker for the answer to one prompt when the prompt
/// brought no deadline of its own.
///
/// An exact repeat of a prompt made on a replacement connection carries the window its first attempt
/// was admitted under, which this connection does not hold, so it arrives with no deadline and is
/// answered from the worker's receipt. A worker that has stopped answering is let go of rather than
/// held for whoever asks next.
const REPEAT_EXCHANGE: std::time::Duration = std::time::Duration::from_secs(30);

impl Controller {
    /// Passes a prompt a caller at this machine made to the worker that owns the session it names,
    /// after recording that the draft it names, if it names one, is sent to that session.
    ///
    /// The caller's envelope is forwarded, not replaced: the action identifier is the durable
    /// identity of the caller's action, and a repeat that reaches the worker by this route or by
    /// its own socket finds the same receipt. `accepted` is the deadline this daemon accepted, and
    /// none for a prompt whose window this connection does not hold, as an exact repeat made on a
    /// replacement connection carries: the worker answers that from its record and nothing is
    /// recorded here, because its first attempt recorded. A prompt that names a draft and still has
    /// its window is told from a repeat by the worker's own receipt before anything is recorded.
    ///
    /// A worker the registry records and the directory does not hold is looked for again before the
    /// session is said to be unknown. A prompt for a session that closed is answered from the
    /// closure, whether it was recorded before the daemon looked for the worker or while the prompt
    /// waited for the daemon's link to it. When the closure is recorded during that wait, the prompt
    /// is put to the worker with no lifetime: a receipt or another refusal from the worker is the
    /// answer, and the closure is the answer when the worker holds no receipt or does not answer.
    ///
    /// # Errors
    ///
    /// Returns the refusal the worker gave, under its own code, the refusal the record met, that
    /// the session closed where its closure is recorded, an unknown session, or `OUTCOME_UNKNOWN`
    /// when the worker did not answer in time.
    ///
    /// The whole answer is a copy: the worker keeps its own receipts and the daemon cannot tell its
    /// first answer from one it gave before. The door tells it under the check a copy is owed.
    pub(super) async fn local_prompt(
        self: &Arc<Self>,
        actor_id: &kr_protocol::ids::ActorId,
        mutation: &MutationRequest,
        connection_id: ConnectionId,
        accepted: Option<AcceptedDeadline>,
        carried: crate::authority::AdmittedMutation,
    ) -> Given<Result<ParamsValue>> {
        let params: kr_protocol::agent::AgentPromptParams = match parse(&mutation.params) {
            Ok(params) => params,
            Err(error) => return Given::copied(Err(error)),
        };
        let session_id = params.target.subject.session_id;
        // A prompt that names a draft is stamped with the privacy generation read here, once,
        // before the directory lock, the wait for the worker's link and the receipt probe: a
        // change of privacy mode that lands during one of those waits leaves the prompt carrying
        // the older generation, which a later state never lists.
        let stamped = match crate::transfer::prompted_draft(mutation) {
            Some(prompted) => {
                let state = self.privacy.state().clone();
                match tokio::task::spawn_blocking(move || state.now().generation.get()).await {
                    Ok(generation) => Some((prompted, generation)),
                    Err(_) => {
                        return Given::copied(Err(ControllerError::RegistryUnavailable {
                            detail: "privacy mode's state could not be read".to_owned(),
                        }));
                    }
                }
            }
            None => None,
        };
        match self
            .prompt_the_worker(
                session_id,
                actor_id,
                mutation,
                connection_id,
                accepted,
                carried,
                stamped,
            )
            .await
        {
            // Wherever the daemon finds no worker for the session, at the look before the prompt
            // is sent or at the check taking the link makes, a session whose closure is recorded
            // is closed, and the record is what says so.
            Err(Ended::Plain(error @ ControllerError::UnknownSession { .. })) => {
                self.closed_or(session_id, error).await.copied().map(Err)
            }
            Ok(answer) => Given::copied(Ok(answer)),
            Err(ended) => ended.given(),
        }
    }

    /// Records the draft a prompt names, if it names one, and puts the prompt to the worker that
    /// owns `session_id`, as [`Self::local_prompt`] describes.
    #[expect(
        clippy::too_many_arguments,
        reason = "the prompt's session, actor, mutation, connection, deadline, admission and \
                  the draft stamped when the prompt arrived are one admitted prompt, read at the \
                  same moment and handed on together"
    )]
    async fn prompt_the_worker(
        self: &Arc<Self>,
        session_id: kr_protocol::ids::SessionId,
        actor_id: &kr_protocol::ids::ActorId,
        mutation: &MutationRequest,
        connection_id: ConnectionId,
        accepted: Option<AcceptedDeadline>,
        carried: crate::authority::AdmittedMutation,
        stamped: Option<(crate::transfer::PromptedDraft, u64)>,
    ) -> std::result::Result<ParamsValue, Ended> {
        // A worker that did not answer when this daemon started is not gone; it was busy, or it
        // started slowly. A session the registry lists whose worker the directory does not hold is
        // looked for again before the prompt is refused as for a session nobody holds, as a read
        // of the session and a device's link to it do.
        if self.directory.lock().await.get(session_id).is_none() {
            let _ = self.recover_workers().await;
        }
        let worker = self.directory.lock().await.get(session_id).cloned().ok_or(
            ControllerError::UnknownSession {
                session: session_id.to_string(),
            },
        )?;
        // One budget for the whole exchange, started before the wait for the link: a worker that
        // stops answering while its link is opened, or a caller queued behind one that has, waits
        // exactly as long as one talking to a worker that answers slowly.
        let budget = tokio::time::Instant::now()
            + accepted.map_or(REPEAT_EXCHANGE, |accepted| {
                accepted
                    .deadline
                    .saturating_duration_since(self.clock.now())
            });
        // Nothing has been sent until the prompt is forwarded, so a prompt that finds no link to
        // take, whether it waited too long, the worker is gone or its session is, has not reached
        // the worker. If the session's closure was recorded meanwhile, the record is the answer.
        let link = match tokio::time::timeout_at(budget, self.worker_client(&worker)).await {
            Ok(Ok(link)) => link,
            Ok(Err(error)) => {
                return Err(Ended::Refusal(self.closed_or(session_id, error).await));
            }
            Err(_) => {
                return Err(Ended::Refusal(
                    self.closed_or(
                        session_id,
                        ControllerError::Uncertain {
                            detail: "the connection to the worker that owns this session did \
                                     not come free in the time this prompt was given, so nothing \
                                     was sent"
                                .to_owned(),
                        },
                    )
                    .await,
                ));
            }
        };
        self.prompt_over_the_link(
            link,
            budget,
            session_id,
            actor_id,
            mutation,
            connection_id,
            accepted,
            carried,
            stamped,
        )
        .await
        .map_err(Ended::Plain)
    }

    /// The exchange with the worker once the link to it is held: the admission, the draft the
    /// prompt names, and the prompt itself. Whatever goes wrong here is this route's own error.
    #[expect(
        clippy::too_many_arguments,
        reason = "the exchange is the link and its budget, the session and the caller, the request \
                  and the connection it arrived on, and the admission it carries"
    )]
    async fn prompt_over_the_link(
        self: &Arc<Self>,
        mut link: super::workers::WorkerLink,
        budget: tokio::time::Instant,
        session_id: kr_protocol::ids::SessionId,
        actor_id: &kr_protocol::ids::ActorId,
        mutation: &MutationRequest,
        connection_id: ConnectionId,
        accepted: Option<AcceptedDeadline>,
        carried: crate::authority::AdmittedMutation,
        stamped: Option<(crate::transfer::PromptedDraft, u64)>,
    ) -> Result<ParamsValue> {
        let actor = local_actor(actor_id.clone(), connection_id, self.generation);
        // The admission is asked once the link is held, because holding it is where the wait was.
        // A deadline that ran out while this prompt queued is refused, and nothing is recorded or
        // sent for it. A prompt that carries no deadline, as an exact repeat from a replacement
        // connection does, goes on to the worker, which is the only thing that knows whether it
        // holds this action's receipt.
        //
        // Whether the session's closure is recorded is read under the same lock, which a closure is
        // recorded under, so that a closure that landed while the prompt queued is told from one
        // that has not.
        let checked = async {
            let registry = self.registry.lock().await;
            match self.check_admission(&registry, &carried) {
                Ok(()) | Err(ControllerError::WindowExpired { .. }) if accepted.is_none() => {}
                other => other?,
            }
            Ok(registry.closure(session_id)?.is_some())
        }
        .await;
        let closed = match checked {
            Ok(closed) => closed,
            Err(error) => {
                link.give_back();
                return Err(error);
            }
        };
        if closed {
            // The session closed while the prompt waited. Nothing is recorded and nothing new is
            // sent for a session that is gone, but what a duplicate is owed is the receipt of its
            // first attempt, which only the worker holds, and it answers from one even as its
            // session ends. So the worker is asked with no lifetime, which cannot admit anything,
            // and any answer but the refusal of a first admission that has no lifetime is the
            // answer: a receipt is what a duplicate is owed. That refusal says the worker holds
            // none, and the closure is the answer then. An exchange that fails or runs out has said
            // nothing, and the link is let go.
            let asked = tokio::time::timeout_at(
                budget,
                link.client()
                    .forward(mutation, &actor, &CanonicalSet::new(), U64::new(0), None),
            )
            .await;
            return match asked {
                Ok(Ok(Err(refusal))) if refusal.code == ErrorCode::PermissionDenied => {
                    link.give_back();
                    Err(ControllerError::SessionClosed {
                        session: session_id.to_string(),
                    })
                }
                Ok(Ok(answer)) => {
                    link.give_back();
                    answer.map_err(|refusal| ControllerError::refused(&refusal))
                }
                Ok(Err(_)) | Err(_) => Err(ControllerError::SessionClosed {
                    session: session_id.to_string(),
                }),
            };
        }
        let deadline_boot_ms = match accepted {
            Some(accepted) => {
                let Some(deadline) =
                    remaining_deadline(&*self.shared_clock, &*self.clock, accepted.deadline, None)
                else {
                    link.give_back();
                    return Err(ControllerError::WindowExpired {
                        detail: "the deadline this prompt was admitted under has passed".to_owned(),
                    });
                };
                deadline
            }
            None => U64::new(0),
        };
        // The record is made for a first submission only, and before the worker is asked to take
        // the prompt. The worker is the only thing that knows whether it already holds a receipt
        // for this action, so it is asked first with the prompt itself and no lifetime. A prompt
        // with no lifetime cannot be admitted, so the worker answers only from a receipt it holds
        // (a result, or the receipt as it stands, or `ID_CONFLICT` for an identifier that was used
        // with another payload) or, finding none, with the refusal of a first admission that has
        // no lifetime, which keeps nothing. That refusal is the one answer that says it holds no
        // receipt, and only then is the draft recorded and the prompt sent. Any other answer is
        // the answer: a receipt is what the caller is owed and the draft was recorded when it was
        // first sent, and a refusal that leaves open whether the worker holds a receipt (its
        // journal cannot be read, a request it will not take) cannot be allowed to change what
        // is retained before the worker has said. An inline request carrying a draft guard
        // also needs the receipt probe before its misplaced guard is refused.
        let inline_error = if stamped.is_none() {
            crate::transfer::without_draft(mutation).err()
        } else {
            None
        };
        if accepted.is_some() && (stamped.is_some() || inline_error.is_some()) {
            let asked = tokio::time::timeout_at(
                budget,
                link.client()
                    .forward(mutation, &actor, &CanonicalSet::new(), U64::new(0), None),
            )
            .await;
            match asked {
                Ok(Ok(Err(refusal))) if refusal.code == ErrorCode::PermissionDenied => {}
                Ok(Ok(answer)) => {
                    link.give_back();
                    return answer.map_err(|refusal| ControllerError::refused(&refusal));
                }
                // The link is retired in the two arms below, because its exchange was abandoned or
                // failed part way and its next caller would read this answer as its own.
                Ok(Err(error)) => return Err(error.into()),
                Err(_) => {
                    return Err(ControllerError::Uncertain {
                        detail:
                            "the worker that owns this session did not answer in the time this \
                                 prompt was given, so nothing was sent"
                                .to_owned(),
                    });
                }
            }
            if let Some(error) = inline_error {
                link.give_back();
                return Err(ControllerError::refused(&error));
            }
        }
        if accepted.is_some()
            && let Some((prompted, generation)) = stamped
        {
            let supported = kr_protocol::action::supports_draft_revision(
                &link.client().acknowledgement().capabilities,
            );
            let revision = match crate::transfer::confirmed_revision(mutation, supported) {
                Ok(revision) => revision,
                Err(error) => {
                    link.give_back();
                    return Err(ControllerError::refused(&error));
                }
            };
            if let Err(error) = self
                .transfer
                .record_submission(
                    actor_id,
                    prompted,
                    revision,
                    session_id,
                    generation,
                    crate::transfer::TransferAdmission::new(Arc::clone(self), carried),
                )
                .await
            {
                link.give_back();
                return Err(ControllerError::refused(&error));
            }
        }
        let answered = tokio::time::timeout_at(
            budget,
            link.client().forward(
                mutation,
                &actor,
                // A local caller acts under the operating-system identity the listener
                // authenticated rather than under a grant, so there are no rights to narrow what
                // it asked for.
                &CanonicalSet::new(),
                deadline_boot_ms,
                None,
            ),
        )
        .await;
        match answered {
            Ok(Ok(result)) => {
                link.give_back();
                result.map_err(|refusal| ControllerError::refused(&refusal))
            }
            Ok(Err(error)) => Err(error.into()),
            // The prompt was written and no answer came back in the time it was given. The link is
            // retired rather than returned to the shared slot, because its exchange was abandoned
            // part way through and the next caller would read this answer as its own. Whether the
            // agent took the prompt is not known, which is what the caller is told.
            Err(_) => Err(ControllerError::Uncertain {
                detail: "the worker did not answer this prompt in the time it was given, so \
                         whether the agent took it is not known"
                    .to_owned(),
            }),
        }
    }
}
