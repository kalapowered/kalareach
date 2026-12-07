//! What an agent's hook tells the host: this agent works, waits or is done.
//!
//! A signal is a hint from a program inside the session, never proof that a permission prompt
//! exists, and never an approval. It carries no text of the caller: not the tool's name, not a
//! message, not a folder. It carries two opaque digests instead. `source` stands for the vendor's
//! own conversation, and `key` tells one wait of that conversation from another. The host keeps the
//! digests and nothing of what they cover, and the words of the item and of the push are its own.
//!
//! The method that carries a signal is `agent.signal.set`. What the host journals when a record
//! changes is [`AgentSignalNotice`], which the attention store reads from the session's host
//! events.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::identity::ProcessStartIdentity;
use crate::ids::SessionId;
use crate::scalars::{Digest256, Nullable};

/// The agents whose hooks the host takes a signal from, and the products it names in its own
/// words.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum SignalAgent {
    /// Claude Code.
    ClaudeCode,
    /// Codex.
    Codex,
}

impl SignalAgent {
    /// Every agent, in declaration order.
    pub const ALL: &'static [Self] = &[Self::ClaudeCode, Self::Codex];

    /// Returns the stable wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
        }
    }

    /// Returns the product's name in the host's own words.
    #[must_use]
    pub const fn product_name(self) -> &'static str {
        match self {
            Self::ClaudeCode => "Claude Code",
            Self::Codex => "Codex",
        }
    }
}

/// What the agent says it is doing.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum AgentSignalState {
    /// A turn is running: a submitted prompt. Clears every wait of its `source`, so a tool's end
    /// is never reported as `working`: it would end the wait of a parallel call.
    Working,
    /// The agent waits for a permission or an answer. Carries a `key`.
    Blocked,
    /// The turn ended. Raises the review item once, and clears every wait of its `source`.
    Done,
    /// The turn ended with nothing to review: an interrupt, a failed stop or the end of the agent's
    /// session. Clears every wait of its `source` and ends their items, pushes and lease, and
    /// raises nothing: the record says `done` afterwards, with no review item and no push. It
    /// changes nothing when the record already says `done`, and starts no record.
    Idle,
    /// One wait ended. Carries the `key` of that wait, and takes one count of it away: two
    /// identical parallel waits need two clears.
    Clear,
}

impl AgentSignalState {
    /// Every state, in declaration order.
    pub const ALL: &'static [Self] = &[
        Self::Working,
        Self::Blocked,
        Self::Done,
        Self::Idle,
        Self::Clear,
    ];

    /// Returns the stable wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::Blocked => "blocked",
            Self::Done => "done",
            Self::Idle => "idle",
            Self::Clear => "clear",
        }
    }

    /// Whether a signal in this state names one wait by its `key`: `blocked` and `clear` do, and no
    /// other state carries one.
    #[must_use]
    pub const fn names_a_wait(self) -> bool {
        matches!(self, Self::Blocked | Self::Clear)
    }
}

/// Parameters of `agent.signal.set`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentSignalSetParams {
    /// The session the hook runs in. It only orders the worker's search: the worker decides from
    /// the kernel whether the caller is inside it.
    pub session_id: SessionId,
    /// The agent the hook belongs to.
    pub agent: SignalAgent,
    /// What the agent says it is doing.
    pub state: AgentSignalState,
    /// A digest of the vendor's own conversation identity, on every call. A turn-level state
    /// affects the waits of its own `source` and no other.
    pub source: Digest256,
    /// For `blocked` and `clear` and for no other state: a digest of the vendor's invocation
    /// identity where the hook's input gives one, and otherwise of the tool's name and input. The
    /// host keeps the digest and none of what it covers. The worker holds it in its memory only: it
    /// is not journaled and not sent to a client, and the call's stored intent holds it as null.
    /// What the worker's database keeps of an admitted call is the `source` digest, the state and
    /// the agent's kind; a malformed call is refused before anything of it is kept.
    pub key: Nullable<Digest256>,
}

impl AgentSignalSetParams {
    /// Whether the key is where the state needs it: present for a state that names a wait,
    /// absent for one that does not.
    #[must_use]
    pub fn is_well_formed(&self) -> bool {
        self.state.names_a_wait() == self.key.0.is_some()
    }
}

/// What the host did with a signal it admitted.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum AgentSignalOutcome {
    /// The signal came from the session's foreground program or a direct child of it, and the
    /// host applied it to that agent's record.
    Applied,
    /// The caller is in the session but is not that close to the foreground program. The host
    /// changed no record and raised nothing, not even a notice.
    Ignored,
}

/// The result of `agent.signal.set`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentSignalSetResult {
    /// What the host did.
    pub outcome: AgentSignalOutcome,
}

/// What changed in an agent's record, as the host journals it.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum AgentSignalChange {
    /// The agent works and no wait of it stands. The change is journaled when the state begins and
    /// when the waits of the conversation end, and a renewal of the state writes no row: the worker
    /// holds the lease behind the state in its memory, on its own clock.
    Working,
    /// At least one wait of the agent stands. Journaled when the first wait begins, and not for a
    /// further wait while one stands.
    Waiting,
    /// The turn ended and the host took the end as a finished turn.
    Done,
    /// The turn was cut short with nothing to review: every wait of the record ended with it, and
    /// the record says `done` with no review item and no push.
    Idle,
    /// The record ended: its agent process ended or left the foreground, the conversation's end
    /// was signalled, or the record's own time ran out.
    Ended,
    /// A person's local input reached the session while a wait of the record stood. Journaled once
    /// for each wait that begins, so a person who is typing at the terminal is not paged about a
    /// prompt that they are looking at. The wait stands: only its pushes end.
    Attended,
}

/// One change of an agent's record, as the attention store reads it from the session's host
/// events.
///
/// It names the agent process by its whole identity and the conversation by its digest, and says
/// nothing of what the agent was doing: no tool, no key, no text. The store raises the urgent item
/// of a waiting agent from a `Waiting` change and ends it from any later change of the same
/// record, so a rebuild from the journal gives the inbox the live host had. The row's time is the
/// time the journal wrote it: no lease reads it, because the worker holds the leases on its own
/// clock and reports their result as the session's state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentSignalNotice {
    /// The foreground program the record is keyed by, with its start identity.
    pub process: ProcessStartIdentity,
    /// The digest of the conversation the record is keyed by.
    pub source: Digest256,
    /// What changed.
    pub change: AgentSignalChange,
    /// The product the worker's name for the foreground program belongs to, where the host's own
    /// table knows it, and null otherwise. It is the only thing the words of the item and of the
    /// push take from the program.
    pub product: Nullable<SignalAgent>,
    /// Whether a terminal attachment that can give input was open when the change was recorded.
    /// A wait that begins with one open is pushed only after a grace, and a finished turn is
    /// pushed only when no such terminal has had input lately. Absent from the wire when false.
    #[serde(default, skip_serializing_if = "is_false")]
    pub terminal: bool,
    /// Whether a person's local input reached the session within the last
    /// [`TYPED_WINDOW_MS`] milliseconds when the change was recorded. Absent from the wire when
    /// false.
    #[serde(default, skip_serializing_if = "is_false")]
    pub typed: bool,
}

/// How long local input counts as recent for a finished turn, in milliseconds.
pub const TYPED_WINDOW_MS: u64 = 120_000;

#[allow(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde's skip predicate takes a reference"
)]
const fn is_false(value: &bool) -> bool {
    !*value
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::ProcessStartSource;
    use crate::scalars::Uuid;

    fn params(state: AgentSignalState, key: Option<Digest256>) -> AgentSignalSetParams {
        AgentSignalSetParams {
            session_id: SessionId::new(Uuid::from_bytes([3; 16])),
            agent: SignalAgent::ClaudeCode,
            state,
            source: Digest256::from_bytes([1; 32]),
            key: Nullable(key),
        }
    }

    #[test]
    fn a_key_is_present_for_a_state_that_names_a_wait_and_for_no_other() {
        for state in AgentSignalState::ALL {
            let key = Some(Digest256::from_bytes([2; 32]));
            assert_eq!(
                params(*state, key).is_well_formed(),
                state.names_a_wait(),
                "{state:?} with a key"
            );
            assert_eq!(
                params(*state, None).is_well_formed(),
                !state.names_a_wait(),
                "{state:?} with none"
            );
        }
        assert_eq!(
            AgentSignalState::ALL
                .iter()
                .filter(|state| state.names_a_wait())
                .collect::<Vec<_>>(),
            [&AgentSignalState::Blocked, &AgentSignalState::Clear]
        );
    }

    #[test]
    fn the_states_and_agents_have_stable_wire_words() {
        for state in AgentSignalState::ALL {
            let word = serde_json::to_value(state).expect("a state");
            assert_eq!(word, state.as_str());
        }
        for agent in SignalAgent::ALL {
            let word = serde_json::to_value(agent).expect("an agent");
            assert_eq!(word, agent.as_str());
        }
    }

    /// The request holds the session, the agent, the state and two digests, and a member that
    /// would carry text is refused, so no text of the caller can travel in it.
    #[test]
    fn a_request_carries_two_digests_and_no_text() {
        let sent = serde_json::to_value(params(
            AgentSignalState::Blocked,
            Some(Digest256::from_bytes([2; 32])),
        ))
        .expect("a request");
        let mut members: Vec<&str> = sent
            .as_object()
            .expect("an object")
            .keys()
            .map(String::as_str)
            .collect();
        members.sort_unstable();
        assert_eq!(members, ["agent", "key", "session_id", "source", "state"]);
        let mut with_text = sent;
        with_text["tool_name"] = "Bash".into();
        assert!(serde_json::from_value::<AgentSignalSetParams>(with_text).is_err());
    }

    /// The journal record names a process, a conversation and a change, and nothing a caller
    /// wrote.
    #[test]
    fn a_journal_record_names_a_process_a_conversation_and_a_change_only() {
        let notice = AgentSignalNotice {
            process: ProcessStartIdentity::new(41, ProcessStartSource::LinuxProcStat, 9),
            source: Digest256::from_bytes([1; 32]),
            change: AgentSignalChange::Waiting,
            product: Nullable(Some(SignalAgent::Codex)),
            terminal: false,
            typed: false,
        };
        let written = serde_json::to_value(&notice).expect("a record");
        let mut members: Vec<&str> = written
            .as_object()
            .expect("an object")
            .keys()
            .map(String::as_str)
            .collect();
        members.sort_unstable();
        assert_eq!(members, ["change", "process", "product", "source"]);
        let read: AgentSignalNotice = serde_json::from_value(written).expect("it reads back");
        assert_eq!(read, notice);
    }
}
