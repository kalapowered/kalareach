//! Section 25's attention inbox, review acknowledgements and the changed-since-last-visit view.
//!
//! Three separate things travel through this module, and keeping them apart is most of the
//! contract:
//!
//! * **Attention** is what the host decided about typed events it observed. An item names the rule
//!   that raised it, the level it currently stands at and how many times the same condition
//!   recurred. It is a statement about the host's own events, never an authority to act.
//! * **Review** is a person's acknowledgement, bound to the exact version they looked at.
//!   Section 14 makes promotion a separate authorised action: acknowledging a review approves no
//!   command, applies no patch and changes no Git state, and nothing in this module can express
//!   any of those.
//! * **A visit** is where one actor's attention had got to. The changed-since-last-visit view
//!   compares that cursor with the semantic events the host still retains, and states an omitted
//!   range as a gap rather than closing over it.
//!
//! # An application notice is not an approval
//!
//! An `OSC 9`, `OSC 99` or `OSC 777` sequence is an application asking for a notification. Any
//! process writing to the terminal can emit one, so [`AttentionItem::trusted`] is false for every
//! item the [`AttentionRule::ApplicationNotice`] rule raised, and the rule cannot raise any other
//! kind of item. Nothing a notice says makes it a pending approval.
//!
//! # Quiet hours are a UTC window
//!
//! [`QuietHours`] is expressed in minutes of the UTC day so the host needs no time-zone database to
//! decide whether it is inside one. A client converts its own local window before it sets them and
//! may record the zone it converted from in [`QuietHours::zone`], which the host stores and returns
//! unchanged and never interprets. Quiet hours suppress audible delivery; they never drop an item
//! and never remove one from the inbox.

use core::fmt;
use core::str::FromStr;

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Deserializer, Serialize};

use crate::gateway::PendingState;
use crate::ids::{
    ActorId, AgentTurnId, CausalRootId, ChangeSetId, PendingResourceId, QuestionId, RequestId,
    SessionId, WorkflowId,
};
use crate::question::QuestionEventKind;
use crate::recovery::HistoryGap;
use crate::scalars::{Digest256, Nullable, SecretBytes32, TimestampMs, U64};

/// How long one rule suppresses a repeat of the same condition, in milliseconds.
///
/// Section 25 fixes it at sixty seconds. A repeat inside the window is counted on the item it
/// belongs to rather than raised again, so nothing is lost and nothing is announced twice.
pub const DEDUPLICATION_WINDOW_MS: u64 = 60_000;

/// How long a verified pending input request waits before the idle reminder fires.
///
/// Section 25 is explicit that the five minutes count from the request becoming pending, not from
/// the last output. A session that prints continuously while a question waits still gets the
/// reminder, and a silent session with nothing pending does not.
pub const IDLE_REMINDER_MS: u64 = 300_000;

/// Minutes in a day, the modulus quiet hours are expressed in.
pub const MINUTES_IN_DAY: u64 = 1_440;

/// Largest number of items one attention read returns.
pub const MAX_ATTENTION_ITEMS: u64 = 200;

/// Where the host starts letting go of items in the environment's inbox.
///
/// The inbox is a working set rather than a record: the receipts, the question ledger and the
/// retained output are where the history lives. Past this figure the host lets go of its least
/// urgent and oldest item and counts it in [`AttentionReadResult::dropped`].
///
/// It is a figure rather than a ceiling, because what it may let go of is a *record* of a
/// condition. A condition somebody is still waiting on, a decision no delivery consumer has
/// recorded, a decision quiet hours are holding and a decision whose de-duplication window is
/// still running are all kept, and an inbox made of those goes over this figure rather than
/// answering that nothing is waiting.
pub const MAX_RETAINED_ATTENTION_ITEMS: u64 = 500;

/// Largest summary one item or change carries, in bytes.
///
/// A summary is display text taken from a command line or an application's own notification, and
/// neither is bounded at its source. It is clipped on a character boundary rather than refused:
/// the item matters more than the whole of its text.
pub const MAX_ATTENTION_SUMMARY_LEN: usize = 512;

/// Largest number of review subjects one review read returns.
///
/// The host keeps every subject it is told about: one nobody has read is outstanding review work,
/// and one somebody has read is that actor's own record of reading it, so neither is a working set
/// a retention bound may take. This bounds the answer instead, and a caller continues after the
/// last subject it was given.
pub const MAX_REVIEW_SUBJECTS: u64 = 200;

/// Largest number of semantic changes one changed-since-last-visit read returns.
pub const MAX_VISIT_CHANGES: u64 = 500;

/// Largest number of log views one actor may retain for a session.
pub const MAX_RETAINED_LOG_VIEWS: u64 = 32;

/// Largest log-view identifier, in bytes.
pub const MAX_LOG_VIEW_ID_LEN: usize = 128;

/// Largest filter one log view carries, in bytes.
///
/// A filter is the client's own form and the host never reads it, but it does write it down and
/// give it back, so its size is the host's business. A filter past this is refused rather than
/// clipped: a clipped filter means something else.
pub const MAX_LOG_VIEW_FILTER_LEN: usize = 4_096;

/// Largest number of actors the environment's feature store keeps.
pub const MAX_RETAINED_ACTORS: usize = 256;

/// Largest number of pending input requests the environment's feature store keeps.
pub const MAX_RETAINED_PENDING_INPUTS: usize = 500;

macro_rules! wire_enum {
    (
        $(#[$meta:meta])*
        $name:ident { $($variant:ident => $wire:literal, $doc:literal;)+ }
    ) => {
        $(#[$meta])*
        #[derive(
            Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
            JsonSchema,
        )]
        pub enum $name {
            $(
                #[doc = $doc]
                #[serde(rename = $wire)]
                $variant,
            )+
        }

        impl $name {
            /// Every value, in declaration order.
            pub const ALL: &'static [Self] = &[$(Self::$variant,)+];

            /// Returns the stable wire string.
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $wire,)+
                }
            }

            /// Returns the value for a wire string.
            #[must_use]
            pub fn from_wire(value: &str) -> Option<Self> {
                match value {
                    $($wire => Some(Self::$variant),)+
                    _ => None,
                }
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str(self.as_str())
            }
        }
    };
}

wire_enum! {
    /// One rule of section 25's attention rule set.
    ///
    /// The identifiers are stable: they are what an acknowledgement, a stored item and a client
    /// preference name, so they outlive any wording change in the text a rule produces.
    AttentionRule {
        PendingApproval => "attention.pending_approval",
            "An upstream agent is waiting for an approval decision.";
        PendingInput => "attention.pending_input",
            "A verified source is waiting for the person to answer a question.";
        InputIdleReminder => "attention.input_idle_reminder",
            "A verified pending input request has waited the idle interval.";
        CommandFailed => "attention.command_failed",
            "A command completed with a nonzero status.";
        ReviewReady => "attention.review_ready",
            "An agent turn completed and is waiting to be reviewed.";
        AdapterFailed => "attention.adapter_failed",
            "An adapter failed and the capability it provided is unavailable.";
        HostContactLost => "attention.host_contact_lost",
            "Contact with the host was lost.";
        ApplicationNotice => "attention.application_notice",
            "An application asked for a notification. Untrusted, and never an approval.";
        AutomationPaused => "attention.automation_paused",
            "A workflow revision or a causal chain was paused, by one of its own limits or, for a revision, by a refusal of its definition at admission.";
        AuthorityFeedRemoved => "attention.authority_feed_removed",
            "The authority feed this host reads removed it, so it learns no revocation from it.";
        ReceiptUncertain => "attention.receipt_uncertain",
            "An action's upstream result is unknown, so the host cannot say whether it took effect.";
        ReceiptsGap => "attention.receipts_gap",
            "The host cannot read some of a session's action results, so it cannot say whether any of them is unknown.";
        AutomationNotice => "attention.automation_notice",
            "A workflow's notice node settled and asks to tell the person. Trusted, because the host observed the node settle; the summary is words the workflow's author wrote.";
        AgentWaiting => "attention.agent_waiting",
            "An agent in a session waits for the person, as the host's own record of the agent's hook signal says. Trusted and urgent, and a hint: it is never an approval, and the person answers the agent's own prompt in the terminal.";
        QuietItem => "attention.quiet_item",
            "A program of a session offered the owner's phone a web address. Quiet: it asks for nothing, is never announced and takes no reminder, holds no address, and ends with the item. Only an owner device whose hello offered `question.items/1` is told of it.";
    }
}

wire_enum! {
    /// How much attention an item is asking for.
    AttentionLevel {
        Informational => "informational", "Worth seeing when the person looks.";
        Notable => "notable", "Worth telling the person about.";
        Urgent => "urgent", "Worth interrupting for, subject to quiet hours.";
    }
}

wire_enum! {
    /// Where the host sent an item's notification.
    ///
    /// Section 8 gives a terminal side effect one destination, the attachment holding the input
    /// lease. With no lease holder there is nobody to send it to, so section 25 routes it through
    /// the owner's configured notification policy and keeps it in Attention either way.
    AttentionRouting {
        LeaseHolder => "lease_holder", "The attachment that held the input lease.";
        OwnerPolicy => "owner_policy", "The owner's configured notification policy.";
    }
}

wire_enum! {
    /// What became of an item's notification.
    NotificationState {
        Pending => "pending", "Not yet decided.";
        Delivered => "delivered", "Sent to the destination.";
        Deferred => "deferred", "Held by quiet hours, to be released when they end.";
        Suppressed => "suppressed", "Inside the rule's de-duplication window.";
    }
}

wire_enum! {
    /// Which retained source one consumed cursor or one gap belongs to.
    AttentionSource {
        Receipts => "receipts", "The worker's receipt journal.";
        Questions => "questions", "The question ledger.";
        Approvals => "approvals", "The transitions of the session's pending approvals, which its broker records.";
        HostEvents => "host_events", "The session's host events: terminal side effects with no attachment to go to, and the turns and commands the worker records of the session's own work.";
        Semantic => "semantic", "The session's own semantic events.";
        Automation => "automation", "The environment's workflow journal and the alerts it keeps.";
        Authority => "authority", "The host's own record of the authority feed it reads.";
    }
}

wire_enum! {
    /// What one semantic change was.
    SemanticChangeKind {
        TurnCompleted => "turn_completed", "An agent turn finished.";
        CommandCompleted => "command_completed", "A command finished.";
        QuestionAnswered => "question_answered", "A question was answered.";
        ChangeSetCaptured => "change_set_captured", "A change set was captured.";
        AdapterState => "adapter_state", "An adapter failed or recovered.";
    }
}

/// An attention item's stable key: an attention rule and the subject it was raised about.
///
/// The key is derived rather than allocated, so rebuilding the inbox from the retained events
/// produces the same keys it had before. An identifier minted at the moment an item is raised
/// would give a replay new keys and turn idempotent reconstruction into a second inbox.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct AttentionKey(String);

/// Largest attention key, in bytes.
pub const MAX_ATTENTION_KEY_LEN: usize = 256;

/// A key that is empty, too long or carries a character a key may not carry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttentionKeyError;

impl fmt::Display for AttentionKeyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("an attention key is 1 to 256 bytes with no control character")
    }
}

impl std::error::Error for AttentionKeyError {}

impl AttentionKey {
    /// Builds the key for one rule and one subject.
    ///
    /// # Errors
    ///
    /// Returns [`AttentionKeyError`] when the subject is empty, contains a control character or
    /// takes the key past [`MAX_ATTENTION_KEY_LEN`] bytes.
    pub fn of(rule: AttentionRule, subject: &str) -> Result<Self, AttentionKeyError> {
        Self::new(format!("{}|{subject}", rule.as_str()))
    }

    /// Wraps existing key text.
    ///
    /// # Errors
    ///
    /// Returns [`AttentionKeyError`] when the text is empty, longer than
    /// [`MAX_ATTENTION_KEY_LEN`] bytes or contains a control character.
    pub fn new(value: impl Into<String>) -> Result<Self, AttentionKeyError> {
        let value = value.into();
        if value.is_empty() || value.len() > MAX_ATTENTION_KEY_LEN {
            return Err(AttentionKeyError);
        }
        if value.chars().any(char::is_control) {
            return Err(AttentionKeyError);
        }
        Ok(Self(value))
    }

    /// Returns the key text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for AttentionKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl FromStr for AttentionKey {
    type Err = AttentionKeyError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::new(value)
    }
}

impl<'de> Deserialize<'de> for AttentionKey {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::new(text).map_err(serde::de::Error::custom)
    }
}

impl JsonSchema for AttentionKey {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "AttentionKey".into()
    }

    fn schema_id() -> std::borrow::Cow<'static, str> {
        "kalareach::AttentionKey".into()
    }

    fn json_schema(_generator: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "string",
            "minLength": 1,
            "maxLength": MAX_ATTENTION_KEY_LEN,
            "description": "One attention rule and the subject it was raised about."
        })
    }
}

/// One item in the attention inbox.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AttentionItem {
    /// The rule and subject this item stands for.
    pub key: AttentionKey,
    /// The rule that raised it.
    pub rule: AttentionRule,
    /// The retained source the condition was observed in.
    ///
    /// It is what a gap is weighed against: a range that retention took from this source is a
    /// range that could have resolved this item, and a range taken from another source is not.
    pub source: AttentionSource,
    /// What it is asking for now, after any escalation.
    pub level: AttentionLevel,
    /// The session it belongs to, when it belongs to one.
    pub session_id: Nullable<SessionId>,
    /// One line naming the subject, when this caller may be served it.
    ///
    /// Null means the host withheld it. An item's text comes from retained content - a question's
    /// wording, a command line, what an application printed - and a caller whose grant the host
    /// cannot narrow that content to is served the item without it rather than more than its grant
    /// allows. What is left says which rule, at what level, how often and when, which is the
    /// host's own record rather than the session's.
    ///
    /// A session's text is not kept with the item. It is read from the retained record it came
    /// from when the inbox is read, under that session's privacy state at that moment, so it is
    /// also null when the record's owner cannot be reached or no longer serves it.
    pub summary: Nullable<String>,
    /// Whether the host itself observed the condition.
    ///
    /// False for an application notice, which any process writing to the terminal can emit. A
    /// client must not present an untrusted item as a host decision, and nothing untrusted is ever
    /// a pending approval.
    pub trusted: bool,
    /// Where the notification went.
    pub routing: AttentionRouting,
    /// How many times the condition occurred, including the occurrences de-duplication suppressed.
    pub occurrences: U64,
    /// When the condition was first seen: the earliest moment any occurrence of it is dated. A
    /// caller whose history starts after that moment is not shown the item. A reminder keeps its
    /// own first date in this field, and whether a caller is shown it follows the date of the
    /// question it is about. An item the host stored before it took the earliest date can still
    /// count a repeat dated before it.
    pub first_seen_ms: TimestampMs,
    /// When it was last observed.
    pub last_seen_ms: TimestampMs,
    /// What became of the notification.
    pub notification: NotificationState,
    /// Whether a decided announcement is still waiting to be taken by a delivery consumer.
    ///
    /// The host writes a decision down before it hands it over, and keeps it written down until
    /// somebody takes it, so a host that decided an announcement and then died re-offers it rather
    /// than losing it. What becomes of the announcement afterwards belongs to the delivery
    /// journal, not to the feature store.
    pub awaiting_delivery: bool,
    /// Whether this actor has acknowledged it.
    pub acknowledged: bool,
    /// Whether a gap in the retained events covers this item's subject.
    ///
    /// A gap is not a resolution. An item whose resolving event may have been evicted stays in the
    /// inbox and says that the host cannot tell, which is section 24's rule that a history gap is
    /// never an inferred approval or completion.
    pub uncertain: bool,
    /// The item's revision. It changes each time the condition occurs again, and a caller sends it
    /// back to acknowledge that occurrence. A caller whose grant starts at a moment is shown a
    /// number that says only whether it is the current one; it cannot be ordered or counted, and a
    /// number that is not the current one acknowledges nothing.
    pub revision: U64,
    /// The workflow revision or causal chain an automation item is about, and null for any other.
    pub automation: Nullable<AttentionAutomationSubject>,
}

/// A range of retained source events the host can no longer read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AttentionGap {
    /// Which source the range belongs to.
    pub source: AttentionSource,
    /// The session whose source it is, or null for a source of the environment itself.
    ///
    /// Every session keeps its own retained sources and its own numbering, so a range means
    /// nothing without the session it was taken from.
    pub session_id: Nullable<SessionId>,
    /// The first sequence that is missing.
    pub from_sequence: U64,
    /// The first sequence that is present again, or null when nothing after the range can be read.
    ///
    /// A session that closed with records this host had not read, and whose journal cannot be
    /// read, has a range with no end: the host cannot say where it would have caught up again.
    pub to_sequence: Nullable<U64>,
}

/// What an automation item is about: a workflow revision, or a causal chain.
///
/// Told apart by which variant is present, as [`ReviewSubject`] is, so the canonical form's
/// identifiers decode as themselves.
#[derive(
    Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum AttentionAutomationSubject {
    /// A workflow revision paused by one of its own limits or by a refusal of its definition at
    /// admission.
    Workflow {
        /// The workflow.
        workflow_id: WorkflowId,
        /// The revision that was paused.
        revision: U64,
    },
    /// A causal chain paused because it ran out of budget.
    CausalChain {
        /// The chain's root.
        causal_root_id: CausalRootId,
    },
}

/// The window in which audible delivery is held back.
///
/// Both bounds are minutes of the UTC day, and a window whose end is at or before its start wraps
/// midnight. A window whose bounds are equal is a whole day of quiet hours, which is a thing a
/// person can choose; a client that means "never" clears the configuration instead.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QuietHours {
    /// The first minute of the UTC day the window covers.
    pub start_minute: U64,
    /// The first minute of the UTC day after the window.
    pub end_minute: U64,
    /// The time zone the client converted from, recorded for the client's own use.
    ///
    /// The host stores it and gives it back. It never interprets it, which is why the window
    /// itself is in UTC: deciding a local window would need a zone database the host does not
    /// carry, and guessing one would suppress a notification at the wrong hour.
    pub zone: Nullable<String>,
}

impl QuietHours {
    /// Returns true when `minute_of_day` is inside the window.
    ///
    /// # Panics
    ///
    /// Never. Every value is reduced modulo [`MINUTES_IN_DAY`] first, so a window a client built
    /// from a time zone offset cannot address a minute outside the day.
    #[must_use]
    pub fn covers(&self, minute_of_day: u64) -> bool {
        let start = self.start_minute.get() % MINUTES_IN_DAY;
        let end = self.end_minute.get() % MINUTES_IN_DAY;
        let minute = minute_of_day % MINUTES_IN_DAY;
        if start == end {
            return true;
        }
        if start < end {
            minute >= start && minute < end
        } else {
            minute >= start || minute < end
        }
    }

    /// Returns how many minutes remain until the window ends, from `minute_of_day` inside it.
    ///
    /// A window that covers the whole day never ends, and the answer is [`MINUTES_IN_DAY`]: the
    /// caller wakes a day later and finds the window still standing, which is the honest answer
    /// for a configuration that says every hour is quiet.
    #[must_use]
    pub fn minutes_until_end(&self, minute_of_day: u64) -> u64 {
        let end = self.end_minute.get() % MINUTES_IN_DAY;
        let minute = minute_of_day % MINUTES_IN_DAY;
        if self.start_minute.get() % MINUTES_IN_DAY == end {
            return MINUTES_IN_DAY;
        }
        if end > minute {
            end - minute
        } else {
            MINUTES_IN_DAY - minute + end
        }
    }
}

/// What a review acknowledgement is attached to.
///
/// A subject names what is being reviewed and nothing about which version of it. The version
/// travels beside the subject, in [`ReviewState::current_version`] and
/// [`ReviewAcknowledgeParams::version`], because a subject keeps one identity while its versions
/// move: that is what lets a new change reopen review work an older version had closed.
///
/// The two are told apart by which variant is present rather than by a tag beside them. An
/// internally tagged union buffers what it decodes before it knows the variant, and buffering is
/// where a format's own representation of an identifier is lost: the canonical wire form encodes
/// one as sixteen bytes, and a buffered decode would ask for a string and refuse it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ReviewSubject {
    /// One completed agent turn.
    CompletedTurn {
        /// The session the turn belongs to.
        session_id: SessionId,
        /// The turn.
        turn_id: AgentTurnId,
    },
    /// One captured change set.
    ChangeSet {
        /// The session the change set was captured in.
        session_id: SessionId,
        /// The change set.
        change_set_id: ChangeSetId,
    },
}

/// The review state of one subject, for one actor.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReviewState {
    /// What is being reviewed, at the version the host currently holds.
    pub subject: ReviewSubject,
    /// The current version of that subject.
    ///
    /// A caller whose history starts at a moment is shown versions that do not say how many came
    /// before. A version is shown to such a caller only when it and every later retained version of
    /// the change set were recorded at or after that moment; on data an earlier release stored out
    /// of order, a version dated inside the history but numbered below one dated before it is not
    /// shown. A reference to a version that is not shown is empty where it may be, and where it is
    /// required the entry that holds it is left out. A version left out because its session is
    /// outside the caller's grant, or deleted, or lost to a capture that an earlier release failed
    /// after it took the number, still leaves a gap in the numbers.
    ///
    /// For a change set, a version, as above; `acknowledged_version` is empty when that version lies
    /// before the caller's history, and a change set whose current version is not shown to the
    /// caller is not listed to it at all. For a completed turn, a number that stands for a version
    /// of the subject: a caller whose history starts at a moment is shown a number it can send back
    /// and compare for equality, and nothing else, and it can acknowledge only the turn's current
    /// version or the version it last acknowledged.
    pub current_version: U64,
    /// The version this actor acknowledged, when it has acknowledged one.
    ///
    /// A caller whose history starts at a moment is shown versions that do not say how many came
    /// before. A version is shown to such a caller only when it and every later retained version of
    /// the change set were recorded at or after that moment; on data an earlier release stored out
    /// of order, a version dated inside the history but numbered below one dated before it is not
    /// shown. A reference to a version that is not shown is empty where it may be, and where it is
    /// required the entry that holds it is left out. A version left out because its session is
    /// outside the caller's grant, or deleted, or lost to a capture that an earlier release failed
    /// after it took the number, still leaves a gap in the numbers.
    ///
    /// For a change set, a version, as above; `acknowledged_version` is empty when that version lies
    /// before the caller's history, and a change set whose current version is not shown to the
    /// caller is not listed to it at all. For a completed turn, a number that stands for a version
    /// of the subject: a caller whose history starts at a moment is shown a number it can send back
    /// and compare for equality, and nothing else, and it can acknowledge only the turn's current
    /// version or the version it last acknowledged.
    pub acknowledged_version: Nullable<U64>,
    /// When this actor acknowledged it.
    pub acknowledged_at_ms: Nullable<TimestampMs>,
    /// Whether review work is outstanding for this actor.
    ///
    /// True when nothing has been acknowledged, and true again after a new version appears: a new
    /// change is new review work, and an acknowledgement of an earlier version does not cover it.
    pub outstanding: bool,
}

/// One log view's retained position and filter.
///
/// Section 25 keeps a log view's source offsets and filtering state across a reconnect, a switch
/// to another view and a retention eviction. The offset is the source's own cursor, so it survives
/// a client that discards everything it was holding.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LogViewState {
    /// The view, as the client names it.
    pub view_id: String,
    /// The source offset the view was reading at.
    pub source_offset: U64,
    /// The filter the view had applied, in the client's own form.
    pub filter: String,
}

/// One retained log view, with the gap retention left in it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RetainedLogView {
    /// The view, at the offset it can be served from now.
    pub view: LogViewState,
    /// The offset the view was left at, when retention has moved past it.
    ///
    /// Present exactly when [`RetainedLogView::gap`] is: the view keeps saying where it was even
    /// though it can no longer be served from there.
    pub requested_offset: Nullable<U64>,
    /// The range retention evicted, when the retained offset is no longer readable.
    pub gap: Nullable<HistoryGap>,
}

/// One semantic change in the changed-since-last-visit view.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SemanticChange {
    /// The cursor this change sits at.
    pub cursor: U64,
    /// What it was.
    pub kind: SemanticChangeKind,
    /// The session it belongs to.
    pub session_id: SessionId,
    /// One line naming it, when this caller may be served it.
    ///
    /// Null means the host withheld it, for the same reason an attention item's text is withheld.
    pub summary: Nullable<String>,
    /// When the host recorded it.
    pub at_ms: TimestampMs,
}

/// A model's summary of an interval, carried beside the authoritative events.
///
/// Section 25 requires a summary to name its source interval and stay separate from the events. It
/// is never merged into [`VisitChangedResult::changes`] and never stands in for one: a client that
/// ignores it loses nothing authoritative. It is generated text and is labelled as such wherever it
/// is shown; it carries no status, approval or instruction.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ChangeSummary {
    /// The summary text.
    pub text: String,
    /// The first cursor the summary was written from: the cursor this actor had acknowledged when
    /// the summary was asked for.
    pub from_cursor: U64,
    /// The first cursor after the interval the summary was written from: the cursor the session's
    /// changes had reached when it was asked for. It can be before this view's own, since the
    /// session goes on changing, and the changes after it are in the view beside the summary.
    pub to_cursor: U64,
    /// When the earliest change the session's log holds in the interval happened. The log holds
    /// changes in the order they were recorded, which is not always the order they happened in.
    pub from_ms: TimestampMs,
    /// When the latest change the session's log holds in the interval happened.
    pub to_ms: TimestampMs,
    /// The model that produced it, as the host recorded it: its profile identifier and revision.
    pub model: String,
}

/// Parameters of `attention.read`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AttentionReadParams {
    /// One session to narrow the inbox to, or null for every session and every item of the
    /// environment itself that this caller may see.
    ///
    /// The inbox is one across the environment's sessions. What a caller sees of it is decided by
    /// its own scope; naming a session narrows that further and never widens it.
    pub session_id: Nullable<SessionId>,
    /// Whether items this actor has already acknowledged are included.
    pub include_acknowledged: bool,
    /// The largest page the caller will accept, bounded by [`MAX_ATTENTION_ITEMS`].
    pub max_items: U64,
    /// The key to continue after, or null to start at the oldest item.
    pub after: Nullable<AttentionKey>,
}

/// The result of `attention.read`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AttentionReadResult {
    /// The items, oldest first.
    pub items: Vec<AttentionItem>,
    /// Whether more items remain after the last one in this page.
    pub more: bool,
    /// How many items the host has dropped to stay inside its own bound.
    ///
    /// Nought is the ordinary answer. Anything else says the inbox reached
    /// [`MAX_RETAINED_ATTENTION_ITEMS`] and the host let go of its least urgent and oldest items,
    /// which a client shows rather than hides.
    pub dropped: U64,
    /// The ranges of retained events the host can no longer read.
    pub gaps: Vec<AttentionGap>,
    /// The configured quiet hours, when there are any.
    pub quiet_hours: Nullable<QuietHours>,
    /// Whether the host is inside its quiet hours now.
    pub quiet_now: bool,
    /// Whether this host can prove what its wall clock reads.
    ///
    /// Quiet hours are a wall-clock window, so a host that cannot prove its clock cannot prove it
    /// is inside one. It delivers rather than suppresses, and says so here, because a suppression
    /// decided on an unprovable clock withholds a notification nobody asked to withhold.
    pub quiet_hours_provable: bool,
}

/// One item as the caller saw it: its key and the revision it was at.
///
/// A new occurrence of a condition, or the condition ending and coming back, gives the item a
/// revision that no earlier acknowledgement names. A caller whose grant starts at a moment is
/// shown a number it can send back and compare for equality and cannot put in order. A key whose
/// item has gone or is outside what the actor may see, and a key named at a number that is not the
/// item's current one, record nothing and are answered as stale. A number above
/// 9223372036854775807 refuses the whole request as an invalid argument, for every caller. For the
/// owner and for a device whose grant starts at the beginning of time, a number at or below that
/// one that is beyond the revision of an item they are shown refuses the whole request with
/// nothing written. A number that a device holds from a grant that has a bound reads as such a
/// revision under a grant that starts at the beginning of time, and the device has to read the
/// items again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AttentionItemRevision {
    /// The item.
    pub key: AttentionKey,
    /// The revision the caller saw it at, from [`AttentionItem::revision`].
    pub revision: U64,
}

/// Parameters of `attention.acknowledge`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AttentionAcknowledgeParams {
    /// The items, each at the revision the caller saw.
    pub items: Vec<AttentionItemRevision>,
}

/// The result of `attention.acknowledge`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AttentionAcknowledgeResult {
    /// The actor the acknowledgement belongs to.
    pub actor_id: ActorId,
    /// The keys that were acknowledged, in the order they were given.
    pub acknowledged: Vec<AttentionKey>,
    /// The keys nothing was recorded for, in the order they were given.
    ///
    /// An item that has gone, that this caller may not see, or that is named at a number that is
    /// not the item's current one is stale: the caller saw something that is no longer what the
    /// host holds, and acknowledging it would cover work nobody has looked at.
    pub stale: Vec<AttentionKey>,
    /// This actor's acknowledgement revision after the change.
    pub revision: U64,
}

/// Parameters of `attention.quiet_hours`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AttentionQuietHoursParams {
    /// The window, or null to clear it. It is the environment's one window.
    pub quiet_hours: Nullable<QuietHours>,
}

/// The result of `attention.quiet_hours`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AttentionQuietHoursResult {
    /// The window now in force, or null when there is none.
    pub quiet_hours: Nullable<QuietHours>,
    /// Whether the host is inside it now.
    pub quiet_now: bool,
    /// Whether this host can prove what its wall clock reads.
    pub quiet_hours_provable: bool,
}

/// Parameters of `review.read`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReviewReadParams {
    /// One session to narrow the page to, or null for every session this caller may see.
    pub session_id: Nullable<SessionId>,
    /// One subject, or null for a page of every subject the host holds within that scope.
    pub subject: Nullable<ReviewSubject>,
    /// The largest page the caller will accept, bounded by [`MAX_REVIEW_SUBJECTS`].
    ///
    /// It is ignored when `subject` names one subject, because that answer is one row.
    pub max_reviews: U64,
    /// The subject to continue after, or null to start at the oldest.
    ///
    /// A subject the host no longer holds, or one outside the caller's scope, is refused rather
    /// than restarting the page, because a page that silently began again would read as the end
    /// of the list.
    pub after: Nullable<ReviewSubject>,
}

/// The result of `review.read`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReviewReadResult {
    /// The actor this state belongs to.
    pub actor_id: ActorId,
    /// The review state of each subject, oldest first.
    pub reviews: Vec<ReviewState>,
    /// Whether more subjects remain after the last one in this page.
    pub more: bool,
}

/// Parameters of `review.acknowledge`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReviewAcknowledgeParams {
    /// The session the subject belongs to.
    pub session_id: SessionId,
    /// What is being acknowledged.
    pub subject: ReviewSubject,
    /// The exact version that was read.
    ///
    /// A version the host does not hold is refused. Acknowledging a version nobody produced would
    /// close review work that was never presented.
    ///
    /// The number that the review state showed this caller for a version of the subject: a change
    /// set's version, or a number that stands for a version of a completed turn. A caller sends
    /// back a number as it was shown. A change set takes any version that was shown. A caller
    /// whose history starts at a moment can acknowledge a turn only at the number of its current
    /// version or of the version it last acknowledged. Such a caller was shown numbers of its
    /// own, and it sends those.
    pub version: U64,
}

/// The result of `review.acknowledge`.
///
/// It reports review state and nothing else. Acknowledging approves no command, applies no patch
/// and changes no Git state; section 14 makes promotion a separate authorised action, and this
/// group has no method that performs one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReviewAcknowledgeResult {
    /// The actor the acknowledgement belongs to.
    pub actor_id: ActorId,
    /// The state of the subject after the acknowledgement.
    pub review: ReviewState,
    /// This actor's acknowledgement revision after the change.
    pub revision: U64,
}

/// Parameters of `visit.acknowledge`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct VisitAcknowledgeParams {
    /// The session being visited.
    pub session_id: SessionId,
    /// The semantic cursor this actor has seen up to.
    pub acknowledged_cursor: U64,
    /// The log views this actor had open, with their offsets and filters.
    pub views: Vec<LogViewState>,
}

/// The result of `visit.acknowledge`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct VisitAcknowledgeResult {
    /// The actor the visit belongs to.
    pub actor_id: ActorId,
    /// The cursor now recorded for it.
    ///
    /// It never goes backwards. A client that acknowledges an older cursor than the one the host
    /// holds keeps the host's, because a visit records how far somebody has got.
    pub acknowledged_cursor: U64,
    /// The views the host retained, after the per-session bound.
    pub views: Vec<LogViewState>,
    /// This actor's acknowledgement revision after the change.
    pub revision: U64,
}

/// Parameters of `visit.changed`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct VisitChangedParams {
    /// The session to compare.
    pub session_id: SessionId,
    /// The largest number of changes the caller will accept, bounded by [`MAX_VISIT_CHANGES`].
    pub max_changes: U64,
    /// Whether to ask the host's model to summarise what changed, and to be answered with the
    /// newest summary it has written.
    ///
    /// The interval is frozen when it is asked for: from the cursor this actor has acknowledged to
    /// the cursor the session's changes have reached. The answer does not wait for the model. It
    /// carries a summary when one has been written for an interval that starts at the same first
    /// cursor and ends at or before the head, and a client that asks again later is answered with
    /// it once it is; asking again never restarts the work. A host that runs no model, or has not
    /// selected one, or is in privacy mode, answers none, and a paired device whose grant has a
    /// history bound is answered none, however early the bound: a summary is generated text, and
    /// the moments of the changes it is written from do not date the session text they name.
    pub summarise: bool,
}

/// The result of `visit.changed`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct VisitChangedResult {
    /// The actor this view belongs to.
    pub actor_id: ActorId,
    /// The cursor this actor last acknowledged.
    pub from_cursor: U64,
    /// The cursor to acknowledge once this view has been read.
    pub to_cursor: U64,
    /// The semantic changes after the acknowledged cursor, oldest first.
    pub changes: Vec<SemanticChange>,
    /// The ranges retention evicted before this view could show them.
    ///
    /// An omitted range is stated. The view never presents a shorter list as if it were the whole
    /// of what happened.
    pub omitted: Vec<AttentionGap>,
    /// Whether more changes remain past [`VisitChangedResult::to_cursor`].
    pub more: bool,
    /// The newest summary written for an interval that starts at [`VisitChangedResult::from_cursor`]
    /// and ends at or before the cursor the session's changes have reached, when it was asked for
    /// with [`VisitChangedParams::summarise`] and one has been written.
    ///
    /// It names the interval it covers, which may end before [`VisitChangedResult::to_cursor`],
    /// and the changes after it are in `changes` as they always are: it is never merged into them.
    pub summary: Nullable<ChangeSummary>,
    /// The log views this actor retained, with any gap retention left in them.
    pub views: Vec<RetainedLogView>,
}

// ----- The control daemon's attention link to one session's worker ---------------------------
//
// The environment's attention store is the control daemon's. A session's question ledger and its
// host events stay in that session's own journal, so the daemon reads them over a connection of
// its own to the session's worker, one declared for this purpose
// ([`crate::local::ControllerConnectionRole::Attention`]). Two requests travel on it: one for the
// records past where the store has read, which the worker may hold until there is something to
// read, and one for the text of records the store names when it serves them. The worker keeps no
// cursor; every request names where to start.

/// The most records one source page carries from each source.
pub const MAX_ATTENTION_SOURCE_RECORDS: u64 = 256;

/// The longest a worker holds a source request that has nothing to answer with yet.
pub const MAX_ATTENTION_SOURCE_WAIT_MS: u64 = 30_000;

/// The most records one text request names.
pub const MAX_ATTENTION_TEXT_RECORDS: u64 = 256;

/// How long the text a worker answers with may be released, from the moment the worker decided it.
///
/// A worker that enables privacy mode without hearing back from the control daemon waits until
/// every text it has answered with is past its lease before it commits the new generation, so text
/// decided under the old generation cannot be released after the commit whatever the daemon holds.
pub const ATTENTION_TEXT_LEASE_MS: u64 = 5_000;

/// A request for one session's attention source records past where the store has read.
///
/// The worker answers with an [`AttentionSourcePage`]. While no question transition, host event or
/// transition of an approval is past its cursor and the session's privacy state has not moved, it
/// may hold the request for up to `wait_ms`. A broker transition that is no approval's does not end
/// the wait, and goes with the next page. The worker answers as soon as a question transition, a
/// host event, the transition of an approval or a privacy transition is committed, and at once
/// when its page of the broker's records ends before the newest one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AttentionSourcesRequest {
    /// Correlates the page with this request.
    pub request_id: RequestId,
    /// The last question transition the store has read, or nought for none.
    pub questions_after: U64,
    /// The last approval transition the store has read, or nought for none.
    pub approvals_after: U64,
    /// The last host event the store has read, or nought for none.
    pub host_events_after: U64,
    /// The last receipt outbox position the store has read, or nought for none.
    ///
    /// It is also the acknowledgement: the worker records it as the position the store has passed,
    /// never moves the record backwards, and writes nothing for a position past the outbox's head.
    pub receipts_after: U64,
    /// The most records the page carries from each source, bounded by
    /// [`MAX_ATTENTION_SOURCE_RECORDS`].
    pub max_records: U64,
    /// How long the worker may hold the request while it has nothing to answer with, bounded by
    /// [`MAX_ATTENTION_SOURCE_WAIT_MS`]. Nought answers at once.
    pub wait_ms: U64,
    /// The key this session's notification fingerprints are made under.
    ///
    /// The attention store derives it for this session from its own secret, so a fingerprint is
    /// the same for the same text whenever and wherever it is made: live, after either process
    /// restarts, and from the session's journal once the session has closed. The session keeps no
    /// key of its own for it.
    pub fingerprint_key: SecretBytes32,
    /// The session's privacy generation the control daemon has recorded, or null when it has
    /// recorded none. A worker whose generation is past it answers at once, so the daemon learns
    /// a privacy transition without waiting for the request's bound.
    pub recorded_generation: Nullable<U64>,
    /// Whether the control daemon reads the form of a quiet item in each question record
    /// ([`AttentionQuestionRecord::item_form`]).
    ///
    /// Absent from the wire unless it is true, and the daemon sends it only to a worker that
    /// states [`crate::local::FORWARDED_OFFER`]: a worker built before files were offered denies a
    /// member it does not know, and never names a form, so every item it holds reads as a link.
    #[serde(default, skip_serializing_if = "is_false")]
    pub item_forms: bool,
}

/// One question transition, as the attention store reads it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AttentionQuestionRecord {
    /// Its place in the session's question ledger.
    pub sequence: U64,
    /// What happened.
    pub kind: QuestionEventKind,
    /// The question.
    pub question_id: QuestionId,
    /// The session the question belongs to.
    pub session_id: SessionId,
    /// Whether the worker admitted the source that asked, which is what makes a pending request a
    /// verified one.
    pub verified: bool,
    /// When the question first became pending.
    pub pending_since_ms: TimestampMs,
    /// When this transition was recorded.
    pub recorded_at_ms: TimestampMs,
    /// The question's wording, clipped to [`MAX_ATTENTION_SUMMARY_LEN`], when the session serves
    /// it now, and null when it does not.
    pub text: Nullable<String>,
    /// Whether the question is a quiet item, which the store keeps in the inbox and announces to
    /// nobody. It is the item's own mark: `verified` keeps its meaning, and an item holds no
    /// address here or in any record of this feed.
    ///
    /// Absent from the wire unless it is true, so the record of every other question is what it
    /// always was.
    #[serde(default, skip_serializing_if = "is_false")]
    pub quiet_item: bool,
    /// The form of the quiet item, which decides who the inbox shows its entry to and in what
    /// words.
    ///
    /// Present only on the record of a quiet item, and only on a page that answers a request that
    /// asked for it ([`AttentionSourcesRequest::item_forms`]). A reader that finds an item record
    /// without it reads a link, as a worker built before files were offered writes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_form: Option<crate::question::ItemForm>,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_false(value: &bool) -> bool {
    !*value
}

/// One transition of a pending resource the session's broker holds, as the attention store reads
/// it.
///
/// Only an approval the broker has interpreted under a granted decoder raises attention, and only
/// by the transition that interpreted it; every other transition travels so that the numbering of
/// the source has no hole, and the store moves its cursor past it. A record carries no text: what
/// an approval asks is the application's to show, and the store keeps and serves none of it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AttentionApprovalRecord {
    /// Its place in the session's approval transitions.
    pub sequence: U64,
    /// The resource.
    pub resource_id: PendingResourceId,
    /// The state the resource moved to.
    pub state: PendingState,
    /// Whether the resource is an approval, which it is once the broker has interpreted it under
    /// a granted decoder, and from this transition on or from an earlier one.
    pub approval: bool,
    /// Whether this transition is the one that interpreted the resource, which is what makes a
    /// pending approval an actionable one. A claim given back, an answer on its way and every
    /// later transition of the same approval are not.
    pub interpreted: bool,
    /// When this transition was recorded.
    pub recorded_at_ms: TimestampMs,
}

/// One host event of the session's journal, as the attention store reads it: a terminal side effect
/// that had no attachment to go to, a note of the worker's about a plugin binding it holds, or the
/// session's own work.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AttentionHostRecord {
    /// Its place in the session's host events.
    pub sequence: U64,
    /// Whether it is an application's notification, the only kind a rule reads.
    pub notification: bool,
    /// When it was recorded.
    pub recorded_at_ms: TimestampMs,
    /// What it said, clipped to [`MAX_ATTENTION_SUMMARY_LEN`], when the session serves it now,
    /// and null when it does not.
    pub text: Nullable<String>,
    /// A keyed digest of what a notification said, under the request's fingerprint key.
    ///
    /// It travels whether or not the text does, so two notifications that say the same thing are
    /// one condition to the store with or without their text, and nobody without the key can test
    /// a guess at withheld text against it. Null for anything but a notification.
    pub fingerprint: Nullable<Digest256>,
    /// What the session's worker recorded about a plugin binding it holds, where this record is
    /// that: a release revoked by its repository, or the last such binding gone.
    ///
    /// Only the worker writes it, from its own broker, so an application's notification can never
    /// be one; the transition travels whether or not the text does, so a session whose text is
    /// withheld still raises and resolves the item. Null for every other record.
    pub adapter: Nullable<AdapterNotice>,
    /// What the session's worker recorded about the session's own work, where this record is that:
    /// an agent turn that ended, or a command that finished with a status other than nought.
    ///
    /// Only the worker writes it, from what it observed itself, so an application's notification
    /// can never be one. The record's sequence is the identity of the turn's result and of the
    /// command: it only grows and a worker that starts again over the same journal goes on from
    /// it, so a turn that ends a second time is a later version and two commands are two things
    /// however alike they read. The work travels whether or not the text does.
    ///
    /// Absent from the wire for every other record, and from a worker of a release that wrote no
    /// such member, so a record of one is byte for byte what that release reads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_event: Option<SessionEventNotice>,
}

/// Work a session's worker recorded, as the attention store reads it.
///
/// The two are told apart by which variant is present rather than by a tag beside them: an
/// internally tagged union buffers what it decodes before it knows the variant, and buffering is
/// where a format's own representation of an identifier is lost.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum SessionEventNotice {
    /// An agent turn ended, and its result waits to be reviewed.
    TurnCompleted {
        /// The turn that ended.
        turn_id: AgentTurnId,
    },
    /// A command finished with a status other than nought.
    CommandCompleted {
        /// The status the command exited with.
        exit_status: U64,
    },
    /// An agent's record changed, as its hook told the host. The change carries no text of the
    /// caller.
    AgentSignal(crate::signal::AgentSignalNotice),
}

/// A plugin binding's revocation state, as the session's worker records it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AdapterNotice {
    /// The package whose release the transition is about.
    pub plugin_id: crate::ids::PluginId,
    /// What changed.
    pub transition: AdapterTransition,
}

/// What changed about a session's bindings on a package's revoked releases.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AdapterTransition {
    /// A binding the session holds is on a release its repository revoked.
    Revoked,
    /// The session holds no binding on the package's revoked releases any more.
    Cleared,
}

/// One source's part of a page: where the source stands, and its records after the cursor.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AttentionQuestionSlice {
    /// The source's last record when it was read, or nought for none.
    pub head: U64,
    /// Its records after the cursor, oldest first, up to the head and the page's bounds.
    pub records: Vec<AttentionQuestionRecord>,
}

/// One source's part of a page: where the source stands, and its records after the cursor.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AttentionHostSlice {
    /// The source's last record when it was read, or nought for none.
    pub head: U64,
    /// Its records after the cursor, oldest first, up to the head and the page's bounds.
    pub records: Vec<AttentionHostRecord>,
}

/// One source's part of a page: where the source stands, and its records after the cursor.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AttentionApprovalSlice {
    /// The source's last record when it was read, or nought for none.
    pub head: U64,
    /// Its records after the cursor, oldest first, up to the head and the page's bounds.
    pub records: Vec<AttentionApprovalRecord>,
}

/// A run of receipt outbox positions that no longer exist or cannot be read, as a range `[from, to)`.
///
/// `to` is the first position past the run that the worker examined and could read, or the one
/// after the outbox's head when the run reaches it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AttentionReceiptRange {
    /// The first position of the run.
    pub from: U64,
    /// The position after the run.
    pub to: U64,
}

/// One receipt outbox row that tells of an action's result, as the attention store reads it.
///
/// Only a transition into `unknown` and one out of it, to `applied` or `refused`, travels as a
/// record; the other states move the slice's position and nothing else. A record carries no error
/// message, no intent, no payload digest and no result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AttentionReceiptRecord {
    /// Its place in the session's receipt outbox.
    pub cursor: U64,
    /// The immutable identity of the row, the same each time the row is read.
    pub event_id: crate::scalars::Uuid,
    /// The actor whose action it was.
    pub actor_id: ActorId,
    /// The action.
    pub action_id: crate::ids::ActionId,
    /// Which occurrence of the action the row belongs to: the position of the `accepted` event that
    /// began it in the journal's own order of events. An identity that a client uses again after
    /// the journal let go of its receipt is a later occurrence with a different number.
    pub occurrence: U64,
    /// The state the receipt moved to: `unknown`, `applied` or `refused`.
    pub state: crate::receipt::ReceiptState,
    /// The method of the action, for `unknown`, and null for `applied` and `refused`.
    pub method: Nullable<crate::method::MethodName>,
    /// The version of the method, for `unknown`, and null for `applied` and `refused`.
    pub method_version: Nullable<crate::method::MethodVersion>,
    /// Whether the row is `unknown` for an action that came through a channel and ended there, which
    /// the worker settles on its own and which raises nothing.
    pub channel_end: bool,
    /// When this transition was recorded.
    pub recorded_at_ms: TimestampMs,
}

/// The receipt outbox's part of a page: where it stands, what the store was owed and could not be
/// given, and the records after the cursor.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AttentionReceiptSlice {
    /// The highest position the outbox has ever allocated, or nought for none. A position the
    /// outbox no longer holds is still counted.
    pub head: U64,
    /// The position the page certifies: everything up to it was examined and is either a record in
    /// this page, a row that tells of no result, or in `missing`. Never past `head`, and never past
    /// a record the page left out.
    pub through: U64,
    /// The position the worker has recorded as passed, as it stands once the request's own record
    /// of it is made. A value above the request's `receipts_after` means the store went behind the
    /// journal.
    pub recorded: U64,
    /// The first run of positions the store was owed and the worker cannot give: rows that expired
    /// or were removed, and rows whose evidence is gone. Null when there is none before `through`.
    pub missing: Nullable<AttentionReceiptRange>,
    /// The records after the cursor, oldest first, up to `through` and the page's bounds.
    pub records: Vec<AttentionReceiptRecord>,
}

/// A page of one session's attention source records.
///
/// It is read in order: the moment first, then each source's head and its records after the
/// cursor, then the session's privacy state, which decides which records carry text. A source
/// whose last record in the page is its head, or which returned none with the cursor at or past
/// its head, is complete; a page complete for every source holds every record the session
/// committed before `built_at_boot_ms`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AttentionSourcePage {
    /// The request this answers.
    pub request_id: RequestId,
    /// When the worker began reading, on the machine's continuous clock since boot, which the
    /// control daemon reads too.
    pub built_at_boot_ms: U64,
    /// The question ledger.
    pub questions: AttentionQuestionSlice,
    /// The transitions of the session's pending approvals.
    pub approvals: AttentionApprovalSlice,
    /// The host events.
    pub host_events: AttentionHostSlice,
    /// The receipt outbox, or null when the page has none: a worker of a release that keeps no such
    /// source, or one that could not record the acknowledgement the request carried. A slice with
    /// no records is present and empty.
    pub receipts: Nullable<AttentionReceiptSlice>,
    /// The session's privacy generation the page's text was decided under, or null when the
    /// session holds no privacy record, and then no record carries text.
    pub privacy_generation: Nullable<U64>,
    /// The session's oldest retained output position when the page was read, which a visit's log
    /// views are measured against; null when the reader has no live session to ask, as for a
    /// closed session read from its journal.
    pub output_floor: Nullable<U64>,
}

/// One record a text request names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AttentionRecordRef {
    /// Its source: the question ledger or the host events.
    pub source: AttentionSource,
    /// Its place in that source.
    pub sequence: U64,
}

/// A request for the text of records the store names when it serves them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AttentionTextRequest {
    /// Correlates the answer with this request.
    pub request_id: RequestId,
    /// The records, bounded by [`MAX_ATTENTION_TEXT_RECORDS`].
    pub records: Vec<AttentionRecordRef>,
    /// The session's privacy generation the control daemon has recorded, or null when it has
    /// recorded none. A worker whose generation is past it answers with no text.
    pub recorded_generation: Nullable<U64>,
}

/// One record's text, as the session serves it now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AttentionRecordText {
    /// Its source.
    pub source: AttentionSource,
    /// Its place in that source.
    pub sequence: U64,
    /// Its text, clipped to [`MAX_ATTENTION_SUMMARY_LEN`], or null when the session does not serve
    /// it now or no longer holds the record.
    pub text: Nullable<String>,
}

/// The answer to an [`AttentionTextRequest`]: each record's text under the session's privacy
/// state read after the records.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AttentionTextAnswer {
    /// The request this answers.
    pub request_id: RequestId,
    /// The session's privacy generation the text was decided under, or null when the session
    /// holds no privacy record, and then no record carries text.
    pub privacy_generation: Nullable<U64>,
    /// When the text's release lease ends, on the machine's continuous clock since boot, or nought
    /// when the answer carries no text.
    ///
    /// The control daemon hands no byte of this text to a reader or a delivery after that moment.
    pub release_until_boot_ms: U64,
    /// One entry per record named, in the order named.
    pub texts: Vec<AttentionRecordText>,
}

/// A worker's statement of its privacy fence to the control daemon, on its attention connection.
///
/// It is the worker's whole state, not a change to it: whether a privacy transition is in progress
/// and the generation its journal holds. The worker sends one as the first frame on each new
/// attention connection, one when it raises a transition before committing a generation that
/// enables privacy mode, and one when it settles that transition. While the latest statement the
/// daemon has applied says a transition is in progress, the daemon releases none of the session's
/// text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AttentionBarrier {
    /// Correlates the acknowledgement with this statement.
    pub request_id: RequestId,
    /// Its place in the one order the worker keeps for its statements. The daemon applies a
    /// statement only when it comes after the last one it applied from the same connection, so a
    /// delayed statement cannot undo a later one.
    pub sequence: U64,
    /// Whether a privacy transition is in progress.
    pub raised: bool,
    /// The privacy generation the session's journal holds, or null when it holds no privacy
    /// record.
    pub generation: Nullable<U64>,
}

/// The control daemon's acknowledgement that it has applied an [`AttentionBarrier`].
///
/// Once a statement saying a transition is in progress is acknowledged, no release of the
/// session's text is under way at the daemon and none begins until a later statement settles it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AttentionBarrierAcknowledged {
    /// The statement's request identifier.
    pub request_id: RequestId,
    /// The statement's place in the worker's order.
    pub sequence: U64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_rule_has_a_stable_identifier_that_round_trips() {
        for rule in AttentionRule::ALL {
            assert_eq!(AttentionRule::from_wire(rule.as_str()), Some(*rule));
            assert!(rule.as_str().starts_with("attention."));
        }
        // Section 25's eight, the one its automation paragraph and section 17's workflow limits
        // add, the one that tells the owner a host's authority feed was removed, the one a later
        // release raises for an action whose upstream result is unknown, the one it raises when
        // it cannot read some of a session's action results, and the one a workflow's notice node
        // raises when it settles, the one that tells the person an agent in a session waits, and
        // the quiet one that offers an owner's phone a web address.
        assert_eq!(AttentionRule::ALL.len(), 15);
    }

    #[test]
    fn the_rules_a_later_release_raises_are_the_last_words_of_the_set_in_the_order_they_came() {
        for word in [
            "attention.receipt_uncertain",
            "attention.receipts_gap",
            "attention.automation_notice",
            "attention.agent_waiting",
            "attention.quiet_item",
        ] {
            assert!(
                AttentionRule::from_wire(word).is_some(),
                "{word} is a rule word"
            );
        }
        let last_five: Vec<&str> = AttentionRule::ALL
            .iter()
            .rev()
            .take(5)
            .rev()
            .map(|rule| rule.as_str())
            .collect();
        assert_eq!(
            last_five,
            [
                "attention.receipt_uncertain",
                "attention.receipts_gap",
                "attention.automation_notice",
                "attention.agent_waiting",
                "attention.quiet_item"
            ],
            "the receipt words come after the words an earlier release wrote, the automation notice after them, the waiting agent after that, and the quiet item last, in that order"
        );
    }

    #[test]
    fn a_key_is_built_from_the_rule_and_its_subject() {
        let key = AttentionKey::of(AttentionRule::PendingApproval, "request-7")
            .expect("a well-formed key");
        assert_eq!(key.as_str(), "attention.pending_approval|request-7");
        assert_eq!(
            AttentionKey::of(AttentionRule::PendingApproval, "request-7"),
            Ok(key)
        );
    }

    #[test]
    fn a_key_refuses_a_control_character_and_an_over_long_subject() {
        assert_eq!(
            AttentionKey::of(AttentionRule::CommandFailed, "one\nline"),
            Err(AttentionKeyError)
        );
        let long = "s".repeat(MAX_ATTENTION_KEY_LEN);
        assert_eq!(
            AttentionKey::of(AttentionRule::CommandFailed, &long),
            Err(AttentionKeyError)
        );
    }

    fn window(start: u64, end: u64) -> QuietHours {
        QuietHours {
            start_minute: U64::new(start),
            end_minute: U64::new(end),
            zone: Nullable::null(),
        }
    }

    #[test]
    fn a_window_inside_one_day_covers_its_own_minutes_only() {
        let quiet = window(60, 120);
        assert!(!quiet.covers(59));
        assert!(quiet.covers(60));
        assert!(quiet.covers(119));
        assert!(!quiet.covers(120));
        assert_eq!(quiet.minutes_until_end(60), 60);
    }

    #[test]
    fn a_window_that_wraps_midnight_covers_both_sides_of_it() {
        let quiet = window(1_380, 420);
        assert!(quiet.covers(1_380));
        assert!(quiet.covers(0));
        assert!(quiet.covers(419));
        assert!(!quiet.covers(420));
        assert!(!quiet.covers(1_379));
        assert_eq!(quiet.minutes_until_end(1_380), 480);
        assert_eq!(quiet.minutes_until_end(400), 20);
    }

    #[test]
    fn a_window_whose_bounds_are_equal_is_the_whole_day() {
        let quiet = window(300, 300);
        assert!(quiet.covers(0));
        assert!(quiet.covers(299));
        assert!(quiet.covers(1_439));
        assert_eq!(quiet.minutes_until_end(299), MINUTES_IN_DAY);
    }

    #[test]
    fn the_review_subject_round_trips_through_its_json_form() {
        let subject = ReviewSubject::ChangeSet {
            session_id: SessionId::new(crate::scalars::Uuid::from_bytes([2; 16])),
            change_set_id: ChangeSetId::new(crate::scalars::Uuid::from_bytes([7; 16])),
        };
        let json = serde_json::to_string(&subject).expect("a review subject encodes");
        assert!(json.contains("\"change_set\""));
        let back: ReviewSubject = serde_json::from_str(&json).expect("a review subject decodes");
        assert_eq!(back, subject);
    }

    fn a_question_record(quiet_item: bool) -> AttentionQuestionRecord {
        AttentionQuestionRecord {
            sequence: U64::new(3),
            kind: QuestionEventKind::Created,
            question_id: QuestionId::new(crate::scalars::Uuid::from_bytes([6; 16])),
            session_id: SessionId::new(crate::scalars::Uuid::from_bytes([7; 16])),
            verified: false,
            pending_since_ms: TimestampMs::new(1_000),
            recorded_at_ms: TimestampMs::new(1_000),
            text: Nullable::null(),
            quiet_item,
            item_form: None,
        }
    }

    /// A quiet item is marked by a member of its own, which is absent from the wire unless it is
    /// true, so the record of every other question is what it always was, and which an older
    /// writer's record reads as false.
    #[test]
    fn a_question_record_marks_a_quiet_item_by_a_member_that_is_absent_unless_true() {
        let ordinary = serde_json::to_string(&a_question_record(false)).expect("encodes");
        assert!(!ordinary.contains("quiet_item"), "{ordinary}");
        let back: AttentionQuestionRecord = serde_json::from_str(&ordinary).expect("decodes");
        assert!(!back.quiet_item);

        let item = serde_json::to_string(&a_question_record(true)).expect("encodes");
        assert!(item.contains("\"quiet_item\":true"), "{item}");
        let back: AttentionQuestionRecord = serde_json::from_str(&item).expect("decodes");
        assert_eq!(back, a_question_record(true));
    }

    /// A record names its item's form only when it has one to name, so the record of a worker built
    /// before files were offered, which names none, reads as a link.
    #[test]
    fn a_question_record_names_its_item_form_only_when_it_has_one() {
        let plain = serde_json::to_string(&a_question_record(true)).expect("encodes");
        assert!(!plain.contains("item_form"), "{plain}");
        let back: AttentionQuestionRecord = serde_json::from_str(&plain).expect("decodes");
        assert_eq!(back.item_form, None);

        let file = AttentionQuestionRecord {
            item_form: Some(crate::question::ItemForm::File),
            ..a_question_record(true)
        };
        let named = serde_json::to_string(&file).expect("encodes");
        assert!(named.contains("\"item_form\":\"file\""), "{named}");
        let back: AttentionQuestionRecord = serde_json::from_str(&named).expect("decodes");
        assert_eq!(back, file);
    }

    /// The request asks for the forms of items by a member that is absent from the wire unless it is
    /// true, so a worker built before files were offered, which refuses a member it does not know,
    /// is sent the request it always read.
    #[test]
    fn a_sources_request_asks_for_item_forms_by_a_member_that_is_absent_unless_true() {
        let request = |item_forms| AttentionSourcesRequest {
            request_id: RequestId::new(1),
            questions_after: U64::ZERO,
            approvals_after: U64::ZERO,
            host_events_after: U64::ZERO,
            receipts_after: U64::ZERO,
            max_records: U64::new(8),
            wait_ms: U64::ZERO,
            fingerprint_key: SecretBytes32::from_bytes([1; 32]),
            recorded_generation: Nullable::null(),
            item_forms,
        };
        let plain = serde_json::to_string(&request(false)).expect("encodes");
        assert!(!plain.contains("item_forms"), "{plain}");
        let back: AttentionSourcesRequest = serde_json::from_str(&plain).expect("decodes");
        assert!(!back.item_forms);

        let asking = serde_json::to_string(&request(true)).expect("encodes");
        assert!(asking.contains("\"item_forms\":true"), "{asking}");
        let back: AttentionSourcesRequest = serde_json::from_str(&asking).expect("decodes");
        assert_eq!(back, request(true));
    }

    fn a_receipt_record() -> AttentionReceiptRecord {
        AttentionReceiptRecord {
            cursor: U64::new(7),
            event_id: crate::scalars::Uuid::from_bytes([3; 16]),
            actor_id: ActorId::new("local:501").expect("an actor"),
            action_id: crate::ids::ActionId::new(crate::scalars::Uuid::from_bytes([4; 16])),
            occurrence: U64::new(5),
            state: crate::receipt::ReceiptState::Unknown,
            method: Nullable::some(
                crate::method::MethodName::new("session.read").expect("a method name"),
            ),
            method_version: Nullable::some(crate::method::MethodVersion(1)),
            channel_end: false,
            recorded_at_ms: TimestampMs::new(1_000),
        }
    }

    /// KR-REQ-24.20: the receipt slice, its range and its record go through their JSON form and
    /// come back as they were.
    #[test]
    fn a_receipt_slice_round_trips_through_its_json_form() {
        let slice = AttentionReceiptSlice {
            head: U64::new(9),
            through: U64::new(7),
            recorded: U64::new(4),
            missing: Nullable::some(AttentionReceiptRange {
                from: U64::new(2),
                to: U64::new(4),
            }),
            records: vec![a_receipt_record()],
        };
        let json = serde_json::to_string(&slice).expect("a slice encodes");
        assert!(json.contains("\"channel_end\":false"), "{json}");
        let back: AttentionReceiptSlice = serde_json::from_str(&json).expect("a slice decodes");
        assert_eq!(back, slice);
    }

    /// KR-REQ-24.20: a record that does not say whether it is a channel end is refused, and so is
    /// one that carries a member the type does not have.
    #[test]
    fn a_receipt_record_without_channel_end_or_with_an_unknown_member_is_refused() {
        let whole = serde_json::to_value(a_receipt_record()).expect("a record encodes");
        assert!(serde_json::from_value::<AttentionReceiptRecord>(whole.clone()).is_ok());

        let mut without = whole.clone();
        without
            .as_object_mut()
            .expect("an object")
            .remove("channel_end");
        assert!(serde_json::from_value::<AttentionReceiptRecord>(without).is_err());

        let mut without = whole.clone();
        without
            .as_object_mut()
            .expect("an object")
            .remove("occurrence");
        assert!(serde_json::from_value::<AttentionReceiptRecord>(without).is_err());

        let mut with = whole;
        with.as_object_mut()
            .expect("an object")
            .insert("error_message".to_owned(), serde_json::json!("no"));
        assert!(serde_json::from_value::<AttentionReceiptRecord>(with).is_err());
    }

    /// KR-REQ-24.20: the request names the receipt cursor and the page names the slice, each as a
    /// required member, as the three cursors and three slices before them are.
    #[test]
    fn the_request_and_the_page_require_their_receipt_members() {
        let required = |schema: schemars::Schema| -> Vec<String> {
            serde_json::to_value(schema).expect("a schema is a value")["required"]
                .as_array()
                .expect("required members")
                .iter()
                .map(|name| name.as_str().expect("a name").to_owned())
                .collect()
        };
        assert!(
            required(schemars::schema_for!(AttentionSourcesRequest))
                .contains(&"receipts_after".to_owned())
        );
        assert!(
            required(schemars::schema_for!(AttentionSourcePage)).contains(&"receipts".to_owned())
        );
    }

    #[test]
    fn an_unknown_field_is_refused_rather_than_ignored() {
        let json = r#"{"view_id":"log","source_offset":"4","filter":"","extra":1}"#;
        assert!(serde_json::from_str::<LogViewState>(json).is_err());
    }
}
