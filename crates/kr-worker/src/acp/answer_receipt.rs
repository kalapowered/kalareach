//! What the receipt of an answer to an approval request reads, after each frame of the agent and
//! each reading of the clock.
//!
//! The receipt belongs to the answer of a person. It is made once, at the dispatch of the answer,
//! and then reads `dispatching`. It becomes `applied` only on evidence that the agent used the
//! answer, and the evidence differs by agent and by decision:
//!
//! - An update of the answer's call that shows the call ran, `in_progress` or `completed`, is
//!   evidence for an allow, for both agents, whenever it arrives, before or after a cancel. A
//!   declined call is never applied by an update.
//! - For Gemini, which runs one call at a time and waits for each permission, the agent's next
//!   approval request and its reply to a prompt are evidence for an allow and for a decline, when
//!   no cancel was sent after the dispatch.
//! - For Qoder the next request and the reply are never evidence, whether or not a cancel was
//!   sent, and a decline has no evidence at all.
//!
//! An answer with no evidence never becomes `applied` by waiting, and never stays `dispatching`
//! for ever. It becomes `unknown` at the first of: a terminal result of its call, the reply to a
//! prompt when that reply is no evidence, the agent's end, and [`ANSWER_DEADLINE`] after the
//! dispatch. Time alone proves nothing about the agent's turn. A later update that shows an
//! allowed call ran moves `unknown` to `applied`, unless the receipt saw a failed or cancelled
//! update of the call or the agent's end: those make the receipt final, and an update after them
//! changes nothing. Nothing else moves `unknown`, and nothing moves `applied`.
//!
//! The module owns only this rule. It reads no clock, keeps no timer, matches no frame to an
//! answer, reads no frame, writes no receipt and deletes no source bytes; it holds no call id, no
//! prompt id and no text. A call that changes the state returns `Some(state)` with the state the
//! receipt has at the END of the call, and a call that changes nothing returns `None`; the owner
//! writes the receipt and deletes the answer's source bytes on each `Some`. A call that carries a
//! reading applies the deadline first and then judges the event, so it returns only the state it
//! ends in: an allow's update that comes after the deadline, with no call of
//! [`AnswerReceipt::clock_reached`] before it, returns `Some(Applied)` and the owner never sees
//! `unknown` first.
//!
//! # What the owner keeps
//!
//! The module cannot see a wrong order, so the owner keeps it:
//!
//! - one [`AnswerReceipt`] for each answer, and for one agent run;
//! - every reading comes from one clock, the service's, and never from the time of the last line
//!   that the [`Core`](crate::acp::core::Core) read;
//! - the calls come in the order of the events;
//! - each call has one call point: [`AnswerReceipt::new`] right after
//!   [`Core::decide`](crate::acp::core::Core::decide) returns `Ok`;
//!   [`AnswerReceipt::call_updated`] for each tool-call
//!   [`Event::Update`](crate::acp::core::Event::Update) of the answer's call, whose status is one
//!   of the four of [`ToolStatus`] (any other status word is no event);
//!   [`AnswerReceipt::next_request`] for each
//!   [`Event::Approval`](crate::acp::core::Event::Approval);
//!   [`AnswerReceipt::prompt_replied`] for each
//!   [`Event::PromptReply`](crate::acp::core::Event::PromptReply);
//!   [`AnswerReceipt::agent_ended`] at [`Event::Ended`](crate::acp::core::Event::Ended);
//!   [`AnswerReceipt::cancel_sent`] when [`Core::cancel`](crate::acp::core::Core::cancel) wrote a
//!   cancel; and [`AnswerReceipt::clock_reached`] from a timer that fires [`ANSWER_DEADLINE`]
//!   after the dispatch, and again while the call gives `None` and the receipt still reads
//!   `dispatching`;
//! - one exception to those call points: the [`Core`](crate::acp::core::Core) answers some approval
//!   requests itself, with a cancelled answer and no
//!   [`Event::Approval`](crate::acp::core::Event::Approval): one that is too large to read (it
//!   also sends a cancel of its own), one that is too large to keep, and one that offers no option
//!   the client can answer. For Gemini each of these is also a next request. A caller that keeps
//!   only the call points above never sees them, so a receipt that such a request would have
//!   applied can read `unknown`. The owner gives [`AnswerReceipt::next_request`] to every receipt
//!   that still reads `dispatching` for each of them, and then, for the one that sends a cancel,
//!   [`AnswerReceipt::cancel_sent`].

use std::time::Duration;

use kr_plugin_sdk::acp::AcpDialect;
use kr_protocol::receipt::ReceiptState;
use kr_transport::clock::ContinuousInstant;

use crate::acp::approval::Decision;

/// How long after the dispatch an answer with no evidence stops waiting and reads `unknown`.
pub const ANSWER_DEADLINE: Duration = Duration::from_secs(300);

/// The status of a tool call, as an update of the agent reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolStatus {
    /// The call is running.
    InProgress,
    /// The call is over and succeeded.
    Completed,
    /// The call is over and failed.
    Failed,
    /// The call is over and was cancelled.
    Cancelled,
}

/// The receipt of one answer of a person to one approval request.
///
/// One value serves one answer and one agent run. A call that carries a reading applies the
/// deadline first and returns only the state the receipt ends in, so a caller must not expect
/// `unknown` before `applied`. The module's documentation says what the owner keeps.
#[derive(Debug)]
pub struct AnswerReceipt {
    dialect: AcpDialect,
    decision: Decision,
    dispatched_at: ContinuousInstant,
    cancelled: bool,
    over: bool,
    state: ReceiptState,
}

impl AnswerReceipt {
    /// The receipt of an answer of a person, made at the dispatch of the answer, at
    /// `dispatched_at`: it reads `dispatching`. `Accept` is an allow and `Decline` is a decline.
    #[must_use]
    pub fn new(dialect: AcpDialect, decision: Decision, dispatched_at: ContinuousInstant) -> Self {
        Self {
            dialect,
            decision,
            dispatched_at,
            cancelled: false,
            over: false,
            state: ReceiptState::Dispatching,
        }
    }

    /// What the receipt reads now: `dispatching`, `applied` or `unknown`.
    #[must_use]
    pub fn state(&self) -> ReceiptState {
        self.state
    }

    /// The worker sent `session/cancel` after this answer was dispatched. It changes no state: a
    /// Gemini receipt that still waits stops taking the next request and the reply as evidence,
    /// and a Qoder receipt is not changed at all.
    pub fn cancel_sent(&mut self) {
        self.cancelled = true;
    }

    /// An update of this answer's call arrived with `status`, read at `now`. The call applies the
    /// deadline first and returns only the state the receipt ends in. A failed or cancelled update
    /// makes the receipt final: an update after it, or after the agent's end, changes nothing.
    #[must_use]
    pub fn call_updated(
        &mut self,
        status: ToolStatus,
        now: ContinuousInstant,
    ) -> Option<ReceiptState> {
        let before = self.state;
        self.apply_deadline(now);
        let shows_the_call_ran = self.decision == Decision::Accept
            && matches!(status, ToolStatus::InProgress | ToolStatus::Completed);
        match self.state {
            ReceiptState::Dispatching | ReceiptState::Unknown
                if shows_the_call_ran && !self.over =>
            {
                self.state = ReceiptState::Applied;
            }
            ReceiptState::Dispatching if status != ToolStatus::InProgress => {
                self.state = ReceiptState::Unknown;
            }
            _ => {}
        }
        if matches!(status, ToolStatus::Failed | ToolStatus::Cancelled) {
            self.over = true;
        }
        self.changed_from(before)
    }

    /// The agent sent its next approval request, read at `now`. The call applies the deadline first
    /// and returns only the state the receipt ends in.
    #[must_use]
    pub fn next_request(&mut self, now: ContinuousInstant) -> Option<ReceiptState> {
        let before = self.state;
        self.apply_deadline(now);
        if self.state == ReceiptState::Dispatching && self.frames_confirm() {
            self.state = ReceiptState::Applied;
        }
        self.changed_from(before)
    }

    /// The agent replied to a prompt of ours, read at `now`. A reply that is no evidence ends the
    /// wait with `unknown`. The call applies the deadline first and returns only the state the
    /// receipt ends in.
    #[must_use]
    pub fn prompt_replied(&mut self, now: ContinuousInstant) -> Option<ReceiptState> {
        let before = self.state;
        self.apply_deadline(now);
        if self.state == ReceiptState::Dispatching {
            self.state = if self.frames_confirm() {
                ReceiptState::Applied
            } else {
                ReceiptState::Unknown
            };
        }
        self.changed_from(before)
    }

    /// The agent ended. The receipt becomes final: an update of the call after it changes nothing.
    /// The call needs no reading, because the end gives `unknown` with or without the deadline.
    #[must_use]
    pub fn agent_ended(&mut self) -> Option<ReceiptState> {
        let before = self.state;
        self.over = true;
        if self.state == ReceiptState::Dispatching {
            self.state = ReceiptState::Unknown;
        }
        self.changed_from(before)
    }

    /// Time passed: the clock now reads `now`. Only the deadline acts, and the call returns the
    /// state the receipt ends in.
    #[must_use]
    pub fn clock_reached(&mut self, now: ContinuousInstant) -> Option<ReceiptState> {
        let before = self.state;
        self.apply_deadline(now);
        self.changed_from(before)
    }

    /// A receipt that still waits and was dispatched [`ANSWER_DEADLINE`] ago or longer reads
    /// `unknown`. A reading from before the dispatch counts as no time passed.
    fn apply_deadline(&mut self, now: ContinuousInstant) {
        let waited = now.saturating_duration_since(self.dispatched_at);
        if self.state == ReceiptState::Dispatching && waited >= ANSWER_DEADLINE {
            self.state = ReceiptState::Unknown;
        }
    }

    /// Whether the agent's next request and its reply to a prompt are evidence: for Gemini only,
    /// and only when no cancel was sent after the dispatch.
    fn frames_confirm(&self) -> bool {
        self.dialect == AcpDialect::Gemini && !self.cancelled
    }

    fn changed_from(&self, before: ReceiptState) -> Option<ReceiptState> {
        (self.state != before).then_some(self.state)
    }
}
