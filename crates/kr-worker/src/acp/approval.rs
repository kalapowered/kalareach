//! What a person's answer to an approval request becomes on the wire.
//!
//! The wire decisions stay closed: `accept` and `decline`. An accept selects `proceed_once` and only
//! when the request offers that id once, with the kind `allow_once`, for a tool kind the connector's
//! table lists. A decline selects `cancel` when the request offers that id once, with the kind
//! `reject_once`, and is otherwise the outcome `cancelled`. A request that offers a mode id is
//! never accepted and always answered `cancelled`. No other option id is sent: no persistent
//! option and no mode id.

use kr_plugin_sdk::acp::AcpMember;
use serde_json::{Value, json};

/// The option that allows the call once.
const ALLOW_ONCE: &str = "proceed_once";

/// The option that rejects the call once.
const REJECT_ONCE: &str = "cancel";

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

/// Why an answer is not sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Refused {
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
    can_select_cancel: bool,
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
        let offers_mode = offers
            .iter()
            .any(|offer| MODES.contains(&offer.id.as_str()));
        let mut permission = Self {
            kind: kind.to_owned(),
            offers,
            can_accept: false,
            can_select_cancel: false,
        };
        permission.can_accept = member.allows_kind(kind)
            && !offers_mode
            && permission.offered_once(ALLOW_ONCE, "allow_once");
        permission.can_select_cancel =
            !offers_mode && permission.offered_once(REJECT_ONCE, "reject_once");
        Some(permission)
    }

    /// The tool kind the request names.
    #[must_use]
    pub fn tool_kind(&self) -> &str {
        &self.kind
    }

    /// Whether an accept can be sent: the kind is allowed, no mode is offered, and `proceed_once`
    /// is offered once, as `allow_once`.
    #[must_use]
    pub const fn can_accept(&self) -> bool {
        self.can_accept
    }

    /// Whether the request offers `proceed_once` or `cancel`, the two options a decision maps to.
    #[must_use]
    pub fn offers_a_mapped_option(&self) -> bool {
        self.offers
            .iter()
            .any(|offer| offer.id == ALLOW_ONCE || offer.id == REJECT_ONCE)
    }

    /// Whether the request offers `id` once in all, and that one has the kind `kind`.
    fn offered_once(&self, id: &str, kind: &str) -> bool {
        let mut offers = self.offers.iter().filter(|offer| offer.id == id);
        matches!((offers.next(), offers.next()), (Some(offer), None) if offer.kind == kind)
    }

    /// The answer a person's decision makes.
    ///
    /// # Errors
    ///
    /// Returns [`Refused::DeclineOnly`] for an accept of a request that cannot be accepted.
    pub fn answer(&self, decision: Decision) -> Result<Answer, Refused> {
        match decision {
            Decision::Accept if self.can_accept => Ok(Answer::Selected(ALLOW_ONCE.to_owned())),
            Decision::Accept => Err(Refused::DeclineOnly),
            Decision::Decline if self.can_select_cancel => {
                Ok(Answer::Selected(REJECT_ONCE.to_owned()))
            }
            Decision::Decline => Ok(Answer::Cancelled),
        }
    }
}
