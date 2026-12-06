//! The window after a cancel: until when an approval request is answered `cancelled`.
//!
//! After the worker sends `session/cancel`, an agent can still send approval requests of the turn the
//! person ended. Gemini runs the rest of a model reply's tool calls with no abort check, and Qoder
//! can send the request of a turn it has not finished aborting. The worker cannot tell such a request
//! from one of a later turn, so the caller applies this rule: while the window is open, it answers
//! every request that arrives, and every one that is pending at the cancel, `cancelled` and shows
//! none of them.
//!
//! | Dialect | The window opens | It closes at the first of |
//! | --- | --- | --- |
//! | Gemini | at a cancel sent while a prompt of ours is in flight | the reply to that prompt; the agent's end |
//! | Qoder | at every cancel | the dispatch of our next prompt; [`QODER_WINDOW`] after the cancel; the agent's end |
//!
//! This module only says whether the window is open. What is answered, the notice that goes with it,
//! the receipts and the queue are not here. It reads no clock and takes no input about the agent's
//! traffic, so the agent's silence closes nothing. A question changes nothing: a question with an
//! earlier reading can be answered "open" after one with a later reading was answered "closed".
//!
//! # What the caller keeps
//!
//! The module cannot see the order of its calls, so the caller keeps it:
//! - one value for each run of an agent, and a new value for a new run;
//! - every reading from one clock, the service's;
//! - each event reported in the order it happens, at the point its call names.

use std::time::Duration;

use kr_plugin_sdk::acp::AcpDialect;
use kr_transport::clock::ContinuousInstant;

/// How long a Qoder window stays open when nothing closes it sooner.
pub const QODER_WINDOW: Duration = Duration::from_secs(30);

/// The window after a cancel, for one run of one agent. It belongs to a dialect, so it has no
/// default.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CancelWindow {
    dialect: AcpDialect,
    /// The reading of the latest cancel that opened a window no event has closed.
    cancelled_at: Option<ContinuousInstant>,
}

impl CancelWindow {
    /// A window for an agent of `dialect`, with none open.
    #[must_use]
    pub fn new(dialect: AcpDialect) -> Self {
        Self {
            dialect,
            cancelled_at: None,
        }
    }

    /// The worker sent `session/cancel` at `now`; `prompt_in_flight` says whether a prompt of ours
    /// was in flight then. Call it right after [`Core::cancel`](super::core::Core::cancel) returns
    /// `Ok`, before the core takes another line, and where the core cancels by itself, only when a
    /// frame was written.
    ///
    /// A Qoder cancel always opens the window, because Qoder can run a turn of its own. A Gemini
    /// cancel opens it only with a prompt in flight: with none, Gemini runs no turn and there is no
    /// request to catch, and a window opened then would close only at the reply to the person's next
    /// prompt, so every approval of that prompt would be answered `cancelled`. A cancel never closes
    /// a window. A Qoder window keeps the later of the reading it holds and `now`, so a cancel
    /// never shortens it.
    pub fn open(&mut self, now: ContinuousInstant, prompt_in_flight: bool) {
        if self.dialect == AcpDialect::Gemini && !prompt_in_flight {
            return;
        }
        self.cancelled_at = self.cancelled_at.max(Some(now));
    }

    /// The worker dispatched a prompt. Call it right after [`Core::submit`](super::core::Core::submit)
    /// returns `Ok`, never later when the frame is written. A prompt dispatched before a cancel
    /// leaves no trace in the window that cancel opens.
    ///
    /// This closes a Qoder window and leaves a Gemini window as it is: the core refuses a prompt
    /// while one is in flight, so no dispatch comes while a Gemini window is open.
    pub fn prompt_dispatched(&mut self) {
        if self.dialect == AcpDialect::Qoder {
            self.cancelled_at = None;
        }
    }

    /// The agent replied to a prompt of ours. Call it at each
    /// [`Event::PromptReply`](super::core::Event::PromptReply).
    ///
    /// This closes a Gemini window. A Qoder window stays open, because Qoder answers a prompt that
    /// waits in its queue `cancelled` at once, before the turn it waits behind has ended.
    pub fn prompt_replied(&mut self) {
        if self.dialect == AcpDialect::Gemini {
            self.cancelled_at = None;
        }
    }

    /// The agent ended. Call it at the [`Event::Ended`](super::core::Event::Ended). This closes
    /// the window of either dialect.
    pub fn agent_ended(&mut self) {
        self.cancelled_at = None;
    }

    /// Whether an approval request that arrives at `now`, or one that is pending, is answered
    /// `cancelled`. Ask it at the cancel for every approval pending then, and at each approval
    /// that arrives.
    ///
    /// A Gemini window has no time limit. A Qoder window is open while less than [`QODER_WINDOW`]
    /// has passed since the cancel, and a reading before the cancel counts as no time passed.
    #[must_use]
    pub fn is_open(&self, now: ContinuousInstant) -> bool {
        match (self.dialect, self.cancelled_at) {
            (_, None) => false,
            (AcpDialect::Gemini, Some(_)) => true,
            (AcpDialect::Qoder, Some(at)) => now.saturating_duration_since(at) < QODER_WINDOW,
        }
    }
}
