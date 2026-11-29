//! What a person's answer to an approval request becomes on the wire.
//!
//! The wire decisions stay closed: `accept` and `decline`. An accept selects `proceed_once` and only
//! when the request offers it once with the kind `allow_once`, for a tool kind the connector's table
//! lists. A persistent option is never selectable and no mode id is ever sent. A decline selects
//! `cancel` when the request offers it once with the kind `reject_once`, and is otherwise the
//! outcome `cancelled`; a request that offers a mode id is always answered `cancelled`. Every way
//! to pick an option holds to the same rules.

use kr_plugin_sdk::acp::AcpMember;
use serde_json::{Value, json};

/// The option that allows the call once.
const ALLOW_ONCE: &str = "proceed_once";

/// The option that rejects the call once.
const REJECT_ONCE: &str = "cancel";

/// Options that make a decision outlast the call.
const PERSISTENT: [&str; 4] = [
    "proceed_always",
    "proceed_always_and_save",
    "proceed_always_server",
    "proceed_always_tool",
];

/// Options that change the agent's mode.
const MODES: [&str; 4] = ["default", "acceptEdits", "yolo", "plan"];

/// The answer a person gives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Allow this call once.
    Accept,
    /// Do not allow it.
    Decline,
}

/// What goes back to the agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    /// One of the options the request offered.
    Selected(String),
    /// The request is cancelled.
    Cancelled,
}

impl Answer {
    /// The `result` member of the response.
    #[must_use]
    pub fn result(&self) -> Value {
        match self {
            Self::Selected(option) => {
                json!({ "outcome": { "outcome": "selected", "optionId": option } })
            }
            Self::Cancelled => json!({ "outcome": { "outcome": "cancelled" } }),
        }
    }
}

/// Why an option is not sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Refused {
    /// The request does not offer the option.
    #[error("the request does not offer that option")]
    Unknown,
    /// The request offers the option more than once.
    #[error("the request offers that option more than once")]
    Duplicate,
    /// The option would outlast the call.
    #[error("an option that outlasts the call is never sent")]
    Persistent,
    /// The option would change the agent's mode.
    #[error("a mode option is never sent")]
    Mode,
    /// This request can only be declined.
    #[error("this request can only be declined")]
    DeclineOnly,
}

/// One option a request offers.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Offer {
    id: String,
    kind: String,
}

/// A `session/request_permission` the agent waits on, read for what a person may answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Permission {
    kind: String,
    offers: Vec<Offer>,
    can_accept: bool,
    offers_mode: bool,
}

impl Permission {
    /// Reads the request's parameters under the table's allowed kinds. Returns none when they are
    /// not a permission request.
    #[must_use]
    pub fn parse(params: &Value, member: &AcpMember) -> Option<Self> {
        let kind = params["toolCall"]["kind"].as_str().unwrap_or("other");
        let offers = params["options"]
            .as_array()?
            .iter()
            .map(|option| {
                Some(Offer {
                    id: option["optionId"].as_str()?.to_owned(),
                    kind: option["kind"].as_str()?.to_owned(),
                })
            })
            .collect::<Option<Vec<_>>>()?;
        let mut permission = Self {
            kind: kind.to_owned(),
            offers,
            can_accept: false,
            offers_mode: false,
        };
        permission.offers_mode = permission
            .offers
            .iter()
            .any(|offer| MODES.contains(&offer.id.as_str()));
        permission.can_accept = member.allows_kind(kind)
            && !permission.offers_mode
            && permission.count(ALLOW_ONCE, Some("allow_once")) == 1;
        Some(permission)
    }

    /// The tool kind the request names.
    #[must_use]
    pub fn tool_kind(&self) -> &str {
        &self.kind
    }

    /// Whether an accept can be sent: the kind is allowed, no mode is offered, and `proceed_once`
    /// is offered once as `allow_once`.
    #[must_use]
    pub const fn can_accept(&self) -> bool {
        self.can_accept
    }

    /// Whether the request offers `proceed_once` or `cancel`, the two options a decision maps to.
    #[must_use]
    pub fn offers_a_mapped_option(&self) -> bool {
        self.count(ALLOW_ONCE, None) + self.count(REJECT_ONCE, None) > 0
    }

    fn count(&self, id: &str, kind: Option<&str>) -> usize {
        self.offers
            .iter()
            .filter(|offer| offer.id == id && kind.is_none_or(|kind| offer.kind == kind))
            .count()
    }

    /// The answer a person's decision makes.
    ///
    /// # Errors
    ///
    /// Returns [`Refused::DeclineOnly`] for an accept of a request that cannot be accepted.
    pub fn answer(&self, decision: Decision) -> Result<Answer, Refused> {
        match decision {
            Decision::Accept if self.can_accept => self.choose(ALLOW_ONCE),
            Decision::Accept => Err(Refused::DeclineOnly),
            Decision::Decline if self.offers_mode => Ok(Answer::Cancelled),
            Decision::Decline if self.count(REJECT_ONCE, Some("reject_once")) == 1 => {
                self.choose(REJECT_ONCE)
            }
            Decision::Decline => Ok(Answer::Cancelled),
        }
    }

    /// Selects the option `id`, which the request must offer exactly once and which is neither
    /// persistent nor a mode. No id is selectable on a request that offers a mode id, and an
    /// option that allows the call is selectable only when [`Permission::can_accept`] holds.
    ///
    /// # Errors
    ///
    /// Returns why the option is not sent.
    pub fn choose(&self, id: &str) -> Result<Answer, Refused> {
        let persistent = PERSISTENT.contains(&id)
            || self.offers.iter().any(|offer| {
                offer.id == id && matches!(offer.kind.as_str(), "allow_always" | "reject_always")
            });
        if persistent {
            return Err(Refused::Persistent);
        }
        if self.offers_mode || MODES.contains(&id) {
            return Err(Refused::Mode);
        }
        match self.count(id, None) {
            0 => return Err(Refused::Unknown),
            1 => {}
            _ => return Err(Refused::Duplicate),
        }
        let allows_the_call = self
            .offers
            .iter()
            .any(|offer| offer.id == id && offer.kind == "allow_once");
        if allows_the_call && !self.can_accept {
            return Err(Refused::DeclineOnly);
        }
        Ok(Answer::Selected(id.to_owned()))
    }
}
