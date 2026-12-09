//! `session.glance`: what each of several sessions is doing, as states and times and no words.
//!
//! A phone's list shows at a glance which session needs a person. The host answers from what its
//! workers already know about each session: the signals an agent sent, the turn it is running, the
//! approvals and questions it waits on. The answer carries no folder, title, program name, prompt or
//! agent text; it carries a state, how long the state has stood and how long it may still stand.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::ids::SessionId;
use crate::scalars::{DurationMs, Nullable};

/// The most sessions one `session.glance` call names.
pub const MAX_GLANCE_SESSIONS: usize = 64;

/// Parameters of `session.glance`.
///
/// A call names one to [`MAX_GLANCE_SESSIONS`] sessions and none twice; any other list is refused as
/// an invalid argument. The host passes a session's own worker the same parameters with that one
/// session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionGlanceParams {
    /// The sessions to read, in the order the answer lists them.
    pub session_ids: Vec<SessionId>,
}

/// What a session is doing, as far as the host can tell.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GlanceState {
    /// An agent of the session is at work: it holds a running turn or signalled work inside its
    /// lease, and nothing waits on a person.
    Working,
    /// The session waits on a person: an approval, a question, or a wait an agent set that has not
    /// ended.
    NeedsYou,
    /// The newest fact about the session is a completed run, and nothing has begun since.
    Done,
    /// The host has no evidence that any state stands. It never means that the session is idle.
    #[serde(rename = "none")]
    Nothing,
    /// The host could not read this session's state now, or an earlier reader meets a state that a
    /// later host names: it reads as this one.
    #[serde(other)]
    NotAvailable,
}

/// One session's glance.
///
/// Read-only metadata: a member added later is explicitly optional, and a reader whose schema
/// predates it ignores it rather than refusing the answer. The entry holds a state and two
/// durations and no text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(extend("x-kalareach-read-only-metadata" = true))]
pub struct SessionGlanceEntry {
    /// The session, as the caller named it.
    pub session_id: SessionId,
    /// What the session is doing.
    pub state: GlanceState,
    /// How long the state has stood, at the host's sample. Null for `none` and `not_available`, and
    /// where the grant's history bound withholds the moment the state began.
    pub age_ms: Nullable<DurationMs>,
    /// How long from the host's sample the state may still stand. Null where the host states no
    /// end: a state that has no end, an end that is not told, and always for `done`.
    pub stands_for_ms: Nullable<DurationMs>,
}

/// The result of `session.glance`.
///
/// Read-only metadata, as [`SessionGlanceEntry`] is. A session the caller may not read has no
/// entry, and the entries keep the order of the call.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(extend("x-kalareach-read-only-metadata" = true))]
pub struct SessionGlanceResult {
    /// One entry for each session the caller may read.
    pub sessions: Vec<SessionGlanceEntry>,
}
