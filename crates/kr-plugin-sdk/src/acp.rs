//! What a connector table pins about one agent that speaks the Agent Client Protocol.
//!
//! ACP mode starts an agent that speaks the protocol on its standard input and output, with
//! KalaReach as its only client (see [`crate::acp_launch`] for the start). The host implements the
//! client once: the handshake, the session identifier check, the frame limits and the refusal of
//! every method it did not offer. A table's `acp` member states the facts about one agent that the
//! client reads and that differ from one agent to the next:
//!
//! * the protocol version the agent is qualified for, which the client checks against the version
//!   the agent answers `initialize` with;
//! * the dialect, which says how the agent behaves where the protocol leaves it open: whether a
//!   cancel is meaningful while no prompt runs, and what closes the window after a cancel;
//! * the tool kinds a person may allow once, where every other kind can only be declined;
//! * the characters a prompt may not start with, because the agent would read it as a command of
//!   its own.
//!
//! The member carries no template, no argument and no authentication payload. A table that does
//! not state it means what it meant before: the host starts no agent of the package in ACP mode
//! from it.

use std::collections::BTreeSet;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The SDK version the `acp` member of a connector table arrived at: the first release that has
/// it. A package that states one declares an `sdk_range` that admits no earlier version.
pub const ARRIVAL: &str = "0.1.11";

/// The one protocol version this host's client speaks.
pub const PROTOCOL_VERSION: u32 = 1;

/// The most prefixes the member may list.
pub const MAX_TEXT_PREFIXES: usize = 8;

/// The prefixes every table lists: a prompt that starts with one runs an agent's own command.
pub const REQUIRED_TEXT_PREFIXES: [&str; 2] = ["/", "$"];

/// How an agent behaves where the protocol leaves it open.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AcpDialect {
    /// Gemini CLI: a cancel is meaningful only while a prompt runs, a prompt sent while another
    /// runs is refused, and the window after a cancel closes with the reply to the cancelled
    /// prompt.
    Gemini,
    /// Qoder CLI: a cancel always reaches the agent, because the agent may run a turn of its own,
    /// and the window after a cancel closes at the next prompt the client sends, after thirty
    /// seconds, or when the agent ends.
    Qoder,
}

impl AcpDialect {
    /// The dialect's name as the table writes it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Gemini => "gemini",
            Self::Qoder => "qoder",
        }
    }
}

/// A kind of tool call that a person may allow once. The protocol has three more (`think`,
/// `switch_mode` and `other`), which can only be declined.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum AcpToolKind {
    /// The call reads a file.
    Read,
    /// The call searches.
    Search,
    /// The call changes a file.
    Edit,
    /// The call deletes a file.
    Delete,
    /// The call moves a file.
    Move,
    /// The call runs a command.
    Execute,
    /// The call fetches from the network.
    Fetch,
}

impl AcpToolKind {
    /// The kind's name as the protocol writes it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Search => "search",
            Self::Edit => "edit",
            Self::Delete => "delete",
            Self::Move => "move",
            Self::Execute => "execute",
            Self::Fetch => "fetch",
        }
    }
}

/// What a table pins about one agent that speaks ACP.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct AcpMember {
    /// The protocol version the agent is qualified for. The host's client speaks
    /// [`PROTOCOL_VERSION`] only.
    pub protocol_version: u32,
    /// How the agent behaves where the protocol leaves it open.
    pub dialect: AcpDialect,
    /// The kinds of tool call a person may allow once. A request of any other kind can only be
    /// declined.
    pub allowed_kinds: Vec<AcpToolKind>,
    /// The characters a prompt may not start with, after the white space and invisible
    /// characters at its start are removed. `/` and `$` are always listed.
    pub text_prefixes: Vec<String>,
}

impl AcpMember {
    /// What is wrong with the member, each problem as a sentence that begins "the acp member".
    ///
    /// One list for the package check, the worker and any reader of the member, so that a table that
    /// passes the check is one the host's client can run.
    #[must_use]
    pub fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        if self.protocol_version != PROTOCOL_VERSION {
            problems.push(format!(
                "the acp member names protocol version {}, and the host speaks {PROTOCOL_VERSION} only",
                self.protocol_version
            ));
        }
        let mut kinds = BTreeSet::new();
        for kind in &self.allowed_kinds {
            if !kinds.insert(*kind) {
                problems.push(format!(
                    "the acp member lists the kind {} twice",
                    kind.as_str()
                ));
            }
        }
        if self.text_prefixes.len() > MAX_TEXT_PREFIXES {
            problems.push(format!(
                "the acp member lists {} prefixes, over the limit of {MAX_TEXT_PREFIXES}",
                self.text_prefixes.len()
            ));
        }
        let mut prefixes = BTreeSet::new();
        for prefix in &self.text_prefixes {
            let mut characters = prefix.chars();
            let is_one_punctuation = matches!(
                (characters.next(), characters.next()),
                (Some(character), None) if character.is_ascii_punctuation()
            );
            if !is_one_punctuation {
                problems.push(format!(
                    "the acp member lists the prefix {prefix} but a prefix is one ASCII punctuation character"
                ));
            } else if !prefixes.insert(prefix.as_str()) {
                problems.push(format!("the acp member lists the prefix {prefix} twice"));
            }
        }
        for required in REQUIRED_TEXT_PREFIXES {
            if !prefixes.contains(required) {
                problems.push(format!(
                    "the acp member does not list the refused prefix {required}"
                ));
            }
        }
        problems
    }

    /// Whether the tool kind `name` is one a person may allow once under this member.
    #[must_use]
    pub fn allows_kind(&self, name: &str) -> bool {
        self.allowed_kinds.iter().any(|kind| kind.as_str() == name)
    }
}
