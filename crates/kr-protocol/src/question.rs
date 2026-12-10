//! Agent questions, their answers, and the alerts that ask for nothing.
//!
//! An agent that is missing a fact asks for it. The question becomes a durable resource in the
//! worker that owns the session the agent is running in, and a person answers it from the
//! companion app or from the command line. Section 11 fixes what that resource is, and three of
//! its rules decide the shapes here.
//!
//! * **The identity header is the host's, not the caller's.** A source supplies an `agent_name`
//!   for a person to read; what the answering surface shows is [`QuestionSource`], which the
//!   worker builds from the operating system. The label is beside it, marked unverified.
//! * **The free-text way out is never removed.** Every `select` and every `confirm` carries
//!   [`SOMETHING_ELSE_CHOICE`], and an answer given through it is [`QuestionAnswer::Other`] for
//!   the whole of its life. Nothing coerces it into a listed choice or into yes.
//! * **The caller token is the source's alone.** It is returned once, over the private channel
//!   the question was created on, and it appears in no event, no notification and no diagnostic.
//!   [`CallerToken`] redacts itself in debug output so it cannot be logged by accident.
//!
//! An answer is not an approval. Section 11 keeps the two apart: answering `yes` here cannot
//! manufacture an upstream approval identifier or enlarge a grant.

use core::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::identity::ProcessStartIdentity;
use crate::ids::{
    ActorId, AgentBindingRevision, ApplicationInstanceId, ConnectionId, DeviceId, OfferId,
    QuestionId, QuestionRevision, SessionEpoch, SessionId,
};
use crate::offer::{check_offer_byte_len, check_offer_path, check_offered_name};
use crate::scalars::{Bytes, DurationMs, Nullable, TimestampMs, U64};

/// The largest answer a question accepts, in bytes.
pub const MAX_ANSWER_BYTES: usize = 16 * 1024;

/// The largest decision context a source may supply, in bytes.
pub const MAX_CONTEXT_BYTES: usize = 8 * 1024;

/// The largest question text a source may supply, in bytes.
pub const MAX_QUESTION_BYTES: usize = 4 * 1024;

/// The largest label a choice may carry, in bytes.
pub const MAX_CHOICE_LABEL_BYTES: usize = 256;

/// The largest unverified agent label a source may supply, in bytes.
pub const MAX_AGENT_NAME_BYTES: usize = 128;

/// The largest alert text a source may supply, in bytes.
pub const MAX_ALERT_TEXT_BYTES: usize = 2 * 1024;

/// The fewest choices a `select` question offers, beside the free-text option.
pub const MIN_SELECT_CHOICES: usize = 2;

/// The most choices a `select` question offers, beside the free-text option.
pub const MAX_SELECT_CHOICES: usize = 12;

/// The identifier of the free-text option every `select` and `confirm` carries.
pub const SOMETHING_ELSE_CHOICE: &str = "something_else";

/// The label of that option.
pub const SOMETHING_ELSE_LABEL: &str = "Something else";

/// How long a question lives when the source asks for no particular expiry.
pub const DEFAULT_EXPIRY: DurationMs = DurationMs::new(24 * 60 * 60 * 1000);

/// The longest expiry a source may ask for.
pub const MAX_EXPIRY: DurationMs = DEFAULT_EXPIRY;

/// The longest a creation may wait for an answer before returning the pending question.
pub const MAX_CREATE_WAIT: DurationMs = DurationMs::new(30 * 1000);

/// The long-poll duration a waiting source gets when it asks for none.
pub const DEFAULT_WAIT: DurationMs = DurationMs::new(5 * 60 * 1000);

/// The host's ceiling on one long poll.
pub const MAX_WAIT: DurationMs = DurationMs::new(10 * 60 * 1000);

/// The longest one broker wait inside a long poll runs before it is renewed.
///
/// A long poll is a subscription, not a held transaction, and it is renewed in bounded steps so a
/// client's own deadline, a cancelled call and a worker that stops answering are all noticed
/// promptly rather than at the end of the whole poll.
pub const WAIT_RENEWAL: DurationMs = DurationMs::new(20 * 1000);

/// The length of a caller token, in bytes.
pub const CALLER_TOKEN_BYTES: usize = 32;

/// The capability a device offers in its hello when it can draw a quiet item and dismiss it.
///
/// The host reads an item to an owner device whose selected capabilities hold it, and to no other
/// reader: a device built without it gets the questions and the attention entries it always got.
pub const QUESTION_ITEMS_CAPABILITY: &str = "question.items/1";

/// The capability a device offers in its hello when it can draw an offered file as a quiet item,
/// begin its download and acknowledge it.
///
/// The host reads a file item to an owner device whose selected capabilities hold it, and to no
/// other reader: a device that holds [`QUESTION_ITEMS_CAPABILITY`] alone is never shown one, and
/// is never told of the stream kind that carries a file's chunks.
pub const QUESTION_ITEMS_FILE_CAPABILITY: &str = "question.items.file/1";

/// How long a quiet item lives, whatever its source does.
pub const ITEM_LIFETIME: DurationMs = DurationMs::new(30 * 60 * 1000);

/// The longest address a link item carries, in bytes.
pub const MAX_ITEM_ADDRESS_BYTES: usize = 2048;

/// The fixed question text of a quiet item.
///
/// An item asks nothing; its record holds this phrase in the place a question's text stands, so no
/// word of a program reaches the record.
pub const ITEM_QUESTION_TEXT: &str = "A program asked to open a link.";

/// The fixed question text of a file item, held as [`ITEM_QUESTION_TEXT`] is.
pub const ITEM_FILE_QUESTION_TEXT: &str = "A program offered a file.";

/// What a question asks for.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum QuestionKind {
    /// Free text.
    Input,
    /// One of the listed choices, or free text.
    Select,
    /// Yes, no, or free text.
    Confirm,
    /// A quiet item: it asks for nothing, takes no answer and has an end of its own.
    ///
    /// It is raised by `item.create`, never by `question.create`, and only an owner device whose
    /// hello offered [`QUESTION_ITEMS_CAPABILITY`] is shown one.
    Item,
}

impl QuestionKind {
    /// Returns the stable wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Input => "input",
            Self::Select => "select",
            Self::Confirm => "confirm",
            Self::Item => "item",
        }
    }

    /// Returns true when this form carries the free-text option.
    #[must_use]
    pub const fn carries_something_else(self) -> bool {
        matches!(self, Self::Select | Self::Confirm)
    }

    /// Returns true when this kind is read only by an owner device that declared
    /// [`QUESTION_ITEMS_CAPABILITY`].
    #[must_use]
    pub const fn is_gated(self) -> bool {
        matches!(self, Self::Item)
    }
}

impl fmt::Display for QuestionKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// One option a `select` question offers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QuestionChoice {
    /// The stable identifier an answer names. It does not change with the label.
    pub choice_id: String,
    /// What the person reads.
    pub label: String,
}

impl QuestionChoice {
    /// Returns the free-text option every `select` and `confirm` carries.
    #[must_use]
    pub fn something_else() -> Self {
        Self {
            choice_id: SOMETHING_ELSE_CHOICE.to_owned(),
            label: SOMETHING_ELSE_LABEL.to_owned(),
        }
    }
}

/// Where a question is in its life.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum QuestionState {
    /// Waiting for a person. Dismissing the form leaves it here.
    Pending,
    /// A person answered it. Terminal.
    Answered,
    /// The source or a person withdrew it. Terminal.
    Cancelled,
    /// Its deadline passed, or the application that asked has gone. Terminal.
    Expired,
}

impl QuestionState {
    /// Returns the stable wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Answered => "answered",
            Self::Cancelled => "cancelled",
            Self::Expired => "expired",
        }
    }

    /// Returns the state for a wire string.
    #[must_use]
    pub fn from_wire(value: &str) -> Option<Self> {
        match value {
            "pending" => Some(Self::Pending),
            "answered" => Some(Self::Answered),
            "cancelled" => Some(Self::Cancelled),
            "expired" => Some(Self::Expired),
            _ => None,
        }
    }

    /// Returns true when nothing further can change this question.
    #[must_use]
    pub const fn is_resolved(self) -> bool {
        !matches!(self, Self::Pending)
    }
}

impl fmt::Display for QuestionState {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// What a person answered.
///
/// The four arms stay four arms. Section 11 forbids coercing [`Self::Other`] into a listed choice
/// or into a yes, so an answer that arrived as free text is read as free text by whatever consumes
/// it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum QuestionAnswer {
    /// Free text, for an `input` question.
    Input {
        /// What the person typed.
        text: String,
    },
    /// One of the listed choices, for a `select` question.
    Choice {
        /// The choice the person selected.
        choice_id: String,
    },
    /// Yes or no, for a `confirm` question.
    Decision {
        /// True for yes.
        decided: bool,
    },
    /// The free-text option, available on every `select` and `confirm`.
    Other {
        /// What the person typed instead of choosing.
        text: String,
    },
}

impl QuestionAnswer {
    /// Returns the stable wire name of this arm.
    #[must_use]
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::Input { .. } => "input",
            Self::Choice { .. } => "choice",
            Self::Decision { .. } => "decision",
            Self::Other { .. } => "other",
        }
    }

    /// Returns the text an arm carries, for the two arms that carry text.
    #[must_use]
    pub fn text(&self) -> Option<&str> {
        match self {
            Self::Input { text } | Self::Other { text } => Some(text),
            Self::Choice { .. } | Self::Decision { .. } => None,
        }
    }
}

/// The answer, who gave it and against which revision.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AnswerRecord {
    /// What was answered.
    pub answer: QuestionAnswer,
    /// The host-verified principal that answered. A caller never asserts its own.
    pub actor_id: ActorId,
    /// The paired device that answered, when the answer came from one.
    pub device_id: Nullable<DeviceId>,
    /// The revision of the question the person was shown.
    pub question_revision: QuestionRevision,
    /// When the answer was recorded.
    pub answered_at_ms: TimestampMs,
}

/// The application the host verified as the source of a question.
///
/// Everything here except [`Self::agent_label`] comes from the operating system through the
/// worker's private socket. The label comes from the caller and is displayed as unverified, which
/// is the whole of the difference between the two.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QuestionSource {
    /// The application instance the worker minted for this verified process.
    pub application_instance_id: ApplicationInstanceId,
    /// The process the kernel reports on the other end of the socket, with its start value.
    pub process: ProcessStartIdentity,
    /// The executable that process is running, where the platform names it.
    pub executable: Nullable<String>,
    /// The caller's own label for itself. Unverified, and never part of authority.
    pub agent_label: Nullable<String>,
    /// The connection the question was created on.
    pub connection_id: ConnectionId,
    /// True when the helper presented the private launch channel it inherited.
    ///
    /// False means the binding rests on the checks below instead; it does not mean the source is
    /// less bound, and it is recorded so a reader can tell which evidence was available.
    pub launch_channel: bool,
    /// True when the process is inside the session's own ownership boundary, as the kernel
    /// reports it. This is what admits a source.
    pub session_member: bool,
    /// True when the process's parent chain reaches the session's root shell.
    ///
    /// A checked hint, recorded for diagnostics. Section 11 is explicit that ancestry is not a
    /// defence against arbitrary code running under the same account, so nothing is admitted on
    /// this alone.
    pub ancestry: bool,
    /// The agent thread or binding revision, when a qualified bridge supplied one.
    ///
    /// Null when no bridge did. A null here is not a claim that the thread never changed: without
    /// a bridge the question is application-scoped and thread-switch detection is not offered.
    pub agent_binding_revision: Nullable<AgentBindingRevision>,
}

/// One durable question.
///
/// This is the whole public view. The caller token is deliberately not a field: it is returned to
/// the source once, in [`QuestionCreateResult`], and never appears in a read, an event or a log.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Question {
    /// The question's identity.
    pub question_id: QuestionId,
    /// Its revision. An answer names the exact revision it is answering.
    pub revision: QuestionRevision,
    /// Where it is in its life.
    pub state: QuestionState,
    /// The session that owns it.
    pub session_id: SessionId,
    /// The epoch that session was in when the question was created.
    pub session_epoch: SessionEpoch,
    /// What kind of answer it asks for.
    pub kind: QuestionKind,
    /// The concise decision context the source supplied.
    pub context: String,
    /// The question itself.
    pub question: String,
    /// The options, including the free-text one for `select` and `confirm`.
    pub choices: Vec<QuestionChoice>,
    /// The verified source, and the unverified label beside it.
    pub source: QuestionSource,
    /// When it was created.
    pub created_at_ms: TimestampMs,
    /// When it expires if nothing else resolves it.
    pub expires_at_ms: TimestampMs,
    /// The answer, once there is one.
    pub answer: Nullable<AnswerRecord>,
    /// When it reached a terminal state.
    pub resolved_at_ms: Nullable<TimestampMs>,
    /// What a quiet item carries; null, and absent from the wire, for every other question.
    ///
    /// Absent from the wire when null, so a question of any other kind is byte for byte what a
    /// reader built before the item kind reads. Within a read answer for a reader that may see an
    /// item, the address stands here; in every stored record, event and retained result it is null.
    #[serde(default = "no_item", skip_serializing_if = "item_is_absent")]
    pub item: Nullable<QuietItem>,
}

const fn no_item() -> Nullable<QuietItem> {
    Nullable::null()
}

fn item_is_absent(item: &Nullable<QuietItem>) -> bool {
    !item.is_present()
}

impl Question {
    /// Returns the choice with this identifier.
    #[must_use]
    pub fn choice(&self, choice_id: &str) -> Option<&QuestionChoice> {
        self.choices
            .iter()
            .find(|choice| choice.choice_id == choice_id)
    }

    /// Returns this question with what its item holds of a program's words emptied, as every
    /// stored form holds it: a link's address and a file's name.
    #[must_use]
    pub fn without_address(mut self) -> Self {
        match self.item.0.as_mut() {
            Some(QuietItem::Link { address }) => *address = Nullable::null(),
            Some(QuietItem::File { name, .. }) => *name = Nullable::null(),
            None => {}
        }
        self
    }
}

/// The form of a quiet item, as the attention feed names it.
///
/// The form decides which devices are shown the item and which words its inbox entry carries: a
/// link is shown to an owner device that declared [`QUESTION_ITEMS_CAPABILITY`], a file only to one
/// that declared [`QUESTION_ITEMS_FILE_CAPABILITY`].
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ItemForm {
    /// A web address.
    Link,
    /// A file offered to the owner's phone.
    File,
}

impl ItemForm {
    /// Returns the stable wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Link => "link",
            Self::File => "file",
        }
    }
}

impl QuietItem {
    /// Returns the form of this item.
    #[must_use]
    pub const fn form(&self) -> ItemForm {
        match self {
            Self::Link { .. } => ItemForm::Link,
            Self::File { .. } => ItemForm::File,
        }
    }
}

/// Which forms of quiet item a reader may be shown.
///
/// The one rule that splits readers by form: a link is shown to an owner device that declared
/// [`QUESTION_ITEMS_CAPABILITY`], a file to one that declared [`QUESTION_ITEMS_FILE_CAPABILITY`],
/// and a device that declared the first alone is never shown a file. A reader that is none of these
/// has no reach.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ItemReach {
    /// Whether link items are shown.
    pub link: bool,
    /// Whether file items are shown.
    pub file: bool,
}

impl ItemReach {
    /// A reader that is shown no quiet item.
    pub const NONE: Self = Self {
        link: false,
        file: false,
    };

    /// Whether the reach shows an item of this form.
    #[must_use]
    pub const fn shows(self, form: ItemForm) -> bool {
        match form {
            ItemForm::Link => self.link,
            ItemForm::File => self.file,
        }
    }

    /// Whether the reach shows any form.
    #[must_use]
    pub const fn any(self) -> bool {
        self.link || self.file
    }
}

impl Question {
    /// Whether a reader with this reach is shown the question: every question that is no item, and
    /// an item only when the reach shows its form. An item that carries no item member has no form,
    /// and is shown to nobody.
    #[must_use]
    pub fn is_shown_with(&self, reach: ItemReach) -> bool {
        if !self.kind.is_gated() {
            return true;
        }
        self.item
            .0
            .as_ref()
            .is_some_and(|item| reach.shows(item.form()))
    }
}

/// What a quiet item carries, as a reader is shown it.
///
/// The item is tagged by its `form`: `link` or `file`. The address of a link and the name of a file
/// are null in every stored, journaled or retained form: the worker holds them in memory alone,
/// and only the read of an owner device that declared the capability of the form
/// ([`QUESTION_ITEMS_CAPABILITY`] for a link, [`QUESTION_ITEMS_FILE_CAPABILITY`] for a file) fills
/// them, for as long as the item lives. A device that declared the first alone is shown no file
/// item at all. `Debug` prints no address and no name. A file's name is at most
/// [`crate::offer::OFFER_NAME_MAX_BYTES`] bytes and exactly what the cleaner makes of it, and its
/// size is within [`crate::offer::OFFER_MAX_BYTES`]: an item that breaks a bound is refused when it
/// is read.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "form",
    rename_all = "snake_case",
    deny_unknown_fields,
    try_from = "QuietItemWire"
)]
pub enum QuietItem {
    /// A web address that a program in the session wants a person to open.
    Link {
        /// The address, or null where the item no longer holds it.
        address: Nullable<String>,
    },
    /// A file of this computer that a program in the session offers the owner's phone.
    File {
        /// The offer. The phone begins the download with it.
        offer_id: OfferId,
        /// The file's cleaned name ([`crate::offer::cleaned_name`]), or null where the item no
        /// longer holds it.
        name: Nullable<String>,
        /// The file's size when it was offered.
        byte_len: U64,
    },
}

impl fmt::Debug for QuietItem {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Link { address } => formatter
                .debug_struct("Link")
                .field(
                    "address",
                    &if address.is_present() {
                        "<address>"
                    } else {
                        "<none>"
                    },
                )
                .finish(),
            Self::File {
                offer_id,
                name,
                byte_len,
            } => formatter
                .debug_struct("File")
                .field("offer_id", offer_id)
                .field(
                    "name",
                    &if name.is_present() {
                        "<name>"
                    } else {
                        "<none>"
                    },
                )
                .field("byte_len", byte_len)
                .finish(),
        }
    }
}

/// What [`QuietItem`] is read through, so that a name or a size outside the offer's bounds is
/// refused where the item is read. The schema carries the name's length and the size's digit count;
/// the rest of each rule is the check's.
#[derive(Deserialize, JsonSchema)]
#[serde(tag = "form", rename_all = "snake_case", deny_unknown_fields)]
enum QuietItemWire {
    /// A web address that a program in the session wants a person to open.
    Link {
        /// The address, or null where the item no longer holds it.
        address: Nullable<String>,
    },
    /// A file of this computer that a program in the session offers the owner's phone.
    File {
        /// The offer. The phone begins the download with it.
        offer_id: OfferId,
        /// The file's cleaned name, or null where the item no longer holds it.
        #[schemars(extend("maxLength" = 120))]
        name: Nullable<String>,
        /// The file's size when it was offered.
        #[schemars(extend("maxLength" = 9))]
        byte_len: U64,
    },
}

impl TryFrom<QuietItemWire> for QuietItem {
    type Error = &'static str;

    fn try_from(wire: QuietItemWire) -> Result<Self, Self::Error> {
        match wire {
            QuietItemWire::Link { address } => Ok(Self::Link { address }),
            QuietItemWire::File {
                offer_id,
                name,
                byte_len,
            } => {
                if let Some(name) = name.as_ref() {
                    check_offered_name(name)?;
                }
                check_offer_byte_len(byte_len)?;
                Ok(Self::File {
                    offer_id,
                    name,
                    byte_len,
                })
            }
        }
    }
}

/// What a source asks `item.create` to raise.
///
/// `Debug` prints no address and no path. A file's path is absolute, at most
/// [`crate::offer::OFFER_PATH_MAX_BYTES`] bytes, and holds no NUL: a path that breaks a bound is
/// refused when the input is read.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "form",
    rename_all = "snake_case",
    deny_unknown_fields,
    try_from = "ItemInputWire"
)]
pub enum ItemInput {
    /// A web address.
    Link {
        /// The address: `https`, printable ASCII, no credentials, at most
        /// [`MAX_ITEM_ADDRESS_BYTES`] bytes.
        address: String,
    },
    /// A file of this computer, by the path the command made absolute.
    File {
        /// The path. The worker opens it, and so does the control daemon when it stages the copy
        /// of an offer; no other part of the host does.
        path: String,
    },
}

impl ItemInput {
    /// Returns this input with its address or its path emptied: what the receipt journal keeps of
    /// it.
    #[must_use]
    pub fn redacted(&self) -> Self {
        match self {
            Self::Link { .. } => Self::Link {
                address: String::new(),
            },
            Self::File { .. } => Self::File {
                path: String::new(),
            },
        }
    }
}

impl fmt::Debug for ItemInput {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Link { .. } => formatter
                .debug_struct("Link")
                .field("address", &"<address>")
                .finish(),
            Self::File { .. } => formatter
                .debug_struct("File")
                .field("path", &"<path>")
                .finish(),
        }
    }
}

/// What [`ItemInput`] is read through, so that a path outside the offer's bounds is refused where
/// the input is read. The schema carries the path's length; the rest of the rule is the check's.
#[derive(Deserialize, JsonSchema)]
#[serde(tag = "form", rename_all = "snake_case", deny_unknown_fields)]
enum ItemInputWire {
    /// A web address.
    Link {
        /// The address: `https`, printable ASCII, no credentials, at most
        /// [`MAX_ITEM_ADDRESS_BYTES`] bytes.
        address: String,
    },
    /// A file of this computer, by the path the command made absolute.
    File {
        /// The path. The worker opens it, and so does the control daemon when it stages the copy
        /// of an offer; no other part of the host does.
        #[schemars(extend("maxLength" = 4096))]
        path: String,
    },
}

impl TryFrom<ItemInputWire> for ItemInput {
    type Error = &'static str;

    fn try_from(wire: ItemInputWire) -> Result<Self, Self::Error> {
        match wire {
            ItemInputWire::Link { address } => Ok(Self::Link { address }),
            ItemInputWire::File { path } => {
                check_offer_path(&path)?;
                Ok(Self::File { path })
            }
        }
    }
}

/// Checks the address of a link item.
///
/// An address is `https`, with a host and no credentials, in printable ASCII with no space, and at
/// most [`MAX_ITEM_ADDRESS_BYTES`] bytes: no character that turns or hides text reaches a phone's
/// words. A refusal is a fixed sentence and never repeats what was checked.
///
/// # Errors
///
/// Returns [`QuestionFormError`] with the fixed sentence of the first rule the address breaks.
pub fn check_link_address(address: &str) -> Result<(), QuestionFormError> {
    if address.len() > MAX_ITEM_ADDRESS_BYTES {
        return Err(refuse(format!(
            "a link address is at most {MAX_ITEM_ADDRESS_BYTES} bytes"
        )));
    }
    if !address.bytes().all(|byte| (0x21..=0x7e).contains(&byte)) {
        return Err(refuse(
            "a link address is printable ASCII with no space or control character",
        ));
    }
    let Some(rest) = address.strip_prefix("https://") else {
        return Err(refuse("a link address starts with https://"));
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.contains('@') {
        return Err(refuse("a link address carries no credentials"));
    }
    if authority.is_empty() || authority.starts_with(':') {
        return Err(refuse("a link address names a host"));
    }
    Ok(())
}

/// How urgent an alert is.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum AlertSeverity {
    /// Something worth knowing.
    Info,
    /// Something that may need attention.
    Warning,
    /// Something that went wrong.
    Error,
}

impl AlertSeverity {
    /// Returns the stable wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Warning => "warning",
            Self::Error => "error",
        }
    }

    /// Returns the severity for a wire string.
    #[must_use]
    pub fn from_wire(value: &str) -> Option<Self> {
        match value {
            "info" => Some(Self::Info),
            "warning" => Some(Self::Warning),
            "error" => Some(Self::Error),
            _ => None,
        }
    }
}

impl fmt::Display for AlertSeverity {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// One alert. It reports; it asks for nothing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Alert {
    /// The source's own de-duplication identifier.
    pub dedup_id: String,
    /// The session it belongs to.
    pub session_id: SessionId,
    /// The verified source, and the unverified label beside it.
    pub source: QuestionSource,
    /// The concise text.
    pub text: String,
    /// How urgent it is.
    pub severity: AlertSeverity,
    /// A link into this host's own session, when the source supplied one.
    pub safe_session_link: Nullable<String>,
    /// When it was raised.
    pub created_at_ms: TimestampMs,
}

/// The opaque token that lets one verified source poll or cancel its own question.
///
/// It is not authority over a session and it is not an answer: it permits exactly the two reads
/// and the one cancellation that belong to the question it was issued for, and only from the same
/// verified application. Section 11 keeps it out of events, push payloads, backups and logs, so
/// this type prints as a redaction and carries no `Display`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct CallerToken(Bytes);

impl CallerToken {
    /// Wraps token bytes.
    #[must_use]
    pub const fn new(bytes: Vec<u8>) -> Self {
        Self(Bytes::new(bytes))
    }

    /// Returns the bytes.
    #[must_use]
    pub fn as_slice(&self) -> &[u8] {
        self.0.as_slice()
    }

    /// Returns true when the token is the right length to be one this host issued.
    #[must_use]
    pub fn is_well_formed(&self) -> bool {
        self.0.len() == CALLER_TOKEN_BYTES
    }
}

impl fmt::Debug for CallerToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("CallerToken(redacted)")
    }
}

/// Parameters of `question.create`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QuestionCreateParams {
    /// The session the source believes it is in. The host checks the binding regardless.
    pub session_id: SessionId,
    /// The caller's own unpredictable identifier for this request.
    ///
    /// De-duplication is by the verified originating application and this value together. A caller
    /// label is not part of it.
    pub request_id: String,
    /// The caller's label for itself. Unverified.
    pub agent_name: Nullable<String>,
    /// The concise decision context.
    pub context: String,
    /// The question itself.
    pub question: String,
    /// What kind of answer it asks for.
    pub kind: QuestionKind,
    /// The choices, for a `select`. The free-text option is added by the host.
    pub choices: Vec<QuestionChoice>,
    /// How long the question should live. Bounded by [`MAX_EXPIRY`] and by the source's own
    /// lifetime.
    pub requested_expiry_ms: Nullable<DurationMs>,
    /// How long to wait for an answer before returning the pending question. Bounded by
    /// [`MAX_CREATE_WAIT`].
    pub wait_ms: Nullable<DurationMs>,
}

/// The result of `question.create`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QuestionCreateResult {
    /// The durable question.
    pub question: Question,
    /// The token that lets this source poll and cancel it.
    pub caller_token: CallerToken,
    /// True when an exact duplicate returned the existing question rather than creating one.
    pub deduplicated: bool,
}

/// Parameters of `question.read_own`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QuestionReadOwnParams {
    /// The session.
    pub session_id: SessionId,
    /// The question.
    pub question_id: QuestionId,
    /// The token issued when it was created.
    pub caller_token: CallerToken,
    /// How long to wait for a change before answering with the question as it stands.
    ///
    /// A wait that times out returns the same durable question. It does not recreate it, and it
    /// does not notify anybody again.
    pub wait_ms: Nullable<DurationMs>,
}

/// The result of `question.read_own` and `question.cancel_own`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QuestionOwnResult {
    /// The question as it now stands.
    pub question: Question,
}

/// Parameters of `question.cancel_own`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QuestionCancelOwnParams {
    /// The session.
    pub session_id: SessionId,
    /// The question.
    pub question_id: QuestionId,
    /// The token issued when it was created.
    pub caller_token: CallerToken,
}

/// Parameters of `alert.create`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AlertCreateParams {
    /// The session.
    pub session_id: SessionId,
    /// The source's de-duplication identifier.
    pub dedup_id: String,
    /// The caller's label for itself. Unverified.
    pub agent_name: Nullable<String>,
    /// The concise text.
    pub text: String,
    /// How urgent it is.
    pub severity: AlertSeverity,
    /// A link into this host's own session, when there is one.
    pub safe_session_link: Nullable<String>,
}

/// The result of `alert.create`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AlertCreateResult {
    /// The alert.
    pub alert: Alert,
    /// True when an exact duplicate returned the existing alert rather than raising one.
    pub deduplicated: bool,
}

/// Parameters of `item.create`.
///
/// `Debug` prints no address: the item's own `Debug` is redacted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ItemCreateParams {
    /// The session the source believes it is in. The host checks the binding regardless.
    pub session_id: SessionId,
    /// The caller's own unpredictable identifier for this request.
    ///
    /// One identifier is one item: a retry with the same address returns the first item, and a
    /// changed address under it is a conflict.
    pub request_id: String,
    /// The caller's label for itself. Unverified.
    pub agent_name: Nullable<String>,
    /// What to raise.
    pub item: ItemInput,
}

impl ItemCreateParams {
    /// Returns these parameters with the address emptied: what the receipt journal keeps.
    #[must_use]
    pub fn redacted(&self) -> Self {
        Self {
            item: self.item.redacted(),
            ..self.clone()
        }
    }
}

/// The result of `item.create`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ItemCreateResult {
    /// The item as the host keeps it: its address is null, since a source already holds it.
    pub item: Question,
    /// True when an exact retry returned the first item rather than raising another.
    pub deduplicated: bool,
}

/// Parameters of `question.read`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QuestionReadParams {
    /// The session.
    pub session_id: SessionId,
    /// One question, or null for every question this actor may see.
    pub question_id: Nullable<QuestionId>,
    /// True to include questions that have already been resolved.
    pub include_resolved: bool,
}

/// The result of `question.read`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QuestionReadResult {
    /// The questions, oldest first.
    pub questions: Vec<Question>,
}

/// Parameters of `question.answer`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QuestionAnswerParams {
    /// The session.
    pub session_id: SessionId,
    /// The question.
    pub question_id: QuestionId,
    /// The revision the person was shown. A different current revision is refused.
    pub expected_revision: QuestionRevision,
    /// The answer.
    pub answer: QuestionAnswer,
}

/// Parameters of `question.cancel`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QuestionCancelParams {
    /// The session.
    pub session_id: SessionId,
    /// The question.
    pub question_id: QuestionId,
    /// The revision the person was shown.
    pub expected_revision: QuestionRevision,
}

/// The result of `question.answer` and `question.cancel`.
///
/// The first five members are the host's own record of the resolution. They carry no content an
/// application or a person wrote, so every caller that took the action is told them. `question` is
/// the question as it now stands, and null means the host withheld it: what a question asks, the
/// context it gives, its choices, who asked it and what was answered are session content, and the
/// host shows them under the caller's present view authority and history scope. A caller that
/// sent the answer already holds what it said.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QuestionResolveResult {
    /// The question's identity.
    pub question_id: QuestionId,
    /// Its revision after the resolution.
    pub revision: QuestionRevision,
    /// Where it stands now.
    pub state: QuestionState,
    /// The session that owns it.
    pub session_id: SessionId,
    /// When it reached a terminal state.
    pub resolved_at_ms: Nullable<TimestampMs>,
    /// The question as it now stands, or null where the host withheld it from this caller.
    pub question: Nullable<Question>,
}

impl QuestionResolveResult {
    /// Returns the result that shows `question` in full.
    #[must_use]
    pub fn whole(question: Question) -> Self {
        let mut result = Self::record_of(&question);
        result.question = Nullable::some(question);
        result
    }

    /// Returns the result of this resolution with the question withheld.
    #[must_use]
    pub fn withheld(&self) -> Self {
        Self {
            question_id: self.question_id,
            revision: self.revision,
            state: self.state,
            session_id: self.session_id,
            resolved_at_ms: self.resolved_at_ms,
            question: Nullable::null(),
        }
    }

    /// Returns the question, when the host showed it.
    #[must_use]
    pub fn question(&self) -> Option<&Question> {
        self.question.as_ref()
    }

    /// Returns the question, when the host showed it, and consumes the result.
    #[must_use]
    pub fn into_question(self) -> Option<Question> {
        self.question.0
    }

    fn record_of(question: &Question) -> Self {
        Self {
            question_id: question.question_id,
            revision: question.revision,
            state: question.state,
            session_id: question.session_id,
            resolved_at_ms: question.resolved_at_ms,
            question: Nullable::null(),
        }
    }
}

/// What happened to a question, for the attention feed.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum QuestionEventKind {
    /// A verified source created it.
    Created,
    /// A person answered it.
    Answered,
    /// It was withdrawn.
    Cancelled,
    /// Its deadline passed or its source went.
    Expired,
}

impl QuestionEventKind {
    /// Returns the event type this kind is published as.
    #[must_use]
    pub const fn event_type(self) -> &'static str {
        match self {
            Self::Created => "question.created",
            Self::Answered => "question.answered",
            Self::Cancelled => "question.cancelled",
            Self::Expired => "question.expired",
        }
    }
}

/// One question transition, as the attention engine reads it.
///
/// Section 25's idle reminder fires after five minutes of a *verified pending* request, so the
/// event carries the moment the question became pending and whether its source was verified.
/// Nothing here is the reminder itself; the attention engine owns that rule.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QuestionEvent {
    /// What happened.
    pub kind: QuestionEventKind,
    /// The question at this revision.
    pub question: Question,
    /// When the question first became pending, which is when its idle timer starts.
    pub pending_since_ms: TimestampMs,
    /// When this transition was recorded.
    pub recorded_at_ms: TimestampMs,
}

/// A question payload that failed the contract before it became a resource.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuestionFormError(String);

impl QuestionFormError {
    /// Returns the sentence a caller is shown.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for QuestionFormError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for QuestionFormError {}

fn refuse(message: impl Into<String>) -> QuestionFormError {
    QuestionFormError(message.into())
}

/// Builds the choice list a question of this kind actually carries.
///
/// The free-text option is appended by the host, whatever the source sent, and a source that sends
/// its own copy of it is refused rather than silently corrected: a caller that thought it was
/// naming its own option under that identifier would otherwise get the host's.
///
/// # Errors
///
/// Returns [`QuestionFormError`] when the count, the identifiers or the labels break section 11's
/// rules for this kind.
pub fn build_choices(
    kind: QuestionKind,
    supplied: &[QuestionChoice],
) -> Result<Vec<QuestionChoice>, QuestionFormError> {
    match kind {
        QuestionKind::Item => {
            return Err(refuse(
                "an item is raised by item.create, not by a question",
            ));
        }
        QuestionKind::Input | QuestionKind::Confirm => {
            if !supplied.is_empty() {
                return Err(refuse(format!(
                    "a {kind} question carries no choices of its own"
                )));
            }
        }
        QuestionKind::Select => {
            if supplied.len() < MIN_SELECT_CHOICES || supplied.len() > MAX_SELECT_CHOICES {
                return Err(refuse(format!(
                    "a select question offers {MIN_SELECT_CHOICES} to {MAX_SELECT_CHOICES} \
                     choices, and this one offers {}",
                    supplied.len()
                )));
            }
        }
    }
    let mut choices = Vec::with_capacity(supplied.len() + 1);
    for choice in supplied {
        if choice.choice_id == SOMETHING_ELSE_CHOICE {
            return Err(refuse(format!(
                "{SOMETHING_ELSE_CHOICE} is the free-text option every form carries; it cannot be \
                 one of the listed choices"
            )));
        }
        if choice.choice_id.is_empty() || choice.choice_id.len() > MAX_CHOICE_LABEL_BYTES {
            return Err(refuse(
                "a choice identifier is 1 to 256 bytes of text".to_owned(),
            ));
        }
        if choice.label.trim().is_empty() || choice.label.len() > MAX_CHOICE_LABEL_BYTES {
            return Err(refuse(
                "a choice label is 1 to 256 bytes of text".to_owned(),
            ));
        }
        if choices
            .iter()
            .any(|existing: &QuestionChoice| existing.choice_id == choice.choice_id)
        {
            return Err(refuse(format!(
                "choice {} appears twice, and a choice identifier is stable",
                choice.choice_id
            )));
        }
        choices.push(choice.clone());
    }
    if kind.carries_something_else() {
        choices.push(QuestionChoice::something_else());
    }
    Ok(choices)
}

/// Checks the text a source supplied.
///
/// # Errors
///
/// Returns [`QuestionFormError`] when a field is empty where it must not be, or longer than its
/// bound.
pub fn check_text(params: &QuestionCreateParams) -> Result<(), QuestionFormError> {
    if params.request_id.trim().is_empty() || params.request_id.len() > 256 {
        return Err(refuse(
            "a request identifier is 1 to 256 bytes of text, and is the caller's own \
             unpredictable value",
        ));
    }
    if params.question.trim().is_empty() {
        return Err(refuse("a question asks something"));
    }
    if params.question.len() > MAX_QUESTION_BYTES {
        return Err(refuse(format!(
            "a question is at most {MAX_QUESTION_BYTES} bytes"
        )));
    }
    if params.context.len() > MAX_CONTEXT_BYTES {
        return Err(refuse(format!(
            "decision context is at most {MAX_CONTEXT_BYTES} bytes"
        )));
    }
    if let Some(name) = params.agent_name.as_ref()
        && (name.trim().is_empty() || name.len() > MAX_AGENT_NAME_BYTES)
    {
        return Err(refuse(format!(
            "an agent label is 1 to {MAX_AGENT_NAME_BYTES} bytes of text"
        )));
    }
    Ok(())
}

/// Checks an answer against the question it is for.
///
/// # Errors
///
/// Returns [`QuestionFormError`] when the arm does not belong to this kind, names a choice the
/// question does not offer, or carries more than [`MAX_ANSWER_BYTES`].
pub fn check_answer(question: &Question, answer: &QuestionAnswer) -> Result<(), QuestionFormError> {
    if question.kind == QuestionKind::Item {
        return Err(refuse("an item takes no answer"));
    }
    if let Some(text) = answer.text() {
        if text.len() > MAX_ANSWER_BYTES {
            return Err(refuse(format!(
                "an answer is at most {MAX_ANSWER_BYTES} bytes"
            )));
        }
        if text.is_empty() {
            return Err(refuse("an answer carries the text the person wrote"));
        }
    }
    match answer {
        QuestionAnswer::Input { .. } => {
            if question.kind != QuestionKind::Input {
                return Err(refuse(format!(
                    "a {} question is not answered with free text; use the free-text option",
                    question.kind
                )));
            }
        }
        QuestionAnswer::Choice { choice_id } => {
            if question.kind != QuestionKind::Select {
                return Err(refuse(format!(
                    "a {} question offers no listed choices",
                    question.kind
                )));
            }
            if choice_id == SOMETHING_ELSE_CHOICE {
                return Err(refuse(
                    "the free-text option is answered with its own text, not as a listed choice",
                ));
            }
            if question.choice(choice_id).is_none() {
                return Err(refuse(format!(
                    "this question does not offer choice {choice_id}"
                )));
            }
        }
        QuestionAnswer::Decision { .. } => {
            if question.kind != QuestionKind::Confirm {
                return Err(refuse(format!(
                    "a {} question is not answered yes or no",
                    question.kind
                )));
            }
        }
        QuestionAnswer::Other { .. } => {
            if !question.kind.carries_something_else() {
                return Err(refuse(format!(
                    "a {} question has no free-text option beside itself",
                    question.kind
                )));
            }
        }
    }
    Ok(())
}

/// Returns the expiry a creation gets, bounded by the host's own ceiling.
#[must_use]
pub fn bounded_expiry(requested: Option<DurationMs>) -> DurationMs {
    match requested {
        None => DEFAULT_EXPIRY,
        Some(asked) if asked.get() == 0 || asked.get() > MAX_EXPIRY.get() => MAX_EXPIRY,
        Some(asked) => asked,
    }
}

/// Returns how long one call may wait, bounded by the host's ceiling.
#[must_use]
pub fn bounded_wait(requested: Option<DurationMs>, ceiling: DurationMs) -> DurationMs {
    match requested {
        None => DurationMs::new(DEFAULT_WAIT.get().min(ceiling.get())),
        Some(asked) => DurationMs::new(asked.get().min(ceiling.get())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choice(id: &str) -> QuestionChoice {
        QuestionChoice {
            choice_id: id.to_owned(),
            label: format!("Label {id}"),
        }
    }

    /// A pending question of `kind`, carrying the choices the host builds for that kind.
    fn question(kind: QuestionKind, supplied: &[QuestionChoice]) -> Question {
        use crate::identity::ProcessStartSource;
        use crate::scalars::Uuid;

        Question {
            question_id: QuestionId::new(Uuid::from_bytes([1; 16])),
            revision: QuestionRevision::new(1),
            state: QuestionState::Pending,
            session_id: SessionId::new(Uuid::from_bytes([2; 16])),
            session_epoch: SessionEpoch::V1,
            kind,
            context: String::new(),
            question: "which one?".to_owned(),
            choices: build_choices(kind, supplied).expect("a well-formed question"),
            source: QuestionSource {
                application_instance_id: ApplicationInstanceId::new(Uuid::from_bytes([3; 16])),
                process: ProcessStartIdentity::new(7, ProcessStartSource::LinuxProcStat, 11),
                executable: Nullable::null(),
                agent_label: Nullable::null(),
                connection_id: ConnectionId::new(Uuid::from_bytes([4; 16])),
                launch_channel: false,
                session_member: true,
                ancestry: true,
                agent_binding_revision: Nullable::null(),
            },
            created_at_ms: TimestampMs::new(0),
            expires_at_ms: TimestampMs::new(DEFAULT_EXPIRY.get()),
            answer: Nullable::null(),
            resolved_at_ms: Nullable::null(),
            item: Nullable::null(),
        }
    }

    const SECRET_ADDRESS: &str = "https://example.test/sign-in?code=hush-8f3a";

    /// A pending link item that holds `address`, as a reader that may see it is shown it.
    fn item_question(address: Option<&str>) -> Question {
        let mut item = question(QuestionKind::Input, &[]);
        item.kind = QuestionKind::Item;
        item.question = ITEM_QUESTION_TEXT.to_owned();
        item.item = Nullable::some(QuietItem::Link {
            address: Nullable(address.map(str::to_owned)),
        });
        item
    }

    /// A question is `input`, `select` or `confirm`, or the quiet item, and no other kind is read.
    #[test]
    fn a_question_is_input_select_confirm_or_the_quiet_item_and_nothing_else() {
        for (kind, wire) in [
            (QuestionKind::Input, "input"),
            (QuestionKind::Select, "select"),
            (QuestionKind::Confirm, "confirm"),
            (QuestionKind::Item, "item"),
        ] {
            assert_eq!(kind.as_str(), wire);
            assert_eq!(
                serde_json::from_value::<QuestionKind>(serde_json::json!(wire)).expect("a kind"),
                kind
            );
        }
        for unknown in ["multi_select", "approval", "yes_no", ""] {
            assert!(
                serde_json::from_value::<QuestionKind>(serde_json::json!(unknown)).is_err(),
                "{unknown:?} is not a question kind"
            );
        }
    }

    /// KR-REQ-11.59: an answer carries at most 16 KiB of text, whichever text arm it arrives in,
    /// and the free-text arm is answerable on every `select` and `confirm` and on nothing else.
    ///
    /// KR-ACC-018, the parts about select/other and confirm/other: the free-text answer is accepted
    /// on a select and on a confirm, within 16 KiB, and on no input question, and the free-text
    /// option is never answered as a listed choice. This is the validation of the answer; the case
    /// that answers a confirm with it through the tools is in kr-cli's contact tests.
    #[test]
    fn an_answer_is_one_arm_of_the_union_and_at_most_sixteen_kibibytes() {
        let input = question(QuestionKind::Input, &[]);
        let select = question(QuestionKind::Select, &[choice("a"), choice("b")]);
        let confirm = question(QuestionKind::Confirm, &[]);
        let at_limit = "x".repeat(MAX_ANSWER_BYTES);
        let over_limit = "x".repeat(MAX_ANSWER_BYTES + 1);
        assert_eq!(MAX_ANSWER_BYTES, 16 * 1024);

        // The two text arms: exactly the limit is accepted, one byte more is refused.
        let typed = |text: &str| QuestionAnswer::Input {
            text: text.to_owned(),
        };
        let other = |text: &str| QuestionAnswer::Other {
            text: text.to_owned(),
        };
        assert!(check_answer(&input, &typed(&at_limit)).is_ok());
        assert!(check_answer(&input, &typed(&over_limit)).is_err());
        for form in [&select, &confirm] {
            assert!(
                check_answer(form, &other(&at_limit)).is_ok(),
                "{}",
                form.kind
            );
            assert!(
                check_answer(form, &other(&over_limit)).is_err(),
                "{}",
                form.kind
            );
        }
        // The limit is on bytes, not characters: 4,097 four-byte characters are over it.
        assert!(check_answer(&input, &typed(&"\u{1F600}".repeat(4 * 1024 + 1))).is_err());

        // Each arm answers its own kind. A listed choice is the select's; a decision is the
        // confirm's; the free-text arm is never folded into a listed choice.
        let chosen = QuestionAnswer::Choice {
            choice_id: "a".to_owned(),
        };
        let decided = QuestionAnswer::Decision { decided: true };
        assert!(check_answer(&select, &chosen).is_ok());
        assert!(check_answer(&confirm, &chosen).is_err());
        assert!(check_answer(&confirm, &decided).is_ok());
        assert!(check_answer(&select, &decided).is_err());
        assert!(check_answer(&input, &other("free text")).is_err());
        assert!(
            check_answer(
                &select,
                &QuestionAnswer::Choice {
                    choice_id: SOMETHING_ELSE_CHOICE.to_owned()
                }
            )
            .is_err(),
            "the free-text option is answered with its own text, not as a listed choice"
        );
    }

    /// KR-REQ-11.59: "Something else" is on every `select` and `confirm`, added by the host.
    #[test]
    fn every_select_and_confirm_carries_the_free_text_option() {
        let select = build_choices(QuestionKind::Select, &[choice("a"), choice("b")]).expect("ok");
        assert_eq!(select.len(), 3);
        assert_eq!(select[2].choice_id, SOMETHING_ELSE_CHOICE);

        let confirm = build_choices(QuestionKind::Confirm, &[]).expect("ok");
        assert_eq!(confirm, vec![QuestionChoice::something_else()]);

        let input = build_choices(QuestionKind::Input, &[]).expect("ok");
        assert!(input.is_empty());
    }

    /// KR-REQ-11.59: a source cannot supply, and so cannot replace or remove, the free-text option.
    #[test]
    fn a_source_cannot_supply_its_own_free_text_option() {
        let error = build_choices(
            QuestionKind::Select,
            &[choice("a"), QuestionChoice::something_else()],
        )
        .expect_err("refused");
        assert!(error.message().contains(SOMETHING_ELSE_CHOICE));
    }

    /// KR-REQ-11.59: a select offers two to twelve listed choices.
    #[test]
    fn a_select_offers_between_two_and_twelve_choices() {
        assert!(build_choices(QuestionKind::Select, &[choice("a")]).is_err());
        let many: Vec<QuestionChoice> = (0..13).map(|index| choice(&index.to_string())).collect();
        assert!(build_choices(QuestionKind::Select, &many).is_err());
        let twelve: Vec<QuestionChoice> = (0..12).map(|index| choice(&index.to_string())).collect();
        assert!(build_choices(QuestionKind::Select, &twelve).is_ok());
    }

    /// A resolved question with text in every place a person or an application wrote some.
    fn resolved_question() -> Question {
        let mut resolved = question(QuestionKind::Select, &[choice("deploy"), choice("wait")]);
        resolved.state = QuestionState::Answered;
        resolved.revision = QuestionRevision::new(2);
        resolved.context = "the nightly build is green".to_owned();
        resolved.source.executable = Nullable::some("/opt/agent/bin/agent".to_owned());
        resolved.source.agent_label = Nullable::some("the release agent".to_owned());
        resolved.resolved_at_ms = Nullable::some(TimestampMs::new(9_000));
        resolved.answer = Nullable::some(AnswerRecord {
            answer: QuestionAnswer::Other {
                text: "ship it after lunch".to_owned(),
            },
            actor_id: ActorId::new("device:test").expect("a principal"),
            device_id: Nullable::null(),
            question_revision: QuestionRevision::new(1),
            answered_at_ms: TimestampMs::new(9_000),
        });
        resolved
    }

    /// KR-REQ-10.49: a resolution result shows the question whole, and its record of the
    /// resolution agrees with the question it shows.
    #[test]
    fn a_whole_resolution_result_shows_the_question_and_its_record_agrees() {
        let resolved = resolved_question();
        let result = QuestionResolveResult::whole(resolved.clone());
        assert_eq!(result.question_id, resolved.question_id);
        assert_eq!(result.revision, resolved.revision);
        assert_eq!(result.state, QuestionState::Answered);
        assert_eq!(result.session_id, resolved.session_id);
        assert_eq!(result.resolved_at_ms, resolved.resolved_at_ms);
        assert_eq!(result.question(), Some(&resolved));
        let json = serde_json::to_value(&result).expect("encodes");
        let decoded: QuestionResolveResult = serde_json::from_value(json).expect("decodes");
        assert_eq!(decoded, result);
        assert_eq!(decoded.into_question(), Some(resolved));
    }

    /// KR-REQ-10.49: a withheld resolution result says so with a null question and carries no word
    /// of the question, the choices, the answer or the source, while the host's own record of the
    /// resolution stays.
    #[test]
    fn a_withheld_resolution_result_is_null_and_carries_none_of_the_content() {
        let resolved = resolved_question();
        let whole = QuestionResolveResult::whole(resolved.clone());
        let withheld = whole.withheld();
        assert_eq!(withheld.question(), None);
        assert_eq!(withheld.question_id, resolved.question_id);
        assert_eq!(withheld.revision, resolved.revision);
        assert_eq!(withheld.state, QuestionState::Answered);
        assert_eq!(withheld.session_id, resolved.session_id);
        assert_eq!(withheld.resolved_at_ms, resolved.resolved_at_ms);

        let json = serde_json::to_value(&withheld).expect("encodes");
        assert_eq!(json["question"], serde_json::Value::Null);
        let text = json.to_string();
        for content in [
            "which one?",
            "the nightly build is green",
            "Label deploy",
            "Label wait",
            "ship it after lunch",
            "/opt/agent/bin/agent",
            "the release agent",
            "device:test",
        ] {
            assert!(!text.contains(content), "{content:?} is in {text}");
        }
        let decoded: QuestionResolveResult = serde_json::from_value(json).expect("decodes");
        assert_eq!(decoded, withheld);

        // A resolution whose question was withheld stays withheld when withheld again.
        assert_eq!(withheld.withheld(), withheld);
    }

    #[test]
    fn a_caller_token_does_not_print_itself() {
        let token = CallerToken::new(vec![7; CALLER_TOKEN_BYTES]);
        assert_eq!(format!("{token:?}"), "CallerToken(redacted)");
        assert!(token.is_well_formed());
    }

    #[test]
    fn an_expiry_is_bounded_by_a_day() {
        assert_eq!(bounded_expiry(None), DEFAULT_EXPIRY);
        assert_eq!(bounded_expiry(Some(DurationMs::new(0))), MAX_EXPIRY);
        assert_eq!(
            bounded_expiry(Some(DurationMs::new(MAX_EXPIRY.get() + 1))),
            MAX_EXPIRY
        );
        assert_eq!(
            bounded_expiry(Some(DurationMs::new(60_000))),
            DurationMs::new(60_000)
        );
    }

    #[test]
    fn a_wait_is_bounded_by_the_host_ceiling() {
        assert_eq!(bounded_wait(None, MAX_WAIT), DEFAULT_WAIT);
        assert_eq!(
            bounded_wait(None, DurationMs::new(1_000)),
            DurationMs::new(1_000)
        );
        assert_eq!(
            bounded_wait(Some(DurationMs::new(u64::MAX)), MAX_WAIT),
            MAX_WAIT
        );
    }

    /// An ordinary question is byte for byte what a reader built before the item kind reads: it
    /// carries no `item` member. An item carries one, and it reads back whole.
    #[test]
    fn an_ordinary_question_carries_no_item_member_and_an_item_reads_back() {
        let ordinary = serde_json::to_value(question(QuestionKind::Input, &[])).expect("encodes");
        assert!(
            ordinary.get("item").is_none(),
            "an ordinary question has no item member"
        );
        let item = item_question(Some(SECRET_ADDRESS));
        let json = serde_json::to_value(&item).expect("encodes");
        assert_eq!(json["kind"], "item");
        assert_eq!(json["item"]["form"], "link");
        assert_eq!(json["item"]["address"], SECRET_ADDRESS);
        let decoded: Question = serde_json::from_value(json).expect("decodes");
        assert_eq!(decoded, item);
        // A question that never carried the member still reads, as null.
        let mut older =
            serde_json::to_value(question(QuestionKind::Confirm, &[])).expect("encodes");
        older.as_object_mut().expect("an object").remove("item");
        let read: Question = serde_json::from_value(older).expect("decodes");
        assert!(!read.item.is_present());
    }

    /// A form of an item that this build does not list, and a member beside the address, fail the
    /// read rather than being dropped.
    #[test]
    fn an_item_of_another_form_or_with_another_member_is_refused() {
        for body in [
            serde_json::json!({"form": "offer", "address": null}),
            serde_json::json!({"form": "link", "address": null, "title": "x"}),
            serde_json::json!({"address": null}),
        ] {
            assert!(
                serde_json::from_value::<QuietItem>(body.clone()).is_err(),
                "{body}"
            );
        }
    }

    /// No `Debug` of an item's types, of the question that holds one, or of the parameters that
    /// raise one prints the address. Emptying the address leaves the record the stores keep.
    #[test]
    fn nothing_that_holds_an_address_prints_it() {
        let item = item_question(Some(SECRET_ADDRESS));
        let params = ItemCreateParams {
            session_id: item.session_id,
            request_id: "request-1".to_owned(),
            agent_name: Nullable::null(),
            item: ItemInput::Link {
                address: SECRET_ADDRESS.to_owned(),
            },
        };
        let result = ItemCreateResult {
            item: item.clone(),
            deduplicated: false,
        };
        for printed in [
            format!("{item:?}"),
            format!("{:?}", item.item),
            format!("{params:?}"),
            format!("{:?}", params.item),
            format!("{result:?}"),
        ] {
            assert!(!printed.contains("hush-8f3a"), "{printed}");
            assert!(!printed.contains("example.test"), "{printed}");
        }
        let emptied = item.clone().without_address();
        assert_eq!(
            emptied.item,
            Nullable::some(QuietItem::Link {
                address: Nullable::null()
            })
        );
        assert!(
            !serde_json::to_string(&emptied)
                .expect("encodes")
                .contains("hush")
        );
        let redacted = params.redacted();
        assert_eq!(redacted.request_id, params.request_id);
        assert_eq!(
            redacted.item,
            ItemInput::Link {
                address: String::new()
            }
        );
        assert!(
            !serde_json::to_string(&redacted)
                .expect("encodes")
                .contains("hush")
        );
    }

    const SECRET_FILE_NAME: &str = "payroll-hush-4c1d.pdf";
    const SECRET_FILE_PATH: &str = "/home/someone/private-dir-9b2e/payroll-hush-4c1d.pdf";

    /// A pending file item that holds `name`, as a reader that may see it is shown it.
    fn file_item_question(name: Option<&str>) -> Question {
        let mut item = question(QuestionKind::Input, &[]);
        item.kind = QuestionKind::Item;
        item.question = ITEM_FILE_QUESTION_TEXT.to_owned();
        item.item = Nullable::some(QuietItem::File {
            offer_id: OfferId::new(crate::scalars::Uuid::from_bytes([5; 16])),
            name: Nullable(name.map(str::to_owned)),
            byte_len: U64::new(4096),
        });
        item
    }

    /// A file item reads back with its offer, its name and its size, and refuses a member that is
    /// not its own.
    #[test]
    fn a_file_item_reads_back_and_refuses_another_member() {
        let item = file_item_question(Some(SECRET_FILE_NAME));
        let encoded = serde_json::to_value(&item.item).expect("encodes");
        assert_eq!(encoded["form"], "file");
        let back: Nullable<QuietItem> = serde_json::from_value(encoded.clone()).expect("decodes");
        assert_eq!(back, item.item);
        let mut with_a_path = encoded;
        with_a_path["path"] = serde_json::json!("/x");
        assert!(serde_json::from_value::<QuietItem>(with_a_path).is_err());
        assert_eq!(
            item.item.0.as_ref().map(QuietItem::form),
            Some(ItemForm::File)
        );
    }

    /// A file item as a reader is shown it, read with one member changed.
    fn read_file_item(
        member: &str,
        value: serde_json::Value,
    ) -> Result<QuietItem, serde_json::Error> {
        let item = file_item_question(Some(SECRET_FILE_NAME)).item;
        let mut object = serde_json::to_value(&item).expect("encodes");
        object[member] = value;
        serde_json::from_value(object)
    }

    /// A file item's name is at most the name bound and exactly what the cleaner makes of it; a
    /// name that is null stays null.
    #[test]
    fn a_file_item_refuses_a_name_the_cleaner_would_change_or_that_is_too_long() {
        let at_limit = "n".repeat(crate::offer::OFFER_NAME_MAX_BYTES);
        assert!(read_file_item("name", serde_json::json!(at_limit)).is_ok());
        let over = "n".repeat(crate::offer::OFFER_NAME_MAX_BYTES + 1);
        assert!(read_file_item("name", serde_json::json!(over)).is_err());
        assert!(read_file_item("name", serde_json::Value::Null).is_ok());
        for changed in [
            "",
            "a/b",
            "a\\b",
            "..",
            "con",
            "a\u{202E}b",
            "trailing.",
            "trailing ",
            "a\0b",
        ] {
            assert!(
                read_file_item("name", serde_json::json!(changed)).is_err(),
                "{changed:?}"
            );
        }
        assert!(read_file_item("name", serde_json::json!("my report.pdf")).is_ok());
    }

    /// A file item's size is at most the offer's cap, and the cap itself is read.
    #[test]
    fn a_file_item_refuses_a_size_above_the_offer_cap() {
        let cap = crate::offer::OFFER_MAX_BYTES;
        assert!(read_file_item("byte_len", serde_json::json!(cap.to_string())).is_ok());
        assert!(read_file_item("byte_len", serde_json::json!((cap + 1).to_string())).is_err());
        assert!(read_file_item("byte_len", serde_json::json!(u64::MAX.to_string())).is_err());
    }

    /// The input that raises a file item takes an absolute path of at most the path bound with no
    /// NUL, and a refusal repeats no part of the path.
    #[test]
    fn an_item_input_refuses_a_path_that_is_not_absolute_within_its_bound_and_without_a_nul() {
        let read = |path: &str| {
            serde_json::from_value::<ItemInput>(serde_json::json!({ "form": "file", "path": path }))
        };
        let at_limit = format!("/{}", "d".repeat(crate::offer::OFFER_PATH_MAX_BYTES - 1));
        assert!(read(&at_limit).is_ok());
        let over = format!("/{}", "d".repeat(crate::offer::OFFER_PATH_MAX_BYTES));
        assert!(read(&over).is_err());
        assert!(read(SECRET_FILE_PATH).is_ok());
        assert!(read("C:\\Tasks\\files\\a.txt").is_ok());
        for bad in ["", "a.txt", "./a.txt", "../a.txt", "/a\0b"] {
            assert!(read(bad).is_err(), "{bad:?}");
        }
        let error = read("hush-3c9e/relative").expect_err("refused");
        assert!(!error.to_string().contains("hush"), "{error}");
        let link = serde_json::json!({ "form": "link", "address": SECRET_ADDRESS });
        assert!(serde_json::from_value::<ItemInput>(link).is_ok());
    }

    /// No `Debug` of a file item, of the question that holds one or of the input that raises one
    /// prints the name or the path, and emptying it leaves the form the stores keep.
    #[test]
    fn nothing_that_holds_a_file_name_or_a_path_prints_it() {
        let item = file_item_question(Some(SECRET_FILE_NAME));
        let input = ItemInput::File {
            path: SECRET_FILE_PATH.to_owned(),
        };
        for printed in [
            format!("{item:?}"),
            format!("{:?}", item.item),
            format!("{input:?}"),
            format!("{:?}", input.redacted()),
        ] {
            assert!(!printed.contains("hush"), "{printed}");
            assert!(!printed.contains("private-dir"), "{printed}");
        }
        assert_eq!(
            input.redacted(),
            ItemInput::File {
                path: String::new()
            }
        );
        let emptied = item.clone().without_address();
        let Some(QuietItem::File { name, byte_len, .. }) = emptied.item.0 else {
            panic!("a file item stays a file item");
        };
        assert!(!name.is_present());
        assert_eq!(byte_len, U64::new(4096));
    }

    /// An item question that carries no item member has no form, so no reach shows it.
    #[test]
    fn an_item_with_no_item_member_is_shown_to_nobody() {
        let mut bare = file_item_question(Some(SECRET_FILE_NAME));
        bare.item = Nullable::null();
        for (link, file) in [(false, false), (true, false), (false, true), (true, true)] {
            let reach = ItemReach { link, file };
            assert!(!bare.is_shown_with(reach), "{reach:?}");
        }
    }

    /// A reader is shown an item only when its reach shows the item's form: a device that selected
    /// the link capability alone is never shown a file, and an ordinary question is shown to all.
    #[test]
    fn a_reader_is_shown_an_item_only_when_its_reach_shows_the_form() {
        let link = item_question(Some(SECRET_ADDRESS));
        let file = file_item_question(Some(SECRET_FILE_NAME));
        let ordinary = question(QuestionKind::Input, &[]);
        let readers = [
            // (reach, shows the link, shows the file)
            (ItemReach::NONE, false, false),
            (
                ItemReach {
                    link: true,
                    file: false,
                },
                true,
                false,
            ),
            (
                ItemReach {
                    link: false,
                    file: true,
                },
                false,
                true,
            ),
            (
                ItemReach {
                    link: true,
                    file: true,
                },
                true,
                true,
            ),
        ];
        for (reach, link_shown, file_shown) in readers {
            assert_eq!(link.is_shown_with(reach), link_shown, "{reach:?}");
            assert_eq!(file.is_shown_with(reach), file_shown, "{reach:?}");
            assert!(ordinary.is_shown_with(reach), "{reach:?}");
        }
    }

    /// An item is raised by its own method: `question.create` builds no choices for it, and an item
    /// takes no answer of any arm.
    #[test]
    fn an_item_is_not_a_question_to_create_or_to_answer() {
        assert!(build_choices(QuestionKind::Item, &[]).is_err());
        assert!(build_choices(QuestionKind::Item, &[choice("a"), choice("b")]).is_err());
        let item = item_question(Some(SECRET_ADDRESS));
        for answer in [
            QuestionAnswer::Input {
                text: "x".to_owned(),
            },
            QuestionAnswer::Choice {
                choice_id: "a".to_owned(),
            },
            QuestionAnswer::Decision { decided: true },
            QuestionAnswer::Other {
                text: "x".to_owned(),
            },
        ] {
            assert!(check_answer(&item, &answer).is_err(), "{answer:?}");
        }
        assert!(QuestionKind::Item.is_gated());
        assert!(!QuestionKind::Input.is_gated());
        assert!(!QuestionKind::Item.carries_something_else());
    }

    /// An address is `https` with a host, no credentials, printable ASCII, at most 2,048 bytes; a
    /// refusal is a fixed sentence that never repeats the address.
    #[test]
    fn a_link_address_is_https_printable_ascii_without_credentials_and_bounded() {
        for good in [
            "https://example.test/",
            "https://example.test:8443/a/b?c=d#e",
            "https://sub.example.test",
            "https://[2001:db8::1]/path",
        ] {
            assert!(check_link_address(good).is_ok(), "{good}");
        }
        let at_limit = format!(
            "https://example.test/{}",
            "a".repeat(MAX_ITEM_ADDRESS_BYTES - 21)
        );
        assert_eq!(at_limit.len(), MAX_ITEM_ADDRESS_BYTES);
        assert!(check_link_address(&at_limit).is_ok());
        let over = format!("{at_limit}a");
        let bad = [
            "http://example.test/".to_owned(),
            "HTTPS://example.test/".to_owned(),
            "mailto:someone@example.test".to_owned(),
            "file:///etc/hosts".to_owned(),
            "javascript:alert(1)".to_owned(),
            "https://".to_owned(),
            "https:///path".to_owned(),
            "https://:443/".to_owned(),
            "https://user:pass@example.test/".to_owned(),
            "https://user@example.test/".to_owned(),
            "https://example.test\\@other.test/".to_owned(),
            "https://example.test/a b".to_owned(),
            " https://example.test/".to_owned(),
            "https://example.test/\n".to_owned(),
            "https://example.test/\u{0007}".to_owned(),
            "https://example.test/\u{202e}evil".to_owned(),
            "https://exämple.test/".to_owned(),
            "https://example.test/\u{7f}".to_owned(),
            over,
        ];
        for address in bad {
            let error = check_link_address(&address).expect_err("refused");
            let text = error.message();
            assert!(
                !text.contains("example"),
                "the refusal repeats the address: {text}"
            );
            assert!(
                !text.contains("pass"),
                "the refusal repeats the address: {text}"
            );
        }
    }
}
