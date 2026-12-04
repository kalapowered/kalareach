//! What the receipt of an answer to an approval request reads, after each frame of the agent and
//! each reading of the clock.

use std::time::Duration;

use kr_plugin_sdk::acp::AcpDialect;
use kr_protocol::receipt::ReceiptState;
use kr_transport::clock::ContinuousInstant;

use crate::acp::approval::Decision;

/// How long after the dispatch an answer that nothing has confirmed stops waiting.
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
#[derive(Debug)]
pub struct AnswerReceipt {
    state: ReceiptState,
}

impl AnswerReceipt {
    /// The receipt of an answer of a person, made at the dispatch of the answer, at
    /// `dispatched_at`: it reads `dispatching`.
    #[must_use]
    pub fn new(
        _dialect: AcpDialect,
        _decision: Decision,
        _dispatched_at: ContinuousInstant,
    ) -> Self {
        Self {
            state: ReceiptState::Dispatching,
        }
    }

    /// What the receipt reads now.
    #[must_use]
    pub fn state(&self) -> ReceiptState {
        self.state
    }

    /// The worker sent `session/cancel` after this answer was dispatched.
    pub fn cancel_sent(&mut self) {}

    /// An update of this answer's call arrived with `status`.
    #[must_use]
    pub fn call_updated(
        &mut self,
        _status: ToolStatus,
        _now: ContinuousInstant,
    ) -> Option<ReceiptState> {
        None
    }

    /// The agent sent its next approval request.
    #[must_use]
    pub fn next_request(&mut self, _now: ContinuousInstant) -> Option<ReceiptState> {
        None
    }

    /// The agent replied to a prompt of ours.
    #[must_use]
    pub fn prompt_replied(&mut self, _now: ContinuousInstant) -> Option<ReceiptState> {
        None
    }

    /// The agent ended.
    #[must_use]
    pub fn agent_ended(&mut self) -> Option<ReceiptState> {
        None
    }

    /// Time passed: the clock now reads `now`.
    #[must_use]
    pub fn clock_reached(&mut self, _now: ContinuousInstant) -> Option<ReceiptState> {
        None
    }
}
