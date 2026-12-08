//! The environment delivery journal.
//!
//! Section 24 names this store and what it is keyed by: *environment delivery journal, keyed by
//! underlying event, destination and attempt*, with *retry only under the delivery uncertainty
//! rules* and *queued content respecting privacy and revocation generations*. Those three
//! sentences are the schema.
//!
//! # The event comes first, and the foreign key is the proof
//!
//! Section 16 says the host writes the underlying event first and then sends a notification
//! produced from it. This store makes that the only thing it can do. A notification row names an
//! event row, the reference is a foreign key, and foreign keys are enforced on every connection
//! this module opens: a notification for an event nothing has taken is refused by SQLite before
//! any of it is written.
//!
//! Taking an event and producing a notification from it are **two** transactions, deliberately.
//! A host that stops between them has the event and no notification, which is the direction
//! section 16 asks for; one transaction would make the two simultaneous and there would be
//! nothing left to prove. Nothing here compares a timestamp to decide which came first: a clock
//! that went backwards would then reorder them, and this ordering is not the kind that may depend
//! on a clock.
//!
//! The event row carries the **notice** it was taken with, and a flag saying whether anything has
//! been produced from it yet. That is what makes the second transaction recoverable rather than
//! lost: a host that stops between the two comes back, finds the event unproduced, and produces
//! from the notice it committed. Without the notice the cursor would have moved past an event
//! nothing could rebuild.
//!
//! # One transaction per state transition
//!
//! [`DeliveryJournal::record_attempt`] writes the notification's new state, the attempt row that
//! produced it and the outbox row that follows from it in one immediate transaction, and
//! [`DeliveryJournal::produce`] writes every notification an event produced, its outbox rows, the
//! destination's spent allowance and the event's own completion in another. Splitting either would
//! let a crash leave an attempt with no state, a state with no outbox row, or an allowance spent
//! on a notification nothing admitted.
//!
//! # What is never written here
//!
//! A delivery credential. The gateway returns one once, the host presents it as a bearer token,
//! and it stays in memory behind [`crate::push::SenderCredentials`]. What this journal holds is
//! the destination's `sender_record_id`, which names the authorisation and proves nothing: a
//! secret in this file would be a secret in every backup of it and in everything that reads a
//! destination.

use std::collections::BTreeMap;
use std::path::Path;

use rusqlite::{Connection, OptionalExtension, params};

use kr_protocol::ids::{
    DeviceId, EnvelopeId, GrantId, InstallationId, InvitationId, NotificationId,
    PushSenderRecordId, SessionId,
};
use kr_protocol::push::{PushSuppression, PushSuppressionReason};
use kr_protocol::scalars::{NotificationPreviewKey, TimestampMs};

use crate::destination::{
    CredentialStamp, DeliveryRule, Destination, DestinationId, DestinationKind, DestinationRecord,
    ExternalDestination, Idempotency, PreviewKeys, PushDestination, RetiredPreviewKey,
};
use crate::error::{DeliveryError, Result};

/// The schema this build writes and reads.
///
/// Version 6 keys the rate allowance by the installation the policy belongs to rather than by the
/// destination row that names it, records with each notification the kind of destination it was
/// admitted for, writes an external destination's idempotency guarantee into its binding as a
/// variant rather than as a value a header name could spell, refuses request bytes on a settled
/// notification in the table itself, and keeps with each notification when its outcome is next
/// asked about. Version 7 adds the stamp of the stored credential an external destination sends
/// with, and binds a destination to it only when it has one, so every binding version 6 computed
/// is computed the same way. Version 8 adds the time privacy mode was last turned off, which is
/// how a decision made while it was on is told from one made after. Version 9 adds the table of
/// revocations this host owes a gateway. Version 10 adds the mark on a notification whose detail
/// may have left this host in an object placed in a device's mailbox, which is a copy that left
/// whether or not the push that refers to it ever did. Version 11 is version 10 without the
/// `signed_authority_object` payload type of a sealed envelope, which nothing produced, and
/// nothing else: its tables, columns and rows are version 10's. Version 12 adds to each
/// notification the record of what an agent's signal caused it to be about, so that the dispatch
/// reads it from the delivery and not from the notice of its event; a journal of version 11 is
/// brought forward once as it is opened, and each delivery that had not settled and whose event
/// holds the notice of a signal's push takes the record from that notice. The others keep what the
/// older build did for them, which is no second test of the wait before the send and no count
/// against the session's limits: a delivery that had settled, one that no signal caused, and the
/// alert of privacy mode, whose event holds no notice. A journal written under any other version is
/// refused rather than read with the columns of another shape, matched against bindings this build
/// no longer computes the same way, or trusted to hold no request it should not.
pub const SCHEMA_VERSION: i64 = 12;

/// The oldest schema version this build opens: it brings that one forward and reads no other.
pub const OLDEST_SCHEMA_VERSION: i64 = 11;

/// The binding a notification is given when its destination is removed while an attempt is on the
/// wire. A destination's digest is 64 hexadecimal characters, so no destination configured under
/// the identifier afterwards, an identical one included, can match it, and a claim settles the
/// notification rather than sending it again.
pub const REMOVED_BINDING: &str = "removed";

/// Every table a working journal has.
///
/// A store that has lost one of them is refused rather than recreated: an empty outbox and an
/// empty privacy row say the opposite of what is true about a host that had work queued or a fence
/// up.
const REQUIRED_TABLES: [&str; 12] = [
    "delivery_schema",
    "delivery_consumers",
    "delivery_events",
    "delivery_destinations",
    "delivery_notifications",
    "delivery_attempts",
    "delivery_outbox",
    "delivery_objects",
    "delivery_budget",
    "delivery_secret",
    "delivery_privacy",
    "delivery_revocations",
];

/// The decision recorded on an event this journal produced notifications from.
const DECISION_PRODUCED: &str = "produced";

/// The decision recorded on an event that warranted no notification at all.
const DECISION_NOTHING: &str = "nothing";

/// The decision recorded on an event privacy mode ended before anything was produced from it.
const DECISION_CANCELLED: &str = "cancelled";

/// How long a write waits for another connection to this file before it gives up.
const BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// The consumer prefix attention announcements are taken under.
pub const ATTENTION_CONSUMER: &str = "kr-delivery/attention";

/// Which retained source one taken event came from.
///
/// The enum types the `source` column of `delivery_events`, which is read back by
/// [`EventSource::from_stored`], and names the consumer prefix a store is taken under.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum EventSource {
    /// An attention announcement, taken through `Attention::take_announcements`, and a completed
    /// pairing, taken from the host's pairing outbox under a consumer scope of its own.
    Attention,
}

impl EventSource {
    /// Every source, in declaration order.
    pub const ALL: [Self; 1] = [Self::Attention];

    /// The stable name this source is stored under.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Attention => "attention",
        }
    }

    /// The consumer one store of this source is taken under.
    ///
    /// The scope is the store, not the source. A cursor is a position in one store: a cursor of 100
    /// in one says nothing about another, whose records may start at one. One consumer name for
    /// every store of a kind would hand a new store's records to a cursor that had already passed
    /// them.
    #[must_use]
    pub fn consumer(self, scope: &str) -> String {
        let prefix = match self {
            Self::Attention => ATTENTION_CONSUMER,
        };
        format!("{prefix}/{scope}")
    }

    /// Reads a stored name back.
    #[must_use]
    pub fn from_stored(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|source| source.as_str() == value)
    }
}

/// The identity of one underlying event, in its own source's vocabulary.
///
/// It is the de-duplication record's key, so it has to be the identity the source will present
/// again if this host dies before it acknowledges the page. For attention it is the session, the
/// item key and the announcement's own never-reused number, which is exactly what the attention
/// store says a consumer keys by.
#[derive(
    Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub struct EventKey {
    source: EventSource,
    identity: String,
}

impl EventKey {
    /// Names one attention announcement, by session, item and announcement number.
    #[must_use]
    pub fn announcement(session: Option<SessionId>, item: &str, number: u64) -> Self {
        let session = session.map_or_else(|| "-".to_owned(), |id| id.to_string());
        Self {
            source: EventSource::Attention,
            identity: format!("{session}/{number}/{item}"),
        }
    }

    /// The attention item an announcement's key names, or none for a key of another kind.
    #[must_use]
    pub fn announced_item(&self) -> Option<&str> {
        if self.identity.starts_with("pairing|") {
            return None;
        }
        self.identity.splitn(3, '/').nth(2)
    }

    /// Names one completed pairing, by the invitation the device paired through and the device it
    /// created.
    ///
    /// The identity cannot be an announcement's: an announcement's begins with a session identifier
    /// or `-` and then a `/`, and this one begins with `pairing|`. It names the device so that the
    /// one device a pairing does not tell of itself stays left out whenever the notification is
    /// produced, including by a pass that finishes what a stopped host took.
    #[must_use]
    pub fn pairing(invitation: InvitationId, device: DeviceId) -> Self {
        Self {
            source: EventSource::Attention,
            identity: format!("pairing|{invitation}|{device}"),
        }
    }

    /// The device a pairing created, when this event names a pairing.
    #[must_use]
    pub fn paired_device(&self) -> Option<DeviceId> {
        self.identity
            .strip_prefix("pairing|")?
            .split_once('|')?
            .1
            .parse()
            .ok()
    }

    /// Which source this event came from.
    #[must_use]
    pub const fn source(&self) -> EventSource {
        self.source
    }

    /// The stored form: the source and the identity.
    #[must_use]
    pub fn stored(&self) -> String {
        format!("{}:{}", self.source.as_str(), self.identity)
    }
}

impl std::fmt::Display for EventKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.stored())
    }
}

/// One underlying event this journal has taken responsibility for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TakenEvent {
    /// Its identity in its own source.
    pub key: EventKey,
    /// The source's own cursor at the record.
    pub source_cursor: u64,
    /// The session it belongs to, when it belongs to one.
    pub session_id: Option<SessionId>,
    /// When the host recorded the underlying event, in UTC milliseconds.
    ///
    /// It is the source's figure, kept so that a person can see when the thing happened. Nothing
    /// in this store decides an ordering from it.
    pub recorded_at_ms: TimestampMs,
    /// What this journal has to know to produce from the event, encoded by its caller.
    ///
    /// It is committed with the cursor, so a host that stops before producing comes back to a
    /// notice it can still produce from. Without it the cursor would have moved past an event this
    /// journal could no longer rebuild, and the source would not offer it again.
    pub notice: Vec<u8>,
}

/// One event this journal took and has not produced anything from yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingEvent {
    /// Where it stands in the order this journal took events in.
    pub taken_seq: u64,
    /// The event.
    pub key: EventKey,
    /// The notice it was taken with.
    pub notice: Vec<u8>,
    /// When the host recorded the underlying event, in UTC milliseconds.
    pub recorded_at_ms: TimestampMs,
}

/// Where one consumer has got to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConsumerCursor {
    /// The consumer.
    pub consumer: String,
    /// The last cursor it took.
    pub cursor: u64,
    /// How many records it has applied.
    pub applied: u64,
    /// When it registered, in UTC milliseconds.
    pub registered_at_ms: TimestampMs,
}

/// Where one notification or external message stands.
///
/// `Accepted` means the provider or the destination took it for delivery. It does not mean
/// displayed, read or executed, and nothing in this crate treats it as though it did.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DeliveryState {
    /// Admitted to the outbox and not yet attempted.
    Admitted,
    /// An attempt is on the wire.
    InFlight,
    /// A transient failure; waiting for the next attempt.
    Retrying,
    /// The provider or the destination accepted it for delivery.
    Accepted,
    /// It collapsed into an attention update.
    Collapsed,
    /// This identifier was already handled; the earlier outcome stands.
    Duplicate,
    /// The destination token was rejected and disabled.
    TokenDisabled,
    /// The destination refused the message itself, and a retry cannot change that.
    Refused,
    /// The authorisation ended before the destination accepted it.
    Revoked,
    /// This host stopped trying before the expiry.
    Abandoned,
    /// The expiry passed first.
    Expired,
    /// Nobody knows whether it arrived.
    ///
    /// Section 23: `OUTCOME_UNKNOWN` is not retryable, so nothing picks this up automatically. A
    /// reconciliation pass asks the gateway what became of it, which is a read of a decision
    /// already recorded rather than a second send.
    OutcomeUnknown,
    /// It was delivered, and the destination cannot say whether it was a duplicate.
    ///
    /// Section 25's other half: a destination with no idempotent delivery identifier is not
    /// retried blindly, and the uncertainty is marked rather than resolved by guessing.
    DuplicateUncertain,
    /// Privacy mode took it back before it was dispatched.
    Cancelled,
}

impl DeliveryState {
    /// Every state, in declaration order.
    pub const ALL: [Self; 14] = [
        Self::Admitted,
        Self::InFlight,
        Self::Retrying,
        Self::Accepted,
        Self::Collapsed,
        Self::Duplicate,
        Self::TokenDisabled,
        Self::Refused,
        Self::Revoked,
        Self::Abandoned,
        Self::Expired,
        Self::OutcomeUnknown,
        Self::DuplicateUncertain,
        Self::Cancelled,
    ];

    /// The stable name this state is stored and reported under.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Admitted => "admitted",
            Self::InFlight => "in_flight",
            Self::Retrying => "retrying",
            Self::Accepted => "accepted",
            Self::Collapsed => "collapsed",
            Self::Duplicate => "duplicate",
            Self::TokenDisabled => "token_disabled",
            Self::Refused => "refused",
            Self::Revoked => "revoked",
            Self::Abandoned => "abandoned",
            Self::Expired => "expired",
            Self::OutcomeUnknown => "outcome_unknown",
            Self::DuplicateUncertain => "duplicate_uncertain",
            Self::Cancelled => "cancelled",
        }
    }

    /// Reads a stored name back.
    #[must_use]
    pub fn from_stored(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|state| state.as_str() == value)
    }

    /// Returns true when nothing will move this state again on its own.
    #[must_use]
    pub const fn is_settled(self) -> bool {
        !matches!(self, Self::Admitted | Self::InFlight | Self::Retrying)
    }

    /// Returns true when this host still holds work it has not accounted for.
    ///
    /// An attempt on the wire and an unknown outcome both count: privacy mode's reconciliation is
    /// not complete while either is true, because neither has been settled.
    #[must_use]
    pub const fn is_outstanding(self) -> bool {
        matches!(self, Self::InFlight | Self::OutcomeUnknown)
    }

    /// Returns true when the destination or its provider took the content.
    #[must_use]
    pub const fn has_left_this_host(self) -> bool {
        matches!(
            self,
            Self::Accepted | Self::DuplicateUncertain | Self::OutcomeUnknown
        )
    }

    /// Returns true when a notification in this state may still reach the person.
    ///
    /// It is what a collapse window rests on. Section 16 collapses excess notifications into one
    /// attention update, and every request suppressed into that update is a request whose content
    /// the person sees only through it. A window is therefore held open only while the update it
    /// names can still arrive: an update the gateway refused, one an expiry overtook and one an
    /// authorisation ended will never be shown, and holding the window for it would suppress
    /// everything that followed into a notification nobody will ever see.
    #[must_use]
    pub const fn may_still_arrive(self) -> bool {
        !self.is_settled() || self.has_left_this_host() || matches!(self, Self::Duplicate)
    }
}

impl std::fmt::Display for DeliveryState {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Where the journal stands on privacy mode: the generation it last recorded, and whether it is
/// fenced at it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PrivacyStanding {
    /// The generation the journal last recorded.
    pub generation: u64,
    /// Whether the outbox is fenced.
    pub fenced: bool,
}

/// One underlying event taken while privacy mode is on, with the alerts it warrants
/// ([`DeliveryJournal::take_private`]).
#[derive(Clone, Debug)]
pub struct PrivateEntry {
    /// The event, taken with no notice.
    pub event: TakenEvent,
    /// The alerts, one for each destination that is told. None records an event that warranted
    /// nothing.
    pub records: Vec<DeliveryRecord>,
    /// What those alerts spent from each destination's allowance.
    pub spent: Vec<(DestinationId, StoredBudget)>,
}

/// One notification or external message as the journal holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeliveryRecord {
    /// The notification's identity. One identifier is one notification.
    pub notification_id: NotificationId,
    /// The underlying event it was produced from.
    pub event: EventKey,
    /// Where it is going.
    pub destination_id: DestinationId,
    /// Where it stands.
    pub state: DeliveryState,
    /// The privacy generation it was admitted under.
    pub privacy_generation: u64,
    /// The destination this was built for, as it stood at admission.
    ///
    /// [`DestinationRecord::binding_digest`] covers everything that decides where content goes.
    /// A claim compares it with the destination configured now, so an endpoint edited after
    /// admission receives nothing and the record says why.
    pub destination_digest: String,
    /// The recipient's authority as it stood at admission.
    ///
    /// Section 19 intersects the content policy with the recipient's own authority, and an
    /// authority that has since changed is not the one the content was admitted under. The
    /// dispatch asks again and compares.
    pub authority_digest: String,
    /// The exact bytes that leave this host, until privacy mode or settlement removes them.
    ///
    /// `None` is content this journal no longer holds: removed by privacy mode, or never retained
    /// because the record settled before anything needed it again.
    pub content: Option<Vec<u8>>,
    /// The measured length of the built provider payload, in bytes.
    pub payload_bytes: u64,
    /// When it stops being worth delivering, in UTC milliseconds.
    pub expires_at_ms: TimestampMs,
    /// When it was admitted, in UTC milliseconds.
    pub admitted_at_ms: TimestampMs,
    /// How many attempts have been made.
    pub attempts: u64,
    /// What the destination said was suppressed, when it said anything.
    pub suppression: Option<PushSuppression>,
    /// One line saying what the last outcome was, for a person reading the journal.
    pub detail: Option<String>,
    /// Whether the content of this record may already have left this host.
    ///
    /// It is a fact about what happened, kept apart from the state, because the two answer
    /// different questions. A state says whether anything will move this record again; this says
    /// whether it is too late to take it back. Privacy mode cancels what has not left and
    /// reconciles what has, and an authorisation that ended says nothing about either.
    ///
    /// Once true it stays true: the attempt that set it cannot be unmade by a later one.
    pub dispatched: bool,
    /// What an agent's signal caused this delivery to be about, encoded by the producer, or none
    /// for a delivery no signal caused.
    ///
    /// It is written when the delivery is made, in privacy mode too, and holds nothing of any
    /// content. The journal reads none of it: the dispatch asks the producer, which decodes it, and a
    /// record that is there and cannot be decoded is a push that must not leave.
    pub signal: Option<Vec<u8>>,
}

/// One attempt at one delivery.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttemptRecord {
    /// The delivery.
    pub notification_id: NotificationId,
    /// Which attempt, counting from one.
    pub attempt: u64,
    /// When it started, in UTC milliseconds.
    pub started_at_ms: TimestampMs,
    /// When it settled, when it has.
    pub settled_at_ms: Option<TimestampMs>,
    /// What it settled as.
    pub outcome: Option<DeliveryState>,
    /// One line about it.
    pub detail: Option<String>,
}

/// One state transition, with everything that is committed beside it.
///
/// It is one value rather than four calls because section 24 commits them together: a state with
/// no attempt behind it, or an outbox row that outlived the state that put it there, is a store
/// that cannot be recovered from.
///
/// Whether the request bytes stay is not part of it. The journal decides that from the state it
/// actually writes and the next action it actually schedules (see [`DeliveryJournal::
/// record_attempt`]), because a caller that said "keep" beside a state the journal then settled
/// would be asking it to hold plaintext for a send that will never happen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transition {
    /// The delivery this is about.
    pub notification_id: NotificationId,
    /// Which attempt produced it.
    pub attempt: u64,
    /// The state it moves to.
    pub state: DeliveryState,
    /// When the attempt started, in UTC milliseconds.
    pub started_at_ms: TimestampMs,
    /// When it settled, when it has.
    pub settled_at_ms: Option<TimestampMs>,
    /// When the next attempt is due, when there will be one.
    ///
    /// `None` on a settled state removes the outbox row: there is nothing left to do.
    pub next_attempt_at_ms: Option<TimestampMs>,
    /// What the next attempt is: a send, a read of a decision already recorded, or a renewal
    /// first.
    ///
    /// It is stored with the outbox row rather than recomputed, because the answer belongs to the
    /// attempt that produced it. A host that restarts between the answer and the next attempt
    /// would otherwise present a notification the gateway is already holding as new work.
    pub next: crate::push::NextAction,
    /// One line about what happened.
    pub detail: Option<String>,
    /// What the destination said it suppressed, when it said anything.
    pub suppression: Option<PushSuppression>,
    /// Whether this attempt reached a point where the content could have left this host.
    ///
    /// The seam that made the attempt is the only thing that knows. A connection that was never
    /// established did not; a gateway that answered, and a timeout after the body was written,
    /// both did. It is recorded once and never cleared, because privacy mode's question is not
    /// *is this still moving* but *is it too late to take it back*.
    pub left_this_host: bool,
    /// Whether the destination itself reported this state.
    ///
    /// It separates an answer from a decision. A gateway that says a notification expired before
    /// the provider took it has told this host what became of it; this host running out of
    /// attempts, or its own deadline passing, has not, and a record something has already
    /// dispatched keeps its uncertainty in that second case.
    pub reported_by_destination: bool,
}

/// One delivery the outbox says is due.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DueDelivery {
    /// The delivery.
    pub notification_id: NotificationId,
    /// Where it is going.
    pub destination_id: DestinationId,
    /// How many attempts have already been made.
    pub attempts: u64,
    /// When it expires, in UTC milliseconds.
    pub expires_at_ms: TimestampMs,
    /// The privacy generation it was admitted under.
    pub privacy_generation: u64,
    /// What its next attempt is: a send, a renewal and then a send, or a status question.
    pub next: crate::push::NextAction,
    /// The bytes to send.
    pub content: Vec<u8>,
}

/// One delivery a pass has taken for itself, and nothing else can take.
///
/// It is the answer to [`DeliveryJournal::claim`], which is where the row became this caller's:
/// the state, the fence, the generation, the due time and the expiry were all read in the same
/// transaction that moved the row to [`DeliveryState::InFlight`] and took it out of the outbox.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaimedDelivery {
    /// The delivery.
    pub notification_id: NotificationId,
    /// Where it is going.
    pub destination_id: DestinationId,
    /// The attempt this claim is, counting from one.
    pub attempt: u64,
    /// When it expires, in UTC milliseconds.
    pub expires_at_ms: TimestampMs,
    /// The privacy generation it was admitted under.
    pub privacy_generation: u64,
    /// The destination this is sent to, as the claim validated it.
    ///
    /// The claim reads it inside the transaction that takes the row and compares it with the
    /// destination the notification was admitted for, so it travels with the claim rather than
    /// being read again afterwards. A second read would be a second answer: an endpoint edited
    /// between the claim and it would receive content that was admitted for the address it
    /// replaced, and the claim's comparison would have proved nothing.
    pub destination: DestinationRecord,
    /// The recipient's authority as it stood at admission, for the caller to ask about again.
    pub authority_digest: String,
    /// What this attempt is: a send, a read of a decision already recorded, or a renewal first.
    pub next: crate::push::NextAction,
    /// The bytes to send.
    pub content: Vec<u8>,
}

/// An encrypted overflow object staged during production to commit with the delivery transaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StagedObject {
    /// The object's envelope identifier.
    pub envelope_id: EnvelopeId,
    /// The destination this object was sealed for.
    pub destination_id: DestinationId,
    /// The sealed bytes.
    pub sealed: Vec<u8>,
    /// When the object expires, matching the notification.
    pub expires_at_ms: TimestampMs,
}

/// What asking for one due delivery produced.
///
/// A selection is a read and a claim is a write, and anything can happen between them: a privacy
/// pass can fence the outbox, another pass can take the same row, the expiry can arrive. Every one
/// of those is a refusal here rather than a send that should not have happened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Claim {
    /// The row is this caller's, and is on the wire until it records what happened.
    Taken(Box<ClaimedDelivery>),
    /// The claim settled the record instead of taking it, and this is what it settled as.
    ///
    /// Two things settle here rather than being handed to a sender: an expiry that has passed,
    /// and a destination that is no longer the one the record was admitted for. Both are answers
    /// the store already holds, and settling them inside the claim is what stops a caller acting
    /// on a reading that has gone stale.
    Settled(DeliveryState),
    /// Nothing was claimed, and the reason is one a person reading the journal can act on.
    Refused(ClaimRefusal),
}

/// Why a claim found nothing to take.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClaimRefusal {
    /// The delivery is not in this journal.
    Missing,
    /// The record belongs to a privacy generation that is no longer in force, which is every record
    /// admitted before privacy mode fenced the outbox.
    WrongGeneration,
    /// Something else moved the record since it was selected.
    NotEligible,
    /// The next attempt is not due yet.
    NotDue,
    /// The content is gone, so there is nothing left to present.
    NoContent,
}

impl ClaimRefusal {
    /// One line naming the refusal, for the journal and for a person reading it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Missing => "the delivery is no longer in this journal",
            Self::WrongGeneration => "the record belongs to a privacy generation that has passed",
            Self::NotEligible => "another pass moved the record since it was selected",
            Self::NotDue => "the next attempt is not due yet",
            Self::NoContent => "the content this record held has been removed",
        }
    }
}

impl std::fmt::Display for ClaimRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// The kind an [`ExportedDelivery`] names a notification the gateway was given.
pub const NOTIFICATION_COPY: &str = "notification";

/// Something that had already left this host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportedDelivery {
    /// The notification this copy came from.
    ///
    /// It is the identity a separately authorised deletion action addresses. A person is shown
    /// `reference`; something acting on their behalf needs to say which record it means, and an
    /// opaque sentence is not something to parse.
    pub notification_id: NotificationId,
    /// The destination it went to.
    pub destination_id: DestinationId,
    /// What kind of copy it is.
    pub kind: String,
    /// The opaque reference a person is shown.
    pub reference: String,
    /// When it left, in UTC milliseconds.
    pub left_at_ms: TimestampMs,
    /// Whether this host holds a way to ask for its removal.
    pub deletable: bool,
}

/// The environment's delivery journal.
#[derive(Debug)]
pub struct DeliveryJournal {
    connection: Connection,
}

impl DeliveryJournal {
    /// Opens the journal at `path`, creating it when it is not there.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the file cannot be opened or the schema
    /// cannot be created, and [`DeliveryError::JournalUnreadable`] when the file holds a schema
    /// version below the oldest this build brings forward or above the one it writes.
    pub fn open(path: &Path) -> Result<Self> {
        Self::prepare(kr_flush::release::open_connection(path, None)?)
    }

    /// Opens a journal that lives only as long as it is held.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the schema cannot be created.
    pub fn in_memory() -> Result<Self> {
        Self::prepare(Connection::open_in_memory()?)
    }

    fn prepare(connection: Connection) -> Result<Self> {
        connection.busy_timeout(BUSY_TIMEOUT)?;
        // Foreign keys are what make "the event first" a property of the store. They are off by
        // default in SQLite, so turning them on is part of opening rather than a call somebody
        // remembers to make.
        connection.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=FULL;
             PRAGMA foreign_keys=ON;",
        )?;
        // A missing `delivery_schema` table is a store nothing has created. Any other failure is
        // a store this host could not read, which is not the same thing and must not be treated
        // as a new one: creating over it would answer every later read from an empty store.
        let recorded: Option<i64> = match connection
            .query_row("SELECT version FROM delivery_schema LIMIT 1", [], |row| {
                row.get(0)
            })
            .optional()
        {
            Ok(recorded) => recorded,
            Err(error) if is_missing_table(&error) => None,
            Err(error) => return Err(error.into()),
        };
        if recorded.is_none() && has_any_delivery_table(&connection)? {
            return Err(DeliveryError::JournalUnreadable(
                "the delivery journal has tables and no schema version, so this build cannot say \
                 what it holds",
            ));
        }
        match recorded {
            // A store this build wrote. It is checked rather than repaired: `CREATE TABLE IF NOT
            // EXISTS` over a store that has lost a table would answer every read from an empty one,
            // and an empty outbox and an empty privacy row say the opposite of what is true.
            Some(version) if version == SCHEMA_VERSION => {
                let journal = Self { connection };
                journal.check_schema()?;
                Ok(journal)
            }
            // The one older version this build brings forward, once, as it is opened. The arm goes
            // when `OLDEST_SCHEMA_VERSION` rises.
            Some(version) if version == OLDEST_SCHEMA_VERSION => {
                Self::bring_forward_from_11(&connection)?;
                let journal = Self { connection };
                journal.check_schema()?;
                Ok(journal)
            }
            Some(_) => Err(DeliveryError::JournalUnreadable(
                "the delivery journal was written by another schema version",
            )),
            // A store with no version. It is created whole, in one transaction, so a store that
            // exists is a store with every table and the singleton rows in it.
            None => {
                let transaction = connection
                    .unchecked_transaction()
                    .map_err(DeliveryError::from)?;
                transaction.execute_batch(
                    "CREATE TABLE IF NOT EXISTS delivery_schema (version INTEGER NOT NULL);",
                )?;
                let present: Option<i64> = transaction
                    .query_row("SELECT version FROM delivery_schema LIMIT 1", [], |row| {
                        row.get(0)
                    })
                    .optional()?;
                if present.is_some() {
                    return Err(DeliveryError::JournalUnreadable(
                        "the delivery journal gained a schema version while it was being created",
                    ));
                }
                transaction.execute_batch(SCHEMA)?;
                transaction.execute(
                    "INSERT INTO delivery_privacy (id, generation, fenced) VALUES (0, 0, 0)",
                    [],
                )?;
                transaction.execute(
                    "INSERT INTO delivery_schema (version) VALUES (?1)",
                    params![SCHEMA_VERSION],
                )?;
                transaction.commit()?;
                let journal = Self { connection };
                journal.check_schema()?;
                Ok(journal)
            }
        }
    }

    /// Brings a journal written under schema version 11 to version 12, in one transaction: the
    /// column that keeps what an agent's signal caused a delivery to be about is added, and each
    /// delivery that has not settled and was caused by a signal gets it from the notice of its
    /// event, the one place version 11 kept it. A delivery that has settled needs none, since
    /// nothing of it can leave, and a delivery whose event holds no notice, as the alert of
    /// privacy mode does, gets none and keeps what the older build did: no second test of the wait
    /// and no count. This and [`crate::producer::signal_of_stored_notice`] go when version 11 is no
    /// longer opened.
    ///
    /// The step can be repeated. The transaction takes the write lock before it reads anything, so
    /// two openers that both read version 11 take turns, and the second finds version 12 and
    /// changes nothing. A file that is labelled 11 and already holds the column, which only a
    /// change of the file from outside makes, gets the version and keeps every row as it was, so a
    /// delivery that an earlier release wrote there has no record of its signal: its push is not
    /// asked about before the send and not counted against the session's limits. The product
    /// cannot make such a file: its rollback lowers only the transfers journal and refuses a
    /// release that lists 11 while the journal records 12.
    fn bring_forward_from_11(connection: &Connection) -> Result<()> {
        let transaction = rusqlite::Transaction::new_unchecked(
            connection,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        let recorded: Option<i64> = transaction
            .query_row("SELECT version FROM delivery_schema LIMIT 1", [], |row| {
                row.get(0)
            })
            .optional()?;
        match recorded {
            Some(version) if version == SCHEMA_VERSION => return Ok(()),
            Some(version) if version == OLDEST_SCHEMA_VERSION => {}
            _ => {
                return Err(DeliveryError::JournalUnreadable(
                    "the delivery journal was written by another schema version",
                ));
            }
        }
        let columns: i64 = transaction.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('delivery_notifications') WHERE name = 'signal'",
            [],
            |row| row.get(0),
        )?;
        if columns == 0 {
            transaction
                .execute_batch("ALTER TABLE delivery_notifications ADD COLUMN signal BLOB;")?;
            Self::record_the_signals_of_unsettled_deliveries(&transaction)?;
        }
        transaction.execute(
            "UPDATE delivery_schema SET version = ?1",
            params![SCHEMA_VERSION],
        )?;
        transaction.commit()?;
        Ok(())
    }

    /// Gives each delivery that has not settled and that a signal caused the record of it, from the
    /// notice of its event, in the transaction that adds the column.
    fn record_the_signals_of_unsettled_deliveries(
        transaction: &rusqlite::Transaction<'_>,
    ) -> Result<()> {
        let held: Vec<(String, String, String, Vec<u8>)> = {
            let mut statement = transaction.prepare(
                "SELECT n.notification_id, n.event_key, n.state, e.notice
                   FROM delivery_notifications n
                   JOIN delivery_events e ON e.event_key = n.event_key
                  WHERE e.notice IS NOT NULL AND length(e.notice) > 0",
            )?;
            let rows = statement.query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })?;
            rows.collect::<std::result::Result<_, _>>()?
        };
        for (identifier, event_key, state, notice) in held {
            let unsettled =
                DeliveryState::from_stored(&state).is_some_and(|state| !state.is_settled());
            let Some((source, identity)) = event_key.split_once(':') else {
                continue;
            };
            let Some(source) = EventSource::from_stored(source) else {
                continue;
            };
            let event = EventKey {
                source,
                identity: identity.to_owned(),
            };
            if !unsettled {
                continue;
            }
            if let Some(push) = crate::producer::signal_of_stored_notice(&notice, &event) {
                transaction.execute(
                    "UPDATE delivery_notifications SET signal = ?2 WHERE notification_id = ?1",
                    params![identifier, kr_cbor::to_canonical_vec(&push)?],
                )?;
            }
        }
        Ok(())
    }

    /// Refuses a store that is missing a table or a singleton row this build depends on.
    fn check_schema(&self) -> Result<()> {
        for table in REQUIRED_TABLES {
            let found: Option<i64> = self
                .connection
                .query_row(
                    "SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = ?1",
                    params![table],
                    |row| row.get(0),
                )
                .optional()?;
            if found.is_none() {
                return Err(DeliveryError::JournalUnreadable(
                    "the delivery journal is missing a table this build depends on",
                ));
            }
        }
        let privacy: Option<i64> = self
            .connection
            .query_row("SELECT 1 FROM delivery_privacy WHERE id = 0", [], |row| {
                row.get(0)
            })
            .optional()?;
        if privacy.is_none() {
            return Err(DeliveryError::JournalUnreadable(
                "the delivery journal has no privacy row, so it cannot say whether it is fenced",
            ));
        }
        Ok(())
    }

    // ----- consumers ---------------------------------------------------------------------

    /// Registers a consumer before it relies on collection keeping anything for it.
    ///
    /// The outbox consumer contract: a consumer that has not registered has no claim on what
    /// collection removes. Registering is idempotent and never moves a cursor backwards, so a
    /// restart registers again and keeps its place.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the write fails.
    pub fn register_consumer(&mut self, consumer: &str, now_ms: u64) -> Result<()> {
        self.connection.execute(
            "INSERT INTO delivery_consumers (consumer, cursor, applied, registered_at_ms)
             VALUES (?1, 0, 0, ?2)
             ON CONFLICT (consumer) DO NOTHING",
            params![consumer, as_i64(now_ms)],
        )?;
        Ok(())
    }

    /// Returns whether a consumer has registered.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the read fails.
    pub fn is_registered(&self, consumer: &str) -> Result<bool> {
        Ok(self.consumer_cursor(consumer)?.is_some())
    }

    /// Returns where a consumer has got to, when it has registered.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the read fails.
    pub fn consumer_cursor(&self, consumer: &str) -> Result<Option<ConsumerCursor>> {
        let row: Option<(i64, i64, i64)> = self
            .connection
            .query_row(
                "SELECT cursor, applied, registered_at_ms FROM delivery_consumers
                 WHERE consumer = ?1",
                params![consumer],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        Ok(row.map(|(cursor, applied, registered)| ConsumerCursor {
            consumer: consumer.to_owned(),
            cursor: as_u64(cursor),
            applied: as_u64(applied),
            registered_at_ms: TimestampMs::new(as_u64(registered)),
        }))
    }

    /// Takes a page of underlying events, and records the cursor in the same transaction.
    ///
    /// This is the de-duplication record and the cursor together, which is the half of
    /// crash-safety a consumer owns: the upstream acknowledgement happens after this returns, so a
    /// host that dies in between is handed the same page again and the event keys absorb it.
    ///
    /// A notice holds the summary a notification is built from, so taking one is capturing
    /// content: a fenced outbox refuses the whole page rather than writing plaintext privacy mode
    /// has already walked past. Each event records the generation it was captured under, and
    /// [`DeliveryJournal::produce`] refuses to produce from a notice captured under another.
    ///
    /// An event with an empty notice is nobody's notification. It is taken because that is what
    /// makes this journal a registered consumer of the whole stream, and it is recorded as
    /// **decided** rather than pending, so a recovery pass never reads an empty notice and has to
    /// guess whether it means silence or a notice that was never written.
    ///
    /// Returns how many events were new.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::NotAuthorised`] when the consumer has not registered,
    /// [`DeliveryError::Fenced`] when privacy mode has stopped this environment's outbox, and
    /// [`DeliveryError::JournalUnavailable`] when the write fails.
    pub fn take_events(
        &mut self,
        consumer: &str,
        events: &[TakenEvent],
        cursor: u64,
    ) -> Result<usize> {
        self.take_events_in(consumer, events, cursor, None)
    }

    /// Takes a page of underlying events as [`Self::take_events`] does, only while the journal is
    /// at generation `under`.
    ///
    /// A caller that decided what to take from the privacy state it read says which generation
    /// that was, and the journal checks it inside the transaction that writes: a state that moved
    /// in between takes nothing.
    ///
    /// # Errors
    ///
    /// As [`Self::take_events`], and [`DeliveryError::LateResult`] when the journal is at another
    /// generation.
    pub fn take_events_under(
        &mut self,
        consumer: &str,
        events: &[TakenEvent],
        cursor: u64,
        under: u64,
    ) -> Result<usize> {
        self.take_events_in(consumer, events, cursor, Some(under))
    }

    fn take_events_in(
        &mut self,
        consumer: &str,
        events: &[TakenEvent],
        cursor: u64,
        under: Option<u64>,
    ) -> Result<usize> {
        if !self.is_registered(consumer)? {
            return Err(DeliveryError::NotAuthorised(format!(
                "{consumer} has not registered, so it has no claim on collection"
            )));
        }
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let (generation, fenced): (i64, i64) = transaction.query_row(
            "SELECT generation, fenced FROM delivery_privacy WHERE id = 0",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        if fenced != 0 {
            return Err(DeliveryError::Fenced);
        }
        if let Some(under) = under.filter(|under| *under != as_u64(generation)) {
            return Err(DeliveryError::LateResult {
                produced_under: under,
                in_force: as_u64(generation),
            });
        }
        let mut taken = 0usize;
        for event in events {
            let decided = event.notice.is_empty();
            let changed = transaction.execute(
                "INSERT INTO delivery_events
                     (event_key, source, source_cursor, session_id, recorded_at_ms, taken_seq,
                      notice, produced, privacy_generation, decision)
                 VALUES (?1, ?2, ?3, ?4, ?5,
                         (SELECT COALESCE(MAX(taken_seq), 0) + 1 FROM delivery_events), ?6, ?7,
                         ?8, ?9)
                 ON CONFLICT (event_key) DO NOTHING",
                params![
                    event.key.stored(),
                    event.key.source().as_str(),
                    as_i64(event.source_cursor),
                    event.session_id.map(|id| id.to_string()),
                    as_i64(event.recorded_at_ms.get()),
                    event.notice.as_slice(),
                    i64::from(decided),
                    generation,
                    decided.then_some(DECISION_NOTHING),
                ],
            )?;
            taken += usize::from(changed > 0);
        }
        transaction.execute(
            "UPDATE delivery_consumers
                SET cursor = MAX(cursor, ?2), applied = applied + ?3
              WHERE consumer = ?1",
            params![consumer, as_i64(cursor), as_i64(taken as u64)],
        )?;
        transaction.commit()?;
        Ok(taken)
    }

    /// Takes one underlying event while privacy mode is on, and admits the alerts it warrants, in
    /// one transaction.
    ///
    /// Privacy mode fences every queue that carries content, and what a pending question or
    /// approval still owes is an alert that carries none. This is the one way anything is written
    /// under the fence: it is refused unless the journal is fenced at generation `under`, the
    /// event is recorded as decided with no notice at all, and every record it admits is checked
    /// here to be what privacy mode lets through: a notification to a paired device, whose request
    /// holds no preview, or one this host collapsed or refused, which holds nothing. Everything
    /// else is refused whole. A row admitted here is of the fence's generation, and no row of that
    /// generation can be admitted any other way, which is what lets every other read and write
    /// treat a row of the generation in force as the alert it is.
    ///
    /// An event this journal has already taken writes nothing and returns `false`, so a host that
    /// stopped before it told the source is handed the announcement again and admits nothing twice.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::NotAuthorised`] when the consumer has not registered or a record is
    /// not an alert, [`DeliveryError::LateResult`] when the journal is not fenced at `under`, and
    /// [`DeliveryError::JournalUnavailable`] when the write fails.
    pub fn take_private(
        &mut self,
        consumer: &str,
        entry: &PrivateEntry,
        cursor: u64,
        under: u64,
    ) -> Result<bool> {
        if !self.is_registered(consumer)? {
            return Err(DeliveryError::NotAuthorised(format!(
                "{consumer} has not registered, so it has no claim on collection"
            )));
        }
        if !entry.event.notice.is_empty() {
            return Err(DeliveryError::NotAuthorised(
                "an event taken while privacy mode is on holds no notice".to_owned(),
            ));
        }
        for record in &entry.records {
            check_alert(record, under)?;
        }
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let (generation, fenced): (i64, i64) = transaction.query_row(
            "SELECT generation, fenced FROM delivery_privacy WHERE id = 0",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        if fenced == 0 || as_u64(generation) != under {
            return Err(DeliveryError::LateResult {
                produced_under: under,
                in_force: as_u64(generation),
            });
        }
        let event = &entry.event;
        let changed = transaction.execute(
            "INSERT INTO delivery_events
                 (event_key, source, source_cursor, session_id, recorded_at_ms, taken_seq,
                  notice, produced, privacy_generation, decision)
             VALUES (?1, ?2, ?3, ?4, ?5,
                     (SELECT COALESCE(MAX(taken_seq), 0) + 1 FROM delivery_events), NULL, 1,
                     ?6, ?7)
             ON CONFLICT (event_key) DO NOTHING",
            params![
                event.key.stored(),
                event.key.source().as_str(),
                as_i64(event.source_cursor),
                event.session_id.map(|id| id.to_string()),
                as_i64(event.recorded_at_ms.get()),
                generation,
                if entry.records.is_empty() {
                    DECISION_NOTHING
                } else {
                    DECISION_PRODUCED
                },
            ],
        )?;
        if changed > 0 {
            for record in &entry.records {
                admit_alert_in(&transaction, record)?;
            }
            for (destination, budget) in &entry.spent {
                record_budget_in(&transaction, destination, budget)?;
            }
        }
        transaction.execute(
            "UPDATE delivery_consumers
                SET cursor = MAX(cursor, ?2), applied = applied + ?3
              WHERE consumer = ?1",
            params![consumer, as_i64(cursor), as_i64(changed as u64)],
        )?;
        transaction.commit()?;
        Ok(changed > 0)
    }

    /// Returns whether this journal has taken one underlying event.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the read fails.
    pub fn has_event(&self, key: &EventKey) -> Result<bool> {
        let found: Option<i64> = self
            .connection
            .query_row(
                "SELECT 1 FROM delivery_events WHERE event_key = ?1",
                params![key.stored()],
                |row| row.get(0),
            )
            .optional()?;
        Ok(found.is_some())
    }

    /// Returns the events this journal has taken, oldest first.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the read fails, and
    /// [`DeliveryError::JournalUnreadable`] when a stored source is not one this build writes.
    pub fn events(&self) -> Result<Vec<TakenEvent>> {
        let mut statement = self.connection.prepare(
            "SELECT event_key, source, source_cursor, session_id, recorded_at_ms, notice
               FROM delivery_events ORDER BY taken_seq",
        )?;
        let rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, Option<Vec<u8>>>(5)?,
            ))
        })?;
        let mut events = Vec::new();
        for row in rows {
            let (stored, source, cursor, session, recorded, notice) = row?;
            let source =
                EventSource::from_stored(&source).ok_or(DeliveryError::JournalUnreadable(
                    "a stored event source is not one this build writes",
                ))?;
            let identity = stored
                .split_once(':')
                .map(|(_, identity)| identity.to_owned())
                .ok_or(DeliveryError::JournalUnreadable(
                    "a stored event key is not one this build writes",
                ))?;
            events.push(TakenEvent {
                key: EventKey { source, identity },
                source_cursor: as_u64(cursor),
                session_id: session.as_deref().and_then(|id| id.parse().ok()),
                recorded_at_ms: TimestampMs::new(as_u64(recorded)),
                notice: notice.unwrap_or_default(),
            });
        }
        Ok(events)
    }

    // ----- destinations ------------------------------------------------------------------

    /// Takes one destination out of service, leaving everything else about it as it stands.
    ///
    /// Section 16 disables a token the provider rejected. What that decides is whether this
    /// destination may be delivered to, and nothing else, so it is written as that one column: a
    /// caller that wrote a whole record back would carry with it whatever the record looked like
    /// before the call that learned the token was rejected, and would undo a rotation or a
    /// reconfiguration made while it was waiting.
    ///
    /// `binding_digest` is the binding the rejection was about. A rejection is an answer about one
    /// installation's token, and an identifier can name another installation by the time the
    /// answer arrives, so the disable applies to the binding that was asked about or to nothing. A
    /// preview-key rotation leaves the binding alone by construction, so a rotation that happened
    /// while the answer was in flight still lets the rejection land.
    ///
    /// Returns whether the destination was taken out of service.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the write fails.
    pub fn disable_destination(
        &mut self,
        destination_id: &DestinationId,
        binding_digest: &str,
    ) -> Result<bool> {
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let configured: Option<DestinationRecord> = transaction
            .query_row(
                &format!("{DESTINATION_COLUMNS} WHERE destination_id = ?1"),
                params![destination_id.as_str()],
                decode_destination,
            )
            .optional()?
            .transpose()?;
        let Some(configured) = configured else {
            return Ok(false);
        };
        if configured.binding_digest() != binding_digest {
            return Ok(false);
        }
        let changed = transaction.execute(
            "UPDATE delivery_destinations SET enabled = 0 WHERE destination_id = ?1",
            params![destination_id.as_str()],
        )?;
        transaction.commit()?;
        Ok(changed > 0)
    }

    /// Writes down one configured destination and the rule that admits content to it.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the write fails.
    pub fn configure_destination(&mut self, record: &DestinationRecord) -> Result<()> {
        self.configure_destination_if(record, || true).map(|_| ())
    }

    /// Writes down one configured destination as [`Self::configure_destination`] does, and asks
    /// `admit` once the write lock is held and everything the write reads has been read: the
    /// moment before the row is written, after every wait the write could have had. Returns whether
    /// it wrote. When `admit` says no, nothing is written.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the write fails.
    pub fn configure_destination_if(
        &mut self,
        record: &DestinationRecord,
        admit: impl FnOnce() -> bool,
    ) -> Result<bool> {
        self.configure_destination_owing(record, admit, None)
    }

    /// Writes down one configured destination as [`Self::configure_destination_if`] does, and, in
    /// the same transaction, that this host owes the gateway a revocation of the authorisation
    /// the destination sent under before, when it was another.
    ///
    /// One transaction, because they are one fact: a host that stops between a destination
    /// moving to a new authorisation and the debt for the old one would never revoke it.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the write fails.
    pub fn configure_destination_owing(
        &mut self,
        record: &DestinationRecord,
        admit: impl FnOnce() -> bool,
        owing: Option<(PushSenderRecordId, &str, u64)>,
    ) -> Result<bool> {
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if let Destination::Push(push) = &record.destination {
            let conflict: Option<String> = transaction
                .query_row(
                    "SELECT destination_id FROM delivery_destinations
                     WHERE installation_id = ?1 AND destination_id != ?2",
                    params![push.installation_id.to_string(), record.id.as_str()],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(existing) = conflict {
                return Err(DeliveryError::JournalUnavailable(format!(
                    "an installation may only have one configured destination; installation {} is already configured as destination {existing}",
                    push.installation_id
                )));
            }
        }
        let (
            installation,
            sender_record,
            preview_key,
            preview_revision,
            previous_key,
            previous_revision,
            previous_until,
            previews_enabled,
            mailbox_key,
            endpoint,
            idempotency_field,
            credential_stamp,
        ) = match &record.destination {
            Destination::Push(push) => (
                Some(push.installation_id.to_string()),
                Some(push.sender_record_id.to_string()),
                Some(push.preview_keys.current.as_bytes().to_vec()),
                Some(as_i64(push.preview_keys.revision)),
                push.preview_keys
                    .previous
                    .as_ref()
                    .map(|previous| previous.key.as_bytes().to_vec()),
                push.preview_keys
                    .previous
                    .as_ref()
                    .map(|previous| as_i64(previous.revision)),
                push.preview_keys
                    .previous
                    .as_ref()
                    .map(|previous| as_i64(previous.retired_until_ms.get())),
                i64::from(push.previews_enabled),
                push.mailbox_key.map(|key| key.as_bytes().to_vec()),
                None,
                None,
                None,
            ),
            Destination::External(external) => (
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                0,
                None,
                Some(external.endpoint.clone()),
                match &external.idempotency {
                    Idempotency::Supported { field } => Some(field.clone()),
                    Idempotency::Unsupported => None,
                },
                external
                    .credential
                    .as_ref()
                    .map(|stamp| stamp.as_str().to_owned()),
            ),
        };
        if !admit() {
            return Ok(false);
        }
        if let Some((sender_record_id, gateway_origin, now_ms)) = owing {
            transaction.execute(
                "INSERT OR IGNORE INTO delivery_revocations
                     (sender_record_id, gateway_origin, queued_at_ms, attempts, next_attempt_at_ms)
                 VALUES (?1, ?2, ?3, 0, ?3)",
                params![sender_record_id.to_string(), gateway_origin, as_i64(now_ms)],
            )?;
        }
        transaction.execute(
            "INSERT INTO delivery_destinations
                 (destination_id, kind, enabled, configured_at_ms, rule_name, grant_id,
                  installation_id, sender_record_id, preview_key, preview_revision,
                  previous_preview_key, previous_preview_revision, previous_preview_until_ms,
                  previews_enabled, mailbox_key, endpoint, idempotency_field, credential_stamp)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17,
                     ?18)
             ON CONFLICT (destination_id) DO UPDATE SET
                 kind = excluded.kind,
                 enabled = excluded.enabled,
                 rule_name = excluded.rule_name,
                 grant_id = excluded.grant_id,
                 installation_id = excluded.installation_id,
                 sender_record_id = excluded.sender_record_id,
                 preview_key = excluded.preview_key,
                 preview_revision = excluded.preview_revision,
                 previous_preview_key = excluded.previous_preview_key,
                 previous_preview_revision = excluded.previous_preview_revision,
                 previous_preview_until_ms = excluded.previous_preview_until_ms,
                 previews_enabled = excluded.previews_enabled,
                 mailbox_key = excluded.mailbox_key,
                 endpoint = excluded.endpoint,
                 idempotency_field = excluded.idempotency_field,
                 credential_stamp = excluded.credential_stamp",
            params![
                record.id.as_str(),
                record.destination.kind().as_str(),
                i64::from(record.enabled),
                as_i64(record.configured_at_ms.get()),
                record.rule.as_ref().map(|rule| rule.name.clone()),
                record
                    .rule
                    .as_ref()
                    .and_then(|rule| rule.grant_id.map(|id| id.to_string())),
                installation,
                sender_record,
                preview_key,
                preview_revision,
                previous_key,
                previous_revision,
                previous_until,
                previews_enabled,
                mailbox_key,
                endpoint,
                idempotency_field,
                credential_stamp,
            ],
        )?;
        transaction.commit()?;
        Ok(true)
    }

    /// Records that one destination now sends with another stored credential.
    ///
    /// Only the stamp changes, and only on a destination of `kind`. The binding the stamp is part
    /// of changes with it, so a notification admitted while the destination sent with the
    /// credential being replaced is refused at its claim rather than sent with the new one, which
    /// can reach somewhere else. Returns the record as it now stands, or `None` when no destination
    /// of that kind is configured under the identifier.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the write fails.
    pub fn set_destination_credential(
        &mut self,
        destination_id: &DestinationId,
        kind: DestinationKind,
        stamp: &CredentialStamp,
    ) -> Result<Option<DestinationRecord>> {
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let changed = transaction.execute(
            "UPDATE delivery_destinations SET credential_stamp = ?3
              WHERE destination_id = ?1 AND kind = ?2",
            params![destination_id.as_str(), kind.as_str(), stamp.as_str()],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        let record = transaction
            .query_row(
                &format!("{DESTINATION_COLUMNS} WHERE destination_id = ?1"),
                params![destination_id.as_str()],
                decode_destination,
            )
            .optional()?
            .transpose()?;
        transaction.commit()?;
        Ok(record)
    }

    /// Records that this host owes the gateway a revocation of one authorisation, due at once.
    ///
    /// Written when a device is unpaired, in the same breath as the destination and its credential
    /// go, so a host that stops before the gateway has answered still knows what it owes. The
    /// origin is kept because the credential that named it is gone by then. Owing the same
    /// authorisation twice is owing it once.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the write fails.
    pub fn owe_revocation(
        &mut self,
        sender_record_id: PushSenderRecordId,
        gateway_origin: &str,
        now_ms: u64,
    ) -> Result<()> {
        self.connection.execute(
            "INSERT OR IGNORE INTO delivery_revocations
                 (sender_record_id, gateway_origin, queued_at_ms, attempts, next_attempt_at_ms)
             VALUES (?1, ?2, ?3, 0, ?3)",
            params![sender_record_id.to_string(), gateway_origin, as_i64(now_ms)],
        )?;
        Ok(())
    }

    /// The revocations this host owes whose turn has come, oldest first, at most `limit`.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the read fails and
    /// [`DeliveryError::JournalUnreadable`] when a stored identifier is not one this build writes.
    pub fn revocations_due(&self, now_ms: u64, limit: usize) -> Result<Vec<OwedRevocation>> {
        let mut statement = self.connection.prepare(
            "SELECT sender_record_id, gateway_origin, queued_at_ms, attempts
             FROM delivery_revocations WHERE next_attempt_at_ms <= ?1
             ORDER BY queued_at_ms, sender_record_id LIMIT ?2",
        )?;
        let rows = statement.query_map(
            params![as_i64(now_ms), i64::try_from(limit).unwrap_or(i64::MAX)],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            },
        )?;
        let mut owed = Vec::new();
        for row in rows {
            let (sender_record, gateway_origin, queued_at_ms, attempts) = row?;
            owed.push(OwedRevocation {
                sender_record_id: sender_record.parse().map_err(|_| {
                    DeliveryError::JournalUnreadable(
                        "a revocation is owed under an identifier this build does not write",
                    )
                })?,
                gateway_origin,
                queued_at_ms: as_u64(queued_at_ms),
                attempts: u32::try_from(attempts).unwrap_or(u32::MAX),
            });
        }
        Ok(owed)
    }

    /// Records that an owed revocation was tried and not settled, and when it is tried again.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the write fails.
    pub fn note_revocation_attempt(
        &mut self,
        sender_record_id: PushSenderRecordId,
        next_attempt_at_ms: u64,
    ) -> Result<()> {
        self.connection.execute(
            "UPDATE delivery_revocations
             SET attempts = attempts + 1, next_attempt_at_ms = ?2
             WHERE sender_record_id = ?1",
            params![sender_record_id.to_string(), as_i64(next_attempt_at_ms)],
        )?;
        Ok(())
    }

    /// Records that a revocation is no longer owed: the gateway has it, or will never take it.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the write fails.
    pub fn settle_revocation(&mut self, sender_record_id: PushSenderRecordId) -> Result<()> {
        self.connection.execute(
            "DELETE FROM delivery_revocations WHERE sender_record_id = ?1",
            params![sender_record_id.to_string()],
        )?;
        Ok(())
    }

    /// Whether this host owes the gateway a revocation of one authorisation.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the read fails.
    pub fn revocation_owed(&self, sender_record_id: PushSenderRecordId) -> Result<bool> {
        Ok(self
            .connection
            .query_row(
                "SELECT 1 FROM delivery_revocations WHERE sender_record_id = ?1",
                params![sender_record_id.to_string()],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// Every authorisation this host owes the gateway a revocation of, due or not.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the read fails and
    /// [`DeliveryError::JournalUnreadable`] when a stored identifier is not one this build writes.
    pub fn owed_revocations(&self) -> Result<Vec<PushSenderRecordId>> {
        let mut statement = self
            .connection
            .prepare("SELECT sender_record_id FROM delivery_revocations")?;
        let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
        let mut owed = Vec::new();
        for row in rows {
            owed.push(row?.parse().map_err(|_| {
                DeliveryError::JournalUnreadable(
                    "a revocation is owed under an identifier this build does not write",
                )
            })?);
        }
        Ok(owed)
    }

    /// Removes one destination.
    ///
    /// Nothing more is sent to it: every notification queued for it is taken back in the same
    /// transaction, so none waits for a claim to notice. One nothing dispatched is revoked and its
    /// bytes go; one an earlier attempt already dispatched is an outcome this host can no longer
    /// settle, and is recorded as one. Each is classified by the kind of destination it was
    /// admitted for, never by what is configured under the identifier now.
    ///
    /// An attempt on the wire is left to the pass that claimed it, which records whatever its
    /// answer says. What its answer cannot do is lead to another attempt: the notification's
    /// binding is replaced by [`REMOVED_BINDING`], which no destination's digest can equal, so a
    /// claim settles it however the identifier is configured afterwards, an identical destination
    /// included.
    ///
    /// The record goes too, unless a notification or an encrypted object already names it: then it
    /// stays as the name of what was sent, out of service, with no rule and no credential.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the write fails, and
    /// [`DeliveryError::JournalUnreadable`] when a stored kind is not one this build writes.
    pub fn remove_destination(
        &mut self,
        destination_id: &DestinationId,
        now_ms: u64,
    ) -> Result<DestinationRemoval> {
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let configured: Option<i64> = transaction
            .query_row(
                "SELECT 1 FROM delivery_destinations WHERE destination_id = ?1",
                params![destination_id.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        if configured.is_none() {
            return Ok(DestinationRemoval::default());
        }
        let queued: Vec<(String, i64, i64, String)> = {
            let mut statement = transaction.prepare(
                "SELECT notification_id, attempts, dispatched, destination_kind
                   FROM delivery_notifications
                  WHERE destination_id = ?1 AND state IN ('admitted', 'retrying')",
            )?;
            let rows = statement.query_map(params![destination_id.as_str()], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        let mut removal = DestinationRemoval {
            found: true,
            ..DestinationRemoval::default()
        };
        for (identifier, attempts, dispatched, admitted_kind) in queued {
            if dispatched == 0 {
                settle_in(
                    &transaction,
                    &identifier,
                    as_u64(attempts),
                    now_ms,
                    DeliveryState::Revoked,
                    "the destination was removed before this was sent",
                )?;
                removal.revoked += 1;
            } else {
                let admitted_kind = DestinationKind::from_stored(&admitted_kind).ok_or(
                    DeliveryError::JournalUnreadable(
                        "a stored destination kind is not one this build writes",
                    ),
                )?;
                settle_in(
                    &transaction,
                    &identifier,
                    as_u64(attempts),
                    now_ms,
                    unresolved_for(admitted_kind),
                    "the destination was removed after an earlier attempt reached it, so whether \
                     it arrived is not something this host can say",
                )?;
                removal.unresolved += 1;
            }
        }
        removal.fenced = u64::try_from(transaction.execute(
            "UPDATE delivery_notifications SET destination_digest = ?2
              WHERE destination_id = ?1 AND state = 'in_flight'",
            params![destination_id.as_str(), REMOVED_BINDING],
        )?)
        .unwrap_or(u64::MAX);
        let named: i64 = transaction.query_row(
            "SELECT EXISTS (SELECT 1 FROM delivery_notifications WHERE destination_id = ?1)
                 OR EXISTS (SELECT 1 FROM delivery_objects WHERE destination_id = ?1)",
            params![destination_id.as_str()],
            |row| row.get(0),
        )?;
        if named != 0 {
            transaction.execute(
                "UPDATE delivery_destinations
                    SET enabled = 0, rule_name = NULL, grant_id = NULL, credential_stamp = NULL
                  WHERE destination_id = ?1",
                params![destination_id.as_str()],
            )?;
            removal.kept_as_history = true;
        } else {
            transaction.execute(
                "DELETE FROM delivery_destinations WHERE destination_id = ?1",
                params![destination_id.as_str()],
            )?;
        }
        transaction.commit()?;
        Ok(removal)
    }

    /// Returns one destination record.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the read fails, and
    /// [`DeliveryError::JournalUnreadable`] when the row cannot be decoded.
    pub fn destination(&self, id: &DestinationId) -> Result<Option<DestinationRecord>> {
        let mut statement = self
            .connection
            .prepare(&format!("{DESTINATION_COLUMNS} WHERE destination_id = ?1"))?;
        let record = statement
            .query_row(params![id.as_str()], decode_destination)
            .optional()?;
        record.transpose()
    }

    /// Returns the authorisation a notification was sent under, when the paired device it went to
    /// still holds the registration the notification was admitted for, and nothing otherwise.
    ///
    /// The journal keeps no record of which authorisation sent a notification, only the digest of
    /// the destination as it stood at admission, which holds the device's installation and
    /// authorisation among much else. So the host can show the authorisation only when the
    /// destination configured now is that destination again, apart from whether it is in service
    /// and which choice of previews it holds. A device that registers under another authorisation,
    /// a rule with another grant, another stored-envelope key, or a destination removed since
    /// leaves nothing to show it by. A request about a notification is made under the
    /// authorisation this returns and under no other.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the read fails, and
    /// [`DeliveryError::JournalUnreadable`] when a row cannot be decoded.
    pub fn authorisation_of(
        &self,
        notification_id: NotificationId,
    ) -> Result<Option<PushSenderRecordId>> {
        let admitted: Option<(String, String)> = self
            .connection
            .query_row(
                "SELECT destination_id, destination_digest FROM delivery_notifications
                  WHERE notification_id = ?1",
                params![notification_id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((destination, admitted_for)) = admitted else {
            return Ok(None);
        };
        Ok(self
            .destination(&DestinationId::new(destination)?)?
            .and_then(|record| authorisation_sent_under(&record, &admitted_for)))
    }

    /// Returns one enabled destination record, or the refusal that names it.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::NoDestination`] when nothing enabled is configured under that
    /// name.
    pub fn enabled_destination(&self, id: &DestinationId) -> Result<DestinationRecord> {
        self.destination(id)?
            .filter(|record| record.enabled)
            .ok_or_else(|| DeliveryError::NoDestination(id.to_string()))
    }

    /// Returns every configured destination.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the read fails.
    pub fn destinations(&self) -> Result<Vec<DestinationRecord>> {
        let mut statement = self
            .connection
            .prepare(&format!("{DESTINATION_COLUMNS} ORDER BY destination_id"))?;
        let rows = statement.query_map([], decode_destination)?;
        let mut records = Vec::new();
        for row in rows {
            records.push(row??);
        }
        Ok(records)
    }

    // ----- admission and attempts --------------------------------------------------------

    /// Admits one produced notification to the outbox.
    ///
    /// The event reference is a foreign key, so an event this journal has not taken refuses the
    /// whole insert. That refusal is section 16's *the host writes the underlying event first*,
    /// enforced by the store rather than by an order somebody kept.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::NoUnderlyingEvent`] when the event has not been taken,
    /// [`DeliveryError::NoDestination`] when the destination is not configured, and
    /// [`DeliveryError::JournalUnavailable`] when the write fails.
    pub fn admit(&mut self, record: &DeliveryRecord) -> Result<()> {
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        admit_in(&transaction, record)?;
        transaction.commit()?;
        Ok(())
    }

    /// Writes every notification one event produced, its allowance and the event's completion.
    ///
    /// One transaction, because they are one fact: this event has been produced from, these are
    /// the notifications it produced, and this is what they spent. A crash before the commit
    /// leaves the event unproduced and the allowance unspent, so the recovery pass produces from
    /// it again and nothing is charged for a notification nobody admitted.
    ///
    /// It is idempotent by the event's own `produced` flag: an event this journal has already
    /// produced from writes nothing and returns `false`.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::Fenced`] when privacy mode has stopped this environment's outbox,
    /// [`DeliveryError::LateResult`] when a record names a generation that is not in force,
    /// [`DeliveryError::NoUnderlyingEvent`] when the event has not been taken, and
    /// [`DeliveryError::JournalUnavailable`] when the write fails.
    pub fn produce(
        &mut self,
        event: &EventKey,
        records: &[DeliveryRecord],
        spent: &[(DestinationId, StoredBudget)],
        objects: &[StagedObject],
    ) -> Result<bool> {
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let (generation, fenced): (i64, i64) = transaction.query_row(
            "SELECT generation, fenced FROM delivery_privacy WHERE id = 0",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        if fenced != 0 {
            return Err(DeliveryError::Fenced);
        }
        let taken: Option<(i64, i64)> = transaction
            .query_row(
                "SELECT produced, privacy_generation FROM delivery_events WHERE event_key = ?1",
                params![event.stored()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        match taken {
            None => return Err(DeliveryError::NoUnderlyingEvent(event.stored())),
            Some((produced, _)) if produced != 0 => return Ok(false),
            // A notice captured before a privacy boundary belongs to work that boundary ended.
            // Producing from it now would give old content the new generation, which is exactly
            // what the generation exists to stop.
            Some((_, captured)) if captured != generation => {
                return Err(DeliveryError::LateResult {
                    produced_under: as_u64(captured),
                    in_force: as_u64(generation),
                });
            }
            Some(_) => {}
        }
        for record in records {
            admit_in(&transaction, record)?;
        }
        for (destination, budget) in spent {
            record_budget_in(&transaction, destination, budget)?;
        }
        for object in objects {
            transaction.execute(
                "INSERT INTO delivery_objects (envelope_id, destination_id, sealed, expires_at_ms)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (envelope_id) DO UPDATE SET
                     sealed = excluded.sealed,
                     expires_at_ms = excluded.expires_at_ms",
                params![
                    object.envelope_id.to_string(),
                    object.destination_id.as_str(),
                    object.sealed,
                    as_i64(object.expires_at_ms.get()),
                ],
            )?;
        }
        transaction.execute(
            "UPDATE delivery_events SET produced = 1, decision = ?2 WHERE event_key = ?1",
            params![event.stored(), DECISION_PRODUCED],
        )?;
        transaction.commit()?;
        Ok(true)
    }

    /// Returns the privacy generation one taken event's notice was captured under.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::NoUnderlyingEvent`] when the event has not been taken, and
    /// [`DeliveryError::JournalUnavailable`] when the read fails.
    pub fn event_generation(&self, event: &EventKey) -> Result<u64> {
        let generation: Option<i64> = self
            .connection
            .query_row(
                "SELECT privacy_generation FROM delivery_events WHERE event_key = ?1",
                params![event.stored()],
                |row| row.get(0),
            )
            .optional()?;
        generation
            .map(as_u64)
            .ok_or_else(|| DeliveryError::NoUnderlyingEvent(event.stored()))
    }

    /// Returns how many events this journal took and has produced nothing from.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the read fails.
    pub fn pending_count(&self) -> Result<u64> {
        let pending: i64 = self.connection.query_row(
            "SELECT COUNT(*) FROM delivery_events WHERE produced = 0",
            [],
            |row| row.get(0),
        )?;
        Ok(as_u64(pending))
    }

    /// Returns the events this journal took after position `after` and has produced nothing
    /// from, in the order it took them, at most `limit` of them.
    ///
    /// A restart finishes these before it reads a new page: the cursor has already moved past
    /// them, so nothing else will offer them again. The position is what lets a recovery walk every
    /// page once: an event it cannot finish stays pending, and the next page starts after it rather
    /// than with it.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the read fails.
    pub fn pending_events(&self, after: u64, limit: usize) -> Result<Vec<PendingEvent>> {
        let mut statement = self.connection.prepare(
            "SELECT event_key, source, notice, recorded_at_ms, taken_seq FROM delivery_events
              WHERE produced = 0 AND taken_seq > ?1 ORDER BY taken_seq LIMIT ?2",
        )?;
        let rows = statement.query_map(params![as_i64(after), limit as i64], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<Vec<u8>>>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, i64>(4)?,
            ))
        })?;
        let mut pending = Vec::new();
        for row in rows {
            let (stored, source, notice, recorded, taken_seq) = row?;
            let source =
                EventSource::from_stored(&source).ok_or(DeliveryError::JournalUnreadable(
                    "a stored event source is not one this build writes",
                ))?;
            let identity = stored
                .split_once(':')
                .map(|(_, identity)| identity.to_owned())
                .ok_or(DeliveryError::JournalUnreadable(
                    "a stored event key is not one this build writes",
                ))?;
            pending.push(PendingEvent {
                taken_seq: as_u64(taken_seq),
                key: EventKey { source, identity },
                notice: notice.unwrap_or_default(),
                recorded_at_ms: TimestampMs::new(as_u64(recorded)),
            });
        }
        Ok(pending)
    }

    /// Drops a retired preview key whose outstanding notifications have all expired.
    ///
    /// Section 16 keeps a bounded previous preview key *only until outstanding notification
    /// expiry*, and a bound nothing enforces is not a bound. This is the enforcement, and a
    /// producer runs it on its own cadence.
    ///
    /// Returns how many destinations stopped holding one.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the write fails.
    pub fn forget_expired_preview_keys(&mut self, now_ms: u64) -> Result<u64> {
        let changed = self.connection.execute(
            "UPDATE delivery_destinations
                SET previous_preview_key = NULL,
                    previous_preview_revision = NULL,
                    previous_preview_until_ms = NULL
              WHERE previous_preview_until_ms IS NOT NULL
                AND previous_preview_until_ms <= ?1",
            params![as_i64(now_ms)],
        )?;
        Ok(changed as u64)
    }

    /// Takes one due delivery for this caller, in one transaction, or refuses it.
    ///
    /// A pass that selected a page and then sent from it would be sending from a read: privacy
    /// mode can fence the outbox, another pass can take the same row, and the expiry can arrive,
    /// all between the selection and the send. So the claim is the write that decides. It reads
    /// the fence, the generation, the state, the due time, the expiry and the content **inside**
    /// the transaction that moves the row to [`DeliveryState::InFlight`], counts the attempt and
    /// takes the row out of the outbox. Nothing else can claim it afterwards, and a host that
    /// stops with the row claimed finds an in-flight record with no outbox row, which is what
    /// reconciliation is for.
    ///
    /// An expiry that has passed is settled here rather than sent: section 16 stops retrying at
    /// expiry, and settling it in this transaction is what stops a caller acting on a stale clock.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the journal cannot be read or written.
    pub fn claim(&mut self, notification_id: NotificationId, now_ms: u64) -> Result<Claim> {
        let identifier = notification_id.to_string();
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let generation: i64 = transaction.query_row(
            "SELECT generation FROM delivery_privacy WHERE id = 0",
            [],
            |row| row.get(0),
        )?;
        type Row = (
            String,
            String,
            i64,
            i64,
            i64,
            Option<Vec<u8>>,
            Option<i64>,
            String,
            String,
            Option<String>,
            i64,
            String,
        );
        let row: Option<Row> = transaction
            .query_row(
                "SELECT n.destination_id, n.state, n.attempts, n.expires_at_ms,
                        n.privacy_generation, n.content, o.due_at_ms,
                        n.destination_digest, n.authority_digest, o.next_action,
                        n.dispatched, n.destination_kind
                   FROM delivery_notifications n
                   LEFT JOIN delivery_outbox o ON o.notification_id = n.notification_id
                  WHERE n.notification_id = ?1",
                params![identifier],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                        row.get(6)?,
                        row.get(7)?,
                        row.get(8)?,
                        row.get(9)?,
                        row.get(10)?,
                        row.get(11)?,
                    ))
                },
            )
            .optional()?;
        let Some((
            destination,
            state,
            attempts,
            expires,
            record_generation,
            content,
            due_at,
            destination_digest,
            authority_digest,
            next_action,
            dispatched,
            kind,
        )) = row
        else {
            return Ok(Claim::Refused(ClaimRefusal::Missing));
        };
        // The generation alone decides, fenced or not. Content admitted before privacy mode fenced
        // the outbox is of an earlier generation, and the only rows of the generation the fence
        // stands at are the alerts privacy mode lets through ([`DeliveryJournal::take_private`]).
        if record_generation != generation {
            return Ok(Claim::Refused(ClaimRefusal::WrongGeneration));
        }
        let state = DeliveryState::from_stored(&state).ok_or(DeliveryError::JournalUnreadable(
            "a stored delivery state is not one this build writes",
        ))?;
        if !matches!(state, DeliveryState::Admitted | DeliveryState::Retrying) {
            return Ok(Claim::Refused(ClaimRefusal::NotEligible));
        }
        let Some(due_at) = due_at else {
            return Ok(Claim::Refused(ClaimRefusal::NotEligible));
        };
        let kind = DestinationKind::from_stored(&kind).ok_or(DeliveryError::JournalUnreadable(
            "a stored destination kind is not one this build writes",
        ))?;
        if as_u64(expires) <= now_ms {
            // Section 16 stops at expiry. Settling it here, in the transaction that would
            // otherwise have handed it to a sender, is what makes that true of a pass whose clock
            // moved on while it was blocked. An expiry this host observed is not an outcome for
            // something it has already sent, so a record an earlier attempt dispatched keeps its
            // uncertainty instead.
            let settled = if dispatched == 0 {
                DeliveryState::Expired
            } else {
                unresolved_for(kind)
            };
            settle_in(
                &transaction,
                &identifier,
                as_u64(attempts),
                now_ms,
                settled,
                if dispatched == 0 {
                    "the notification expired before this attempt could be made"
                } else {
                    "the notification expired after an attempt had already reached the \
                     destination, so what became of it is not this host's to say"
                },
            )?;
            transaction.commit()?;
            return Ok(Claim::Settled(settled));
        }
        // The destination this was built for, as it stood at admission, against the destination
        // configured now. An endpoint edited after admission is another recipient, and content
        // admitted for the first one is not admitted for it.
        let configured: Option<DestinationRecord> = transaction
            .query_row(
                &format!("{DESTINATION_COLUMNS} WHERE destination_id = ?1"),
                params![destination],
                decode_destination,
            )
            .optional()?
            .transpose()?;
        let admitted_for = match configured {
            Some(configured) if configured.binding_digest() == destination_digest => configured,
            _ => {
                // Reconfiguring a destination ends what this host may still send there. It does
                // not establish what became of what an earlier attempt already handed over, so a
                // record that was dispatched keeps its uncertainty rather than being cleared.
                let settled = if dispatched == 0 {
                    DeliveryState::Revoked
                } else {
                    unresolved_for(kind)
                };
                settle_in(
                    &transaction,
                    &identifier,
                    as_u64(attempts),
                    now_ms,
                    settled,
                    if dispatched == 0 {
                        "the destination this was admitted for is not the destination configured \
                         now"
                    } else {
                        "the destination this was admitted for is not the destination configured \
                         now, and an attempt had already reached it, so what became of it is not \
                         this host's to say"
                    },
                )?;
                transaction.commit()?;
                return Ok(Claim::Settled(settled));
            }
        };
        if as_u64(due_at) > now_ms {
            return Ok(Claim::Refused(ClaimRefusal::NotDue));
        }
        let next = next_action
            .as_deref()
            .and_then(crate::push::NextAction::from_stored)
            .ok_or(DeliveryError::JournalUnreadable(
                "a stored next action is not one this build writes",
            ))?;
        // A status question carries the notification identifier and no request, so a record whose
        // request has gone with an earlier settlement can still be asked about. Anything that
        // would present a request to a destination cannot.
        let content = match content {
            Some(content) => content,
            None if next == crate::push::NextAction::Receipt => Vec::new(),
            None => return Ok(Claim::Refused(ClaimRefusal::NoContent)),
        };
        let attempt = as_u64(attempts).saturating_add(1);
        transaction.execute(
            "UPDATE delivery_notifications SET state = 'in_flight', attempts = ?2
              WHERE notification_id = ?1",
            params![identifier, as_i64(attempt)],
        )?;
        transaction.execute(
            "INSERT INTO delivery_attempts
                 (notification_id, attempt, started_at_ms, settled_at_ms, outcome, detail)
             VALUES (?1, ?2, ?3, NULL, NULL, NULL)
             ON CONFLICT (notification_id, attempt) DO UPDATE SET started_at_ms = excluded.started_at_ms",
            params![identifier, as_i64(attempt), as_i64(now_ms)],
        )?;
        // The outbox row goes with the claim. A row in the outbox is work nothing is doing; one
        // that a pass is doing belongs to that pass until it records what happened.
        transaction.execute(
            "DELETE FROM delivery_outbox WHERE notification_id = ?1",
            params![identifier],
        )?;
        transaction.commit()?;
        Ok(Claim::Taken(Box::new(ClaimedDelivery {
            notification_id,
            destination_id: DestinationId::new(destination)?,
            attempt,
            expires_at_ms: TimestampMs::new(as_u64(expires)),
            privacy_generation: as_u64(record_generation),
            destination: admitted_for,
            authority_digest,
            next,
            content,
        })))
    }

    /// Records one state transition, its attempt row and its outbox row together.
    ///
    /// The request bytes stay only when the state this writes is still moving and the next action
    /// it schedules presents the request again: a send, or a renewal and then a send. Every other
    /// transition takes them, whatever the caller proposed and whatever the state became on the
    /// way here. A settlement, an unknown outcome included, needs no request: what resolves an
    /// unknown outcome is a question that carries the notification identifier and nothing else.
    /// Nor does a notification the gateway is holding, whose next step is that question. A request
    /// kept for a send nobody will make is plaintext kept for nothing, and the table refuses it.
    ///
    /// The transition is refused unless the record is still the one the caller claimed: in flight
    /// at exactly this attempt. Anything else is a settlement for work somebody else has already
    /// moved on, and writing it would undo a cancellation or a reconciliation. `Ok(false)` says
    /// so; it is not an error, because losing a race is an ordinary thing for a pass to do.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the write fails.
    pub fn record_attempt(&mut self, transition: &Transition) -> Result<bool> {
        self.record(transition, true)
    }

    /// Records that a claimed attempt was not made, and gives the attempt back.
    ///
    /// A claim counts its attempt before anything is presented, and an attempt that never reached
    /// the point of presenting anything has used nothing up: a credential whose renewal is not
    /// asked for again until a wait is over cannot send, whatever the clock does meanwhile, and
    /// the notification must stay as able to be sent as it was when the claim took it. The row
    /// goes back to the state `transition` names, with the attempt count it had before the claim,
    /// no attempt row for the claimed number, and the outbox row `transition` schedules.
    ///
    /// Only a transition that is still moving can give an attempt back. One that settles the
    /// record, as privacy mode does when it has ended the generation this was queued under, keeps
    /// the attempt it was claimed as, because nothing is left to be attempted. As with
    /// [`Self::record_attempt`], `Ok(false)` says the record is no longer the one the caller
    /// claimed.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the write fails.
    pub fn record_unattempted(&mut self, transition: &Transition) -> Result<bool> {
        self.record(transition, false)
    }

    /// Writes one transition for the attempt the caller claimed, spending that attempt or giving
    /// it back.
    fn record(&mut self, transition: &Transition, spends_the_attempt: bool) -> Result<bool> {
        let identifier = transition.notification_id.to_string();
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let held: Option<(String, i64, i64, i64, String)> = transaction
            .query_row(
                "SELECT state, attempts, privacy_generation, dispatched, destination_kind
                   FROM delivery_notifications
                  WHERE notification_id = ?1",
                params![identifier],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )
            .optional()?;
        let (record_generation, dispatched_before, kind) = match held {
            Some((state, attempts, record_generation, dispatched, kind))
                if state == DeliveryState::InFlight.as_str()
                    && as_u64(attempts) == transition.attempt =>
            {
                (
                    as_u64(record_generation),
                    dispatched != 0,
                    DestinationKind::from_stored(&kind).ok_or(DeliveryError::JournalUnreadable(
                        "a stored destination kind is not one this build writes",
                    ))?,
                )
            }
            _ => return Ok(false),
        };
        // What an earlier attempt did is part of this record, not of this attempt. A notification
        // one attempt handed to the gateway is one the gateway may still deliver, whatever the
        // attempt after it failed to do, so the history and not the last answer decides whether
        // the outcome is still open.
        let left_this_host = transition.left_this_host || dispatched_before;
        // Privacy mode can fence the outbox while an attempt is on the wire, and the answer to
        // that attempt arrives afterwards. It is recorded, because what happened happened, but it
        // does not put the notification back to work: an answer that asks for another attempt
        // would restore an outbox row and hold its content past the boundary privacy mode drew,
        // and the row would stop counting as outstanding while the gateway was still retrying it.
        // What is left instead is what is true: an outcome nobody knows, when the attempt reached
        // the gateway, and a cancellation when it did not.
        let generation: i64 = transaction.query_row(
            "SELECT generation FROM delivery_privacy WHERE id = 0",
            [],
            |row| row.get(0),
        )?;
        let walked_past = record_generation != as_u64(generation);
        let transition = &if walked_past && !transition.state.is_settled() {
            Transition {
                state: if left_this_host {
                    unresolved_for(kind)
                } else {
                    DeliveryState::Cancelled
                },
                next: crate::push::NextAction::None,
                next_attempt_at_ms: None,
                detail: Some(format!(
                    "privacy mode ended the generation this was queued under: {}",
                    transition.detail.as_deref().unwrap_or("no further attempt")
                )),
                ..transition.clone()
            }
        } else if left_this_host
            && !transition.reported_by_destination
            && matches!(
                transition.state,
                DeliveryState::Abandoned
                    | DeliveryState::Expired
                    | DeliveryState::Revoked
                    | DeliveryState::Cancelled
            )
        {
            // This host stopping, its own deadline passing, an authorisation it no longer holds
            // and privacy mode taking back a read of the gateway's decision are all facts about
            // this host. None of them settles what became of something the gateway or the service
            // already has: a destination reconfigured after a dispatch, a credential this host
            // lost, or a status read that was never presented says nothing about the notification
            // that went.
            Transition {
                state: unresolved_for(kind),
                next: crate::push::NextAction::None,
                next_attempt_at_ms: None,
                detail: Some(format!(
                    "this host stopped before the outcome was known: {}",
                    transition.detail.as_deref().unwrap_or("no further attempt")
                )),
                ..transition.clone()
            }
        } else if transition.state == DeliveryState::OutcomeUnknown {
            // An unknown outcome means the question can be asked again, and only a gateway answers
            // one. An external service has no such question, so section 25's marked uncertainty
            // is what the record says instead of a question nobody will ever put.
            Transition {
                state: unresolved_for(kind),
                ..transition.clone()
            }
        } else {
            transition.clone()
        };
        // The conversions above can settle a transition whose caller thought it was still
        // moving, and a settled record has no attempt left to give back.
        let attempts_after = if spends_the_attempt || transition.state.is_settled() {
            transition.attempt
        } else {
            transition.attempt.saturating_sub(1)
        };
        if attempts_after == transition.attempt {
            transaction.execute(
                "INSERT INTO delivery_attempts
                     (notification_id, attempt, started_at_ms, settled_at_ms, outcome, detail)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT (notification_id, attempt) DO UPDATE SET
                     settled_at_ms = excluded.settled_at_ms,
                     outcome = excluded.outcome,
                     detail = excluded.detail",
                params![
                    identifier,
                    as_i64(transition.attempt),
                    as_i64(transition.started_at_ms.get()),
                    transition.settled_at_ms.map(|at| as_i64(at.get())),
                    transition.settled_at_ms.map(|_| transition.state.as_str()),
                    transition.detail.as_deref(),
                ],
            )?;
        } else {
            transaction.execute(
                "DELETE FROM delivery_attempts WHERE notification_id = ?1 AND attempt = ?2",
                params![identifier, as_i64(transition.attempt)],
            )?;
        }
        // Decided from what is written, not from what was proposed: the conversions above can
        // settle a transition its caller thought was still moving.
        let holds_request = !transition.state.is_settled()
            && transition.next.presents_request()
            && transition.next_attempt_at_ms.is_some();
        let (reason, into, count, next) = suppression_columns(transition.suppression.as_ref());
        transaction.execute(
            "UPDATE delivery_notifications
                SET state = ?2,
                    attempts = ?3,
                    detail = COALESCE(?4, detail),
                    content = CASE WHEN ?5 = 1 THEN content ELSE NULL END,
                    suppression_reason = COALESCE(?6, suppression_reason),
                    suppression_into = COALESCE(?7, suppression_into),
                    suppression_count = COALESCE(?8, suppression_count),
                    suppression_next_ms = COALESCE(?9, suppression_next_ms),
                    dispatched = MAX(dispatched, ?10)
              WHERE notification_id = ?1",
            params![
                identifier,
                transition.state.as_str(),
                as_i64(attempts_after),
                transition.detail.as_deref(),
                i64::from(holds_request),
                reason,
                into,
                count,
                next,
                i64::from(transition.left_this_host),
            ],
        )?;
        // The encrypted object a preview refers to is kept for as long as the request that refers
        // to it, and not longer: a notification that will not be presented again has no use for
        // the detail it moved out of its preview.
        if !holds_request {
            forget_detail_in(&transaction, &identifier)?;
        }
        match transition.next_attempt_at_ms {
            Some(due) if !transition.state.is_settled() => {
                transaction.execute(
                    "INSERT INTO delivery_outbox (notification_id, due_at_ms, attempt, next_action)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT (notification_id) DO UPDATE SET
                         due_at_ms = excluded.due_at_ms,
                         attempt = excluded.attempt,
                         next_action = excluded.next_action",
                    params![
                        identifier,
                        as_i64(due.get()),
                        as_i64(attempts_after),
                        transition.next.as_str()
                    ],
                )?;
            }
            _ => {
                transaction.execute(
                    "DELETE FROM delivery_outbox WHERE notification_id = ?1",
                    params![identifier],
                )?;
            }
        }
        // A window is released as soon as the update it names can no longer arrive. Reaching the
        // gateway is not arriving: a refusal, a revocation and an expiry all reach it and none of
        // them is ever shown, so the state rather than the attempt decides this.
        if !transition.state.may_still_arrive() {
            transaction.execute(
                "UPDATE delivery_budget
                 SET collapse_into = NULL, collapse_opened_at_ms = NULL, collapse_count = 0
                 WHERE collapse_into = ?1",
                params![identifier],
            )?;
        }
        transaction.commit()?;
        Ok(true)
    }

    /// Returns the deliveries whose next attempt is due at `now_ms`: at most `each` that present
    /// a request, oldest first, and then at most `each` status questions, oldest first.
    ///
    /// This is a **selection**, and nothing is sent from a selection: [`DeliveryJournal::claim`]
    /// is the write that decides, and it reads every one of these conditions again inside its own
    /// transaction. What this read is for is choosing which records to try to claim, and for a
    /// caller that wants to see what the outbox is holding.
    ///
    /// Only rows of the generation in force are offered: privacy mode stops the queue reaching
    /// anything outside this host at once by starting a new generation, and that is expressed by
    /// the read rather than by every caller remembering to ask. While the outbox is fenced the
    /// generation in force is the fence's, and the rows of it are the alerts privacy mode lets
    /// through. A record admitted under an earlier generation is content privacy mode has already
    /// walked past, and nor is one whose own expiry has passed offered: section 16 stops retrying
    /// at expiry, and the read is where that is kept rather than every sender remembering it.
    ///
    /// A record with no request left is selected only when what is due is a status question,
    /// which carries the notification identifier and nothing else. Anything that would present a
    /// request needs one to present.
    ///
    /// The two kinds are selected apart, each with its own bound, because they wait on different
    /// things: a send on nothing but its turn, a question on the gateway's hourly allowance for
    /// questions. Under one bound, a backlog of either would fill every selection and the other
    /// would never be offered: questions the allowance cannot cover yet would hold back sends,
    /// and a steady run of sends would keep an older question from ever being asked.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the read fails.
    pub fn due(&self, now_ms: u64, each: usize) -> Result<Vec<DueDelivery>> {
        let generation = self.generation()?;
        let mut due = Vec::new();
        for kind in [
            "n.content IS NOT NULL AND o.next_action <> 'receipt'",
            "o.next_action = 'receipt'",
        ] {
            let mut statement = self.connection.prepare(&format!(
                "SELECT n.notification_id, n.destination_id, n.attempts, n.expires_at_ms,
                        n.privacy_generation, n.content, o.next_action
                   FROM delivery_outbox o JOIN delivery_notifications n
                     ON n.notification_id = o.notification_id
                  WHERE o.due_at_ms <= ?1
                    AND {kind}
                    AND n.expires_at_ms > ?1
                    AND n.privacy_generation = ?3
                  ORDER BY o.due_at_ms, n.admitted_at_ms
                  LIMIT ?2"
            ))?;
            let rows = statement.query_map(
                params![as_i64(now_ms), each as i64, as_i64(generation)],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, i64>(4)?,
                        row.get::<_, Option<Vec<u8>>>(5)?.unwrap_or_default(),
                        row.get::<_, String>(6)?,
                    ))
                },
            )?;
            for row in rows {
                let (identifier, destination, attempts, expires, generation, content, next) = row?;
                due.push(DueDelivery {
                    notification_id: parse_notification(&identifier)?,
                    destination_id: DestinationId::new(destination)?,
                    attempts: as_u64(attempts),
                    expires_at_ms: TimestampMs::new(as_u64(expires)),
                    privacy_generation: as_u64(generation),
                    next: crate::push::NextAction::from_stored(&next).ok_or(
                        DeliveryError::JournalUnreadable(
                            "a stored next action is not one this build writes",
                        ),
                    )?,
                    content,
                });
            }
        }
        Ok(due)
    }

    /// Returns one delivery record.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the read fails.
    pub fn delivery(&self, notification_id: NotificationId) -> Result<Option<DeliveryRecord>> {
        let mut statement = self.connection.prepare(&format!(
            "{NOTIFICATION_COLUMNS} WHERE notification_id = ?1"
        ))?;
        let record = statement
            .query_row(params![notification_id.to_string()], decode_delivery)
            .optional()?;
        record.transpose()
    }

    /// Returns every delivery produced from one underlying event.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the read fails.
    pub fn deliveries_for(&self, event: &EventKey) -> Result<Vec<DeliveryRecord>> {
        let mut statement = self.connection.prepare(&format!(
            "{NOTIFICATION_COLUMNS} WHERE event_key = ?1 ORDER BY admitted_at_ms"
        ))?;
        let rows = statement.query_map(params![event.stored()], decode_delivery)?;
        let mut records = Vec::new();
        for row in rows {
            records.push(row??);
        }
        Ok(records)
    }

    /// Returns every delivery, oldest first. Every request this host made is retained.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the read fails.
    pub fn deliveries(&self) -> Result<Vec<DeliveryRecord>> {
        let mut statement = self
            .connection
            .prepare(&format!("{NOTIFICATION_COLUMNS} ORDER BY admitted_at_ms"))?;
        let rows = statement.query_map([], decode_delivery)?;
        let mut records = Vec::new();
        for row in rows {
            records.push(row??);
        }
        Ok(records)
    }

    /// Returns every attempt at one delivery, in order.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the read fails.
    pub fn attempts(&self, notification_id: NotificationId) -> Result<Vec<AttemptRecord>> {
        let mut statement = self.connection.prepare(
            "SELECT attempt, started_at_ms, settled_at_ms, outcome, detail
               FROM delivery_attempts WHERE notification_id = ?1 ORDER BY attempt",
        )?;
        let rows = statement.query_map(params![notification_id.to_string()], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, Option<i64>>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, Option<String>>(4)?,
            ))
        })?;
        let mut attempts = Vec::new();
        for row in rows {
            let (attempt, started, settled, outcome, detail) = row?;
            attempts.push(AttemptRecord {
                notification_id,
                attempt: as_u64(attempt),
                started_at_ms: TimestampMs::new(as_u64(started)),
                settled_at_ms: settled.map(|at| TimestampMs::new(as_u64(at))),
                outcome: outcome
                    .as_deref()
                    .map(|stored| {
                        DeliveryState::from_stored(stored).ok_or(DeliveryError::JournalUnreadable(
                            "a stored outcome is not one this build writes",
                        ))
                    })
                    .transpose()?,
                detail,
            });
        }
        Ok(attempts)
    }

    // ----- privacy -----------------------------------------------------------------------

    /// Stops every content-bearing queue at once and records the generation it was stopped at.
    ///
    /// Returns how many queues were stopped and how many items they were holding.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the write fails.
    pub fn fence(&mut self, generation: u64) -> Result<(u64, u64)> {
        let holding: i64 =
            self.connection
                .query_row("SELECT COUNT(*) FROM delivery_outbox", [], |row| row.get(0))?;
        self.connection.execute(
            "UPDATE delivery_privacy SET generation = ?1, fenced = 1 WHERE id = 0",
            params![as_i64(generation)],
        )?;
        Ok((1, as_u64(holding)))
    }

    /// Returns whether the outbox is fenced.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the read fails.
    pub fn is_fenced(&self) -> Result<bool> {
        let fenced: i64 = self.connection.query_row(
            "SELECT fenced FROM delivery_privacy WHERE id = 0",
            [],
            |row| row.get(0),
        )?;
        Ok(fenced != 0)
    }

    /// Returns the generation this journal last recorded.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the read fails.
    pub fn generation(&self) -> Result<u64> {
        let generation: i64 = self.connection.query_row(
            "SELECT generation FROM delivery_privacy WHERE id = 0",
            [],
            |row| row.get(0),
        )?;
        Ok(as_u64(generation))
    }

    /// Takes back everything admitted and not dispatched, under a generation before the one in
    /// force.
    ///
    /// The dispatch fact decides, not the state. A record waiting for its next attempt may be one
    /// nothing has sent, which is taken back; or it may be a notification the gateway is holding,
    /// or an external message with an unknown outcome, both of which have already left.
    /// Cancelling one of those would claim this host took back something it cannot reach. A
    /// notification is moved to an unknown outcome instead, which a status question can still
    /// resolve and which counts as outstanding until one does; an external message, which no
    /// question can resolve, is marked as the duplicate-delivery uncertainty it is. Which of the
    /// two a record becomes is decided by the kind it was admitted for, never by what its
    /// destination identifier is configured as now. Every one of them loses its request bytes.
    ///
    /// While the outbox is fenced, the alerts privacy mode lets through are of the generation in
    /// force and are left alone, so that running this again, as every start does, takes back only
    /// what the fence found.
    ///
    /// Returns how many were taken back and how much had already left this host and cannot be.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the write fails.
    pub fn cancel_undispatched(&mut self, now_ms: u64) -> Result<(u64, u64)> {
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let before = generations_before_the_fence(&transaction)?;
        let in_flight: i64 = transaction.query_row(
            "SELECT COUNT(*) FROM delivery_notifications
              WHERE (state IN ('in_flight', 'outcome_unknown')
                     OR (dispatched = 1 AND state IN ('admitted', 'retrying')))
                AND privacy_generation < ?1",
            params![before],
            |row| row.get(0),
        )?;
        let cancelled = cancel_waiting_in(&transaction, before, now_ms)?;
        // An event taken and not yet produced from is a notification this host has not built. It
        // is decided here rather than left pending: after the fence lifts, producing from it
        // would give content captured before the boundary the generation that came after it.
        transaction.execute(
            "UPDATE delivery_events SET produced = 1, decision = ?1
              WHERE produced = 0 AND privacy_generation < ?2",
            params![DECISION_CANCELLED, before],
        )?;
        transaction.commit()?;
        Ok((cancelled, as_u64(in_flight)))
    }

    /// Removes the queued content and the preview material this journal holds, of every generation
    /// before the one in force.
    ///
    /// The records stay: what happened is not content, and a host that forgot its own attempts
    /// could not tell a person what the device did not see. The bytes go, all of them but one
    /// kind: the request of an attempt on the wire at this moment, which the pass that claimed it
    /// is presenting and which goes with that attempt's settlement. Under the fence privacy mode
    /// raised first, every answer settles, so that is the end of it. A delivery whose outcome is
    /// unknown keeps nothing: what resolves it is a question about its identifier. While the
    /// outbox is fenced, an alert privacy mode lets through holds no content and is of the
    /// generation in force, so it keeps the request it is waiting to present.
    ///
    /// Returns how many bytes and how many records were emptied.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the write fails.
    pub fn remove_retained(&mut self) -> Result<(u64, u64)> {
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let before = generations_before_the_fence(&transaction)?;
        let bytes: i64 = transaction.query_row(
            "SELECT COALESCE(SUM(LENGTH(content)), 0) FROM delivery_notifications
              WHERE content IS NOT NULL AND state <> 'in_flight' AND privacy_generation < ?1",
            params![before],
            |row| row.get(0),
        )?;
        let object_bytes: i64 = transaction.query_row(
            "SELECT COALESCE(SUM(LENGTH(sealed)), 0) FROM delivery_objects",
            [],
            |row| row.get(0),
        )?;
        let notice_bytes: i64 = transaction.query_row(
            "SELECT COALESCE(SUM(LENGTH(notice)), 0) FROM delivery_events WHERE notice IS NOT NULL",
            [],
            |row| row.get(0),
        )?;
        let emptied = transaction.execute(
            "UPDATE delivery_notifications SET content = NULL
              WHERE content IS NOT NULL AND state <> 'in_flight' AND privacy_generation < ?1",
            params![before],
        )?;
        let objects = transaction.execute("DELETE FROM delivery_objects", [])?;
        // A notice holds the plaintext summary a notification would have been built from, so it
        // is queued content and goes with the rest of it. The event row stays: which event was
        // taken, and that this host decided nothing more about it, is a record rather than
        // content.
        let notices = transaction.execute(
            "UPDATE delivery_events SET notice = NULL WHERE notice IS NOT NULL",
            [],
        )?;
        transaction.commit()?;
        Ok((
            as_u64(bytes)
                .saturating_add(as_u64(object_bytes))
                .saturating_add(as_u64(notice_bytes)),
            (emptied + objects + notices) as u64,
        ))
    }

    /// Returns how much work this journal still has outstanding from before the generation in
    /// force.
    ///
    /// An attempt on the wire and an unknown outcome both count. Reconciliation is this reaching
    /// nought, and a journal that answered nought while a send was in flight would make privacy
    /// mode report complete before it was. While the outbox is fenced, an alert privacy mode lets
    /// through is not cleanup of content captured before the boundary and does not count.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the read fails.
    pub fn outstanding(&self) -> Result<u64> {
        let before = generations_before_the_fence(&self.connection)?;
        let outstanding: i64 = self.connection.query_row(
            "SELECT COUNT(*) FROM delivery_notifications
              WHERE state IN ('in_flight', 'outcome_unknown') AND privacy_generation < ?1",
            params![before],
            |row| row.get(0),
        )?;
        Ok(as_u64(outstanding))
    }

    /// Returns how many sends are on the wire: claimed by a pass and not yet answered, from before
    /// the fence, which is the cleanup privacy mode waits for.
    ///
    /// Those are the only deliveries whose answer is still coming. One settled as an unknown
    /// outcome has left this host and has no answer to wait for. An alert privacy mode let through
    /// is not content captured before the boundary and does not count.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the read fails.
    pub fn on_the_wire(&self) -> Result<u64> {
        let before = generations_before_the_fence(&self.connection)?;
        let on_the_wire: i64 = self.connection.query_row(
            "SELECT COUNT(*) FROM delivery_notifications
              WHERE state = 'in_flight' AND privacy_generation < ?1",
            params![before],
            |row| row.get(0),
        )?;
        Ok(as_u64(on_the_wire))
    }

    /// Returns everything that has already left this host.
    ///
    /// Section 24: already-sent notifications and already-delivered external messages are not
    /// retroactively erased. They are shown as retained artifacts, with a separately authorised
    /// deletion action; `deletable` says whether this host holds a way to ask (which
    /// `the_gateway_may_hold` and `authorisation_sent_under` decide), not that asking will succeed
    /// and not that no other copy exists.
    ///
    /// A notification to a paired device is listed when the gateway took it or may have, whatever
    /// its state (a notification the gateway is retrying that this host only reads the decision
    /// of, or one a gateway answer settled after the content was dispatched, has no mailbox
    /// detail to be listed by), and otherwise only when its detail may be in the device's mailbox.
    /// An external message is listed when its destination took it, called it a duplicate or left
    /// it unknown.
    ///
    /// Each one carries the notification and destination it is a copy of. That is what a deletion
    /// action addresses: the action is authorised separately from the pass that produced the copy,
    /// so it arrives later and from elsewhere, and it has to be able to name exactly the artifact
    /// the person chose rather than re-derive it from the sentence they read. What kind of copy
    /// it is comes from the kind it was admitted for: a notification that went to a paired device
    /// is still a notification after its identifier is configured as a webhook.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the read fails.
    pub fn exported(&self) -> Result<Vec<ExportedDelivery>> {
        let mut statement = self.connection.prepare(
            "SELECT n.notification_id, n.destination_id, n.destination_kind, n.state,
                    COALESCE(MAX(a.settled_at_ms), n.admitted_at_ms), n.detail_left,
                    n.dispatched, o.next_action, n.destination_digest
               FROM delivery_notifications n
               LEFT JOIN delivery_attempts a ON a.notification_id = n.notification_id
               LEFT JOIN delivery_outbox o ON o.notification_id = n.notification_id
              WHERE n.state IN ('accepted', 'duplicate', 'duplicate_uncertain', 'outcome_unknown')
                 OR n.detail_left <> 0
                 OR (n.destination_kind = 'push' AND n.dispatched <> 0)
              GROUP BY n.notification_id
              ORDER BY n.admitted_at_ms",
        )?;
        let rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, Option<String>>(7)?,
                row.get::<_, String>(8)?,
            ))
        })?;
        let destinations = self.destinations()?;
        let mut exported = Vec::new();
        for row in rows {
            let (
                identifier,
                destination,
                kind,
                state,
                left_at,
                detail_left,
                dispatched,
                next,
                admitted_for,
            ) = row?;
            let state =
                DeliveryState::from_stored(&state).ok_or(DeliveryError::JournalUnreadable(
                    "a stored delivery state is not one this build writes",
                ))?;
            let kind =
                DestinationKind::from_stored(&kind).ok_or(DeliveryError::JournalUnreadable(
                    "a stored destination kind is not one this build writes",
                ))?;
            // The query reads every push notification this host dispatched. One the gateway
            // cannot hold is listed only for the detail it left in a mailbox.
            let gateway_may_hold = matches!(kind, DestinationKind::Push)
                && the_gateway_may_hold(state, dispatched != 0, next.as_deref());
            if matches!(kind, DestinationKind::Push) && !gateway_may_hold && detail_left == 0 {
                continue;
            }
            let state = state.as_str();
            exported.push(ExportedDelivery {
                notification_id: identifier.parse().map_err(|_| {
                    DeliveryError::JournalUnreadable(
                        "a stored notification identifier is not one this build writes",
                    )
                })?,
                destination_id: DestinationId::new(destination.clone())?,
                kind: match kind {
                    DestinationKind::Push => NOTIFICATION_COPY.to_owned(),
                    other => format!("{other} message"),
                },
                reference: if detail_left == 0 {
                    format!("{identifier} to {destination} ({state})")
                } else {
                    format!(
                        "{identifier} to {destination} ({state}), its detail possibly in the \
                         device's mailbox"
                    )
                },
                left_at_ms: TimestampMs::new(as_u64(left_at)),
                deletable: gateway_may_hold
                    && destinations
                        .iter()
                        .find(|record| record.id.as_str() == destination)
                        .and_then(|record| authorisation_sent_under(record, &admitted_for))
                        .is_some(),
            });
        }
        Ok(exported)
    }

    /// Lifts the fence when privacy mode is turned off, at the generation after it.
    ///
    /// The alerts privacy mode let through are of the generation the fence stood at and are done
    /// with: the ones nothing has sent are taken back in the same transaction, so none is sent
    /// once privacy mode is off, and the time is recorded. The time is how a decision made while
    /// privacy mode was on is told from one made after it
    /// ([`DeliveryJournal::lifted_at_ms`]). A journal already at that generation and not fenced is
    /// left as it is, so lifting again at every start moves nothing.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the write fails.
    pub fn lift_fence(&mut self, generation: u64) -> Result<()> {
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        // Read once the write lock is held, after any wait for it: a decision made while this
        // waited is a decision made before the lift, and is dated at or before the time recorded.
        let now_ms = wall_ms();
        let (held, fenced): (i64, i64) = transaction.query_row(
            "SELECT generation, fenced FROM delivery_privacy WHERE id = 0",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        if fenced == 0 && as_u64(held) == generation {
            return Ok(());
        }
        if fenced != 0 {
            cancel_waiting_in(&transaction, held.saturating_add(1), now_ms)?;
            transaction.execute(
                "UPDATE delivery_events SET produced = 1, decision = ?1
                  WHERE produced = 0 AND privacy_generation <= ?2",
                params![DECISION_CANCELLED, held],
            )?;
        }
        transaction.execute(
            "UPDATE delivery_privacy SET generation = ?1, fenced = 0, lifted_at_ms = ?2
              WHERE id = 0",
            params![as_i64(generation), as_i64(now_ms)],
        )?;
        transaction.commit()?;
        Ok(())
    }

    /// Returns where this journal stands on privacy mode, in one read.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the read fails.
    pub fn standing(&self) -> Result<PrivacyStanding> {
        let (generation, fenced): (i64, i64) = self.connection.query_row(
            "SELECT generation, fenced FROM delivery_privacy WHERE id = 0",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        Ok(PrivacyStanding {
            generation: as_u64(generation),
            fenced: fenced != 0,
        })
    }

    /// Returns when privacy mode was last turned off, in UTC milliseconds, or nought for a journal
    /// that never was.
    ///
    /// A decision whose time is at or before it may have been made while privacy mode was on, and
    /// privacy mode does not let what it decided be sent once it is off.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the read fails.
    pub fn lifted_at_ms(&self) -> Result<u64> {
        let lifted: i64 = self.connection.query_row(
            "SELECT lifted_at_ms FROM delivery_privacy WHERE id = 0",
            [],
            |row| row.get(0),
        )?;
        Ok(as_u64(lifted))
    }

    /// Decides every event taken under a generation before the one in force and not yet produced
    /// from, and returns how many.
    ///
    /// Such an event holds a notice captured before a privacy boundary, and producing from it now
    /// would give old content the generation that came after. Privacy mode decides these when it
    /// fences; this is for one that step has not reached yet, so that one of them never stands
    /// between a recovery pass and the events after it.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the write fails.
    pub fn cancel_stale_events(&mut self) -> Result<u64> {
        let changed = self.connection.execute(
            "UPDATE delivery_events SET produced = 1, decision = ?1
              WHERE produced = 0
                AND privacy_generation < (SELECT generation FROM delivery_privacy WHERE id = 0)",
            params![DECISION_CANCELLED],
        )?;
        Ok(changed as u64)
    }

    // ----- referenced encrypted objects --------------------------------------------------

    /// Keeps one encrypted object the excess details of a preview moved into.
    ///
    /// Section 16: larger details remain on the host or in an encrypted mailbox object. This is
    /// the host half; the mailbox half belongs to the mailbox service.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the write fails.
    pub fn keep_object(
        &mut self,
        envelope_id: kr_protocol::ids::EnvelopeId,
        destination_id: &DestinationId,
        sealed: &[u8],
        expires_at_ms: TimestampMs,
    ) -> Result<()> {
        self.connection.execute(
            "INSERT INTO delivery_objects (envelope_id, destination_id, sealed, expires_at_ms)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (envelope_id) DO UPDATE SET
                 sealed = excluded.sealed, expires_at_ms = excluded.expires_at_ms",
            params![
                envelope_id.to_string(),
                destination_id.as_str(),
                sealed,
                as_i64(expires_at_ms.get())
            ],
        )?;
        Ok(())
    }

    /// Records that the detail of a claimed notification may have left this host, in an object
    /// placed in its device's mailbox.
    ///
    /// It is a copy that left whether or not the push that refers to it ever does, so it is
    /// recorded as its own fact: the push keeps whatever state and retries it has, and
    /// [`Self::exported`] lists the notification among the copies that left.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the write fails.
    pub fn note_detail_left(&mut self, notification_id: NotificationId) -> Result<()> {
        self.connection.execute(
            "UPDATE delivery_notifications SET detail_left = 1 WHERE notification_id = ?1",
            params![notification_id.to_string()],
        )?;
        Ok(())
    }

    /// Forgets one kept object, because it has been placed where its device reads it or because
    /// the mailbox will not take it.
    ///
    /// An object is kept for as long as it is owed to a mailbox: a row here is an object still to
    /// be placed. A settlement of the notification that refers to it forgets it too. Forgetting
    /// one that is not kept is not an error.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the write fails.
    pub fn forget_object(&mut self, envelope_id: kr_protocol::ids::EnvelopeId) -> Result<()> {
        self.connection.execute(
            "DELETE FROM delivery_objects WHERE envelope_id = ?1",
            params![envelope_id.to_string()],
        )?;
        Ok(())
    }

    /// Returns one kept object's sealed bytes.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the read fails.
    pub fn object(&self, envelope_id: kr_protocol::ids::EnvelopeId) -> Result<Option<Vec<u8>>> {
        Ok(self
            .connection
            .query_row(
                "SELECT sealed FROM delivery_objects WHERE envelope_id = ?1",
                params![envelope_id.to_string()],
                |row| row.get::<_, Vec<u8>>(0),
            )
            .optional()?)
    }

    // ----- the host's own account --------------------------------------------------------

    /// Reads one destination's spent allowance back.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the read fails.
    pub fn budget(&self, destination_id: &DestinationId) -> Result<Option<StoredBudget>> {
        Ok(self
            .connection
            .query_row(
                "SELECT burst_scaled, sustained_scaled, refilled_at_ms, collapse_into,
                        collapse_opened_at_ms, collapse_count
                   FROM delivery_budget WHERE policy_key = (SELECT COALESCE(installation_id, destination_id)
                          FROM delivery_destinations WHERE destination_id = ?1)",
                params![destination_id.as_str()],
                |row| {
                    Ok(StoredBudget {
                        burst_scaled: row.get::<_, i64>(0)?,
                        sustained_scaled: row.get::<_, i64>(1)?,
                        refilled_at_ms: as_u64(row.get::<_, i64>(2)?),
                        collapse_into: row.get::<_, Option<String>>(3)?,
                        collapse_opened_at_ms: row.get::<_, Option<i64>>(4)?.map(as_u64),
                        collapse_count: as_u64(row.get::<_, i64>(5)?),
                    })
                },
            )
            .optional()?)
    }

    /// Releases the collapse window opened by `notification_id` for `destination_id`, when that
    /// notification never went out.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the write fails.
    pub fn release_collapse_window(
        &mut self,
        destination_id: &DestinationId,
        notification_id: &NotificationId,
    ) -> Result<()> {
        self.connection.execute(
            "UPDATE delivery_budget
             SET collapse_into = NULL, collapse_opened_at_ms = NULL, collapse_count = 0
             WHERE policy_key = (SELECT COALESCE(installation_id, destination_id)
                     FROM delivery_destinations WHERE destination_id = ?1)
               AND collapse_into = ?2",
            params![destination_id.as_str(), notification_id.to_string()],
        )?;
        Ok(())
    }

    /// Writes one destination's spent allowance down.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the write fails.
    pub fn record_budget(
        &mut self,
        destination_id: &DestinationId,
        budget: &StoredBudget,
    ) -> Result<()> {
        self.connection.execute(
            BUDGET_UPSERT,
            rusqlite::params_from_iter(budget_params(destination_id, budget).iter()),
        )?;
        Ok(())
    }

    /// Returns the secret the collapse identifier is derived under, creating it once.
    ///
    /// It never leaves this store. A collapse identifier travels to a provider in the clear, so it
    /// is a keyed digest of what the host groups by rather than the thing itself: a provider that
    /// sees two equal values learns that they group, and nothing about what they group. A new
    /// secret is 256 bits from the cryptography crate's random source.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the read or the write fails, and
    /// [`DeliveryError::Crypto`] when the random source is unavailable.
    pub fn collapse_secret(&mut self) -> Result<[u8; 32]> {
        let stored: Option<Vec<u8>> = self
            .connection
            .query_row(
                "SELECT secret FROM delivery_secret WHERE id = 0",
                [],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(stored) = stored {
            return <[u8; 32]>::try_from(stored.as_slice()).map_err(|_| {
                DeliveryError::JournalUnreadable("the collapse secret is not 32 bytes")
            });
        }
        let mut secret = [0u8; 32];
        kr_crypto::random_bytes(&mut secret)?;
        self.connection.execute(
            "INSERT INTO delivery_secret (id, secret) VALUES (0, ?1)",
            params![secret.as_slice()],
        )?;
        Ok(secret)
    }

    /// Returns the deliveries this journal admitted and nothing has dispatched, oldest first.
    ///
    /// Section 24 resumes *only what is still authorised*, and this is the list a caller checks
    /// authorisation against. Nothing here has left the host, so a caller that finds an
    /// authorisation gone may take it back; a record that has left is not in this list and is
    /// reconciled instead.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the read fails.
    pub fn undispatched(&self) -> Result<Vec<DeliveryRecord>> {
        let mut statement = self.connection.prepare(&format!(
            "{NOTIFICATION_COLUMNS} WHERE dispatched = 0
               AND state IN ('admitted', 'retrying') ORDER BY admitted_at_ms"
        ))?;
        let rows = statement.query_map([], decode_delivery)?;
        let mut records = Vec::new();
        for row in rows {
            records.push(row??);
        }
        Ok(records)
    }

    /// Settles one record that nothing has dispatched, without it ever having been sent.
    ///
    /// It is refused for a record something has dispatched, whatever its state: a record that has
    /// left this host is reconciled rather than settled from here.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the write fails.
    pub fn settle_undispatched(
        &mut self,
        notification_id: NotificationId,
        state: DeliveryState,
        detail: &str,
        now_ms: u64,
    ) -> Result<bool> {
        let identifier = notification_id.to_string();
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let held: Option<(String, i64, i64)> = transaction
            .query_row(
                "SELECT state, attempts, dispatched FROM delivery_notifications
                  WHERE notification_id = ?1",
                params![identifier],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let Some((held_state, attempts, dispatched)) = held else {
            return Ok(false);
        };
        if dispatched != 0 || !matches!(held_state.as_str(), "admitted" | "retrying") {
            return Ok(false);
        }
        settle_in(
            &transaction,
            &identifier,
            as_u64(attempts),
            now_ms,
            state,
            detail,
        )?;
        transaction.commit()?;
        Ok(true)
    }

    /// Settles every queued delivery whose expiry has passed, and returns how many it settled.
    ///
    /// Section 16 stops at expiry, and [`DeliveryJournal::due`] keeps that rule by leaving an
    /// expired row out of every selection. A row nothing selects is a row nothing settles, so a
    /// host that was stopped over the expiry would otherwise hold the content, the outbox entry
    /// and the state of a notification that can never go anywhere. This is where that is
    /// finished: a pass calls it before it selects.
    ///
    /// What each row becomes depends on whether it ever left. One nothing dispatched is
    /// [`DeliveryState::Expired`]. One that reached the gateway is
    /// [`DeliveryState::OutcomeUnknown`]: an expiry this host observed says when this host stopped
    /// waiting, not what became of a notification somebody else is holding. Either way the
    /// request bytes go: what can still answer an unknown outcome is a question about its
    /// identifier.
    ///
    /// A row an attempt is on the wire for is left alone: the pass that claimed it owns it.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the write fails.
    pub fn expire_overdue(&mut self, now_ms: u64) -> Result<usize> {
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let overdue: Vec<(String, i64, i64, String)> = {
            let mut statement = transaction.prepare(
                "SELECT n.notification_id, n.attempts, n.dispatched, n.destination_kind
                   FROM delivery_outbox o JOIN delivery_notifications n
                     ON n.notification_id = o.notification_id
                  WHERE n.expires_at_ms <= ?1
                    AND n.state IN ('admitted', 'retrying')
                  ORDER BY n.admitted_at_ms",
            )?;
            let rows = statement.query_map(params![as_i64(now_ms)], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })?;
            let mut overdue = Vec::new();
            for row in rows {
                overdue.push(row?);
            }
            overdue
        };
        let settled = overdue.len();
        for (identifier, attempts, dispatched, kind) in overdue {
            let kind =
                DestinationKind::from_stored(&kind).ok_or(DeliveryError::JournalUnreadable(
                    "a stored destination kind is not one this build writes",
                ))?;
            let (settled, detail) = if dispatched == 0 {
                (
                    DeliveryState::Expired,
                    "the notification expired before it was dispatched",
                )
            } else {
                (
                    unresolved_for(kind),
                    "the notification expired after it had already been dispatched, so what \
                     became of it is not this host's to say",
                )
            };
            settle_in(
                &transaction,
                &identifier,
                as_u64(attempts),
                now_ms,
                settled,
                detail,
            )?;
        }
        transaction.commit()?;
        Ok(settled)
    }

    /// Settles one record whose outcome nobody knew, from the receipt that answered it.
    ///
    /// It applies only to a record already settled as an unknown outcome: this is the resolution
    /// of a question, not a state transition a sender makes. The request goes with the answer,
    /// because nothing needs to ask again.
    ///
    /// What the destination reported and what this host decided are kept apart here exactly as
    /// they are in [`DeliveryJournal::record_attempt`]. A record in this state has already left,
    /// so this host running out of attempts, its own deadline passing, or a credential it no
    /// longer holds say when it stopped asking rather than what became of the notification, and
    /// the uncertainty stays whether or not a privacy boundary was crossed.
    ///
    /// Returns the state the record now holds, or `None` when there was no record to answer.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the write fails.
    pub fn settle_receipt(
        &mut self,
        notification_id: NotificationId,
        decision: &crate::push::Decision,
        now_ms: u64,
    ) -> Result<Option<DeliveryState>> {
        let crate::push::Decision {
            state,
            next,
            next_attempt_at_ms,
            detail,
            suppression,
            reported_by_destination,
            ..
        } = decision;
        let (state, next, next_attempt_at_ms) = (*state, *next, *next_attempt_at_ms);
        let reported_by_destination = *reported_by_destination;
        let detail = detail.as_str();
        let identifier = notification_id.to_string();
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let held: Option<(String, i64, i64, String)> = transaction
            .query_row(
                "SELECT state, attempts, privacy_generation, destination_kind
                   FROM delivery_notifications
                  WHERE notification_id = ?1",
                params![identifier],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;
        let Some((held_state, attempts, record_generation, kind)) = held else {
            return Ok(None);
        };
        if held_state != DeliveryState::OutcomeUnknown.as_str() {
            return Ok(None);
        }
        let kind = DestinationKind::from_stored(&kind).ok_or(DeliveryError::JournalUnreadable(
            "a stored destination kind is not one this build writes",
        ))?;
        // The answer can arrive after privacy mode has drawn its boundary, and then it is recorded
        // without putting the notification back to work: an outbox row written here would be work
        // queued under a generation that has ended, and the record would stop counting as
        // outstanding while the gateway was still holding it.
        let generation: i64 = transaction.query_row(
            "SELECT generation FROM delivery_privacy WHERE id = 0",
            [],
            |row| row.get(0),
        )?;
        let walked_past = as_u64(record_generation) != as_u64(generation);
        let (state, next, next_attempt_at_ms, detail) = if walked_past && !state.is_settled() {
            (
                DeliveryState::OutcomeUnknown,
                crate::push::NextAction::None,
                None,
                detail,
            )
        } else if !reported_by_destination
            && matches!(
                state,
                DeliveryState::Abandoned | DeliveryState::Expired | DeliveryState::Revoked
            )
        {
            // The gateway answered, and the answer was not that it had finished with the
            // notification: this host's own limit ended the question. Settling on that would
            // clear the request and drop the record out of outstanding work while the gateway
            // was still holding it.
            (
                unresolved_for(kind),
                crate::push::NextAction::None,
                None,
                detail,
            )
        } else {
            (state, next, next_attempt_at_ms, detail)
        };
        if state.is_settled() {
            transaction.execute(
                "INSERT INTO delivery_attempts
                     (notification_id, attempt, started_at_ms, settled_at_ms, outcome, detail)
                 VALUES (?1, ?2, ?3, ?3, ?4, ?5)
                 ON CONFLICT (notification_id, attempt) DO UPDATE SET
                     settled_at_ms = excluded.settled_at_ms,
                     outcome = excluded.outcome,
                     detail = excluded.detail",
                params![
                    identifier,
                    as_i64(as_u64(attempts).max(1)),
                    as_i64(now_ms),
                    state.as_str(),
                    detail
                ],
            )?;
            transaction.execute(
                "UPDATE delivery_notifications SET state = ?2, detail = ?3, content = NULL
                  WHERE notification_id = ?1",
                params![identifier, state.as_str(), detail],
            )?;
            transaction.execute(
                "DELETE FROM delivery_outbox WHERE notification_id = ?1",
                params![identifier],
            )?;
            if !state.may_still_arrive() {
                transaction.execute(
                    "UPDATE delivery_budget
                     SET collapse_into = NULL, collapse_opened_at_ms = NULL, collapse_count = 0
                     WHERE collapse_into = ?1",
                    params![identifier],
                )?;
            }
        } else {
            transaction.execute(
                "INSERT INTO delivery_attempts
                     (notification_id, attempt, started_at_ms, settled_at_ms, outcome, detail)
                 VALUES (?1, ?2, ?3, NULL, ?4, ?5)
                 ON CONFLICT (notification_id, attempt) DO UPDATE SET
                     settled_at_ms = excluded.settled_at_ms,
                     outcome = excluded.outcome,
                     detail = excluded.detail",
                params![
                    identifier,
                    as_i64(as_u64(attempts).max(1)),
                    as_i64(now_ms),
                    state.as_str(),
                    detail
                ],
            )?;
            transaction.execute(
                "UPDATE delivery_notifications SET state = ?2, detail = ?3
                  WHERE notification_id = ?1",
                params![identifier, state.as_str(), detail],
            )?;
            if let Some(due) = next_attempt_at_ms {
                transaction.execute(
                    "INSERT INTO delivery_outbox (notification_id, due_at_ms, attempt, next_action)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT (notification_id) DO UPDATE SET
                         due_at_ms = excluded.due_at_ms,
                         attempt = excluded.attempt,
                         next_action = excluded.next_action",
                    params![
                        identifier,
                        as_i64(due.get()),
                        as_i64(as_u64(attempts).max(1)),
                        next.as_str(),
                    ],
                )?;
            }
        }
        // What a receipt reports about suppression is what the destination said, and section 16
        // asks this host to report suppression locally whether it learned of it from the answer to
        // a send or from the answer to a receipt.
        let (reason, into, count, next_ms) = suppression_columns(suppression.as_ref());
        if reason.is_some() {
            transaction.execute(
                "UPDATE delivery_notifications
                    SET suppression_reason = ?2, suppression_into = ?3,
                        suppression_count = ?4, suppression_next_ms = ?5
                  WHERE notification_id = ?1",
                params![identifier, reason, into, count, next_ms],
            )?;
        }
        transaction.commit()?;
        Ok(Some(state))
    }

    /// Returns the deliveries whose outcome nobody knows, oldest first.
    ///
    /// Two kinds, and both belong here. An attempt that was on the wire when this host stopped is
    /// still marked in flight and nothing will move it on its own. A row already settled as an
    /// unknown outcome is the same question asked earlier, and section 23 leaves it alone until
    /// something asks what became of it. A reconciliation pass asks; the automatic loop
    /// never does.
    ///
    /// Section 24 resumes *only what is still authorised*, so the caller checks each one's
    /// destination and authorisation before it resumes anything; this read is the list, not the
    /// decision.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the read fails.
    pub fn unreconciled(&self) -> Result<Vec<DeliveryRecord>> {
        let mut statement = self.connection.prepare(&format!(
            "{NOTIFICATION_COLUMNS} WHERE state IN ('in_flight', 'outcome_unknown')
              ORDER BY admitted_at_ms"
        ))?;
        let rows = statement.query_map([], decode_delivery)?;
        let mut records = Vec::new();
        for row in rows {
            records.push(row??);
        }
        Ok(records)
    }

    /// Returns the unknown outcomes whose next question is due at `now_ms`, the longest-waiting
    /// first, at most `limit` of them.
    ///
    /// The order is the question schedule rather than the age of the record: a record asked about
    /// and not answered is pushed back by [`DeliveryJournal::note_question`], so a backlog of old
    /// records the gateway holds nothing for cannot take every turn from a newer one it does. No
    /// record is dropped from the schedule for its age: how long the gateway keeps an answer runs
    /// from its own decision and the notification's expiry, which this host does not know, so an
    /// old record is asked less often rather than never.
    ///
    /// Each record waits from the moment its question fell due: a record never asked from its
    /// admission, and one asked before from the time its next question was scheduled for. So a
    /// first question and a repeat one take their turns on one timeline, and a steady stream of
    /// new unknown outcomes never keeps an older repeat question waiting.
    ///
    /// The admission time orders a first question and never withholds one. Only a repeat question
    /// has a schedule to wait for; a record never asked is due at once, even when the clock has
    /// been set back past its admission, so a correction of the host's clock cannot take a first
    /// question out of what a sweep may ask. Whether a sweep reaches it still depends on this order
    /// and on the sweep's allowance.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the read fails.
    pub fn unknown_due(&self, now_ms: u64, limit: usize) -> Result<Vec<DeliveryRecord>> {
        let mut statement = self.connection.prepare(&format!(
            "{NOTIFICATION_COLUMNS} WHERE state = 'outcome_unknown'
               AND COALESCE(question_due_at_ms, 0) <= ?1
             ORDER BY COALESCE(question_due_at_ms, admitted_at_ms), admitted_at_ms
             LIMIT ?2"
        ))?;
        let rows = statement.query_map(params![as_i64(now_ms), limit as i64], decode_delivery)?;
        let mut records = Vec::new();
        for row in rows {
            records.push(row??);
        }
        Ok(records)
    }

    /// Records that one unknown outcome was considered at `now_ms` and not resolved, and pushes
    /// its next question back.
    ///
    /// The wait doubles with every question, from [`crate::push::QUESTION_BACKOFF_MS`] up to
    /// [`crate::push::MAX_QUESTION_BACKOFF_MS`]. A record that is no longer an unknown outcome is
    /// left alone.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the write fails.
    pub fn note_question(&mut self, notification_id: NotificationId, now_ms: u64) -> Result<()> {
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let asked: Option<i64> = transaction
            .query_row(
                "SELECT questions FROM delivery_notifications
                  WHERE notification_id = ?1 AND state = 'outcome_unknown'",
                params![notification_id.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(asked) = asked {
            let asked = as_u64(asked).saturating_add(1);
            let wait = crate::push::question_backoff_ms(asked);
            transaction.execute(
                "UPDATE delivery_notifications
                    SET questions = ?2, question_due_at_ms = ?3
                  WHERE notification_id = ?1",
                params![
                    notification_id.to_string(),
                    as_i64(asked),
                    as_i64(now_ms.saturating_add(wait))
                ],
            )?;
        }
        transaction.commit()?;
        Ok(())
    }
}

/// One revocation this host owes a gateway.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwedRevocation {
    /// The authorisation to revoke.
    pub sender_record_id: PushSenderRecordId,
    /// The gateway that issued it.
    pub gateway_origin: String,
    /// When the debt was written, in UTC milliseconds.
    pub queued_at_ms: u64,
    /// How many times it has been tried.
    pub attempts: u32,
}

/// What removing one destination did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DestinationRemoval {
    /// Whether a destination was configured under the identifier.
    pub found: bool,
    /// How many queued notifications nothing had dispatched, taken back unsent.
    pub revoked: u64,
    /// How many queued notifications an earlier attempt had dispatched, now outcomes nobody can
    /// settle.
    pub unresolved: u64,
    /// How many attempts were on the wire, each left to report its answer and fenced from another.
    pub fenced: u64,
    /// Whether the record stays, out of service, as the name of what was already sent to it.
    pub kept_as_history: bool,
}

/// One destination's spent allowance, as the journal holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredBudget {
    /// The burst allowance spent, scaled.
    pub burst_scaled: i64,
    /// The sustained allowance spent, scaled.
    pub sustained_scaled: i64,
    /// When the bucket was last refilled, in UTC milliseconds.
    pub refilled_at_ms: u64,
    /// The attention update excess notifications are collapsing into.
    pub collapse_into: Option<String>,
    /// When that update's window opened, in UTC milliseconds.
    pub collapse_opened_at_ms: Option<u64>,
    /// How many notifications have collapsed into it.
    pub collapse_count: u64,
}

const DESTINATION_COLUMNS: &str = "SELECT destination_id, kind, enabled, configured_at_ms, \
     rule_name, grant_id, installation_id, sender_record_id, preview_key, preview_revision, \
     previous_preview_key, previous_preview_revision, previous_preview_until_ms, \
     previews_enabled, mailbox_key, endpoint, idempotency_field, credential_stamp \
     FROM delivery_destinations";

const NOTIFICATION_COLUMNS: &str = "SELECT notification_id, event_key, destination_id, state, \
     privacy_generation, content, payload_bytes, expires_at_ms, admitted_at_ms, attempts, \
     suppression_reason, suppression_into, suppression_count, suppression_next_ms, detail, \
     destination_digest, authority_digest, dispatched, signal FROM delivery_notifications";

type DestinationRow = (
    String,
    String,
    i64,
    i64,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<Vec<u8>>,
    Option<i64>,
    Option<Vec<u8>>,
    Option<i64>,
    Option<i64>,
    i64,
    Option<Vec<u8>>,
    Option<String>,
    Option<String>,
    Option<String>,
);

fn decode_destination(row: &rusqlite::Row<'_>) -> rusqlite::Result<Result<DestinationRecord>> {
    let columns: DestinationRow = (
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
        row.get(6)?,
        row.get(7)?,
        row.get(8)?,
        row.get(9)?,
        row.get(10)?,
        row.get(11)?,
        row.get(12)?,
        row.get(13)?,
        row.get(14)?,
        row.get(15)?,
        row.get(16)?,
        row.get(17)?,
    );
    Ok(build_destination(columns))
}

fn build_destination(columns: DestinationRow) -> Result<DestinationRecord> {
    let (
        id,
        kind,
        enabled,
        configured,
        rule_name,
        grant,
        installation,
        sender_record,
        preview_key,
        preview_revision,
        previous_key,
        previous_revision,
        previous_until,
        previews_enabled,
        mailbox_key,
        endpoint,
        idempotency_field,
        credential_stamp,
    ) = columns;
    let kind = DestinationKind::from_stored(&kind).ok_or(DeliveryError::JournalUnreadable(
        "a stored destination kind is not one this build writes",
    ))?;
    let unreadable = |what: &'static str| DeliveryError::JournalUnreadable(what);
    let destination = if kind == DestinationKind::Push {
        let installation: InstallationId = installation
            .ok_or(unreadable("a push destination with no installation"))?
            .parse()
            .map_err(|_| unreadable("a stored installation identifier is not one"))?;
        let sender_record: PushSenderRecordId = sender_record
            .ok_or(unreadable("a push destination with no sender record"))?
            .parse()
            .map_err(|_| unreadable("a stored sender record identifier is not one"))?;
        let current = preview_key_from(preview_key.as_deref())?
            .ok_or(unreadable("a push destination with no preview key"))?;
        let previous = match (
            preview_key_from(previous_key.as_deref())?,
            previous_revision,
            previous_until,
        ) {
            (Some(key), Some(revision), Some(until)) => Some(RetiredPreviewKey {
                key,
                revision: as_u64(revision),
                retired_until_ms: TimestampMs::new(as_u64(until)),
            }),
            _ => None,
        };
        Destination::Push(Box::new(PushDestination {
            installation_id: installation,
            sender_record_id: sender_record,
            preview_keys: PreviewKeys {
                current,
                revision: as_u64(
                    preview_revision.ok_or(unreadable("a preview key with no revision"))?,
                ),
                previous,
            },
            previews_enabled: previews_enabled != 0,
            mailbox_key: mailbox_key
                .map(|bytes| {
                    <[u8; 32]>::try_from(bytes.as_slice())
                        .map(kr_protocol::scalars::StoredEnvelopeKey::from_bytes)
                        .map_err(|_| unreadable("a stored mailbox key is not 32 bytes"))
                })
                .transpose()?,
        }))
    } else {
        Destination::External(ExternalDestination {
            kind,
            endpoint: endpoint.ok_or(unreadable("an external destination with no endpoint"))?,
            idempotency: idempotency_field.map_or(Idempotency::Unsupported, |field| {
                Idempotency::Supported { field }
            }),
            credential: credential_stamp.map(CredentialStamp::new).transpose()?,
        })
    };
    let rule = rule_name.map(|name| {
        let grant_id = grant.as_deref().and_then(|id| id.parse::<GrantId>().ok());
        DeliveryRule { name, grant_id }
    });
    Ok(DestinationRecord {
        id: DestinationId::new(id)?,
        destination,
        rule,
        enabled: enabled != 0,
        configured_at_ms: TimestampMs::new(as_u64(configured)),
    })
}

fn preview_key_from(bytes: Option<&[u8]>) -> Result<Option<NotificationPreviewKey>> {
    bytes
        .map(|bytes| {
            <[u8; 32]>::try_from(bytes)
                .map(NotificationPreviewKey::from_bytes)
                .map_err(|_| {
                    DeliveryError::JournalUnreadable("a stored preview key is not 32 bytes")
                })
        })
        .transpose()
}

fn decode_delivery(row: &rusqlite::Row<'_>) -> rusqlite::Result<Result<DeliveryRecord>> {
    let identifier: String = row.get(0)?;
    let event: String = row.get(1)?;
    let destination: String = row.get(2)?;
    let state: String = row.get(3)?;
    let generation: i64 = row.get(4)?;
    let content: Option<Vec<u8>> = row.get(5)?;
    let payload_bytes: i64 = row.get(6)?;
    let expires: i64 = row.get(7)?;
    let admitted: i64 = row.get(8)?;
    let attempts: i64 = row.get(9)?;
    let reason: Option<String> = row.get(10)?;
    let into: Option<String> = row.get(11)?;
    let count: Option<i64> = row.get(12)?;
    let next: Option<i64> = row.get(13)?;
    let detail: Option<String> = row.get(14)?;
    let destination_digest: String = row.get(15)?;
    let authority_digest: String = row.get(16)?;
    let dispatched: i64 = row.get(17)?;
    let signal: Option<Vec<u8>> = row.get(18)?;
    Ok((|| {
        let source = event
            .split_once(':')
            .and_then(|(source, _)| EventSource::from_stored(source))
            .ok_or(DeliveryError::JournalUnreadable(
                "a stored event key is not one this build writes",
            ))?;
        let identity = event
            .split_once(':')
            .map(|(_, identity)| identity.to_owned())
            .unwrap_or_default();
        let suppression = match (reason, into, count, next) {
            (Some(reason), Some(into), Some(count), Some(next)) => Some(PushSuppression {
                collapsed_into: into.parse().map_err(|_| {
                    DeliveryError::JournalUnreadable(
                        "a stored collapse target is not an identifier",
                    )
                })?,
                next_update_at_ms: TimestampMs::new(as_u64(next)),
                reason: match reason.as_str() {
                    "burst" => PushSuppressionReason::Burst,
                    "sustained" => PushSuppressionReason::Sustained,
                    _ => {
                        return Err(DeliveryError::JournalUnreadable(
                            "a stored suppression reason is not one this build writes",
                        ));
                    }
                },
                suppressed_count: kr_protocol::scalars::U64::new(as_u64(count)),
            }),
            _ => None,
        };
        Ok(DeliveryRecord {
            notification_id: parse_notification(&identifier)?,
            event: EventKey { source, identity },
            destination_id: DestinationId::new(destination)?,
            state: DeliveryState::from_stored(&state).ok_or(DeliveryError::JournalUnreadable(
                "a stored delivery state is not one this build writes",
            ))?,
            privacy_generation: as_u64(generation),
            destination_digest,
            authority_digest,
            content,
            payload_bytes: as_u64(payload_bytes),
            expires_at_ms: TimestampMs::new(as_u64(expires)),
            admitted_at_ms: TimestampMs::new(as_u64(admitted)),
            attempts: as_u64(attempts),
            suppression,
            detail,
            dispatched: dispatched != 0,
            signal,
        })
    })())
}

/// The generation below which privacy mode's cleanup acts.
///
/// While the outbox is fenced it is the fence's generation: what is of it is an alert privacy mode
/// let through, and everything before it is content the fence found. While it is not, nothing is
/// let through and every generation is before it.
fn generations_before_the_fence(connection: &Connection) -> Result<i64> {
    let (generation, fenced): (i64, i64) = connection.query_row(
        "SELECT generation, fenced FROM delivery_privacy WHERE id = 0",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    Ok(if fenced != 0 { generation } else { i64::MAX })
}

/// Settles every record still waiting for an attempt under a generation before `before`, inside a
/// transaction the caller owns, and returns how many were taken back.
///
/// A record nothing has sent is cancelled; one that has already left is moved to the outcome
/// nobody knows, by the kind it was admitted for.
fn cancel_waiting_in(
    transaction: &rusqlite::Transaction<'_>,
    before: i64,
    now_ms: u64,
) -> Result<u64> {
    // Every record still waiting for an attempt, with the kind it was admitted for. What has left
    // and can still be asked about is left in a state a reconciliation resolves; what has left and
    // cannot is marked as the uncertainty it is; what never left is taken back. Each is settled the
    // way any other settlement is, so each loses its request, its outbox row and any collapse
    // window it can no longer fill.
    let waiting: Vec<(String, i64, i64, String)> = {
        let mut statement = transaction.prepare(
            "SELECT notification_id, attempts, dispatched, destination_kind
               FROM delivery_notifications
              WHERE state IN ('admitted', 'retrying') AND privacy_generation < ?1
              ORDER BY admitted_at_ms",
        )?;
        let rows = statement.query_map(params![before], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?;
        let mut waiting = Vec::new();
        for row in rows {
            waiting.push(row?);
        }
        waiting
    };
    let mut cancelled = 0_u64;
    for (identifier, attempts, dispatched, kind) in waiting {
        let kind = DestinationKind::from_stored(&kind).ok_or(DeliveryError::JournalUnreadable(
            "a stored destination kind is not one this build writes",
        ))?;
        if dispatched == 0 {
            settle_in(
                transaction,
                &identifier,
                as_u64(attempts),
                now_ms,
                DeliveryState::Cancelled,
                "privacy mode took this back before it was dispatched",
            )?;
            cancelled += 1;
        } else {
            settle_in(
                transaction,
                &identifier,
                as_u64(attempts),
                now_ms,
                unresolved_for(kind),
                "privacy mode stopped this after it had already left this host",
            )?;
        }
    }
    Ok(cancelled)
}

/// The host's own wall clock, in UTC milliseconds.
fn wall_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        })
}

/// Writes one admitted record and its outbox row inside a transaction the caller owns.
///
/// The fence and the generation are read **here**, inside that transaction, rather than by the
/// caller beforehand. A caller-side check has a window: privacy mode can fence between the check
/// and the insert, and what lands afterwards is content the cleanup has already walked past.
fn admit_in(transaction: &rusqlite::Transaction<'_>, record: &DeliveryRecord) -> Result<()> {
    let (generation, fenced): (i64, i64) = transaction.query_row(
        "SELECT generation, fenced FROM delivery_privacy WHERE id = 0",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if fenced != 0 {
        return Err(DeliveryError::Fenced);
    }
    if record.privacy_generation != as_u64(generation) {
        return Err(DeliveryError::LateResult {
            produced_under: record.privacy_generation,
            in_force: as_u64(generation),
        });
    }
    insert_notification(transaction, record)
}

/// Writes one alert privacy mode lets through inside a transaction the caller owns: only while the
/// journal is fenced at the generation the record names. [`check_alert`] has already decided that
/// the record is one.
fn admit_alert_in(transaction: &rusqlite::Transaction<'_>, record: &DeliveryRecord) -> Result<()> {
    let (generation, fenced): (i64, i64) = transaction.query_row(
        "SELECT generation, fenced FROM delivery_privacy WHERE id = 0",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if fenced == 0 || record.privacy_generation != as_u64(generation) {
        return Err(DeliveryError::LateResult {
            produced_under: record.privacy_generation,
            in_force: as_u64(generation),
        });
    }
    // An alert is a notification to a paired device. An external message has no alert form, and a
    // row for one is not made under the fence whatever it carries.
    let kind: Option<String> = transaction
        .query_row(
            "SELECT kind FROM delivery_destinations WHERE destination_id = ?1",
            params![record.destination_id.as_str()],
            |row| row.get(0),
        )
        .optional()?;
    if kind.as_deref() != Some(DestinationKind::Push.as_str()) {
        return Err(DeliveryError::NotAuthorised(
            "an alert is for a paired device".to_owned(),
        ));
    }
    insert_notification(transaction, record)
}

/// Decides whether one record is an alert privacy mode lets through at `generation`.
///
/// It is a notification to a paired device whose request carries no preview, or a record that
/// carries no request at all because this host collapsed or refused it. A request is read back
/// strictly, so one that holds anything a push request does not is not an alert, and a request
/// with a preview is not one whatever else it holds.
fn check_alert(record: &DeliveryRecord, generation: u64) -> Result<()> {
    let refused = |what: &str| DeliveryError::NotAuthorised(format!("an alert {what}"));
    if record.privacy_generation != generation {
        return Err(refused("is admitted under the generation in force"));
    }
    if !matches!(
        record.state,
        DeliveryState::Admitted | DeliveryState::Collapsed | DeliveryState::Refused
    ) {
        return Err(refused("is not admitted, collapsed or refused"));
    }
    let Some(content) = &record.content else {
        return Ok(());
    };
    let request: kr_protocol::push::PushDeliveryRequest = serde_json::from_slice(content)
        .map_err(|_| refused("is a push request this build reads"))?;
    if request.preview.as_ref().is_some() {
        return Err(refused("carries no preview"));
    }
    Ok(())
}

/// Writes one notification record and its outbox row, whatever the state of privacy mode; what
/// may be written when is decided by the callers.
fn insert_notification(
    transaction: &rusqlite::Transaction<'_>,
    record: &DeliveryRecord,
) -> Result<()> {
    let (reason, into, count, next) = suppression_columns(record.suppression.as_ref());
    let written = transaction.execute(
        "INSERT INTO delivery_notifications
             (notification_id, event_key, destination_id, state, privacy_generation,
              content, payload_bytes, expires_at_ms, admitted_at_ms, attempts,
              suppression_reason, suppression_into, suppression_count,
              suppression_next_ms, detail, destination_digest, authority_digest,
              destination_kind, signal)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 0, ?11, ?12, ?13, ?14, ?10, ?15, ?16,
                 (SELECT kind FROM delivery_destinations WHERE destination_id = ?3), ?17)",
        params![
            record.notification_id.to_string(),
            record.event.stored(),
            record.destination_id.as_str(),
            record.state.as_str(),
            as_i64(record.privacy_generation),
            record.content.as_deref(),
            as_i64(record.payload_bytes),
            as_i64(record.expires_at_ms.get()),
            as_i64(record.admitted_at_ms.get()),
            record.detail.as_deref(),
            reason,
            into,
            count,
            next,
            record.destination_digest.as_str(),
            record.authority_digest.as_str(),
            record.signal.as_deref(),
        ],
    );
    match written {
        Ok(_) => {}
        Err(error) if is_foreign_key_violation(&error) => {
            // Two references, and the message says which is missing rather than making the caller
            // guess: the event that was never taken, or the destination nobody wrote.
            return Err(if transaction_has_event(transaction, &record.event)? {
                DeliveryError::NoDestination(record.destination_id.to_string())
            } else {
                DeliveryError::NoUnderlyingEvent(record.event.stored())
            });
        }
        Err(error) => return Err(error.into()),
    }
    if !record.state.is_settled() {
        transaction.execute(
            "INSERT INTO delivery_outbox (notification_id, due_at_ms, attempt, next_action)
             VALUES (?1, ?2, 0, ?3)",
            params![
                record.notification_id.to_string(),
                as_i64(record.admitted_at_ms.get()),
                crate::push::NextAction::Send.as_str()
            ],
        )?;
    }
    Ok(())
}

/// What a delivery whose outcome this host cannot establish is recorded as.
///
/// A notification the gateway holds can be asked about by its identifier, so it is the outcome
/// nobody knows, outstanding until a question resolves it. An external message has no such
/// question: section 25 marks the duplicate-delivery uncertainty instead. Neither keeps its
/// request, because neither will be presented again.
///
/// `kind` is always the kind the delivery was admitted for, read from the delivery's own row.
const fn unresolved_for(kind: DestinationKind) -> DeliveryState {
    match kind {
        DestinationKind::Push => DeliveryState::OutcomeUnknown,
        _ => DeliveryState::DuplicateUncertain,
    }
}

/// Settles one record inside a transaction the caller owns, without it ever having been sent.
///
/// It is the answer to a claim the store itself can refuse, an expiry that has passed, a
/// destination that is no longer the one the record was admitted for, or privacy mode taking the
/// queue back. The record is finished, the outbox row goes and the bytes go with it, and the
/// attempt row says which attempt found it. A collapse window the record was holding open is
/// released only when the update it names can no longer arrive, the same rule every other
/// settlement follows.
fn settle_in(
    transaction: &rusqlite::Transaction<'_>,
    identifier: &str,
    attempts: u64,
    now_ms: u64,
    state: DeliveryState,
    detail: &str,
) -> Result<()> {
    let attempt = attempts.saturating_add(1);
    transaction.execute(
        "INSERT INTO delivery_attempts
             (notification_id, attempt, started_at_ms, settled_at_ms, outcome, detail)
         VALUES (?1, ?2, ?3, ?3, ?5, ?4)
         ON CONFLICT (notification_id, attempt) DO UPDATE SET
             settled_at_ms = excluded.settled_at_ms,
             outcome = excluded.outcome,
             detail = excluded.detail",
        params![
            identifier,
            as_i64(attempt),
            as_i64(now_ms),
            detail,
            state.as_str()
        ],
    )?;
    transaction.execute(
        // The request bytes go with every settlement. What resolves an unknown outcome is a
        // question about its identifier, not the request again, so nothing needs them.
        "UPDATE delivery_notifications
            SET state = ?4, attempts = MAX(attempts, ?2), detail = ?3, content = NULL
          WHERE notification_id = ?1",
        params![identifier, as_i64(attempt), detail, state.as_str()],
    )?;
    transaction.execute(
        "DELETE FROM delivery_outbox WHERE notification_id = ?1",
        params![identifier],
    )?;
    // No request is left to refer to the encrypted object a preview moved its detail into.
    forget_detail_in(transaction, identifier)?;
    if !state.may_still_arrive() {
        transaction.execute(
            "UPDATE delivery_budget
             SET collapse_into = NULL, collapse_opened_at_ms = NULL, collapse_count = 0
             WHERE collapse_into = ?1",
            params![identifier],
        )?;
    }
    Ok(())
}

/// Forgets the encrypted object one notification's preview refers to, inside a transaction the
/// caller owns.
///
/// The object's identifier is derived from the notification's with the journal's secret, so the
/// row is found without a column of its own for it. A row that is not there is not an error.
fn forget_detail_in(transaction: &rusqlite::Transaction<'_>, identifier: &str) -> Result<()> {
    let Ok(notification_id) = identifier.parse::<kr_protocol::ids::NotificationId>() else {
        return Ok(());
    };
    let secret: Option<Vec<u8>> = transaction
        .query_row(
            "SELECT secret FROM delivery_secret WHERE id = 0",
            [],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(secret) = secret.and_then(|bytes| <[u8; 32]>::try_from(bytes).ok()) {
        let object = crate::preview::detail_object_id(&secret, notification_id);
        transaction.execute(
            "DELETE FROM delivery_objects WHERE envelope_id = ?1",
            params![object.to_string()],
        )?;
    }
    Ok(())
}

/// Writes one destination's spent allowance inside a transaction the caller owns.
fn record_budget_in(
    transaction: &rusqlite::Transaction<'_>,
    destination_id: &DestinationId,
    budget: &StoredBudget,
) -> Result<()> {
    transaction.execute(
        BUDGET_UPSERT,
        rusqlite::params_from_iter(budget_params(destination_id, budget).iter()),
    )?;
    Ok(())
}

/// The statement one destination's allowance is written with.
const BUDGET_UPSERT: &str = "INSERT INTO delivery_budget \
     (policy_key, burst_scaled, sustained_scaled, refilled_at_ms, \
      collapse_into, collapse_opened_at_ms, collapse_count) \
     VALUES ((SELECT COALESCE(installation_id, destination_id) FROM delivery_destinations \
                WHERE destination_id = ?1), ?2, ?3, ?4, ?5, ?6, ?7) \
     ON CONFLICT (policy_key) DO UPDATE SET \
         burst_scaled = excluded.burst_scaled, \
         sustained_scaled = excluded.sustained_scaled, \
         refilled_at_ms = excluded.refilled_at_ms, \
         collapse_into = excluded.collapse_into, \
         collapse_opened_at_ms = excluded.collapse_opened_at_ms, \
         collapse_count = excluded.collapse_count";

/// The values that statement takes.
fn budget_params(
    destination_id: &DestinationId,
    budget: &StoredBudget,
) -> [Box<dyn rusqlite::ToSql>; 7] {
    [
        Box::new(destination_id.as_str().to_owned()),
        Box::new(budget.burst_scaled),
        Box::new(budget.sustained_scaled),
        Box::new(as_i64(budget.refilled_at_ms)),
        Box::new(budget.collapse_into.clone()),
        Box::new(budget.collapse_opened_at_ms.map(as_i64)),
        Box::new(as_i64(budget.collapse_count)),
    ]
}

/// The four columns one suppression record is stored across.
fn suppression_columns(
    suppression: Option<&PushSuppression>,
) -> (
    Option<&'static str>,
    Option<String>,
    Option<i64>,
    Option<i64>,
) {
    match suppression {
        Some(suppression) => (
            Some(match suppression.reason {
                PushSuppressionReason::Burst => "burst",
                PushSuppressionReason::Sustained => "sustained",
            }),
            Some(suppression.collapsed_into.to_string()),
            Some(as_i64(suppression.suppressed_count.get())),
            Some(as_i64(suppression.next_update_at_ms.get())),
        ),
        None => (None, None, None, None),
    }
}

fn transaction_has_event(transaction: &rusqlite::Transaction<'_>, key: &EventKey) -> Result<bool> {
    let found: Option<i64> = transaction
        .query_row(
            "SELECT 1 FROM delivery_events WHERE event_key = ?1",
            params![key.stored()],
            |row| row.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

/// Returns true when the failure is SQLite saying the table is not there.
fn is_missing_table(error: &rusqlite::Error) -> bool {
    matches!(
        error,
        rusqlite::Error::SqliteFailure(failure, _) if failure.code == rusqlite::ErrorCode::Unknown
    ) || matches!(error, rusqlite::Error::SqliteFailure(_, Some(detail)) if detail.contains("no such table"))
}

/// Returns true when this file already holds one of the journal's tables.
fn has_any_delivery_table(connection: &Connection) -> Result<bool> {
    let found: Option<i64> = connection
        .query_row(
            "SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name LIKE 'delivery_%' LIMIT 1",
            [],
            |row| row.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

fn is_foreign_key_violation(error: &rusqlite::Error) -> bool {
    matches!(
        error,
        rusqlite::Error::SqliteFailure(failure, _)
            if failure.code == rusqlite::ErrorCode::ConstraintViolation
                && failure.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_FOREIGNKEY
    )
}

fn parse_notification(value: &str) -> Result<NotificationId> {
    value.parse().map_err(|_| {
        DeliveryError::JournalUnreadable("a stored notification identifier is not one")
    })
}

/// Returns a bounded `i64` for a count this store holds as one.
fn as_i64(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

/// Returns a `u64` for a stored count, reading a negative as nought.
fn as_u64(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

/// A helper for callers that group records by destination.
#[must_use]
pub fn by_destination(records: &[DeliveryRecord]) -> BTreeMap<DestinationId, Vec<&DeliveryRecord>> {
    let mut grouped: BTreeMap<DestinationId, Vec<&DeliveryRecord>> = BTreeMap::new();
    for record in records {
        grouped
            .entry(record.destination_id.clone())
            .or_default()
            .push(record);
    }
    grouped
}

const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS delivery_consumers (
        consumer TEXT PRIMARY KEY,
        cursor INTEGER NOT NULL,
        applied INTEGER NOT NULL,
        registered_at_ms INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS delivery_events (
        event_key TEXT PRIMARY KEY,
        source TEXT NOT NULL,
        source_cursor INTEGER NOT NULL,
        session_id TEXT,
        recorded_at_ms INTEGER NOT NULL,
        taken_seq INTEGER NOT NULL,
        notice BLOB,
        produced INTEGER NOT NULL DEFAULT 0,
        privacy_generation INTEGER NOT NULL DEFAULT 0,
        decision TEXT
    );
    CREATE TABLE IF NOT EXISTS delivery_destinations (
        destination_id TEXT PRIMARY KEY,
        kind TEXT NOT NULL,
        enabled INTEGER NOT NULL,
        configured_at_ms INTEGER NOT NULL,
        rule_name TEXT,
        grant_id TEXT,
        installation_id TEXT,
        sender_record_id TEXT,
        preview_key BLOB,
        preview_revision INTEGER,
        previous_preview_key BLOB,
        previous_preview_revision INTEGER,
        previous_preview_until_ms INTEGER,
        previews_enabled INTEGER NOT NULL,
        mailbox_key BLOB,
        endpoint TEXT,
        idempotency_field TEXT,
        -- Which stored credential an external destination sends with: a random stamp written
        -- beside the credential in the host's secret store. Never the credential, and nothing
        -- derived from it.
        credential_stamp TEXT
    );
    CREATE UNIQUE INDEX IF NOT EXISTS delivery_destinations_installation_idx
        ON delivery_destinations(installation_id) WHERE installation_id IS NOT NULL;
    CREATE TABLE IF NOT EXISTS delivery_notifications (
        notification_id TEXT PRIMARY KEY,
        event_key TEXT NOT NULL REFERENCES delivery_events(event_key),
        destination_id TEXT NOT NULL REFERENCES delivery_destinations(destination_id),
        state TEXT NOT NULL,
        privacy_generation INTEGER NOT NULL,
        content BLOB,
        payload_bytes INTEGER NOT NULL,
        expires_at_ms INTEGER NOT NULL,
        admitted_at_ms INTEGER NOT NULL,
        attempts INTEGER NOT NULL,
        suppression_reason TEXT,
        suppression_into TEXT,
        suppression_count INTEGER,
        suppression_next_ms INTEGER,
        detail TEXT,
        destination_digest TEXT NOT NULL DEFAULT '',
        authority_digest TEXT NOT NULL DEFAULT '',
        dispatched INTEGER NOT NULL DEFAULT 0,
        -- The kind of destination this was admitted for, written once. A destination row can be
        -- configured again as another kind under the same identifier, and what a settlement means
        -- depends on what this delivery was: a paired device's gateway can be asked and a
        -- webhook cannot. Every query that classifies a delivery reads this column and never the
        -- destination row's kind.
        destination_kind TEXT NOT NULL,
        -- How many times this host has asked what became of it, and when it is next due to be
        -- asked. Both are about an outcome nobody knows; a question the gateway could not answer
        -- pushes the next one back, so one old record cannot hold every later one's turn.
        questions INTEGER NOT NULL DEFAULT 0,
        question_due_at_ms INTEGER,
        -- Whether the encrypted object its preview refers to may have been placed in the device's
        -- mailbox. It is a copy that left this host whether or not the push ever did, so it is a
        -- fact of its own and not a reading of `dispatched`, which is about the push.
        detail_left INTEGER NOT NULL DEFAULT 0,
        -- What an agent's signal caused this delivery to be about, or null for any other delivery:
        -- the item, the session, when the item was first seen and the class. Nothing of any
        -- content. The dispatch reads it where the push is to leave.
        signal BLOB,
        UNIQUE (event_key, destination_id),
        -- A request exists only on a record that may still present it: admitted, on the wire, or
        -- waiting to be presented again. Every settlement takes it, whatever the settlement is,
        -- and a write that would leave one behind fails rather than keeping plaintext nobody
        -- will send.
        CHECK (content IS NULL OR state IN ('admitted', 'in_flight', 'retrying'))
    );
    CREATE TABLE IF NOT EXISTS delivery_attempts (
        notification_id TEXT NOT NULL
            REFERENCES delivery_notifications(notification_id) ON DELETE CASCADE,
        attempt INTEGER NOT NULL,
        started_at_ms INTEGER NOT NULL,
        settled_at_ms INTEGER,
        outcome TEXT,
        detail TEXT,
        PRIMARY KEY (notification_id, attempt)
    );
    CREATE TABLE IF NOT EXISTS delivery_outbox (
        notification_id TEXT PRIMARY KEY
            REFERENCES delivery_notifications(notification_id) ON DELETE CASCADE,
        due_at_ms INTEGER NOT NULL,
        attempt INTEGER NOT NULL,
        next_action TEXT NOT NULL DEFAULT 'send'
    );
    CREATE TABLE IF NOT EXISTS delivery_objects (
        envelope_id TEXT PRIMARY KEY,
        destination_id TEXT NOT NULL REFERENCES delivery_destinations(destination_id),
        sealed BLOB NOT NULL,
        expires_at_ms INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS delivery_budget (
        -- The subject of the rate policy rather than the row that names it. Section 16 counts a
        -- destination installation, so a paired device's allowance is keyed by its installation
        -- and follows it through any reconfiguration; an external destination has no installation
        -- and is its own subject. No foreign key, because the allowance outlives the row: a
        -- destination configured again under another identifier must not start its hour afresh.
        policy_key TEXT PRIMARY KEY,
        burst_scaled INTEGER NOT NULL,
        sustained_scaled INTEGER NOT NULL,
        refilled_at_ms INTEGER NOT NULL,
        collapse_into TEXT,
        collapse_opened_at_ms INTEGER,
        collapse_count INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS delivery_secret (
        id INTEGER PRIMARY KEY CHECK (id = 0),
        secret BLOB NOT NULL
    );
    CREATE TABLE IF NOT EXISTS delivery_privacy (
        id INTEGER PRIMARY KEY CHECK (id = 0),
        generation INTEGER NOT NULL,
        fenced INTEGER NOT NULL,
        lifted_at_ms INTEGER NOT NULL DEFAULT 0
    );
    CREATE TABLE IF NOT EXISTS delivery_revocations (
        sender_record_id TEXT PRIMARY KEY,
        gateway_origin TEXT NOT NULL,
        queued_at_ms INTEGER NOT NULL,
        attempts INTEGER NOT NULL,
        next_attempt_at_ms INTEGER NOT NULL
    );
    CREATE INDEX IF NOT EXISTS delivery_outbox_due ON delivery_outbox (due_at_ms);
    CREATE INDEX IF NOT EXISTS delivery_notifications_state
        ON delivery_notifications (state);
    CREATE INDEX IF NOT EXISTS delivery_events_unproduced
        ON delivery_events (produced, taken_seq);
";

/// Whether the push gateway holds a record of a notification in `state`, or may, and this host is
/// not going to present it again.
///
/// The gateway holds a record of a notification it was given, and a host can ask it to delete what
/// it still holds. So the notification must have reached the gateway or may have, and this host
/// must not be going to present it again: an answer that the gateway holds nothing would not stop
/// a send that is still to come. The states of a notification the gateway took, called a duplicate
/// or left unknown are such, and so is one a gateway answer settled (it collapsed, was refused,
/// lost its token, ran out or was ended, with the content dispatched earlier), and so is one the
/// gateway is retrying that this host only reads the decision of. One waiting to be sent, on the
/// wire, or retrying with another send to come is not. Neither is one that settled without the
/// gateway having it, which has nothing there to delete, nor the detail a notification left in a
/// mailbox, which the device removes when it acknowledges it.
fn the_gateway_may_hold(state: DeliveryState, dispatched: bool, next_action: Option<&str>) -> bool {
    match state {
        DeliveryState::Accepted
        | DeliveryState::Duplicate
        | DeliveryState::DuplicateUncertain
        | DeliveryState::OutcomeUnknown => true,
        DeliveryState::Collapsed
        | DeliveryState::TokenDisabled
        | DeliveryState::Refused
        | DeliveryState::Revoked
        | DeliveryState::Abandoned
        | DeliveryState::Expired => dispatched,
        DeliveryState::Retrying => {
            dispatched && next_action == Some(crate::push::NextAction::Receipt.as_str())
        }
        DeliveryState::Admitted | DeliveryState::InFlight | DeliveryState::Cancelled => false,
    }
}

/// The authorisation of the paired device `destination` is, when it is the registration a
/// notification admitted under `admitted_for` was sent under.
///
/// A request about a notification is made under the credential of that authorisation. The journal
/// keeps no record of which authorisation sent a notification, only the digest of the destination
/// as it stood when the notification was admitted. So this host can show the authorisation only
/// when the destination now is that destination again: the same installation, authorisation,
/// rule and grant, and stored-envelope key. A change of any of them leaves the notification
/// listed and not offered, and a change back offers it again. Admission uses an enabled
/// destination, and previews are the person's choice to change afterwards, so a destination put
/// out of service by a rejected token, or one whose previews were turned on or off, is still the
/// destination the notification was admitted for.
///
/// It needs a push destination with a rule: unpairing removes the credential, and a removed
/// destination is kept as history with no rule. An external message is in somebody else's
/// service, which this host has no route to ask.
fn authorisation_sent_under(
    destination: &DestinationRecord,
    admitted_for: &str,
) -> Option<PushSenderRecordId> {
    let Destination::Push(push) = &destination.destination else {
        return None;
    };
    destination.rule.as_ref()?;
    let mut as_admitted = destination.clone();
    as_admitted.enabled = true;
    for previews_enabled in [true, false] {
        if let Destination::Push(held) = &mut as_admitted.destination {
            held.previews_enabled = previews_enabled;
        }
        if as_admitted.binding_digest() == admitted_for {
            return Some(push.sender_record_id);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::destination::{Destination, ExternalDestination, PreviewKeys, PushDestination};

    fn uuid(byte: u8) -> kr_protocol::scalars::Uuid {
        kr_protocol::scalars::Uuid::from_bytes([byte; 16])
    }

    fn event(byte: u8) -> EventKey {
        EventKey::announcement(None, "an-item", u64::from(byte))
    }

    fn taken(byte: u8, cursor: u64) -> TakenEvent {
        TakenEvent {
            key: event(byte),
            source_cursor: cursor,
            session_id: None,
            recorded_at_ms: TimestampMs::new(1_000),
            notice: b"a notice".to_vec(),
        }
    }

    fn consumer() -> String {
        EventSource::Attention.consumer("session-1")
    }

    fn destination(id: &str) -> DestinationRecord {
        DestinationRecord {
            id: DestinationId::new(id).expect("an identifier"),
            destination: Destination::External(ExternalDestination {
                kind: DestinationKind::Webhook,
                endpoint: "https://example.invalid/hook".to_owned(),
                idempotency: Idempotency::Supported {
                    field: "Idempotency-Key".to_owned(),
                },
                credential: None,
            }),
            rule: Some(DeliveryRule {
                name: "on failure".to_owned(),
                grant_id: None,
            }),
            enabled: true,
            configured_at_ms: TimestampMs::new(1),
        }
    }

    /// A paired device, which is the destination whose outcome a status question can resolve.
    fn phone() -> DestinationRecord {
        let device = kr_crypto::keys::NotificationPreviewKeyPair::generate().expect("a keypair");
        DestinationRecord {
            id: DestinationId::new("phone").expect("an identifier"),
            destination: Destination::Push(Box::new(PushDestination {
                installation_id: InstallationId::new(uuid(5)),
                sender_record_id: PushSenderRecordId::new(uuid(6)),
                preview_keys: PreviewKeys::only(*device.public(), 1),
                previews_enabled: true,
                mailbox_key: None,
            })),
            rule: Some(DeliveryRule {
                name: "anything that wants a person".to_owned(),
                grant_id: None,
            }),
            enabled: true,
            configured_at_ms: TimestampMs::new(1),
        }
    }

    /// One delivery for a destination the caller has already configured.
    fn delivery_for(byte: u8, event: EventKey, destination: &DestinationRecord) -> DeliveryRecord {
        DeliveryRecord {
            destination_id: destination.id.clone(),
            destination_digest: destination.binding_digest(),
            ..delivery(byte, event, "hook")
        }
    }

    fn delivery(byte: u8, event: EventKey, destination_id: &str) -> DeliveryRecord {
        DeliveryRecord {
            notification_id: NotificationId::new(uuid(byte)),
            event,
            destination_id: DestinationId::new(destination_id).expect("an identifier"),
            state: DeliveryState::Admitted,
            privacy_generation: 0,
            destination_digest: destination(destination_id).binding_digest(),
            authority_digest: String::new(),
            content: Some(b"{}".to_vec()),
            payload_bytes: 2,
            expires_at_ms: TimestampMs::new(100_000),
            admitted_at_ms: TimestampMs::new(1_000),
            attempts: 0,
            suppression: None,
            detail: None,
            dispatched: false,
            signal: None,
        }
    }

    /// Claims one delivery the way a pass does, and returns what it claimed.
    fn claim(journal: &mut DeliveryJournal, byte: u8, now_ms: u64) -> ClaimedDelivery {
        match journal
            .claim(NotificationId::new(uuid(byte)), now_ms)
            .expect("a claim")
        {
            Claim::Taken(claimed) => *claimed,
            other => panic!("the delivery was not claimable: {other:?}"),
        }
    }

    fn journal() -> DeliveryJournal {
        let mut journal = DeliveryJournal::in_memory().expect("a journal");
        journal
            .register_consumer(&consumer(), 1)
            .expect("registration");
        journal
            .configure_destination(&destination("hook"))
            .expect("a destination");
        journal
    }

    /// The encoded production of one notice, as a journal of version 11 kept it: with no record of
    /// what a signal caused it.
    fn notice_as_version_11_kept_it(rule: &str, event: &EventKey, at_ms: u64) -> Vec<u8> {
        let session = SessionId::new(uuid(9));
        kr_cbor::to_canonical_vec(&crate::producer::Production {
            notice: crate::producer::Notice {
                event: event.clone(),
                alert: kr_protocol::push::PushAlert::SessionNeedsAttention,
                urgency: kr_protocol::push::PushUrgency::Attention,
                rule: rule.to_owned(),
                summary: String::new(),
                session_id: Some(session),
                environment_id: None,
                observed_at_ms: TimestampMs::new(at_ms),
                collapse_group: format!("{session}/{rule}"),
                expires_at_ms: TimestampMs::new(at_ms + 100_000),
                audience: crate::producer::Audience::Sessions {
                    sessions: vec![session],
                    at_ms,
                },
                signal: None,
            },
            lines: Vec::new(),
        })
        .expect("a production")
    }

    /// A journal of version 11 is brought forward as it opens: the delivery of a waiting agent that
    /// has not settled takes the record of what the signal caused it from its event's notice, and
    /// the version is 12. A delivery that has settled and a delivery that no signal caused take
    /// none.
    #[test]
    fn a_journal_of_version_11_is_brought_forward_with_the_record_of_each_unsettled_signal_push() {
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join("delivery.sqlite3");
        let session = SessionId::new(uuid(9));
        let waiting = EventKey::announcement(Some(session), "a-wait", 1);
        let settled = EventKey::announcement(Some(session), "an-old-wait", 2);
        let approval = EventKey::announcement(Some(session), "an-approval", 3);
        {
            let mut journal = DeliveryJournal::open(&path).expect("a journal");
            journal
                .register_consumer(&consumer(), 1)
                .expect("registration");
            let hook = destination("hook");
            journal.configure_destination(&hook).expect("a destination");
            for (cursor, (event, rule)) in [
                (&waiting, "attention.agent_waiting"),
                (&settled, "attention.agent_waiting"),
                (&approval, "attention.pending_approval"),
            ]
            .into_iter()
            .enumerate()
            {
                let cursor = u64::try_from(cursor).expect("a small index") + 1;
                journal
                    .take_events(
                        &consumer(),
                        &[TakenEvent {
                            key: event.clone(),
                            source_cursor: cursor,
                            session_id: Some(session),
                            recorded_at_ms: TimestampMs::new(5_000),
                            notice: notice_as_version_11_kept_it(rule, event, 5_000),
                        }],
                        cursor,
                    )
                    .expect("a page");
            }
            journal
                .admit(&delivery_for(1, waiting.clone(), &hook))
                .expect("admitted");
            journal
                .admit(&DeliveryRecord {
                    state: DeliveryState::Collapsed,
                    content: None,
                    payload_bytes: 0,
                    ..delivery_for(2, settled.clone(), &hook)
                })
                .expect("admitted");
            journal
                .admit(&delivery_for(3, approval.clone(), &hook))
                .expect("admitted");
        }
        // Make the file read as version 11 wrote it: no such column, and its version.
        {
            let connection = Connection::open(&path).expect("the file");
            connection
                .execute_batch(
                    "ALTER TABLE delivery_notifications DROP COLUMN signal;
                     UPDATE delivery_schema SET version = 11;",
                )
                .expect("the form before");
        }

        let journal = DeliveryJournal::open(&path).expect("the journal is brought forward");
        let version: i64 = journal
            .connection
            .query_row("SELECT version FROM delivery_schema", [], |row| row.get(0))
            .expect("a version");
        assert_eq!(version, SCHEMA_VERSION);
        let record_of = |byte: u8| {
            journal
                .delivery(NotificationId::new(uuid(byte)))
                .expect("a read")
                .expect("the delivery")
                .signal
        };
        let carried = record_of(1).expect("the unsettled wait's push is carried forward");
        let push: crate::signal_limits::SignalPush =
            kr_cbor::from_canonical_slice(&carried, &kr_cbor::Limits::DEFAULT).expect("a record");
        assert_eq!(push.session, session);
        assert_eq!(push.first_seen_ms, 5_000);
        assert_eq!(push.class, crate::signal_limits::Class::Waiting);
        assert!(!push.item.is_empty());
        assert_eq!(record_of(2), None, "a settled delivery needs none");
        assert_eq!(record_of(3), None, "an approval's push is no signal's");
        assert_eq!(
            DeliveryJournal::open(&path)
                .expect("opened again")
                .connection
                .query_row::<i64, _, _>("SELECT version FROM delivery_schema", [], |row| row.get(0))
                .expect("a version"),
            SCHEMA_VERSION,
            "a journal that is at version 12 is not brought forward again"
        );
    }

    /// The version a file records, and each delivery's identifier with its `signal` value.
    type Snapshot = (i64, Vec<(String, Option<Vec<u8>>)>);

    /// The step to version 12 can be repeated: a file that is labelled 11 and already holds the
    /// column, as one changed from outside is, opens at version 12 with every row and every value
    /// of `signal` as it was, and the step run again changes nothing.
    #[test]
    fn the_step_to_version_12_is_repeatable_over_a_file_that_holds_the_column() {
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join("delivery.sqlite3");
        let session = SessionId::new(uuid(9));
        let waiting = EventKey::announcement(Some(session), "a-wait", 1);
        let approval = EventKey::announcement(Some(session), "an-approval", 2);
        // A value that the step would not make from the event's notice, which says 5_000: a step
        // that wrote it again over the column would change it.
        let kept = kr_cbor::to_canonical_vec(&crate::signal_limits::SignalPush {
            item: "a-wait".to_owned(),
            session,
            first_seen_ms: 7_000,
            class: crate::signal_limits::Class::Waiting,
        })
        .expect("a record");
        {
            let mut journal = DeliveryJournal::open(&path).expect("a journal");
            journal
                .register_consumer(&consumer(), 1)
                .expect("registration");
            let hook = destination("hook");
            journal.configure_destination(&hook).expect("a destination");
            for (cursor, (event, rule)) in [
                (&waiting, "attention.agent_waiting"),
                (&approval, "attention.pending_approval"),
            ]
            .into_iter()
            .enumerate()
            {
                let cursor = u64::try_from(cursor).expect("a small index") + 1;
                journal
                    .take_events(
                        &consumer(),
                        &[TakenEvent {
                            key: event.clone(),
                            source_cursor: cursor,
                            session_id: Some(session),
                            recorded_at_ms: TimestampMs::new(5_000),
                            notice: notice_as_version_11_kept_it(rule, event, 5_000),
                        }],
                        cursor,
                    )
                    .expect("a page");
            }
            journal
                .admit(&DeliveryRecord {
                    signal: Some(kept.clone()),
                    ..delivery_for(1, waiting.clone(), &hook)
                })
                .expect("admitted");
            journal
                .admit(&delivery_for(2, approval.clone(), &hook))
                .expect("admitted");
        }
        let connection = Connection::open(&path).expect("the file");
        connection
            .execute("UPDATE delivery_schema SET version = 11", [])
            .expect("the file is labelled 11");
        let snapshot = |connection: &Connection| -> Snapshot {
            let version = connection
                .query_row("SELECT version FROM delivery_schema", [], |row| row.get(0))
                .expect("a version");
            let mut statement = connection
                .prepare("SELECT notification_id, signal FROM delivery_notifications ORDER BY 1")
                .expect("a statement");
            let rows = statement
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .expect("a read")
                .collect::<std::result::Result<_, _>>()
                .expect("rows");
            (version, rows)
        };
        let (_, rows_before) = snapshot(&connection);
        assert_eq!(rows_before.len(), 2);
        assert_eq!(rows_before[0].1.as_deref(), Some(kept.as_slice()));
        assert_eq!(rows_before[1].1, None);

        drop(connection);
        let opened =
            DeliveryJournal::open(&path).expect("a journal labelled 11 that holds the column");
        let (version, rows) = snapshot(&opened.connection);
        assert_eq!(version, SCHEMA_VERSION, "the file ends at version 12");
        assert_eq!(rows, rows_before, "every row keeps the value it held");

        // The step again over a file at 12 changes nothing, and so does a second run of it over
        // a file that is labelled 11 again.
        DeliveryJournal::bring_forward_from_11(&opened.connection).expect("a step at version 12");
        assert_eq!(snapshot(&opened.connection), (SCHEMA_VERSION, rows.clone()));
        opened
            .connection
            .execute("UPDATE delivery_schema SET version = 11", [])
            .expect("the file is labelled 11 again");
        DeliveryJournal::bring_forward_from_11(&opened.connection).expect("the step");
        let once = snapshot(&opened.connection);
        assert_eq!(once, (SCHEMA_VERSION, rows));
        DeliveryJournal::bring_forward_from_11(&opened.connection).expect("the step again");
        assert_eq!(
            snapshot(&opened.connection),
            once,
            "the second run changes nothing"
        );
    }

    /// The request of an alert privacy mode lets through: no preview.
    fn alert_request(byte: u8) -> Vec<u8> {
        serde_json::to_vec(&kr_protocol::push::PushDeliveryRequest {
            collapse_id: crate::budget::collapse_id(&[1; 32], "private/1/rule"),
            expires_at_ms: TimestampMs::new(100_000),
            hints: kr_protocol::push::PushPlatformHints {
                alert: kr_protocol::push::PushAlert::ApprovalWaiting,
                urgency: kr_protocol::push::PushUrgency::Attention,
            },
            notification_id: NotificationId::new(uuid(byte)),
            preview: kr_protocol::scalars::Nullable::null(),
            sender_record_id: PushSenderRecordId::new(uuid(6)),
        })
        .expect("a request")
    }

    /// One alert for the phone, under `generation`, as the producer builds it.
    fn private_entry(byte: u8, generation: u64, content: Option<Vec<u8>>) -> PrivateEntry {
        let phone = phone();
        PrivateEntry {
            event: TakenEvent {
                key: event(byte),
                source_cursor: 1,
                session_id: None,
                recorded_at_ms: TimestampMs::new(1_000),
                notice: Vec::new(),
            },
            records: vec![DeliveryRecord {
                privacy_generation: generation,
                content,
                destination_id: phone.id.clone(),
                destination_digest: phone.binding_digest(),
                ..delivery(byte, event(byte), "phone")
            }],
            spent: Vec::new(),
        }
    }

    /// An alert is taken only while the journal is fenced at the generation it names, only as a
    /// request that holds no preview, and only once: the event it came from is what makes a
    /// second take of it write nothing.
    #[test]
    fn an_alert_is_taken_only_while_fenced_at_its_generation_and_only_as_an_alert() {
        let mut journal = journal();
        journal
            .configure_destination(&phone())
            .expect("a destination");
        let entry = private_entry(1, 1, Some(alert_request(1)));
        assert!(
            matches!(
                journal.take_private(&consumer(), &entry, 1, 1),
                Err(DeliveryError::LateResult { .. })
            ),
            "not while the journal is not fenced"
        );
        journal.fence(1).expect("a fence");
        assert!(
            matches!(
                journal.take_private(
                    &consumer(),
                    &private_entry(1, 2, Some(alert_request(1))),
                    1,
                    2
                ),
                Err(DeliveryError::LateResult { .. })
            ),
            "not at a generation the journal is not at"
        );
        for refused in [
            private_entry(2, 0, Some(alert_request(2))),
            private_entry(3, 1, Some(b"{}".to_vec())),
            PrivateEntry {
                event: TakenEvent {
                    notice: b"a notice".to_vec(),
                    ..private_entry(4, 1, None).event
                },
                ..private_entry(4, 1, None)
            },
            // A row for an external destination, however empty.
            PrivateEntry {
                records: vec![DeliveryRecord {
                    privacy_generation: 1,
                    content: None,
                    ..delivery(5, event(5), "hook")
                }],
                ..private_entry(5, 1, None)
            },
        ] {
            assert!(
                matches!(
                    journal.take_private(&consumer(), &refused, 1, 1),
                    Err(DeliveryError::NotAuthorised(_))
                ),
                "a record that is not an alert, or an event with a notice, is refused whole"
            );
        }
        assert!(journal.events().expect("a read").is_empty());

        assert!(
            journal
                .take_private(&consumer(), &entry, 1, 1)
                .expect("taken")
        );
        assert!(
            !journal
                .take_private(&consumer(), &entry, 1, 1)
                .expect("taken again"),
            "an event already taken admits nothing twice"
        );
        let deliveries = journal.deliveries().expect("a read");
        assert_eq!(deliveries.len(), 1);
        assert_eq!(deliveries[0].privacy_generation, 1);
        assert_eq!(
            journal.pending_count().expect("a count"),
            0,
            "decided, not pending"
        );
        // The control: the same take under the ordinary entry is still refused while fenced.
        assert!(matches!(
            journal.take_events(&consumer(), &[taken(9, 2)], 2),
            Err(DeliveryError::Fenced)
        ));
    }

    /// The generation alone decides which rows are sent. While the outbox is fenced the rows of the
    /// generation in force are the alerts, and a row admitted before the fence is not offered,
    /// claimed or sent, whatever it was selected as.
    #[test]
    fn an_alert_is_sent_under_the_fence_and_the_content_before_it_is_not() {
        let mut journal = journal();
        journal
            .configure_destination(&phone())
            .expect("a destination");
        journal
            .take_events(&consumer(), &[taken(1, 1)], 1)
            .expect("a page");
        journal
            .admit(&delivery(1, event(1), "hook"))
            .expect("admitted");
        journal.fence(1).expect("a fence");
        journal
            .take_private(
                &consumer(),
                &private_entry(2, 1, Some(alert_request(2))),
                2,
                1,
            )
            .expect("an alert");

        let due = journal.due(2_000, 10).expect("a read");
        assert_eq!(
            due.len(),
            1,
            "the content admitted before the fence is not offered"
        );
        assert_eq!(due[0].notification_id, NotificationId::new(uuid(2)));
        assert_eq!(
            journal
                .claim(NotificationId::new(uuid(1)), 2_000)
                .expect("a claim"),
            Claim::Refused(ClaimRefusal::WrongGeneration)
        );
        let claimed = claim(&mut journal, 2, 2_000);
        assert!(
            journal
                .record_attempt(&Transition {
                    notification_id: claimed.notification_id,
                    attempt: claimed.attempt,
                    state: DeliveryState::Retrying,
                    started_at_ms: TimestampMs::new(2_000),
                    settled_at_ms: Some(TimestampMs::new(2_000)),
                    next_attempt_at_ms: Some(TimestampMs::new(3_000)),
                    next: crate::push::NextAction::Send,
                    detail: Some("the gateway asked for later".to_owned()),
                    suppression: None,
                    left_this_host: false,
                    reported_by_destination: false,
                })
                .expect("a transition")
        );
        assert_eq!(
            journal
                .delivery(NotificationId::new(uuid(2)))
                .expect("a read")
                .expect("the record")
                .state,
            DeliveryState::Retrying,
            "an alert's answer schedules its next attempt as any other's does"
        );
    }

    /// Privacy mode's cleanup acts on what came before the fence, however many times it runs, and
    /// leaves the alerts alone: it takes back the content, strips the requests of content and
    /// counts as outstanding only the work from before the boundary.
    #[test]
    fn cleanup_leaves_the_alerts_privacy_mode_let_through_alone() {
        let mut journal = journal();
        journal
            .configure_destination(&phone())
            .expect("a destination");
        journal
            .take_events(&consumer(), &[taken(1, 1), taken(5, 2)], 2)
            .expect("a page");
        journal
            .admit(&delivery(1, event(1), "hook"))
            .expect("admitted");
        journal
            .admit(&delivery(5, event(5), "hook"))
            .expect("admitted");
        claim(&mut journal, 5, 2_000);
        journal.fence(1).expect("a fence");
        journal
            .take_private(
                &consumer(),
                &private_entry(2, 1, Some(alert_request(2))),
                3,
                1,
            )
            .expect("an alert");
        claim(&mut journal, 2, 2_000);
        journal
            .take_private(
                &consumer(),
                &private_entry(3, 1, Some(alert_request(3))),
                4,
                1,
            )
            .expect("an alert");

        for _ in 0..2 {
            let (cancelled, _) = journal.cancel_undispatched(3_000).expect("a cleanup");
            let _ = cancelled;
            journal.remove_retained().expect("a cleanup");
        }
        let state_of = |journal: &DeliveryJournal, byte: u8| {
            journal
                .delivery(NotificationId::new(uuid(byte)))
                .expect("a read")
                .expect("the record")
        };
        assert_eq!(state_of(&journal, 1).state, DeliveryState::Cancelled);
        assert_eq!(state_of(&journal, 1).content, None);
        assert_eq!(state_of(&journal, 3).state, DeliveryState::Admitted);
        assert!(
            state_of(&journal, 3).content.is_some(),
            "an alert keeps the request it is waiting to present, through every run of the cleanup"
        );
        assert_eq!(state_of(&journal, 2).state, DeliveryState::InFlight);
        assert_eq!(
            journal.outstanding().expect("a count"),
            1,
            "the content on the wire from before the fence, and not the alert on the wire"
        );
        // What privacy mode asks before it reports its cleanup complete is the same count, so an
        // alert on the wire does not stop it from being turned off.
        assert_eq!(journal.on_the_wire().expect("a count"), 1);
        let hook = crate::privacy::DeliveryOutbox::over(&mut journal, 3_000);
        assert_eq!(
            kr_worker::privacy::PrivacySubsystem::outstanding(&hook).expect("a count"),
            1,
            "privacy mode's own question counts the content, and not the alert"
        );
    }

    /// Lifting the fence takes back the alerts nothing sent, so none is sent once privacy mode is
    /// off, records the time, and does nothing the second time it is asked at the same generation.
    #[test]
    fn lifting_the_fence_takes_back_the_alerts_and_records_when() {
        let mut journal = journal();
        journal
            .configure_destination(&phone())
            .expect("a destination");
        assert_eq!(journal.lifted_at_ms().expect("a read"), 0);
        journal
            .take_events(&consumer(), &[taken(1, 1)], 1)
            .expect("a page");
        journal.fence(1).expect("a fence");
        journal
            .take_private(
                &consumer(),
                &private_entry(2, 1, Some(alert_request(2))),
                2,
                1,
            )
            .expect("an alert");
        journal.lift_fence(2).expect("a lift");
        assert_eq!(
            journal.pending_count().expect("a count"),
            0,
            "an event taken before the fence and never produced from is decided by the lift"
        );
        assert_eq!(
            journal.standing().expect("a read"),
            PrivacyStanding {
                generation: 2,
                fenced: false
            }
        );
        let lifted = journal.lifted_at_ms().expect("a read");
        assert!(lifted > 0);
        assert_eq!(
            journal
                .delivery(NotificationId::new(uuid(2)))
                .expect("a read")
                .expect("the record")
                .state,
            DeliveryState::Cancelled
        );
        // Once the clock reads later than the lift did, so that a lift that moved the time would
        // show.
        while wall_ms() <= lifted {
            std::thread::yield_now();
        }
        journal.lift_fence(2).expect("a second lift");
        assert_eq!(
            journal.lifted_at_ms().expect("a read"),
            lifted,
            "lifting again at every start moves nothing"
        );
    }

    /// A lift that waits for another writer records the time it got the write lock, not the time it
    /// was asked: a decision made while it waited is dated at or before the time recorded, so it is
    /// dropped with the rest of what was decided under privacy mode. The test waits, on the
    /// journal's own busy handler, until the lift is blocked on the lock, and only then lets the
    /// clock move on and the lock go.
    #[test]
    fn a_lift_that_waits_for_another_writer_records_the_time_it_got_the_lock() {
        use std::sync::atomic::{AtomicBool, Ordering};

        static BLOCKED: AtomicBool = AtomicBool::new(false);
        fn note_the_wait(_attempts: i32) -> bool {
            BLOCKED.store(true, Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(1));
            true
        }

        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join("delivery.sqlite3");
        let mut journal = DeliveryJournal::open(&path).expect("a journal");
        journal.fence(1).expect("a fence");
        journal
            .connection
            .busy_handler(Some(note_the_wait))
            .expect("a handler");
        let other = rusqlite::Connection::open(&path).expect("another writer");
        other
            .execute_batch("BEGIN IMMEDIATE")
            .expect("the write lock is held");

        let lifting = std::thread::spawn(move || {
            journal.lift_fence(2).expect("a lift");
            journal
        });
        while !BLOCKED.load(Ordering::SeqCst) {
            std::thread::yield_now();
        }
        // The lift is blocked on the lock. The clock moves on, and the lock is let go.
        let waited = wall_ms();
        while wall_ms() <= waited {
            std::thread::yield_now();
        }
        other.execute_batch("COMMIT").expect("the lock is let go");
        let journal = lifting.join().expect("the lift ended");
        assert!(
            journal.lifted_at_ms().expect("a read") > waited,
            "the lift is dated when it held the lock, after the wait"
        );
    }

    /// A take made under a generation says so, and a journal at another takes nothing; an event
    /// taken before a boundary and not produced from is decided by the walk that finds it, and
    /// never stands in front of the ones after it.
    #[test]
    fn an_event_under_a_generation_that_has_passed_is_decided_not_left_pending() {
        let mut journal = journal();
        assert!(matches!(
            journal.take_events_under(&consumer(), &[taken(1, 1)], 1, 3),
            Err(DeliveryError::LateResult { .. })
        ));
        journal
            .take_events_under(&consumer(), &[taken(1, 1)], 1, 0)
            .expect("taken at the generation in force");
        journal.lift_fence(1).expect("a generation moves on");
        assert_eq!(journal.pending_count().expect("a count"), 1);
        assert_eq!(journal.cancel_stale_events().expect("a write"), 1);
        assert_eq!(journal.pending_count().expect("a count"), 0);
        assert_eq!(journal.cancel_stale_events().expect("a write"), 0);
    }

    /// A notice holds the summary a notification is built from, so capturing one while the outbox
    /// is fenced would write plaintext privacy mode has already walked past.
    #[test]
    fn nothing_is_taken_while_the_outbox_is_fenced() {
        let mut journal = journal();
        journal.fence(1).expect("a fence");
        let error = journal
            .take_events(&consumer(), &[taken(1, 1)], 1)
            .expect_err("a fenced journal captures nothing");
        assert!(matches!(error, DeliveryError::Fenced));
        assert!(journal.events().expect("a read").is_empty());
    }

    /// After the fence lifts, an event taken before the boundary is not produced from: its notice
    /// belongs to the generation privacy mode ended.
    #[test]
    fn a_notice_taken_before_the_boundary_produces_nothing_after_it() {
        let mut journal = journal();
        journal
            .take_events(&consumer(), &[taken(1, 1)], 1)
            .expect("a page");
        journal.fence(1).expect("a fence");
        journal.cancel_undispatched(2_000).expect("a cancellation");
        journal.remove_retained().expect("the content goes");
        journal.lift_fence(1).expect("the fence lifts");
        assert!(
            journal.pending_events(0, 10).expect("a read").is_empty(),
            "the cleanup decided it rather than leaving it to be produced later"
        );
        assert!(
            !journal
                .produce(&event(1), &[], &[], &[])
                .expect("a decision"),
            "an event the cleanup decided produces nothing afterwards"
        );
    }

    /// A host whose generation moved on without the fence's cleanup having reached a pending event
    /// comes back with an event from the generation that ended. The generation on the event is what
    /// refuses it. (Where the fence did stand, lifting it decides every such event itself, so
    /// there is nothing left to refuse: [`lifting_the_fence_takes_back_the_alerts_and_records_when`].)
    #[test]
    fn a_notice_from_a_generation_that_has_passed_is_refused_at_production() {
        let mut journal = journal();
        journal
            .take_events(&consumer(), &[taken(1, 1)], 1)
            .expect("a page");
        journal.lift_fence(1).expect("the generation moves on");
        let error = journal
            .produce(&event(1), &[], &[], &[])
            .expect_err("an old notice is not produced under a new generation");
        assert!(matches!(
            error,
            DeliveryError::LateResult {
                produced_under: 0,
                in_force: 1
            }
        ));
    }

    /// The summary inside a notice is content, and privacy mode removes content.
    #[test]
    fn the_cleanup_removes_the_notice_a_pending_event_was_taken_with() {
        let mut journal = journal();
        journal
            .take_events(&consumer(), &[taken(1, 1)], 1)
            .expect("a page");
        assert!(
            !journal.events().expect("a read")[0].notice.is_empty(),
            "the notice is there before the cleanup"
        );
        journal.fence(1).expect("a fence");
        journal.cancel_undispatched(2_000).expect("a cancellation");
        let (bytes, records) = journal.remove_retained().expect("the content goes");
        assert!(bytes > 0);
        assert!(records > 0);
        assert!(
            journal.events().expect("a read")[0].notice.is_empty(),
            "the plaintext summary goes with the rest of the queued content"
        );
    }

    /// A selection is a read; a claim is the write that decides. Two passes that selected the same
    /// row both ask, and exactly one of them gets it.
    #[test]
    fn one_delivery_is_claimed_once_however_many_passes_ask() {
        let mut journal = journal();
        journal
            .take_events(&consumer(), &[taken(1, 1)], 1)
            .expect("a page");
        journal
            .admit(&delivery(9, event(1), "hook"))
            .expect("admitted");
        assert_eq!(journal.due(2_000, 10).expect("a read").len(), 1);
        let first = claim(&mut journal, 9, 2_000);
        assert_eq!(first.attempt, 1);
        assert_eq!(
            journal
                .claim(NotificationId::new(uuid(9)), 2_000)
                .expect("a claim"),
            Claim::Refused(ClaimRefusal::NotEligible),
            "the second pass finds the row already on the wire"
        );
        assert!(
            journal.due(2_000, 10).expect("a read").is_empty(),
            "a claimed row is out of the outbox until it records what happened"
        );
    }

    /// Privacy mode can fence the outbox between a selection and the send it was selected for.
    /// The claim reads the fence in its own transaction, so the send never happens.
    #[test]
    fn a_claim_is_refused_after_a_fence_the_selection_did_not_see() {
        let mut journal = journal();
        journal
            .take_events(&consumer(), &[taken(1, 1)], 1)
            .expect("a page");
        journal
            .admit(&delivery(9, event(1), "hook"))
            .expect("admitted");
        let selected = journal.due(2_000, 10).expect("a read");
        assert_eq!(selected.len(), 1);
        journal.fence(1).expect("a fence");
        assert_eq!(
            journal
                .claim(selected[0].notification_id, 2_000)
                .expect("a claim"),
            Claim::Refused(ClaimRefusal::WrongGeneration)
        );
    }

    /// A record admitted under a generation that has passed is content the cleanup walked past,
    /// and the claim refuses it whatever the selection held.
    #[test]
    fn a_claim_is_refused_for_a_generation_that_has_passed() {
        let mut journal = journal();
        journal
            .take_events(&consumer(), &[taken(1, 1)], 1)
            .expect("a page");
        journal
            .admit(&delivery(9, event(1), "hook"))
            .expect("admitted");
        journal.fence(1).expect("a fence");
        journal.lift_fence(1).expect("the fence lifts");
        assert_eq!(
            journal
                .claim(NotificationId::new(uuid(9)), 2_000)
                .expect("a claim"),
            Claim::Refused(ClaimRefusal::WrongGeneration)
        );
    }

    /// A settlement is only ever for the attempt the caller claimed. Anything else is a
    /// settlement for work somebody else moved, and writing it would undo their decision.
    #[test]
    fn a_settlement_for_an_attempt_this_caller_did_not_claim_is_refused() {
        let mut journal = journal();
        journal
            .take_events(&consumer(), &[taken(1, 1)], 1)
            .expect("a page");
        journal
            .admit(&delivery(9, event(1), "hook"))
            .expect("admitted");
        claim(&mut journal, 9, 2_000);
        let settled = journal
            .record_attempt(&Transition {
                notification_id: NotificationId::new(uuid(9)),
                attempt: 7,
                state: DeliveryState::Accepted,
                started_at_ms: TimestampMs::new(2_000),
                settled_at_ms: Some(TimestampMs::new(2_010)),
                next_attempt_at_ms: None,
                next: crate::push::NextAction::None,
                detail: Some("queued".to_owned()),
                suppression: None,
                left_this_host: false,
                reported_by_destination: false,
            })
            .expect("a transition");
        assert!(!settled, "the attempt number is not the claimed one");
        assert_eq!(
            journal
                .delivery(NotificationId::new(uuid(9)))
                .expect("a read")
                .expect("the record")
                .state,
            DeliveryState::InFlight
        );
    }

    /// Section 16 stops at expiry. The claim is where the clock is read, so a pass whose own
    /// clock moved on while it was blocked settles the row instead of sending it.
    #[test]
    fn a_claim_past_the_expiry_settles_the_record_rather_than_offering_it() {
        let mut journal = journal();
        journal
            .take_events(&consumer(), &[taken(1, 1)], 1)
            .expect("a page");
        journal
            .admit(&delivery(9, event(1), "hook"))
            .expect("admitted");
        assert_eq!(
            journal
                .claim(NotificationId::new(uuid(9)), 100_000)
                .expect("a claim"),
            Claim::Settled(DeliveryState::Expired)
        );
        let record = journal
            .delivery(NotificationId::new(uuid(9)))
            .expect("a read")
            .expect("the record");
        assert_eq!(record.state, DeliveryState::Expired);
        assert_eq!(record.content, None, "an expired record keeps no bytes");
        assert!(journal.due(100_000, 10).expect("a read").is_empty());
    }

    #[test]
    fn a_notification_cannot_be_produced_for_an_event_this_journal_has_not_taken() {
        let mut journal = journal();
        let error = journal
            .admit(&delivery(9, event(1), "hook"))
            .expect_err("the store refuses it");
        assert!(
            matches!(error, DeliveryError::NoUnderlyingEvent(key) if key == event(1).stored()),
            "the host writes the underlying event first, and the store is what proves it"
        );
    }

    #[test]
    fn taking_the_event_is_what_lets_a_notification_be_produced_from_it() {
        let mut journal = journal();
        journal
            .take_events(&consumer(), &[taken(1, 7)], 7)
            .expect("a page");
        journal
            .admit(&delivery(9, event(1), "hook"))
            .expect("admitted");
        let record = journal
            .delivery(NotificationId::new(uuid(9)))
            .expect("a read")
            .expect("the record");
        assert_eq!(record.event, event(1));
        assert_eq!(record.state, DeliveryState::Admitted);
    }

    #[test]
    fn a_consumer_that_has_not_registered_cannot_take_a_page() {
        let mut journal = DeliveryJournal::in_memory().expect("a journal");
        let error = journal
            .take_events(&consumer(), &[taken(1, 7)], 7)
            .expect_err("registration comes first");
        assert!(matches!(error, DeliveryError::NotAuthorised(_)));
    }

    #[test]
    fn a_replayed_page_adds_nothing_and_still_moves_the_cursor() {
        let mut journal = journal();
        assert_eq!(
            journal
                .take_events(&consumer(), &[taken(1, 5), taken(2, 6)], 6)
                .expect("a page"),
            2
        );
        assert_eq!(
            journal
                .take_events(&consumer(), &[taken(1, 5), taken(2, 6), taken(3, 7)], 7)
                .expect("a page"),
            1,
            "the de-duplication record absorbs what was already taken"
        );
        let cursor = journal
            .consumer_cursor(&consumer())
            .expect("a read")
            .expect("a registered consumer");
        assert_eq!(cursor.cursor, 7);
        assert_eq!(cursor.applied, 3);
    }

    #[test]
    fn a_cursor_never_goes_backwards() {
        let mut journal = journal();
        journal
            .take_events(&consumer(), &[taken(1, 9)], 9)
            .expect("a page");
        journal
            .take_events(&consumer(), &[taken(2, 3)], 3)
            .expect("a page");
        assert_eq!(
            journal
                .consumer_cursor(&consumer())
                .expect("a read")
                .expect("a consumer")
                .cursor,
            9
        );
    }

    #[test]
    fn a_transition_writes_the_state_the_attempt_and_the_outbox_row_together() {
        let mut journal = journal();
        journal
            .take_events(&consumer(), &[taken(1, 1)], 1)
            .expect("a page");
        journal
            .admit(&delivery(9, event(1), "hook"))
            .expect("admitted");
        claim(&mut journal, 9, 2_000);
        assert!(
            journal
                .record_attempt(&Transition {
                    notification_id: NotificationId::new(uuid(9)),
                    attempt: 1,
                    state: DeliveryState::Retrying,
                    started_at_ms: TimestampMs::new(2_000),
                    settled_at_ms: Some(TimestampMs::new(2_010)),
                    next_attempt_at_ms: Some(TimestampMs::new(3_000)),
                    next: crate::push::NextAction::Send,
                    detail: Some("the provider was busy".to_owned()),
                    suppression: None,
                    left_this_host: false,
                    reported_by_destination: false,
                })
                .expect("a transition")
        );
        let record = journal
            .delivery(NotificationId::new(uuid(9)))
            .expect("a read")
            .expect("the record");
        assert_eq!(record.state, DeliveryState::Retrying);
        assert_eq!(record.attempts, 1);
        assert_eq!(
            journal
                .attempts(NotificationId::new(uuid(9)))
                .expect("attempts")
                .len(),
            1
        );
        assert!(journal.due(2_999, 10).expect("a read").is_empty());
        assert_eq!(journal.due(3_000, 10).expect("a read").len(), 1);
    }

    /// An attempt given back is the attempt not made: the notification goes back to the state it
    /// was in before the claim, with the count it had, no row for the number that was claimed, and
    /// its next turn where the transition puts it. The next claim is the same attempt again. A
    /// transition that settles the record, as an expiry does, keeps the attempt it was claimed as.
    #[test]
    fn an_attempt_given_back_is_not_counted_and_the_next_claim_is_the_same_attempt() {
        let mut journal = journal();
        journal
            .take_events(&consumer(), &[taken(1, 1)], 1)
            .expect("a page");
        journal
            .admit(&delivery(9, event(1), "hook"))
            .expect("admitted");
        let id = NotificationId::new(uuid(9));
        let give_back = |journal: &mut DeliveryJournal,
                         attempt: u64,
                         state: DeliveryState,
                         due: Option<u64>,
                         next: crate::push::NextAction| {
            journal
                .record_unattempted(&Transition {
                    notification_id: id,
                    attempt,
                    state,
                    started_at_ms: TimestampMs::new(2_000),
                    settled_at_ms: Some(TimestampMs::new(2_000)),
                    next_attempt_at_ms: due.map(TimestampMs::new),
                    next,
                    detail: Some("the credential has to be renewed first".to_owned()),
                    suppression: None,
                    left_this_host: false,
                    reported_by_destination: false,
                })
                .expect("a transition")
        };

        let claimed = claim(&mut journal, 9, 2_000);
        assert_eq!(claimed.attempt, 1);
        assert!(give_back(
            &mut journal,
            claimed.attempt,
            DeliveryState::Retrying,
            Some(5_000),
            crate::push::NextAction::RenewThenSend,
        ));
        let record = journal.delivery(id).expect("a read").expect("the record");
        assert_eq!(record.state, DeliveryState::Retrying);
        assert_eq!(record.attempts, 0, "the attempt was given back");
        assert!(journal.attempts(id).expect("attempts").is_empty());
        assert!(journal.due(4_999, 10).expect("a read").is_empty());
        let due = journal.due(5_000, 10).expect("a read");
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].attempts, 0);
        assert_eq!(due[0].next, crate::push::NextAction::RenewThenSend);
        assert!(
            !due[0].content.is_empty(),
            "the request is kept for the send"
        );

        // The next claim is the first attempt again, and spending it counts.
        let again = claim(&mut journal, 9, 5_000);
        assert_eq!(again.attempt, 1);
        assert!(
            journal
                .record_attempt(&Transition {
                    notification_id: id,
                    attempt: again.attempt,
                    state: DeliveryState::Retrying,
                    started_at_ms: TimestampMs::new(5_000),
                    settled_at_ms: Some(TimestampMs::new(5_010)),
                    next_attempt_at_ms: Some(TimestampMs::new(9_000)),
                    next: crate::push::NextAction::Send,
                    detail: Some("the provider was busy".to_owned()),
                    suppression: None,
                    left_this_host: false,
                    reported_by_destination: false,
                })
                .expect("a transition")
        );
        assert_eq!(
            journal
                .delivery(id)
                .expect("a read")
                .expect("the record")
                .attempts,
            1
        );

        // And a look that finds the notification past its time settles it, keeping the attempt it
        // was claimed as.
        let last = claim(&mut journal, 9, 9_000);
        assert_eq!(last.attempt, 2);
        assert!(give_back(
            &mut journal,
            last.attempt,
            DeliveryState::Expired,
            None,
            crate::push::NextAction::None,
        ));
        let record = journal.delivery(id).expect("a read").expect("the record");
        assert_eq!(record.state, DeliveryState::Expired);
        assert_eq!(record.attempts, 2);
        assert!(journal.due(u64::MAX, 10).expect("a read").is_empty());
    }

    /// An attempt given back is a notification put back to work, which privacy mode's boundary
    /// forbids as it does for an answer: the notification is cancelled, keeps the attempt it was
    /// claimed as, and leaves no outbox row.
    #[test]
    fn an_attempt_given_back_after_a_privacy_boundary_cancels_the_notification() {
        let mut journal = journal();
        journal
            .take_events(&consumer(), &[taken(1, 1)], 1)
            .expect("a page");
        journal
            .admit(&delivery(9, event(1), "hook"))
            .expect("admitted");
        let claimed = claim(&mut journal, 9, 2_000);
        journal.fence(1).expect("a fence");
        journal.cancel_undispatched(2_500).expect("a cancellation");
        assert!(
            journal
                .record_unattempted(&Transition {
                    notification_id: claimed.notification_id,
                    attempt: claimed.attempt,
                    state: DeliveryState::Retrying,
                    started_at_ms: TimestampMs::new(2_000),
                    settled_at_ms: Some(TimestampMs::new(2_600)),
                    next_attempt_at_ms: Some(TimestampMs::new(3_000)),
                    next: crate::push::NextAction::Send,
                    detail: Some("the credential has to be renewed first".to_owned()),
                    suppression: None,
                    left_this_host: false,
                    reported_by_destination: false,
                })
                .expect("a transition")
        );
        let record = journal
            .delivery(NotificationId::new(uuid(9)))
            .expect("a read")
            .expect("the record");
        assert_eq!(record.state, DeliveryState::Cancelled);
        assert_eq!(record.attempts, 1, "nothing is left to attempt");
        assert!(
            journal.due(10_000, 10).expect("a read").is_empty(),
            "nothing is queued under a generation privacy mode has ended"
        );
    }

    /// An answer that arrives after privacy mode has drawn its boundary is recorded, and it does
    /// not put the notification back to work. Reconciliation is not complete while the gateway is
    /// still holding it, so what the row says is that nobody knows.
    #[test]
    fn a_late_retry_answer_does_not_queue_work_across_a_privacy_boundary() {
        let mut journal = journal();
        journal
            .take_events(&consumer(), &[taken(1, 1)], 1)
            .expect("a page");
        journal
            .admit(&delivery(9, event(1), "hook"))
            .expect("admitted");
        let claimed = claim(&mut journal, 9, 2_000);
        journal.fence(1).expect("a fence");
        journal.cancel_undispatched(2_500).expect("a cancellation");
        assert!(
            journal
                .record_attempt(&Transition {
                    notification_id: claimed.notification_id,
                    attempt: claimed.attempt,
                    state: DeliveryState::Retrying,
                    started_at_ms: TimestampMs::new(2_000),
                    settled_at_ms: Some(TimestampMs::new(2_600)),
                    next_attempt_at_ms: Some(TimestampMs::new(3_000)),
                    next: crate::push::NextAction::Send,
                    detail: Some("the destination asked for later".to_owned()),
                    suppression: None,
                    left_this_host: true,
                    reported_by_destination: false,
                })
                .expect("a transition")
        );
        let record = journal
            .delivery(NotificationId::new(uuid(9)))
            .expect("a read")
            .expect("the record");
        assert_eq!(
            record.state,
            DeliveryState::DuplicateUncertain,
            "an external service has no such question, so section 25's uncertainty is what is \
             recorded"
        );
        assert!(
            journal.due(10_000, 10).expect("a read").is_empty(),
            "nothing is queued under a generation privacy mode has ended"
        );
        assert!(
            journal
                .exported()
                .expect("a read")
                .iter()
                .any(|artifact| artifact.reference.contains("duplicate_uncertain")),
            "and it is reported as an artifact that may have arrived"
        );
    }

    /// A gateway that says a notification expired is telling this host what became of it, and that
    /// is an answer. This host's own deadline passing is not, and only the second leaves the
    /// outcome open.
    #[test]
    fn an_expiry_the_gateway_reported_settles_and_one_this_host_observed_does_not() {
        for reported in [true, false] {
            let mut journal = journal();
            journal
                .configure_destination(&phone())
                .expect("a destination");
            journal
                .take_events(&consumer(), &[taken(1, 1)], 1)
                .expect("a page");
            journal
                .admit(&delivery_for(9, event(1), &phone()))
                .expect("admitted");
            let claimed = claim(&mut journal, 9, 2_000);
            journal
                .record_attempt(&Transition {
                    notification_id: claimed.notification_id,
                    attempt: claimed.attempt,
                    state: DeliveryState::Expired,
                    started_at_ms: TimestampMs::new(2_000),
                    settled_at_ms: Some(TimestampMs::new(2_010)),
                    next_attempt_at_ms: None,
                    next: crate::push::NextAction::None,
                    detail: Some("expired".to_owned()),
                    suppression: None,
                    left_this_host: true,
                    reported_by_destination: reported,
                })
                .expect("a transition");
            let record = journal
                .delivery(NotificationId::new(uuid(9)))
                .expect("a read")
                .expect("the record");
            if reported {
                assert_eq!(
                    record.state,
                    DeliveryState::Expired,
                    "the gateway said what became of it"
                );
                assert_eq!(journal.outstanding().expect("a count"), 0);
            } else {
                assert_eq!(
                    record.state,
                    DeliveryState::OutcomeUnknown,
                    "this host stopped asking, which settles nothing"
                );
                assert_eq!(journal.outstanding().expect("a count"), 1);
            }
        }
    }

    /// A token rejection is an answer about one installation's token. By the time it arrives the
    /// identifier can name another installation, and disabling that one would take a destination
    /// out of service over an answer that was never about it.
    #[test]
    fn a_token_rejection_disables_the_binding_it_was_about_and_nothing_else() {
        let mut journal = journal();
        let original = phone();
        journal
            .configure_destination(&original)
            .expect("a destination");
        let asked_about = original.binding_digest();

        // The device is replaced: the same identifier, another installation and another sender
        // authorisation. The rejection that was in flight is not about this one.
        let mut replacement = phone();
        replacement.destination = Destination::Push(Box::new(PushDestination {
            installation_id: InstallationId::new(uuid(11)),
            sender_record_id: PushSenderRecordId::new(uuid(12)),
            preview_keys: PreviewKeys::only(
                *kr_crypto::keys::NotificationPreviewKeyPair::generate()
                    .expect("a keypair")
                    .public(),
                1,
            ),
            previews_enabled: true,
            mailbox_key: None,
        }));
        journal
            .configure_destination(&replacement)
            .expect("a replacement");
        assert!(
            !journal
                .disable_destination(&replacement.id, &asked_about)
                .expect("a write"),
            "the rejection was about the installation that has gone"
        );
        assert!(
            journal
                .destination(&replacement.id)
                .expect("a read")
                .expect("the record")
                .enabled,
            "so the replacement stays in service"
        );

        // A preview rotation leaves the binding alone, so a rejection that was in flight across
        // one still lands.
        let mut rotated = replacement.clone();
        if let Destination::Push(push) = &mut rotated.destination {
            push.preview_keys = push.preview_keys.rotated(
                *kr_crypto::keys::NotificationPreviewKeyPair::generate()
                    .expect("a keypair")
                    .public(),
                2,
                None,
            );
        }
        journal.configure_destination(&rotated).expect("a rotation");
        assert!(
            journal
                .disable_destination(&rotated.id, &replacement.binding_digest())
                .expect("a write"),
            "a rotation is not a change of recipient"
        );
        let after = journal
            .destination(&rotated.id)
            .expect("a read")
            .expect("the record");
        assert!(!after.enabled);
        let Destination::Push(push) = &after.destination else {
            panic!("a push destination");
        };
        assert_eq!(
            push.preview_keys.revision, 2,
            "and the rotation written while the answer was in flight stands"
        );
    }

    /// A receipt the gateway answers with more work to do, read after this host's own deadline
    /// has passed, decides an expiry. That is this host stopping, not the gateway finishing, so
    /// the record keeps its uncertainty and its request whether or not a privacy boundary was
    /// crossed on the way.
    #[test]
    fn a_receipt_read_after_this_hosts_deadline_keeps_the_outcome_unknown() {
        for fenced in [true, false] {
            let mut journal = journal();
            journal
                .configure_destination(&phone())
                .expect("a destination");
            journal
                .take_events(&consumer(), &[taken(1, 1)], 1)
                .expect("a page");
            journal
                .admit(&delivery_for(9, event(1), &phone()))
                .expect("admitted");
            let claimed = claim(&mut journal, 9, 2_000);
            journal
                .record_attempt(&Transition {
                    notification_id: claimed.notification_id,
                    attempt: claimed.attempt,
                    state: DeliveryState::OutcomeUnknown,
                    started_at_ms: TimestampMs::new(2_000),
                    settled_at_ms: Some(TimestampMs::new(2_010)),
                    next_attempt_at_ms: None,
                    next: crate::push::NextAction::None,
                    detail: Some("the connection was reset".to_owned()),
                    suppression: None,
                    left_this_host: true,
                    reported_by_destination: false,
                })
                .expect("a transition");
            if fenced {
                // The boundary is drawn and lifted again before the answer arrives, so nothing
                // here rests on the fence: what keeps the uncertainty is the answer itself.
                journal.fence(1).expect("a fence");
                journal.lift_fence(1).expect("the fence lifts");
            }
            // The gateway says it is still retrying the provider. `decide` turns that into an
            // expiry, because this host's own deadline has passed.
            let decision = crate::push::decide(
                &crate::push::SendOutcome::Decided(Box::new(kr_protocol::push::PushDeliveryAck {
                    decided_at_ms: TimestampMs::new(120_000),
                    notification_id: claimed.notification_id,
                    state: kr_protocol::push::PushDeliveryState::Retrying,
                    suppression: kr_protocol::scalars::Nullable::null(),
                })),
                claimed.notification_id,
                claimed.attempt,
                120_000,
                claimed.expires_at_ms,
            );
            assert_eq!(
                decision.state,
                DeliveryState::Expired,
                "this host's deadline is what ends the question"
            );
            assert!(!decision.reported_by_destination);
            assert_eq!(
                journal
                    .settle_receipt(claimed.notification_id, &decision, 120_000)
                    .expect("a settlement"),
                Some(DeliveryState::OutcomeUnknown),
                "and the gateway is still holding the notification"
            );
            let record = journal
                .delivery(NotificationId::new(uuid(9)))
                .expect("a read")
                .expect("the record");
            assert_eq!(record.state, DeliveryState::OutcomeUnknown);
            assert!(
                record.content.is_none(),
                "and the request goes: what answers this is the identifier, not the request again"
            );
            assert_eq!(journal.outstanding().expect("a count"), 1);
        }
    }

    /// Reconfiguring a destination, and losing the credential it was reached under, are both
    /// local. Neither says what became of a notification an earlier attempt already handed over.
    #[test]
    fn a_local_refusal_after_a_dispatch_keeps_the_outcome_unknown() {
        for through_a_claim in [true, false] {
            let mut journal = journal();
            journal
                .configure_destination(&phone())
                .expect("a destination");
            journal
                .take_events(&consumer(), &[taken(1, 1)], 1)
                .expect("a page");
            journal
                .admit(&delivery_for(9, event(1), &phone()))
                .expect("admitted");
            let claimed = claim(&mut journal, 9, 2_000);
            // One attempt reached the gateway, which asked for later.
            journal
                .record_attempt(&Transition {
                    notification_id: claimed.notification_id,
                    attempt: claimed.attempt,
                    state: DeliveryState::Retrying,
                    started_at_ms: TimestampMs::new(2_000),
                    settled_at_ms: Some(TimestampMs::new(2_010)),
                    next_attempt_at_ms: Some(TimestampMs::new(3_000)),
                    next: crate::push::NextAction::Receipt,
                    detail: Some("the gateway is retrying the provider".to_owned()),
                    suppression: None,
                    left_this_host: true,
                    reported_by_destination: false,
                })
                .expect("a transition");
            if through_a_claim {
                // The owner reconfigures the destination. The next claim finds a binding that is
                // not the one this was admitted for.
                let mut moved = phone();
                moved.destination = Destination::Push(Box::new(PushDestination {
                    installation_id: InstallationId::new(uuid(7)),
                    sender_record_id: PushSenderRecordId::new(uuid(8)),
                    preview_keys: PreviewKeys::only(
                        *kr_crypto::keys::NotificationPreviewKeyPair::generate()
                            .expect("a keypair")
                            .public(),
                        1,
                    ),
                    previews_enabled: true,
                    mailbox_key: None,
                }));
                journal
                    .configure_destination(&moved)
                    .expect("a reconfiguration");
                assert_eq!(
                    journal
                        .claim(claimed.notification_id, 3_000)
                        .expect("a claim"),
                    Claim::Settled(DeliveryState::OutcomeUnknown)
                );
            } else {
                // This host no longer holds the credential that authorisation was reached under.
                let again = claim(&mut journal, 9, 3_000);
                journal
                    .record_attempt(&Transition {
                        notification_id: again.notification_id,
                        attempt: again.attempt,
                        state: DeliveryState::Revoked,
                        started_at_ms: TimestampMs::new(3_000),
                        settled_at_ms: Some(TimestampMs::new(3_010)),
                        next_attempt_at_ms: None,
                        next: crate::push::NextAction::None,
                        detail: Some("this host holds no delivery credential".to_owned()),
                        suppression: None,
                        left_this_host: false,
                        reported_by_destination: false,
                    })
                    .expect("a transition");
            }
            let record = journal
                .delivery(NotificationId::new(uuid(9)))
                .expect("a read")
                .expect("the record");
            assert_eq!(
                record.state,
                DeliveryState::OutcomeUnknown,
                "a local refusal settles nothing about what already went"
            );
            assert_eq!(journal.outstanding().expect("a count"), 1);
            assert!(
                journal
                    .exported()
                    .expect("a read")
                    .iter()
                    .any(|artifact| artifact.reference.contains("outcome_unknown")),
                "and it stays visible as a copy this host cannot account for"
            );
        }
    }

    /// What a settlement means depends on what the delivery was, not on what the destination row
    /// says now: a row can be configured again as another kind under the same identifier.
    #[test]
    fn a_settlement_uses_the_kind_the_delivery_was_admitted_for() {
        let mut journal = journal();
        journal
            .configure_destination(&phone())
            .expect("a destination");
        journal
            .take_events(&consumer(), &[taken(1, 1)], 1)
            .expect("a page");
        journal
            .admit(&delivery_for(9, event(1), &phone()))
            .expect("admitted");
        let claimed = claim(&mut journal, 9, 2_000);
        // The same identifier is configured again as a webhook while the attempt is on the wire.
        let mut replaced = destination("hook");
        replaced.id = DestinationId::new("phone").expect("an identifier");
        journal
            .configure_destination(&replaced)
            .expect("the replacement");
        journal
            .record_attempt(&Transition {
                notification_id: claimed.notification_id,
                attempt: claimed.attempt,
                state: DeliveryState::Abandoned,
                started_at_ms: TimestampMs::new(2_000),
                settled_at_ms: Some(TimestampMs::new(2_010)),
                next_attempt_at_ms: None,
                next: crate::push::NextAction::None,
                detail: Some("this host stopped trying".to_owned()),
                suppression: None,
                left_this_host: true,
                reported_by_destination: false,
            })
            .expect("a transition");
        let record = journal
            .delivery(NotificationId::new(uuid(9)))
            .expect("a read")
            .expect("the record");
        assert_eq!(
            record.state,
            DeliveryState::OutcomeUnknown,
            "it was admitted for a paired device, whose gateway can still account for it"
        );
        assert!(
            record.content.is_none(),
            "the request goes with every settlement"
        );
    }

    /// Privacy mode's cancellation and the list of copies that left this host both classify a
    /// delivery by the kind it was admitted for. A notification the gateway is holding stays a
    /// notification whose outcome is unknown after its identifier is configured as a webhook: it
    /// is still outstanding and it is still listed as a notification.
    #[test]
    fn cancellation_and_the_artifact_list_use_the_kind_the_delivery_was_admitted_for() {
        let mut journal = journal();
        journal
            .configure_destination(&phone())
            .expect("a destination");
        journal
            .take_events(&consumer(), &[taken(1, 1)], 1)
            .expect("a page");
        journal
            .admit(&delivery_for(9, event(1), &phone()))
            .expect("admitted");
        claim(&mut journal, 9, 2_000);
        journal
            .record_attempt(&Transition {
                notification_id: NotificationId::new(uuid(9)),
                attempt: 1,
                state: DeliveryState::Retrying,
                started_at_ms: TimestampMs::new(2_000),
                settled_at_ms: Some(TimestampMs::new(2_010)),
                next_attempt_at_ms: Some(TimestampMs::new(9_000)),
                next: crate::push::NextAction::Receipt,
                detail: Some("the gateway is holding it".to_owned()),
                suppression: None,
                left_this_host: true,
                reported_by_destination: true,
            })
            .expect("a transition");
        let mut replaced = destination("hook");
        replaced.id = DestinationId::new("phone").expect("an identifier");
        journal
            .configure_destination(&replaced)
            .expect("the replacement");

        journal.fence(1).expect("a fence");
        journal.cancel_undispatched(3_000).expect("a cancellation");
        assert_eq!(
            journal
                .delivery(NotificationId::new(uuid(9)))
                .expect("a read")
                .expect("the record")
                .state,
            DeliveryState::OutcomeUnknown,
            "it went to a paired device, whose gateway can still account for it"
        );
        assert_eq!(journal.outstanding().expect("a count"), 1);
        let exported = journal.exported().expect("a read");
        assert_eq!(exported.len(), 1);
        assert_eq!(exported[0].kind, "notification");
    }

    /// The list of copies that left holds the ones that did, and only those: a delivery nothing
    /// has sent, one this host refused, one it collapsed into another and one it took back are not
    /// listed, however many there are. The control: one the gateway accepted is.
    #[test]
    fn the_list_of_copies_holds_what_left_and_not_what_did_not() {
        let mut journal = journal();
        journal
            .configure_destination(&phone())
            .expect("a destination");
        journal
            .take_events(
                &consumer(),
                &[
                    taken(1, 1),
                    taken(2, 2),
                    taken(3, 3),
                    taken(4, 4),
                    taken(5, 5),
                ],
                5,
            )
            .expect("a page");
        let phone = phone();
        // Not sent, refused, collapsed, and taken back.
        journal
            .admit(&delivery_for(1, event(1), &phone))
            .expect("an unsent one");
        journal
            .admit(&DeliveryRecord {
                state: DeliveryState::Refused,
                content: None,
                ..delivery_for(2, event(2), &phone)
            })
            .expect("a refused one");
        journal
            .admit(&DeliveryRecord {
                state: DeliveryState::Collapsed,
                content: None,
                ..delivery_for(3, event(3), &phone)
            })
            .expect("a collapsed one");
        journal
            .admit(&delivery_for(4, event(4), &phone))
            .expect("one to take back");
        assert!(
            journal.exported().expect("a read").is_empty(),
            "nothing has left: an unsent one is not a copy, and neither is a refused one or one \
             this host collapsed"
        );
        assert_eq!(
            journal
                .delivery(NotificationId::new(uuid(1)))
                .expect("a read")
                .expect("the record")
                .state,
            DeliveryState::Admitted,
            "and the unsent one is still queued when the list is read"
        );
        journal.fence(1).expect("a fence");
        journal.cancel_undispatched(2_500).expect("a cancellation");
        assert_eq!(
            journal
                .delivery(NotificationId::new(uuid(4)))
                .expect("a read")
                .expect("the record")
                .state,
            DeliveryState::Cancelled
        );
        assert!(
            journal.exported().expect("a read").is_empty(),
            "nor is one taken back"
        );
        // The control: one the gateway accepted is a copy.
        journal.lift_fence(2).expect("a lift");
        journal
            .admit(&DeliveryRecord {
                privacy_generation: 2,
                ..delivery_for(5, event(5), &phone)
            })
            .expect("admitted");
        let claimed = claim(&mut journal, 5, 3_000);
        journal
            .record_attempt(&Transition {
                notification_id: claimed.notification_id,
                attempt: claimed.attempt,
                state: DeliveryState::Accepted,
                started_at_ms: TimestampMs::new(3_000),
                settled_at_ms: Some(TimestampMs::new(3_010)),
                next_attempt_at_ms: None,
                next: crate::push::NextAction::None,
                detail: Some("queued".to_owned()),
                suppression: None,
                left_this_host: true,
                reported_by_destination: true,
            })
            .expect("a transition");
        let exported = journal.exported().expect("a read");
        assert_eq!(exported.len(), 1);
        assert_eq!(exported[0].notification_id, NotificationId::new(uuid(5)));
    }

    /// An answer that arrives after privacy mode drew its boundary is recorded and queues
    /// nothing, and an answer that leaves the outcome unknown leaves the record uncertain.
    #[test]
    fn an_answer_after_a_boundary_queues_nothing_and_keeps_the_outcome_unknown() {
        let mut journal = journal();
        journal
            .configure_destination(&phone())
            .expect("a destination");
        journal
            .take_events(&consumer(), &[taken(1, 1)], 1)
            .expect("a page");
        journal
            .admit(&delivery_for(9, event(1), &phone()))
            .expect("admitted");
        let claimed = claim(&mut journal, 9, 2_000);
        journal
            .record_attempt(&Transition {
                notification_id: claimed.notification_id,
                attempt: claimed.attempt,
                state: DeliveryState::OutcomeUnknown,
                started_at_ms: TimestampMs::new(2_000),
                settled_at_ms: Some(TimestampMs::new(2_010)),
                next_attempt_at_ms: None,
                next: crate::push::NextAction::None,
                detail: Some("the connection was reset".to_owned()),
                suppression: None,
                left_this_host: true,
                reported_by_destination: false,
            })
            .expect("a transition");
        journal.fence(1).expect("a fence");
        assert_eq!(
            journal
                .settle_receipt(
                    claimed.notification_id,
                    &crate::push::Decision {
                        state: DeliveryState::Retrying,
                        next: crate::push::NextAction::Receipt,
                        next_attempt_at_ms: Some(TimestampMs::new(9_000)),
                        detail: "the gateway is still retrying the provider".to_owned(),
                        suppression: None,
                        disable_destination: false,
                        left_this_host: true,
                        reported_by_destination: false,
                    },
                    3_000,
                )
                .expect("a settlement"),
            Some(DeliveryState::OutcomeUnknown)
        );
        let record = journal
            .delivery(NotificationId::new(uuid(9)))
            .expect("a read")
            .expect("the record");
        assert_eq!(record.state, DeliveryState::OutcomeUnknown);
        assert!(
            record.content.is_none(),
            "an answer that resolves nothing leaves the record where it was, and the question is \
             asked with the identifier rather than with the request"
        );
        assert!(
            journal.due(100_000, 10).expect("a read").is_empty(),
            "and nothing is queued under a generation privacy mode has ended"
        );
        assert_eq!(journal.outstanding().expect("a count"), 1);
    }

    /// The same boundary for a paired device: the gateway can still be asked what became of it,
    /// so the record keeps the question open and the request that asks it.
    #[test]
    fn a_late_answer_for_a_device_keeps_the_outcome_the_gateway_still_holds() {
        let mut journal = journal();
        journal
            .configure_destination(&phone())
            .expect("a destination");
        journal
            .take_events(&consumer(), &[taken(1, 1)], 1)
            .expect("a page");
        journal
            .admit(&delivery_for(9, event(1), &phone()))
            .expect("admitted");
        let claimed = claim(&mut journal, 9, 2_000);
        journal.fence(1).expect("a fence");
        journal
            .record_attempt(&Transition {
                notification_id: claimed.notification_id,
                attempt: claimed.attempt,
                state: DeliveryState::Retrying,
                started_at_ms: TimestampMs::new(2_000),
                settled_at_ms: Some(TimestampMs::new(2_600)),
                next_attempt_at_ms: Some(TimestampMs::new(3_000)),
                next: crate::push::NextAction::Receipt,
                detail: Some("the gateway is holding it".to_owned()),
                suppression: None,
                left_this_host: true,
                reported_by_destination: false,
            })
            .expect("a transition");
        let record = journal
            .delivery(NotificationId::new(uuid(9)))
            .expect("a read")
            .expect("the record");
        assert_eq!(record.state, DeliveryState::OutcomeUnknown);
        assert!(record.content.is_none(), "and nothing keeps its request");
        assert_eq!(
            journal.outstanding().expect("a count"),
            1,
            "reconciliation is not complete while the gateway may still deliver it"
        );
    }

    /// The same boundary, for an attempt that never left: there is nothing for anybody to
    /// reconcile, so the record says privacy mode took it back.
    #[test]
    fn a_late_answer_to_an_attempt_that_never_left_is_a_cancellation() {
        let mut journal = journal();
        journal
            .take_events(&consumer(), &[taken(1, 1)], 1)
            .expect("a page");
        journal
            .admit(&delivery(9, event(1), "hook"))
            .expect("admitted");
        let claimed = claim(&mut journal, 9, 2_000);
        journal.fence(1).expect("a fence");
        journal
            .record_attempt(&Transition {
                notification_id: claimed.notification_id,
                attempt: claimed.attempt,
                state: DeliveryState::Retrying,
                started_at_ms: TimestampMs::new(2_000),
                settled_at_ms: Some(TimestampMs::new(2_600)),
                next_attempt_at_ms: Some(TimestampMs::new(3_000)),
                next: crate::push::NextAction::Send,
                detail: Some("the destination could not be reached".to_owned()),
                suppression: None,
                left_this_host: false,
                reported_by_destination: false,
            })
            .expect("a transition");
        let record = journal
            .delivery(NotificationId::new(uuid(9)))
            .expect("a read")
            .expect("the record");
        assert_eq!(record.state, DeliveryState::Cancelled);
        assert_eq!(record.content, None);
        assert_eq!(journal.outstanding().expect("a count"), 0);
    }

    /// The claim validates the destination inside its own transaction and hands it to the sender,
    /// so what is sent goes to the destination that was validated. A configuration edited after
    /// the claim reaches the next claim, which refuses it, and never the message already claimed.
    #[test]
    fn a_claim_carries_the_destination_it_validated_and_a_later_edit_does_not_reach_it() {
        let mut journal = journal();
        journal
            .take_events(&consumer(), &[taken(1, 1)], 1)
            .expect("a page");
        journal
            .admit(&delivery(9, event(1), "hook"))
            .expect("admitted");
        let claimed = claim(&mut journal, 9, 2_000);
        assert_eq!(
            claimed
                .destination
                .as_external()
                .expect("an external destination")
                .endpoint,
            "https://example.invalid/hook",
            "the claim carries the destination it compared, not an identifier to look up later"
        );
        let mut moved = destination("hook");
        moved.destination = Destination::External(ExternalDestination {
            kind: DestinationKind::Webhook,
            endpoint: "https://elsewhere.invalid/hook".to_owned(),
            idempotency: Idempotency::Unsupported,
            credential: None,
        });
        journal.configure_destination(&moved).expect("the edit");
        assert_eq!(
            claimed
                .destination
                .as_external()
                .expect("an external destination")
                .endpoint,
            "https://example.invalid/hook",
            "an address edited after the claim is not where this message may go"
        );
        journal
            .record_attempt(&Transition {
                notification_id: NotificationId::new(uuid(9)),
                attempt: claimed.attempt,
                state: DeliveryState::Retrying,
                started_at_ms: TimestampMs::new(2_000),
                settled_at_ms: Some(TimestampMs::new(2_010)),
                next_attempt_at_ms: Some(TimestampMs::new(3_000)),
                next: crate::push::NextAction::Send,
                detail: Some("nothing was dispatched".to_owned()),
                suppression: None,
                left_this_host: false,
                reported_by_destination: false,
            })
            .expect("a transition");
        assert!(
            matches!(
                journal
                    .claim(NotificationId::new(uuid(9)), 3_000)
                    .expect("a claim"),
                Claim::Settled(DeliveryState::Revoked)
            ),
            "and the next claim refuses the edited destination outright"
        );
    }

    /// A host that was stopped over a notification's expiry finds a queued row nothing will ever
    /// select. The expiry pass settles it, and what it settles it as depends on whether anything
    /// was ever sent.
    #[test]
    fn a_delivery_that_expired_while_nothing_ran_is_settled_by_the_expiry_pass() {
        let mut journal = journal();
        journal
            .take_events(&consumer(), &[taken(1, 1)], 1)
            .expect("a page");
        journal
            .admit(&delivery(9, event(1), "hook"))
            .expect("admitted");
        assert!(
            journal.due(100_000, 10).expect("a read").is_empty(),
            "an expired row is never selected, which is why it needs settling"
        );
        assert_eq!(journal.expire_overdue(100_000).expect("a pass"), 1);
        let record = journal
            .delivery(NotificationId::new(uuid(9)))
            .expect("a read")
            .expect("the record");
        assert_eq!(record.state, DeliveryState::Expired);
        assert_eq!(record.content, None, "nothing left, so nothing is kept");
        assert_eq!(
            journal.expire_overdue(100_000).expect("a second pass"),
            0,
            "a settled row is not settled again"
        );
    }

    /// The other half: a notification the gateway is holding outlives this host's own deadline, so
    /// the expiry this host observed is not an outcome, so the record stays uncertain.
    #[test]
    fn a_dispatched_delivery_that_expired_keeps_its_uncertainty_and_its_request() {
        let mut journal = journal();
        journal
            .configure_destination(&phone())
            .expect("a destination");
        journal
            .take_events(&consumer(), &[taken(1, 1)], 1)
            .expect("a page");
        journal
            .admit(&delivery_for(9, event(1), &phone()))
            .expect("admitted");
        claim(&mut journal, 9, 2_000);
        journal
            .record_attempt(&Transition {
                notification_id: NotificationId::new(uuid(9)),
                attempt: 1,
                state: DeliveryState::Retrying,
                started_at_ms: TimestampMs::new(2_000),
                settled_at_ms: Some(TimestampMs::new(2_010)),
                next_attempt_at_ms: Some(TimestampMs::new(3_000)),
                next: crate::push::NextAction::Receipt,
                detail: Some("the gateway is holding it".to_owned()),
                suppression: None,
                left_this_host: true,
                reported_by_destination: false,
            })
            .expect("a transition");
        assert_eq!(journal.expire_overdue(100_000).expect("a pass"), 1);
        let record = journal
            .delivery(NotificationId::new(uuid(9)))
            .expect("a read")
            .expect("the record");
        assert_eq!(record.state, DeliveryState::OutcomeUnknown);
        assert!(record.content.is_none(), "and the request goes with it");
        assert_eq!(journal.outstanding().expect("a count"), 1);
    }

    /// Section 16 collapses excess notifications into one attention update. An update the gateway
    /// refused is one nobody will ever see, so the window it opened is released whether or not the
    /// request reached the gateway; otherwise every later request would be suppressed into a
    /// notification that does not exist.
    #[test]
    fn a_refused_attention_update_releases_the_window_it_opened() {
        let mut journal = journal();
        journal
            .take_events(&consumer(), &[taken(1, 1)], 1)
            .expect("a page");
        journal
            .admit(&delivery(9, event(1), "hook"))
            .expect("admitted");
        let update = NotificationId::new(uuid(9)).to_string();
        journal
            .record_budget(
                &DestinationId::new("hook").expect("an identifier"),
                &StoredBudget {
                    burst_scaled: 0,
                    sustained_scaled: 0,
                    refilled_at_ms: 1_000,
                    collapse_into: Some(update.clone()),
                    collapse_opened_at_ms: Some(1_000),
                    collapse_count: 3,
                },
            )
            .expect("a budget");
        claim(&mut journal, 9, 2_000);
        assert!(
            journal
                .record_attempt(&Transition {
                    notification_id: NotificationId::new(uuid(9)),
                    attempt: 1,
                    state: DeliveryState::Refused,
                    started_at_ms: TimestampMs::new(2_000),
                    settled_at_ms: Some(TimestampMs::new(2_010)),
                    next_attempt_at_ms: None,
                    next: crate::push::NextAction::None,
                    detail: Some("the provider refused it".to_owned()),
                    suppression: None,
                    // The gateway answered, so the request did reach it.
                    left_this_host: true,
                    reported_by_destination: false,
                })
                .expect("a transition")
        );
        let budget = journal
            .budget(&DestinationId::new("hook").expect("an identifier"))
            .expect("a read")
            .expect("the budget");
        assert_eq!(
            budget.collapse_into, None,
            "the update will never arrive, so nothing may collapse into it"
        );
        assert_eq!(budget.collapse_count, 0);
    }

    /// The other half of the same rule: an update the gateway queued is on its way, and the window
    /// stays open so the five-minute collapse still means one notification.
    #[test]
    fn an_accepted_attention_update_keeps_its_window_open() {
        let mut journal = journal();
        journal
            .take_events(&consumer(), &[taken(1, 1)], 1)
            .expect("a page");
        journal
            .admit(&delivery(9, event(1), "hook"))
            .expect("admitted");
        let update = NotificationId::new(uuid(9)).to_string();
        journal
            .record_budget(
                &DestinationId::new("hook").expect("an identifier"),
                &StoredBudget {
                    burst_scaled: 0,
                    sustained_scaled: 0,
                    refilled_at_ms: 1_000,
                    collapse_into: Some(update.clone()),
                    collapse_opened_at_ms: Some(1_000),
                    collapse_count: 3,
                },
            )
            .expect("a budget");
        claim(&mut journal, 9, 2_000);
        journal
            .record_attempt(&Transition {
                notification_id: NotificationId::new(uuid(9)),
                attempt: 1,
                state: DeliveryState::Accepted,
                started_at_ms: TimestampMs::new(2_000),
                settled_at_ms: Some(TimestampMs::new(2_010)),
                next_attempt_at_ms: None,
                next: crate::push::NextAction::None,
                detail: Some("queued".to_owned()),
                suppression: None,
                left_this_host: true,
                reported_by_destination: false,
            })
            .expect("a transition");
        assert_eq!(
            journal
                .budget(&DestinationId::new("hook").expect("an identifier"))
                .expect("a read")
                .expect("the budget")
                .collapse_into,
            Some(update)
        );
    }

    #[test]
    fn a_settled_transition_takes_the_delivery_out_of_the_outbox_and_keeps_the_record() {
        let mut journal = journal();
        journal
            .take_events(&consumer(), &[taken(1, 1)], 1)
            .expect("a page");
        journal
            .admit(&delivery(9, event(1), "hook"))
            .expect("admitted");
        claim(&mut journal, 9, 2_000);
        journal
            .record_attempt(&Transition {
                notification_id: NotificationId::new(uuid(9)),
                attempt: 1,
                state: DeliveryState::Accepted,
                started_at_ms: TimestampMs::new(2_000),
                settled_at_ms: Some(TimestampMs::new(2_010)),
                next_attempt_at_ms: None,
                next: crate::push::NextAction::None,
                detail: Some("queued".to_owned()),
                suppression: None,
                left_this_host: false,
                reported_by_destination: false,
            })
            .expect("a transition");
        assert!(journal.due(50_000, 10).expect("a read").is_empty());
        let record = journal
            .delivery(NotificationId::new(uuid(9)))
            .expect("a read")
            .expect("the record");
        assert_eq!(record.state, DeliveryState::Accepted);
        assert_eq!(record.content, None, "the bytes go, the record stays");
        assert_eq!(record.detail.as_deref(), Some("queued"));
    }

    #[test]
    fn one_event_produces_one_notification_per_destination_and_no_more() {
        let mut journal = journal();
        journal
            .configure_destination(&destination("second"))
            .expect("a destination");
        journal
            .take_events(&consumer(), &[taken(1, 1)], 1)
            .expect("a page");
        journal
            .admit(&delivery(9, event(1), "hook"))
            .expect("admitted");
        journal
            .admit(&delivery(8, event(1), "second"))
            .expect("admitted");
        let second = journal.admit(&delivery(7, event(1), "hook"));
        assert!(
            second.is_err(),
            "one underlying event and one destination is one notification"
        );
    }

    /// A destination is written only when the question asked once the write lock is held says so:
    /// the question is asked with every other writer of the journal shut out, and a no writes
    /// nothing. The control: a yes writes the record.
    #[test]
    fn a_destination_is_written_only_when_the_question_asked_under_the_write_lock_says_so() {
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join("delivery.sqlite3");
        let mut journal = DeliveryJournal::open(&path).expect("a journal");
        let other = rusqlite::Connection::open(&path).expect("another writer");
        other
            .busy_timeout(std::time::Duration::ZERO)
            .expect("no wait");

        for says in [true, false] {
            let record = destination(if says { "yes" } else { "no" });
            let mut asked = 0;
            let wrote = journal
                .configure_destination_if(&record, || {
                    asked += 1;
                    let shut_out = other.execute_batch("BEGIN IMMEDIATE; ROLLBACK;");
                    assert!(
                        shut_out.is_err(),
                        "another writer cannot begin while the question is asked"
                    );
                    says
                })
                .expect("the write");
            assert_eq!(asked, 1, "the question is asked once");
            assert_eq!(wrote, says);
            assert_eq!(
                journal.destination(&record.id).expect("a read").is_some(),
                says,
                "a destination is recorded only when the question said yes"
            );
        }
        // Nothing is left holding the lock after a no.
        other
            .execute_batch("BEGIN IMMEDIATE; ROLLBACK;")
            .expect("the write lock is free");
    }

    /// A new collapse secret is 256 bits from the random source: over 64 journals every bit of it
    /// is set in some and clear in others. A secret built from two version-four identifiers fixes
    /// twelve of its bits, the identifiers' version and variant, and fails here; a fair source
    /// leaves a bit fixed in 64 draws with a chance of 2^-63.
    #[test]
    fn a_new_collapse_secret_takes_all_256_bits_from_the_random_source() {
        let mut ever_set = [0u8; 32];
        let mut ever_clear = [0xffu8; 32];
        for _ in 0..64 {
            let mut journal = DeliveryJournal::in_memory().expect("a journal");
            let secret = journal.collapse_secret().expect("a secret");
            for (index, byte) in secret.iter().enumerate() {
                ever_set[index] |= byte;
                ever_clear[index] &= byte;
            }
        }
        assert_eq!(ever_set, [0xff; 32], "a bit that was never set");
        assert_eq!(ever_clear, [0; 32], "a bit that was never clear");
    }

    #[test]
    fn a_reopened_journal_keeps_its_budgets_and_its_state() {
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join("delivery.sqlite3");
        let secret = {
            let mut journal = DeliveryJournal::open(&path).expect("a journal");
            journal
                .register_consumer(&consumer(), 1)
                .expect("registration");
            journal
                .configure_destination(&destination("hook"))
                .expect("a destination");
            journal
                .take_events(&consumer(), &[taken(1, 4)], 4)
                .expect("a page");
            journal
                .admit(&delivery(9, event(1), "hook"))
                .expect("admitted");
            journal
                .record_budget(
                    &DestinationId::new("hook").expect("an identifier"),
                    &StoredBudget {
                        burst_scaled: 17,
                        sustained_scaled: 42,
                        refilled_at_ms: 9_000,
                        collapse_into: None,
                        collapse_opened_at_ms: None,
                        collapse_count: 0,
                    },
                )
                .expect("a budget");
            journal.collapse_secret().expect("a secret")
        };
        let mut reopened = DeliveryJournal::open(&path).expect("a journal");
        assert_eq!(
            reopened
                .consumer_cursor(&consumer())
                .expect("a read")
                .expect("a consumer")
                .cursor,
            4
        );
        assert_eq!(reopened.due(50_000, 10).expect("a read").len(), 1);
        assert_eq!(
            reopened
                .budget(&DestinationId::new("hook").expect("an identifier"))
                .expect("a read")
                .expect("a budget")
                .burst_scaled,
            17
        );
        assert_eq!(
            reopened.collapse_secret().expect("a secret"),
            secret,
            "the collapse secret outlives the process that made it"
        );
    }

    #[test]
    fn an_event_carries_the_notice_it_was_taken_with_until_something_is_produced_from_it() {
        let mut journal = journal();
        journal
            .take_events(&consumer(), &[taken(1, 7)], 7)
            .expect("a page");
        let pending = journal.pending_events(0, 10).expect("a read");
        assert_eq!(pending.len(), 1, "the event is waiting to be produced from");
        assert_eq!(pending[0].notice, b"a notice");
        journal
            .produce(&event(1), &[delivery(9, event(1), "hook")], &[], &[])
            .expect("produced");
        assert!(
            journal.pending_events(0, 10).expect("a read").is_empty(),
            "an event that has been produced from is no longer pending"
        );
    }

    #[test]
    fn producing_from_one_event_twice_writes_nothing_the_second_time() {
        let mut journal = journal();
        journal
            .take_events(&consumer(), &[taken(1, 7)], 7)
            .expect("a page");
        assert!(
            journal
                .produce(&event(1), &[delivery(9, event(1), "hook")], &[], &[])
                .expect("produced")
        );
        assert!(
            !journal
                .produce(&event(1), &[delivery(8, event(1), "hook")], &[], &[])
                .expect("a second pass"),
            "the event's own flag is what makes producing idempotent"
        );
        assert_eq!(journal.deliveries().expect("a read").len(), 1);
    }

    #[test]
    fn producing_writes_the_notifications_and_what_they_spent_together() {
        let mut journal = journal();
        journal
            .take_events(&consumer(), &[taken(1, 7)], 7)
            .expect("a page");
        let spent = StoredBudget {
            burst_scaled: 11,
            sustained_scaled: 22,
            refilled_at_ms: 1_000,
            collapse_into: None,
            collapse_opened_at_ms: None,
            collapse_count: 0,
        };
        journal
            .produce(
                &event(1),
                &[delivery(9, event(1), "hook")],
                &[(DestinationId::new("hook").expect("an identifier"), spent)],
                &[],
            )
            .expect("produced");
        assert_eq!(
            journal
                .budget(&DestinationId::new("hook").expect("an identifier"))
                .expect("a read")
                .expect("an allowance")
                .burst_scaled,
            11
        );
    }

    #[test]
    fn a_refused_notification_leaves_the_allowance_unspent_and_the_event_unproduced() {
        let mut journal = journal();
        journal
            .take_events(&consumer(), &[taken(1, 7)], 7)
            .expect("a page");
        let mut unknown = delivery(9, event(1), "nowhere");
        unknown.destination_id = DestinationId::new("nowhere").expect("an identifier");
        let spent = StoredBudget {
            burst_scaled: 11,
            sustained_scaled: 22,
            refilled_at_ms: 1_000,
            collapse_into: None,
            collapse_opened_at_ms: None,
            collapse_count: 0,
        };
        assert!(
            journal
                .produce(
                    &event(1),
                    &[unknown],
                    &[(DestinationId::new("hook").expect("an identifier"), spent)],
                    &[],
                )
                .is_err()
        );
        assert_eq!(
            journal
                .budget(&DestinationId::new("hook").expect("an identifier"))
                .expect("a read"),
            None,
            "nothing was charged for a notification nobody admitted"
        );
        assert_eq!(
            journal.pending_events(0, 10).expect("a read").len(),
            1,
            "the event is still waiting, so the recovery pass produces from it"
        );
    }

    #[test]
    fn nothing_is_admitted_while_the_outbox_is_fenced() {
        let mut journal = journal();
        journal
            .take_events(&consumer(), &[taken(1, 7)], 7)
            .expect("a page");
        journal.fence(1).expect("a fence");
        let mut record = delivery(9, event(1), "hook");
        record.privacy_generation = 1;
        assert!(
            matches!(journal.admit(&record), Err(DeliveryError::Fenced)),
            "the fence is read inside the admission transaction, not before it"
        );
    }

    #[test]
    fn a_record_from_an_earlier_generation_is_neither_admitted_nor_dispatched() {
        let mut journal = journal();
        journal
            .take_events(&consumer(), &[taken(1, 7), taken(2, 8)], 8)
            .expect("a page");
        journal
            .admit(&delivery(9, event(1), "hook"))
            .expect("admitted");
        // Privacy mode opens a generation and is then turned off again.
        journal.fence(1).expect("a fence");
        journal.lift_fence(1).expect("the fence lifts");
        assert!(
            journal.due(50_000, 10).expect("a read").is_empty(),
            "content admitted before the boundary is not offered after it"
        );
        assert!(
            matches!(
                journal.admit(&delivery(8, event(2), "hook")),
                Err(DeliveryError::LateResult {
                    produced_under: 0,
                    in_force: 1
                })
            ),
            "a producer that still holds the old generation is refused"
        );
    }

    #[test]
    fn an_installation_may_only_have_one_configured_destination() {
        let mut journal = journal();
        let device = kr_crypto::keys::NotificationPreviewKeyPair::generate().expect("a keypair");
        let id1 = DestinationId::new("phone-1").expect("an identifier");
        let id2 = DestinationId::new("phone-2").expect("an identifier");
        let installation = InstallationId::new(uuid(5));
        journal
            .configure_destination(&DestinationRecord {
                id: id1,
                destination: Destination::Push(Box::new(PushDestination {
                    installation_id: installation,
                    sender_record_id: PushSenderRecordId::new(uuid(6)),
                    preview_keys: PreviewKeys::only(*device.public(), 1),
                    previews_enabled: true,
                    mailbox_key: None,
                })),
                rule: Some(DeliveryRule {
                    name: "anything".to_owned(),
                    grant_id: None,
                }),
                enabled: true,
                configured_at_ms: TimestampMs::new(1),
            })
            .expect("first destination configured");

        let err = journal
            .configure_destination(&DestinationRecord {
                id: id2,
                destination: Destination::Push(Box::new(PushDestination {
                    installation_id: installation,
                    sender_record_id: PushSenderRecordId::new(uuid(7)),
                    preview_keys: PreviewKeys::only(*device.public(), 1),
                    previews_enabled: true,
                    mailbox_key: None,
                })),
                rule: Some(DeliveryRule {
                    name: "anything".to_owned(),
                    grant_id: None,
                }),
                enabled: true,
                configured_at_ms: TimestampMs::new(1),
            })
            .expect_err("second destination for same installation must be refused");
        assert!(
            err.to_string()
                .contains("only have one configured destination")
        );
    }

    /// Section 16's burst and hourly limits are per destination **installation**, so the spent
    /// allowance belongs to the installation rather than to the row that names it. Configuring
    /// the same device under another destination identifier is not twenty more notifications.
    #[test]
    fn a_reconfigured_installation_keeps_the_allowance_it_has_already_spent() {
        let mut journal = journal();
        let device = kr_crypto::keys::NotificationPreviewKeyPair::generate().expect("a keypair");
        let installation = InstallationId::new(uuid(5));
        let phone = |id: &str| DestinationRecord {
            id: DestinationId::new(id).expect("an identifier"),
            destination: Destination::Push(Box::new(PushDestination {
                installation_id: installation,
                sender_record_id: PushSenderRecordId::new(uuid(6)),
                preview_keys: PreviewKeys::only(*device.public(), 1),
                previews_enabled: true,
                mailbox_key: None,
            })),
            rule: Some(DeliveryRule {
                name: "anything".to_owned(),
                grant_id: None,
            }),
            enabled: true,
            configured_at_ms: TimestampMs::new(1),
        };
        let first = phone("phone-1");
        journal
            .configure_destination(&first)
            .expect("a destination");
        journal
            .record_budget(
                &first.id,
                &StoredBudget {
                    burst_scaled: 19_000,
                    sustained_scaled: 41_000,
                    refilled_at_ms: 1_000,
                    collapse_into: None,
                    collapse_opened_at_ms: None,
                    collapse_count: 0,
                },
            )
            .expect("a budget");
        // The device is configured again under another destination identifier, and the first row
        // is pointed at another installation so the one-destination rule is not what is being
        // tested here.
        let mut moved = phone("phone-1");
        if let Destination::Push(push) = &mut moved.destination {
            push.installation_id = InstallationId::new(uuid(9));
        }
        journal
            .configure_destination(&moved)
            .expect("the first row moves");
        let second = phone("phone-2");
        journal
            .configure_destination(&second)
            .expect("a second destination");
        let carried = journal
            .budget(&second.id)
            .expect("a read")
            .expect("the installation's own allowance");
        assert_eq!(carried.burst_scaled, 19_000);
        assert_eq!(carried.sustained_scaled, 41_000);
        assert_eq!(
            journal
                .budget(&moved.id)
                .expect("a read")
                .map(|budget| budget.burst_scaled),
            None,
            "and the installation it was moved to has spent nothing"
        );
    }

    #[test]
    fn two_stores_of_one_source_keep_separate_cursors() {
        let mut journal = journal();
        let first = EventSource::Attention.consumer("session-1");
        let second = EventSource::Attention.consumer("session-2");
        journal.register_consumer(&first, 1).expect("registration");
        journal.register_consumer(&second, 1).expect("registration");
        journal
            .take_events(&first, &[taken(1, 100)], 100)
            .expect("a page");
        assert_eq!(
            journal
                .consumer_cursor(&second)
                .expect("a read")
                .expect("a consumer")
                .cursor,
            0,
            "one worker's position is not another worker's"
        );
    }

    #[test]
    fn a_retired_preview_key_is_dropped_once_its_notifications_have_expired() {
        let mut journal = journal();
        let device = kr_crypto::keys::NotificationPreviewKeyPair::generate().expect("a keypair");
        let replaced = kr_crypto::keys::NotificationPreviewKeyPair::generate().expect("a keypair");
        let id = DestinationId::new("phone").expect("an identifier");
        journal
            .configure_destination(&DestinationRecord {
                id: id.clone(),
                destination: Destination::Push(Box::new(PushDestination {
                    installation_id: InstallationId::new(uuid(5)),
                    sender_record_id: PushSenderRecordId::new(uuid(6)),
                    preview_keys: PreviewKeys::only(*replaced.public(), 1).rotated(
                        *device.public(),
                        2,
                        Some(TimestampMs::new(9_000)),
                    ),
                    previews_enabled: true,
                    mailbox_key: None,
                })),
                rule: Some(DeliveryRule {
                    name: "anything".to_owned(),
                    grant_id: None,
                }),
                enabled: true,
                configured_at_ms: TimestampMs::new(1),
            })
            .expect("a destination");
        assert_eq!(
            journal.forget_expired_preview_keys(8_999).expect("a pass"),
            0
        );
        assert!(
            journal
                .destination(&id)
                .expect("a read")
                .expect("a record")
                .as_push()
                .expect("a push destination")
                .preview_keys
                .previous
                .is_some()
        );
        assert_eq!(
            journal.forget_expired_preview_keys(9_000).expect("a pass"),
            1
        );
        assert!(
            journal
                .destination(&id)
                .expect("a read")
                .expect("a record")
                .as_push()
                .expect("a push destination")
                .preview_keys
                .previous
                .is_none(),
            "the bound is enforced rather than trusted"
        );
    }

    #[test]
    fn a_store_that_has_lost_a_table_is_refused_rather_than_recreated() {
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join("delivery.sqlite3");
        {
            let mut journal = DeliveryJournal::open(&path).expect("a journal");
            journal
                .register_consumer(&consumer(), 1)
                .expect("registration");
        }
        let connection = rusqlite::Connection::open(&path).expect("a connection");
        connection
            .execute_batch("DROP TABLE delivery_outbox;")
            .expect("a table goes missing");
        drop(connection);
        assert!(
            matches!(
                DeliveryJournal::open(&path),
                Err(DeliveryError::JournalUnreadable(_))
            ),
            "an empty outbox says the opposite of what is true"
        );
    }

    #[test]
    fn a_store_that_has_lost_its_privacy_row_is_refused() {
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join("delivery.sqlite3");
        drop(DeliveryJournal::open(&path).expect("a journal"));
        let connection = rusqlite::Connection::open(&path).expect("a connection");
        connection
            .execute_batch("DELETE FROM delivery_privacy;")
            .expect("the row goes missing");
        drop(connection);
        assert!(matches!(
            DeliveryJournal::open(&path),
            Err(DeliveryError::JournalUnreadable(_))
        ));
    }

    #[test]
    fn a_fenced_outbox_offers_nothing_and_says_what_it_was_holding() {
        let mut journal = journal();
        journal
            .take_events(&consumer(), &[taken(1, 1)], 1)
            .expect("a page");
        journal
            .admit(&delivery(9, event(1), "hook"))
            .expect("admitted");
        let (queues, items) = journal.fence(1).expect("a fence");
        assert_eq!((queues, items), (1, 1));
        assert!(
            journal.due(50_000, 10).expect("a read").is_empty(),
            "the fence stops the queue rather than the caller remembering to ask"
        );
    }

    /// A settled record holds no request, and the table itself refuses one: a write that would
    /// leave request bytes behind a settlement fails rather than keeping plaintext nobody will
    /// send.
    #[test]
    fn the_table_refuses_a_request_on_a_settled_record() {
        let mut journal = journal();
        journal
            .take_events(&consumer(), &[taken(1, 1)], 1)
            .expect("a page");
        journal
            .admit(&delivery(9, event(1), "hook"))
            .expect("admitted");
        claim(&mut journal, 9, 2_000);
        journal
            .record_attempt(&Transition {
                notification_id: NotificationId::new(uuid(9)),
                attempt: 1,
                state: DeliveryState::Accepted,
                started_at_ms: TimestampMs::new(2_000),
                settled_at_ms: Some(TimestampMs::new(2_010)),
                next_attempt_at_ms: None,
                next: crate::push::NextAction::None,
                detail: Some("delivered".to_owned()),
                suppression: None,
                left_this_host: true,
                reported_by_destination: true,
            })
            .expect("a transition");
        assert!(
            journal
                .delivery(NotificationId::new(uuid(9)))
                .expect("a read")
                .expect("the record")
                .content
                .is_none()
        );
        assert!(
            journal
                .connection
                .execute(
                    "UPDATE delivery_notifications SET content = x'7b7d'
                      WHERE notification_id = ?1",
                    params![NotificationId::new(uuid(9)).to_string()],
                )
                .is_err(),
            "a request cannot be put back on a settled record"
        );
        journal
            .take_events(&consumer(), &[taken(2, 2)], 2)
            .expect("a page");
        assert!(
            journal
                .admit(&DeliveryRecord {
                    state: DeliveryState::Collapsed,
                    ..delivery(10, event(2), "hook")
                })
                .is_err(),
            "nor admitted with one"
        );
    }

    /// Privacy mode's cancellation settles every record still waiting for an attempt the way any
    /// settlement does: each loses its request and its outbox row, whether it was taken back, is a
    /// notification the gateway may still hold, or is an external message that may have arrived.
    #[test]
    fn privacy_cancellation_takes_every_request_and_every_outbox_row() {
        let mut journal = journal();
        let phone = phone();
        journal
            .configure_destination(&phone)
            .expect("a destination");
        for byte in 1..=3 {
            journal
                .take_events(
                    &consumer(),
                    &[taken(byte, u64::from(byte))],
                    u64::from(byte),
                )
                .expect("a page");
        }
        // A notification the gateway is holding and retrying the provider for.
        journal
            .admit(&delivery_for(9, event(1), &phone))
            .expect("admitted");
        claim(&mut journal, 9, 2_000);
        journal
            .record_attempt(&Transition {
                notification_id: NotificationId::new(uuid(9)),
                attempt: 1,
                state: DeliveryState::Retrying,
                started_at_ms: TimestampMs::new(2_000),
                settled_at_ms: Some(TimestampMs::new(2_010)),
                next_attempt_at_ms: Some(TimestampMs::new(9_000)),
                next: crate::push::NextAction::Receipt,
                detail: Some("the gateway is holding it".to_owned()),
                suppression: None,
                left_this_host: true,
                reported_by_destination: true,
            })
            .expect("a transition");
        // An external message whose first attempt may have arrived and which a destination that
        // deduplicates by identifier lets this host present again.
        journal
            .admit(&delivery(10, event(2), "hook"))
            .expect("admitted");
        claim(&mut journal, 10, 2_000);
        journal
            .record_attempt(&Transition {
                notification_id: NotificationId::new(uuid(10)),
                attempt: 1,
                state: DeliveryState::Retrying,
                started_at_ms: TimestampMs::new(2_000),
                settled_at_ms: Some(TimestampMs::new(2_010)),
                next_attempt_at_ms: Some(TimestampMs::new(9_000)),
                next: crate::push::NextAction::Send,
                detail: Some("the outcome is unknown and the identifier deduplicates".to_owned()),
                suppression: None,
                left_this_host: true,
                reported_by_destination: false,
            })
            .expect("a transition");
        // And one nothing has sent.
        journal
            .admit(&delivery(11, event(3), "hook"))
            .expect("admitted");
        let held = |journal: &DeliveryJournal, byte: u8| {
            journal
                .delivery(NotificationId::new(uuid(byte)))
                .expect("a read")
                .expect("the record")
        };
        assert!(
            held(&journal, 9).content.is_none(),
            "a notification whose next step is a status question holds no request"
        );
        assert!(
            held(&journal, 10).content.is_some(),
            "one that will be presented again does"
        );

        journal.fence(1).expect("a fence");
        let (cancelled, left) = journal.cancel_undispatched(3_000).expect("a cancellation");
        assert_eq!((cancelled, left), (1, 2));
        assert_eq!(held(&journal, 9).state, DeliveryState::OutcomeUnknown);
        assert_eq!(held(&journal, 10).state, DeliveryState::DuplicateUncertain);
        assert_eq!(held(&journal, 11).state, DeliveryState::Cancelled);
        for byte in [9, 10, 11] {
            assert!(
                held(&journal, byte).content.is_none(),
                "record {byte} keeps nothing"
            );
        }
        let queued: i64 = journal
            .connection
            .query_row("SELECT COUNT(*) FROM delivery_outbox", [], |row| row.get(0))
            .expect("a count");
        assert_eq!(queued, 0, "no settled record keeps an outbox row");
        assert_eq!(journal.outstanding().expect("a count"), 1);
    }

    /// A journal another schema version wrote is refused at open, whichever version it was.
    #[test]
    fn a_journal_written_under_another_schema_version_is_refused() {
        for version in [OLDEST_SCHEMA_VERSION - 1, SCHEMA_VERSION + 1] {
            let directory = tempfile::tempdir().expect("a directory");
            let path = directory.path().join("delivery.sqlite3");
            drop(DeliveryJournal::open(&path).expect("a journal"));
            let connection = rusqlite::Connection::open(&path).expect("a connection");
            connection
                .execute("UPDATE delivery_schema SET version = ?1", params![version])
                .expect("the version changes");
            drop(connection);
            assert!(
                matches!(
                    DeliveryJournal::open(&path),
                    Err(DeliveryError::JournalUnreadable(_))
                ),
                "version {version} is refused"
            );
        }
    }

    /// A credential replaced under a configured destination is a new binding: what was admitted
    /// while the old one was in force is not claimed for the new one.
    #[test]
    fn a_replaced_credential_is_a_new_binding() {
        let mut journal = journal();
        let slack = DestinationRecord {
            id: DestinationId::new("team").expect("an identifier"),
            destination: Destination::External(ExternalDestination {
                kind: DestinationKind::Slack,
                endpoint: "#alerts".to_owned(),
                idempotency: Idempotency::Unsupported,
                credential: Some(CredentialStamp::fresh()),
            }),
            ..destination("team")
        };
        journal
            .configure_destination(&slack)
            .expect("a destination");
        journal
            .take_events(&consumer(), &[taken(1, 1)], 1)
            .expect("a page");
        journal
            .admit(&delivery_for(1, event(1), &slack))
            .expect("admitted");
        assert_eq!(
            journal
                .set_destination_credential(
                    &slack.id,
                    DestinationKind::Telegram,
                    &CredentialStamp::fresh()
                )
                .expect("a write"),
            None,
            "a credential of another kind changes nothing"
        );
        let replaced = journal
            .set_destination_credential(
                &slack.id,
                DestinationKind::Slack,
                &CredentialStamp::fresh(),
            )
            .expect("a write")
            .expect("the destination is configured");
        assert_ne!(replaced.binding_digest(), slack.binding_digest());
        assert!(
            matches!(
                journal
                    .claim(NotificationId::new(uuid(1)), 2_000)
                    .expect("a claim"),
                Claim::Settled(_)
            ),
            "what the old credential was admitted for is not sent with the new one"
        );
    }

    /// Removing a destination takes back what was queued for it at once, keeps its name for what
    /// already went, and forgets a destination nothing names.
    #[test]
    fn removing_a_destination_takes_back_its_queue_and_keeps_only_what_names_it() {
        let mut journal = journal();
        let unnamed = destination("unused");
        journal
            .configure_destination(&unnamed)
            .expect("a destination");
        journal
            .take_events(&consumer(), &[taken(1, 1), taken(2, 2), taken(3, 3)], 3)
            .expect("a page");
        for byte in [1, 2, 3] {
            journal
                .admit(&delivery(byte, event(byte), "hook"))
                .expect("admitted");
        }
        // The second went once and waits to be presented again; the third is on the wire.
        claim(&mut journal, 2, 2_000);
        journal
            .record_attempt(&Transition {
                notification_id: NotificationId::new(uuid(2)),
                attempt: 1,
                state: DeliveryState::Retrying,
                started_at_ms: TimestampMs::new(2_000),
                settled_at_ms: Some(TimestampMs::new(2_000)),
                next_attempt_at_ms: Some(TimestampMs::new(60_000)),
                next: crate::push::NextAction::Send,
                detail: Some("the destination answered 503".to_owned()),
                suppression: None,
                left_this_host: true,
                reported_by_destination: false,
            })
            .expect("a transition");
        claim(&mut journal, 3, 2_000);

        let hook = DestinationId::new("hook").expect("an identifier");
        let removal = journal.remove_destination(&hook, 3_000).expect("a removal");
        assert_eq!(
            removal,
            DestinationRemoval {
                found: true,
                revoked: 1,
                unresolved: 1,
                fenced: 1,
                kept_as_history: true,
            }
        );
        let state = |journal: &DeliveryJournal, byte: u8| {
            journal
                .delivery(NotificationId::new(uuid(byte)))
                .expect("a read")
                .expect("a record")
        };
        assert_eq!(state(&journal, 1).state, DeliveryState::Revoked);
        assert!(state(&journal, 1).content.is_none(), "its bytes went");
        assert_eq!(
            state(&journal, 2).state,
            DeliveryState::DuplicateUncertain,
            "an earlier attempt reached the destination"
        );
        assert_eq!(
            state(&journal, 3).state,
            DeliveryState::InFlight,
            "the attempt on the wire is its pass's"
        );
        let kept = journal
            .destination(&hook)
            .expect("a read")
            .expect("the name of what was sent stays");
        assert!(!kept.enabled);
        assert_eq!(kept.rule, None);
        let queued: i64 = journal
            .connection
            .query_row(
                "SELECT COUNT(*) FROM delivery_outbox WHERE notification_id IN (?1, ?2)",
                params![uuid(1).to_string(), uuid(2).to_string()],
                |row| row.get(0),
            )
            .expect("a count");
        assert_eq!(queued, 0, "nothing of it waits to be sent");

        // The attempt that was on the wire answers late and asks to be tried again, and the
        // owner configures the identical destination before the next pass. Its answer is
        // recorded, and it is still never sent again.
        journal
            .record_attempt(&Transition {
                notification_id: NotificationId::new(uuid(3)),
                attempt: 1,
                state: DeliveryState::Retrying,
                started_at_ms: TimestampMs::new(2_000),
                settled_at_ms: Some(TimestampMs::new(4_000)),
                next_attempt_at_ms: Some(TimestampMs::new(5_000)),
                next: crate::push::NextAction::Send,
                detail: Some("the destination answered 503".to_owned()),
                suppression: None,
                left_this_host: true,
                reported_by_destination: false,
            })
            .expect("the late answer is recorded");
        journal
            .configure_destination(&destination("hook"))
            .expect("the identical destination again");
        assert!(
            matches!(
                journal
                    .claim(NotificationId::new(uuid(3)), 6_000)
                    .expect("a claim"),
                Claim::Settled(DeliveryState::DuplicateUncertain)
            ),
            "a removed destination's attempt is never followed by another"
        );

        let unused = journal
            .remove_destination(&unnamed.id, 3_000)
            .expect("a removal");
        assert!(unused.found && !unused.kept_as_history);
        assert_eq!(journal.destination(&unnamed.id).expect("a read"), None);
        assert_eq!(
            journal
                .remove_destination(&unnamed.id, 3_000)
                .expect("a removal"),
            DestinationRemoval::default(),
            "removing it again finds nothing"
        );
    }

    /// What a removal settles is classified by the kind each notification was admitted for, not
    /// by what the identifier is configured as when it is removed: a webhook's message a retry was
    /// waiting on stays marked uncertain even when the identifier now names a paired device, and a
    /// paired device's notification stays an outcome its gateway can still be asked about even when
    /// the identifier now names a webhook.
    #[test]
    fn a_removal_classifies_each_notification_by_the_kind_it_was_admitted_for() {
        fn dispatched_and_waiting(journal: &mut DeliveryJournal, byte: u8) {
            claim(journal, byte, 2_000);
            journal
                .record_attempt(&Transition {
                    notification_id: NotificationId::new(uuid(byte)),
                    attempt: 1,
                    state: DeliveryState::Retrying,
                    started_at_ms: TimestampMs::new(2_000),
                    settled_at_ms: Some(TimestampMs::new(2_000)),
                    next_attempt_at_ms: Some(TimestampMs::new(60_000)),
                    next: crate::push::NextAction::Send,
                    detail: Some("an answer that asks for another attempt".to_owned()),
                    suppression: None,
                    left_this_host: true,
                    reported_by_destination: false,
                })
                .expect("a transition");
        }

        // A webhook's message, and then a paired device under the same identifier.
        let mut first = journal();
        first
            .take_events(&consumer(), &[taken(1, 1)], 1)
            .expect("a page");
        first
            .admit(&delivery(1, event(1), "hook"))
            .expect("admitted");
        dispatched_and_waiting(&mut first, 1);
        let device = DestinationRecord {
            id: DestinationId::new("hook").expect("an identifier"),
            ..phone()
        };
        first
            .configure_destination(&device)
            .expect("the identifier now names a device");
        first
            .remove_destination(&device.id, 3_000)
            .expect("a removal");
        assert_eq!(
            first
                .delivery(NotificationId::new(uuid(1)))
                .expect("a read")
                .expect("a record")
                .state,
            DeliveryState::DuplicateUncertain,
            "a webhook's message has no gateway to ask"
        );

        // A paired device's notification, and then a webhook under the same identifier.
        let mut second = journal();
        let phone = phone();
        second.configure_destination(&phone).expect("a device");
        second
            .take_events(&consumer(), &[taken(2, 2)], 2)
            .expect("a page");
        second
            .admit(&delivery_for(2, event(2), &phone))
            .expect("admitted");
        dispatched_and_waiting(&mut second, 2);
        second
            .configure_destination(&DestinationRecord {
                id: phone.id.clone(),
                ..destination("hook")
            })
            .expect("the identifier now names a webhook");
        second
            .remove_destination(&phone.id, 3_000)
            .expect("a removal");
        assert_eq!(
            second
                .delivery(NotificationId::new(uuid(2)))
                .expect("a read")
                .expect("a record")
                .state,
            DeliveryState::OutcomeUnknown,
            "a device's notification can still be asked about at its gateway"
        );
    }

    /// An unknown outcome considered and left unresolved waits its turn, so the next one gets its,
    /// and no record leaves the schedule for its age.
    #[test]
    fn a_question_that_found_nothing_waits_and_lets_the_next_record_through() {
        let mut journal = journal();
        let phone = phone();
        journal
            .configure_destination(&phone)
            .expect("a destination");
        let now = 40 * 24 * 60 * 60 * 1000;
        for (byte, admitted_at_ms) in [
            (9, now - 60_000),
            (10, now - 30_000),
            (11, now - 31 * 24 * 60 * 60 * 1000),
        ] {
            journal
                .take_events(
                    &consumer(),
                    &[taken(byte, u64::from(byte))],
                    u64::from(byte),
                )
                .expect("a page");
            journal
                .admit(&DeliveryRecord {
                    admitted_at_ms: TimestampMs::new(admitted_at_ms),
                    expires_at_ms: TimestampMs::new(admitted_at_ms + 1_000),
                    ..delivery_for(byte, event(byte), &phone)
                })
                .expect("admitted");
            claim(&mut journal, byte, admitted_at_ms);
            journal
                .record_attempt(&Transition {
                    notification_id: NotificationId::new(uuid(byte)),
                    attempt: 1,
                    state: DeliveryState::OutcomeUnknown,
                    started_at_ms: TimestampMs::new(admitted_at_ms),
                    settled_at_ms: Some(TimestampMs::new(admitted_at_ms)),
                    next_attempt_at_ms: None,
                    next: crate::push::NextAction::None,
                    detail: Some("the connection was reset".to_owned()),
                    suppression: None,
                    left_this_host: true,
                    reported_by_destination: false,
                })
                .expect("a transition");
        }
        let offered = |journal: &DeliveryJournal, at: u64| -> Vec<NotificationId> {
            journal
                .unknown_due(at, 10)
                .expect("a read")
                .into_iter()
                .map(|record| record.notification_id)
                .collect()
        };
        assert_eq!(
            offered(&journal, now),
            vec![
                NotificationId::new(uuid(11)),
                NotificationId::new(uuid(9)),
                NotificationId::new(uuid(10))
            ],
            "the oldest first, however old: the gateway's retention runs from its own decision"
        );
        journal
            .note_question(NotificationId::new(uuid(11)), now)
            .expect("noted");
        journal
            .note_question(NotificationId::new(uuid(9)), now)
            .expect("noted");
        assert_eq!(
            journal.unknown_due(now, 1).expect("a read")[0].notification_id,
            NotificationId::new(uuid(10)),
            "the record that found nothing waits, and the next one is asked"
        );
        let wait = crate::push::question_backoff_ms(1);
        assert_eq!(
            offered(&journal, now + wait - 1),
            vec![NotificationId::new(uuid(10))]
        );
        assert_eq!(
            offered(&journal, now + wait),
            vec![
                NotificationId::new(uuid(10)),
                NotificationId::new(uuid(11)),
                NotificationId::new(uuid(9))
            ],
            "once their wait is over they are offered again, behind the one never asked"
        );
        assert!(
            crate::push::question_backoff_ms(2) > wait,
            "the wait doubles"
        );
        assert_eq!(
            crate::push::question_backoff_ms(u64::MAX),
            crate::push::MAX_QUESTION_BACKOFF_MS
        );
    }

    /// Admits one delivery to `destination` at `at`, claims it and settles it as an outcome nobody
    /// knows, the way a send whose connection was reset leaves it.
    fn unknown_outcome(
        journal: &mut DeliveryJournal,
        destination: &DestinationRecord,
        byte: u8,
        at: u64,
    ) {
        journal
            .take_events(
                &consumer(),
                &[taken(byte, u64::from(byte))],
                u64::from(byte),
            )
            .expect("a page");
        journal
            .admit(&DeliveryRecord {
                admitted_at_ms: TimestampMs::new(at),
                expires_at_ms: TimestampMs::new(at + 1_000),
                ..delivery_for(byte, event(byte), destination)
            })
            .expect("admitted");
        claim(journal, byte, at);
        journal
            .record_attempt(&Transition {
                notification_id: NotificationId::new(uuid(byte)),
                attempt: 1,
                state: DeliveryState::OutcomeUnknown,
                started_at_ms: TimestampMs::new(at),
                settled_at_ms: Some(TimestampMs::new(at)),
                next_attempt_at_ms: None,
                next: crate::push::NextAction::None,
                detail: Some("the connection was reset".to_owned()),
                suppression: None,
                left_this_host: true,
                reported_by_destination: false,
            })
            .expect("a transition");
    }

    /// An unknown outcome whose repeat question fell due keeps its turn while newer outcomes keep
    /// becoming unknown: first questions and repeat ones wait on one timeline, from the moment
    /// each fell due, so more new records every sweep than a sweep asks about never push it back.
    #[test]
    fn a_repeat_question_is_not_held_back_by_outcomes_that_became_unknown_after_it() {
        let mut journal = journal();
        let phone = phone();
        journal
            .configure_destination(&phone)
            .expect("a destination");
        unknown_outcome(&mut journal, &phone, 1, 1_000);
        // Asked about and left unresolved: its next question falls due five minutes later.
        journal
            .note_question(NotificationId::new(uuid(1)), 2_000)
            .expect("noted");
        let repeat_due = 2_000 + crate::push::question_backoff_ms(1);
        let mut byte = 2;
        for round in 0..3 {
            // Twenty-five more outcomes become unknown after it fell due, every five minutes:
            // as many as a sweep of twenty-five asks about.
            let at = repeat_due + 1 + round * 5 * 60 * 1000;
            for _ in 0..25 {
                unknown_outcome(&mut journal, &phone, byte, at);
                byte += 1;
            }
            let offered = journal.unknown_due(at + 1_000, 25).expect("a read");
            assert_eq!(offered.len(), 25);
            assert_eq!(
                offered[0].notification_id,
                NotificationId::new(uuid(1)),
                "the repeat question that fell due first is offered first"
            );
        }
    }

    /// A clock set back after an outcome became unknown does not delay its first question: the
    /// record is offered at once, while a record already asked about still waits its backoff.
    #[test]
    fn a_first_question_is_offered_at_once_when_the_clock_is_behind_its_admission() {
        let mut journal = journal();
        let phone = phone();
        journal
            .configure_destination(&phone)
            .expect("a destination");
        unknown_outcome(&mut journal, &phone, 1, 1_000);
        journal
            .note_question(NotificationId::new(uuid(1)), 2_000)
            .expect("noted");
        let repeat_due = 2_000 + crate::push::question_backoff_ms(1);
        // Admitted an hour ahead of the clock this sweep reads: the host's clock has since been
        // set back.
        let admitted_ahead = 3_601_000;
        unknown_outcome(&mut journal, &phone, 2, admitted_ahead);
        let offered = |at: u64| -> Vec<NotificationId> {
            journal
                .unknown_due(at, 10)
                .expect("a read")
                .into_iter()
                .map(|record| record.notification_id)
                .collect()
        };
        assert_eq!(
            offered(3_000),
            vec![NotificationId::new(uuid(2))],
            "the record never asked about is due at once, and the one asked about still waits"
        );
        assert_eq!(
            offered(repeat_due - 1),
            vec![NotificationId::new(uuid(2))],
            "the backoff holds until it has run"
        );
        assert_eq!(
            offered(repeat_due),
            vec![NotificationId::new(uuid(1)), NotificationId::new(uuid(2))],
            "once both are due they take their turns by when each fell due"
        );
    }

    /// Sends and status questions are selected apart, each with its own bound: a question that
    /// fell due first is offered however many sends are due, and a question left unasked never
    /// takes a send's place.
    #[test]
    fn a_selection_offers_each_kind_of_work_its_own_places() {
        let mut journal = journal();
        let phone = phone();
        journal
            .configure_destination(&phone)
            .expect("a destination");
        for byte in 1..=41 {
            journal
                .take_events(
                    &consumer(),
                    &[taken(byte, u64::from(byte))],
                    u64::from(byte),
                )
                .expect("a page");
        }
        // The gateway is holding the first and retrying the provider; the question about it fell
        // due at 3,000.
        journal
            .admit(&delivery_for(100, event(1), &phone))
            .expect("admitted");
        claim(&mut journal, 100, 2_000);
        journal
            .record_attempt(&Transition {
                notification_id: NotificationId::new(uuid(100)),
                attempt: 1,
                state: DeliveryState::Retrying,
                started_at_ms: TimestampMs::new(2_000),
                settled_at_ms: Some(TimestampMs::new(2_010)),
                next_attempt_at_ms: Some(TimestampMs::new(3_000)),
                next: crate::push::NextAction::Receipt,
                detail: Some("the gateway is retrying the provider".to_owned()),
                suppression: None,
                left_this_host: true,
                reported_by_destination: true,
            })
            .expect("a transition");
        // Forty admitted afterwards and never sent: more than one selection's sends.
        for byte in 2..=41 {
            journal
                .admit(&DeliveryRecord {
                    admitted_at_ms: TimestampMs::new(4_000 + u64::from(byte)),
                    ..delivery_for(byte, event(byte), &phone)
                })
                .expect("admitted");
        }

        let selected = journal.due(10_000, 32).expect("a read");
        assert_eq!(selected.len(), 33, "thirty-two sends and the question");
        assert!(
            selected[..32]
                .iter()
                .all(|due| due.next == crate::push::NextAction::Send)
        );
        assert_eq!(
            (selected[32].notification_id, selected[32].next),
            (
                NotificationId::new(uuid(100)),
                crate::push::NextAction::Receipt
            ),
            "the question that fell due first is offered, after the sends"
        );
        let one_each = journal.due(10_000, 1).expect("a read");
        assert_eq!(
            one_each
                .iter()
                .map(|due| (due.notification_id, due.next))
                .collect::<Vec<_>>(),
            vec![
                (NotificationId::new(uuid(2)), crate::push::NextAction::Send),
                (
                    NotificationId::new(uuid(100)),
                    crate::push::NextAction::Receipt
                ),
            ],
            "and a question never takes the place of a send"
        );
    }
}

/// A store whose previous holder is still letting go of its index opens at once, and holds what that
/// holder committed. On Windows a process that is ending releases its locks on a store's
/// write-ahead index before the system removes its mapping of it, and the next process to open the
/// store in that interval gets the store: SQLite clears the start of an index it cannot truncate
/// and goes on.
#[cfg(all(test, windows))]
mod a_previous_holder_that_is_letting_go {
    use super::*;

    #[test]
    fn the_open_succeeds_and_reads_what_the_previous_holder_committed() {
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join("delivery.sqlite3");
        kr_flush::release::assert_an_open_succeeds_while_a_holder_maps_the_index(&path, || {
            DeliveryJournal::open(&path).map(drop)
        });
    }
}
