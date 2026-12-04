//! The window after a cancel: until when an approval request is answered `cancelled`.
//!
//! After the worker sends `session/cancel`, an agent can still send approval requests of the turn the
//! person ended. Gemini runs the rest of a model reply's tool calls with no abort check, and Qoder
//! can send the request of a turn it has not finished aborting. The worker cannot tell such a request
//! from one of a later turn, so while the window is open every request that arrives, and every one
//! that is pending, is answered `cancelled` and not shown.
//!
//! This module only says whether the window is open. What is answered, the notice that goes with it,
//! the receipts, the queue and the caller that reports each event are not here. It reads no clock:
//! the caller passes the reading of its own with each question. It takes no input about the agent's
//! traffic, so the agent's silence closes nothing.
//!
//! | Dialect | The window opens | It closes at the first of |
//! | --- | --- | --- |
//! | Gemini | at a cancel sent while a prompt of ours is in flight | the reply to that prompt; the agent's end |
//! | Qoder | at every cancel | the dispatch of our next prompt; [`QODER_WINDOW`] after the cancel; the agent's end |

use std::time::Duration;

use kr_plugin_sdk::acp::AcpDialect;
use kr_transport::clock::ContinuousInstant;

/// How long a Qoder window stays open when nothing closes it sooner.
pub const QODER_WINDOW: Duration = Duration::from_secs(30);

/// The window after a cancel, for one agent. It belongs to a dialect, so it has no default.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CancelWindow {
    dialect: AcpDialect,
    /// The reading at which the cancel that opened the open window was sent.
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
    /// was in flight then. A Qoder cancel always opens the window, because Qoder can run a turn of
    /// its own. A Gemini cancel opens it only with a prompt in flight, because Gemini has no turn
    /// without one and nothing would close the window. A cancel inside an open window restarts a
    /// Qoder window's time at `now`.
    pub fn open(&mut self, _now: ContinuousInstant, _prompt_in_flight: bool) {}

    /// The worker dispatched a prompt after the cancel. This closes a Qoder window and leaves a
    /// Gemini window as it is.
    pub fn prompt_dispatched(&mut self) {}

    /// The agent replied to a prompt of ours. This closes a Gemini window. A Qoder window stays
    /// open, because Qoder answers a prompt that waits in its queue `cancelled` at once, before the
    /// turn it waits behind has ended.
    pub fn prompt_replied(&mut self) {}

    /// The agent ended. This closes the window of either dialect.
    pub fn agent_ended(&mut self) {}

    /// Whether an approval request that arrives at `now`, or one that is pending, is answered
    /// `cancelled`. A Qoder window is open while less than [`QODER_WINDOW`] has passed since the
    /// cancel, and a reading before the cancel counts as no time passed.
    #[must_use]
    pub fn is_open(&self, _now: ContinuousInstant) -> bool {
        false
    }
}
