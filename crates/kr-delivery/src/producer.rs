//! Taking what the host recorded, and producing notifications from it.
//!
//! # One source, one journal, and a cursor committed with its effect
//!
//! Attention decides announcements: *this condition wants a person*. The worker's receipt outbox
//! says *this happened*, and the daemon makes no notification from a receipt, so this producer
//! takes announcements and nothing else. It keeps a cursor for each attention store, under that
//! store's own consumer name, and registers before it relies on collection keeping anything for it.
//!
//! The order is the order crash-safety needs:
//!
//! 1. read a page from the store, which takes nothing and moves nothing;
//! 2. commit the de-duplication record and the cursor **in this journal**, in one transaction;
//! 3. settle the page with the store - `settle_announcements`;
//! 4. produce the notifications, in a later transaction that the foreign key refuses unless step
//!    two committed ([`Producer::finish_pending`]).
//!
//! While privacy mode is on, the generic alert a pending approval or question still owes is
//! admitted in the transaction of step two instead.
//!
//! A host that dies before step three is handed the same page again and the event keys absorb it.
//! A host that dies between steps two and four has the event and no notification, and a later pass
//! produces from the notice the event carries; that is section 16's *the host writes the
//! underlying event first* holding even through a crash. The privacy-mode alert has no such
//! window, because it is written with its event.
//!
//! # The privacy generation travels with the work
//!
//! Every notification records the generation it was admitted under, and
//! [`Producer::publish_under`] refuses a result produced under any other. That is the privacy
//! generation contract's `accepts_result` rule applied at the one place this crate publishes: a
//! result from before the boundary belongs to work privacy mode cancelled.

use kr_attention::engine::{
    Announcement, Engine, Item, Text, agent_waiting_words, is_agent_waiting_words,
};
use kr_protocol::attention::{AttentionLevel, AttentionRouting, AttentionRule};
use kr_protocol::grant::SessionSelector;
use kr_protocol::ids::{
    DeviceId, EnvelopeId, EnvironmentId, GrantId, InvitationId, NotificationId, SessionId,
};
use kr_protocol::push::{PushAlert, PushDeliveryRequest, PushPlatformHints, PushUrgency};
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::{CanonicalSet, Nullable, TimestampMs, Uuid};
use kr_worker::history_filter::{HistoryFilter, ViewerScope};

use crate::budget::{Admission, Budget, collapse_id};
use crate::destination::{DeliveryRule, Destination, DestinationId, DestinationRecord};
use crate::error::{DeliveryError, Result};
use crate::external::{self, ContentLine, ExternalMessage};
use crate::journal::{
    DeliveryJournal, DeliveryRecord, DeliveryState, EventKey, EventSource, PrivateEntry,
    StagedObject, StoredBudget, TakenEvent,
};
use crate::preview::{self, PreviewBody, PreviewTarget};
use crate::push;

/// How long a notification is worth delivering for, unless a caller says otherwise.
///
/// Four hours. Long enough for a phone that is asleep or out of signal, short enough that a person
/// is not told about something that stopped mattering before they picked the device up. The
/// gateway refuses anything past 24 hours, which [`push::check_expiry`] enforces.
pub const DEFAULT_NOTIFICATION_LIFETIME_MS: u64 = 4 * 60 * 60 * 1000;

/// One thing the host recorded that a destination may want to know about.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Notice {
    /// The underlying event, which this journal must already have taken.
    pub event: EventKey,
    /// Which generic alert a locked screen shows.
    pub alert: PushAlert,
    /// How urgently a provider is asked to deliver.
    pub urgency: PushUrgency,
    /// The attention rule this was raised under.
    pub rule: String,
    /// One line naming the subject in the host's own words, or empty when the only words for it
    /// are a session's text, which a notice never holds. A push destination carries it inside the
    /// seal. An external message carries it as a line only for a rule whose words are the host's
    /// own record of a limit (an automation paused by one), and for no other.
    pub summary: String,
    /// The session it belongs to, when it belongs to one.
    pub session_id: Option<SessionId>,
    /// The environment it belongs to, when it belongs to one.
    pub environment_id: Option<EnvironmentId>,
    /// When the host observed the condition, in UTC milliseconds.
    pub observed_at_ms: TimestampMs,
    /// What this groups with on the device, before it is turned into an opaque identifier.
    ///
    /// It is a name in this host's own vocabulary, such as a session and a rule. It never travels:
    /// the collapse identifier that does is a keyed digest of it.
    pub collapse_group: String,
    /// When it stops being worth delivering, in UTC milliseconds.
    pub expires_at_ms: TimestampMs,
    /// Who it is about, which decides which recipients may be told of it.
    pub audience: Audience,
    /// What an agent's signal caused it to be about, when a signal did: the item, the session, when
    /// the item was first seen and the class, and nothing of any content. The delivery made from it
    /// keeps the same record, which the dispatch reads.
    // Read as none where an event taken under schema version 11 holds no such field; the default
    // goes when that version is no longer opened.
    #[serde(default)]
    pub signal: Option<crate::signal_limits::SignalPush>,
}

/// What an agent's signal caused an announcement to be about: none for any other announcement, and
/// none where the announcement names no session.
fn signal_of(
    announcement: &Announcement,
    audience: &Audience,
) -> Option<crate::signal_limits::SignalPush> {
    if !announcement.is_agent_signal() {
        return None;
    }
    Some(crate::signal_limits::SignalPush {
        item: announcement.key.as_str().to_owned(),
        session: announcement.session_id?,
        first_seen_ms: audience.at_ms(),
        class: if announcement.rule == AttentionRule::ReviewReady {
            crate::signal_limits::Class::Done
        } else {
            crate::signal_limits::Class::Waiting
        },
    })
}

/// Who a notice is about.
///
/// What a recipient may be told is what its grant lets it see of the thing the notice is about, so
/// the notice carries what the attention store knows of that: the sessions it was raised from, or
/// the grant a workflow acts under, or nothing but the environment. It is decided the way the
/// inbox decides what a caller may see of an item, so a device is never sent an alert about
/// something its grant would not show it.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Audience {
    /// Raised from these sessions' records: a recipient whose grant carries `session.view` for
    /// every one of them.
    Sessions {
        /// The sessions, never none.
        sessions: Vec<SessionId>,
        /// When the condition was first seen, in UTC milliseconds.
        at_ms: u64,
    },
    /// A workflow or a causal chain: a recipient whose grant carries `automation.manage` and is the
    /// grant the workflow acts under. A workflow whose grant the journal could not name is the
    /// owner's alone, and no recipient's.
    Automation {
        /// The grant the workflow acts under, when it was named.
        grant: Option<GrantId>,
        /// When the condition was first seen, in UTC milliseconds.
        at_ms: u64,
    },
    /// The environment itself: a recipient whose grant carries `host.manage`.
    Environment {
        /// When the condition was first seen, in UTC milliseconds.
        at_ms: u64,
    },
}

impl Audience {
    /// When the condition the notice is about was first seen, in UTC milliseconds.
    #[must_use]
    pub const fn at_ms(&self) -> u64 {
        match self {
            Self::Sessions { at_ms, .. }
            | Self::Automation { at_ms, .. }
            | Self::Environment { at_ms } => *at_ms,
        }
    }

    /// Whether a recipient with this authority may be told.
    ///
    /// Earlier history is opt-in: a grant reaches what was first seen at or after its own history
    /// cursor, or at or after its own start when it has none. Past that, each kind of subject asks
    /// for its own right.
    #[must_use]
    pub fn admits(&self, scope: &RecipientScope) -> bool {
        if scope.history_from_ms > self.at_ms() {
            return false;
        }
        match self {
            Self::Sessions { sessions, .. } => {
                scope.rights.contains(&ActionRight::SessionView)
                    && sessions
                        .iter()
                        .all(|session| scope.sessions.admits(*session))
            }
            Self::Automation { grant, .. } => {
                scope.rights.contains(&ActionRight::AutomationManage)
                    && *grant == Some(scope.grant_id)
            }
            Self::Environment { .. } => scope.rights.contains(&ActionRight::HostManage),
        }
    }

    /// The audience of one item of the attention store, or none when the item cannot be placed in
    /// time: a reminder whose question is no longer held.
    ///
    /// The item is dated as the inbox dates it ([`Engine::dated`]): a reminder by the question it
    /// is about, never by the moment it fired.
    #[must_use]
    pub fn of_item(engine: &Engine, item: &Item) -> Option<Self> {
        let at_ms = engine.dated(item)?.get();
        let mut sessions: Vec<SessionId> = [item.origin.session(), item.session_id]
            .into_iter()
            .flatten()
            .collect();
        sessions.sort_unstable();
        sessions.dedup();
        Some(if !sessions.is_empty() {
            Self::Sessions { sessions, at_ms }
        } else if item.automation.is_some() {
            Self::Automation {
                grant: item.grant,
                at_ms,
            }
        } else {
            Self::Environment { at_ms }
        })
    }
}

/// Everything this journal needs to produce from one taken event.
///
/// It is what travels into the event row, and it is why the cursor may move: the whole of what a
/// notification is built from is committed with the cursor, so a host that stops afterwards
/// finishes the work rather than losing it. Committing the cursor with less than this - an event
/// identity, or a notice without the lines that go in the message - would move the cursor past
/// something nothing could rebuild, and the source will not offer it again.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Production {
    /// What the notification is about.
    pub notice: Notice,
    /// The lines an external message carries: the host's sentence for the rule, and the notice's
    /// summary for the rule that carries it.
    ///
    /// A push destination carries none of them: its preview is sealed from the notice.
    #[serde(default)]
    pub lines: Vec<ContentLine>,
}

/// What a notice's collapse group ends with when an agent's signal caused it, so that the notice
/// tells the allowance it belongs to without a member of its own: a notice written before this
/// had none and reads as any other.
const SIGNAL_GROUP_SUFFIX: &str = "/signal";

impl Notice {
    /// Whether an agent's signal caused this notice: a waiting agent, or a finished turn that the
    /// host raised from a signal. A signal may use half of a phone's allowance and no more.
    fn is_agent_signal(&self) -> bool {
        self.signal.is_some()
    }

    /// Builds a notice from one attention announcement.
    ///
    /// The summary is the announcement's own line when that line is the host's own words. It goes
    /// inside a push destination's seal, and into an external message only for the rule that
    /// carries it. A workflow's notice has none: its line is words the workflow's author wrote, and
    /// they are read in the inbox and nowhere else. A line that is a session's text is left out:
    /// the attention store keeps none of a session's text, only where to read it, so this journal
    /// never holds it either. No consumer sends a session's text yet; one would have to read it
    /// when it sends, through the control daemon's privacy fence (`delivery_texts` and
    /// `release_delivery` on the daemon's attention module). The collapse group is the session and
    /// the rule, so repeated attention about one thing replaces itself on the device rather than
    /// stacking.
    #[must_use]
    pub fn from_announcement(announcement: &Announcement, audience: Audience, now_ms: u64) -> Self {
        let session = announcement.session_id;
        let signal = signal_of(announcement, &audience);
        Self {
            signal,
            event: EventKey::announcement(session, announcement.key.as_str(), announcement.number),
            alert: alert_for(announcement.rule),
            urgency: urgency_for(announcement.level),
            rule: announcement.rule.as_str().to_owned(),
            summary: match (&announcement.text, announcement.rule) {
                // The words of a workflow's notice are its author's, so they stay in the inbox: the
                // seal of a push preview would carry them to a device that has not asked for them.
                (_, AttentionRule::AutomationNotice) | (Text::Record(_), _) => String::new(),
                (Text::Host(words), _) => words.clone(),
            },
            session_id: session,
            environment_id: None,
            observed_at_ms: TimestampMs::new(now_ms),
            collapse_group: format!(
                "{}/{}{}",
                session.map_or_else(|| "-".to_owned(), |id| id.to_string()),
                announcement.rule.as_str(),
                if announcement.is_agent_signal() {
                    SIGNAL_GROUP_SUFFIX
                } else {
                    ""
                }
            ),
            expires_at_ms: TimestampMs::new(
                now_ms.saturating_add(DEFAULT_NOTIFICATION_LIFETIME_MS),
            ),
            audience,
        }
    }

    /// Builds the notice for one announcement taken while privacy mode is on.
    ///
    /// It holds nothing a session said and no words of the host's: the alert a pending question or
    /// approval still owes while privacy mode is on is the generic alert and nothing else. What it
    /// groups with on the device is the rule alone, under the generation: a collapse identifier
    /// that named the session would let a provider tell this alert from the notifications about
    /// the same session before privacy mode was turned on.
    #[must_use]
    pub fn alert_only(
        announcement: &Announcement,
        audience: Audience,
        generation: u64,
        now_ms: u64,
    ) -> Self {
        let session = announcement.session_id;
        let signal = signal_of(announcement, &audience);
        Self {
            signal,
            event: EventKey::announcement(session, announcement.key.as_str(), announcement.number),
            alert: alert_for(announcement.rule),
            urgency: urgency_for(announcement.level),
            rule: announcement.rule.as_str().to_owned(),
            summary: String::new(),
            session_id: session,
            environment_id: None,
            observed_at_ms: TimestampMs::new(now_ms),
            collapse_group: format!("private/{generation}/{}", announcement.rule.as_str()),
            expires_at_ms: TimestampMs::new(
                now_ms.saturating_add(DEFAULT_NOTIFICATION_LIFETIME_MS),
            ),
            audience,
        }
    }

    /// The event record this notice's source is taken under.
    ///
    /// The notice travels into the event row, so a host that takes the event and stops before
    /// producing comes back to something it can still produce from.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::Encoding`] when the notice cannot be represented in KR-CBOR-1.
    pub fn taken(&self, source_cursor: u64) -> Result<TakenEvent> {
        self.taken_with(source_cursor, Vec::new())
    }

    /// The event record this notice and the lines it will be composed with are taken under.
    ///
    /// An external message is composed from lines, and lines that were not committed with the
    /// cursor are lines a recovery pass cannot get back: the source has moved on. So they travel
    /// with the notice.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::Encoding`] when the production cannot be represented in KR-CBOR-1.
    pub fn taken_with(&self, source_cursor: u64, lines: Vec<ContentLine>) -> Result<TakenEvent> {
        let production = Production {
            notice: self.clone(),
            lines,
        };
        Ok(TakenEvent {
            key: self.event.clone(),
            source_cursor,
            session_id: self.session_id,
            recorded_at_ms: self.observed_at_ms,
            notice: kr_cbor::to_canonical_vec(&production)?,
        })
    }
}

/// One underlying event that is worth recording and warrants no notification.
///
/// An announcement the host decided needs nothing produced is still taken, so that its cursor
/// moves and it is not offered again; the empty notice is what says the event needs nothing
/// produced from it.
#[must_use]
fn observed(
    key: EventKey,
    source_cursor: u64,
    session_id: Option<SessionId>,
    recorded_at_ms: TimestampMs,
) -> TakenEvent {
    TakenEvent {
        key,
        source_cursor,
        session_id,
        recorded_at_ms,
        notice: Vec::new(),
    }
}

/// Which generic alert one attention rule produces.
///
/// The mapping is total and closed. A rule with no obvious alert gets the general one rather than
/// a sentence invented for it: section 16's vocabulary is fixed, and adding to it is a protocol
/// change rather than a producer's choice.
#[must_use]
pub const fn alert_for(rule: AttentionRule) -> PushAlert {
    match rule {
        AttentionRule::PendingApproval => PushAlert::ApprovalWaiting,
        AttentionRule::PendingInput | AttentionRule::InputIdleReminder => {
            PushAlert::QuestionWaiting
        }
        AttentionRule::ReviewReady => PushAlert::WorkComplete,
        AttentionRule::HostContactLost => PushAlert::HostUnreachable,
        AttentionRule::CommandFailed
        | AttentionRule::AdapterFailed
        | AttentionRule::ApplicationNotice
        | AttentionRule::AutomationPaused
        | AttentionRule::AuthorityFeedRemoved
        | AttentionRule::ReceiptUncertain
        | AttentionRule::ReceiptsGap
        | AttentionRule::AutomationNotice
        | AttentionRule::AgentWaiting
        // Never reached: the engine never announces a quiet item.
        | AttentionRule::QuietItem => PushAlert::SessionNeedsAttention,
    }
}

/// How urgently an attention level asks for delivery.
#[must_use]
pub const fn urgency_for(level: AttentionLevel) -> PushUrgency {
    match level {
        AttentionLevel::Urgent => PushUrgency::Attention,
        AttentionLevel::Notable | AttentionLevel::Informational => PushUrgency::Deferred,
    }
}

/// What one rule's grant lets its recipient read.
///
/// Two answers, because the history filter decides *when* content may be seen and carries no
/// resource selector, so which sessions' content may be read is a second answer rather than
/// something the filter could have been asked for. The sessions are the grant's own selector
/// rather than a list of the sessions that exist now: a grant that covers every session covers the
/// one created a minute from now, and a list taken today would call that a change of authority.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecipientScope {
    /// When content may be seen, and on which surfaces.
    pub viewer: ViewerScope,
    /// Which sessions' content may be read.
    pub sessions: SessionSelector,
    /// The rights the grant keeps once the host's policy and configuration have been applied.
    pub rights: CanonicalSet<ActionRight>,
    /// The grant the scope is read from.
    pub grant_id: GrantId,
    /// The device the grant was issued to.
    pub recipient: DeviceId,
    /// The earliest moment the grant reaches, in UTC milliseconds: its own history cursor when it
    /// carries one, and otherwise its own start.
    pub history_from_ms: u64,
}

impl RecipientScope {
    /// The filter the lines of a message to this recipient pass through.
    ///
    /// Its reach is the one [`Audience::admits`] decides a notice by: from `history_from_ms`, the
    /// grant's own history cursor or its start. A grant with a cursor keeps it as the filter's
    /// bound, and the host sets `history_from_ms` to that same cursor; a grant without one gets
    /// `history_from_ms`, its start, as the bound, whether or not it includes the live screen. So
    /// a notice the audience admits is not a notice whose line the filter refuses for its date.
    #[must_use]
    pub fn line_filter(&self) -> HistoryFilter {
        HistoryFilter::new(self.viewer.clone().reaching_from(self.history_from_ms))
    }
}

/// What a destination's rule grants the recipient.
///
/// The host that owns the grant store answers it.
pub trait RecipientAuthority: std::fmt::Debug {
    /// The scope one rule's grant gives its recipient.
    ///
    /// `None` is a rule whose grant no longer exists, is not in force, or that the host's policy
    /// does not honour, which admits nothing.
    fn scope_for(&self, rule: &DeliveryRule) -> Option<RecipientScope>;

    /// The scope a paired device's destination has now.
    ///
    /// The destination's rule names the grant, and the grant has to be the device's own: the
    /// destination is named by the device's identifier, so a rule that names another device's
    /// grant is a destination nobody decided to send to, and admits nothing. A device that is no
    /// longer paired admits nothing either.
    fn device_scope(&self, destination: &DestinationRecord) -> Option<RecipientScope>;
}

/// A digest of the authority one notification was admitted under.
///
/// Section 19 intersects the content policy with the recipient's own authority, so the dispatch
/// has to be able to ask again and see whether the answer has changed. A digest is what makes that
/// one comparison rather than a second copy of the grant in this journal.
///
/// Both kinds of destination ask the grant: a paired device's content is sealed to its own key, and
/// that is not the same as its grant admitting the notice, so what the grant lets its recipient see
/// is part of what the notification was admitted under. A change to any of it is a change of
/// authority and settles the notification as revoked rather than sending it.
///
/// The scope is digested through its debug rendering, which is the only total view of it this
/// crate has and is stable for a build: what matters is that two scopes that differ anywhere
/// produce two digests. The session selector's rendering lists a named set in its canonical order.
#[must_use]
pub fn authority_digest(rule: &DeliveryRule, scope: Option<&RecipientScope>) -> String {
    use std::fmt::Write as _;

    let mut input = format!(
        "rule={};grant={};",
        rule.name,
        rule.grant_id
            .map_or_else(|| "-".to_owned(), |grant| grant.to_string())
    );
    match scope {
        Some(RecipientScope {
            viewer,
            sessions,
            rights,
            grant_id,
            recipient,
            history_from_ms,
        }) => {
            let _ = write!(
                input,
                "scope={viewer:?};sessions={sessions:?};rights={rights:?};grant={grant_id};\
                 recipient={recipient};from={history_from_ms};"
            );
        }
        None => input.push_str("scope=-;"),
    }
    kr_cbor::sha256(input.as_bytes())
        .iter()
        .fold(String::new(), |mut text, byte| {
            let _ = write!(text, "{byte:02x}");
            text
        })
}

/// What producing from one page did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Produced {
    /// How many underlying events were new to this journal.
    pub events_taken: usize,
    /// How many notifications were admitted to the outbox.
    pub admitted: usize,
    /// How many were recorded as collapsed by this host's own account.
    pub collapsed: usize,
    /// How many were refused, with the reason, for a person reading the journal.
    pub refused: Vec<(DestinationId, String)>,
}

/// What the daemon publishes of privacy mode: the generation in force and whether it is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PrivacyView {
    /// The generation in force.
    pub generation: u64,
    /// Whether privacy mode is on.
    pub private: bool,
}

/// What one take from the attention store did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Taken {
    /// How many announcements were new to this journal.
    pub taken: usize,
    /// How many alerts were admitted while privacy mode was on.
    pub alerts: usize,
    /// How many announcements became an event with nothing produced from it.
    pub dropped: usize,
    /// How many of those were dropped because they were decided under another privacy generation
    /// than the one in force, or, with no privacy state recorded for them, at or before the moment
    /// privacy mode was last turned off: a decision kept across a private period.
    pub across_privacy: usize,
    /// Whether the journal and the published privacy state did not agree, or privacy mode moved
    /// part of the way through, so that some or all of what the store offered is offered again.
    pub skipped: bool,
}

impl Taken {
    const fn skipped() -> Self {
        Self {
            taken: 0,
            alerts: 0,
            dropped: 0,
            across_privacy: 0,
            skipped: true,
        }
    }
}

/// Why an announcement becomes an event with nothing produced from it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dropped {
    /// The item is gone, nobody's grant could name its audience, or it is routed to a lease
    /// holder, which is not a destination of this host.
    Unaddressed,
    /// Privacy mode is on and the announcement is not a pending question or approval, which are
    /// the only kinds that owe an alert while it is.
    Withheld,
    /// It was decided under another privacy generation than the one in force, or in privacy mode
    /// when the mode is off. Entering privacy mode fences what carries content and turning it off
    /// brings none back, so a decision kept across a private period is not produced after it.
    OtherPrivacyState,
    /// Nothing recorded the privacy state it was decided under, and it was decided at or before the
    /// moment privacy mode was last turned off, so it may have been decided while the mode was on.
    BeforeTheLift,
}

impl Dropped {
    /// Whether this is a decision kept across a private period.
    const fn across_privacy(self) -> bool {
        matches!(self, Self::OtherPrivacyState | Self::BeforeTheLift)
    }
}

/// What becomes of one announcement.
enum Fate {
    /// An event with no notice: nothing is produced from it.
    Drop(Dropped),
    /// An event that holds this notice, which [`Producer::finish_pending`] produces from.
    Produce(Notice),
    /// An alert admitted while privacy mode is on.
    Alert(Notice),
}

impl Fate {
    /// Decides one announcement from the item it is about and the privacy state.
    ///
    /// A decision is produced only under the privacy generation it was made in, in privacy mode as
    /// out of it. The store stamps each decision with the state it was made under, which no clock
    /// can change, and that stamp is what decides. A decision that quiet hours hold over one not yet
    /// taken carries that one's stamp, and is judged by it. An item decided before the store said, or by a
    /// caller that never did, has only the time it was decided at, which quiet hours do not move
    /// when they release it: with privacy mode off, one decided at or before the moment privacy
    /// mode was last turned off may have been decided while it was on, and a time recorded for
    /// none is treated the same once a lift is recorded. With privacy mode on, such an item that is
    /// a pending question or approval gets the generic alert whatever its time, which carries no
    /// content.
    fn of(
        engine: &Engine,
        announcement: &Announcement,
        privacy: PrivacyView,
        lifted_at_ms: u64,
        now_ms: u64,
    ) -> Self {
        let Some(item) = engine.item(&announcement.key) else {
            return Self::Drop(Dropped::Unaddressed);
        };
        let Some(audience) = Audience::of_item(engine, item) else {
            return Self::Drop(Dropped::Unaddressed);
        };
        // A lease holder is not a destination of this host, whatever the state of privacy mode.
        if announcement.routing == AttentionRouting::LeaseHolder {
            return Self::Drop(Dropped::Unaddressed);
        }
        let in_force = |stamp: kr_attention::PrivacyStamp| {
            stamp.generation == privacy.generation && stamp.private == privacy.private
        };
        if privacy.private {
            // A waiting agent is the one rule of a signal that is told while privacy mode is on, and
            // only as the generic alert: no program's name and no title, because the alert is built
            // from the announcement's rule alone.
            if !matches!(
                announcement.rule,
                AttentionRule::PendingApproval
                    | AttentionRule::PendingInput
                    | AttentionRule::InputIdleReminder
                    | AttentionRule::AgentWaiting
            ) {
                return Self::Drop(Dropped::Withheld);
            }
            if item.decided_privacy.is_some_and(|stamp| !in_force(stamp)) {
                return Self::Drop(Dropped::OtherPrivacyState);
            }
            return Self::Alert(Notice::alert_only(
                announcement,
                audience,
                privacy.generation,
                now_ms,
            ));
        }
        match item.decided_privacy {
            Some(stamp) if !in_force(stamp) => return Self::Drop(Dropped::OtherPrivacyState),
            Some(_) => {}
            None => {
                let decided_at_ms = item.decided_at_ms.map_or(0, |at| at.get());
                if lifted_at_ms > 0 && decided_at_ms <= lifted_at_ms {
                    return Self::Drop(Dropped::BeforeTheLift);
                }
            }
        }
        Self::Produce(Notice::from_announcement(announcement, audience, now_ms))
    }
}

/// The lines an external message carries for one announcement, in the host's own words.
///
/// What a message names is what the host itself knows of the condition: which rule raised it, the
/// session it belongs to and, for an automation pause, the host's own summary of it. A
/// session's own words never enter: the attention store keeps none of them, and a message built
/// here could not carry them if it tried. The lines are committed with the notice, so a recovery
/// that produces from the event again composes from the same lines.
///
/// Each line is dated by when the condition was first seen and names its session, which is what
/// lets the message be checked against the grant of the rule that sends it, resource by resource
/// and by the history it reaches.
fn host_lines(rule: AttentionRule, notice: &Notice) -> Vec<ContentLine> {
    let place = notice
        .session_id
        .map(|session| format!(" in session {session}"))
        .unwrap_or_default();
    let sentence = match rule {
        AttentionRule::PendingApproval => format!("An approval is waiting{place}."),
        AttentionRule::PendingInput => format!("A question is waiting{place}."),
        AttentionRule::InputIdleReminder => {
            format!("A question{place} has been waiting for an answer for some time.")
        }
        AttentionRule::CommandFailed => format!("A command failed{place}."),
        AttentionRule::ReviewReady => {
            format!("An agent turn finished{place} and is ready to review.")
        }
        AttentionRule::AdapterFailed => format!("An adapter needs attention{place}."),
        AttentionRule::HostContactLost => "Contact with the host was lost.".to_owned(),
        AttentionRule::ApplicationNotice => {
            format!("A program{place} asked the terminal for a notification.")
        }
        AttentionRule::AutomationPaused => "Automation was paused.".to_owned(),
        AttentionRule::AuthorityFeedRemoved => "This host's authority feed was removed.".to_owned(),
        AttentionRule::ReceiptUncertain => format!("An action's result is unknown{place}."),
        AttentionRule::ReceiptsGap => format!("Some action results cannot be read{place}."),
        AttentionRule::AutomationNotice => "An automation notice was raised.".to_owned(),
        AttentionRule::AgentWaiting => format!("{}{place}.", waiting_agent(notice)),
        // Never reached: the engine never announces a quiet item.
        AttentionRule::QuietItem => format!("An item was offered{place}."),
    };
    let line = |text: String| ContentLine {
        session_id: notice.session_id,
        produced_at_ms: Some(notice.audience.at_ms()),
        text,
    };
    let mut lines = vec![line(sentence)];
    // Only an automation pause carries its summary out: it is the host's own record of why it
    // paused, a limit or a refusal of its definition. Any other rule's summary is made of words
    // its event carried, such as a command line, a turn, an adapter's report or a notice's body,
    // which a person or a program wrote, and stays with the host.
    if rule == AttentionRule::AutomationPaused && !notice.summary.is_empty() {
        lines.push(line(notice.summary.clone()));
    }
    lines
}

/// How the host says that an agent waits, in a message outside the host: the item's own line when
/// that line is exactly one the host makes (a product its own table knows, or none), and the line
/// for no product for anything else. Nothing a caller wrote and no raw program name can reach the
/// words through here, because only a line the host made passes.
fn waiting_agent(notice: &Notice) -> String {
    if is_agent_waiting_words(&notice.summary) {
        notice.summary.clone()
    } else {
        agent_waiting_words("")
    }
}

/// An announcement taken as an event nothing is produced from.
fn observed_announcement(announcement: &Announcement, now_ms: u64) -> TakenEvent {
    observed(
        EventKey::announcement(
            announcement.session_id,
            announcement.key.as_str(),
            announcement.number,
        ),
        announcement.number,
        announcement.session_id,
        TimestampMs::new(now_ms),
    )
}

/// What a notification carries of the notice it is built from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Presentation {
    /// The sealed preview, when the destination takes one.
    Preview,
    /// The generic alert and nothing sealed, whatever the destination takes.
    AlertOnly,
}

/// The record of a notification this host refused to admit, with the reason.
fn refused_record(
    notice: &Notice,
    destination: &DestinationRecord,
    generation: u64,
    now_ms: u64,
    error: &DeliveryError,
) -> DeliveryRecord {
    DeliveryRecord {
        notification_id: preview::fresh_notification_id(),
        event: notice.event.clone(),
        destination_id: destination.id.clone(),
        state: DeliveryState::Refused,
        privacy_generation: generation,
        destination_digest: destination.binding_digest(),
        authority_digest: String::new(),
        content: None,
        payload_bytes: 0,
        expires_at_ms: notice.expires_at_ms,
        admitted_at_ms: TimestampMs::new(now_ms),
        attempts: 0,
        suppression: None,
        detail: Some(error.to_string()),
        dispatched: false,
        signal: None,
    }
}

/// What an agent's signal caused a delivery to be about, read from the notice of an event that was
/// taken under schema version 11, which kept it nowhere else. It is used once, as a journal of that
/// version is brought forward, and goes with that version.
pub(crate) fn signal_of_stored_notice(
    bytes: &[u8],
    event: &EventKey,
) -> Option<crate::signal_limits::SignalPush> {
    let notice = kr_cbor::from_canonical_slice::<Production>(bytes, &kr_cbor::Limits::DEFAULT)
        .ok()?
        .notice;
    if notice.signal.is_some() {
        return notice.signal;
    }
    if notice.rule != AttentionRule::AgentWaiting.as_str()
        && !notice.collapse_group.ends_with(SIGNAL_GROUP_SUFFIX)
    {
        return None;
    }
    Some(crate::signal_limits::SignalPush {
        item: event.announced_item()?.to_owned(),
        session: notice.session_id?,
        first_seen_ms: notice.audience.at_ms(),
        class: if notice.rule == AttentionRule::ReviewReady.as_str() {
            crate::signal_limits::Class::Done
        } else {
            crate::signal_limits::Class::Waiting
        },
    })
}

/// Whether `destination` is the device a pairing's event names: the one device a pairing does not
/// tell of itself.
fn is_the_paired_device(event: &EventKey, destination: &DestinationRecord) -> bool {
    event
        .paired_device()
        .is_some_and(|device| destination.id.as_str().parse::<DeviceId>().ok() == Some(device))
}

/// The rule a notice about a completed pairing is raised under.
pub const PAIRING_RULE: &str = "pairing.completed";

/// One completed pairing, as the host's security outbox holds it, in the terms this journal needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairingEvent {
    /// The row's position in the outbox, which is the cursor this journal keeps into it.
    pub sequence: u64,
    /// The invitation the device paired through, which names the event.
    pub invitation_id: InvitationId,
    /// The device the host created. It is not told of its own pairing.
    pub device_id: DeviceId,
    /// What the device calls itself. Display text a person chose, never authority.
    pub device_name: String,
    /// When the host committed the pairing, in UTC milliseconds.
    pub committed_at_ms: u64,
}

impl PairingEvent {
    /// The notice a completed pairing owes the owner's devices.
    ///
    /// It belongs to the environment, so it reaches the devices whose grant carries `host.manage`
    /// and whose history reaches the moment the pairing committed; a device whose history starts
    /// after that moment is not told. It is dated and expires from the moment of the pairing and
    /// not from the moment it is produced, so a pairing read again from the start of the outbox
    /// after a journal was lost sends nothing once it is four hours old. The device's name is the
    /// one thing in it that a person chose, so it goes inside a push preview's seal and into no
    /// external message.
    #[must_use]
    fn notice(&self) -> Notice {
        Notice {
            event: EventKey::pairing(self.invitation_id, self.device_id),
            // The closed vocabulary has no sentence for a pairing, and the authority feed's notice
            // is shown in these words too.
            alert: PushAlert::SessionNeedsAttention,
            urgency: PushUrgency::Attention,
            rule: PAIRING_RULE.to_owned(),
            summary: format!("{} was paired with this host", self.device_name),
            session_id: None,
            environment_id: None,
            observed_at_ms: TimestampMs::new(self.committed_at_ms),
            signal: None,
            collapse_group: format!("pairing/{}", self.invitation_id),
            expires_at_ms: TimestampMs::new(
                self.committed_at_ms
                    .saturating_add(DEFAULT_NOTIFICATION_LIFETIME_MS),
            ),
            audience: Audience::Environment {
                at_ms: self.committed_at_ms,
            },
        }
    }

    /// The notice a completed pairing owes while privacy mode is on: the generic alert and
    /// nothing of the device, grouped by the rule alone under the generation.
    #[must_use]
    fn alert_only(&self, generation: u64) -> Notice {
        Notice {
            summary: String::new(),
            collapse_group: format!("private/{generation}/{PAIRING_RULE}"),
            ..self.notice()
        }
    }

    /// The lines an external message carries: the host's own sentence and nothing the device
    /// called itself.
    fn lines(&self) -> Vec<ContentLine> {
        vec![ContentLine {
            session_id: None,
            produced_at_ms: Some(self.committed_at_ms),
            text: "A device was paired with this host.".to_owned(),
        }]
    }
}

/// The delivery producer for one environment.
#[derive(Debug)]
pub struct Producer {
    journal: DeliveryJournal,
    preview_key: kr_crypto::keys::NotificationPreviewKeyPair,
    mailbox_key: kr_crypto::keys::StoredEnvelopeKeyPair,
    collapse_secret: [u8; 32],
    /// What each session has cost each phone in pushes for agents' signals, counted as a push
    /// leaves ([`Producer::count_signal_push`]). It is kept in memory, so a restart of the host
    /// starts the counts again: see [`crate::signal_limits`].
    limits: crate::signal_limits::SignalLimits,
    /// The reading of the process's steady clock that the pass being made tests the limits at.
    steady_ms: u64,
    /// The pushes of each session to each phone that the pass being made has produced and that have
    /// not left, counted beside those that have when a wait is tested against its cap. A pass
    /// starts with none.
    waiting: std::collections::BTreeMap<(SessionId, DestinationId), crate::signal_limits::Waiting>,
}

/// How many unproduced events one page of recovery reads.
pub const MAX_PENDING_PER_PAGE: usize = 256;

impl Producer {
    /// Builds a producer over one delivery journal.
    ///
    /// The two keys are this host's own: the notification-preview keypair a preview is sealed
    /// from, and the stored-envelope keypair an encrypted object is sealed from when a preview's
    /// excess detail has to move into one.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the journal cannot be written.
    pub fn new(
        mut journal: DeliveryJournal,
        preview_key: kr_crypto::keys::NotificationPreviewKeyPair,
        mailbox_key: kr_crypto::keys::StoredEnvelopeKeyPair,
    ) -> Result<Self> {
        let collapse_secret = journal.collapse_secret()?;
        Ok(Self {
            journal,
            preview_key,
            mailbox_key,
            collapse_secret,
            limits: crate::signal_limits::SignalLimits::default(),
            steady_ms: 0,
            waiting: std::collections::BTreeMap::new(),
        })
    }

    /// The identifier of the encrypted object that holds the detail one notification's preview
    /// refers to.
    ///
    /// It is derived from the notification and a secret only this journal holds, so the host finds
    /// the object a notification owes its device without a second key to keep, and no service that
    /// sees both the notification's identifier and the object's can tell they belong together.
    #[must_use]
    pub fn detail_object_of(&self, notification_id: NotificationId) -> EnvelopeId {
        preview::detail_object_id(&self.collapse_secret, notification_id)
    }

    /// What the dispatch asks about one delivery: whether an agent's signal caused it, read from
    /// the delivery's own row.
    ///
    /// Three answers, and the third is not a guess: no signal caused it; a signal did, and the
    /// record says which item, session, occurrence and class; or the record is there and cannot be
    /// read, which is a push that must not leave. A delivery that the journal no longer holds is
    /// none of a signal's.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the journal cannot be read.
    pub fn signal_cause_of(
        &self,
        notification_id: NotificationId,
    ) -> Result<crate::signal_limits::SignalCause> {
        use crate::signal_limits::SignalCause;
        let Some(delivery) = self.journal.delivery(notification_id)? else {
            return Ok(SignalCause::None);
        };
        let Some(bytes) = delivery.signal else {
            return Ok(SignalCause::None);
        };
        Ok(
            kr_cbor::from_canonical_slice::<crate::signal_limits::SignalPush>(
                &bytes,
                &kr_cbor::Limits::DEFAULT,
            )
            .map_or(SignalCause::Unreadable, SignalCause::Signal),
        )
    }

    /// Begins a pass: sets the reading of the process's steady clock that the pass about to be made
    /// tests the session limits at, and forgets the pushes that the pass before it produced. The
    /// host's own clock gives the reading before each pass, and it is the same clock that the
    /// dispatch counts the pushes on. A push that an earlier pass produced and that has not left
    /// yet is counted where it leaves and not here.
    pub fn observe_steady(&mut self, steady_ms: u64) {
        self.steady_ms = steady_ms;
        self.waiting.clear();
    }

    /// Counts one claim of the push `notification_id` of an agent's signal against the limits of its
    /// session and `destination`, as it leaves, at `steady_ms` of the process's steady clock. The
    /// push's own earlier claims do not count against it, and the claim moves the push's one slot.
    /// Returns false, and counts nothing, when the session has already pushed this phone as often as
    /// the limits allow, other pushes counted.
    pub fn count_signal_push(
        &mut self,
        session: SessionId,
        destination: &DestinationId,
        notification_id: NotificationId,
        class: crate::signal_limits::Class,
        steady_ms: u64,
    ) -> bool {
        self.limits
            .admit(session, destination, notification_id, class, steady_ms)
    }

    /// Takes every announcement one attention store is offering, and settles them afterwards.
    ///
    /// The order is the attention store's settlement rule: take, record durably with the cursor,
    /// then settle. A host that dies before the settlement is offered the same announcements again
    /// and the event keys absorb them; one that dies before the local transaction has settled
    /// nothing, so nothing is lost either way.
    ///
    /// `scope` names the store, because a cursor is a position in one store and nothing else.
    /// `offer` is how the host holds back an announcement it is not ready to hand over, such as a
    /// closing session's. `privacy` is what the daemon publishes of privacy mode, and the take is
    /// made only while the journal stands where that says: a fence the journal has not reached yet,
    /// or one it has not lifted, is a state this does not decide anything under, and nothing is
    /// taken until the two agree.
    ///
    /// A decision is produced only under the privacy generation it was made in, in privacy mode as
    /// out of it: the store stamps each decision with the state it was made under, and an
    /// announcement whose stamp is not the state in force becomes an event with no notice, whatever
    /// the clocks say. A decision that quiet hours hold over one not yet taken carries that one's
    /// stamp, and is judged by it. Entering privacy mode fences what carries content and turning it
    /// off brings none of it back, so a decision kept across a private period, held by quiet hours
    /// or by the offer, is never sent after it. With privacy mode off, one whose store recorded no
    /// stamp is dropped when it was decided at or before the moment privacy mode was last turned
    /// off.
    ///
    /// While privacy mode is off, an announcement becomes an event this journal holds the notice
    /// of, and [`Producer::finish_pending`] produces from it. Two further kinds become an event with
    /// no notice: one routed to a lease holder, which is not a destination of this host, and one
    /// whose item or audience the store no longer holds. While privacy mode is on, a pending
    /// approval or question still owes an alert, with nothing in it but the generic alert
    /// ([`Notice::alert_only`]), and it is admitted in the transaction that takes it; every other
    /// announcement becomes an event with no notice, and the fence's own rule that nothing carrying
    /// content is produced stands.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::Source`] when the attention store cannot be read or settled, and
    /// [`DeliveryError::JournalUnavailable`] when this journal cannot be written.
    #[allow(clippy::too_many_arguments)]
    pub fn take_from_attention(
        &mut self,
        attention: &mut kr_attention::Attention,
        offer: &dyn Fn(&Item) -> bool,
        authority: &dyn RecipientAuthority,
        scope: &str,
        privacy: PrivacyView,
        now_ms: u64,
    ) -> Result<Taken> {
        let consumer = EventSource::Attention.consumer(scope);
        // Registered once: asking is a read, and registering is a write that a pass every second
        // has no reason to make.
        if !self.journal.is_registered(&consumer)? {
            self.journal.register_consumer(&consumer, now_ms)?;
        }
        let standing = self.journal.standing()?;
        if standing.generation != privacy.generation || standing.fenced != privacy.private {
            return Ok(Taken::skipped());
        }
        let announcements = attention
            .take_announcements(offer)
            .map_err(|error| DeliveryError::Source(error.to_string()))?;
        if announcements.is_empty() {
            return Ok(Taken::default());
        }
        let lifted_at_ms = self.journal.lifted_at_ms()?;
        let fates: Vec<Fate> = {
            let engine = attention
                .engine()
                .map_err(|error| DeliveryError::Source(error.to_string()))?;
            announcements
                .iter()
                .map(|announcement| Fate::of(engine, announcement, privacy, lifted_at_ms, now_ms))
                .collect()
        };
        let mut taken = Taken::default();
        let mut settled = Vec::with_capacity(announcements.len());
        let mut cursor = self
            .journal
            .consumer_cursor(&consumer)?
            .map_or(0, |held| held.cursor);
        if privacy.private {
            for (announcement, fate) in announcements.iter().zip(fates) {
                let across_privacy = matches!(fate, Fate::Drop(why) if why.across_privacy());
                let entry = match fate {
                    Fate::Alert(notice) => {
                        self.alert(&notice, announcement.number, authority, now_ms)?
                    }
                    Fate::Drop(_) | Fate::Produce(_) => PrivateEntry {
                        event: observed_announcement(announcement, now_ms),
                        records: Vec::new(),
                        spent: Vec::new(),
                    },
                };
                let alerts = entry.records.len();
                match self.journal.take_private(
                    &consumer,
                    &entry,
                    announcement.number,
                    privacy.generation,
                ) {
                    Ok(new) => {
                        taken.taken += usize::from(new);
                        taken.alerts += alerts;
                        taken.dropped += usize::from(entry.records.is_empty());
                        taken.across_privacy += usize::from(across_privacy);
                    }
                    // Privacy mode moved while this was being decided. What was taken stays
                    // taken, and the rest is offered again.
                    Err(DeliveryError::LateResult { .. }) => {
                        taken.skipped = true;
                        break;
                    }
                    Err(error) => return Err(error),
                }
                settled.push((announcement.key.clone(), announcement.number));
            }
        } else {
            let mut events = Vec::with_capacity(announcements.len());
            for (announcement, fate) in announcements.iter().zip(fates) {
                cursor = cursor.max(announcement.number);
                let across_privacy = matches!(fate, Fate::Drop(why) if why.across_privacy());
                match fate {
                    Fate::Produce(notice) => {
                        let lines = host_lines(announcement.rule, &notice);
                        events.push(notice.taken_with(announcement.number, lines)?);
                    }
                    Fate::Drop(_) | Fate::Alert(_) => {
                        taken.dropped += 1;
                        taken.across_privacy += usize::from(across_privacy);
                        events.push(observed_announcement(announcement, now_ms));
                    }
                }
                settled.push((announcement.key.clone(), announcement.number));
            }
            match self
                .journal
                .take_events_under(&consumer, &events, cursor, privacy.generation)
            {
                Ok(new) => taken.taken += new,
                Err(DeliveryError::Fenced | DeliveryError::LateResult { .. }) => {
                    return Ok(Taken::skipped());
                }
                Err(error) => return Err(error),
            }
        }
        if !settled.is_empty() {
            attention
                .settle_announcements(&settled)
                .map_err(|error| DeliveryError::Source(error.to_string()))?;
        }
        Ok(taken)
    }

    /// Builds the alert one pending question or approval owes while privacy mode is on: the one
    /// event, and a notification with no preview to each paired device its grant lets be told.
    fn alert(
        &mut self,
        notice: &Notice,
        number: u64,
        authority: &dyn RecipientAuthority,
        now_ms: u64,
    ) -> Result<PrivateEntry> {
        let generation = self.journal.generation()?;
        let mut records = Vec::new();
        let mut spent = Vec::new();
        for destination in self.journal.destinations()? {
            if !destination.enabled
                || destination.as_push().is_none()
                || is_the_paired_device(&notice.event, &destination)
            {
                continue;
            }
            match self.build_push(
                notice,
                &destination,
                authority,
                generation,
                now_ms,
                Presentation::AlertOnly,
            ) {
                Ok(Some((record, budget, _))) => {
                    if let Some(budget) = budget {
                        spent.push((destination.id.clone(), budget));
                    }
                    records.push(record);
                }
                Ok(None) => {}
                Err(error) if error.is_transient() => return Err(error),
                Err(error) => records.push(refused_record(
                    notice,
                    &destination,
                    generation,
                    now_ms,
                    &error,
                )),
            }
        }
        Ok(PrivateEntry {
            event: TakenEvent {
                key: notice.event.clone(),
                source_cursor: number,
                session_id: notice.session_id,
                recorded_at_ms: notice.observed_at_ms,
                notice: Vec::new(),
            },
            records,
            spent,
        })
    }

    /// Takes the completed pairings one outbox offers, and produces a notification of each for
    /// the owner's devices whose grant reaches the moment it committed.
    ///
    /// The cursor is the outbox row's sequence, kept in this journal under a consumer of its own
    /// (`scope`) and committed with the events, so the outbox needs to keep nothing for it and a
    /// host that stops anywhere is handed the same pairings again, which the event keys absorb.
    /// The device that paired is left out of what is produced, whether it is produced here or by
    /// [`Producer::finish_pending`] after a stop, because the event's key names it.
    ///
    /// While privacy mode is on, the notification is the generic alert and nothing sealed, to push
    /// destinations only, admitted in the transaction that takes the event. A pairing whose
    /// expiry has passed is taken and produces nothing.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when this journal cannot be read or written.
    pub fn take_from_pairings(
        &mut self,
        events: &[PairingEvent],
        authority: &dyn RecipientAuthority,
        scope: &str,
        privacy: PrivacyView,
        now_ms: u64,
    ) -> Result<Taken> {
        let consumer = EventSource::Attention.consumer(scope);
        if !self.journal.is_registered(&consumer)? {
            self.journal.register_consumer(&consumer, now_ms)?;
        }
        let standing = self.journal.standing()?;
        if standing.generation != privacy.generation || standing.fenced != privacy.private {
            return Ok(Taken::skipped());
        }
        let mut taken = Taken::default();
        if privacy.private {
            for event in events {
                let notice = event.alert_only(privacy.generation);
                let entry = if now_ms < notice.expires_at_ms.get() {
                    self.alert(&notice, event.sequence, authority, now_ms)?
                } else {
                    PrivateEntry {
                        event: observed(
                            notice.event.clone(),
                            event.sequence,
                            None,
                            notice.observed_at_ms,
                        ),
                        records: Vec::new(),
                        spent: Vec::new(),
                    }
                };
                let alerts = entry.records.len();
                match self.journal.take_private(
                    &consumer,
                    &entry,
                    event.sequence,
                    privacy.generation,
                ) {
                    Ok(new) => {
                        taken.taken += usize::from(new);
                        taken.alerts += alerts;
                        taken.dropped += usize::from(entry.records.is_empty());
                    }
                    Err(DeliveryError::LateResult { .. }) => {
                        taken.skipped = true;
                        break;
                    }
                    Err(error) => return Err(error),
                }
            }
            return Ok(taken);
        }
        let Some(cursor) = events.iter().map(|event| event.sequence).max() else {
            return Ok(taken);
        };
        let mut taken_events = Vec::with_capacity(events.len());
        for event in events {
            taken_events.push(event.notice().taken_with(event.sequence, event.lines())?);
        }
        match self
            .journal
            .take_events_under(&consumer, &taken_events, cursor, privacy.generation)
        {
            Ok(new) => taken.taken += new,
            Err(DeliveryError::Fenced | DeliveryError::LateResult { .. }) => {
                return Ok(Taken::skipped());
            }
            Err(error) => return Err(error),
        }
        let destinations = self.journal.destinations()?;
        for event in events {
            let notice = event.notice();
            if now_ms >= notice.expires_at_ms.get() {
                continue;
            }
            match self.produce(&notice, &destinations, authority, &event.lines(), now_ms) {
                Ok(_)
                // Left to the pass that finishes what was taken: it decides each of these.
                | Err(
                    DeliveryError::Expiry(_) | DeliveryError::Fenced | DeliveryError::LateResult { .. },
                ) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(taken)
    }

    /// The journal, for reads a caller needs.
    #[must_use]
    pub const fn journal(&self) -> &DeliveryJournal {
        &self.journal
    }

    /// The journal, for a caller that configures destinations or drives privacy mode.
    pub const fn journal_mut(&mut self) -> &mut DeliveryJournal {
        &mut self.journal
    }

    /// This host's own notification-preview public key, which a paired device seals nothing to.
    #[must_use]
    pub const fn preview_public(&self) -> &kr_protocol::scalars::NotificationPreviewKey {
        self.preview_key.public()
    }

    /// Takes a page of underlying events and records the cursor with it.
    ///
    /// Step two of the sequence in this module's documentation. It is separate from
    /// [`Producer::produce`] on purpose: the two are two transactions, and that is what makes the
    /// event come first even through a crash.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the write fails.
    pub fn take(
        &mut self,
        source: EventSource,
        scope: &str,
        events: &[TakenEvent],
        cursor: u64,
        now_ms: u64,
    ) -> Result<usize> {
        let consumer = source.consumer(scope);
        self.journal.register_consumer(&consumer, now_ms)?;
        self.journal.take_events(&consumer, events, cursor)
    }

    /// Produces notifications for one notice, one per destination that wants it.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::NoUnderlyingEvent`] when the notice's event has not been taken,
    /// and [`DeliveryError::Fenced`] when privacy mode has stopped this environment's outbox.
    pub fn produce(
        &mut self,
        notice: &Notice,
        destinations: &[DestinationRecord],
        authority: &dyn RecipientAuthority,
        lines: &[ContentLine],
        now_ms: u64,
    ) -> Result<Produced> {
        if self.journal.is_fenced()? {
            return Err(DeliveryError::Fenced);
        }
        if !self.journal.has_event(&notice.event)? {
            return Err(DeliveryError::NoUnderlyingEvent(notice.event.stored()));
        }
        // The privacy generation rule at the one place this crate publishes. The notice was
        // captured under a generation; notifications built from it are that work's results, and a
        // result produced under a generation that is no longer in force belongs to work privacy
        // mode ended.
        // [`DeliveryJournal::produce`] checks the same thing inside its own transaction, so this
        // is the early refusal rather than the only one.
        self.publish_under(self.journal.event_generation(&notice.event)?)?;
        push::check_expiry(now_ms, notice.expires_at_ms)?;
        let generation = self.journal.generation()?;
        let mut produced = Produced::default();
        let mut records = Vec::new();
        let mut spent = Vec::new();
        let mut staged_objects = Vec::new();
        for destination in destinations {
            if !destination.enabled || is_the_paired_device(&notice.event, destination) {
                continue;
            }
            let outcome = match &destination.destination {
                Destination::Push(_) => self.build_push(
                    notice,
                    destination,
                    authority,
                    generation,
                    now_ms,
                    Presentation::Preview,
                ),
                Destination::External(_) => self
                    .build_external(notice, destination, authority, lines, generation, now_ms)
                    .map(|record| record.map(|record| (record, None, None))),
            };
            match outcome {
                // A notice outside the recipient's audience is not one this destination wants, and
                // is not a refusal: nothing is written for it.
                Ok(None) => {}
                Ok(Some((record, budget, staged))) => {
                    if record.state == DeliveryState::Collapsed {
                        produced.collapsed += 1;
                    } else {
                        produced.admitted += 1;
                    }
                    records.push(record);
                    if let Some(budget) = budget {
                        spent.push((destination.id.clone(), budget));
                    }
                    if let Some(staged) = staged {
                        staged_objects.push(staged);
                    }
                }
                Err(error) if error.is_transient() => {
                    return Err(error);
                }
                Err(error) => {
                    produced
                        .refused
                        .push((destination.id.clone(), error.to_string()));
                    records.push(refused_record(
                        notice,
                        destination,
                        generation,
                        now_ms,
                        &error,
                    ));
                }
            }
        }
        // One transaction: every notification this event produced, what they spent, any staged
        // overflow objects, and the event's own completion. A crash before it leaves the event
        // unproduced, so the recovery pass produces from it again and nothing has been charged
        // for a notification nobody admitted.
        if !self
            .journal
            .produce(&notice.event, &records, &spent, &staged_objects)?
        {
            return Ok(Produced {
                events_taken: 0,
                admitted: 0,
                collapsed: 0,
                refused: Vec::new(),
            });
        }
        Ok(produced)
    }

    /// Finishes every event this journal took and produced nothing from.
    ///
    /// A restart runs it before it reads a new page: the source's cursor has already moved past
    /// those events, so nothing else will offer them again. It walks them a page at a time in the
    /// order they were taken, and each page starts after the last event of the one before, so an
    /// event it cannot finish - a notice this build cannot read, which stays pending where a
    /// person can see it - never stands between it and the ones after it.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the journal cannot be read or written.
    pub fn finish_pending(
        &mut self,
        destinations: &[DestinationRecord],
        authority: &dyn RecipientAuthority,
        now_ms: u64,
    ) -> Result<Produced> {
        let mut total = Produced::default();
        // Nothing is produced under the fence, and an event that was taken under a generation
        // before the one in force is work privacy mode ended: it is decided here, so that one of
        // them never stands between this walk and the events after it.
        if self.journal.is_fenced()? {
            return Ok(total);
        }
        self.journal.cancel_stale_events()?;
        let mut after = 0;
        loop {
            let page = self.journal.pending_events(after, MAX_PENDING_PER_PAGE)?;
            let Some(last) = page.last() else {
                break;
            };
            after = last.taken_seq;
            self.finish_page(page, destinations, authority, now_ms, &mut total)?;
        }
        Ok(total)
    }

    /// Finishes one page of taken events.
    fn finish_page(
        &mut self,
        page: Vec<crate::journal::PendingEvent>,
        destinations: &[DestinationRecord],
        authority: &dyn RecipientAuthority,
        now_ms: u64,
        total: &mut Produced,
    ) -> Result<()> {
        for pending in page {
            if pending.notice.is_empty() {
                // An event taken with nothing to produce is recorded as decided when it is taken,
                // so this is a store written before that rule or one whose notice privacy mode
                // removed. Either way there is nothing to build, and marking it produced is what
                // takes it out of the recovery pass.
                self.journal.produce(&pending.key, &[], &[], &[])?;
                continue;
            }
            let Ok(production) = kr_cbor::from_canonical_slice::<Production>(
                &pending.notice,
                &kr_cbor::Limits::DEFAULT,
            ) else {
                // A notice this build cannot read is left where it is rather than dropped: the
                // event stays unproduced and says so, which is a state a person can look at.
                total
                    .refused
                    .push((DestinationId::new("-")?, pending.key.stored()));
                continue;
            };
            let Production { notice, lines } = production;
            let produced = match self.produce(&notice, destinations, authority, &lines, now_ms) {
                Ok(produced) => produced,
                Err(DeliveryError::Expiry(_)) => {
                    self.journal.produce(&pending.key, &[], &[], &[])?;
                    total
                        .refused
                        .push((DestinationId::new("-")?, pending.key.stored()));
                    continue;
                }
                Err(error) => return Err(error),
            };
            total.admitted += produced.admitted;
            total.collapsed += produced.collapsed;
            total.refused.extend(produced.refused);
        }
        Ok(())
    }

    #[allow(clippy::type_complexity)]
    fn build_push(
        &mut self,
        notice: &Notice,
        destination: &DestinationRecord,
        authority: &dyn RecipientAuthority,
        generation: u64,
        now_ms: u64,
        presentation: Presentation,
    ) -> Result<Option<(DeliveryRecord, Option<StoredBudget>, Option<StagedObject>)>> {
        let push = destination
            .as_push()
            .ok_or_else(|| DeliveryError::NoDestination(destination.id.to_string()))?
            .clone();
        // Section 25's first half applies to a paired device too: a destination with no rule is a
        // destination nobody decided to send to.
        let rule = destination.require_rule()?;
        // And so does the second: the device's own grant, as it stands now, has to admit the
        // notice. A notice about something the grant would not show the device is not one this
        // destination wants.
        let scope = authority
            .device_scope(destination)
            .ok_or_else(|| DeliveryError::NotAuthorised(destination.id.to_string()))?;
        if !notice.audience.admits(&scope) {
            return Ok(None);
        }
        let destination_digest = destination.binding_digest();
        let authority_digest = authority_digest(rule, Some(&scope));

        let notification_id = preview::fresh_notification_id();
        let mut budget = self
            .journal
            .budget(&destination.id)?
            .map_or_else(|| Budget::fresh(now_ms), |stored| Budget::restored(&stored));
        // An agent's signal may use half of the phone's allowance and no more, so that an approval
        // or a question always finds the other half.
        let signal = notice
            .signal
            .as_ref()
            .map(kr_cbor::to_canonical_vec)
            .transpose()?;
        if let Some(push) = &notice.signal {
            // A wait over the cap of its session and this phone is tested before the phone's half
            // is touched, and the pushes of the session to this phone that the pass has produced
            // count beside those that have left: a session that raises more waits than its cap
            // allows spends none of the half for the rest, and every other session's waits find it.
            // Each phone has its own count, so a second phone gets the push of every wait that its
            // own limits allow.
            let waiting = self
                .waiting
                .get(&(push.session, destination.id.clone()))
                .copied()
                .unwrap_or_default();
            if !self.limits.allows(
                push.session,
                &destination.id,
                push.class,
                self.steady_ms,
                waiting,
            ) {
                return Ok(Some((
                    DeliveryRecord {
                        notification_id,
                        event: notice.event.clone(),
                        destination_id: destination.id.clone(),
                        state: DeliveryState::Collapsed,
                        privacy_generation: generation,
                        destination_digest,
                        authority_digest,
                        content: None,
                        payload_bytes: 0,
                        expires_at_ms: notice.expires_at_ms,
                        admitted_at_ms: TimestampMs::new(now_ms),
                        attempts: 0,
                        suppression: None,
                        detail: Some(
                            "the session has already pushed this phone, or has pushes on their way \
                             to it, as often as the limits for an agent's signals allow, so nothing \
                             was sent and none of the phone's allowance was used"
                                .to_owned(),
                        ),
                        dispatched: false,
                        signal,
                    },
                    None,
                    None,
                )));
            }
        }
        let decision = if notice.is_agent_signal() {
            budget.admit_signal(now_ms, preview::fresh_notification_id)
        } else {
            budget.admit(now_ms, preview::fresh_notification_id)
        };
        if let (Some(push), Admission::Send | Admission::OpenUpdate { .. }) =
            (&notice.signal, &decision)
        {
            let waiting = self
                .waiting
                .entry((push.session, destination.id.clone()))
                .or_default();
            waiting.pushes += 1;
            waiting.done += usize::from(push.class == crate::signal_limits::Class::Done);
        }

        let (identifier, suppression) = match decision {
            Admission::Send => (notification_id, None),
            Admission::Collapse { .. } | Admission::Withheld { .. } => {
                // Nothing is sent, and the request is still retained: section 16's *the host
                // retains every request and reports suppression locally* is this row. A withheld
                // signal has no update to name, so its row carries no suppression and says why.
                let (suppression, detail) = match decision {
                    Admission::Collapse { suppression } => (
                        Some(suppression),
                        "the destination is over this host's own rate policy, so this \
                         collapsed into an attention update",
                    ),
                    _ => (
                        None,
                        "an agent's signal is past the half of the allowance that signals \
                         may use, so nothing was sent and no attention update was opened",
                    ),
                };
                return Ok(Some((
                    DeliveryRecord {
                        notification_id,
                        event: notice.event.clone(),
                        destination_id: destination.id.clone(),
                        state: DeliveryState::Collapsed,
                        privacy_generation: generation,
                        destination_digest,
                        authority_digest,
                        content: None,
                        payload_bytes: 0,
                        expires_at_ms: notice.expires_at_ms,
                        admitted_at_ms: TimestampMs::new(now_ms),
                        attempts: 0,
                        suppression,
                        detail: Some(detail.to_owned()),
                        dispatched: false,
                        signal,
                    },
                    Some(budget.stored()),
                    None,
                )));
            }
            Admission::OpenUpdate {
                update,
                suppression,
            } => (update, Some(suppression)),
        };

        let alert = if suppression.is_some() {
            // What goes out is the attention update, not the notification that was suppressed.
            PushAlert::AttentionUpdate
        } else {
            notice.alert
        };
        let (request, staged) = match self.build_request(
            notice,
            &push,
            &destination.id,
            identifier,
            alert,
            presentation,
            now_ms,
        ) {
            Ok((request, staged)) => (request, staged),
            Err(error) => {
                budget.release_collapse_window(&identifier);
                return Err(error);
            }
        };
        let content = preview::encode_request(&request)?;
        let payload_bytes = preview::provider_payload_bytes(&request)?;
        Ok(Some((
            DeliveryRecord {
                notification_id: identifier,
                event: notice.event.clone(),
                destination_id: destination.id.clone(),
                state: DeliveryState::Admitted,
                privacy_generation: generation,
                destination_digest,
                authority_digest,
                content: Some(content),
                payload_bytes,
                expires_at_ms: notice.expires_at_ms,
                admitted_at_ms: TimestampMs::new(now_ms),
                attempts: 0,
                suppression,
                detail: None,
                dispatched: false,
                signal,
            },
            Some(budget.stored()),
            staged,
        )))
    }

    /// Builds the request, moving the excess into a referenced encrypted object if it does not fit.
    ///
    /// Section 16's remedy in order: build it, measure the built body, and if it is over the
    /// bound put the detail somewhere else and build again. Nothing estimates and nothing trims.
    #[allow(clippy::too_many_arguments)]
    fn build_request(
        &mut self,
        notice: &Notice,
        push: &crate::destination::PushDestination,
        destination_id: &DestinationId,
        notification_id: NotificationId,
        alert: PushAlert,
        presentation: Presentation,
        now_ms: u64,
    ) -> Result<(PushDeliveryRequest, Option<StagedObject>)> {
        let collapse = collapse_id(&self.collapse_secret, &notice.collapse_group);
        let hints = PushPlatformHints {
            alert,
            urgency: notice.urgency,
        };
        let skeleton =
            |preview: Nullable<kr_protocol::mailbox::SealedEnvelope>| PushDeliveryRequest {
                collapse_id: collapse,
                expires_at_ms: notice.expires_at_ms,
                hints,
                notification_id,
                preview,
                sender_record_id: push.sender_record_id,
            };
        if !push.previews_enabled || presentation == Presentation::AlertOnly {
            // Section 16: disabling previews removes the recipient key from future notifications
            // while the generic alert remains. There is no preview and no key here at all. The
            // alert a pending question or approval owes while privacy mode is on is the same.
            let request = skeleton(Nullable::null());
            preview::check_payload_bound(&request)?;
            return Ok((request, None));
        }

        let body = PreviewBody {
            alert,
            rule: notice.rule.clone(),
            summary: notice.summary.clone(),
            session_id: notice
                .session_id
                .map_or_else(Nullable::null, Nullable::some),
            environment_id: notice
                .environment_id
                .map_or_else(Nullable::null, Nullable::some),
            detail_object: Nullable::null(),
            observed_at_ms: notice.observed_at_ms,
        };
        let target = PreviewTarget {
            recipient: push.preview_keys.current,
            revision: push.preview_keys.revision,
        };
        let envelope_id = EnvelopeId::new(Uuid::from_bytes(*uuid::Uuid::new_v4().as_bytes()));
        let first = preview::seal_preview(
            &self.preview_key,
            &target,
            envelope_id,
            &body,
            TimestampMs::new(now_ms),
            notice.expires_at_ms,
        )
        .and_then(|sealed| {
            let request = skeleton(Nullable::some(sealed.envelope));
            preview::check_payload_bound(&request)?;
            Ok(request)
        });
        match first {
            Ok(request) => Ok((request, None)),
            Err(DeliveryError::PreviewTooLarge { .. } | DeliveryError::PayloadTooLarge { .. }) => {
                // The detail stays on this host, encrypted, and the preview carries a reference to
                // it. It is not trimmed, and no ratio is applied to guess what would have fitted.
                //
                // The object is a mailbox object, sealed to the destination's stored-envelope key
                // through the ordinary envelope path, because section 16 keeps the preview key for
                // preview envelopes only. A destination that has registered no stored-envelope key
                // has nowhere for the excess to go, so the notification is refused rather than sent
                // with the detail cut out of it.
                let recipient = push.mailbox_key.ok_or(DeliveryError::NoPreviewKey(
                    "this destination has no stored-envelope key, so the excess detail of a \
                     preview has no encrypted object to move into",
                ))?;
                let detail_id = preview::detail_object_id(&self.collapse_secret, notification_id);
                let detail = kr_crypto::envelope::seal_envelope(
                    &self.mailbox_key,
                    &recipient,
                    &kr_protocol::mailbox::EnvelopePlaintext {
                        version: kr_protocol::mailbox::EnvelopeVersion::V1,
                        envelope_id: detail_id,
                        sender_key_id: kr_crypto::keys::key_id(
                            kr_protocol::pairing::KeyPurpose::StoredEnvelope,
                            self.mailbox_key.public().as_bytes(),
                        ),
                        recipient_key_id: kr_crypto::keys::key_id(
                            kr_protocol::pairing::KeyPurpose::StoredEnvelope,
                            recipient.as_bytes(),
                        ),
                        payload_type: kr_protocol::mailbox::MailboxPayloadType::StateReference,
                        created_at_ms: TimestampMs::new(now_ms),
                        expires_at_ms: notice.expires_at_ms,
                        grant_id: Nullable::null(),
                        environment_id: body.environment_id,
                        session_id: body.session_id,
                        session_epoch: Nullable::null(),
                        thread_id: Nullable::null(),
                        payload: kr_protocol::scalars::Bytes::new(body.canonical_bytes()?),
                    },
                )?;
                let staged = StagedObject {
                    envelope_id: detail_id,
                    destination_id: destination_id.clone(),
                    sealed: kr_cbor::to_canonical_vec(&detail)?,
                    expires_at_ms: notice.expires_at_ms,
                };
                let sealed = preview::seal_preview(
                    &self.preview_key,
                    &target,
                    envelope_id,
                    &body.referring_to(detail_id),
                    TimestampMs::new(now_ms),
                    notice.expires_at_ms,
                )?;
                let request = skeleton(Nullable::some(sealed.envelope));
                preview::check_payload_bound(&request)?;
                Ok((request, Some(staged)))
            }
            Err(other) => Err(other),
        }
    }

    fn build_external(
        &mut self,
        notice: &Notice,
        destination: &DestinationRecord,
        authority: &dyn RecipientAuthority,
        lines: &[ContentLine],
        generation: u64,
        now_ms: u64,
    ) -> Result<Option<DeliveryRecord>> {
        let external_destination = destination
            .as_external()
            .ok_or_else(|| DeliveryError::NoDestination(destination.id.to_string()))?;
        let rule = destination.require_rule()?;
        // Configuration is where it goes; the grant is what may go there. A rule whose grant has
        // been revoked admits nothing, and the destination's own configuration does not stand in
        // for it.
        let scope = authority
            .scope_for(rule)
            .ok_or_else(|| DeliveryError::NotAuthorised(destination.id.to_string()))?;
        if !notice.audience.admits(&scope) {
            return Ok(None);
        }
        let destination_digest = destination.binding_digest();
        let authority_digest = authority_digest(rule, Some(&scope));
        let notification_id = preview::fresh_notification_id();
        let message = external::compose(
            external_destination.kind,
            notice.alert,
            lines.to_vec(),
            &scope.line_filter(),
            &scope.sessions,
            external::delivery_id(external_destination, notification_id),
        )?;
        let content = serde_json::to_vec(&message_json(&message))
            .map_err(|error| DeliveryError::Encoding(error.to_string()))?;
        let payload_bytes = content.len() as u64;
        let signal = notice
            .signal
            .as_ref()
            .map(kr_cbor::to_canonical_vec)
            .transpose()?;
        Ok(Some(DeliveryRecord {
            notification_id,
            event: notice.event.clone(),
            destination_id: destination.id.clone(),
            state: DeliveryState::Admitted,
            privacy_generation: generation,
            destination_digest,
            authority_digest,
            content: Some(content),
            payload_bytes,
            expires_at_ms: notice.expires_at_ms,
            admitted_at_ms: TimestampMs::new(now_ms),
            attempts: 0,
            suppression: None,
            detail: None,
            dispatched: false,
            signal,
        }))
    }

    /// Returns whether a result produced under `generation` may be published.
    ///
    /// The privacy generation rule, applied where this crate publishes: exactly the generation in
    /// force, because an older one belongs to work privacy mode cancelled and a newer one to no
    /// generation this host has opened.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::LateResult`] when the generations differ.
    pub fn publish_under(&self, generation: u64) -> Result<()> {
        let in_force = self.journal.generation()?;
        if generation == in_force {
            Ok(())
        } else {
            Err(DeliveryError::LateResult {
                produced_under: generation,
                in_force,
            })
        }
    }

    /// Records what a restart found, keeping the dispatch fact apart from the authority.
    ///
    /// Two questions, and they have two answers. **Did it leave?** An attempt that was on the
    /// wire when this host stopped has an outcome nobody knows, and that stays true whatever has
    /// since happened to the authorisation: a revocation is not evidence about delivery. So every
    /// interrupted attempt is recorded as an unknown outcome, and section 23 leaves it there
    /// until a reconciliation asks what became of it. An interrupted external message becomes the
    /// duplicate-delivery uncertainty instead, because no question can resolve it. Either way the
    /// request goes: nothing will present it again.
    ///
    /// **May it still be sent?** That is what `still_authorised` answers, and it applies to the
    /// records nothing has dispatched. Section 24 resumes *only what is still authorised*, so a
    /// queued notification for a destination whose authorisation has ended is taken back; one
    /// that is still authorised stays in the outbox for the ordinary loop.
    ///
    /// # Errors
    ///
    /// Returns [`DeliveryError::JournalUnavailable`] when the journal cannot be written.
    pub fn reconcile(
        &mut self,
        still_authorised: &dyn Fn(&DestinationId) -> bool,
        now_ms: u64,
    ) -> Result<Vec<(NotificationId, DeliveryState)>> {
        let mut reconciled = Vec::new();
        for record in self.journal.unreconciled()? {
            if record.state != DeliveryState::InFlight {
                // Already recorded as unknown by an earlier pass. Saying so again would only move
                // its timestamps; what resolves it is a receipt, which a caller reads.
                continue;
            }
            let detail = if still_authorised(&record.destination_id) {
                "this host stopped while the attempt was on the wire, so its outcome is unknown \
                 and it is not retried automatically"
                    .to_owned()
            } else {
                "this host stopped while the attempt was on the wire and the authorisation has \
                 since ended; what became of the attempt is still unknown"
                    .to_owned()
            };
            let recorded = self.journal.record_attempt(&crate::journal::Transition {
                notification_id: record.notification_id,
                attempt: record.attempts.max(1),
                state: DeliveryState::OutcomeUnknown,
                started_at_ms: record.admitted_at_ms,
                settled_at_ms: Some(TimestampMs::new(now_ms)),
                next_attempt_at_ms: None,
                next: crate::push::NextAction::None,
                detail: Some(detail),
                suppression: None,
                // It was on the wire. Whether it arrived is the unknown; that it left is not.
                left_this_host: true,
                // This host stopping is not the destination's account of anything.
                reported_by_destination: false,
            })?;
            if recorded {
                // What the journal wrote, which is not always what was proposed: an external
                // message becomes the duplicate-delivery uncertainty rather than a question.
                let written = self
                    .journal
                    .delivery(record.notification_id)?
                    .map_or(DeliveryState::OutcomeUnknown, |held| held.state);
                reconciled.push((record.notification_id, written));
            }
        }
        for record in self.journal.undispatched()? {
            if still_authorised(&record.destination_id) {
                continue;
            }
            if self.journal.settle_undispatched(
                record.notification_id,
                DeliveryState::Revoked,
                "the authorisation ended before anything was dispatched",
                now_ms,
            )? {
                reconciled.push((record.notification_id, DeliveryState::Revoked));
            }
        }
        Ok(reconciled)
    }
}

/// Encodes a composed external message the way the journal keeps it.
///
/// It is a document rather than the [`ExternalMessage`] value because the provenance type belongs
/// to the worker's history filter and is not a wire type. What is kept is what an adapter needs to
/// send and what a person needs to read afterwards.
#[must_use]
pub fn message_json(message: &ExternalMessage) -> serde_json::Value {
    serde_json::json!({
        "alert": message.alert.as_str(),
        "body": message.body,
        "delivery_id": message.delivery_id,
        "interval": {
            "from_ms": message.provenance.interval.from_ms.to_string(),
            "to_ms": message.provenance.interval.to_ms.to_string(),
        },
        "resources": message.provenance.resources,
        "withheld": message
            .withheld
            .iter()
            .map(|(reason, count)| serde_json::json!([reason.as_str(), count.to_string()]))
            .collect::<Vec<_>>(),
    })
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use super::*;
    use crate::destination::{
        DestinationKind, ExternalDestination, Idempotency, PreviewKeys, PushDestination,
    };
    use kr_crypto::keys::NotificationPreviewKeyPair;
    use kr_protocol::ids::{InstallationId, PushSenderRecordId};

    /// A recipient whose grant holds every right a notice can ask for, from the beginning of time,
    /// over the sessions it names, or over every session when it names none.
    #[derive(Debug)]
    struct Everything(BTreeSet<SessionId>);

    impl Everything {
        fn scope(&self) -> RecipientScope {
            RecipientScope {
                viewer: ViewerScope::owner(),
                sessions: if self.0.is_empty() {
                    SessionSelector::Any
                } else {
                    SessionSelector::These {
                        session_ids: self.0.iter().copied().collect(),
                    }
                },
                rights: [
                    ActionRight::SessionView,
                    ActionRight::AutomationManage,
                    ActionRight::HostManage,
                ]
                .into_iter()
                .collect(),
                grant_id: GrantId::new(Uuid::from_bytes([9; 16])),
                recipient: DeviceId::new(Uuid::from_bytes([10; 16])),
                history_from_ms: 0,
            }
        }
    }

    impl RecipientAuthority for Everything {
        fn scope_for(&self, _rule: &DeliveryRule) -> Option<RecipientScope> {
            Some(self.scope())
        }

        fn device_scope(&self, _destination: &DestinationRecord) -> Option<RecipientScope> {
            Some(self.scope())
        }
    }

    #[derive(Debug)]
    struct Revoked;

    impl RecipientAuthority for Revoked {
        fn scope_for(&self, _rule: &DeliveryRule) -> Option<RecipientScope> {
            None
        }

        fn device_scope(&self, _destination: &DestinationRecord) -> Option<RecipientScope> {
            None
        }
    }

    /// The audience of a condition in session one first seen at `at_ms`.
    fn audience(at_ms: u64) -> Audience {
        Audience::Sessions {
            sessions: vec![session(1)],
            at_ms,
        }
    }

    fn session(byte: u8) -> SessionId {
        SessionId::new(Uuid::from_bytes([byte; 16]))
    }

    fn producer() -> Producer {
        Producer::new(
            DeliveryJournal::in_memory().expect("a journal"),
            NotificationPreviewKeyPair::generate().expect("a keypair"),
            kr_crypto::keys::StoredEnvelopeKeyPair::generate().expect("a keypair"),
        )
        .expect("a producer")
    }

    /// The scope every test in this module consumes under: one store, one cursor.
    const SCOPE: &str = "session-1";

    /// A push destination, with the two device keypairs a test needs to open what it built.
    fn push_destination_with_keys(
        id: &str,
        previews_enabled: bool,
        mailbox_key: Option<kr_crypto::keys::StoredEnvelopeKeyPair>,
    ) -> (
        DestinationRecord,
        NotificationPreviewKeyPair,
        Option<kr_crypto::keys::StoredEnvelopeKeyPair>,
    ) {
        let device = NotificationPreviewKeyPair::generate().expect("a keypair");
        let record = DestinationRecord {
            id: DestinationId::new(id).expect("an identifier"),
            destination: Destination::Push(Box::new(PushDestination {
                installation_id: InstallationId::new(Uuid::from_bytes([2; 16])),
                sender_record_id: PushSenderRecordId::new(Uuid::from_bytes([3; 16])),
                preview_keys: PreviewKeys::only(*device.public(), 1),
                previews_enabled,
                mailbox_key: mailbox_key.as_ref().map(|pair| *pair.public()),
            })),
            rule: Some(DeliveryRule {
                name: "anything that wants a person".to_owned(),
                grant_id: None,
            }),
            enabled: true,
            configured_at_ms: TimestampMs::new(1),
        };
        (record, device, mailbox_key)
    }

    fn push_destination(id: &str, previews_enabled: bool) -> DestinationRecord {
        let device = NotificationPreviewKeyPair::generate().expect("a keypair");
        DestinationRecord {
            id: DestinationId::new(id).expect("an identifier"),
            destination: Destination::Push(Box::new(PushDestination {
                installation_id: InstallationId::new(Uuid::from_bytes([2; 16])),
                sender_record_id: PushSenderRecordId::new(Uuid::from_bytes([3; 16])),
                preview_keys: PreviewKeys::only(*device.public(), 1),
                previews_enabled,
                mailbox_key: Some(
                    *kr_crypto::keys::StoredEnvelopeKeyPair::generate()
                        .expect("a keypair")
                        .public(),
                ),
            })),
            rule: Some(DeliveryRule {
                name: "anything that wants a person".to_owned(),
                grant_id: None,
            }),
            enabled: true,
            configured_at_ms: TimestampMs::new(1),
        }
    }

    fn webhook(id: &str) -> DestinationRecord {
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

    /// An announcement about a condition in session one, whose line is `text`.
    fn announcement(text: Text) -> Announcement {
        Announcement {
            key: kr_protocol::attention::AttentionKey::new("attention.pending_approval/x")
                .expect("a key"),
            number: 7,
            rule: AttentionRule::PendingApproval,
            level: AttentionLevel::Urgent,
            routing: kr_protocol::attention::AttentionRouting::OwnerPolicy,
            session_id: Some(session(1)),
            text,
            by_signal: false,
        }
    }

    /// A notice from an announcement carries the host's own words, and none of a session's text:
    /// the attention store names where a session's text is, and this journal never copies it.
    #[test]
    fn a_notice_from_an_announcement_carries_no_session_text() {
        let from_record = Notice::from_announcement(
            &announcement(Text::Record(kr_attention::EventCursor::in_session(
                session(1),
                kr_protocol::attention::AttentionSource::Questions,
                3,
            ))),
            audience(0),
            1_000,
        );
        assert_eq!(from_record.summary, "");
        assert_eq!(from_record.session_id, Some(session(1)));
        assert_eq!(from_record.rule, "attention.pending_approval");
        let from_host = Notice::from_announcement(
            &announcement(Text::Host("the workflow is paused".to_owned())),
            audience(0),
            1_000,
        );
        assert_eq!(from_host.summary, "the workflow is paused");
    }

    fn notice(now_ms: u64) -> Notice {
        Notice {
            event: EventKey::announcement(Some(session(1)), "attention.pending_approval/x", 7),
            alert: PushAlert::ApprovalWaiting,
            urgency: PushUrgency::Attention,
            rule: "attention.pending_approval".to_owned(),
            summary: "an approval is waiting".to_owned(),
            session_id: Some(session(1)),
            environment_id: None,
            observed_at_ms: TimestampMs::new(now_ms),
            collapse_group: "session-1/attention.pending_approval".to_owned(),
            expires_at_ms: TimestampMs::new(now_ms + DEFAULT_NOTIFICATION_LIFETIME_MS),
            audience: audience(0),
            signal: None,
        }
    }

    fn take_the_event(producer: &mut Producer, notice: &Notice) {
        let taken = notice.taken(7).expect("an event record");
        producer
            .take(EventSource::Attention, SCOPE, &[taken], 7, 1_000)
            .expect("a page");
    }

    /// An external message is composed from lines, and a recovery pass cannot ask the source for
    /// them again: the cursor has moved. So they are committed with the cursor and the message is
    /// still complete after a crash.
    #[test]
    fn a_host_that_stopped_before_producing_an_external_message_still_has_its_lines() {
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join("delivery.sqlite3");
        let destination = webhook("hook");
        let notice = notice(1_000);
        let lines = vec![ContentLine {
            session_id: Some(session(1)),
            produced_at_ms: Some(900),
            text: "the build failed".to_owned(),
        }];
        {
            let mut producer = Producer::new(
                DeliveryJournal::open(&path).expect("a journal"),
                NotificationPreviewKeyPair::generate().expect("a keypair"),
                kr_crypto::keys::StoredEnvelopeKeyPair::generate().expect("a keypair"),
            )
            .expect("a producer");
            producer
                .journal_mut()
                .configure_destination(&destination)
                .expect("a destination");
            let taken = notice
                .taken_with(7, lines.clone())
                .expect("an event record");
            producer
                .take(EventSource::Attention, SCOPE, &[taken], 7, 1_000)
                .expect("a page");
            // and then this host stops, before it produced anything.
        }
        let mut producer = Producer::new(
            DeliveryJournal::open(&path).expect("a journal"),
            NotificationPreviewKeyPair::generate().expect("a keypair"),
            kr_crypto::keys::StoredEnvelopeKeyPair::generate().expect("a keypair"),
        )
        .expect("a producer");
        let finished = producer
            .finish_pending(
                std::slice::from_ref(&destination),
                &Everything([session(1)].into_iter().collect()),
                2_000,
            )
            .expect("a recovery pass");
        assert_eq!(finished.admitted, 1);
        let record = producer.journal().deliveries().expect("a read").remove(0);
        let body = String::from_utf8(record.content.expect("the message")).expect("text");
        assert!(
            body.contains("the build failed"),
            "the lines committed with the cursor are the lines the message carries: {body}"
        );
    }

    /// An event nobody notifies about is decided as it is taken, and one that does notify
    /// commits what it will be built from before the cursor moves past it.
    #[test]
    fn an_event_is_decided_or_committed_with_everything_it_needs() {
        let mut producer = producer();
        let notice = notice(1_000);
        let quiet = EventKey::announcement(None, "a-quiet-item", 8);
        producer
            .take(
                EventSource::Attention,
                SCOPE,
                &[
                    observed(quiet.clone(), 1, None, TimestampMs::new(900)),
                    notice
                        .taken_with(
                            2,
                            vec![ContentLine {
                                session_id: None,
                                produced_at_ms: Some(900),
                                text: "a line".to_owned(),
                            }],
                        )
                        .expect("an event record"),
                ],
                2,
                1_000,
            )
            .expect("a page");
        let pending = producer.journal().pending_events(0, 10).expect("a read");
        assert_eq!(pending.len(), 1, "only the one with something to produce");
        assert_eq!(pending[0].key, notice.event);
        let production = kr_cbor::from_canonical_slice::<Production>(
            &pending[0].notice,
            &kr_cbor::Limits::DEFAULT,
        )
        .expect("the production inputs");
        assert_eq!(production.notice, notice);
        assert_eq!(production.lines.len(), 1);
        assert!(
            producer.journal().has_event(&quiet).expect("a read"),
            "the quiet event is still taken, and still holds the cursor's claim"
        );
    }

    #[test]
    fn nothing_is_produced_for_an_event_this_journal_has_not_taken() {
        let mut producer = producer();
        let destination = push_destination("phone", true);
        producer
            .journal_mut()
            .configure_destination(&destination)
            .expect("a destination");
        let error = producer
            .produce(
                &notice(1_000),
                std::slice::from_ref(&destination),
                &Everything(BTreeSet::new()),
                &[],
                1_000,
            )
            .expect_err("the event comes first");
        assert!(matches!(error, DeliveryError::NoUnderlyingEvent(_)));
        assert!(
            producer.journal().deliveries().expect("a read").is_empty(),
            "nothing was written beside the event"
        );
    }

    #[test]
    fn a_notification_is_produced_from_the_event_once_it_has_been_taken() {
        let mut producer = producer();
        let destination = push_destination("phone", true);
        producer
            .journal_mut()
            .configure_destination(&destination)
            .expect("a destination");
        let notice = notice(1_000);
        take_the_event(&mut producer, &notice);
        let produced = producer
            .produce(
                &notice,
                std::slice::from_ref(&destination),
                &Everything(BTreeSet::new()),
                &[],
                1_000,
            )
            .expect("a notification");
        assert_eq!(produced.admitted, 1);
        let records = producer.journal().deliveries().expect("a read");
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].state, DeliveryState::Admitted);
        assert!(records[0].payload_bytes > 0);
    }

    #[test]
    fn a_destination_with_previews_disabled_gets_the_alert_and_no_recipient_key() {
        let mut producer = producer();
        let destination = push_destination("phone", false);
        producer
            .journal_mut()
            .configure_destination(&destination)
            .expect("a destination");
        let notice = notice(1_000);
        take_the_event(&mut producer, &notice);
        producer
            .produce(
                &notice,
                std::slice::from_ref(&destination),
                &Everything(BTreeSet::new()),
                &[],
                1_000,
            )
            .expect("a notification");
        let record = producer.journal().deliveries().expect("a read").remove(0);
        let request: PushDeliveryRequest =
            serde_json::from_slice(&record.content.expect("the built body")).expect("a request");
        assert!(
            !request.preview.is_present(),
            "the recipient key is removed from future notifications"
        );
        assert_eq!(request.hints.alert, PushAlert::ApprovalWaiting);
        assert!(request.preview_is_well_formed());
    }

    #[test]
    fn nothing_about_the_work_travels_outside_the_seal() {
        let mut producer = producer();
        let destination = push_destination("phone", true);
        producer
            .journal_mut()
            .configure_destination(&destination)
            .expect("a destination");
        let mut notice = notice(1_000);
        notice.summary = "deploy the production database".to_owned();
        notice.collapse_group = "kalareach-secret-project/attention.pending_approval".to_owned();
        take_the_event(&mut producer, &notice);
        producer
            .produce(
                &notice,
                std::slice::from_ref(&destination),
                &Everything(BTreeSet::new()),
                &[],
                1_000,
            )
            .expect("a notification");
        let record = producer.journal().deliveries().expect("a read").remove(0);
        let body = String::from_utf8(record.content.expect("the built body")).expect("text");
        assert!(
            !body.contains("deploy the production database"),
            "no command text in plaintext"
        );
        assert!(
            !body.contains("kalareach-secret-project"),
            "the collapse identifier reveals no project name"
        );
        assert!(
            body.contains("approval_waiting"),
            "the alert is one of the six"
        );
    }

    #[test]
    fn an_external_destination_whose_grant_is_gone_sends_nothing() {
        let mut producer = producer();
        let destination = webhook("hook");
        producer
            .journal_mut()
            .configure_destination(&destination)
            .expect("a destination");
        let notice = notice(1_000);
        take_the_event(&mut producer, &notice);
        let produced = producer
            .produce(
                &notice,
                std::slice::from_ref(&destination),
                &Revoked,
                &[ContentLine {
                    session_id: Some(session(1)),
                    produced_at_ms: Some(900),
                    text: "a command failed".to_owned(),
                }],
                1_000,
            )
            .expect("a decision");
        assert_eq!(produced.admitted, 0);
        assert_eq!(produced.refused.len(), 1);
        let deliveries = producer.journal().deliveries().expect("a read");
        assert_eq!(deliveries.len(), 1);
        assert_eq!(deliveries[0].state, DeliveryState::Refused);
    }

    /// A recipient that is not the owner is told a generic alert its audience admits, however its
    /// history or rights are cut: a history cursor, no retained history and no `session.view` do
    /// not turn the alert away, because it holds no line of any session. The control: the same
    /// recipients are not told of a notice whose audience they are outside of.
    #[test]
    fn an_external_destination_is_told_a_generic_alert_by_a_recipient_whose_scope_is_narrow() {
        use kr_protocol::grant::HistoryScope;
        use kr_protocol::scalars::{CanonicalSet, Nullable};

        #[derive(Debug)]
        struct Narrow(RecipientScope);

        impl RecipientAuthority for Narrow {
            fn scope_for(&self, _rule: &DeliveryRule) -> Option<RecipientScope> {
                Some(self.0.clone())
            }

            fn device_scope(&self, _destination: &DestinationRecord) -> Option<RecipientScope> {
                Some(self.0.clone())
            }
        }

        let no_history = HistoryScope {
            lower_bound_ms: Nullable::null(),
            include_live_screen: false,
            named_questions: CanonicalSet::new(),
            named_approvals: CanonicalSet::new(),
        };
        let workflow_grant = GrantId::new(Uuid::from_bytes([9; 16]));
        let scope = |rights: &[ActionRight], viewer: ViewerScope, from: u64| RecipientScope {
            viewer,
            sessions: SessionSelector::Any,
            rights: rights.iter().copied().collect(),
            grant_id: workflow_grant,
            recipient: DeviceId::new(Uuid::from_bytes([10; 16])),
            history_from_ms: from,
        };
        let cases = [
            (
                "a history cursor",
                scope(
                    &[ActionRight::AutomationManage],
                    ViewerScope::from_history(
                        &HistoryScope {
                            lower_bound_ms: Nullable::some(TimestampMs::new(500)),
                            include_live_screen: true,
                            named_questions: CanonicalSet::new(),
                            named_approvals: CanonicalSet::new(),
                        },
                        true,
                    ),
                    500,
                ),
            ),
            (
                "no retained history and no session.view",
                scope(
                    &[ActionRight::AutomationManage],
                    ViewerScope::from_history(&no_history, false),
                    0,
                ),
            ),
        ];
        for (name, narrow) in cases {
            let mut producer = producer();
            let destination = webhook("hook");
            producer
                .journal_mut()
                .configure_destination(&destination)
                .expect("a destination");
            let mut notice = notice(1_000);
            notice.audience = Audience::Automation {
                grant: Some(workflow_grant),
                at_ms: 900,
            };
            take_the_event(&mut producer, &notice);
            let produced = producer
                .produce(
                    &notice,
                    std::slice::from_ref(&destination),
                    &Narrow(narrow.clone()),
                    &[],
                    1_000,
                )
                .expect("a decision");
            assert_eq!(produced.admitted, 1, "{name}: told of the workflow's pause");
            let record = producer.journal().deliveries().expect("a read").remove(0);
            let body = String::from_utf8(record.content.expect("the built body")).expect("text");
            assert!(body.contains("does not make it private"), "{name}");

            // The control: a workflow under another grant is not this recipient's to be told of.
            let mut other = notice.clone();
            other.event = EventKey::announcement(Some(session(1)), "attention.other/x", 2);
            other.audience = Audience::Automation {
                grant: Some(GrantId::new(Uuid::from_bytes([11; 16]))),
                at_ms: 900,
            };
            producer
                .take(
                    EventSource::Attention,
                    SCOPE,
                    &[other.taken(8).expect("an event record")],
                    8,
                    1_000,
                )
                .expect("a page");
            let produced = producer
                .produce(
                    &other,
                    std::slice::from_ref(&destination),
                    &Narrow(narrow),
                    &[],
                    1_000,
                )
                .expect("a decision");
            assert_eq!(produced.admitted, 0, "{name}: not told of another's");
        }
    }

    #[test]
    fn an_external_message_carries_the_notice_that_its_recipients_can_read_it() {
        let mut producer = producer();
        let destination = webhook("hook");
        producer
            .journal_mut()
            .configure_destination(&destination)
            .expect("a destination");
        let notice = notice(1_000);
        take_the_event(&mut producer, &notice);
        producer
            .produce(
                &notice,
                std::slice::from_ref(&destination),
                &Everything([session(1)].into_iter().collect()),
                &[ContentLine {
                    session_id: Some(session(1)),
                    produced_at_ms: Some(900),
                    text: "a command failed".to_owned(),
                }],
                1_000,
            )
            .expect("a message");
        let record = producer.journal().deliveries().expect("a read").remove(0);
        let body = String::from_utf8(record.content.expect("the built body")).expect("text");
        assert!(body.contains("does not make it private"));
    }

    #[test]
    fn the_burst_is_admitted_and_the_rest_collapse_with_every_request_retained() {
        let mut producer = producer();
        let destination = push_destination("phone", true);
        producer
            .journal_mut()
            .configure_destination(&destination)
            .expect("a destination");
        for number in 0..25u64 {
            let mut notice = notice(1_000);
            notice.event =
                EventKey::announcement(Some(session(1)), "attention.pending_approval/x", number);
            let taken = notice.taken(number).expect("an event record");
            producer
                .take(EventSource::Attention, SCOPE, &[taken], number, 1_000)
                .expect("a page");
            producer
                .produce(
                    &notice,
                    std::slice::from_ref(&destination),
                    &Everything(BTreeSet::new()),
                    &[],
                    1_000,
                )
                .expect("a decision");
        }
        let records = producer.journal().deliveries().expect("a read");
        assert_eq!(records.len(), 25, "every request is retained");
        let collapsed = records
            .iter()
            .filter(|record| record.state == DeliveryState::Collapsed)
            .count();
        assert_eq!(collapsed, 4, "four collapsed into the one attention update");
        let update = records
            .iter()
            .find(|record| record.suppression.is_some() && record.content.is_some())
            .expect("one attention update went out");
        let request: PushDeliveryRequest =
            serde_json::from_slice(update.content.as_ref().expect("a body")).expect("a request");
        assert_eq!(request.hints.alert, PushAlert::AttentionUpdate);
    }

    #[test]
    fn a_result_from_an_earlier_generation_is_not_published() {
        let mut producer = producer();
        assert!(producer.publish_under(0).is_ok());
        producer.journal_mut().fence(1).expect("a fence");
        assert!(matches!(
            producer.publish_under(0),
            Err(DeliveryError::LateResult {
                produced_under: 0,
                in_force: 1
            })
        ));
        assert!(producer.publish_under(1).is_ok());
    }

    #[test]
    fn a_fenced_environment_produces_nothing() {
        let mut producer = producer();
        let destination = push_destination("phone", true);
        producer
            .journal_mut()
            .configure_destination(&destination)
            .expect("a destination");
        let notice = notice(1_000);
        take_the_event(&mut producer, &notice);
        producer.journal_mut().fence(1).expect("a fence");
        assert!(matches!(
            producer.produce(
                &notice,
                std::slice::from_ref(&destination),
                &Everything(BTreeSet::new()),
                &[],
                1_000
            ),
            Err(DeliveryError::Fenced)
        ));
    }

    /// A host that stopped with two attempts on the wire, one to a paired device and one to a
    /// webhook, finds both on restart. Neither is sent again and neither keeps its request: the
    /// notification becomes the outcome nobody knows, which a status question can still resolve,
    /// and the external message the duplicate-delivery uncertainty, which nothing can. Privacy
    /// cleanup afterwards finds no request left anywhere and still reports both as copies this
    /// host cannot take back.
    #[test]
    fn an_interrupted_attempt_keeps_no_request_through_recovery_and_privacy_cleanup() {
        let mut producer = producer();
        let phone = push_destination("phone", true);
        let hook = webhook("hook");
        for destination in [&phone, &hook] {
            producer
                .journal_mut()
                .configure_destination(destination)
                .expect("a destination");
        }
        let notice = notice(1_000);
        take_the_event(&mut producer, &notice);
        producer
            .produce(
                &notice,
                &[phone.clone(), hook.clone()],
                &Everything([session(1)].into_iter().collect()),
                &[ContentLine {
                    session_id: Some(session(1)),
                    produced_at_ms: Some(900),
                    text: "a command failed".to_owned(),
                }],
                1_000,
            )
            .expect("a decision");
        let admitted = producer.journal().deliveries().expect("a read");
        assert_eq!(admitted.len(), 2);
        for record in &admitted {
            assert!(
                matches!(
                    producer
                        .journal_mut()
                        .claim(record.notification_id, 1_000)
                        .expect("a claim"),
                    crate::journal::Claim::Taken(_)
                ),
                "both attempts are on the wire"
            );
        }
        // And this host stops. The restart finds both in flight.
        let reconciled = producer
            .reconcile(&|_: &DestinationId| true, 2_000)
            .expect("a recovery pass");
        assert_eq!(reconciled.len(), 2);
        for (notification_id, reported) in &reconciled {
            let held = producer
                .journal()
                .delivery(*notification_id)
                .expect("a read")
                .expect("the record");
            assert_eq!(*reported, held.state, "recovery reports what it wrote");
        }
        let state_of = |producer: &Producer, destination: &DestinationRecord| {
            producer
                .journal()
                .deliveries()
                .expect("a read")
                .into_iter()
                .find(|record| record.destination_id == destination.id)
                .expect("the record")
        };
        let notification = state_of(&producer, &phone);
        assert_eq!(notification.state, DeliveryState::OutcomeUnknown);
        assert!(
            notification.content.is_none(),
            "an unknown outcome keeps no request"
        );
        let message = state_of(&producer, &hook);
        assert_eq!(message.state, DeliveryState::DuplicateUncertain);
        assert!(message.content.is_none(), "nor does a marked uncertainty");
        assert!(
            producer
                .journal()
                .due(3_000, 10)
                .expect("a read")
                .is_empty(),
            "nothing is presented again"
        );
        assert_eq!(
            producer.journal().outstanding().expect("a count"),
            1,
            "the notification is outstanding until a question resolves it"
        );

        let journal = producer.journal_mut();
        journal.fence(1).expect("a fence");
        journal.cancel_undispatched(3_000).expect("a cancellation");
        journal.remove_retained().expect("a removal");
        assert!(
            journal
                .deliveries()
                .expect("a read")
                .iter()
                .all(|record| record.content.is_none())
        );
        assert_eq!(journal.outstanding().expect("a count"), 1);
        let exported = journal.exported().expect("a read");
        assert_eq!(
            exported.len(),
            2,
            "both are copies this host cannot take back"
        );
        assert!(
            exported
                .iter()
                .any(|copy| copy.destination_id == phone.id && copy.kind == "notification")
        );
        assert!(
            exported
                .iter()
                .any(|copy| copy.destination_id == hook.id && copy.kind == "webhook message")
        );
    }

    /// A full page of notices this build cannot read does not hide the event behind it: recovery
    /// walks every page in the order the events were taken, leaves the unreadable ones pending
    /// where a person can see them, and finishes the one after them.
    #[test]
    fn unreadable_notices_do_not_hide_the_event_taken_after_them() {
        let mut producer = producer();
        let destination = push_destination("phone", true);
        producer
            .journal_mut()
            .configure_destination(&destination)
            .expect("a destination");
        let unreadable = MAX_PENDING_PER_PAGE as u64;
        let mut taken: Vec<TakenEvent> = (1..=unreadable)
            .map(|number| TakenEvent {
                key: EventKey::announcement(Some(session(1)), "attention.unreadable/x", number),
                source_cursor: number,
                session_id: Some(session(1)),
                recorded_at_ms: TimestampMs::new(1_000),
                notice: b"not a notice this build wrote".to_vec(),
            })
            .collect();
        let readable = notice(1_000);
        taken.push(readable.taken(unreadable + 1).expect("an event record"));
        producer
            .take(EventSource::Attention, SCOPE, &taken, unreadable + 1, 1_000)
            .expect("a page");

        let finished = producer
            .finish_pending(
                std::slice::from_ref(&destination),
                &Everything(BTreeSet::new()),
                2_000,
            )
            .expect("a recovery pass");
        assert_eq!(
            finished.admitted, 1,
            "the readable notice behind them was finished"
        );
        assert_eq!(
            producer.journal().pending_count().expect("a count"),
            unreadable,
            "the unreadable ones stay pending rather than being dropped"
        );
        assert_eq!(
            producer
                .journal()
                .deliveries_for(&readable.event)
                .expect("a read")
                .len(),
            1
        );
    }

    #[test]
    fn a_host_that_stopped_before_producing_finishes_the_event_on_the_next_pass() {
        // The cursor has already moved past the event, so nothing upstream will offer it again.
        // The notice committed with it is what makes the second transaction recoverable.
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join("delivery.sqlite3");
        let destination = push_destination("phone", true);
        let notice = notice(1_000);
        {
            let mut producer = Producer::new(
                DeliveryJournal::open(&path).expect("a journal"),
                NotificationPreviewKeyPair::generate().expect("a keypair"),
                kr_crypto::keys::StoredEnvelopeKeyPair::generate().expect("a keypair"),
            )
            .expect("a producer");
            producer
                .journal_mut()
                .configure_destination(&destination)
                .expect("a destination");
            take_the_event(&mut producer, &notice);
            // and then this host stops.
        }
        let mut producer = Producer::new(
            DeliveryJournal::open(&path).expect("a journal"),
            NotificationPreviewKeyPair::generate().expect("a keypair"),
            kr_crypto::keys::StoredEnvelopeKeyPair::generate().expect("a keypair"),
        )
        .expect("a producer");
        assert_eq!(
            producer
                .journal()
                .pending_events(0, 10)
                .expect("a read")
                .len(),
            1,
            "the event is waiting, with the notice it was taken with"
        );
        let finished = producer
            .finish_pending(
                std::slice::from_ref(&destination),
                &Everything(BTreeSet::new()),
                2_000,
            )
            .expect("a recovery pass");
        assert_eq!(finished.admitted, 1);
        assert_eq!(producer.journal().deliveries().expect("a read").len(), 1);
        assert!(
            producer
                .journal()
                .pending_events(0, 10)
                .expect("a read")
                .is_empty()
        );
    }

    #[test]
    fn an_event_that_warrants_no_notification_is_still_taken_and_still_finished() {
        let mut producer = producer();
        let key = EventKey::announcement(None, "a-quiet-item", 4);
        producer
            .take(
                EventSource::Attention,
                SCOPE,
                &[observed(key.clone(), 3, None, TimestampMs::new(900))],
                3,
                1_000,
            )
            .expect("a page");
        assert!(
            producer
                .journal()
                .pending_events(0, 10)
                .expect("a read")
                .is_empty(),
            "an event nobody notifies about is decided as it is taken, not left pending"
        );
        assert!(
            producer.journal().has_event(&key).expect("a read"),
            "it is still an event this journal has taken"
        );
        producer
            .finish_pending(&[], &Everything(BTreeSet::new()), 1_000)
            .expect("a recovery pass");
        assert!(producer.journal().deliveries().expect("a read").is_empty());
    }

    #[test]
    fn an_expired_pending_notice_does_not_block_recovery() {
        let mut producer = Producer::new(
            DeliveryJournal::in_memory().expect("a journal"),
            NotificationPreviewKeyPair::generate().expect("a keypair"),
            kr_crypto::keys::StoredEnvelopeKeyPair::generate().expect("a keypair"),
        )
        .expect("a producer");
        let (destination, _, _) = push_destination_with_keys("phone", true, None);
        let notice = notice(1);
        let taken = notice.taken_with(1, Vec::new()).expect("an event record");
        producer
            .take(EventSource::Attention, "session-1", &[taken], 1, 1_000)
            .expect("a page");

        assert_eq!(
            producer
                .journal()
                .pending_events(0, 10)
                .expect("read")
                .len(),
            1
        );

        // Run recovery at a time well past expiry
        let far_future = notice.expires_at_ms.get() + 10_000;
        let finished = producer
            .finish_pending(&[destination], &Everything(BTreeSet::new()), far_future)
            .expect("finish pending succeeds despite expired notice");
        assert_eq!(finished.admitted, 0);
        assert_eq!(finished.refused.len(), 1);

        // Verify no pending events remain
        assert!(
            producer
                .journal()
                .pending_events(0, 10)
                .expect("read")
                .is_empty(),
            "the expired notice is settled and removed from pending"
        );
    }

    #[test]
    fn a_preview_that_does_not_fit_moves_its_detail_into_an_encrypted_object() {
        let host_mailbox = kr_crypto::keys::StoredEnvelopeKeyPair::generate().expect("a keypair");
        let host_mailbox_public = *host_mailbox.public();
        let mut producer = Producer::new(
            DeliveryJournal::in_memory().expect("a journal"),
            NotificationPreviewKeyPair::generate().expect("a keypair"),
            host_mailbox,
        )
        .expect("a producer");
        let device_mailbox = kr_crypto::keys::StoredEnvelopeKeyPair::generate().expect("a keypair");
        let (destination, device_preview, device_mailbox) =
            push_destination_with_keys("phone", true, Some(device_mailbox));
        let device_mailbox = device_mailbox.expect("the device's mailbox keypair");
        producer
            .journal_mut()
            .configure_destination(&destination)
            .expect("a destination");
        let mut notice = notice(1_000);
        // Long enough that the built provider payload is over the bound.
        notice.summary = "x".repeat(1_400);
        take_the_event(&mut producer, &notice);
        let produced = producer
            .produce(
                &notice,
                std::slice::from_ref(&destination),
                &Everything(BTreeSet::new()),
                &[],
                1_000,
            )
            .expect("a notification");
        assert_eq!(
            produced.admitted, 1,
            "the remedy is applied rather than the notification refused"
        );
        let record = producer.journal().deliveries().expect("a read").remove(0);
        let request: PushDeliveryRequest =
            serde_json::from_slice(record.content.as_ref().expect("a body")).expect("a request");
        assert!(request.preview_is_well_formed());
        let body = crate::preview::open_preview(
            &device_preview,
            producer.preview_public(),
            request.preview.as_ref().expect("a preview"),
            1_500,
        )
        .expect("the preview opens");
        assert_eq!(body.summary, "", "the text moved out of the preview");
        let detail_id = *body.detail_object.as_ref().expect("a reference");

        // The detail is a mailbox object on this host, sealed to the device's stored-envelope key
        // and not to its preview key, and it opens to the whole body.
        let sealed: kr_protocol::mailbox::SealedEnvelope = kr_cbor::from_canonical_slice(
            &producer
                .journal()
                .object(detail_id)
                .expect("a read")
                .expect("the object"),
            &kr_cbor::Limits::DEFAULT,
        )
        .expect("a sealed envelope");
        let opened = kr_crypto::envelope::open_envelope(
            &device_mailbox,
            &host_mailbox_public,
            &sealed,
            1_500,
        )
        .expect("the encrypted object opens");
        let detail: PreviewBody =
            kr_cbor::from_canonical_slice(opened.payload.as_slice(), &kr_cbor::Limits::DEFAULT)
                .expect("the whole body");
        assert_eq!(detail.summary.len(), 1_400, "nothing was trimmed");
        assert!(record.payload_bytes < kr_protocol::push::MAX_PROVIDER_PAYLOAD_BYTES);
    }

    #[test]
    fn an_oversized_notification_commits_its_encrypted_object_in_the_production_transaction() {
        let mut producer = producer();
        let device_mailbox = kr_crypto::keys::StoredEnvelopeKeyPair::generate().expect("a keypair");
        let (destination, device_preview, _) =
            push_destination_with_keys("phone", true, Some(device_mailbox));
        producer
            .journal_mut()
            .configure_destination(&destination)
            .expect("a destination");
        let mut notice = notice(1_000);
        notice.summary = "y".repeat(1_400);
        take_the_event(&mut producer, &notice);
        producer
            .produce(
                &notice,
                std::slice::from_ref(&destination),
                &Everything(BTreeSet::new()),
                &[],
                1_000,
            )
            .expect("produced");
        let record = producer.journal().deliveries().expect("a read").remove(0);
        let request: kr_protocol::push::PushDeliveryRequest =
            serde_json::from_slice(&record.content.expect("content")).expect("request");
        let sealed = request.preview.as_ref().expect("a preview envelope");
        let opened =
            preview::open_preview(&device_preview, producer.preview_public(), sealed, 1_000)
                .expect("opened preview");
        let detail_id = opened.detail_object.as_ref().expect("detail envelope id");
        let object_bytes = producer
            .journal()
            .object(*detail_id)
            .expect("read object")
            .expect("object exists in database");
        assert!(!object_bytes.is_empty());
    }

    #[test]
    fn a_destination_with_no_encrypted_object_refuses_an_oversized_notification() {
        let mut producer = producer();
        let (destination, _, _) = push_destination_with_keys("phone", true, None);
        producer
            .journal_mut()
            .configure_destination(&destination)
            .expect("a destination");
        let mut notice = notice(1_000);
        notice.summary = "x".repeat(1_400);
        take_the_event(&mut producer, &notice);
        let produced = producer
            .produce(
                &notice,
                std::slice::from_ref(&destination),
                &Everything(BTreeSet::new()),
                &[],
                1_000,
            )
            .expect("a decision");
        assert_eq!(produced.admitted, 0);
        assert_eq!(produced.refused.len(), 1);
        assert!(
            produced.refused[0].1.contains("encrypted object"),
            "the refusal says what is missing rather than trimming the text"
        );
        let deliveries = producer.journal().deliveries().expect("a read");
        assert_eq!(deliveries.len(), 1);
        assert_eq!(deliveries[0].state, DeliveryState::Refused);
        assert!(
            deliveries[0]
                .detail
                .as_deref()
                .unwrap()
                .contains("encrypted object")
        );
    }

    // ----- Taking announcements from the attention store ---------------------------------------

    use kr_attention::event::{EventCursor, EventKind, SourceEvent};
    use kr_attention::{Attention, Claimant, HostReading, Liveness};
    use kr_protocol::attention::AttentionSource;
    use kr_protocol::identity::{ProcessStartIdentity, ProcessStartSource};

    /// A wall-clock moment at noon UTC on the first day of the epoch: long before any journal in a
    /// test is lifted, so a decision made then is older than the lift.
    const NOON: u64 = 12 * 60 * 60 * 1_000;

    fn reading(continuous_ms: u64, wall_ms: u64) -> HostReading {
        HostReading::new(
            kr_attention::time::BootMark::from_bytes([7; 16]),
            continuous_ms,
            wall_ms,
            true,
        )
    }

    fn unknown(_: &ProcessStartIdentity) -> Liveness {
        Liveness::Unknown
    }

    fn store() -> Attention {
        Attention::in_memory(
            reading(0, NOON),
            &Claimant::new(
                ProcessStartIdentity::new(1, ProcessStartSource::LinuxProcStat, 1_001),
                &unknown,
            ),
        )
        .expect("an in-memory store")
    }

    /// A pending approval in session one, seen at `wall_ms`, which the store announces at once.
    fn raise_approval(attention: &mut Attention, sequence: u64, wall_ms: u64, request: &str) {
        attention
            .apply(
                &SourceEvent::new(
                    EventCursor::in_session(session(1), AttentionSource::Receipts, sequence),
                    TimestampMs::new(wall_ms),
                    EventKind::ApprovalRequested {
                        request_id: kr_protocol::ids::ApprovalRequestId::new(request)
                            .expect("an identifier"),
                        session_id: session(1),
                        summary: "write /etc/hosts".to_owned(),
                    },
                ),
                reading(0, wall_ms),
            )
            .expect("the store records the approval");
    }

    /// A command that failed in session one, seen at `wall_ms`: an announcement that is not a
    /// pending question or approval.
    fn raise_failure(attention: &mut Attention, sequence: u64, wall_ms: u64) {
        raise_failure_of(attention, sequence, wall_ms, "cargo test");
    }

    /// A pending approval in session one, seen and decided at `wall_ms` under the privacy state
    /// `stamp` says.
    fn raise_approval_under(
        attention: &mut Attention,
        sequence: u64,
        wall_ms: u64,
        request: &str,
        stamp: kr_attention::PrivacyStamp,
    ) {
        attention
            .apply(
                &SourceEvent::new(
                    EventCursor::in_session(session(1), AttentionSource::Receipts, sequence),
                    TimestampMs::new(wall_ms),
                    EventKind::ApprovalRequested {
                        request_id: kr_protocol::ids::ApprovalRequestId::new(request)
                            .expect("an identifier"),
                        session_id: session(1),
                        summary: "write /etc/hosts".to_owned(),
                    },
                ),
                reading(0, wall_ms).under(stamp),
            )
            .expect("the store records the approval");
    }

    /// A failure of `command` in session one, seen and decided at `wall_ms`, under the privacy state
    /// `stamp` says.
    fn raise_failure_under(
        attention: &mut Attention,
        sequence: u64,
        wall_ms: u64,
        command: &str,
        stamp: kr_attention::PrivacyStamp,
    ) {
        attention
            .apply(
                &SourceEvent::new(
                    EventCursor::in_session(session(1), AttentionSource::Receipts, sequence),
                    TimestampMs::new(wall_ms),
                    EventKind::CommandCompleted {
                        session_id: session(1),
                        command: command.to_owned(),
                        exit_code: 101,
                    },
                ),
                reading(0, wall_ms).under(stamp),
            )
            .expect("the store records the failure");
    }

    /// A failure of `command` in session one, seen at `wall_ms`.
    fn raise_failure_of(attention: &mut Attention, sequence: u64, wall_ms: u64, command: &str) {
        attention
            .apply(
                &SourceEvent::new(
                    EventCursor::in_session(session(1), AttentionSource::Receipts, sequence),
                    TimestampMs::new(wall_ms),
                    EventKind::CommandCompleted {
                        session_id: session(1),
                        command: command.to_owned(),
                        exit_code: 101,
                    },
                ),
                reading(0, wall_ms),
            )
            .expect("the store records the failure");
    }

    const NORMAL: PrivacyView = PrivacyView {
        generation: 0,
        private: false,
    };

    fn take(
        producer: &mut Producer,
        attention: &mut Attention,
        authority: &dyn RecipientAuthority,
        privacy: PrivacyView,
    ) -> Taken {
        producer
            .take_from_attention(attention, &|_| true, authority, SCOPE, privacy, 1_000)
            .expect("a take")
    }

    /// A recipient whose grant keeps the right to be told of the host and of automation and none
    /// to see a session, with no history of its own: what it may be sent is the host's own words.
    #[derive(Debug)]
    struct HostOnly;

    impl HostOnly {
        fn scope() -> RecipientScope {
            RecipientScope {
                viewer: ViewerScope::from_history(
                    &kr_protocol::grant::HistoryScope {
                        lower_bound_ms: Nullable::null(),
                        include_live_screen: false,
                        named_questions: CanonicalSet::new(),
                        named_approvals: CanonicalSet::new(),
                    },
                    false,
                ),
                sessions: SessionSelector::Any,
                rights: [ActionRight::AutomationManage, ActionRight::HostManage]
                    .into_iter()
                    .collect(),
                grant_id: GrantId::new(Uuid::from_bytes([9; 16])),
                recipient: DeviceId::new(Uuid::from_bytes([10; 16])),
                history_from_ms: 0,
            }
        }
    }

    impl RecipientAuthority for HostOnly {
        fn scope_for(&self, _rule: &DeliveryRule) -> Option<RecipientScope> {
            Some(Self::scope())
        }

        fn device_scope(&self, _destination: &DestinationRecord) -> Option<RecipientScope> {
            Some(Self::scope())
        }
    }

    /// Takes what `attention` announces for a webhook under `authority`, produces from it, and
    /// returns the one message the journal holds, with the notice's summary it was produced from.
    fn message_for(
        attention: &mut Attention,
        authority: &dyn RecipientAuthority,
    ) -> (String, String) {
        let mut producer = producer();
        let destination = webhook("hook");
        producer
            .journal_mut()
            .configure_destination(&destination)
            .expect("a destination");
        let taken = take(&mut producer, attention, authority, NORMAL);
        assert_eq!(taken.taken, 1, "the announcement is taken");
        let pending = producer.journal().pending_events(0, 10).expect("a read");
        let production = kr_cbor::from_canonical_slice::<Production>(
            &pending[0].notice,
            &kr_cbor::Limits::DEFAULT,
        )
        .expect("the production inputs");
        let finished = producer
            .finish_pending(std::slice::from_ref(&destination), authority, 1_000)
            .expect("production");
        assert_eq!(finished.admitted, 1, "the message is admitted");
        let record = producer.journal().deliveries().expect("a read").remove(0);
        let content: serde_json::Value =
            serde_json::from_slice(&record.content.expect("the message")).expect("a document");
        (
            content["body"].as_str().expect("a body").to_owned(),
            production.notice.summary,
        )
    }

    /// A line is dated by when its condition was first seen, which is what the audience admits a
    /// notice by, so a message to a recipient the audience admitted loses no session line to its
    /// date: whatever the grant says of a history bound and of the live screen, the filter reaches
    /// back as far as the audience does and no further. The control is a line from before that
    /// reach, which every shape of grant leaves out.
    #[test]
    fn a_notice_the_audience_admits_is_a_line_the_filter_reaches() {
        use kr_protocol::grant::HistoryScope;

        let began = 5_000;
        let shapes = [
            ("a bound and the live screen", Some(began), true),
            ("a bound and no live screen", Some(began), false),
            ("no bound and the live screen", None, true),
            ("no bound and no live screen", None, false),
        ];
        for (name, bound, live_screen) in shapes {
            let scope = RecipientScope {
                viewer: ViewerScope::from_history(
                    &HistoryScope {
                        lower_bound_ms: bound
                            .map_or_else(Nullable::null, |at| Nullable::some(TimestampMs::new(at))),
                        include_live_screen: live_screen,
                        named_questions: CanonicalSet::new(),
                        named_approvals: CanonicalSet::new(),
                    },
                    true,
                ),
                sessions: SessionSelector::Any,
                rights: [ActionRight::SessionView].into_iter().collect(),
                grant_id: GrantId::new(Uuid::from_bytes([9; 16])),
                recipient: DeviceId::new(Uuid::from_bytes([10; 16])),
                // The grant's own cursor, or its start when it has none.
                history_from_ms: began,
            };
            let line = |at_ms: u64, text: &str| ContentLine {
                session_id: Some(session(1)),
                produced_at_ms: Some(at_ms),
                text: text.to_owned(),
            };
            assert!(
                audience(began).admits(&scope),
                "{name}: the audience admits a condition first seen as the reach begins"
            );
            assert!(
                !audience(began - 1).admits(&scope),
                "{name}: and refuses one first seen before it"
            );
            let message = external::compose(
                DestinationKind::Webhook,
                PushAlert::SessionNeedsAttention,
                vec![
                    line(began, "first seen as the reach began"),
                    line(began - 1, "first seen before it"),
                ],
                &scope.line_filter(),
                &scope.sessions,
                None,
            )
            .unwrap_or_else(|error| panic!("{name}: {error}"));
            assert!(
                message.body.contains("first seen as the reach began"),
                "{name}: the line the audience admitted is carried: {}",
                message.body
            );
            assert!(
                !message.body.contains("first seen before it"),
                "{name}: and an earlier one is not"
            );
        }
    }

    /// A limit that paused a causal chain is told in the host's own words to a grant that may be
    /// told of automation and sees no session: the message carries the summary the host made of
    /// it, does not call a chain a workflow, and says nothing was left out, because a line that
    /// names no session is not history.
    #[test]
    fn a_causal_chain_pause_is_told_to_a_grant_that_sees_no_session() {
        use kr_protocol::attention::AttentionAutomationSubject;

        let mut attention = store();
        attention
            .apply(
                &SourceEvent::new(
                    EventCursor::new(AttentionSource::Automation, 1),
                    TimestampMs::new(NOON),
                    EventKind::AutomationPaused {
                        subject: AttentionAutomationSubject::CausalChain {
                            causal_root_id: kr_protocol::ids::CausalRootId::new(Uuid::from_bytes(
                                [11; 16],
                            )),
                        },
                        reason: "its causal budget ran out".to_owned(),
                        grant_id: Some(HostOnly::scope().grant_id),
                    },
                ),
                reading(0, NOON),
            )
            .expect("the store records the pause");
        let (body, summary) = message_for(&mut attention, &HostOnly);
        assert!(summary.contains("its causal budget ran out"), "{summary}");
        assert!(
            !body.contains("workflow"),
            "a causal chain is not called a workflow: {body}"
        );
        assert!(
            body.contains(&summary),
            "the summary of an automation pause is carried: {body}"
        );
        assert!(!body.contains("left out"), "{body}");
    }

    /// A store at schema 14 that owes the announcement of a workflow's notice whose summary is
    /// `words`, as a host that goes back to a release that reads 14 can find it: the item belongs
    /// to no session and its line is held as the host's words. The release that raises the rule
    /// stamps each decision with the privacy state it was made under; the stamp is left empty here
    /// as set-up, so that the notice is decided under no privacy state and reaches the rule's own
    /// filter, which is what the privacy case below is about.
    fn a_store_that_owes_a_workflow_notice(directory: &std::path::Path, words: &str) -> Attention {
        let path = directory.join("attention.db");
        let claimant = || {
            Claimant::new(
                ProcessStartIdentity::new(1, ProcessStartSource::LinuxProcStat, 1_001),
                &unknown,
            )
        };
        let mut attention = Attention::open(&path, reading(0, NOON), &claimant()).expect("a store");
        raise_failure(&mut attention, 1, NOON + 1_000);
        drop(attention);
        rusqlite::Connection::open(&path)
            .expect("the file opens")
            .execute_batch(&format!(
                "UPDATE attention_items SET
                     rule = 'attention.automation_notice',
                     key = 'attention.automation_notice|'
                         || substr(key, length('attention.command_failed|') + 1),
                     origin = 'environment', session_id = NULL,
                     decided_generation = NULL, decided_private = NULL,
                     text_kind = 'host', text = '{words}',
                     record_origin = NULL, record_source = NULL, record_sequence = NULL;
                 UPDATE attention_schema SET version = 14;"
            ))
            .expect("the item of the rule a later release raises");
        Attention::open(&path, reading(0, NOON + 2_000), &claimant()).expect("a store at 14 opens")
    }

    /// A workflow's notice that a store owes is told as the host's own sentence and nothing of the
    /// words its author wrote: they are not in the notice the journal keeps, not inside the seal of
    /// a push preview, not in the stored push request, and not in an external message. The alert is
    /// the general one.
    #[test]
    fn a_workflow_notice_the_store_owes_is_told_without_the_words_its_author_wrote() {
        const WORDS: &str = "the deploy key rotates at midnight";
        let directory = tempfile::tempdir().expect("a directory");
        let mut attention = a_store_that_owes_a_workflow_notice(directory.path(), WORDS);
        assert_eq!(
            attention
                .engine()
                .expect("the store is this owner's")
                .items()
                .map(|item| item.text.clone())
                .collect::<Vec<_>>(),
            [Text::Host(WORDS.to_owned())],
            "the control: the store holds the author's words"
        );
        let mut producer = producer();
        let (phone, device_preview, _) = push_destination_with_keys("phone", true, None);
        let hook = webhook("hook");
        for destination in [&phone, &hook] {
            producer
                .journal_mut()
                .configure_destination(destination)
                .expect("a destination");
        }
        let taken = take(&mut producer, &mut attention, &HostOnly, NORMAL);
        assert_eq!(taken.taken, 1, "the announcement is taken");
        let pending = producer.journal().pending_events(0, 10).expect("a read");
        let production = kr_cbor::from_canonical_slice::<Production>(
            &pending[0].notice,
            &kr_cbor::Limits::DEFAULT,
        )
        .expect("the production inputs");
        assert_eq!(production.notice.rule, "attention.automation_notice");
        assert_eq!(production.notice.alert, PushAlert::SessionNeedsAttention);
        assert_eq!(
            production.notice.summary, "",
            "the notice the journal keeps holds none of the words"
        );
        let finished = producer
            .finish_pending(&[phone, hook], &HostOnly, 1_000)
            .expect("production");
        assert_eq!(finished.admitted, 2, "the phone and the webhook are told");
        let told = |destination: &str| {
            producer
                .journal()
                .deliveries()
                .expect("a read")
                .into_iter()
                .find(|record| record.destination_id.as_str() == destination)
                .and_then(|record| record.content)
                .unwrap_or_else(|| panic!("a delivery for {destination}"))
        };

        let push = told("phone");
        let request: PushDeliveryRequest = serde_json::from_slice(&push).expect("a request");
        assert_eq!(request.hints.alert, PushAlert::SessionNeedsAttention);
        let opened = preview::open_preview(
            &device_preview,
            producer.preview_public(),
            request.preview.as_ref().expect("a preview"),
            1_500,
        )
        .expect("the device opens its own preview");
        assert_eq!(opened.rule, "attention.automation_notice");
        assert_eq!(
            opened.summary, "",
            "the seal holds no summary, so the receiver shows the general alert"
        );
        assert!(
            !String::from_utf8_lossy(&push).contains(WORDS),
            "the stored push request does not hold them"
        );

        let message = String::from_utf8(told("hook")).expect("text");
        assert!(
            message.contains("An automation notice was raised."),
            "the host's sentence: {message}"
        );
        assert!(!message.contains(WORDS), "and not the words: {message}");
    }

    /// The host's line for a workflow's notice is its fixed sentence alone, whatever summary the
    /// notice it is composed from holds: of every rule, only an automation pause carries its summary
    /// into an external message.
    #[test]
    fn the_host_line_of_a_workflow_notice_is_its_sentence_alone_even_when_the_notice_holds_a_summary()
     {
        let mut notice = notice(1_000);
        notice.summary = "the deploy key rotates at midnight".to_owned();
        let lines = host_lines(AttentionRule::AutomationNotice, &notice);
        assert_eq!(
            lines
                .iter()
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>(),
            ["An automation notice was raised."]
        );
    }

    /// The host's line for a waiting agent names a product only when the notice's summary is
    /// exactly the sentence the host makes for a product in its own table, so an unknown program, a
    /// raw program name, a bare product name and any text a caller wrote all read as "An agent".
    #[test]
    fn the_host_line_of_a_waiting_agent_names_only_a_product_the_host_knows() {
        for (summary, who) in [
            ("Claude Code needs you", "Claude Code"),
            ("Codex needs you", "Codex"),
            ("An agent needs you", "An agent"),
            ("", "An agent"),
            ("Claude Code", "An agent"),
            ("claude needs you", "An agent"),
            ("Claude Code needs you now", "An agent"),
            ("2.1.295", "An agent"),
            ("the deploy key rotates", "An agent"),
        ] {
            let mut notice = notice(1_000);
            notice.summary = summary.to_owned();
            let lines = host_lines(AttentionRule::AgentWaiting, &notice);
            assert_eq!(
                lines
                    .iter()
                    .map(|line| line.text.as_str())
                    .collect::<Vec<_>>(),
                [format!("{who} needs you in session {}.", session(1))],
                "summary {summary:?}"
            );
        }
    }

    /// The push of a finished turn that a signal raised carries the item's own sentence, which
    /// names a product only where the host's table knows one, and is counted as a signal's.
    #[test]
    fn the_push_of_a_finished_turn_says_a_whole_sentence() {
        for (product, sentence) in [
            ("Claude Code", "Claude Code finished a turn"),
            ("", "An agent finished a turn"),
        ] {
            let mut attention = store();
            attention
                .apply(
                    &SourceEvent::new(
                        EventCursor::in_session(session(1), AttentionSource::HostEvents, 1),
                        TimestampMs::new(NOON),
                        EventKind::AgentDone {
                            session_id: session(1),
                            turn_id: kr_protocol::ids::AgentTurnId::new("signal-1")
                                .expect("an identifier"),
                            version: 1,
                            at_terminal: false,
                            product: product.to_owned(),
                        },
                    ),
                    reading(0, NOON),
                )
                .expect("the store records the turn");
            let announcements = attention
                .take_announcements(&|_| true)
                .expect("the announcements");
            assert_eq!(announcements.len(), 1, "{product:?}");
            assert!(announcements[0].is_agent_signal(), "{product:?}");
            let notice = Notice::from_announcement(&announcements[0], audience(0), NOON);
            assert_eq!(notice.summary, sentence, "{product:?}");
            assert!(
                notice
                    .signal
                    .is_some_and(|signal| signal.class == crate::signal_limits::Class::Done),
                "{product:?}: a finished turn counts as a signal's"
            );
        }
    }

    /// A workflow's notice is withheld while privacy mode is on, as every rule but an approval and
    /// a question is, and settled with nothing sent; the control, with privacy mode off, is told
    /// to both destinations.
    #[test]
    fn a_workflow_notice_is_withheld_while_privacy_mode_is_on() {
        for private in [true, false] {
            let directory = tempfile::tempdir().expect("a directory");
            let mut attention = a_store_that_owes_a_workflow_notice(directory.path(), "words");
            let mut producer = producer();
            let phones = two_phones(&mut producer);
            let view = if private {
                producer.journal_mut().fence(1).expect("a fence");
                PrivacyView {
                    generation: 1,
                    private: true,
                }
            } else {
                NORMAL
            };
            take(&mut producer, &mut attention, &HostOnly, view);
            let produced = producer
                .finish_pending(&phones, &HostOnly, 1_000)
                .expect("production");
            assert_eq!(
                produced.admitted,
                if private { 0 } else { 2 },
                "privacy mode {}",
                if private { "on" } else { "off" }
            );
            assert_eq!(
                producer.journal().deliveries().expect("a read").len(),
                if private { 0 } else { 2 },
                "nothing is sent while privacy mode is on, not even the general alert"
            );
            assert_eq!(
                attention.awaiting_delivery().expect("a count"),
                0,
                "the announcement is settled either way"
            );
        }
    }

    /// An adapter's failure is told as a failure that needs attention and nothing more: the words
    /// the host holds for it (the adapter and what it reported) are a summary that stays with the
    /// host, because only an automation pause carries its summary out.
    #[test]
    fn an_adapter_that_needs_attention_is_told_without_the_words_it_reported() {
        let mut attention = store();
        attention
            .apply(
                &SourceEvent::new(
                    EventCursor::new(AttentionSource::Receipts, 2),
                    TimestampMs::new(NOON),
                    EventKind::AdapterFailed {
                        plugin_id: kr_protocol::ids::PluginId::new("git").expect("an identifier"),
                        session_id: None,
                        detail: "the index is locked by a person called Sam".to_owned(),
                    },
                ),
                reading(0, NOON),
            )
            .expect("the store records the failure");
        let (body, summary) = message_for(&mut attention, &HostOnly);
        assert!(
            summary.contains("the index is locked"),
            "the control: the host holds the words it was given: {summary}"
        );
        assert!(
            !body.contains("the index is locked"),
            "and the message does not carry them: {body}"
        );
        assert!(!body.contains("left out"), "{body}");
    }

    /// A paired device in one destination, to every one of which a notification is admitted.
    fn two_phones(producer: &mut Producer) -> [DestinationRecord; 2] {
        let mut second = push_destination("phone-b", true);
        if let Destination::Push(push) = &mut second.destination {
            push.installation_id = InstallationId::new(Uuid::from_bytes([4; 16]));
            push.sender_record_id = PushSenderRecordId::new(Uuid::from_bytes([5; 16]));
        }
        let phones = [push_destination("phone-a", true), second];
        for phone in &phones {
            producer
                .journal_mut()
                .configure_destination(phone)
                .expect("a destination");
        }
        phones
    }

    /// One announcement is one event, and one notification for each destination whose recipient
    /// the notice's audience admits; the store is told only after the journal holds the event, and
    /// does not offer it again. The control: with the recipients' grant not reaching the session,
    /// nothing is written for it at all, and the announcement is still settled.
    #[test]
    fn an_announcement_becomes_one_notification_for_each_destination_that_may_be_told() {
        let mut producer = producer();
        let phones = two_phones(&mut producer);
        let mut attention = store();
        raise_approval(&mut attention, 1, NOON, "req-1");

        let taken = take(
            &mut producer,
            &mut attention,
            &Everything(BTreeSet::new()),
            NORMAL,
        );
        assert_eq!(taken.taken, 1);
        assert_eq!(
            attention.awaiting_delivery().expect("a count"),
            0,
            "settled once the journal holds the event"
        );
        assert_eq!(producer.journal().pending_count().expect("a count"), 1);
        let produced = producer
            .finish_pending(&phones, &Everything(BTreeSet::new()), 1_000)
            .expect("production");
        assert_eq!(produced.admitted, 2);
        assert_eq!(producer.journal().pending_count().expect("a count"), 0);

        // Not offered again, and nothing more is produced.
        let again = take(
            &mut producer,
            &mut attention,
            &Everything(BTreeSet::new()),
            NORMAL,
        );
        assert_eq!(again, Taken::default());

        // The control.
        let mut other = store();
        raise_approval(&mut other, 1, NOON, "req-1");
        let elsewhere = Everything([session(2)].into_iter().collect());
        let mut fresh = self::producer();
        let phones = two_phones(&mut fresh);
        take(&mut fresh, &mut other, &elsewhere, NORMAL);
        let produced = fresh
            .finish_pending(&phones, &elsewhere, 1_000)
            .expect("production");
        assert_eq!(
            produced.admitted, 0,
            "a grant over another session is not told"
        );
        assert!(fresh.journal().deliveries().expect("a read").is_empty());
        assert_eq!(other.awaiting_delivery().expect("a count"), 0);
    }

    /// The figures section 25 states, written out so that a case reads them as the section does:
    /// the idle reminder comes after five minutes, and a repeat inside sixty seconds is the same
    /// condition.
    const FIVE_MINUTES_MS: u64 = 5 * 60 * 1_000;
    const SIXTY_SECONDS_MS: u64 = 60 * 1_000;

    /// Every origin read to its end, which is what a pass that feeds its events in order has done.
    fn read_through(_: &kr_attention::Origin) -> Option<u64> {
        Some(u64::MAX)
    }

    /// A question in session one, one the host `verified` or not, pending since `continuous_ms`
    /// after the store opened, with the clock it was stamped on vouched for.
    fn raise_question(
        attention: &mut Attention,
        sequence: u64,
        continuous_ms: u64,
        verified: bool,
    ) {
        let wall_ms = NOON + continuous_ms;
        attention
            .apply(
                &SourceEvent::new(
                    EventCursor::in_session(session(1), AttentionSource::Questions, sequence),
                    TimestampMs::new(wall_ms),
                    EventKind::QuestionPending {
                        question_id: kr_protocol::ids::QuestionId::new(Uuid::from_bytes([9; 16])),
                        session_id: session(1),
                        verified,
                        pending_since_ms: TimestampMs::new(wall_ms),
                        pending_since_anchor: Some(kr_attention::time::Anchor::new(
                            kr_attention::time::BootMark::from_bytes([7; 16]),
                            continuous_ms,
                        )),
                        summary: "which branch?".to_owned(),
                    },
                ),
                reading(continuous_ms, wall_ms),
            )
            .expect("the store records the question");
    }

    /// The same approval request seen again `continuous_ms` after the store opened.
    fn raise_approval_again(attention: &mut Attention, sequence: u64, continuous_ms: u64) {
        let wall_ms = NOON + continuous_ms;
        attention
            .apply(
                &SourceEvent::new(
                    EventCursor::in_session(session(1), AttentionSource::Receipts, sequence),
                    TimestampMs::new(wall_ms),
                    EventKind::ApprovalRequested {
                        request_id: kr_protocol::ids::ApprovalRequestId::new("req-1")
                            .expect("an identifier"),
                        session_id: session(1),
                        summary: "write /etc/hosts".to_owned(),
                    },
                ),
                reading(continuous_ms, wall_ms),
            )
            .expect("the store records the approval");
    }

    /// Advances the store's timers to `continuous_ms` after it opened.
    fn advance_to(attention: &mut Attention, continuous_ms: u64) {
        attention
            .tick(reading(continuous_ms, NOON + continuous_ms), &read_through)
            .expect("the store records the timers");
    }

    /// Takes what `attention` announces for one phone, and produces from it. Returns how many
    /// announcements were taken and how many notifications the journal admitted for them.
    fn deliver(
        producer: &mut Producer,
        attention: &mut Attention,
        phone: &DestinationRecord,
    ) -> (usize, usize) {
        let taken = take(producer, attention, &Everything(BTreeSet::new()), NORMAL).taken;
        let produced = producer
            .finish_pending(
                std::slice::from_ref(phone),
                &Everything(BTreeSet::new()),
                1_000,
            )
            .expect("production");
        (taken, produced.admitted)
    }

    /// The rules of the events the journal has taken and not yet produced from.
    fn pending_rules(producer: &Producer) -> Vec<String> {
        producer
            .journal()
            .pending_events(0, 10)
            .expect("a read")
            .iter()
            .map(|event| {
                kr_cbor::from_canonical_slice::<Production>(
                    &event.notice,
                    &kr_cbor::Limits::DEFAULT,
                )
                .expect("the production inputs")
                .notice
                .rule
            })
            .collect()
    }

    /// An entry of the quiet item rule is in the inbox and nowhere else: no announcement is taken
    /// for it when it is raised, at the reminder interval or a day on, and nothing is produced for
    /// a phone, so no push and no reminder is made for an item.
    #[test]
    fn a_quiet_item_is_never_taken_for_delivery_and_nothing_is_produced_for_it() {
        let mut producer = producer();
        let phone = push_destination("phone", true);
        producer
            .journal_mut()
            .configure_destination(&phone)
            .expect("a destination");
        let mut attention = store();
        let raised = attention
            .apply(
                &SourceEvent::new(
                    EventCursor::in_session(session(1), AttentionSource::Questions, 1),
                    TimestampMs::new(NOON),
                    EventKind::ItemPending {
                        question_id: kr_protocol::ids::QuestionId::new(Uuid::from_bytes([9; 16])),
                        session_id: session(1),
                    },
                ),
                reading(0, NOON),
            )
            .expect("the store records the item");
        assert!(
            raised.iter().any(|outcome| matches!(
                outcome,
                kr_attention::engine::Outcome::Raised {
                    rule: AttentionRule::QuietItem,
                    ..
                }
            )),
            "the item raised its entry: {raised:?}"
        );
        assert_eq!(attention.awaiting_delivery().expect("a count"), 0);
        for at in [0, FIVE_MINUTES_MS, 24 * 60 * 60 * 1_000] {
            advance_to(&mut attention, at);
            assert_eq!(
                deliver(&mut producer, &mut attention, &phone),
                (0, 0),
                "nothing is taken at {at} ms"
            );
        }
        assert!(producer.journal().deliveries().expect("a read").is_empty());
        assert!(pending_rules(&producer).is_empty());
    }

    /// KR-REQ-25.03, the idle reminder at the delivery consumer: a question the host verified is
    /// pending is announced when it is asked, and announced again once five minutes of it being
    /// pending have passed, and not a moment before. The journal then holds one notification for the
    /// question and one for the reminder, which is the one the person is told of. The control is a
    /// question nothing verified, which is neither announced nor reminded of.
    #[test]
    fn a_verified_question_nobody_answered_is_reminded_after_five_minutes_and_not_before() {
        let mut producer = producer();
        let phone = push_destination("phone", true);
        producer
            .journal_mut()
            .configure_destination(&phone)
            .expect("a destination");
        let mut attention = store();
        raise_question(&mut attention, 1, 0, true);
        assert_eq!(deliver(&mut producer, &mut attention, &phone), (1, 1));

        advance_to(&mut attention, FIVE_MINUTES_MS - 1);
        assert_eq!(
            deliver(&mut producer, &mut attention, &phone),
            (0, 0),
            "five minutes have not passed"
        );
        advance_to(&mut attention, FIVE_MINUTES_MS);
        let taken = take(
            &mut producer,
            &mut attention,
            &Everything(BTreeSet::new()),
            NORMAL,
        );
        assert_eq!(taken.taken, 1, "five minutes have passed");
        assert_eq!(
            pending_rules(&producer),
            vec![AttentionRule::InputIdleReminder.as_str().to_owned()],
            "what is taken is the reminder"
        );
        let produced = producer
            .finish_pending(
                std::slice::from_ref(&phone),
                &Everything(BTreeSet::new()),
                1_000,
            )
            .expect("production");
        assert_eq!(produced.admitted, 1);
        assert_eq!(producer.journal().deliveries().expect("a read").len(), 2);

        let mut other = self::producer();
        other
            .journal_mut()
            .configure_destination(&phone)
            .expect("a destination");
        let mut unverified = store();
        raise_question(&mut unverified, 1, 0, false);
        advance_to(&mut unverified, FIVE_MINUTES_MS * 2);
        assert_eq!(
            deliver(&mut other, &mut unverified, &phone),
            (0, 0),
            "a question nothing verified is neither announced nor reminded of"
        );
    }

    /// KR-REQ-25.03, the 60-second window at the delivery consumer: the same condition seen again
    /// inside the window is counted on its inbox item and produces no second notification, and seen
    /// again once the window has run it is announced and produced again.
    #[test]
    fn a_condition_seen_again_inside_sixty_seconds_is_counted_and_not_delivered_again() {
        let mut producer = producer();
        let phone = push_destination("phone", true);
        producer
            .journal_mut()
            .configure_destination(&phone)
            .expect("a destination");
        let mut attention = store();
        raise_approval(&mut attention, 1, NOON, "req-1");
        assert_eq!(deliver(&mut producer, &mut attention, &phone), (1, 1));

        let window = SIXTY_SECONDS_MS;
        raise_approval_again(&mut attention, 2, window - 1);
        assert_eq!(
            deliver(&mut producer, &mut attention, &phone),
            (0, 0),
            "a repeat inside the window is not delivered"
        );
        let item = attention
            .inbox(
                &kr_protocol::ids::ActorId::new("local:501").expect("an actor"),
                &kr_attention::Viewer::Owner,
                true,
            )
            .expect("the inbox")
            .remove(0);
        assert_eq!(
            item.occurrences,
            kr_protocol::scalars::U64::new(2),
            "but it is counted"
        );
        assert_eq!(producer.journal().deliveries().expect("a read").len(), 1);

        raise_approval_again(&mut attention, 3, window);
        assert_eq!(
            deliver(&mut producer, &mut attention, &phone),
            (1, 1),
            "the window has run"
        );
        assert_eq!(producer.journal().deliveries().expect("a read").len(), 2);
    }

    /// KR-REQ-25.03, quiet hours at the delivery consumer: an approval first seen inside them is
    /// urgent and in the inbox throughout, is offered to the consumer by nothing while they last,
    /// and is taken and produced once they end.
    #[test]
    fn an_approval_seen_in_quiet_hours_stays_in_the_inbox_and_is_delivered_when_they_end() {
        use kr_protocol::attention::{AttentionLevel, QuietHours};

        let mut producer = producer();
        let phone = push_destination("phone", true);
        producer
            .journal_mut()
            .configure_destination(&phone)
            .expect("a destination");
        let mut attention = store();
        attention
            .set_quiet_hours(Some(QuietHours {
                start_minute: kr_protocol::scalars::U64::new(11 * 60),
                end_minute: kr_protocol::scalars::U64::new(13 * 60),
                zone: Nullable::null(),
            }))
            .expect("the store records the window");
        raise_approval(&mut attention, 1, NOON, "req-1");

        let urgent_in_the_inbox = |attention: &Attention| {
            let held = attention
                .inbox(
                    &kr_protocol::ids::ActorId::new("local:501").expect("an actor"),
                    &kr_attention::Viewer::Owner,
                    true,
                )
                .expect("the inbox");
            assert_eq!(held.len(), 1, "the approval is in the inbox");
            assert_eq!(held[0].level, AttentionLevel::Urgent);
        };

        let hour = 60 * 60 * 1_000;
        for at in [0, hour - 1] {
            advance_to(&mut attention, at);
            assert_eq!(
                deliver(&mut producer, &mut attention, &phone),
                (0, 0),
                "nothing is offered while the hours last, at {at} ms"
            );
            urgent_in_the_inbox(&attention);
        }

        advance_to(&mut attention, hour);
        assert_eq!(
            deliver(&mut producer, &mut attention, &phone),
            (1, 1),
            "the hours have ended"
        );
        urgent_in_the_inbox(&attention);
    }

    /// The take is made only while the journal stands where the published privacy state says.
    #[test]
    fn nothing_is_taken_while_the_journal_and_the_published_state_disagree() {
        let mut producer = producer();
        two_phones(&mut producer);
        let mut attention = store();
        raise_approval(&mut attention, 1, NOON, "req-1");

        // Published private, journal not yet fenced.
        let private = PrivacyView {
            generation: 1,
            private: true,
        };
        assert!(
            take(
                &mut producer,
                &mut attention,
                &Everything(BTreeSet::new()),
                private
            )
            .skipped
        );
        // Published normal at the next generation, journal still fenced at the one before.
        producer.journal_mut().fence(1).expect("a fence");
        let lifted = PrivacyView {
            generation: 2,
            private: false,
        };
        assert!(
            take(
                &mut producer,
                &mut attention,
                &Everything(BTreeSet::new()),
                lifted
            )
            .skipped
        );
        assert_eq!(
            attention.awaiting_delivery().expect("a count"),
            1,
            "nothing was taken, so the store still offers it"
        );
        // The control: where the two agree it is taken.
        let taken = take(
            &mut producer,
            &mut attention,
            &Everything(BTreeSet::new()),
            private,
        );
        assert!(!taken.skipped);
        assert_eq!(attention.awaiting_delivery().expect("a count"), 0);
    }

    /// A waiting agent raised with the host's table's product name, as the worker's record gives it.
    fn raise_agent_waiting(attention: &mut Attention, sequence: u64, wall_ms: u64) {
        raise_agent_waiting_in(attention, session(1), sequence, wall_ms);
    }

    /// The same, in one named session.
    fn raise_agent_waiting_in(
        attention: &mut Attention,
        in_session: SessionId,
        sequence: u64,
        wall_ms: u64,
    ) {
        raise_agent_waiting_from(attention, in_session, sequence, wall_ms, "aa");
    }

    /// The same, from a named source: another source of the same session is another item.
    fn raise_agent_waiting_from(
        attention: &mut Attention,
        in_session: SessionId,
        sequence: u64,
        wall_ms: u64,
        source: &str,
    ) {
        attention
            .apply(
                &SourceEvent::new(
                    EventCursor::in_session(in_session, AttentionSource::HostEvents, sequence),
                    TimestampMs::new(wall_ms),
                    EventKind::AgentWaiting {
                        session_id: in_session,
                        pid: 41,
                        start_value: 9,
                        source: source.to_owned(),
                        product: "Claude Code".to_owned(),
                    },
                ),
                reading(0, wall_ms),
            )
            .expect("the store records the wait");
    }

    /// A finished turn of an agent, raised from its signal with the host's table's product name, in
    /// no attached terminal.
    fn raise_agent_done(
        attention: &mut Attention,
        in_session: SessionId,
        sequence: u64,
        wall_ms: u64,
        turn: &str,
    ) {
        attention
            .apply(
                &SourceEvent::new(
                    EventCursor::in_session(in_session, AttentionSource::HostEvents, sequence),
                    TimestampMs::new(wall_ms),
                    EventKind::AgentDone {
                        session_id: in_session,
                        turn_id: kr_protocol::ids::AgentTurnId::new(turn).expect("an identifier"),
                        version: 1,
                        at_terminal: false,
                        product: "Claude Code".to_owned(),
                    },
                ),
                reading(0, wall_ms),
            )
            .expect("the store records the turn");
    }

    /// With privacy mode on, a waiting agent is the generic alert and nothing else: no preview, no
    /// product's name and no title, and the collapse group names no session.
    #[test]
    fn the_privacy_form_of_a_waiting_agent_carries_no_name() {
        let mut producer = producer();
        let _phones = two_phones(&mut producer);
        let mut attention = store();
        raise_agent_waiting(&mut attention, 1, NOON);
        producer.journal_mut().fence(1).expect("a fence");
        let private = PrivacyView {
            generation: 1,
            private: true,
        };
        let taken = take(
            &mut producer,
            &mut attention,
            &Everything(BTreeSet::new()),
            private,
        );
        assert_eq!(taken.alerts, 2, "the wait, once for each phone");
        let deliveries = producer.journal().deliveries().expect("a read");
        assert_eq!(deliveries.len(), 2);
        for delivery in &deliveries {
            let content = delivery.content.as_deref().expect("a request");
            let text = String::from_utf8_lossy(content);
            assert!(
                !text.contains("Claude") && !text.contains("Codex"),
                "no product's name reaches the alert: {text}"
            );
            let request: PushDeliveryRequest =
                serde_json::from_slice(content).expect("a push request");
            assert!(
                request.preview.as_ref().is_none(),
                "no preview, so no title"
            );
            assert_eq!(request.hints.alert, PushAlert::SessionNeedsAttention);
        }
    }

    /// Neither the name of the program that holds the terminal nor the name of the tool that waits
    /// stands in the journal's row, the item or the push words. The worker reads both names; the
    /// program's name passes through the host's own table of products and the tool's name reaches
    /// the host as a digest, so a name the table does not know reads as "An agent" and a name it
    /// knows reads as the product. The control is the known name, which does reach the words.
    #[test]
    fn neither_a_programs_name_nor_a_tools_name_reaches_the_row_the_item_or_the_push() {
        let tool = "Bash rm -rf the-secrets-folder";
        let planted = [
            tool,
            "rm -rf",
            "the-secrets-folder",
            "rotate-the-deploy-key",
        ];
        let identity = kr_protocol::identity::ProcessStartIdentity::new(
            41,
            kr_protocol::identity::ProcessStartSource::LinuxProcStat,
            9,
        );
        let key: [u8; 32] = <sha2::Sha256 as sha2::Digest>::digest(tool.as_bytes()).into();
        for (program, product_words, who) in [
            ("rotate-the-deploy-key", "", "An agent"),
            ("claude", "Claude Code", "Claude Code"),
        ] {
            // The worker's record, for a wait on the tool, under the program of that name.
            let rows = kr_worker::signals::rows_of_one_signal(
                1_000_000,
                kr_worker::signals::Signal {
                    process: &identity,
                    product: kr_worker::signals::product_of(program),
                    source: kr_protocol::scalars::Digest256::from_bytes([1; 32]),
                    state: kr_protocol::signal::AgentSignalState::Blocked,
                    key: Some(kr_protocol::scalars::Digest256::from_bytes(key)),
                    facts: kr_worker::signals::Facts::default(),
                },
            );
            assert_eq!(rows.len(), 1, "{program}: one row for the wait");
            let row = serde_json::to_string(
                &kr_protocol::attention::SessionEventNotice::AgentSignal(rows[0].clone()),
            )
            .expect("a row");
            for name in planted {
                assert!(!row.contains(name), "{program}: {name:?} in the row {row}");
            }

            // The item the engine raises from that row's product.
            let product = rows[0]
                .product
                .0
                .map_or_else(String::new, |product| product.product_name().to_owned());
            assert_eq!(product, product_words, "{program}");
            let mut attention = store();
            attention
                .apply(
                    &SourceEvent::new(
                        EventCursor::in_session(session(1), AttentionSource::HostEvents, 1),
                        TimestampMs::new(NOON),
                        EventKind::AgentWaiting {
                            session_id: session(1),
                            pid: 41,
                            start_value: 9,
                            source: "aa".to_owned(),
                            product,
                        },
                    ),
                    reading(0, NOON),
                )
                .expect("the store records the wait");
            let announcements = attention
                .take_announcements(&|_| true)
                .expect("the announcements");
            assert_eq!(
                announcements.len(),
                1,
                "{program}: one wait, one announcement"
            );
            let item = format!("{:?}", announcements[0]);
            for name in planted {
                assert!(
                    !item.contains(name),
                    "{program}: {name:?} in the item {item}"
                );
            }
            assert!(
                matches!(
                    &announcements[0].text,
                    Text::Host(words) if *words == format!("{who} needs you")
                ),
                "{program}: the item's words are the product's sentence, never a program's name: {item}"
            );

            // The push words built from that announcement.
            let notice = Notice::from_announcement(&announcements[0], audience(0), NOON);
            let lines = host_lines(AttentionRule::AgentWaiting, &notice);
            let said: Vec<&str> = lines.iter().map(|line| line.text.as_str()).collect();
            assert_eq!(
                said,
                [format!("{who} needs you in session {}.", session(1))],
                "{program}"
            );
            let notice = format!("{notice:?}");
            for name in planted {
                assert!(!notice.contains(name), "{program}: {name:?} in {notice}");
            }
        }
    }

    /// With privacy mode on, the names that the case above plants reach nothing of the alert of a
    /// wait: not its request, which holds no sealed body, not the delivery row's detail and not the
    /// stored record of what the signal caused it. They are planted as the words of the item, where
    /// the table of products would otherwise stand between a program's name and the host, so that
    /// the case holds whatever the words are; the known product's name is the control. This crate
    /// writes no log line at all: it depends on no logging library and prints nothing, so there
    /// is none to capture and this case reads what the crate stores and builds. A sealed body in
    /// the alert never reaches a reader: the journal refuses such an alert whole, so the case
    /// first states that the take is admitted.
    #[test]
    fn the_planted_names_of_a_wait_reach_nothing_of_the_alert_in_privacy_mode() {
        let planted = [
            "Bash rm -rf the-secrets-folder",
            "rm -rf",
            "the-secrets-folder",
            "rotate-the-deploy-key",
            "Claude",
            "Codex",
        ];
        for words in [
            "rotate-the-deploy-key Bash rm -rf the-secrets-folder",
            "Claude Code",
        ] {
            let mut producer = producer();
            let _phones = two_phones(&mut producer);
            let mut attention = store();
            attention
                .apply(
                    &SourceEvent::new(
                        EventCursor::in_session(session(1), AttentionSource::HostEvents, 1),
                        TimestampMs::new(NOON),
                        EventKind::AgentWaiting {
                            session_id: session(1),
                            pid: 41,
                            start_value: 9,
                            source: "aa".to_owned(),
                            product: words.to_owned(),
                        },
                    ),
                    reading(0, NOON),
                )
                .expect("the store records the wait");
            producer.journal_mut().fence(1).expect("a fence");
            let private = PrivacyView {
                generation: 1,
                private: true,
            };
            // The journal refuses an alert that carries a sealed body, so a take that builds one
            // fails whole: the claim that the alert is admitted is stated before anything reads it.
            let taken = producer.take_from_attention(
                &mut attention,
                &|_| true,
                &Everything(BTreeSet::new()),
                SCOPE,
                private,
                1_000,
            );
            assert!(
                taken.is_ok(),
                "{words}: the wait's alert is admitted as an alert with no sealed body: {taken:?}"
            );
            let taken = taken.expect("a take");
            assert_eq!(taken.alerts, 2, "{words}: the wait, once for each phone");
            let deliveries = producer.journal().deliveries().expect("a read");
            assert_eq!(deliveries.len(), 2, "{words}");
            for delivery in &deliveries {
                let content = delivery.content.as_deref().expect("a request");
                let request: PushDeliveryRequest =
                    serde_json::from_slice(content).expect("a push request");
                assert!(
                    request.preview.as_ref().is_none(),
                    "{words}: the alert holds no sealed body"
                );
                let signal = delivery
                    .signal
                    .as_deref()
                    .expect("the delivery records that a signal caused it");
                for (place, text) in [
                    ("request", String::from_utf8_lossy(content)),
                    ("detail", delivery.detail.as_deref().unwrap_or("").into()),
                    ("stored signal", String::from_utf8_lossy(signal)),
                ] {
                    for name in planted {
                        assert!(
                            !text.contains(name),
                            "{words}: {name:?} in the {place}: {text}"
                        );
                    }
                }
            }
        }
    }

    /// Agents' signals may take half of a phone's burst allowance and no more, however many
    /// sessions signal, and every push that leaves counts: a send and an attention update alike.
    /// An approval finds the other half whole.
    #[test]
    fn signals_of_many_sessions_leave_a_phone_no_more_than_their_half_of_its_burst() {
        let half = usize::try_from(kr_protocol::push::FREE_PUSH_BURST / 2).expect("a small burst");
        let mut producer = producer();
        let phones = two_phones(&mut producer);
        let mut attention = store();
        let view = PrivacyView {
            generation: 0,
            private: false,
        };
        // One wait for each of a bounded number of sessions, all at one moment: past the half.
        let sessions = u8::try_from(2 * half + 2).expect("a few sessions");
        for byte in 1..=sessions {
            raise_agent_waiting_in(&mut attention, session(byte), 1, NOON);
        }
        producer
            .take_from_attention(
                &mut attention,
                &|_| true,
                &Everything(BTreeSet::new()),
                SCOPE,
                view,
                NOON,
            )
            .expect("a take");
        producer
            .finish_pending(&phones, &Everything(BTreeSet::new()), NOON)
            .expect("a production pass");
        // What leaves for a phone is a row with a request to send, whatever kind of push it is.
        let leaving = |producer: &Producer, phone: &DestinationRecord, alert: PushAlert| {
            producer
                .journal()
                .deliveries()
                .expect("a read")
                .iter()
                .filter(|delivery| delivery.destination_id == phone.id)
                .filter_map(|delivery| delivery.content.as_deref())
                .filter(|content| {
                    let request: PushDeliveryRequest =
                        serde_json::from_slice(content).expect("a push request");
                    request.hints.alert == alert
                })
                .count()
        };
        for phone in &phones {
            let waits = leaving(&producer, phone, PushAlert::SessionNeedsAttention);
            let updates = leaving(&producer, phone, PushAlert::AttentionUpdate);
            assert_eq!(
                waits + updates,
                half,
                "the pushes that leave for {} are the signals' half, an update included",
                phone.id
            );
        }
        // Approvals keep their half: each one leaves as itself and none is collapsed.
        for number in 1..=half {
            raise_approval(
                &mut attention,
                u64::try_from(number).expect("a small number"),
                NOON,
                &format!("req-{number}"),
            );
        }
        producer
            .take_from_attention(
                &mut attention,
                &|_| true,
                &Everything(BTreeSet::new()),
                SCOPE,
                view,
                NOON,
            )
            .expect("a take");
        producer
            .finish_pending(&phones, &Everything(BTreeSet::new()), NOON)
            .expect("a production pass");
        for phone in &phones {
            assert_eq!(
                leaving(&producer, phone, PushAlert::ApprovalWaiting),
                half,
                "every approval finds its place on {}",
                phone.id
            );
        }
    }

    /// What the dispatch asks about a delivery: one that a waiting agent caused says which item and
    /// which occurrence it is for and which session's allowance it uses, and an approval's says
    /// nothing, so the dispatch holds it to no signal's rule.
    #[test]
    fn a_delivery_that_a_waiting_agent_caused_says_what_it_is_for_and_an_approval_does_not() {
        let mut producer = producer();
        let phones = two_phones(&mut producer);
        let mut attention = store();
        raise_agent_waiting(&mut attention, 1, NOON);
        raise_approval(&mut attention, 1, NOON, "req-1");
        producer
            .take_from_attention(
                &mut attention,
                &|_| true,
                &Everything(BTreeSet::new()),
                SCOPE,
                PrivacyView {
                    generation: 0,
                    private: false,
                },
                NOON,
            )
            .expect("a take");
        producer
            .finish_pending(&phones, &Everything(BTreeSet::new()), NOON)
            .expect("a production pass");
        let deliveries = producer.journal().deliveries().expect("a read");
        assert_eq!(
            deliveries.len(),
            4,
            "the wait and the approval, for each phone"
        );
        let (mut waits, mut others) = (0, 0);
        for delivery in &deliveries {
            let asked = producer
                .signal_cause_of(delivery.notification_id)
                .expect("a read");
            match asked {
                crate::signal_limits::SignalCause::Signal(push) => {
                    waits += 1;
                    assert_eq!(push.session, session(1));
                    assert_eq!(push.class, crate::signal_limits::Class::Waiting);
                    assert_eq!(
                        push.first_seen_ms, NOON,
                        "the occurrence it was decided for"
                    );
                    assert!(!push.item.is_empty(), "the item that must still stand");
                }
                crate::signal_limits::SignalCause::None => others += 1,
                crate::signal_limits::SignalCause::Unreadable => {
                    panic!("a record that the producer wrote reads")
                }
            }
        }
        assert_eq!(waits, 2, "the wait, once for each phone");
        assert_eq!(others, 2, "the approval is no signal's push");
    }

    /// What a session's deliveries came to: how many of them are pushes with a request to send,
    /// and how many were collapsed by the session's limits or the phone's allowance, each read from
    /// the record of the signal that caused it.
    fn pushes_and_collapses_of(
        producer: &Producer,
    ) -> std::collections::BTreeMap<SessionId, (usize, usize)> {
        let mut counted = std::collections::BTreeMap::new();
        for delivery in producer.journal().deliveries().expect("a read") {
            let crate::signal_limits::SignalCause::Signal(push) = producer
                .signal_cause_of(delivery.notification_id)
                .expect("a read")
            else {
                continue;
            };
            let (pushes, collapsed): &mut (usize, usize) = counted.entry(push.session).or_default();
            if delivery.content.is_some() {
                *pushes += 1;
            } else {
                assert_eq!(delivery.state, DeliveryState::Collapsed);
                *collapsed += 1;
            }
        }
        counted
    }

    /// A session that raises more waits than its cap allows spends none of the phone's half on the
    /// extra ones, so that another session's wait still finds the half whole: the cap is tested before
    /// the half is charged. Raised in a pass with one phone, a session's waits past the cap are
    /// collapsed rows that say so, and the second session's wait is a push.
    #[test]
    fn the_extra_waits_of_one_session_spend_none_of_the_phones_half() {
        let half = usize::try_from(kr_protocol::push::FREE_PUSH_BURST / 2).expect("a small burst");
        let mut producer = producer();
        let phone = push_destination("phone-a", true);
        producer
            .journal_mut()
            .configure_destination(&phone)
            .expect("a destination");
        let mut attention = store();
        // More waits than the half holds, so that charging each would leave the half empty.
        let noisy = half + 2;
        for number in 1..=noisy {
            raise_agent_waiting_from(
                &mut attention,
                session(1),
                u64::try_from(number).expect("a small number"),
                NOON,
                &format!("{number:02x}"),
            );
        }
        raise_agent_waiting_from(&mut attention, session(2), 1, NOON, "ff");
        let view = PrivacyView {
            generation: 0,
            private: false,
        };
        let taken = take(
            &mut producer,
            &mut attention,
            &Everything(BTreeSet::new()),
            view,
        );
        assert_eq!(taken.taken, noisy + 1);
        producer
            .finish_pending(
                std::slice::from_ref(&phone),
                &Everything(BTreeSet::new()),
                1_000,
            )
            .expect("a production pass");
        let counted = pushes_and_collapses_of(&producer);
        assert_eq!(
            counted[&session(1)],
            (
                crate::signal_limits::SHORT_LIMIT,
                noisy - crate::signal_limits::SHORT_LIMIT
            ),
            "the noisy session has its cap's pushes, and the rest are collapsed unsent"
        );
        assert_eq!(
            counted[&session(2)],
            (1, 0),
            "the other session's wait finds the half whole"
        );
        for delivery in producer.journal().deliveries().expect("a read") {
            if delivery.content.is_none() {
                let detail = delivery.detail.as_deref().expect("a reason");
                assert!(
                    detail.contains("none of the phone's allowance was used"),
                    "the row says why: {detail}"
                );
            }
        }
    }

    /// Finished turns alone cannot fill the short window: three finished turns and then a wait,
    /// inside five minutes, for one session and one phone, are made as a push, a push, a collapsed
    /// row (the third finished turn, which has no repeat) and a push (the wait, which finds the place
    /// that the cap keeps). Each turn is taken before the next is raised, as a finished turn ends the
    /// one before it, and one pass makes all four. The case reads the pass's own count and
    /// dispatches nothing: where pushes have left, their slots are shown by the cases of the
    /// session limits' own module alone.
    #[test]
    fn the_third_finished_turn_in_five_minutes_is_collapsed_and_a_wait_after_it_is_sent() {
        let mut producer = producer();
        let phone = push_destination("phone-a", true);
        producer
            .journal_mut()
            .configure_destination(&phone)
            .expect("a destination");
        let mut attention = store();
        let view = PrivacyView {
            generation: 0,
            private: false,
        };
        for number in 1..=3_u64 {
            raise_agent_done(
                &mut attention,
                session(1),
                number,
                NOON + number,
                &format!("turn-{number}"),
            );
            let taken = take(
                &mut producer,
                &mut attention,
                &Everything(BTreeSet::new()),
                view,
            );
            assert_eq!(taken.taken, 1, "finished turn {number}");
        }
        raise_agent_waiting_from(&mut attention, session(1), 4, NOON + 4, "aa");
        let taken = take(
            &mut producer,
            &mut attention,
            &Everything(BTreeSet::new()),
            view,
        );
        assert_eq!(taken.taken, 1, "the wait");
        producer
            .finish_pending(
                std::slice::from_ref(&phone),
                &Everything(BTreeSet::new()),
                1_000,
            )
            .expect("a production pass");

        let mut made = Vec::new();
        for delivery in producer.journal().deliveries().expect("a read") {
            let crate::signal_limits::SignalCause::Signal(push) = producer
                .signal_cause_of(delivery.notification_id)
                .expect("a read")
            else {
                panic!("every delivery here is a signal's push");
            };
            made.push((
                push.first_seen_ms,
                push.class,
                delivery.state,
                delivery.content.is_some(),
            ));
        }
        made.sort_by_key(|(first_seen_ms, ..)| *first_seen_ms);
        let done = crate::signal_limits::Class::Done;
        assert_eq!(
            made,
            vec![
                (NOON + 1, done, DeliveryState::Admitted, true),
                (NOON + 2, done, DeliveryState::Admitted, true),
                (NOON + 3, done, DeliveryState::Collapsed, false),
                (
                    NOON + 4,
                    crate::signal_limits::Class::Waiting,
                    DeliveryState::Admitted,
                    true
                ),
            ],
            "sent, sent, collapsed, sent"
        );
    }

    /// The cap is each phone's: where an owner has four phones, every phone is made a push of each
    /// wait up to the cap, and the wait past it is collapsed for every phone, none for the fourth
    /// alone. A later pass finds a phone's window full of pushes that have left and tests it apart
    /// from the other phones'.
    #[test]
    fn each_phone_of_an_owner_has_the_cap_of_its_own() {
        let mut producer = producer();
        let phones: Vec<DestinationRecord> = [
            ("phone-a", 11),
            ("phone-b", 12),
            ("phone-c", 13),
            ("phone-d", 14),
        ]
        .iter()
        .map(|(name, byte)| {
            // An installation belongs to one destination, so each phone has its own.
            let mut phone = push_destination(name, true);
            if let Destination::Push(push) = &mut phone.destination {
                push.installation_id = InstallationId::new(Uuid::from_bytes([*byte; 16]));
                push.sender_record_id = PushSenderRecordId::new(Uuid::from_bytes([*byte; 16]));
            }
            phone
        })
        .collect();
        for phone in &phones {
            producer
                .journal_mut()
                .configure_destination(phone)
                .expect("a destination");
        }
        let mut attention = store();
        let waits = crate::signal_limits::SHORT_LIMIT + 1;
        for number in 1..=waits {
            raise_agent_waiting_from(
                &mut attention,
                session(1),
                u64::try_from(number).expect("a small number"),
                NOON,
                &format!("{number:02x}"),
            );
        }
        let view = PrivacyView {
            generation: 0,
            private: false,
        };
        let taken = take(
            &mut producer,
            &mut attention,
            &Everything(BTreeSet::new()),
            view,
        );
        assert_eq!(taken.taken, waits);
        producer
            .finish_pending(&phones, &Everything(BTreeSet::new()), 1_000)
            .expect("a production pass");
        let counted = pushes_and_collapses_of(&producer);
        assert_eq!(
            counted[&session(1)],
            (
                crate::signal_limits::SHORT_LIMIT * phones.len(),
                phones.len()
            ),
            "each phone has the pushes up to the cap and one collapsed wait past it"
        );

        // A later pass finds the first phone's window full of pushes that have left, and the
        // others' empty: the wait is collapsed for the first phone alone.
        for number in 1..=u8::try_from(crate::signal_limits::SHORT_LIMIT).expect("a small limit") {
            assert!(
                producer.count_signal_push(
                    session(1),
                    &phones[0].id,
                    NotificationId::new(Uuid::from_bytes([number; 16])),
                    crate::signal_limits::Class::Waiting,
                    5_000,
                ),
                "push {number} of the first phone leaves"
            );
        }
        producer.observe_steady(5_000);
        raise_agent_waiting_from(&mut attention, session(1), 10, NOON, "0a");
        let taken = take(
            &mut producer,
            &mut attention,
            &Everything(BTreeSet::new()),
            view,
        );
        assert_eq!(taken.taken, 1);
        producer
            .finish_pending(&phones, &Everything(BTreeSet::new()), 1_000)
            .expect("a production pass");
        let counted = pushes_and_collapses_of(&producer);
        assert_eq!(
            counted[&session(1)],
            (
                crate::signal_limits::SHORT_LIMIT * phones.len() + phones.len() - 1,
                phones.len() + 1
            ),
            "the later wait is a push for the three phones whose windows are empty, and collapsed \
             for the one whose window is full"
        );
    }

    /// In privacy mode the delivery's row records that a signal caused it, with the item, the
    /// session, the time and the class and nothing of any content, and the alert of a session's wait
    /// over its cap is no push: the same cap holds where nothing is said of the wait. An approval's
    /// alert records no signal.
    #[test]
    fn privacy_mode_records_what_a_signal_caused_and_holds_a_session_to_its_cap() {
        let mut producer = producer();
        let phone = push_destination("phone-a", true);
        producer
            .journal_mut()
            .configure_destination(&phone)
            .expect("a destination");
        let mut attention = store();
        let waits = crate::signal_limits::SHORT_LIMIT + 2;
        for number in 1..=waits {
            raise_agent_waiting_from(
                &mut attention,
                session(1),
                u64::try_from(number).expect("a small number"),
                NOON,
                &format!("{number:02x}"),
            );
        }
        raise_approval(&mut attention, 1, NOON, "req-1");
        producer.journal_mut().fence(1).expect("a fence");
        let private = PrivacyView {
            generation: 1,
            private: true,
        };
        let taken = take(
            &mut producer,
            &mut attention,
            &Everything(BTreeSet::new()),
            private,
        );
        assert_eq!(taken.alerts, waits + 1, "a row for each announcement");
        let counted = pushes_and_collapses_of(&producer);
        assert_eq!(
            counted[&session(1)],
            (
                crate::signal_limits::SHORT_LIMIT,
                waits - crate::signal_limits::SHORT_LIMIT
            ),
            "the cap holds in privacy mode"
        );
        let mut approvals = 0;
        for delivery in producer.journal().deliveries().expect("a read") {
            match producer
                .signal_cause_of(delivery.notification_id)
                .expect("a read")
            {
                crate::signal_limits::SignalCause::Signal(push) => {
                    assert_eq!(push.session, session(1));
                    assert_eq!(push.class, crate::signal_limits::Class::Waiting);
                    assert_eq!(push.first_seen_ms, NOON);
                    assert!(!push.item.is_empty());
                    let stored = delivery.signal.as_deref().expect("a record");
                    assert!(
                        !String::from_utf8_lossy(stored).contains("Claude"),
                        "no product's name is in the record"
                    );
                }
                crate::signal_limits::SignalCause::None => approvals += 1,
                crate::signal_limits::SignalCause::Unreadable => {
                    panic!("a record that the producer wrote reads")
                }
            }
        }
        assert_eq!(approvals, 1, "the approval's alert records no signal");
    }

    /// While privacy mode is on, a pending approval still owes an alert, with no preview and a
    /// collapse group that names no session, and any other announcement is taken as an event with
    /// nothing produced; once it is off, nothing decided while it was on is ever sent.
    #[test]
    fn privacy_mode_lets_a_pending_approval_alert_through_and_sends_nothing_else() {
        let mut producer = producer();
        let phones = two_phones(&mut producer);
        let mut attention = store();
        raise_approval(&mut attention, 1, NOON, "req-1");
        raise_failure(&mut attention, 2, NOON);
        producer.journal_mut().fence(1).expect("a fence");
        let private = PrivacyView {
            generation: 1,
            private: true,
        };

        let taken = take(
            &mut producer,
            &mut attention,
            &Everything(BTreeSet::new()),
            private,
        );
        assert_eq!(taken.taken, 2);
        assert_eq!(taken.alerts, 2, "the approval, once for each phone");
        assert_eq!(taken.dropped, 1, "the failed command is not an alert");
        let deliveries = producer.journal().deliveries().expect("a read");
        assert_eq!(deliveries.len(), 2);
        for delivery in &deliveries {
            assert_eq!(delivery.privacy_generation, 1);
            assert_eq!(delivery.state, DeliveryState::Admitted);
            let request: PushDeliveryRequest =
                serde_json::from_slice(delivery.content.as_deref().expect("a request"))
                    .expect("a push request");
            assert!(
                request.preview.as_ref().is_none(),
                "the alert carries no preview"
            );
            assert_eq!(request.hints.alert, PushAlert::ApprovalWaiting);
        }
        assert_eq!(attention.awaiting_delivery().expect("a count"), 0);
        // Nothing is produced from an event under the fence.
        let produced = producer
            .finish_pending(&phones, &Everything(BTreeSet::new()), 1_000)
            .expect("production");
        assert_eq!(produced, Produced::default());

        // Privacy mode off: what is queued of the alerts is taken back, and a decision made
        // before the lift is never sent.
        raise_approval(&mut attention, 3, NOON, "req-2");
        producer.journal_mut().lift_fence(2).expect("a lift");
        let lifted = PrivacyView {
            generation: 2,
            private: false,
        };
        let taken = take(
            &mut producer,
            &mut attention,
            &Everything(BTreeSet::new()),
            lifted,
        );
        assert_eq!(taken.dropped, 1, "decided before the lift, so never sent");
        assert_eq!(attention.awaiting_delivery().expect("a count"), 0);
        for delivery in producer.journal().deliveries().expect("a read") {
            assert_eq!(delivery.state, DeliveryState::Cancelled);
        }

        // The control: a decision made after the lift is produced as any other is.
        let after = u64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("a time")
                .as_millis(),
        )
        .expect("a time")
            + 3_600_000;
        raise_approval(&mut attention, 4, after, "req-3");
        let taken = take(
            &mut producer,
            &mut attention,
            &Everything(BTreeSet::new()),
            lifted,
        );
        assert_eq!(taken.taken, 1);
        assert_eq!(taken.dropped, 0);
        let produced = producer
            .finish_pending(&phones, &Everything(BTreeSet::new()), 1_000)
            .expect("production");
        assert_eq!(produced.admitted, 2);
    }

    /// An announcement quiet hours hold back while privacy mode is on is a decision made while it
    /// was on, and it is not sent when the hours end after privacy mode has: the time it was
    /// decided is kept through the release. The control: one decided after privacy mode went off
    /// and held by the same hours is released and sent as any other is.
    #[test]
    fn a_decision_held_by_quiet_hours_during_privacy_mode_is_not_sent_when_they_end_after_it() {
        use kr_protocol::attention::QuietHours;
        use kr_protocol::scalars::{Nullable, U64};

        const HOUR: u64 = 3_600_000;
        let lifted_near = u64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("a time")
                .as_millis(),
        )
        .expect("a time");
        let minute_of = |at_ms: u64| at_ms / 60_000 % 1_440;
        // Three hours of quiet hours around the moment privacy mode is turned off.
        let quiet = QuietHours {
            start_minute: U64::new(minute_of(lifted_near - 90 * 60_000)),
            end_minute: U64::new(minute_of(lifted_near + 90 * 60_000)),
            zone: Nullable::null(),
        };
        let mut producer = producer();
        let phones = two_phones(&mut producer);
        let mut attention = store();
        attention
            .set_quiet_hours(Some(quiet))
            .expect("the store records the window");
        producer.journal_mut().fence(1).expect("a fence");
        let private = PrivacyView {
            generation: 1,
            private: true,
        };
        // Decided while privacy mode is on, inside the hours: held, so nothing is offered.
        raise_failure_of(&mut attention, 1, lifted_near - HOUR, "cargo test");
        let taken = take(
            &mut producer,
            &mut attention,
            &Everything(BTreeSet::new()),
            private,
        );
        assert_eq!(taken.taken, 0, "held back, so nothing to take");

        producer.journal_mut().lift_fence(2).expect("a lift");
        let lifted = PrivacyView {
            generation: 2,
            private: false,
        };
        // Decided after the lift, inside the same hours: held too.
        raise_failure_of(&mut attention, 2, lifted_near + HOUR, "cargo build");

        // The hours end: both are released.
        let released = attention
            .tick(reading(3 * HOUR, lifted_near + 3 * HOUR), &|_| {
                Some(u64::MAX)
            })
            .expect("the store records the release");
        assert_eq!(
            released
                .iter()
                .filter(|outcome| matches!(outcome, kr_attention::engine::Outcome::Released { .. }))
                .count(),
            2,
            "both held decisions are released: {released:?}"
        );
        let taken = take(
            &mut producer,
            &mut attention,
            &Everything(BTreeSet::new()),
            lifted,
        );
        assert_eq!(taken.taken, 2);
        assert_eq!(
            taken.dropped, 1,
            "the one decided while privacy mode was on is never sent"
        );
        let produced = producer
            .finish_pending(&phones, &Everything(BTreeSet::new()), 1_000)
            .expect("production");
        assert_eq!(
            produced.admitted, 2,
            "the control, decided after the lift, is sent to each phone"
        );
    }

    /// A decision quiet hours hold back while privacy mode is on, over an approval the feed has not
    /// taken yet, is dated and stamped as that approval is, a decision of the generation before:
    /// the take in privacy mode settles the approval with no alert, a restart of the store keeps
    /// the stamp, and the release when the hours end after privacy mode has is never sent. The
    /// control: the same flow with no private period sends it.
    #[test]
    fn a_decision_held_in_privacy_mode_over_an_untaken_approval_is_dropped_with_it_and_after_a_restart()
     {
        use kr_attention::PrivacyStamp;
        use kr_protocol::attention::QuietHours;
        use kr_protocol::scalars::{Nullable, U64};

        const HOUR: u64 = 3_600_000;
        for private_period in [true, false] {
            let directory = tempfile::tempdir().expect("a directory");
            let path = directory.path().join("attention.db");
            let claimant = || {
                Claimant::new(
                    ProcessStartIdentity::new(1, ProcessStartSource::LinuxProcStat, 1_001),
                    &unknown,
                )
            };
            let mut producer = producer();
            let phones = two_phones(&mut producer);
            let mut attention =
                Attention::open(&path, reading(0, NOON), &claimant()).expect("a store");
            let normal = PrivacyStamp {
                generation: 0,
                private: false,
            };
            // The approval is decided and nobody takes it yet.
            raise_approval_under(&mut attention, 1, NOON + 1_000, "req-1", normal);
            attention
                .set_quiet_hours(Some(QuietHours {
                    start_minute: U64::new(11 * 60),
                    end_minute: U64::new(13 * 60),
                    zone: Nullable::null(),
                }))
                .expect("the store records the window");
            // Its repeat falls due inside the hours and is held, over the approval not yet taken. The
            // repeat is decided under the state in force then: privacy mode on, or not.
            let repeat = 1_000 + kr_protocol::attention_rule::REMINDER_INTERVAL_MS;
            let during = if private_period {
                PrivacyStamp {
                    generation: 1,
                    private: true,
                }
            } else {
                normal
            };
            let held = attention
                .tick(reading(repeat, NOON + repeat).under(during), &|_| {
                    Some(u64::MAX)
                })
                .expect("the store holds the repeat");
            assert!(
                held.iter().any(|outcome| matches!(
                    outcome,
                    kr_attention::engine::Outcome::Deferred { .. }
                )),
                "the repeat is held: {held:?}"
            );
            let mut view = NORMAL;
            if private_period {
                producer.journal_mut().fence(1).expect("a fence");
                view = PrivacyView {
                    generation: 1,
                    private: true,
                };
                // The take settles the approval the held repeat was decided over.
                let taken = take(
                    &mut producer,
                    &mut attention,
                    &Everything(BTreeSet::new()),
                    view,
                );
                assert_eq!(
                    taken.taken, 1,
                    "the approval before it is taken and settled"
                );
                assert_eq!(
                    (taken.alerts, taken.dropped, taken.across_privacy),
                    (0, 1, 1),
                    "a decision of the generation before gets no alert"
                );
                assert_eq!(attention.awaiting_delivery().expect("a count"), 0);
            }
            drop(attention);
            let mut attention =
                Attention::open(&path, reading(2 * HOUR, NOON + 2 * HOUR), &claimant())
                    .expect("the store reopens");
            if private_period {
                producer.journal_mut().lift_fence(2).expect("a lift");
                view = PrivacyView {
                    generation: 2,
                    private: false,
                };
            }
            let after = reading(3 * HOUR, NOON + 3 * HOUR).under(PrivacyStamp {
                generation: view.generation,
                private: false,
            });
            let released = attention
                .tick(after, &|_| Some(u64::MAX))
                .expect("the store records the release");
            assert!(
                released.iter().any(|outcome| matches!(
                    outcome,
                    kr_attention::engine::Outcome::Released { .. }
                )),
                "the hours ended: {released:?}"
            );
            let taken = take(
                &mut producer,
                &mut attention,
                &Everything(BTreeSet::new()),
                view,
            );
            assert_eq!(
                taken.taken, 1,
                "the release is taken, private period {private_period}"
            );
            assert_eq!(
                taken.dropped,
                usize::from(private_period),
                "private period {private_period}"
            );
            let produced = producer
                .finish_pending(&phones, &Everything(BTreeSet::new()), 1_000)
                .expect("production");
            assert_eq!(
                produced.admitted,
                if private_period { 0 } else { 2 },
                "private period {private_period}"
            );
        }
    }

    /// What was decided while privacy mode was on is never sent once it is off, and what was
    /// decided after is, whatever either clock says: the store's stamp of the privacy state a
    /// decision was made under is what decides, not the time. The wall clock here is set back across
    /// the lift, so the decision made while private carries a later time than the lift and the one
    /// made after carries an earlier one, which a rule by time would send and drop the wrong way
    /// round.
    #[test]
    fn what_was_decided_while_privacy_mode_was_on_is_not_sent_after_it_whatever_the_clock_says() {
        use kr_attention::PrivacyStamp;

        let mut producer = producer();
        let phones = two_phones(&mut producer);
        let mut attention = store();
        let in_an_hour = u64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("a time")
                .as_millis(),
        )
        .expect("a time")
            + 3_600_000;
        producer.journal_mut().fence(1).expect("a fence");
        let private = PrivacyView {
            generation: 1,
            private: true,
        };
        // Decided while privacy mode is on, at a time later than the moment it is lifted at, and
        // held back from the take until after the lift. It is an approval, so that a notification
        // made from it is told from the other one by its alert.
        raise_approval_under(
            &mut attention,
            1,
            in_an_hour,
            "req-1",
            PrivacyStamp {
                generation: 1,
                private: true,
            },
        );
        let held = producer
            .take_from_attention(
                &mut attention,
                &|_| false,
                &Everything(BTreeSet::new()),
                SCOPE,
                private,
                1_000,
            )
            .expect("a take");
        assert_eq!(held.taken, 0, "held back, so nothing is taken");
        producer.journal_mut().lift_fence(2).expect("a lift");
        // Decided after the lift, at a time earlier than the lift: the wall clock was set back.
        raise_failure_under(
            &mut attention,
            2,
            NOON,
            "cargo build",
            PrivacyStamp {
                generation: 2,
                private: false,
            },
        );
        let lifted = PrivacyView {
            generation: 2,
            private: false,
        };
        let taken = take(
            &mut producer,
            &mut attention,
            &Everything(BTreeSet::new()),
            lifted,
        );
        assert_eq!(taken.taken, 2);
        assert_eq!(
            taken.dropped, 1,
            "the one decided while privacy mode was on is never sent"
        );
        let produced = producer
            .finish_pending(&phones, &Everything(BTreeSet::new()), 1_000)
            .expect("production");
        assert_eq!(
            produced.admitted, 2,
            "the one decided after is sent to each phone, whatever time it carries"
        );
        for delivery in producer.journal().deliveries().expect("a read") {
            let request: PushDeliveryRequest =
                serde_json::from_slice(delivery.content.as_deref().expect("a request"))
                    .expect("a push request");
            assert_ne!(
                request.hints.alert,
                PushAlert::ApprovalWaiting,
                "what was sent is the failure decided after, and not the approval decided while \
                 privacy mode was on"
            );
        }
    }

    /// A decision kept across a private period is never sent after it, whatever state it was made
    /// under: entering privacy mode fences what carries content, and turning it off brings none of
    /// it back. A decision is produced only when the privacy generation it was stamped with is the
    /// one in force, so one decided in normal mode before the period, and held by something such as
    /// quiet hours until after it, is dropped. The control: the same decision, stamped with the
    /// generation in force after the lift, is sent to each phone.
    #[test]
    fn a_decision_kept_across_a_private_period_is_not_sent_after_it() {
        use kr_attention::PrivacyStamp;

        for (decided_under, sent) in [(0, false), (2, true)] {
            let mut producer = producer();
            let phones = two_phones(&mut producer);
            let mut attention = store();
            raise_failure_under(
                &mut attention,
                1,
                NOON,
                "cargo build",
                PrivacyStamp {
                    generation: decided_under,
                    private: false,
                },
            );
            // Privacy mode is turned on and off again before the feed takes it.
            producer.journal_mut().fence(1).expect("a fence");
            producer.journal_mut().lift_fence(2).expect("a lift");
            let taken = take(
                &mut producer,
                &mut attention,
                &Everything(BTreeSet::new()),
                PrivacyView {
                    generation: 2,
                    private: false,
                },
            );
            assert_eq!(taken.taken, 1, "decided under generation {decided_under}");
            assert_eq!(
                taken.dropped,
                usize::from(!sent),
                "decided under generation {decided_under}"
            );
            assert_eq!(
                taken.across_privacy,
                usize::from(!sent),
                "decided under generation {decided_under}"
            );
            let produced = producer
                .finish_pending(&phones, &Everything(BTreeSet::new()), 1_000)
                .expect("production");
            assert_eq!(
                produced.admitted,
                if sent { 2 } else { 0 },
                "decided under generation {decided_under}"
            );
        }
    }

    /// While privacy mode is on, a pending question or approval is alerted only when it was
    /// decided under the generation in force: one decided in normal mode, before the mode was
    /// turned on and not yet taken, is a decision of the generation before and is not produced under
    /// this one. The control: the same approval decided while the mode was on is alerted to each
    /// phone.
    #[test]
    fn a_decision_of_the_generation_before_is_not_alerted_while_privacy_mode_is_on() {
        use kr_attention::PrivacyStamp;

        for (stamp, alerted) in [
            (
                PrivacyStamp {
                    generation: 0,
                    private: false,
                },
                false,
            ),
            (
                PrivacyStamp {
                    generation: 1,
                    private: true,
                },
                true,
            ),
        ] {
            let mut producer = producer();
            let _phones = two_phones(&mut producer);
            let mut attention = store();
            raise_approval_under(&mut attention, 1, NOON, "req-1", stamp);
            producer.journal_mut().fence(1).expect("a fence");
            let taken = take(
                &mut producer,
                &mut attention,
                &Everything(BTreeSet::new()),
                PrivacyView {
                    generation: 1,
                    private: true,
                },
            );
            assert_eq!(taken.taken, 1, "decided under {stamp:?}");
            assert_eq!(
                taken.alerts,
                if alerted { 2 } else { 0 },
                "decided under {stamp:?}"
            );
            assert_eq!(
                taken.dropped,
                usize::from(!alerted),
                "decided under {stamp:?}"
            );
            assert_eq!(
                taken.across_privacy,
                usize::from(!alerted),
                "decided under {stamp:?}"
            );
        }
    }

    /// What a grant reaches is decided by its history and by the right each kind of subject asks
    /// for.
    #[test]
    fn an_audience_is_admitted_by_the_grants_rights_and_history() {
        let scope = |rights: &[ActionRight], from: u64| RecipientScope {
            viewer: ViewerScope::owner(),
            sessions: SessionSelector::These {
                session_ids: [session(1)].into_iter().collect(),
            },
            rights: rights.iter().copied().collect(),
            grant_id: GrantId::new(Uuid::from_bytes([9; 16])),
            recipient: DeviceId::new(Uuid::from_bytes([10; 16])),
            history_from_ms: from,
        };
        let view = [ActionRight::SessionView];
        // A session item: the right, the session, and a time at or after the grant's reach.
        assert!(audience(100).admits(&scope(&view, 100)));
        assert!(
            !audience(99).admits(&scope(&view, 100)),
            "before the grant's cursor"
        );
        assert!(!audience(100).admits(&scope(&[], 0)), "no session.view");
        let two = Audience::Sessions {
            sessions: vec![session(1), session(2)],
            at_ms: 100,
        };
        assert!(
            !two.admits(&scope(&view, 0)),
            "one session the grant does not reach"
        );
        // A workflow: the right and the grant it acts under.
        let workflow = Audience::Automation {
            grant: Some(GrantId::new(Uuid::from_bytes([9; 16]))),
            at_ms: 100,
        };
        assert!(workflow.admits(&scope(&[ActionRight::AutomationManage], 0)));
        assert!(
            !workflow.admits(&scope(&view, 0)),
            "session.view is not automation.manage"
        );
        let another = Audience::Automation {
            grant: Some(GrantId::new(Uuid::from_bytes([8; 16]))),
            at_ms: 100,
        };
        assert!(!another.admits(&scope(&[ActionRight::AutomationManage], 0)));
        let unnamed = Audience::Automation {
            grant: None,
            at_ms: 100,
        };
        assert!(!unnamed.admits(&scope(&[ActionRight::AutomationManage], 0)));
        // The environment: host.manage.
        let environment = Audience::Environment { at_ms: 100 };
        assert!(environment.admits(&scope(&[ActionRight::HostManage], 0)));
        assert!(!environment.admits(&scope(&view, 0)));
    }

    /// Holds the write lock of one store's file from a second connection, until it is dropped, so
    /// that a write to that file waits and fails the way a store that is briefly unavailable does.
    struct Locked {
        _connection: rusqlite::Connection,
    }

    impl Locked {
        fn of(path: &std::path::Path) -> Self {
            let connection = rusqlite::Connection::open(path).expect("a second connection");
            connection
                .execute_batch("BEGIN IMMEDIATE")
                .expect("the write lock is taken");
            Self {
                _connection: connection,
            }
        }
    }

    /// The journal and the store, both in files, so that a second process can be told apart from
    /// this one: what is reopened is read back from the disk.
    struct Files {
        directory: tempfile::TempDir,
    }

    impl Files {
        fn new() -> Self {
            Self {
                directory: tempfile::tempdir().expect("a directory"),
            }
        }

        fn journal(&self) -> std::path::PathBuf {
            self.directory.path().join("delivery.sqlite3")
        }

        fn store(&self) -> std::path::PathBuf {
            self.directory.path().join("attention.sqlite3")
        }

        fn producer(&self) -> Producer {
            Producer::new(
                DeliveryJournal::open(&self.journal()).expect("a journal"),
                NotificationPreviewKeyPair::generate().expect("a keypair"),
                kr_crypto::keys::StoredEnvelopeKeyPair::generate().expect("a keypair"),
            )
            .expect("a producer")
        }

        fn attention(&self) -> Attention {
            Attention::open(
                self.store(),
                reading(0, NOON),
                &Claimant::new(
                    ProcessStartIdentity::new(1, ProcessStartSource::LinuxProcStat, 1_001),
                    &unknown,
                ),
            )
            .expect("a file-backed store")
        }
    }

    /// A host that stopped after it committed the event and before it told the store holds the
    /// event and is offered the announcement again when it starts: the event key absorbs it, so one
    /// announcement is one event and one notification however many times it is offered. The
    /// control: told in the other order, the announcement would be gone from the store and the
    /// event never taken, and nothing would send it.
    #[test]
    fn a_stop_between_the_journals_commit_and_the_settlement_gives_no_duplicate() {
        let files = Files::new();
        let phones = {
            let mut producer = files.producer();
            two_phones(&mut producer)
        };
        {
            let mut attention = files.attention();
            raise_approval(&mut attention, 1, NOON, "req-1");
        }
        {
            // The store cannot be written, so the settlement fails after the journal took the
            // event.
            let mut producer = files.producer();
            let mut attention = files.attention();
            let _locked = Locked::of(&files.store());
            let error = producer
                .take_from_attention(
                    &mut attention,
                    &|_| true,
                    &Everything(BTreeSet::new()),
                    SCOPE,
                    NORMAL,
                    1_000,
                )
                .expect_err("the store cannot be settled");
            assert!(matches!(error, DeliveryError::Source(_)), "{error:?}");
            assert_eq!(
                producer.journal().pending_count().expect("a count"),
                1,
                "the journal holds the event"
            );
            assert_eq!(attention.awaiting_delivery().expect("a count"), 1);
        }
        // The next start: the announcement is offered again, and absorbed.
        let mut producer = files.producer();
        let mut attention = files.attention();
        assert_eq!(attention.awaiting_delivery().expect("a count"), 1);
        let taken = take(
            &mut producer,
            &mut attention,
            &Everything(BTreeSet::new()),
            NORMAL,
        );
        assert_eq!(taken.taken, 0, "the event was already taken");
        assert_eq!(attention.awaiting_delivery().expect("a count"), 0);
        let produced = producer
            .finish_pending(&phones, &Everything(BTreeSet::new()), 1_000)
            .expect("production");
        assert_eq!(
            produced.admitted, 2,
            "one notification for each phone, once"
        );
        let again = take(
            &mut producer,
            &mut attention,
            &Everything(BTreeSet::new()),
            NORMAL,
        );
        assert_eq!(again, Taken::default());
        assert_eq!(
            producer.journal().deliveries().expect("a read").len(),
            2,
            "and nothing was produced twice"
        );
    }

    /// A host that stopped before it committed the event loses nothing: the store still holds the
    /// announcement, and the next start takes it.
    #[test]
    fn a_stop_before_the_journals_commit_loses_nothing() {
        let files = Files::new();
        let phones = {
            let mut producer = files.producer();
            let phones = two_phones(&mut producer);
            // A take that finds nothing registers the consumer, as the first pass of a daemon does,
            // so that the failure below is the commit's and not the registration's.
            let mut attention = files.attention();
            let taken = take(
                &mut producer,
                &mut attention,
                &Everything(BTreeSet::new()),
                NORMAL,
            );
            assert_eq!(taken, Taken::default());
            phones
        };
        {
            let mut attention = files.attention();
            raise_approval(&mut attention, 1, NOON, "req-1");
        }
        {
            // The journal cannot be written, so the commit fails with the announcement read and
            // nothing settled.
            let mut producer = files.producer();
            let mut attention = files.attention();
            let _locked = Locked::of(&files.journal());
            let error = producer
                .take_from_attention(
                    &mut attention,
                    &|_| true,
                    &Everything(BTreeSet::new()),
                    SCOPE,
                    NORMAL,
                    1_000,
                )
                .expect_err("the journal cannot be written");
            assert!(
                matches!(error, DeliveryError::JournalUnavailable(_)),
                "{error:?}"
            );
            assert_eq!(attention.awaiting_delivery().expect("a count"), 1);
        }
        let mut producer = files.producer();
        let mut attention = files.attention();
        assert_eq!(producer.journal().pending_count().expect("a count"), 0);
        assert_eq!(attention.awaiting_delivery().expect("a count"), 1);
        let taken = take(
            &mut producer,
            &mut attention,
            &Everything(BTreeSet::new()),
            NORMAL,
        );
        assert_eq!(taken.taken, 1);
        let produced = producer
            .finish_pending(&phones, &Everything(BTreeSet::new()), 1_000)
            .expect("production");
        assert_eq!(produced.admitted, 2);
    }

    /// An announcement about a session the host is closing is held back by the offer, and offered
    /// again once the host lets it go; the control is one the offer lets through.
    #[test]
    fn an_announcement_the_offer_holds_back_stays_with_the_store() {
        let mut producer = producer();
        two_phones(&mut producer);
        let mut attention = store();
        raise_approval(&mut attention, 1, NOON, "req-1");
        let taken = producer
            .take_from_attention(
                &mut attention,
                &|item| item.origin.session() != Some(session(1)),
                &Everything(BTreeSet::new()),
                SCOPE,
                NORMAL,
                1_000,
            )
            .expect("a take");
        assert_eq!(taken, Taken::default());
        assert_eq!(attention.awaiting_delivery().expect("a count"), 1);
        let taken = take(
            &mut producer,
            &mut attention,
            &Everything(BTreeSet::new()),
            NORMAL,
        );
        assert_eq!(taken.taken, 1);
    }

    /// An announcement routed to a lease holder is not a destination of this host: it is taken and
    /// settled with nothing produced from it.
    #[test]
    fn a_lease_holders_announcement_is_settled_with_nothing_produced() {
        let mut producer = producer();
        let phones = two_phones(&mut producer);
        let mut attention = store();
        attention
            .apply(
                &SourceEvent::new(
                    EventCursor::in_session(session(1), AttentionSource::HostEvents, 5),
                    TimestampMs::new(NOON),
                    EventKind::ApplicationNotice {
                        session_id: session(1),
                        notice: kr_attention::event::ApplicationNotice {
                            id: None,
                            title: None,
                            body: "build finished".to_owned(),
                            lease_held: true,
                            fingerprint: Some(kr_attention::event::Fingerprint::from_bytes(
                                [3; 32],
                            )),
                        },
                    },
                ),
                reading(0, NOON),
            )
            .expect("the store records the notice");
        let taken = take(
            &mut producer,
            &mut attention,
            &Everything(BTreeSet::new()),
            NORMAL,
        );
        assert_eq!(attention.awaiting_delivery().expect("a count"), 0);
        assert_eq!((taken.taken, taken.dropped), (1, 1));
        let produced = producer
            .finish_pending(&phones, &Everything(BTreeSet::new()), 1_000)
            .expect("production");
        assert_eq!(produced, Produced::default());
    }

    /// An event the journal took and could not produce from is produced from on the next walk
    /// without a restart: the walk reads the journal's own notice, not the store, which the take
    /// has already settled with.
    #[test]
    fn a_failed_production_is_finished_by_the_next_walk() {
        let files = Files::new();
        let mut producer = files.producer();
        let phones = two_phones(&mut producer);
        let mut attention = files.attention();
        raise_approval(&mut attention, 1, NOON, "req-1");
        take(
            &mut producer,
            &mut attention,
            &Everything(BTreeSet::new()),
            NORMAL,
        );
        assert_eq!(attention.awaiting_delivery().expect("a count"), 0);
        {
            // The journal cannot be written when the walk produces, which is after the store was
            // settled with.
            let _locked = Locked::of(&files.journal());
            assert!(
                producer
                    .finish_pending(&phones, &Everything(BTreeSet::new()), 1_000)
                    .is_err(),
                "the production fails"
            );
        }
        assert_eq!(producer.journal().pending_count().expect("a count"), 1);
        let produced = producer
            .finish_pending(&phones, &Everything(BTreeSet::new()), 1_000)
            .expect("the next walk");
        assert_eq!(produced.admitted, 2, "finished with no restart");
        assert_eq!(producer.journal().pending_count().expect("a count"), 0);
    }

    /// A reminder about a question is dated by the question, never by the moment it fired: a
    /// question asked before a grant's history began is not a future event for that grant because a
    /// reminder about it came later. The control: the question's own audience has the same time.
    #[test]
    fn a_reminder_is_dated_by_its_question_and_not_by_when_it_fired() {
        use kr_protocol::attention::IDLE_REMINDER_MS;

        let mut attention = store();
        attention
            .apply(
                &SourceEvent::new(
                    EventCursor::in_session(session(1), AttentionSource::Questions, 1),
                    TimestampMs::new(NOON),
                    EventKind::QuestionPending {
                        question_id: kr_protocol::ids::QuestionId::new(Uuid::from_bytes([8; 16])),
                        session_id: session(1),
                        verified: true,
                        pending_since_ms: TimestampMs::new(NOON),
                        pending_since_anchor: Some(kr_attention::time::Anchor::new(
                            kr_attention::time::BootMark::from_bytes([7; 16]),
                            0,
                        )),
                        summary: "which branch?".to_owned(),
                    },
                ),
                reading(0, NOON),
            )
            .expect("the store records the question");
        attention
            .tick(reading(IDLE_REMINDER_MS, NOON + IDLE_REMINDER_MS), &|_| {
                Some(IDLE_REMINDER_MS)
            })
            .expect("the store decides the reminder");
        let engine = attention.engine().expect("the store is this owner's");
        let audience_of = |rule: AttentionRule| {
            let item = engine
                .items()
                .find(|item| item.rule == rule)
                .unwrap_or_else(|| panic!("an item for {rule:?}"));
            Audience::of_item(engine, item).expect("an audience")
        };
        assert_eq!(audience_of(AttentionRule::PendingInput).at_ms(), NOON);
        assert_eq!(
            audience_of(AttentionRule::InputIdleReminder).at_ms(),
            NOON,
            "the reminder fired later, and says it is about the earlier question"
        );
    }

    #[test]
    fn every_attention_rule_maps_to_one_of_the_six_alerts() {
        for rule in [
            AttentionRule::PendingApproval,
            AttentionRule::PendingInput,
            AttentionRule::InputIdleReminder,
            AttentionRule::CommandFailed,
            AttentionRule::ReviewReady,
            AttentionRule::AdapterFailed,
            AttentionRule::HostContactLost,
            AttentionRule::ApplicationNotice,
            AttentionRule::ReceiptUncertain,
            AttentionRule::ReceiptsGap,
            AttentionRule::AutomationNotice,
        ] {
            assert!(PushAlert::ALL.contains(&alert_for(rule)));
        }
        assert_eq!(urgency_for(AttentionLevel::Urgent), PushUrgency::Attention);
        assert_eq!(
            urgency_for(AttentionLevel::Informational),
            PushUrgency::Deferred
        );
    }

    /// What a pairing's notice is told to: devices whose grant carries `host.manage` are the owner's
    /// own, and the rest keep only the right to see sessions.
    #[derive(Debug)]
    struct OwnerDevices(BTreeSet<String>);

    impl OwnerDevices {
        fn scope(&self, id: &str) -> RecipientScope {
            let rights: CanonicalSet<ActionRight> = if self.0.contains(id) {
                [ActionRight::SessionView, ActionRight::HostManage]
                    .into_iter()
                    .collect()
            } else {
                [ActionRight::SessionView].into_iter().collect()
            };
            RecipientScope {
                viewer: ViewerScope::owner(),
                sessions: SessionSelector::Any,
                rights,
                grant_id: GrantId::new(Uuid::from_bytes([9; 16])),
                recipient: DeviceId::new(Uuid::from_bytes([10; 16])),
                history_from_ms: 0,
            }
        }
    }

    impl RecipientAuthority for OwnerDevices {
        fn scope_for(&self, rule: &DeliveryRule) -> Option<RecipientScope> {
            Some(self.scope(&rule.name))
        }

        fn device_scope(&self, destination: &DestinationRecord) -> Option<RecipientScope> {
            Some(self.scope(destination.id.as_str()))
        }
    }

    /// A push destination named for a device, with an installation and a sender of its own.
    fn phone_of(device: DeviceId) -> (DestinationRecord, NotificationPreviewKeyPair) {
        let (mut record, keys, _) = push_destination_with_keys(&device.to_string(), true, None);
        let byte = device.get().as_bytes()[0];
        if let Destination::Push(push) = &mut record.destination {
            push.installation_id = InstallationId::new(Uuid::from_bytes([byte; 16]));
            push.sender_record_id = PushSenderRecordId::new(Uuid::from_bytes([byte; 16]));
        }
        (record, keys)
    }

    fn device(byte: u8) -> DeviceId {
        DeviceId::new(Uuid::from_bytes([byte; 16]))
    }

    fn a_pairing(sequence: u64, new_device: DeviceId, committed_at_ms: u64) -> PairingEvent {
        PairingEvent {
            sequence,
            invitation_id: InvitationId::new(Uuid::from_bytes([sequence as u8; 16])),
            device_id: new_device,
            device_name: "Ric's phone".to_owned(),
            committed_at_ms,
        }
    }

    const PAIRINGS: &str = "pairings";

    /// KR-REQ-10.08: a completed pairing is a notification to the owner's devices that may manage
    /// the host, in the closed vocabulary's generic words. The name the new device chose is inside
    /// the seal of a push preview and in no message that leaves unsealed. The device that paired,
    /// and a device that may only see sessions, are not told, and an event the outbox offers again
    /// produces nothing more.
    #[test]
    fn a_completed_pairing_is_told_to_the_owners_other_devices_and_only_there() {
        let mut producer = producer();
        let owner = device(20);
        let viewer = device(21);
        let new_device = device(22);
        let mut keys = BTreeMap::new();
        for id in [owner, viewer, new_device] {
            let (record, preview) = phone_of(id);
            producer
                .journal_mut()
                .configure_destination(&record)
                .expect("a destination");
            keys.insert(id, preview);
        }
        producer
            .journal_mut()
            .configure_destination(&webhook("owner-hook"))
            .expect("a destination");
        let authority = OwnerDevices(
            [
                owner.to_string(),
                new_device.to_string(),
                "on failure".to_owned(),
            ]
            .into_iter()
            .collect(),
        );
        let event = a_pairing(5, new_device, 1_000);

        let taken = producer
            .take_from_pairings(
                std::slice::from_ref(&event),
                &authority,
                PAIRINGS,
                NO_PRIVACY,
                1_500,
            )
            .expect("a take");
        assert_eq!(taken.taken, 1);
        let told = |destination: &str| {
            producer
                .journal()
                .deliveries()
                .expect("a read")
                .into_iter()
                .filter(|record| record.destination_id.as_str() == destination)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            told(&owner.to_string()).len(),
            1,
            "the owner's other device"
        );
        assert!(
            told(&viewer.to_string()).is_empty(),
            "a device that may only see sessions"
        );
        assert!(
            told(&new_device.to_string()).is_empty(),
            "the device that paired, though its grant would admit it"
        );

        let record = told(&owner.to_string()).remove(0);
        let request: PushDeliveryRequest =
            serde_json::from_slice(record.content.as_ref().expect("a body")).expect("a request");
        assert_eq!(request.hints.alert, PushAlert::SessionNeedsAttention);
        let opened = preview::open_preview(
            &keys[&owner],
            producer.preview_public(),
            request.preview.as_ref().expect("a preview"),
            1_500,
        )
        .expect("the device opens its own preview");
        assert_eq!(opened.rule, PAIRING_RULE);
        assert!(opened.summary.contains("Ric's phone"));
        let wire = serde_json::to_string(&request).expect("the request");
        assert!(
            !wire.contains("Ric's phone"),
            "the name is not in the clear"
        );

        let hook = told("owner-hook");
        assert_eq!(
            hook.len(),
            1,
            "an external destination the owner configured"
        );
        let message =
            String::from_utf8(hook[0].content.clone().expect("the message")).expect("text");
        assert!(message.contains("A device was paired with this host."));
        assert!(
            !message.contains("Ric's phone"),
            "no external message names it"
        );

        // The outbox offers the same pairing again after a restart: nothing more is produced.
        let before = producer.journal().deliveries().expect("a read").len();
        let again = producer
            .take_from_pairings(&[event], &authority, PAIRINGS, NO_PRIVACY, 2_000)
            .expect("a take");
        assert_eq!(again.taken, 0);
        assert_eq!(
            producer.journal().deliveries().expect("a read").len(),
            before
        );
        assert_eq!(
            producer
                .journal()
                .consumer_cursor(&EventSource::Attention.consumer(PAIRINGS))
                .expect("a read")
                .map(|held| held.cursor),
            Some(5),
            "the cursor into the outbox is this journal's"
        );
    }

    const NO_PRIVACY: PrivacyView = PrivacyView {
        generation: 0,
        private: false,
    };

    /// KR-REQ-10.08 and section 16: while privacy mode is on, a completed pairing is the generic
    /// alert to push destinations, with nothing sealed in it and nothing for an external one.
    #[test]
    fn a_pairing_during_privacy_mode_is_the_generic_alert_and_nothing_sealed() {
        let mut producer = producer();
        let owner = device(20);
        let new_device = device(22);
        for id in [owner, new_device] {
            let (record, _) = phone_of(id);
            producer
                .journal_mut()
                .configure_destination(&record)
                .expect("a destination");
        }
        producer
            .journal_mut()
            .configure_destination(&webhook("owner-hook"))
            .expect("a destination");
        producer.journal_mut().fence(1).expect("a fence");
        let private = PrivacyView {
            generation: 1,
            private: true,
        };
        let authority = OwnerDevices(
            [
                owner.to_string(),
                new_device.to_string(),
                "on failure".to_owned(),
            ]
            .into_iter()
            .collect(),
        );

        let taken = producer
            .take_from_pairings(
                &[a_pairing(5, new_device, 1_000)],
                &authority,
                PAIRINGS,
                private,
                1_500,
            )
            .expect("a take");
        assert_eq!((taken.taken, taken.alerts), (1, 1));
        let deliveries = producer.journal().deliveries().expect("a read");
        assert_eq!(
            deliveries.len(),
            1,
            "one push destination, and not the device that paired"
        );
        assert_eq!(deliveries[0].destination_id.as_str(), owner.to_string());
        let request: PushDeliveryRequest =
            serde_json::from_slice(deliveries[0].content.as_ref().expect("a body"))
                .expect("a request");
        assert_eq!(request.hints.alert, PushAlert::SessionNeedsAttention);
        assert!(request.preview.0.is_none(), "nothing is sealed");
    }

    /// A pairing the outbox offers long after it committed, as it does when this journal was lost
    /// and begins again at the start of the outbox, has expired: it is taken and sends nothing.
    #[test]
    fn a_pairing_read_again_after_its_expiry_sends_nothing() {
        let mut producer = producer();
        let owner = device(20);
        let (record, _) = phone_of(owner);
        producer
            .journal_mut()
            .configure_destination(&record)
            .expect("a destination");
        let authority = OwnerDevices([owner.to_string()].into_iter().collect());
        let long_after = 1_000 + DEFAULT_NOTIFICATION_LIFETIME_MS + 1;

        let taken = producer
            .take_from_pairings(
                &[a_pairing(5, device(22), 1_000)],
                &authority,
                PAIRINGS,
                NO_PRIVACY,
                long_after,
            )
            .expect("a take");
        assert_eq!(taken.taken, 1);
        let finished = producer
            .finish_pending(&[record], &authority, long_after)
            .expect("the pass that finishes what was taken");
        assert_eq!(finished.admitted, 0);
        assert!(producer.journal().deliveries().expect("a read").is_empty());
        assert_eq!(producer.journal().pending_count().expect("a count"), 0);
    }

    /// KR-REQ-10.08: a pairing the host took and stopped before it produced from is finished by the
    /// pass that finishes what was taken, and that pass leaves out the device that paired too.
    #[test]
    fn a_pairing_finished_after_a_stop_still_leaves_out_the_device_that_paired() {
        let mut producer = producer();
        let owner = device(20);
        let new_device = device(22);
        for id in [owner, new_device] {
            let (record, _) = phone_of(id);
            producer
                .journal_mut()
                .configure_destination(&record)
                .expect("a destination");
        }
        let authority = OwnerDevices(
            [owner.to_string(), new_device.to_string()]
                .into_iter()
                .collect(),
        );
        let event = a_pairing(5, new_device, 1_000);
        let taken = event
            .notice()
            .taken_with(event.sequence, event.lines())
            .expect("an event record");
        producer
            .take(EventSource::Attention, PAIRINGS, &[taken], 5, 1_000)
            .expect("a page");

        let destinations = producer.journal().destinations().expect("a read");
        let finished = producer
            .finish_pending(&destinations, &authority, 1_500)
            .expect("the pass that finishes what was taken");
        assert_eq!(finished.admitted, 1);
        let deliveries = producer.journal().deliveries().expect("a read");
        assert_eq!(deliveries.len(), 1);
        assert_eq!(deliveries[0].destination_id.as_str(), owner.to_string());
    }
}
