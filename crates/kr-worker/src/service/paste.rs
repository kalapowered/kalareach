//! The handler of `input.paste_path`: a paired device asks the host to write the quoted path of one
//! of its uploaded files into the session's terminal, and the host does it after its own checks.
//!
//! The work has four steps, and the receipt of the action stays `accepted` through the first two
//! and `dispatching` through the last two.
//!
//! 1. The first pass checks what the connection holds: the session, the attachment and its input
//!    capability. It asks for the preparation.
//! 2. The preparation runs outside the boundary and holds nothing of this worker. It reads the
//!    program in front and every open request of the agent, reads the draft, and has the daemon
//!    claim the one binding. The claim binds the product and the foreground group, and the path
//!    comes from the claim's own grant.
//! 3. The boundary revalidates the action, writes the dispatch marker, reads the program and the
//!    open request once more, just before the input hold, compares the product and the group with
//!    the claim's, and makes the one write.
//! 4. After the boundary the writer's word is awaited, the daemon is told what became of the
//!    paste, and then the receipt is settled with what the daemon committed.
//!
//! A managed session that takes no external input refuses a paste as a program that does not read:
//! that is the nearest true reason in the closed table of [`PasteReason`].

use std::time::Duration;

use kr_protocol::envelope::{ControlFrame, MutationRequest, ParamsValue};
use kr_protocol::error::ErrorCode;
use kr_protocol::ids::{ActionId, ActorId, DraftRevision, RequestId};
use kr_protocol::insertion::{PasteBegin, PasteSettlement};
use kr_protocol::paste::{InputPastePathParams, InputPastePathResult, PasteOutcome, PasteReason};
use kr_protocol::scalars::U64;
use kr_protocol::signal::SignalAgent;
use kr_transport::clock::ContinuousInstant;

use super::{AfterEffect, Caller, ConnectionState, PendingPreparation, WorkerService};
use crate::application::Holder;
use crate::daemon_link::{PasteHold, PasteNotClaimed};
use crate::error::{Result, WorkerError};
use crate::input_room::Delivered;
use crate::paste_path::PastePath;
use crate::session::{InputAuthority, Session};

/// The most that the preparation of a paste may take, whatever the action's deadline: the read of
/// the draft and the claim share it.
const PREPARATION_BOUND: Duration = Duration::from_secs(10);

/// How long the handler waits for the terminal's writer to say what became of the batch. A batch
/// that is still waiting for room when this ends is not known to be written, and it is not known
/// to be unwritten.
pub(super) const OUTCOME_WAIT: Duration = Duration::from_millis(1000);

/// Give a hook that started during delivery time to record its request.
const HOOK_WAIT: Duration = Duration::from_secs(1);

/// What the first pass of a paste asks of the preparation.
#[derive(Debug)]
pub struct PasteRequest {
    /// The request as the device made it.
    pub(super) params: InputPastePathParams,
}

pub(super) fn selected_capability(
    client: kr_protocol::local::LocalClientKind,
    offered: &kr_protocol::scalars::CanonicalSet<kr_protocol::ids::CapabilityId>,
) -> Option<kr_protocol::ids::CapabilityId> {
    if client != kr_protocol::local::LocalClientKind::Controller
        || !kr_protocol::paste::supports_paste_settlement(offered)
    {
        return None;
    }
    kr_protocol::ids::CapabilityId::new(kr_protocol::paste::PASTE_SETTLEMENT_CAPABILITY).ok()
}

/// A later read can disprove the press. Only the ordinal comes from that read.
impl PasteRequest {
    fn begin(
        &self,
        facts: &kr_protocol::insertion::DraftFacts,
        mutation: &MutationRequest,
        actor: &ActorId,
        product: SignalAgent,
        group: i32,
        deadline_boot_ms: U64,
    ) -> Result<PasteBegin> {
        use kr_protocol::transfer::{DraftState, InsertionMethod, InsertionState};
        let params = &self.params;
        if facts.draft_id != params.draft_id
            || facts.session_id.0 != Some(params.session_id)
            || facts.revision != params.shown_revision
            || facts.state != DraftState::Open
            || params.binding_occurrence.get() == 0
            || params.binding_occurrence > params.shown_revision
        {
            return Err(WorkerError::Paste(PasteReason::FileUnavailable));
        }
        let mut selected = facts
            .bindings
            .iter()
            .filter(|binding| binding.transfer_id == params.transfer_id);
        let Some(binding) = selected.next() else {
            return Err(WorkerError::Paste(PasteReason::FileUnavailable));
        };
        if selected.next().is_some()
            || binding.state != InsertionState::Recorded
            || binding.insertion_method != InsertionMethod::ManualTerminalWorkflow
        {
            return Err(WorkerError::Paste(PasteReason::FileUnavailable));
        }
        let payload_digest = kr_protocol::digest::mutation_digest(mutation, actor)
            .map_err(|error| WorkerError::InvalidArgument(error.to_string()))?;
        let group_number =
            u64::try_from(group).map_err(|_| WorkerError::Paste(PasteReason::NotAvailable))?;
        Ok(PasteBegin {
            action_id: mutation.action_id,
            draft_id: params.draft_id,
            transfer_id: params.transfer_id,
            shown_revision: params.shown_revision,
            binding_occurrence: params.binding_occurrence,
            attempt: binding.attempt,
            payload_digest,
            product,
            group: U64::new(group_number),
            deadline_boot_ms,
        })
    }

    fn matches_claim(&self, claim: &kr_protocol::insertion::InsertionClaim, attempt: U64) -> bool {
        use kr_protocol::transfer::{DraftState, InsertionMethod, InsertionState};
        let params = &self.params;
        let facts = &claim.facts;
        let mut selected = facts
            .bindings
            .iter()
            .filter(|binding| binding.transfer_id == params.transfer_id);
        claim.grant.transfer_id == params.transfer_id
            && claim.grant.insertion_method == InsertionMethod::ManualTerminalWorkflow
            && facts.draft_id == params.draft_id
            && facts.session_id.0 == Some(params.session_id)
            && facts.state == DraftState::Open
            && params.shown_revision.get().checked_add(1) == Some(facts.revision.get())
            && selected.next().is_some_and(|binding| {
                binding.attempt == attempt
                    && binding.insertion_method == InsertionMethod::ManualTerminalWorkflow
                    && binding.state == InsertionState::Inserting
            })
            && selected.next().is_none()
    }
}

/// What the preparation made: the claim a paste is carried out under.
#[derive(Debug)]
pub struct PasteClaimed {
    /// The claim, held until the paste is reported.
    pub(super) hold: PasteHold,
    /// The path, quoted, as one bracketed paste. It is read from the claim's grant and from
    /// nowhere else, and it is in no answer.
    path: PastePath,
    /// The product of the program in front when the claim was made.
    product: SignalAgent,
    /// The foreground process group of the terminal when the claim was made.
    group: i32,
    /// The action's accepted deadline, which the second pass gives the claim.
    deadline: Option<ContinuousInstant>,
}

impl PasteClaimed {
    /// Holds the paste to the deadline the action was accepted under: the writer drops the batch
    /// when it has passed, and the wait for its outcome ends there.
    pub(super) const fn hold_to_accepted_deadline(&mut self, deadline: ContinuousInstant) {
        self.deadline = Some(deadline);
    }
}

/// A paste that has been handed to the terminal's writer, whose word is not known yet.
#[derive(Debug)]
pub struct PasteWait {
    /// The claim, still held: dropped before the writer's word it reports the paste as unknown.
    hold: PasteHold,
    /// Where the writer's word arrives.
    settled: tokio::sync::oneshot::Receiver<Delivered>,
    /// The action's accepted deadline.
    deadline: ContinuousInstant,
}

/// One paste whose outcome has not been told yet.
///
/// Everything the answer needs, carried off the connection's read loop so the wait holds nothing
/// up.
#[derive(Debug)]
pub struct PendingPaste {
    /// The request the answer belongs to.
    pub(super) request_id: RequestId,
    /// The action its receipt belongs to.
    pub(super) action_id: ActionId,
    /// The principal that asked.
    pub(super) actor_id: ActorId,
    /// Whether the local owner's lease admitted it as a held method.
    pub(super) held: bool,
    /// The paste and what recording it means.
    pub(super) wait: Box<PasteWait>,
}

impl PendingPaste {
    /// A paste handed to the writer, as the connection's loop finishes it.
    pub(super) const fn new(
        request_id: RequestId,
        action_id: ActionId,
        actor_id: ActorId,
        held: bool,
        wait: Box<PasteWait>,
    ) -> Self {
        Self {
            request_id,
            action_id,
            actor_id,
            held,
            wait,
        }
    }
}

/// What the writer's word proves of a paste.
///
/// Only a batch the terminal took whole is pasted, and only one that was cut before its first byte
/// is restored. A batch cut after its first byte, a terminal that has gone, a writer that said
/// nothing and a sender that was dropped prove nothing, and are unknown.
pub(super) const fn settlement_of(word: Option<Delivered>) -> PasteSettlement {
    match word {
        Some(Delivered::Complete) => PasteSettlement::Pasted,
        Some(Delivered::Cut { delivered: 0 }) => PasteSettlement::Restored,
        Some(Delivered::Cut { .. } | Delivered::Gone) | None => PasteSettlement::Unknown,
    }
}

/// Bound the writer's reply. Only a complete delivery starts a fresh interval for the hook.
async fn writer_settlement(
    settled: tokio::sync::oneshot::Receiver<Delivered>,
    within: Duration,
) -> PasteSettlement {
    let word = tokio::time::timeout(within, settled)
        .await
        .ok()
        .and_then(std::result::Result::ok);
    let settlement = settlement_of(word);
    if settlement == PasteSettlement::Pasted {
        // Hook signals need the dispatch boundary. This task holds no session or input lock.
        tokio::time::sleep(HOOK_WAIT).await;
    }
    settlement
}

/// Capture the warning once, after the writer and the existing hook interval.
/// A later report carries the same outcome even if the request has closed.
const fn after_hook(settlement: PasteSettlement, open_request: bool) -> PasteSettlement {
    match settlement {
        PasteSettlement::Pasted if open_request => PasteSettlement::PastedWithOpenRequest,
        other => other,
    }
}

/// Return only the outcome and revision the daemon confirmed.
pub(super) const fn answer(
    settlement: PasteSettlement,
    draft_revision: DraftRevision,
) -> std::result::Result<InputPastePathResult, PasteReason> {
    match settlement {
        PasteSettlement::Pasted => Ok(InputPastePathResult {
            outcome: PasteOutcome::Pasted,
            draft_revision,
        }),
        PasteSettlement::PastedWithOpenRequest => Ok(InputPastePathResult {
            outcome: PasteOutcome::PastedWithOpenRequest,
            draft_revision,
        }),
        PasteSettlement::Restored => Ok(InputPastePathResult {
            outcome: PasteOutcome::NotPasted,
            draft_revision,
        }),
        PasteSettlement::Refused => Err(PasteReason::NotPasted),
        PasteSettlement::Unknown => Err(PasteReason::PartMayBePasted),
    }
}

/// Only errors that arise before the writer takes the text prove that nothing was sent.
/// Once a batch enters the queue, the writer's delivery result decides its receipt.
pub(super) fn refused_before_delivery(
    method: kr_protocol::method::Method,
    error: &WorkerError,
) -> bool {
    if method != kr_protocol::method::Method::InputPastePath {
        return false;
    }
    match error {
        WorkerError::Paste(reason) => *reason != PasteReason::PartMayBePasted,
        WorkerError::InvalidArgument(_)
        | WorkerError::PermissionDenied { .. }
        | WorkerError::UnknownAttachment { .. }
        | WorkerError::LeaseLost
        | WorkerError::SessionClosed => true,
        _ => false,
    }
}

/// The refusal for a question about the draft that was not answered.
fn unanswered_draft(error: &crate::broker::BrokerError) -> WorkerError {
    use crate::broker::BrokerError;
    WorkerError::Paste(match error {
        BrokerError::ResourceUnavailable { .. } | BrokerError::UnsupportedCapability { .. } => {
            PasteReason::NotPasted
        }
        _ => PasteReason::FileUnavailable,
    })
}

impl WorkerService {
    /// The program in front of the terminal, as a paste reads it: its product and its foreground
    /// group.
    ///
    /// `group` is the terminal's present foreground group. One that cannot be read is a host that
    /// cannot paste, and that is decided before the program is looked at. The program's name was
    /// settled for a group, and it counts only while that group is still in front.
    ///
    /// # Errors
    ///
    /// Returns [`PasteReason::NotAvailable`] for a group that cannot be read and
    /// [`PasteReason::ProgramInFront`] for a program that is not one this host pastes for.
    pub(super) fn paste_front(&self, group: Option<i32>) -> Result<(SignalAgent, i32)> {
        let group = group.ok_or(WorkerError::Paste(PasteReason::NotAvailable))?;
        match self.application.held_holder() {
            Holder::Program {
                name: Some(name),
                group: held,
            } if held == group => crate::signals::product_of(&name)
                .map(|product| (product, group))
                .ok_or(WorkerError::Paste(PasteReason::ProgramInFront)),
            _ => Err(WorkerError::Paste(PasteReason::ProgramInFront)),
        }
    }

    /// Whether a request of the agent is open: any wait of the session's records, whatever its
    /// lease and whether or not it was attended, or an approval that is pending at any deadline,
    /// claimed or uncertain.
    pub(super) fn paste_request_open(&self) -> bool {
        self.agents.holds_a_wait() || self.broker.approval_open()
    }

    /// Prepares a paste, outside the boundary and holding nothing of this worker: the early reads,
    /// the draft and the claim.
    ///
    /// Everything that can refuse the paste without the daemon is read first, so that a binding is
    /// marked only for a paste that has passed all of it. The claim is last, and the receipt is
    /// read once more immediately before it. A refusal after the claim drops the hold, which
    /// reports the paste as restored: nothing was dispatched.
    ///
    /// One bound covers all of it, from the read of the draft to the claim.
    pub(super) async fn prepare_paste(
        &self,
        pending: &PendingPreparation,
        request: &PasteRequest,
    ) -> Result<PasteClaimed> {
        let params = &request.params;
        let within = pending
            .deadline
            .saturating_duration_since(self.clock.now())
            .min(PREPARATION_BOUND);
        let until = tokio::time::Instant::now() + within;
        let left = || until.saturating_duration_since(tokio::time::Instant::now());
        let foreground = self.runtime.session().foreground_group();
        let (product, group) = self.paste_front(foreground)?;
        if self.paste_request_open() {
            return Err(WorkerError::Paste(PasteReason::RequestOpen));
        }
        let drafts = self.broker.drafts();
        let actor = &pending.caller.actor_id;
        // The place for the report is reserved before the claim, so a report is never refused for
        // room.
        let slot = drafts
            .reserve()
            .ok_or(WorkerError::Paste(PasteReason::NotPasted))?;
        let facts = drafts
            .facts(actor, params.draft_id, left())
            .await
            .map_err(|error| unanswered_draft(&error))?;
        let begin = request.begin(
            &facts,
            &pending.mutation,
            actor,
            product,
            group,
            U64::new(
                kr_ipc::clock::boot_elapsed_ms()
                    .saturating_add(u64::try_from(left().as_millis()).unwrap_or(u64::MAX)),
            ),
        )?;
        let attempt = begin.attempt;
        let accepted = {
            let mut session = self.runtime.session();
            session
                .journal_mut()
                .and_then(|journal| {
                    journal
                        .read(pending.caller.actor_id.clone(), pending.mutation.action_id)
                        .ok()
                        .flatten()
                })
                .is_some_and(|receipt| {
                    receipt.state == kr_protocol::receipt::ReceiptState::Accepted
                })
        };
        if !accepted {
            return Err(WorkerError::PreconditionFailed {
                detail: "the paste was cancelled or revoked while it was prepared".to_owned(),
            });
        }
        let (hold, claim) = drafts
            .begin_paste(actor, slot, begin, left())
            .await
            .map_err(|refused| {
                WorkerError::Paste(match refused {
                    PasteNotClaimed::NoDaemon => PasteReason::NotAvailable,
                    PasteNotClaimed::OtherRelease => PasteReason::NewSessionNeeded,
                    PasteNotClaimed::NoAnswer => PasteReason::NotPasted,
                    PasteNotClaimed::Refused(error) => match error.code {
                        // The daemon's table does not hold the product: the program in front is
                        // not one it pastes for.
                        ErrorCode::UnsupportedCapability => PasteReason::ProgramInFront,
                        ErrorCode::ResourceUnavailable | ErrorCode::StorageUnavailable => {
                            PasteReason::NotPasted
                        }
                        _ => PasteReason::FileUnavailable,
                    },
                })
            })?;
        // The claim is of the file the device named, which has not expired. Whatever refuses it
        // from here drops the hold, and the paste is reported as restored.
        let covers = request.matches_claim(&claim, attempt);
        if !covers || claim.grant.expires_at_ms.get() <= kr_ipc::now_ms().get() {
            return Err(WorkerError::Paste(PasteReason::FileUnavailable));
        }
        let path = PastePath::new(&claim.grant.host_path)?;
        Ok(PasteClaimed {
            hold,
            path,
            product,
            group,
            deadline: None,
        })
    }

    /// Makes the paste's one write inside the boundary, and hands the wait for the writer's word to
    /// the connection.
    ///
    /// The claim is revalidated here, just before the input hold and never inside it: the
    /// connection's ownership of the attachment, the program in front and its group against the
    /// claim's, and every open request of the agent. A refusal here proves that nothing was
    /// written, and reports the paste as refused.
    pub(super) fn paste_at_the_boundary(
        &self,
        session: &mut Session,
        state: &ConnectionState,
        mutation: &MutationRequest,
        caller: &Caller,
        claimed: PasteClaimed,
    ) -> Result<(ParamsValue, AfterEffect)> {
        let PasteClaimed {
            hold,
            path,
            product,
            group,
            deadline,
        } = claimed;
        let written = super::parse::<InputPastePathParams>(&mutation.params).and_then(|params| {
            let deadline = deadline.ok_or_else(|| {
                WorkerError::InvalidArgument(
                    "a paste reached its write without the deadline it was accepted under"
                        .to_owned(),
                )
            })?;
            self.write_paste(
                session,
                state,
                &params,
                caller,
                &path,
                (product, group),
                deadline,
            )
            .map(|settled| (settled, deadline))
        });
        match written {
            Ok((settled, deadline)) => Ok((
                ParamsValue::empty(),
                AfterEffect::Paste(Box::new(PasteWait {
                    hold,
                    settled,
                    deadline,
                })),
            )),
            Err(error) => {
                hold.refused();
                Err(error)
            }
        }
    }

    /// The reads and the write of [`Self::paste_at_the_boundary`]: everything here that fails
    /// proves that no byte was handed to the terminal.
    #[allow(clippy::too_many_arguments)]
    fn write_paste(
        &self,
        session: &mut Session,
        state: &ConnectionState,
        params: &InputPastePathParams,
        caller: &Caller,
        path: &PastePath,
        claimed: (SignalAgent, i32),
        deadline: ContinuousInstant,
    ) -> Result<tokio::sync::oneshot::Receiver<Delivered>> {
        Self::check_attachment(&state.facts, params.attachment_id)?;
        Self::check_owned_session(session.id(), params.session_id)?;
        Self::check_capability(
            session,
            params.attachment_id,
            kr_protocol::attachment::AttachmentCapability::Input,
        )?;
        self.check_authority_deadline(caller, params.attachment_id, params.epoch.get())?;
        // The product and the group are read again and compared with the claim's: a program that
        // took the terminal after the claim is not the one the daemon claimed for.
        if self.paste_front(session.foreground_group())? != claimed {
            return Err(WorkerError::Paste(PasteReason::ProgramInFront));
        }
        if self.paste_request_open() {
            return Err(WorkerError::Paste(PasteReason::RequestOpen));
        }
        // The batch is held to the action's accepted deadline, and to the caller's own authority
        // where that ends sooner, on both clocks it is decided on.
        let left = deadline.saturating_duration_since(self.clock.now());
        let left_ms = u64::try_from(left.as_millis()).unwrap_or(u64::MAX);
        let authority = InputAuthority {
            boot_ms: Some(
                self.shared_clock
                    .boot_elapsed_ms()
                    .saturating_add(left_ms)
                    .min(caller.authority_deadline_boot_ms.unwrap_or(u64::MAX)),
            ),
            utc_ms: Some(
                kr_ipc::now_ms()
                    .get()
                    .saturating_add(left_ms)
                    .min(caller.authority_utc_deadline_ms.unwrap_or(u64::MAX)),
            ),
        };
        let settled = session.paste_path(
            params.attachment_id,
            params.epoch.get(),
            params.next_sequence.get(),
            path,
            authority,
            std::time::Instant::now(),
        )?;
        self.runtime.flush_input();
        Ok(settled)
    }

    /// Waits for the writer's word on one paste, and records the receipt.
    ///
    /// It runs on its own task. The dispatch marker was committed before this was handed over, so
    /// a crash in between leaves the receipt `unknown`, which is exactly what a paste that may be
    /// in the terminal is. The accepted deadline and [`OUTCOME_WAIT`] bound the writer's
    /// answer. A completed write still gets the full hook wait if the deadline passes.
    pub(super) async fn finish_paste(
        self: &std::sync::Arc<Self>,
        pending: PendingPaste,
    ) -> ControlFrame {
        let PendingPaste {
            request_id,
            action_id,
            actor_id,
            wait,
            ..
        } = pending;
        let PasteWait {
            hold,
            settled,
            deadline,
        } = *wait;
        let within = deadline
            .saturating_duration_since(self.clock.now())
            .min(OUTCOME_WAIT);
        let settlement = writer_settlement(settled, within).await;
        let settlement = after_hook(settlement, self.paste_request_open());
        // The daemon is told first. What it committed is what the device is answered with, and
        // then the receipt is settled with that result and no other. A report the daemon did not
        // record now is queued and made again; what the writer said is all that is known until
        // then: a batch cut before its first byte was not written, and anything else may have been.
        let outcome: Result<ParamsValue> =
            match self.broker.drafts().report_paste(hold, settlement).await {
                Ok(committed) => answer(committed.settlement, committed.draft_revision)
                    .map_err(WorkerError::Paste)
                    .and_then(|result| super::encode(&result)),
                Err(_) => Err(WorkerError::Paste(match settlement {
                    PasteSettlement::Restored => PasteReason::NotPasted,
                    PasteSettlement::Pasted
                    | PasteSettlement::PastedWithOpenRequest
                    | PasteSettlement::Refused
                    | PasteSettlement::Unknown => PasteReason::PartMayBePasted,
                })),
            };
        super::off_the_executor(|| self.settle_paste(&actor_id, action_id, outcome.as_ref()));
        super::respond(request_id, outcome)
    }

    /// Records the receipt of a paste that was written outside the boundary.
    ///
    /// The marker is committed before the bytes go, so a failure after it is an outcome nobody can
    /// establish. A refusal that proves nothing was written is recorded as refused.
    fn settle_paste(
        &self,
        actor_id: &ActorId,
        action_id: ActionId,
        outcome: std::result::Result<&ParamsValue, &WorkerError>,
    ) -> Option<kr_protocol::receipt::ReceiptState> {
        let now = kr_ipc::now_ms();
        let mut session = self.runtime.session();
        let journal = session.journal_mut()?;
        let settled = match outcome {
            Ok(value) => {
                let bytes = kr_cbor::encode(value.as_value());
                journal.settle(
                    actor_id.clone(),
                    action_id,
                    kr_protocol::receipt::ReceiptState::Applied,
                    Some(&bytes),
                    None,
                    now,
                )
            }
            Err(error) => journal.settle(
                actor_id.clone(),
                action_id,
                if matches!(error, WorkerError::Paste(PasteReason::NotPasted)) {
                    kr_protocol::receipt::ReceiptState::Refused
                } else {
                    kr_protocol::receipt::ReceiptState::Unknown
                },
                None,
                Some(error.to_protocol_error()),
                now,
            ),
        };
        match &settled {
            Ok(receipt) => Some(receipt.state),
            Err(failure) => {
                session.note_journal_failure(failure);
                None
            }
        }
    }

    /// Records one blocked hook in the paste tests. Test identities replace the process tree.
    /// Shipped workers have no such entry point.
    #[cfg(any(test, all(feature = "testing", feature = "paste-stand-in")))]
    #[must_use]
    pub fn record_wait_during_paste_for_test(&self) -> bool {
        let session_id = self.runtime.session().id();
        Self::record_test_wait(&self.agents, session_id)
    }

    #[cfg(any(test, all(feature = "testing", feature = "paste-stand-in")))]
    fn record_test_wait(
        agents: &crate::signals::Agents,
        session_id: kr_protocol::ids::SessionId,
    ) -> bool {
        use crate::signals::{Arrival, Look, Processes};
        use kr_protocol::identity::{ProcessStartIdentity, ProcessStartSource};
        use kr_protocol::scalars::{Digest256, Nullable};
        use kr_protocol::signal::{AgentSignalSetParams, AgentSignalState};

        struct Parent(ProcessStartIdentity);

        impl Processes for Parent {
            fn parent(&self, _: &ProcessStartIdentity) -> Option<ProcessStartIdentity> {
                Some(self.0.clone())
            }

            fn is_shell(&self, _: &ProcessStartIdentity) -> bool {
                false
            }
        }

        let program = ProcessStartIdentity::new(100, ProcessStartSource::LinuxProcStat, 1000);
        let hook = ProcessStartIdentity::new(101, ProcessStartSource::LinuxProcStat, 1010);
        let params = AgentSignalSetParams {
            session_id,
            agent: SignalAgent::ClaudeCode,
            state: AgentSignalState::Blocked,
            source: Digest256::from_bytes([1; 32]),
            key: Nullable::some(Digest256::from_bytes([2; 32])),
        };
        let arrival = Arrival {
            caller: &hook,
            look: Look::Program(&program),
            product: Some(SignalAgent::ClaudeCode),
            terminal: true,
        };
        agents.signal(&Parent(program.clone()), arrival, &params) && agents.holds_a_wait()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_receipt_counts_only_proven_failures_before_paste_delivery_as_refused() {
        use kr_protocol::method::Method;

        for error in [
            WorkerError::UnknownAttachment {
                attachment: "gone".to_owned(),
            },
            WorkerError::PermissionDenied {
                detail: "expired".to_owned(),
            },
            WorkerError::InvalidArgument("capability".to_owned()),
            WorkerError::LeaseLost,
            WorkerError::SessionClosed,
            WorkerError::Paste(PasteReason::RequestOpen),
        ] {
            assert!(refused_before_delivery(Method::InputPastePath, &error));
            assert!(!refused_before_delivery(Method::InputAcquire, &error));
        }
        for error in [
            WorkerError::Paste(PasteReason::PartMayBePasted),
            WorkerError::JournalUnavailable {
                detail: "uncertain".to_owned(),
            },
        ] {
            assert!(!refused_before_delivery(Method::InputPastePath, &error));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_hook_after_a_slow_delivery_changes_the_paste_result() {
        use std::sync::Arc;

        let notices = Arc::new(crate::notices::SessionNotices::default());
        let agents = crate::signals::Agents::new(
            Arc::clone(&notices),
            Arc::new(kr_ipc::clock::ManualSharedClock::new()),
        );
        let session = kr_protocol::ids::SessionId::new(kr_ipc::new_uuid());
        let (writer, settled) = tokio::sync::oneshot::channel();
        let observe = async {
            let settlement = writer_settlement(settled, OUTCOME_WAIT).await;
            let reported = after_hook(settlement, agents.holds_a_wait());
            assert_eq!(reported, PasteSettlement::PastedWithOpenRequest);
            answer(reported, DraftRevision::new(8))
        };
        let deliver = async {
            // With the clock paused, only the next timer advances it. The hook arrives
            // 750 ms after completion and 1,100 ms after the writer was asked.
            tokio::time::sleep(Duration::from_millis(350)).await;
            writer
                .send(Delivered::Complete)
                .expect("the writer is awaited");
            tokio::time::sleep(Duration::from_millis(750)).await;
            WorkerService::record_test_wait(&agents, session)
        };
        let (result, recorded) = tokio::join!(observe, deliver);
        assert!(recorded);
        assert!(!notices.is_empty());
        assert_eq!(
            result,
            Ok(InputPastePathResult {
                outcome: PasteOutcome::PastedWithOpenRequest,
                draft_revision: DraftRevision::new(8),
            })
        );
    }

    /// A batch the terminal took whole is pasted and one cut before its first byte is restored.
    /// A cut after the first byte, a terminal that has gone, a writer that said nothing and a
    /// sender that was dropped are none of those: they prove nothing, and are unknown.
    #[test]
    fn a_cut_or_a_dropped_batch_is_never_pasted() {
        assert_eq!(
            settlement_of(Some(Delivered::Complete)),
            PasteSettlement::Pasted
        );
        assert_eq!(
            settlement_of(Some(Delivered::Cut { delivered: 0 })),
            PasteSettlement::Restored
        );
        for word in [
            Some(Delivered::Cut { delivered: 1 }),
            Some(Delivered::Cut { delivered: 4096 }),
            Some(Delivered::Gone),
            None,
        ] {
            assert_eq!(settlement_of(word), PasteSettlement::Unknown);
        }
    }

    /// The device is answered with what the daemon committed: a paste that the terminal took
    /// whole, with the words of an open request where one was open, and a paste that was not made,
    /// both with the draft's revision. A refusal that proves nothing was written says so, and a
    /// settlement nobody can establish says part of the path can be in the terminal.
    #[test]
    fn the_answer_is_what_the_daemon_committed_in_the_closed_words() {
        let revision = DraftRevision::new(8);
        let said = |settlement, open| answer(after_hook(settlement, open), revision);
        assert_eq!(
            said(PasteSettlement::Pasted, false),
            Ok(InputPastePathResult {
                outcome: PasteOutcome::Pasted,
                draft_revision: revision
            })
        );
        assert_eq!(
            said(PasteSettlement::Pasted, true),
            Ok(InputPastePathResult {
                outcome: PasteOutcome::PastedWithOpenRequest,
                draft_revision: revision
            })
        );
        for open in [false, true] {
            assert_eq!(
                said(PasteSettlement::Restored, open),
                Ok(InputPastePathResult {
                    outcome: PasteOutcome::NotPasted,
                    draft_revision: revision
                })
            );
            assert_eq!(
                said(PasteSettlement::Refused, open),
                Err(PasteReason::NotPasted)
            );
            assert_eq!(
                said(PasteSettlement::Unknown, open),
                Err(PasteReason::PartMayBePasted)
            );
        }
    }

    /// The path stands in no answer: the result of the method is its outcome and the draft's
    /// revision, which this destructuring names without a rest pattern, so that a member that
    /// could hold a path does not compile.
    #[test]
    fn the_path_stands_in_no_answer_to_a_device() {
        let Ok(InputPastePathResult {
            outcome,
            draft_revision,
        }) = answer(PasteSettlement::Pasted, DraftRevision::new(1))
        else {
            panic!("a pasted settlement is an answer");
        };
        assert_eq!(outcome, PasteOutcome::Pasted);
        assert_eq!(draft_revision, DraftRevision::new(1));
        let words = [
            PasteReason::NotPasted.words(),
            PasteReason::PartMayBePasted.words(),
        ];
        for word in words {
            assert!(!word.contains('/'), "{word}");
        }
    }

    /// Every refusal the handler makes is the closed words of its reason, under that reason's
    /// code, and nothing else: the error's message is what a device shows.
    #[test]
    fn every_refusal_of_the_handler_is_its_closed_words_under_its_code() {
        for reason in PasteReason::ALL {
            let error = WorkerError::Paste(reason).to_protocol_error();
            assert_eq!(error.message, reason.words(), "{reason:?}");
            assert_eq!(error.code, reason.code(), "{reason:?}");
        }
    }

    /// A draft the daemon could not be asked about says that nothing was pasted, and any other
    /// refusal of the question says the file cannot be pasted.
    #[test]
    fn a_draft_nobody_could_be_asked_about_is_not_pasted_and_any_other_refusal_is_the_file() {
        use crate::broker::BrokerError;
        let reason = |error: BrokerError| match unanswered_draft(&error) {
            WorkerError::Paste(reason) => reason,
            other => panic!("not a paste refusal: {other}"),
        };
        assert_eq!(
            reason(BrokerError::ResourceUnavailable {
                detail: "down".to_owned()
            }),
            PasteReason::NotPasted
        );
        assert_eq!(
            reason(BrokerError::UnsupportedCapability {
                detail: "no daemon".to_owned()
            }),
            PasteReason::NotPasted
        );
        assert_eq!(
            reason(BrokerError::PreconditionFailed {
                detail: "gone".to_owned()
            }),
            PasteReason::FileUnavailable
        );
    }

    fn shown() -> (
        PasteRequest,
        MutationRequest,
        kr_protocol::insertion::DraftFacts,
    ) {
        use kr_protocol::envelope::ActionTarget;
        use kr_protocol::ids::{
            ActionWindowId, AttachmentId, DraftId, EnvironmentId, InputLeaseEpoch, InputSequence,
            SessionEpoch, SessionId, TransferId,
        };
        use kr_protocol::insertion::{BindingFacts, DraftFacts};
        use kr_protocol::method::{Method, MethodVersion};
        use kr_protocol::scalars::{Digest256, DurationMs, Nullable, Uuid};
        use kr_protocol::transfer::{DraftState, InsertionMethod, InsertionState};
        let params = InputPastePathParams {
            session_id: SessionId::new(Uuid::from_bytes([1; 16])),
            attachment_id: AttachmentId::new(Uuid::from_bytes([2; 16])),
            epoch: InputLeaseEpoch::new(3),
            next_sequence: InputSequence::new(13),
            draft_id: DraftId::new(Uuid::from_bytes([4; 16])),
            transfer_id: TransferId::new(Uuid::from_bytes([5; 16])),
            shown_revision: DraftRevision::new(9_007_199_254_740_995),
            binding_occurrence: DraftRevision::new(9_007_199_254_740_993),
        };
        let mutation = MutationRequest {
            request_id: RequestId::new(7),
            action_id: ActionId::new(Uuid::from_bytes([8; 16])),
            method: Method::InputPastePath.into(),
            method_version: MethodVersion::V1,
            grant_id: Nullable::null(),
            action_window_id: ActionWindowId::new("fixture").unwrap(),
            requested_ttl_ms: DurationMs::new(30_000),
            target: ActionTarget {
                environment_id: EnvironmentId::new(Uuid::from_bytes([9; 16])),
                session_id: Nullable::some(params.session_id),
                session_epoch: Nullable::some(SessionEpoch::V1),
                application_instance_id: Nullable::null(),
                agent_binding_revision: Nullable::null(),
            },
            expected: ParamsValue::empty(),
            params: ParamsValue::from_typed(&params).unwrap(),
        };
        let facts = DraftFacts {
            draft_id: params.draft_id,
            revision: params.shown_revision,
            state: DraftState::Open,
            session_id: Nullable::some(params.session_id),
            application_instance_id: Nullable::null(),
            bindings: vec![BindingFacts {
                transfer_id: params.transfer_id,
                attempt: U64::new(1),
                insertion_method: InsertionMethod::ManualTerminalWorkflow,
                state: InsertionState::Recorded,
                media_type: "image/png".to_owned(),
                byte_len: U64::new(64),
                content_digest: Digest256::from_bytes([7; 32]),
                external_destination: Nullable::null(),
            }],
        };
        (PasteRequest { params }, mutation, facts)
    }

    #[test]
    fn settlement_selects_only_a_controller_that_offered_the_capability() {
        use kr_protocol::local::LocalClientKind;
        use kr_protocol::scalars::CanonicalSet;
        let mut offered = CanonicalSet::new();
        assert!(selected_capability(LocalClientKind::Controller, &offered).is_none());
        let capability =
            kr_protocol::ids::CapabilityId::new(kr_protocol::paste::PASTE_SETTLEMENT_CAPABILITY)
                .unwrap();
        offered.insert(capability.clone());
        assert_eq!(
            selected_capability(LocalClientKind::Controller, &offered),
            Some(capability)
        );
        for client in [
            LocalClientKind::App,
            LocalClientKind::Cli,
            LocalClientKind::Worker,
        ] {
            assert!(selected_capability(client, &offered).is_none());
        }
    }

    #[test]
    fn settlement_uses_the_displayed_guards_and_the_signed_frame() {
        let (request, mutation, facts) = shown();
        let actor = ActorId::new("local:fixture").unwrap();
        let before = kr_cbor::to_canonical_vec(&mutation).unwrap();
        let claim = request
            .begin(
                &facts,
                &mutation,
                &actor,
                SignalAgent::ClaudeCode,
                42,
                U64::new(21),
            )
            .unwrap();
        assert_eq!(claim.shown_revision, request.params.shown_revision);
        assert_eq!(claim.binding_occurrence, request.params.binding_occurrence);
        assert_eq!(claim.attempt, U64::new(1));
        assert_eq!(claim.action_id, mutation.action_id);
        assert_eq!(claim.draft_id, request.params.draft_id);
        assert_eq!(claim.transfer_id, request.params.transfer_id);
        assert_eq!(
            claim.payload_digest,
            kr_protocol::digest::mutation_digest(&mutation, &actor).unwrap()
        );
        assert_eq!(before, kr_cbor::to_canonical_vec(&mutation).unwrap());
        for change_revision in [true, false] {
            let mut changed = request.params.clone();
            if change_revision {
                changed.shown_revision = DraftRevision::new(12);
            } else {
                changed.binding_occurrence = DraftRevision::new(2);
            }
            let mut altered = mutation.clone();
            altered.params = ParamsValue::from_typed(&changed).unwrap();
            assert_ne!(
                claim.payload_digest,
                kr_protocol::digest::mutation_digest(&altered, &actor).unwrap()
            );
        }
    }

    #[test]
    fn settlement_refuses_a_later_draft_even_when_the_ordinal_is_reused() {
        use kr_protocol::transfer::InsertionState;
        let (request, mutation, facts) = shown();
        let actor = ActorId::new("local:fixture").unwrap();
        let claim = |observed: &kr_protocol::insertion::DraftFacts| {
            request.begin(
                observed,
                &mutation,
                &actor,
                SignalAgent::ClaudeCode,
                42,
                U64::new(21),
            )
        };
        for attempt in [1, 2] {
            let mut later = facts.clone();
            later.revision = DraftRevision::new(facts.revision.get() + 3);
            later.bindings[0].attempt = U64::new(attempt);
            assert!(matches!(
                claim(&later),
                Err(WorkerError::Paste(PasteReason::FileUnavailable))
            ));
        }
        let mut changed = facts.clone();
        changed.bindings[0].state = InsertionState::Inserting;
        assert!(claim(&changed).is_err());
        changed.bindings.clear();
        assert!(claim(&changed).is_err());
        let mut repeated = facts.clone();
        repeated.bindings.push(facts.bindings[0].clone());
        assert!(claim(&repeated).is_err());
        let mut elsewhere = facts.clone();
        elsewhere.session_id = kr_protocol::scalars::Nullable::null();
        assert!(claim(&elsewhere).is_err());
        let mut impossible = facts.clone();
        impossible.revision = DraftRevision::new(2);
        let mut early = request.params.clone();
        early.shown_revision = impossible.revision;
        assert!(
            PasteRequest { params: early }
                .begin(
                    &impossible,
                    &mutation,
                    &actor,
                    SignalAgent::ClaudeCode,
                    42,
                    U64::new(21)
                )
                .is_err()
        );
        assert!(claim(&facts).is_ok());
    }

    #[test]
    fn settlement_keeps_the_warning_after_the_hook_and_withholds_it_in_private_receipts() {
        use crate::journal::{Journal, Submission};
        use kr_protocol::receipt::ReceiptState;
        use kr_protocol::scalars::TimestampMs;
        let (_, mutation, _) = shown();
        let actor = ActorId::new("local:fixture").unwrap();
        let digest = kr_protocol::digest::mutation_digest(&mutation, &actor).unwrap();
        let settlement = after_hook(PasteSettlement::Pasted, true);
        assert_eq!(settlement, PasteSettlement::PastedWithOpenRequest);
        let result = answer(settlement, DraftRevision::new(9_007_199_254_740_997)).unwrap();
        assert_eq!(result.outcome, PasteOutcome::PastedWithOpenRequest);
        let encoded = kr_cbor::to_canonical_vec(&result).unwrap();
        for private in [false, true] {
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("receipt.db");
            let mut journal = Journal::open(&path).unwrap();
            let now = kr_ipc::now_ms();
            if private {
                journal.record_privacy(1, true, now).unwrap();
            }
            journal
                .accept(&Submission {
                    actor_id: actor.clone(),
                    action_id: mutation.action_id,
                    method: mutation.method.clone(),
                    method_version: mutation.method_version,
                    payload_digest: digest,
                    subject_digest: kr_protocol::action::subject_digest(&mutation).unwrap(),
                    intent: kr_cbor::to_canonical_vec(&mutation).unwrap(),
                    accepted_deadline_ms: Some(TimestampMs::new(now.get() + 30_000)),
                    now_ms: now,
                })
                .unwrap();
            journal
                .mark_dispatching(actor.clone(), mutation.action_id, now)
                .unwrap();
            journal
                .settle(
                    actor.clone(),
                    mutation.action_id,
                    ReceiptState::Applied,
                    Some(&encoded),
                    None,
                    now,
                )
                .unwrap();
            drop(journal);
            let journal = Journal::open(&path).unwrap();
            let receipt = journal
                .read(actor.clone(), mutation.action_id)
                .unwrap()
                .unwrap();
            assert_eq!(receipt.state, ReceiptState::Applied);
            assert_eq!(receipt.payload_digest, digest);
            let kept = journal.read_result(&actor, mutation.action_id).unwrap();
            assert_eq!(kept.as_deref(), (!private).then_some(encoded.as_slice()));
        }
    }

    #[test]
    fn settlement_requires_the_claim_to_cover_the_selected_file_and_session() {
        use kr_protocol::ids::{EnvironmentId, GrantId, TransferId};
        use kr_protocol::insertion::InsertionClaim;
        use kr_protocol::scalars::{TimestampMs, Uuid};
        use kr_protocol::transfer::{AttachmentReadGrant, InsertionMethod, InsertionState};
        let (request, _, mut facts) = shown();
        facts.revision = DraftRevision::new(facts.revision.get() + 1);
        facts.bindings[0].state = InsertionState::Inserting;
        let attempt = facts.bindings[0].attempt;
        let original = InsertionClaim {
            facts,
            grant: AttachmentReadGrant {
                grant_id: GrantId::new(Uuid::from_bytes([10; 16])),
                environment_id: EnvironmentId::new(Uuid::from_bytes([9; 16])),
                transfer_id: request.params.transfer_id,
                insertion_method: InsertionMethod::ManualTerminalWorkflow,
                host_path: String::new(),
                expires_at_ms: TimestampMs::new(1),
            },
        };
        assert!(request.matches_claim(&original, attempt));
        assert!(!request.matches_claim(&original, U64::new(2)));
        let mut other = original.clone();
        other.facts.session_id.0 = None;
        assert!(!request.matches_claim(&other, attempt));
        let mut other = original.clone();
        other.grant.transfer_id = TransferId::new(Uuid::from_bytes([11; 16]));
        assert!(!request.matches_claim(&other, attempt));
        let mut other = original;
        other.facts.revision = request.params.shown_revision;
        assert!(!request.matches_claim(&other, attempt));
    }
}
