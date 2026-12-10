//! The quiet items that ask this phone to open a web address, as the page reads and presses them.
//!
//! A program in a session on a computer with no desktop can ask for a web address to be opened. The
//! computer raises a quiet item for it, and the phone shows it for one deliberate press. The page
//! never holds the address the item carries: native code keeps it, parses it once, and tells the page
//! only the facts it draws ([`LinkFacts`]). Opening reads the item again on the host and opens the
//! value native code kept, never a string the page sends.
//!
//! Three commands make up the surface. [`view`] gives the facts of one item, or the reason this phone
//! will not offer it. [`open`] takes the line the page drew and hands the kept address to the
//! platform's browser. [`dismiss`] ends an item on the computer and refuses a question that is not an
//! item. Nothing here prints an address: the facts' type, the refusal's type and the open's
//! parameters show none in their `Debug` form.

use std::fmt;

use kr_protocol::ids::{EnvironmentId, QuestionId, QuestionRevision, SessionId};
use kr_protocol::scalars::TimestampMs;
use serde::{Deserialize, Serialize};

/// Names one item for [`view`] and [`dismiss`]: the session, the question and the revision the
/// person was shown.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkItemParams {
    /// The session that owns the item.
    pub session_id: SessionId,
    /// The item, as a question.
    pub question_id: QuestionId,
    /// The revision the person was shown.
    pub expected_revision: QuestionRevision,
}

/// What [`open`] is given: the item, and the line the page drew for its address.
///
/// The line is the facts' `drawn` text. Native code opens the address it kept only where the line
/// equals the one it would have drawn from that address.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkItemOpenParams {
    /// The session that owns the item.
    pub session_id: SessionId,
    /// The item, as a question.
    pub question_id: QuestionId,
    /// The revision the person was shown.
    pub expected_revision: QuestionRevision,
    /// The address line the page drew, as the facts gave it.
    pub drawn: String,
}

impl fmt::Debug for LinkItemOpenParams {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LinkItemOpenParams")
            .field("session_id", &self.session_id)
            .field("question_id", &self.question_id)
            .field("expected_revision", &self.expected_revision)
            .field("drawn", &"<address>")
            .finish()
    }
}

/// What the page draws of one item whose address this phone will offer.
///
/// The address is parsed once. The host is ASCII and lower case, and the registrable domain is a
/// span of it: bytes `domain_start` up to `domain_end`. The page draws the whole host with that span
/// marked, and says nothing of who owns the domain.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct LinkFacts {
    /// The session that owns the item.
    pub session_id: SessionId,
    /// The computer's environment, which names the computer the session runs on.
    pub environment_id: EnvironmentId,
    /// The item, as a question.
    pub question_id: QuestionId,
    /// The revision these facts were read at.
    pub revision: QuestionRevision,
    /// When the item ends if nothing else ends it.
    pub expires_at_ms: TimestampMs,
    /// The whole host, lower case ASCII.
    pub host: String,
    /// The byte in `host` where the registrable domain begins.
    pub domain_start: usize,
    /// The byte in `host` after the registrable domain ends.
    pub domain_end: usize,
    /// The port, when it is not the default one for `https`.
    pub port: Option<u16>,
    /// The path's shortened form: the first part of the path, cut at a character boundary and marked
    /// where it is cut. It holds no query and no fragment.
    pub path: String,
    /// The address line as it is drawn: the host, the port when there is one, and `path`. [`open`]
    /// takes it back unchanged.
    pub drawn: String,
}

impl fmt::Debug for LinkFacts {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LinkFacts")
            .field("session_id", &self.session_id)
            .field("question_id", &self.question_id)
            .field("revision", &self.revision)
            .field("expires_at_ms", &self.expires_at_ms)
            .field("address", &"<address>")
            .finish_non_exhaustive()
    }
}

/// Why this phone does not offer an item, or does not open it.
///
/// The first group is the address's own: the item is shown as plain text with no control that opens
/// it. The second group is the item's state on the computer. The third is what an open can come to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkRefusalKind {
    /// The address is not `https`.
    NotHttps,
    /// A byte of the address is outside RFC 3986's set.
    BytesOutsideTheSet,
    /// The address does not parse.
    Unparsable,
    /// The address carries a user name or a password.
    Credentials,
    /// A label of the host is empty, longer than 63 bytes, or holds more than letters, digits and
    /// hyphens.
    BadLabel,
    /// The host ends in a dot.
    TrailingDot,
    /// The host is an IP address.
    IpAddress,
    /// A label of the host is punycode, whose letters this phone cannot show as they are.
    Punycode,
    /// The host's last labels are not a public suffix the compiled list knows.
    UnknownSuffix,
    /// The host is itself a public suffix: no domain stands before it.
    NoRegistrableDomain,
    /// The address is this application's own callback address.
    OwnCallback,
    /// The item holds no address.
    NoAddress,
    /// The computer says the item is no longer pending, or does not list it.
    Ended,
    /// The computer's item is not the one the person was shown: its revision or address differs.
    Changed,
    /// The item could not be read on the computer again, or is out of this device's reach.
    Unreachable,
    /// The question is not an item.
    NotAnItem,
    /// The line the page sent is not the one native code draws for the item.
    Mismatch,
    /// An open of the item is already running, or has been taken.
    Busy,
    /// The platform did not take the address.
    HandOffFailed,
    /// This build does not offer the command yet.
    NotBuilt,
}

/// A refusal, with the address as plain text where the address itself is what was refused.
///
/// The text is for the page to draw as text. No command takes it back, so it opens nothing.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct LinkRefusal {
    /// Why.
    pub kind: LinkRefusalKind,
    /// The address as text, for the refusals of the address's own group; absent for the others.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

impl fmt::Debug for LinkRefusal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LinkRefusal")
            .field("kind", &self.kind)
            .field("text", &self.text.as_ref().map(|_| "<address>"))
            .finish()
    }
}

impl LinkRefusal {
    /// A refusal that names no text.
    #[must_use]
    pub const fn of(kind: LinkRefusalKind) -> Self {
        Self { kind, text: None }
    }
}

/// What [`view`] answers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum LinkItemView {
    /// The item's address is one this phone offers.
    Facts {
        /// What the page draws.
        facts: LinkFacts,
    },
    /// It is not.
    Refused {
        /// Why.
        refusal: LinkRefusal,
    },
}

/// What [`open`] answers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum LinkItemOpened {
    /// The platform took the address.
    Opened {
        /// Whether the item was then ended on the computer. False means the end was not confirmed:
        /// the card stays with Dismiss, and nothing opens again.
        ended: bool,
    },
    /// Nothing was opened.
    Refused {
        /// Why.
        refusal: LinkRefusal,
    },
}

/// What [`dismiss`] answers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum LinkItemDismissed {
    /// The item is ended on the computer.
    Ended,
    /// It was not ended.
    Refused {
        /// Why.
        refusal: LinkRefusal,
    },
}

/// Gives the facts of one item, or the reason this phone does not offer it.
#[must_use]
pub fn view(_params: &LinkItemParams, _opening: Option<&str>) -> LinkItemView {
    LinkItemView::Refused {
        refusal: LinkRefusal::of(LinkRefusalKind::NotBuilt),
    }
}

/// Opens the address of one item on the platform, once, and ends the item on the computer.
#[must_use]
pub fn open(_params: &LinkItemOpenParams, _opening: Option<&str>) -> LinkItemOpened {
    LinkItemOpened::Refused {
        refusal: LinkRefusal::of(LinkRefusalKind::NotBuilt),
    }
}

/// Ends one item on the computer. It refuses every question that is not an item.
#[must_use]
pub fn dismiss(_params: &LinkItemParams, _opening: Option<&str>) -> LinkItemDismissed {
    LinkItemDismissed::Refused {
        refusal: LinkRefusal::of(LinkRefusalKind::NotBuilt),
    }
}
